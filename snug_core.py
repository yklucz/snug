"""Archive formats, safe streaming I/O and backend orchestration for Snug."""

from __future__ import annotations

import argparse
import bz2
import codecs
import gzip
import io
import lzma
import math
import os
import queue
import re
import secrets
import shutil
import signal
import stat
import sys
import tarfile
import tempfile
import threading
import time
import unicodedata
import zipfile
import zlib
from contextlib import ExitStack, contextmanager
from dataclasses import dataclass, field
from decimal import Decimal, InvalidOperation, localcontext
from enum import Enum
from pathlib import Path, PurePosixPath
from types import FrameType
from typing import Callable, Iterable, Literal, Protocol, Sequence

__version__ = "1.10.0"

CHUNK_SIZE = 1 << 20      # 1 MiB
_TTY_REFRESH = 0.1        # seconds between progress redraws
_TAR_PASSWORD_MESSAGE = "TAR archives do not support passwords"
_STREAM_PASSWORD_MESSAGE = "standalone compression streams do not support passwords"


# --------------------------------------------------------------------------- #
#  Color support
# --------------------------------------------------------------------------- #

_CSI = "\x1b["
_ANSI_RE = re.compile(r"\x1b\[[0-9;]*m")
_CONTROL_RE = re.compile(r"[\x00-\x1f\x7f-\x9f]")


class _C:
    """ANSI SGR sequences, named by their visual role."""

    RESET = _CSI + "0m"
    BOLD = _CSI + "1m"
    DIM = _CSI + "2m"
    UNDERLINE = _CSI + "4m"
    REVERSE = _CSI + "7m"

    RED = _CSI + "31m"
    GREEN = _CSI + "32m"
    YELLOW = _CSI + "33m"
    BLUE = _CSI + "34m"
    MAGENTA = _CSI + "35m"
    CYAN = _CSI + "36m"
    WHITE = _CSI + "37m"
    GRAY = _CSI + "90m"

    BOLD_RED = _CSI + "1;31m"
    BOLD_GREEN = _CSI + "1;32m"
    BOLD_YELLOW = _CSI + "1;33m"
    BOLD_BLUE = _CSI + "1;34m"
    BOLD_CYAN = _CSI + "1;36m"
    BOLD_WHITE = _CSI + "1;37m"


_COLOR_ENABLED = False


def _supports_color() -> bool:
    """Honour NO_COLOR, TERM=dumb, and non-TTY stdout."""
    if os.environ.get("NO_COLOR"):
        return False
    if os.environ.get("TERM", "").lower() == "dumb":
        return False
    return sys.stdout.isatty()


def _init_color() -> None:
    global _COLOR_ENABLED
    _COLOR_ENABLED = _supports_color()


def _paint(text: str, *codes: str) -> str:
    """Wrap *text* in the given SGR codes, or return it unchanged."""
    if not _COLOR_ENABLED or not codes:
        return text
    return "".join(codes) + text + _C.RESET


def _visible_len(text: str) -> int:
    """Length of *text* ignoring ANSI SGR sequences."""
    return len(_ANSI_RE.sub("", text))


def _char_cells(char: str) -> int:
    if unicodedata.combining(char) or unicodedata.category(char) in ("Mn", "Me", "Cf", "Cc", "Cs"):
        return 0
    return 2 if unicodedata.east_asian_width(char) in ("W", "F") else 1


def _cell_width(text: str) -> int:
    """Terminal cells for CLI progress; existing TUI helpers stay separate."""
    return sum(_char_cells(char) for char in _ANSI_RE.sub("", text))


def _truncate_cells(text: str, width: int) -> str:
    """Fit whole characters and their combining marks within a cell budget."""
    if width <= 0:
        return ""
    if _cell_width(text) <= width:
        return text
    kept: list[str] = []
    cells = pos = 0
    while pos < len(text):
        sgr = _ANSI_RE.match(text, pos)
        if sgr is not None:
            kept.append(sgr.group())
            pos = sgr.end()
            continue
        char = text[pos]
        size = _char_cells(char)
        if cells + size > width - 1:
            break
        kept.append(char)
        cells += size
        pos += 1
    reset = _C.RESET if _ANSI_RE.search(text) else ""
    return "".join(kept) + "…" + reset


def _safe(text: object) -> str:
    """Escape terminal control characters in untrusted archive/member names."""
    return _CONTROL_RE.sub(lambda m: f"\\x{ord(m.group(0)):02x}", str(text))


# --------------------------------------------------------------------------- #
#  Formatting helpers
# --------------------------------------------------------------------------- #

def human_bytes(n: float) -> str:
    if n < 0:
        n = 0.0
    if n < 1024:
        return f"{n:.0f} B"
    for unit in ("KB", "MB", "GB", "TB"):
        n /= 1024.0
        if n < 1024:
            return f"{n:.1f} {unit}"
    return f"{n:.1f} PB"


def human_time(seconds: float) -> str:
    if math.isnan(seconds) or seconds < 0 or seconds == float("inf"):
        return "--:--"
    seconds = int(seconds)
    h, rem = divmod(seconds, 3600)
    m, s = divmod(rem, 60)
    if h:
        return f"{h}:{m:02d}:{s:02d}"
    return f"{m:02d}:{s:02d}"


def _truncate(text: str, width: int) -> str:
    """Truncate *text* to *width* visible columns, preserving ANSI codes."""
    if _visible_len(text) <= width:
        return text

    out: list[str] = []
    visible = 0
    i = 0
    while i < len(text):
        m = _ANSI_RE.match(text, i)
        if m:
            out.append(m.group(0))
            i = m.end()
            continue
        if visible >= width - 1:
            break
        out.append(text[i])
        visible += 1
        i += 1

    # Carry any trailing SGR codes so existing styling is properly closed.
    while i < len(text):
        m = _ANSI_RE.match(text, i)
        if not m:
            break
        out.append(m.group(0))
        i = m.end()

    suffix = _C.RESET if _COLOR_ENABLED else ""
    return "".join(out) + "…" + suffix


def _shorten_path(path: Path, width: int) -> str:
    text = str(path)
    if len(text) <= width:
        return text
    return "…" + text[-(width - 1):]


# --------------------------------------------------------------------------- #
#  Errors
# --------------------------------------------------------------------------- #

class ArchiveError(Exception):
    """Base error for this module."""


class UnsafeArchiveError(ArchiveError):
    """The archive contains a member that would escape the destination."""


class FormatError(ArchiveError):
    """The archive format could not be determined or is unsupported."""


class ResourceLimitError(ArchiveError):
    """An explicit extraction quota was exceeded."""


@dataclass(frozen=True)
class ExtractionLimits:
    max_entries: int | None = None
    max_total_size: int | None = None
    max_file_size: int | None = None
    max_ratio: float | None = None

    def __post_init__(self):
        for value in (self.max_entries, self.max_total_size, self.max_file_size):
            if value is not None and (type(value) is not int or value < 0):
                raise ValueError('extraction counts and sizes must be nonnegative integers')
        if self.max_ratio is not None and (isinstance(self.max_ratio, bool)
                or not math.isfinite(self.max_ratio) or self.max_ratio <= 0):
            raise ValueError('maximum ratio must be a finite positive number')


def parse_size(text: str) -> int:
    """Parse exact byte amounts: decimal K/KB and binary KiB through TiB."""
    match = re.fullmatch(r'(\d+(?:\.\d+)?)(B|[KMGT](?:B|iB)?)?', text, re.ASCII) if len(text) <= 128 else None
    if match is None:
        raise ValueError('size must be bytes or a decimal K/KB/MB/GB/TB or binary KiB/MiB/GiB/TiB amount')
    number, unit = match.groups()
    power = 'KMGT'.index(unit[0]) + 1 if unit and unit[0] in 'KMGT' else 0
    try:
        with localcontext() as context:
            context.prec = 256
            size = Decimal(number) * ((1024 if unit and unit.endswith('iB') else 1000) ** power)
        if size != size.to_integral_value():
            raise ValueError('size must resolve to an exact whole number of bytes')
        return int(size)
    except InvalidOperation as exc:
        raise ValueError('invalid size') from exc


class _ExtractionBudget:
    def __init__(self, limits: ExtractionLimits | None = None):
        self.limits = limits or ExtractionLimits()
        self.total = 0

    def preflight(self, entries: Sequence[ArchiveEntry]) -> None:
        limits = self.limits
        if limits.max_entries is not None and len(entries) > limits.max_entries:
            raise ResourceLimitError(f'archive contains {len(entries)} selected entries; limit is {limits.max_entries}')
        total = 0
        for entry in entries:
            if entry.is_dir or entry.is_hardlink or not entry.size_known:
                continue
            if entry.size < 0:
                raise ArchiveError(f'invalid declared member size: {entry.name!r}')
            total += entry.size
            self._file(entry, entry.size)
        if limits.max_total_size is not None and total > limits.max_total_size:
            raise ResourceLimitError(f'selected archive payload declares {total} bytes; total limit is {limits.max_total_size}')

    def _file(self, entry: ArchiveEntry, size: int) -> None:
        limits = self.limits
        if limits.max_file_size is not None and size > limits.max_file_size:
            raise ResourceLimitError(f'member {entry.name!r} exceeds file limit {limits.max_file_size} bytes')
        compressed = entry.compressed_size
        if limits.max_ratio is not None and compressed is not None and compressed >= 0:
            if (compressed == 0 and size > 0) or (compressed > 0 and size / compressed > limits.max_ratio):
                raise ResourceLimitError(f'member {entry.name!r} exceeds compression ratio limit {limits.max_ratio:g}')

    def consume(self, entry: ArchiveEntry, previous: int, count: int) -> None:
        self._file(entry, previous + count)
        if self.limits.max_total_size is not None and self.total + count > self.limits.max_total_size:
            raise ResourceLimitError(f'member {entry.name!r} exceeds total limit {self.limits.max_total_size} bytes')
        self.total += count


class _QuitInteractive(Exception):
    """Raised when the user chooses to leave the interactive menu."""


# --------------------------------------------------------------------------- #
#  Formats
# --------------------------------------------------------------------------- #

class ArchiveFormat(str, Enum):
    ZIP = "zip"
    ZIPX = "zipx"
    TAR = "tar"
    TAR_GZ = "tar.gz"
    TAR_BZ2 = "tar.bz2"
    TAR_XZ = "tar.xz"
    SEVEN_ZIP = "7z"
    RAR = "rar"
    RAR5 = "rar5"
    GZIP = "gz"
    BZIP2 = "bz2"
    XZ = "xz"
    LZMA = "lzma"
    CAB = "cab"
    ISO = "iso"
    CPIO = "cpio"
    AR = "ar"
    XAR = "xar"
    LHA = "lha"
    LZH = "lzh"
    WARC = "warc"
    RPM = "rpm"
    DEB = "deb"

    @property
    def is_zip(self) -> bool:
        return self is ArchiveFormat.ZIP


_SUFFIX_MAP = (
    (".tar.gz", ArchiveFormat.TAR_GZ),
    (".tar.bz2", ArchiveFormat.TAR_BZ2),
    (".tar.xz", ArchiveFormat.TAR_XZ),
    (".zip", ArchiveFormat.ZIP),
    (".tgz", ArchiveFormat.TAR_GZ),
    (".tbz2", ArchiveFormat.TAR_BZ2),
    (".tbz", ArchiveFormat.TAR_BZ2),
    (".txz", ArchiveFormat.TAR_XZ),
    (".tar", ArchiveFormat.TAR),
    (".zipx", ArchiveFormat.ZIPX),
    (".7z", ArchiveFormat.SEVEN_ZIP),
    (".rar5", ArchiveFormat.RAR5),
    (".rar", ArchiveFormat.RAR),
    (".gz", ArchiveFormat.GZIP),
    (".gzip", ArchiveFormat.GZIP),
    (".bz2", ArchiveFormat.BZIP2),
    (".bzip2", ArchiveFormat.BZIP2),
    (".xz", ArchiveFormat.XZ),
    (".lzma", ArchiveFormat.LZMA),
    (".cab", ArchiveFormat.CAB),
    (".iso", ArchiveFormat.ISO),
    (".cpio", ArchiveFormat.CPIO),
    (".ar", ArchiveFormat.AR),
    (".a", ArchiveFormat.AR),
    (".xar", ArchiveFormat.XAR),
    (".lha", ArchiveFormat.LHA),
    (".lzh", ArchiveFormat.LZH),
    (".warc", ArchiveFormat.WARC),
    (".rpm", ArchiveFormat.RPM),
    (".deb", ArchiveFormat.DEB),
)

_ARCHIVE_SUFFIXES = tuple(suffix for suffix, _ in _SUFFIX_MAP)

_TarWriteMode = Literal["w", "w:gz", "w:bz2", "w:xz"]

_TAR_WRITE_MODE: dict[ArchiveFormat, _TarWriteMode] = {
    ArchiveFormat.TAR: "w",
    ArchiveFormat.TAR_GZ: "w:gz",
    ArchiveFormat.TAR_BZ2: "w:bz2",
    ArchiveFormat.TAR_XZ: "w:xz",
}

_DRIVE_RE = re.compile(r"^[A-Za-z]:")


def detect_format(path, *, for_write: bool = False) -> ArchiveFormat:
    path = Path(path)
    if not for_write and path.is_file():
        fmt = _detect_by_magic(path)
        if fmt is not None:
            return fmt
        fmt = _detect_with_backend(path)
        if fmt is not None:
            return fmt
    fmt = _extension_format(path)
    if fmt is not None:
        return fmt
    hint = " (use -f/--format to specify one)" if for_write else ""
    raise FormatError(f"cannot determine archive format for {path.name!r}{hint}")


def _detect_with_backend(path: Path) -> ArchiveFormat | None:
    # Detection hooks must not recurse into detect_format().
    for backend in _backends():
        probe = getattr(backend, "detect", None)
        if probe is None or not backend.available():
            continue
        fmt = probe(path)
        if fmt is not None:
            return _normalize_format(fmt)
    return None


def _extension_format(path: Path) -> ArchiveFormat | None:
    name = path.name.lower()
    return next((fmt for suffix, fmt in _SUFFIX_MAP if name.endswith(suffix)), None)


def _is_tar_header(head: bytes) -> bool:
    if len(head) < 512:
        return False
    if head[257:262] == b"ustar":
        return True
    # Old-style TAR headers have no magic; validate their octal checksum.
    try:
        expected = int(head[148:156].strip(b"\0 ") or b"0", 8)
    except ValueError:
        return False
    return expected != 0 and expected == sum(head[:148]) + 8 * 32 + sum(head[156:512])


def _compressed_format(path: Path, stream, standalone: ArchiveFormat,
                       container: ArchiveFormat | None) -> ArchiveFormat:
    try:
        with stream(path, "rb") as fh:
            head = fh.read(512)
        if container is not None and (_is_tar_header(head) or
                                     (head == b"\0" * 512 and _extension_format(path) is container)):
            return container
    except (OSError, EOFError, lzma.LZMAError, zlib.error):
        pass
    return standalone


def _detect_zip_format(path: Path) -> ArchiveFormat:
    try:
        with zipfile.ZipFile(path) as zf:
            if any(i.compress_type not in _native_zip_methods() for i in zf.infolist()):
                return ArchiveFormat.ZIPX
    except (OSError, zipfile.BadZipFile):
        pass
    return ArchiveFormat.ZIPX if _extension_format(path) is ArchiveFormat.ZIPX else ArchiveFormat.ZIP


_MAGIC_FORMATS = {
    b"7z\xbc\xaf\x27\x1c": ArchiveFormat.SEVEN_ZIP,
    b"Rar!\x1a\x07\x01\x00": ArchiveFormat.RAR5,
    b"Rar!\x1a\x07\x00": ArchiveFormat.RAR,
    b"MSCF": ArchiveFormat.CAB, b"xar!": ArchiveFormat.XAR,
    b"\xed\xab\xee\xdb": ArchiveFormat.RPM, b"WARC/": ArchiveFormat.WARC,
    b"070701": ArchiveFormat.CPIO, b"070702": ArchiveFormat.CPIO,
    b"070707": ArchiveFormat.CPIO, b"\xc7\x71": ArchiveFormat.CPIO,
    b"\x71\xc7": ArchiveFormat.CPIO,
}


def _header_format(path: Path, head: bytes) -> ArchiveFormat | None:
    if head[:4] in (b"PK\x03\x04", b"PK\x05\x06", b"PK\x07\x08"):
        return _detect_zip_format(path)
    compressed = (
        (b"\x1f\x8b", gzip.open, ArchiveFormat.GZIP, ArchiveFormat.TAR_GZ),
        (b"BZh", bz2.open, ArchiveFormat.BZIP2, ArchiveFormat.TAR_BZ2),
        (b"\xfd7zXZ\x00", lzma.open, ArchiveFormat.XZ, ArchiveFormat.TAR_XZ),
    )
    for magic, opener, standalone, container in compressed:
        if head.startswith(magic):
            return _compressed_format(path, opener, standalone, container)
    for magic, fmt in _MAGIC_FORMATS.items():
        if head.startswith(magic):
            return fmt
    if head.startswith(b"!<arch>\n"):
        return ArchiveFormat.DEB if head[8:24].rstrip() == b"debian-binary/" else ArchiveFormat.AR
    if head.startswith(b"!<thin>\n"):
        raise FormatError("thin AR archives reference external files and are unsupported")
    if len(head) >= 7 and head[2:5] in (b"-lh", b"-lz") and head[6:7] == b"-":
        return ArchiveFormat.LHA
    return None


def _detect_lzma_format(path: Path, head: bytes) -> ArchiveFormat | None:
    # LZMA-alone lacks a unique magic. Require a plausible header and a
    # successful bounded decoder probe instead of trusting one byte.
    if len(head) < 13 or head[0] >= 225:
        return None
    dictionary = int.from_bytes(head[1:5], "little")
    if dictionary not in {1 << n for n in range(12, 31)} | {3 << n for n in range(11, 30)}:
        return None
    try:
        with lzma.open(path, "rb") as fh:
            fh.read(512)
        return ArchiveFormat.LZMA
    except (OSError, EOFError, lzma.LZMAError):
        return None


def _detect_by_magic(path: Path) -> ArchiveFormat | None:
    try:
        with path.open("rb") as fh:
            head = fh.read(512)
            fmt = _header_format(path, head)
            if fmt is not None:
                return fmt
            fh.seek(32769)
            if fh.read(5) == b"CD001":
                return ArchiveFormat.ISO
            if _is_tar_header(head) or (head == b"\0" * 512 and path.stat().st_size >= 1024):
                return ArchiveFormat.TAR
        return _detect_lzma_format(path, head)
    except OSError:
        return None


def _normalize_format(fmt) -> ArchiveFormat:
    if isinstance(fmt, ArchiveFormat):
        return fmt
    value = str(fmt).lower().lstrip(".")
    aliases = {"gzip": "gz", "bzip2": "bz2", "tgz": "tar.gz", "tbz": ArchiveFormat.TAR_BZ2.value,
               "tbz2": ArchiveFormat.TAR_BZ2.value, "txz": "tar.xz", "seven_zip": "7z"}
    return ArchiveFormat(aliases.get(value, value))


def _native_zip_methods() -> set[int]:
    supported = {zipfile.ZIP_STORED, zipfile.ZIP_DEFLATED,
                 zipfile.ZIP_BZIP2, zipfile.ZIP_LZMA}
    zstandard = getattr(zipfile, "ZIP_ZSTANDARD", None)
    if zstandard is not None:
        supported.update((20, zstandard))
    return supported


# --------------------------------------------------------------------------- #
#  Progress reporting
# --------------------------------------------------------------------------- #

class ProgressSink(Protocol):
    """Structural type satisfied by NullProgress and ProgressDisplay."""

    def start(self, total_bytes: int, total_items: int) -> None: ...
    def item(self, name: str) -> None: ...
    def chunk(self, n: int) -> None: ...
    def done(self) -> None: ...


class NullProgress:
    """No-op progress sink (used when the caller doesn't supply one)."""

    def start(self, total_bytes: int, total_items: int) -> None: ...
    def item(self, name: str) -> None: ...
    def chunk(self, n: int) -> None: ...
    def done(self) -> None: ...


class ProgressDisplay:
    """Renders a single-line progress bar with speed and ETA."""

    BAR_WIDTH = 24

    def __init__(self, operation: str, quiet: bool = False, stream=None) -> None:
        self.operation = operation
        self.quiet = quiet
        self.stream = stream if stream is not None else sys.stderr
        self.tty = self.stream.isatty()
        self.total_bytes = 0
        self.total_items = 0
        self.bytes_done = 0
        self.items_done = 0
        self.current = ""
        self.start_time = time.monotonic()
        self._last_render = 0.0
        self._last_len = 0
        self._lock = threading.Lock()

    def start(self, total_bytes: int, total_items: int) -> None:
        self.total_bytes = max(int(total_bytes), 0)
        self.total_items = max(int(total_items), 0)
        self.start_time = time.monotonic()
        self.bytes_done = 0
        self.items_done = 0
        self._render(force=True)

    def item(self, name: str) -> None:
        with self._lock:
            self.items_done += 1
            self.current = _safe(name)
        self._render()

    def chunk(self, n: int) -> None:
        if n <= 0:
            return
        with self._lock:
            self.bytes_done += n
        self._render()

    def done(self) -> None:
        self._render(force=True, final=True)

    # -- internals -------------------------------------------------------- #

    def _fraction(self) -> float:
        if self.total_bytes > 0:
            return min(self.bytes_done / self.total_bytes, 1.0)
        if self.total_items > 0:
            return min(self.items_done / self.total_items, 1.0)
        return 1.0

    def _render(self, force: bool = False, final: bool = False) -> None:
        if self.quiet:
            return
        now = time.monotonic()
        if not force and (now - self._last_render) < _TTY_REFRESH:
            return
        self._last_render = now

        elapsed = max(now - self.start_time, 1e-9)
        speed = self.bytes_done / elapsed

        if not self.tty:
            self._render_plain(final, elapsed, speed)
            return

        frac = self._fraction()
        remaining = max(self.total_bytes - self.bytes_done, 0)
        eta = remaining / speed if speed > 0 else float("inf")

        filled = int(frac * self.BAR_WIDTH)
        if _COLOR_ENABLED:
            bar = (
                _C.GREEN + "█" * filled
                + _C.GRAY + "░" * (self.BAR_WIDTH - filled)
                + _C.RESET
            )
        else:
            bar = "█" * filled + "░" * (self.BAR_WIDTH - filled)

        counters = (
            f"| {human_bytes(self.bytes_done):>9}/{human_bytes(self.total_bytes):<9} "
            f"| {human_bytes(speed):>9}/s | ETA {human_time(eta)} "
            if self.total_bytes else
            f"| {self.items_done}/{self.total_items} items | elapsed {human_time(elapsed)} "
        )
        line = (
            f"{_paint(f'{self.operation:>7}', _C.BOLD_CYAN)} |{bar}| "
            f"{frac * 100:5.1f}% "
            f"{counters}"
            f"| {self.current}"
        )
        cols = shutil.get_terminal_size((120, 24)).columns
        visible = _visible_len(line)
        if visible > cols - 1:
            line = _truncate(line, cols - 1)
            visible = _visible_len(line)
        pad = max(0, self._last_len - visible)
        self.stream.write("\r" + line + " " * pad)
        if final:
            self.stream.write("\n")
        self.stream.flush()
        self._last_len = visible

    def _render_plain(self, final: bool, elapsed: float, speed: float) -> None:
        if not final:
            return
        detail = (f", {human_bytes(self.bytes_done)} in {human_time(elapsed)} "
                  f"(avg {human_bytes(speed)}/s)" if self.total_bytes else
                  f" in {human_time(elapsed)}")
        self.stream.write(f"{self.operation}: {self.items_done}/{self.total_items} items{detail}\n")
        self.stream.flush()


class _ProgressReader(io.RawIOBase):
    """Wraps a binary file object and reports every chunk it yields."""

    def __init__(self, fh, callback: Callable[[int], None]) -> None:
        super().__init__()
        self._fh = fh
        self._cb = callback

    def readable(self) -> bool:
        return True

    def read(self, size: int = -1) -> bytes:
        data = self._fh.read(size)
        if data:
            self._cb(len(data))
        return data


# --------------------------------------------------------------------------- #
#  Path-safety helpers
# --------------------------------------------------------------------------- #

def _clean_parts(name: str) -> list[str]:
    """Split an archive member name into safe components."""
    if not name:
        return []
    name = name.replace("\\", "/")
    if name.startswith("/") or _DRIVE_RE.match(name) or "\0" in name:
        raise UnsafeArchiveError(f"absolute or invalid path in member: {name!r}")
    parts: list[str] = []
    for raw in name.split("/"):
        if raw in ("", "."):
            continue
        if raw == "..":
            raise UnsafeArchiveError(f"path traversal in member: {name!r}")
        parts.append(raw)
    if parts and _DRIVE_RE.match(parts[0]):
        raise UnsafeArchiveError(f"absolute drive path in member: {name!r}")
    if os.name == "nt":
        _validate_windows_parts(parts, name)
    return parts


def _validate_windows_parts(parts: list[str], name: str) -> None:
    for part in parts:
        stem = part.split(".", 1)[0].upper()
        if part.endswith((".", " ")) or stem in {"CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"} or re.fullmatch(r"(?:COM|LPT)[1-9¹²³]", stem):
            raise UnsafeArchiveError(f"unsafe Windows path component in member: {name!r}")
        if ":" in part:
            raise UnsafeArchiveError(f"alternate data stream in member: {name!r}")


def _resolve_member(dest: Path, name: str, strip: int) -> Path | None:
    parts = _clean_parts(name)
    if strip > 0:
        parts = parts[strip:]
    if not parts:
        return None
    target = dest.joinpath(*parts)
    try:
        Path(os.path.normpath(target)).relative_to(dest)
    except ValueError:
        raise UnsafeArchiveError(f"member escapes destination: {name!r}") from None
    return target


def _prepare_target(dest_real: Path, target: Path) -> None:
    parent = target.parent
    _check_inside(dest_real, parent)
    try:
        parent.mkdir(parents=True, exist_ok=True)
    except OSError as exc:
        raise ArchiveError(f"cannot create directory {parent}: {exc}") from exc
    _check_inside(dest_real, parent)


def _check_inside(dest_real: Path, path: Path) -> None:
    """Check resolved paths before creating directories or applying metadata."""
    real_parent = Path(os.path.realpath(path))
    try:
        real_parent.relative_to(dest_real)
    except ValueError:
        raise UnsafeArchiveError(
            f"refusing to write outside destination through a symlink: {path}"
        ) from None


def _make_symlink(
    dest_real: Path, target: Path, link_target: str, overwrite: bool = True
) -> bool:
    """Create a symlink only when its resolved target stays inside dest_real."""
    _check_inside(dest_real, target.parent)
    normalized = link_target.replace("\\", "/")
    if not normalized:
        raise UnsafeArchiveError(f"refusing to create symlink with an empty target: {target.name!r}")
    if PurePosixPath(normalized).is_absolute() or _DRIVE_RE.match(normalized) or "\0" in normalized:
        raise UnsafeArchiveError(
            f"refusing to create absolute symlink "
            f"{target.name!r} -> {link_target!r}"
        )
    if os.name == "nt":
        for part in normalized.split("/"):
            if part not in ("", ".", ".."):
                _clean_parts(part)

    resolved = Path(
        os.path.realpath(
            os.path.join(os.path.realpath(target.parent), normalized)
        )
    )
    try:
        resolved.relative_to(dest_real)
    except ValueError:
        raise UnsafeArchiveError(
            f"refusing to create escaping symlink "
            f"{target.name!r} -> {link_target!r}"
        ) from None

    if not _prepare_file_target(target, overwrite):
        return False
    os.symlink(link_target, target)
    return True


def _apply_metadata(path: Path, mode: int | None, mtime: float | None,
                    enabled: bool) -> None:
    if not enabled:
        return
    try:
        if mode:
            os.chmod(path, mode & 0o777)
        if mtime is not None:
            os.utime(path, (mtime, mtime))
    except (OSError, ValueError, OverflowError):
        pass


def _selected(name: str, members) -> bool:
    if members is None:
        return True
    if callable(members):
        return bool(members(name))
    return name in members


def _prepare_file_target(target: Path, overwrite: bool) -> bool:
    """Clear any existing entry at *target*.

    Returns True if the caller may proceed to write, False if the entry
    must be skipped because overwrite is off.
    """
    if target.is_dir() and not target.is_symlink():
        if not overwrite:
            return False
        shutil.rmtree(target)
    elif target.is_symlink() or target.exists():
        if not overwrite:
            return False
        target.unlink()
    return True


def _zip_mtime(info: zipfile.ZipInfo) -> float | None:
    try:
        year, month, day, hour, minute, second = info.date_time
        return time.mktime((year, month, day, hour, minute, second, 0, 0, -1))
    except (ValueError, OverflowError, OSError):
        return None


def _zip_datetime(ts: float) -> tuple[int, int, int, int, int, int]:
    lt = time.localtime(ts)
    return (
        max(lt.tm_year, 1980),
        max(lt.tm_mon, 1),
        max(lt.tm_mday, 1),
        lt.tm_hour,
        lt.tm_min,
        min(lt.tm_sec, 59),
    )


# --------------------------------------------------------------------------- #
#  Directory walking
# --------------------------------------------------------------------------- #

def _join_arc(arcname: str, name: str) -> str:
    """Join a parent arcname and a child name with a forward slash."""
    return f"{arcname}/{name}" if arcname else name


def _create_source_mode(path: Path, symlinks: str,
                        skip_errors: list[CreateSkip] | None) -> int | None:
    """Probe source metadata without relying on version-dependent predicates."""
    try:
        mode = path.lstat().st_mode
        if stat.S_ISLNK(mode) and symlinks == "follow":
            mode = path.stat().st_mode
        return mode
    except OSError as exc:
        if skip_errors is None:
            raise
        skip_errors.append(CreateSkip(path, exc.strerror or str(exc)))
        return None


def _walk(path: Path, arcname: str, *, symlinks: str, seen: set[str],
          skip_errors: list[CreateSkip] | None = None):
    """Yield (filesystem_path, archive_name) pairs for *path* and children."""
    mode = _create_source_mode(path, symlinks, skip_errors)
    if mode is None:
        return
    if stat.S_ISLNK(mode):
        if symlinks == "store":
            yield path, arcname
        return

    if stat.S_ISDIR(mode):
        yield from _walk_dir(path, arcname, symlinks=symlinks, seen=seen,
                             skip_errors=skip_errors)
    else:
        yield path, arcname


def _walk_dir(path: Path, arcname: str, *, symlinks: str, seen: set[str],
              skip_errors: list[CreateSkip] | None = None):
    """Recursive directory traversal; cycle-safe via *seen*."""
    real = os.path.realpath(path)
    if real in seen:
        return
    seen.add(real)
    try:
        yield path, arcname
        children = sorted(path.iterdir(), key=lambda p: p.name)
    except OSError as exc:
        seen.discard(real)
        raise ArchiveError(f"cannot enumerate directory {path}: {exc}") from exc
    for child in children:
        yield from _walk(
            child, _join_arc(arcname, child.name),
            symlinks=symlinks, seen=seen, skip_errors=skip_errors,
        )
    seen.discard(real)


# --------------------------------------------------------------------------- #
#  Item collection for archive creation
# --------------------------------------------------------------------------- #

def _require_source(src: Path, skip_errors: list[CreateSkip] | None = None) -> bool:
    try:
        src.lstat()
    except (FileNotFoundError, NotADirectoryError):
        raise ArchiveError(f"no such file or directory: {src}") from None
    except OSError as exc:
        if skip_errors is None:
            raise
        skip_errors.append(CreateSkip(src, exc.strerror or str(exc)))
        return False
    return True


def _arcname_for(src: Path, root_abs: Path | None) -> str:
    absolute = Path(os.path.abspath(src))
    if root_abs is None:
        return absolute.name
    try:
        rel = absolute.relative_to(Path(os.path.abspath(root_abs))).as_posix()
    except ValueError as exc:
        raise ArchiveError(
            f"{src} is not inside root {root_abs}"
        ) from exc
    return "" if rel == "." else rel


def _file_size(fs_path: Path, *, follow: bool = False) -> int:
    """Best-effort size of a regular file; 0 for dirs, symlinks and errors."""
    try:
        if not follow and stat.S_ISLNK(fs_path.lstat().st_mode):
            return 0
        info = fs_path.stat()
        return info.st_size if stat.S_ISREG(info.st_mode) else 0
    except OSError:
        return 0


def _iter_sources(sources, root_abs: Path | None, cancel,
                  skip_errors: list[CreateSkip] | None):
    for source in sources:
        if cancel is not None and cancel.is_set():
            return
        src = Path(source)
        if _require_source(src, skip_errors):
            yield src, _arcname_for(src, root_abs)


def _skip_duplicate_item(fs_path: Path, name: str, seen_names: dict[str, Path],
                         skip_errors: list[CreateSkip] | None) -> bool:
    previous = seen_names.get(name)
    if previous is None:
        return False
    same_source = os.path.realpath(fs_path) == os.path.realpath(previous)
    if not same_source:
        try:
            same_source = os.path.samefile(fs_path, previous)
        except OSError:
            # Identity is unclear after a source disappears. Retain
            # the existing duplicate-name behavior in that case.
            same_source = True
    if not same_source and skip_errors is not None:
        skip_errors.append(CreateSkip(
            fs_path, f"archive name {name!r} also belongs to {previous}",
        ))
    return True


def _iter_items(sources, *, root, symlinks: str, archive_real: str, cancel=None,
                skip_errors: list[CreateSkip] | None = None):
    """Yield unique archive items, optionally stopping when *cancel* is set."""
    root_abs = Path(os.path.abspath(root)) if root is not None else None
    seen_names: dict[str, Path] = {}

    for src, arcname in _iter_sources(sources, root_abs, cancel, skip_errors):
        for fs_path, name in _walk(src, arcname, symlinks=symlinks, seen=set(),
                                   skip_errors=skip_errors):
            if cancel is not None and cancel.is_set():
                return
            if not name or os.path.realpath(fs_path) == archive_real:
                continue
            if _skip_duplicate_item(fs_path, name, seen_names, skip_errors):
                continue
            seen_names[name] = fs_path
            yield fs_path, name


# --------------------------------------------------------------------------- #
#  Reports
# --------------------------------------------------------------------------- #

@dataclass
class CreateSkip:
    path: Path
    reason: str


@dataclass
class CreateReport:
    archive: Path
    format: ArchiveFormat
    entries: int = 0
    files: int = 0
    directories: int = 0
    symlinks: int = 0
    bytes_in: int = 0
    bytes_out: int = 0
    elapsed: float = 0.0
    skipped: list[str] = field(default_factory=list)
    included_inputs: int = 0
    accidental_skips: int = 0
    skip_errors: list[CreateSkip] = field(default_factory=list)
    cleanup_warning: str | None = None

    def record_skip(self, path: Path, reason: str) -> None:
        self.accidental_skips += 1
        self.skip_errors.append(CreateSkip(path, reason))

    @property
    def avg_speed(self) -> float:
        return self.bytes_in / self.elapsed if self.elapsed > 0 else 0.0

    @property
    def ratio(self) -> float:
        return self.bytes_out / self.bytes_in if self.bytes_in else 0.0


class CreateError(ArchiveError):
    """Creation failed after omitting inputs, retaining their diagnostics."""

    def __init__(self, message: str, report: CreateReport, *,
                 preserved_existing: bool = False) -> None:
        super().__init__(message)
        self.report = report
        self.preserved_existing = preserved_existing


@dataclass
class ExtractReport:
    archive: Path
    destination: Path
    files: int = 0
    directories: int = 0
    symlinks: int = 0
    bytes_written: int = 0
    elapsed: float = 0.0
    skipped: list[str] = field(default_factory=list)
    warnings: list[str] = field(default_factory=list)

    @property
    def total(self) -> int:
        return self.files + self.directories + self.symlinks

    @property
    def avg_speed(self) -> float:
        return self.bytes_written / self.elapsed if self.elapsed > 0 else 0.0


@dataclass
class TestReport:
    archive: Path
    format: ArchiveFormat
    entries: int = 0
    files: int = 0
    bytes_read: int = 0
    elapsed: float = 0.0


@dataclass(frozen=True)
class ArchiveEntry:
    name: str
    size: int = 0
    compressed_size: int | None = None
    is_dir: bool = False
    is_symlink: bool = False
    link_target: str | None = None
    mode: int | None = None
    mtime: float | None = None
    is_hardlink: bool = False
    size_known: bool = True
    is_special: bool = False


@dataclass(frozen=True)
class ArchiveInspection:
    entries: list[ArchiveEntry]
    metadata: dict


def _validate_tar_hardlinks(entries: Sequence[ArchiveEntry]) -> None:
    """Hardlinks refer to earlier members, using extraction name cleaning."""
    earlier: set[tuple[str, ...]] = set()
    for entry in entries:
        if entry.is_hardlink and tuple(_clean_parts(entry.link_target or "")) not in earlier:
            raise ArchiveError(
                f"hardlink {entry.name!r} has missing target {entry.link_target!r} "
                "among earlier archive members; obtain a complete copy of the archive"
            )
        earlier.add(tuple(_clean_parts(entry.name)))


def _omitted_hardlink_warnings(entries: Sequence[ArchiveEntry], members, strip: int) -> dict[str, str]:
    """Resolve omitted sources from full archive order before touching disk."""
    unavailable: dict[tuple[str, ...], str | None] = {}
    warnings: dict[str, str] = {}
    for entry in entries:
        parts = tuple(_clean_parts(entry.name))
        if not _selected(entry.name, members):
            reason = "target is not selected"
        elif len(parts) <= strip:
            reason = "target was removed by --strip-components"
        elif entry.is_hardlink:
            reason = unavailable.get(tuple(_clean_parts(entry.link_target or "")))
            if reason:
                warnings[entry.name] = f"hardlink {entry.name!r} -> {entry.link_target!r} skipped: {reason}"
                reason = "target was not extracted because its hardlink source was omitted"
        else:
            reason = None
        unavailable[parts] = reason
    return warnings


def _validate_symlink_target(entry: ArchiveEntry, parts: list[str]) -> None:
    link = (entry.link_target or "").replace("\\", "/")
    if not link or link.startswith("/") or _DRIVE_RE.match(link) or "\0" in link:
        raise UnsafeArchiveError(f"unsafe symlink target: {entry.name!r} -> {entry.link_target!r}")
    resolved = parts[:-1].copy()
    for part in link.split("/"):
        if part == "..":
            if not resolved:
                raise UnsafeArchiveError(f"escaping symlink: {entry.name!r} -> {entry.link_target!r}")
            resolved.pop()
        elif part not in ("", "."):
            _clean_parts(part)
            resolved.append(part)


def _register_output_path(entry: ArchiveEntry, parts: list[str],
                          outputs: dict[tuple[str, ...], ArchiveEntry],
                          parents: set[tuple[str, ...]]) -> None:
    key = tuple(os.path.normcase(part) for part in parts)
    prior = outputs.get(key)
    if prior is not None and not (prior.is_dir and entry.is_dir):
        raise UnsafeArchiveError(f"duplicate output path in archive: {entry.name!r}")
    for length in range(1, len(key)):
        ancestor = outputs.get(key[:length])
        if ancestor is not None and not ancestor.is_dir:
            raise UnsafeArchiveError(f"member has a non-directory parent: {entry.name!r}")
    if not entry.is_dir and key in parents:
        raise UnsafeArchiveError(f"member replaces an archive parent: {entry.name!r}")
    outputs[key] = entry
    parents.update(key[:length] for length in range(1, len(key)))


def _validate_hardlink_target(entry: ArchiveEntry) -> None:
    try:
        _clean_parts(entry.link_target or "")
    except UnsafeArchiveError as exc:
        raise UnsafeArchiveError(
            f"unsafe hardlink {entry.name!r} -> {entry.link_target!r}: {exc}"
        ) from exc


def _validate_structure(entries: Sequence[ArchiveEntry], members=None, strip: int = 0,
                        *, symlinks: str = "store") -> None:
    """Validate names and selected output collisions without touching disk."""
    outputs: dict[tuple[str, ...], ArchiveEntry] = {}
    parents: set[tuple[str, ...]] = set()
    for entry in entries:
        parts = _clean_parts(entry.name)
        if entry.is_hardlink:
            _validate_hardlink_target(entry)
        if not _selected(entry.name, members):
            continue
        parts = parts[strip:]
        if not parts:
            continue
        if entry.is_symlink and symlinks == "store" and entry.link_target is not None:
            _validate_symlink_target(entry, parts)
        _register_output_path(entry, parts, outputs, parents)


# --------------------------------------------------------------------------- #
#  Extraction context (keeps helper signatures short)
# --------------------------------------------------------------------------- #

@dataclass
class _ExtractContext:
    dest_real: Path
    members: object
    overwrite: bool
    preserve_metadata: bool
    symlinks: str
    strip: int
    report: ExtractReport
    progress: ProgressSink
    budget: _ExtractionBudget = field(default_factory=_ExtractionBudget)
    inspection: ArchiveInspection | None = None
    deferred_dirs: list[tuple[Path, int | None, float | None]] = field(default_factory=list)
    pending_outputs: list[SafeOutputFile] = field(default_factory=list)
    deferred_hardlinks: list[tuple[ArchiveEntry, Path, str | None]] = field(default_factory=list)
    hardlink_warnings: dict[str, str] = field(default_factory=dict)


class SafeOutputFile:
    """Stage bounded chunks; publish only a sealed, validated regular file.

    A no-overwrite publication uses an exclusive hard link. Filesystems without
    that operation fail closed, rather than exposing an exclusive-create copy
    while it is incomplete. Parent directories must not be concurrently moved
    by an untrusted process; portable path checks are not a filesystem sandbox.
    """

    def __init__(self, ctx: _ExtractContext, entry: ArchiveEntry, target: Path):
        self.ctx, self.entry, self.target = ctx, entry, target
        self.length = 0
        self.handle = None
        self.temporary: Path | None = None
        self.committed = False
        self.skipped = False
        _prepare_target(ctx.dest_real, target)
        if not ctx.overwrite and os.path.lexists(target):
            self.skipped = True
            ctx.report.skipped.append(entry.name)
            return
        if target.is_dir() and not target.is_symlink():
            raise ArchiveError(f"cannot atomically replace directory with file: {entry.name!r}")
        flags = os.O_CREAT | os.O_EXCL | os.O_RDWR | getattr(os, 'O_NOFOLLOW', 0)
        # A fixed, short basename also works for NAME_MAX-length destinations.
        for _ in range(32):
            temporary = target.parent / ('.snug-part-' + secrets.token_hex(12))
            try:
                fd = os.open(temporary, flags, 0o600)
            except FileExistsError:
                continue
            self.temporary = temporary
            try:
                self.handle = os.fdopen(fd, 'w+b')
            except BaseException:
                os.close(fd)
                temporary.unlink(missing_ok=True)
                raise
            break
        if self.handle is None:
            raise ArchiveError(f"cannot create extraction staging file: {entry.name!r}")
        ctx.pending_outputs.append(self)

    def write(self, data: bytes | bytearray) -> int:
        if self.skipped:
            return len(data)
        if self.handle is None or self.handle.closed:
            raise ArchiveError(f"extraction writer is closed: {self.entry.name!r}")
        self.ctx.budget.consume(self.entry, self.length, len(data))
        count = self.handle.write(data)
        if count != len(data):
            raise ArchiveError(f"incomplete output write: {self.entry.name!r}")
        self.length += count
        self.ctx.progress.chunk(count)
        self.ctx.report.bytes_written += count
        return count

    def seal(self) -> None:
        if self.skipped or self.handle is None or self.handle.closed:
            return
        try:
            self.handle.flush()
            try:
                os.fsync(self.handle.fileno())
            except OSError:
                pass
        finally:
            self.handle.close()
        if self.entry.size_known and self.length != self.entry.size:
            raise ArchiveError(f"incomplete archive member {self.entry.name!r}: expected {self.entry.size} bytes, read {self.length}")

    def commit(self) -> None:
        if self.skipped or self.committed or self.temporary is None:
            return
        self.seal()
        _check_inside(self.ctx.dest_real, self.target.parent)
        if self.target.is_dir() and not self.target.is_symlink():
            if not self.ctx.overwrite:
                self.skipped = True
                self.ctx.report.skipped.append(self.entry.name)
                self.abort()
                return
            raise ArchiveError(f"cannot atomically replace directory with file: {self.entry.name!r}")
        if self.ctx.overwrite:
            os.replace(self.temporary, self.target)
        else:
            try:
                os.link(self.temporary, self.target)
            except FileExistsError:
                self.skipped = True
                self.ctx.report.skipped.append(self.entry.name)
                self.abort()
                return
            except OSError as exc:
                raise ArchiveError(f"exclusive atomic file publication is unavailable for {self.entry.name!r}: {exc}") from exc
            self.temporary.unlink()
        self.committed = True
        _apply_metadata(self.target, self.entry.mode, self.entry.mtime, self.ctx.preserve_metadata)
        self.ctx.report.files += 1

    def abort(self) -> None:
        try:
            if self.handle is not None and not self.handle.closed:
                self.handle.close()
        finally:
            if self.temporary is not None:
                self.temporary.unlink(missing_ok=True)


def _abort_output(output: SafeOutputFile, failures: list[tuple[str, OSError]]) -> None:
    try:
        output.abort()
    except OSError as exc:
        if not failures:
            failures.append((output.entry.name, exc))


def _abort_outputs(outputs: Iterable[SafeOutputFile]) -> None:
    """Attempt every cleanup; filesystem failures retain an in-flight error."""
    primary = sys.exc_info()[1]
    failures: list[tuple[str, OSError]] = []
    with ExitStack() as cleanup:
        # ExitStack still runs remaining callbacks if one cleanup is interrupted.
        for output in reversed(list(outputs)):
            cleanup.callback(_abort_output, output, failures)
    if not failures:
        return
    name, error = failures[0]
    message = f"cannot clean extraction staging for {name!r}: {error}"
    if primary is not None:
        add_note = getattr(primary, "add_note", None)
        if add_note is not None:
            add_note(message)
    else:
        raise ArchiveError(message) from error


def _extract_entry(ctx: _ExtractContext, entry: ArchiveEntry, chunks=None,
                   hardlink: str | None = None) -> None:
    """Shared checked extraction for backends yielding bounded byte chunks."""
    target = _resolve_member(ctx.dest_real, entry.name, ctx.strip)
    if target is None:
        return
    if entry.is_symlink and ctx.symlinks == "skip":
        ctx.report.skipped.append(entry.name)
        return
    if entry.is_dir or entry.is_symlink or entry.is_hardlink or entry.is_special or hardlink is not None:
        _prepare_target(ctx.dest_real, target)
    if entry.is_dir:
        _extract_directory(ctx, entry, target)
    elif entry.is_symlink:
        _extract_symlink_entry(ctx, entry, target)
    elif hardlink is not None or entry.is_hardlink:
        _extract_hardlink(ctx, entry, target, hardlink)
    else:
        _extract_regular_file(ctx, entry, target, chunks)


def _extract_directory(ctx: _ExtractContext, entry: ArchiveEntry, target: Path) -> None:
    # A pre-existing symlink may never be used as an output directory.
    if target.is_symlink() or (target.exists() and not target.is_dir()):
        if not _prepare_file_target(target, ctx.overwrite):
            ctx.report.skipped.append(entry.name)
            return
    _check_inside(ctx.dest_real, target)
    target.mkdir(parents=True, exist_ok=True)
    ctx.deferred_dirs.append((target, entry.mode, entry.mtime))
    ctx.report.directories += 1


def _extract_symlink_entry(ctx: _ExtractContext, entry: ArchiveEntry, target: Path) -> None:
    if entry.link_target is None:
        raise ArchiveError(f"missing symlink target for {entry.name!r}")
    if _make_symlink(ctx.dest_real, target, entry.link_target, ctx.overwrite):
        ctx.report.symlinks += 1
    else:
        ctx.report.skipped.append(entry.name)


def _extract_hardlink(ctx: _ExtractContext, entry: ArchiveEntry, target: Path,
                      hardlink: str | None) -> None:
    warning = ctx.hardlink_warnings.get(entry.name)
    if warning:
        ctx.report.skipped.append(entry.name)
        ctx.report.warnings.append(warning)
        return
    ctx.deferred_hardlinks.append((entry, target, hardlink))


def _commit_hardlink(ctx: _ExtractContext, entry: ArchiveEntry, target: Path,
                     hardlink: str | None) -> None:
    name = hardlink if hardlink is not None else entry.link_target
    source = _resolve_member(ctx.dest_real, name or "", ctx.strip)
    if source is None:
        ctx.report.skipped.append(entry.name)
        return
    _check_inside(ctx.dest_real, source)
    source = Path(os.path.realpath(source))
    if source == Path(os.path.realpath(target)) or not source.is_file():
        ctx.report.skipped.append(entry.name)
        return
    if not _prepare_file_target(target, ctx.overwrite):
        ctx.report.skipped.append(entry.name)
        return
    try:
        os.link(source, target)
    except OSError as exc:
        raise ArchiveError(f"cannot create hardlink {entry.name!r}: {exc}") from exc
    ctx.report.files += 1


def _extract_regular_file(ctx: _ExtractContext, entry: ArchiveEntry, target: Path,
                          chunks: Iterable[bytes] | None) -> None:
    with _defer_staging_sigint():
        output = SafeOutputFile(ctx, entry, target)
    if output.skipped:
        return
    if chunks is None:
        raise ArchiveError(f"no data reader for {entry.name!r}")
    for buf in chunks:
        output.write(buf)
    output.seal()


def _tar_compress_kwargs(fmt: ArchiveFormat, level: int | None) -> dict:
    if level is None or fmt is ArchiveFormat.TAR:
        return {}
    if fmt is ArchiveFormat.TAR_XZ:
        return {"preset": max(0, min(level, 9))}
    if fmt is ArchiveFormat.TAR_BZ2:
        return {"compresslevel": max(1, min(level, 9))}
    return {"compresslevel": max(0, min(level, 9))}


# --------------------------------------------------------------------------- #
#  Engine
# --------------------------------------------------------------------------- #

class ArchiveBackend(Protocol):
    """Optional backends share streamed I/O and the engine's lifecycle."""

    name: str
    read_formats: set[ArchiveFormat]
    write_formats: set[ArchiveFormat]

    def available(self) -> bool: ...
    def can_read(self, path: Path) -> bool: ...
    def can_write(self, fmt: ArchiveFormat) -> bool: ...
    def inspect(self, path: Path, password=None) -> ArchiveInspection: ...
    def list_entries(self, path: Path, password=None) -> list[ArchiveEntry]: ...
    def create(self, archive_path: Path, items, fmt: ArchiveFormat,
               compresslevel, symlinks: str, report: CreateReport,
               progress: ProgressSink, password=None) -> None: ...
    def extract(self, archive_path: Path, ctx: _ExtractContext, password=None) -> None: ...
    def test(self, path: Path, inspection: ArchiveInspection, progress: ProgressSink,
             password=None) -> int: ...
    def metadata(self, path: Path, password=None) -> dict: ...


def _password_bytes(password) -> bytes | None:
    if password is None or isinstance(password, bytes):
        return password
    return str(password).encode("utf-8")


class _PaxSizeNumber:
    """Parse a decimal PAX size without retaining its record value."""

    def __init__(self) -> None:
        self.decoder = codecs.getincrementaldecoder("utf-8")("surrogateescape")
        self.value = 0
        self.sign = 1
        self.phase = "leading"
        self.digits = 0
        self.limit = getattr(sys, "get_int_max_str_digits", lambda: 0)()

    def feed(self, data: bytes | memoryview, *, final: bool = False) -> None:
        if self.phase == "invalid":
            return
        for cursor in range(0, len(data), 512):
            for char in self.decoder.decode(data[cursor:cursor + 512]):
                self._character(char)
        if final:
            for char in self.decoder.decode(b"", final=True):
                self._character(char)

    def _character(self, char: str) -> None:
        if self.phase == "invalid":
            return
        if char.isdecimal() and self.phase != "trailing":
            self._digit(char)
        elif char.isspace() and char not in "\x1c\x1d\x1e\x1f":
            self._space()
        elif char in "+-" and self.phase == "leading":
            self.sign = -1 if char == "-" else 1
            self.phase = "signed"
        elif char == "_" and self.phase == "digits":
            self.phase = "underscore"
        else:
            self.phase = "invalid"

    def _digit(self, char: str) -> None:
        self.digits += 1
        if self.limit and self.digits > self.limit:
            self.phase = "invalid"
            return
        self.value = self.value * 10 + unicodedata.decimal(char)
        self.phase = "digits"

    def _space(self) -> None:
        if self.phase == "digits":
            self.phase = "trailing"
        elif self.phase not in ("leading", "trailing"):
            self.phase = "invalid"

    def finish(self) -> int:
        self.feed(b"", final=True)
        return self.sign * self.value if self.phase in ("digits", "trailing") else 0


class _PaxSizeRecords:
    """Keep only the size field while streaming length-framed PAX records."""

    def __init__(self, payload_size: int) -> None:
        self.payload_size = payload_size
        self.size: int | None = None
        self.length = 0
        self.prefix_bytes = 0
        self.remaining = 0
        self.key = bytearray()
        self.number: _PaxSizeNumber | None = None
        self.state = "prefix"

    def feed(self, data: bytes | memoryview) -> None:
        data = memoryview(data)
        cursor = 0
        while cursor < len(data) and self.state != "invalid":
            if self.state == "prefix":
                self._prefix(data[cursor])
                cursor += 1
            elif self.state == "key":
                self._key(data[cursor])
                cursor += 1
            else:
                cursor += self._value(data[cursor:])

    def _prefix(self, char: int) -> None:
        self.prefix_bytes += 1
        if ord("0") <= char <= ord("9"):
            self.length = self.length * 10 + char - ord("0")
            if self.length > self.payload_size:
                self.state = "invalid"
        elif char == ord(" ") and self.length >= self.prefix_bytes + 3:
            self.remaining = self.length - self.prefix_bytes
            self.state = "key"
        else:
            self.state = "invalid"

    def _key(self, char: int) -> None:
        self.remaining -= 1
        if char == ord("="):
            if self.key == b"size":
                self.number = _PaxSizeNumber()
            self.state = "value"
        else:
            self.key.append(char)
            if not b"size".startswith(self.key):
                self.state = "value"
        if self.remaining <= 0:
            self.state = "invalid"

    def _value(self, data: memoryview) -> int:
        count = min(len(data), self.remaining)
        final = count == self.remaining
        if self.number is not None:
            self.number.feed(data[:count - int(final)])
            if final and data[count - 1] == ord("\n"):
                self.size = self.number.finish()
        self.remaining -= count
        if final:
            self.length = self.prefix_bytes = 0
            self.key.clear()
            self.number = None
            self.state = "prefix"
        return count


class _TarHeaderWalker:
    """Validate physical TAR blocks independently of TarInfo dispatch."""

    def __init__(self, path: Path) -> None:
        self.message = f"TAR archive {str(path)!r} is truncated"
        self.header = bytearray()
        self.body_left = 0
        self.metadata_left = 0
        self.metadata_type = b""
        self.pax: _PaxSizeRecords | None = None
        self.global_size: int | None = None
        self.local_size: int | None = None
        self.needs_member = False
        self.sparse_extra = False
        self.sparse_size = 0
        self.ended = False

    def feed(self, data: bytes | memoryview) -> None:
        data = memoryview(data)
        cursor = 0
        while cursor < len(data) and not self.ended:
            if self.body_left:
                cursor += self._body(data[cursor:])
            else:
                count = min(512 - len(self.header), len(data) - cursor)
                self.header.extend(data[cursor:cursor + count])
                cursor += count
                if len(self.header) == 512:
                    block = bytes(self.header)
                    self.header.clear()
                    self._block(block)

    def _body(self, data: memoryview) -> int:
        count = min(self.body_left, len(data))
        if self.pax is not None:
            self.pax.feed(data[:min(count, self.metadata_left)])
        self.metadata_left = max(0, self.metadata_left - count)
        self.body_left -= count
        if self.body_left == 0:
            self._metadata_finished()
        return count

    def _metadata_finished(self) -> None:
        if self.pax is not None:
            size = self.pax.size
            if self.metadata_type == tarfile.XGLTYPE:
                if size is not None:
                    self.global_size = size
            elif self.local_size is None:
                self.local_size = self.global_size if size is None else size
        self.pax = None
        self.metadata_type = b""

    def _block(self, block: bytes) -> None:
        if self.sparse_extra:
            self.sparse_extra = bool(block[504])
            if not self.sparse_extra:
                self.body_left = self._padded(self.sparse_size)
            return
        if not any(block):
            if self.needs_member:
                raise ArchiveError(self.message)
            self.ended = True
            return
        info = tarfile.TarInfo.frombuf(block, "utf-8", "surrogateescape")
        kind = block[156:157]
        if kind in (tarfile.XHDTYPE, tarfile.XGLTYPE, tarfile.SOLARIS_XHDTYPE,
                    tarfile.GNUTYPE_LONGNAME, tarfile.GNUTYPE_LONGLINK):
            self._metadata(kind, info.size)
        else:
            self._member(block, info, kind)

    def _metadata(self, kind: bytes, size: int) -> None:
        self.needs_member = True
        self.metadata_type = kind
        self.metadata_left = size
        self.body_left = self._padded(size)
        if kind in (tarfile.XHDTYPE, tarfile.XGLTYPE, tarfile.SOLARIS_XHDTYPE):
            self.pax = _PaxSizeRecords(size)
        if self.body_left == 0:
            self._metadata_finished()

    def _member(self, block: bytes, info: tarfile.TarInfo, kind: bytes) -> None:
        # Global PAX fields change the logical member, but tarfile advances
        # by its raw stored size. A local x/X record recalculates that offset.
        size = self.local_size
        self.local_size = None
        self.needs_member = False
        if kind == tarfile.GNUTYPE_SPARSE:
            self.sparse_size = info.size
            self.sparse_extra = bool(block[482])
            if not self.sparse_extra:
                self.body_left = self._padded(info.size)
        elif kind in (tarfile.REGTYPE, tarfile.AREGTYPE, tarfile.CONTTYPE) or kind not in tarfile.SUPPORTED_TYPES:
            self.body_left = self._padded(info.size if size is None else size)

    @staticmethod
    def _padded(size: int) -> int:
        if size < 0:
            raise tarfile.HeaderError("invalid offset")
        return (size + 511) // 512 * 512

    def finish(self) -> None:
        if self.body_left or self.needs_member or self.sparse_extra or any(self.header):
            raise ArchiveError(self.message)


class _TarInspectionReader(io.BufferedIOBase):
    """Feed the validator from the same decoded stream tarfile enumerates."""

    def __init__(self, source, path: Path) -> None:
        self.source = source
        self.walker = _TarHeaderWalker(path)
        self.position = 0
        self.checked = 0

    def read(self, size: int | None = -1) -> bytes:
        if size is None or size < 0:
            raise io.UnsupportedOperation("unbounded TAR inspection read")
        if size <= CHUNK_SIZE:
            return self._read_part(size)
        chunks = []
        remaining = size
        while remaining:
            data = self._read_part(min(CHUNK_SIZE, remaining))
            chunks.append(data)
            remaining -= len(data)
            if not data:
                break
        return b"".join(chunks)

    def _read_part(self, size: int) -> bytes:
        data = self.source.read(size)
        end = self.position + len(data)
        if end > self.checked:
            self.walker.feed(memoryview(data)[max(0, self.checked - self.position):])
            self.checked = end
        self.position = end
        if size and len(data) < size:
            self.walker.finish()
        return data

    def tell(self) -> int:
        return self.position

    def seek(self, offset: int, whence: int = io.SEEK_SET) -> int:
        target = self.position + offset if whence == io.SEEK_CUR else offset
        if whence not in (io.SEEK_SET, io.SEEK_CUR) or target < 0:
            raise io.UnsupportedOperation("unsupported TAR inspection seek")
        if target < self.position:
            self.source.seek(target)
            self.position = target
        while self.position < target:
            if not self.read(min(CHUNK_SIZE, target - self.position)):
                break
        return self.position


def _tar_decoder(raw, magic: bytes, fmt: ArchiveFormat | None):
    if magic.startswith(b"\x1f\x8b"):
        return gzip.GzipFile(fileobj=raw, mode="rb")
    if magic.startswith(b"BZh"):
        return bz2.BZ2File(raw, "rb")
    if magic.startswith(b"\xfd7zXZ\x00") or fmt is ArchiveFormat.LZMA:
        return lzma.LZMAFile(raw, "rb")
    if magic.startswith(b"\x28\xb5\x2f\xfd"):
        try:
            zstd = __import__("compression.zstd", fromlist=["open"])
        except ImportError:
            raise tarfile.ReadError("zstd compression is not available") from None
        return zstd.open(raw, "rb")
    return raw


@contextmanager
def _inspection_tar_stream(path: Path, fmt: ArchiveFormat | None):
    with ExitStack() as stack:
        raw = stack.enter_context(open(path, "rb"))
        magic = raw.read(6)
        raw.seek(0)
        source = _tar_decoder(raw, magic, fmt)
        if source is not raw:
            stack.enter_context(source)
        yield _TarInspectionReader(source, path)


class NativeBackend:
    """Standard-library ZIP and TAR containers, with bounded member I/O."""

    name = "native"
    read_formats = {ArchiveFormat.ZIP, ArchiveFormat.ZIPX, *_TAR_WRITE_MODE}
    write_formats = {ArchiveFormat.ZIP, *_TAR_WRITE_MODE}

    @staticmethod
    def available() -> bool:
        return True

    def can_write(self, fmt: ArchiveFormat) -> bool:
        return fmt in self.write_formats

    def can_read(self, path: Path) -> bool:
        fmt = _detect_by_magic(path) or _extension_format(path)
        if fmt in _TAR_WRITE_MODE:
            return True
        if fmt in (ArchiveFormat.ZIP, ArchiveFormat.ZIPX):
            try:
                with zipfile.ZipFile(path) as zf:
                    return all(i.compress_type in _native_zip_methods() for i in zf.infolist())
            except zipfile.BadZipFile as exc:
                # A tolerant fallback may read local records from a truncated
                # ZIP while silently accepting its missing central directory.
                raise ArchiveError(f"invalid ZIP structure: {exc}") from exc
            except PermissionError:
                raise
            except OSError:
                return False
        return False

    def inspect(self, path: Path, password=None) -> ArchiveInspection:
        fmt = _detect_by_magic(path) or _extension_format(path)
        if fmt in (ArchiveFormat.ZIP, ArchiveFormat.ZIPX):
            with zipfile.ZipFile(path) as zf:
                infos = zf.infolist()
                return ArchiveInspection([_zip_entry(i) for i in infos],
                                         {"encrypted": any(i.flag_bits & 1 for i in infos)})
        if password is not None:
            raise ArchiveError(_TAR_PASSWORD_MESSAGE)
        with (
            _inspection_tar_stream(path, fmt) as source,
            tarfile.open(fileobj=source, mode="r:") as tf,
        ):
            entries = [_tar_entry(member) for member in tf.getmembers()]
            source.walker.finish()
            return ArchiveInspection(entries, {"encrypted": False})

    def list_entries(self, path: Path, password=None) -> list[ArchiveEntry]:
        return self.inspect(path, password).entries

    def metadata(self, path: Path, password=None) -> dict:
        return self.inspect(path, password).metadata

    def test(self, path: Path, inspection: ArchiveInspection, progress: ProgressSink,
             password=None) -> int:
        fmt = detect_format(path)
        if fmt in (ArchiveFormat.ZIP, ArchiveFormat.ZIPX):
            return self._test_zip(path, progress, password)
        if password is not None:
            raise ArchiveError(_TAR_PASSWORD_MESSAGE)
        return self._test_tar(path, progress)

    @staticmethod
    def _test_zip(path: Path, progress: ProgressSink, password=None) -> int:
        total = 0
        with zipfile.ZipFile(path) as archive:
            for info in archive.infolist():
                entry = _zip_entry(info)
                progress.item(entry.name)
                if entry.is_dir or entry.is_special:
                    continue
                try:
                    with archive.open(info, pwd=_password_bytes(password)) as source:
                        total += _test_chunks(entry, _read_chunks(source), progress)
                except ArchiveError:
                    raise
                except Exception as exc:
                    raise ArchiveError(f"member {entry.name!r}: {exc}") from exc
        return total

    @staticmethod
    def _test_tar(path: Path, progress: ProgressSink) -> int:
        total = 0
        last = path.name
        with tarfile.open(path, "r:*") as archive:
            for member in archive:
                entry = _tar_entry(member)
                last = entry.name
                progress.item(entry.name)
                if not member.isfile():
                    continue
                try:
                    source = archive.extractfile(member)
                    if source is None:
                        raise ArchiveError(f"unreadable member: {entry.name!r}")
                    with source:
                        total += _test_chunks(entry, _read_chunks(source), progress)
                except ArchiveError:
                    raise
                except Exception as exc:
                    raise ArchiveError(f"member {entry.name!r}: {exc}") from exc
            try:
                _consume_tar_trailer(archive)
            except Exception as exc:
                raise ArchiveError(f"member {last!r}, compressed TAR trailer: {exc}") from exc
        return total

    def create(self, archive_path, items, fmt, compresslevel, symlinks,
               report, progress, password=None) -> None:
        if password is not None:
            raise ArchiveError(f"password-protected {fmt.value} creation is not supported by the native backend")
        if fmt is ArchiveFormat.ZIP:
            self._write_zip(archive_path, items, compresslevel, symlinks, report, progress)
        else:
            self._write_tar(archive_path, items, fmt, compresslevel, symlinks, report, progress)

    def extract(self, archive_path, ctx: _ExtractContext, password=None) -> None:
        fmt = _detect_by_magic(archive_path) or _extension_format(archive_path)
        if fmt in (ArchiveFormat.ZIP, ArchiveFormat.ZIPX):
            self._extract_zip(archive_path, ctx, password)
        else:
            if password is not None:
                raise ArchiveError(_TAR_PASSWORD_MESSAGE)
            self._extract_tar(archive_path, ctx)

    # -- TAR creation ---------------------------------------------------- #

    def _write_tar(self, archive_path, items, fmt, compresslevel,
                   symlinks, report: CreateReport,
                   progress: ProgressSink) -> None:
        mode: _TarWriteMode = _TAR_WRITE_MODE[fmt]

        kwargs: dict = {
            "format": tarfile.PAX_FORMAT,
            "dereference": symlinks == "follow",
        }
        kwargs.update(_tar_compress_kwargs(fmt, compresslevel))

        with tarfile.open(archive_path, mode=mode, **kwargs) as tf:
            for fs_path, arcname in items:
                progress.item(arcname)
                self._add_to_tar(tf, fs_path, arcname, report, progress)

    @staticmethod
    def _add_to_tar(tf, fs_path: Path, arcname: str,
                    report: CreateReport, progress: ProgressSink) -> None:
        try:
            ti = tf.gettarinfo(str(fs_path), arcname=arcname)
        except OSError as exc:
            report.record_skip(fs_path, exc.strerror or str(exc))
            return
        if ti is None:
            report.skipped.append(arcname)
            return

        if ti.issym() or ti.islnk():
            tf.addfile(ti)
            report.symlinks += 1
        elif ti.isdir():
            tf.addfile(ti)
            report.directories += 1
        elif ti.isreg():
            if not NativeBackend._tar_add_regular_file(tf, fs_path, ti, report, progress):
                return
        else:
            tf.addfile(ti)
        report.included_inputs += 1

    @staticmethod
    def _tar_add_regular_file(tf, fs_path: Path, ti,
                              report: CreateReport, progress: ProgressSink) -> bool:
        try:
            fh = open(fs_path, "rb")
        except OSError as exc:
            # gettarinfo caches the inode before payload opening. A later
            # alias must not become a hardlink to this omitted member.
            for inode, name in tf.inodes.copy().items():
                if name == ti.name:
                    del tf.inodes[inode]
            report.record_skip(fs_path, exc.strerror or str(exc))
            return False
        with fh:
            reader = _ProgressReader(fh, progress.chunk)
            tf.addfile(ti, fileobj=reader)
        report.files += 1
        report.bytes_in += ti.size
        return True

    # -- ZIP creation ---------------------------------------------------- #

    def _write_zip(self, archive_path, items, compresslevel,
                   symlinks, report: CreateReport,
                   progress: ProgressSink) -> None:
        kwargs = {}
        if compresslevel is not None:
            kwargs["compresslevel"] = compresslevel

        with zipfile.ZipFile(
            archive_path, "w", zipfile.ZIP_DEFLATED, allowZip64=True, **kwargs
        ) as zf:
            for fs_path, arcname in items:
                progress.item(arcname)
                self._add_to_zip(
                    zf, fs_path, arcname, symlinks, report, progress
                )

    def _add_to_zip(self, zf, fs_path: Path, arcname: str,
                    symlinks, report: CreateReport,
                    progress: ProgressSink) -> None:
        try:
            st = os.stat(fs_path) if symlinks == "follow" else fs_path.lstat()
        except OSError as exc:
            report.record_skip(fs_path, exc.strerror or str(exc))
            return
        if stat.S_ISLNK(st.st_mode):
            self._zip_add_symlink(zf, fs_path, arcname, st, symlinks, report)
        elif stat.S_ISDIR(st.st_mode):
            self._zip_add_dir(zf, arcname, st, report)
        else:
            self._zip_add_file(zf, fs_path, arcname, st, report, progress)

    @staticmethod
    def _zip_add_symlink(zf, fs_path, arcname, st, symlinks,
                         report: CreateReport) -> None:
        if symlinks == "skip":
            report.skipped.append(arcname)
            return
        zi = zipfile.ZipInfo(arcname, date_time=_zip_datetime(st.st_mtime))
        zi.create_system = 3
        zi.external_attr = (stat.S_IFLNK | 0o777) << 16
        zi.compress_type = zipfile.ZIP_STORED
        try:
            target = os.readlink(fs_path)
        except OSError as exc:
            report.record_skip(fs_path, exc.strerror or str(exc))
            return
        zf.writestr(zi, target)
        report.symlinks += 1
        report.included_inputs += 1

    @staticmethod
    def _zip_add_dir(zf, arcname, st, report: CreateReport) -> None:
        zi = zipfile.ZipInfo(
            arcname.rstrip("/") + "/",
            date_time=_zip_datetime(st.st_mtime),
        )
        zi.create_system = 3
        zi.external_attr = (stat.S_IFDIR | 0o755) << 16
        zi.compress_type = zipfile.ZIP_STORED
        zf.writestr(zi, b"")
        report.directories += 1
        report.included_inputs += 1

    @staticmethod
    def _zip_add_file(zf, fs_path, arcname, st, report: CreateReport,
                      progress: ProgressSink) -> None:
        zi = zipfile.ZipInfo(arcname, date_time=_zip_datetime(st.st_mtime))
        zi.create_system = 3
        zi.external_attr = (st.st_mode & 0xFFFF) << 16
        zi.compress_type = zipfile.ZIP_DEFLATED
        # Python 3.13 made this setting public. Older supported runtimes
        # require the equivalent private slot for streamed ZipInfo writes.
        level_attribute = "compress_level" if hasattr(zi, "compress_level") else "_compresslevel"
        setattr(zi, level_attribute, zf.compresslevel)
        zi.file_size = st.st_size
        try:
            source = open(fs_path, "rb")
        except OSError as exc:
            report.record_skip(fs_path, exc.strerror or str(exc))
            return
        with source as src, zf.open(zi, "w", force_zip64=st.st_size >= zipfile.ZIP64_LIMIT) as dst:
            while True:
                buf = src.read(CHUNK_SIZE)
                if not buf:
                    break
                dst.write(buf)
                progress.chunk(len(buf))
        report.files += 1
        report.bytes_in += st.st_size
        report.included_inputs += 1

    # ------------------------------------------------------------------ #
    #  Extraction
    # ------------------------------------------------------------------ #

    # -- ZIP extraction -------------------------------------------------- #

    def _extract_zip(self, archive_path, ctx: _ExtractContext, password=None) -> None:
        with zipfile.ZipFile(archive_path) as zf:
            infos = [i for i in zf.infolist() if _selected(i.filename, ctx.members)]
            for info in infos:
                _resolve_member(ctx.dest_real, info.filename, ctx.strip)
            total_bytes = sum(i.file_size for i in infos if not i.is_dir()
                              and not stat.S_ISLNK(i.external_attr >> 16))
            ctx.progress.start(total_bytes, len(infos))
            for info in infos:
                ctx.progress.item(info.filename)
                self._extract_zip_member(zf, info, ctx, password)

    def _extract_zip_member(self, zf, info: zipfile.ZipInfo,
                            ctx: _ExtractContext, password=None) -> None:
        target = _resolve_member(ctx.dest_real, info.filename, ctx.strip)
        if target is None:
            return

        mode = info.external_attr >> 16
        if _zip_entry(info).is_special:
            ctx.report.skipped.append(info.filename)
            return
        if stat.S_ISLNK(mode):
            self._extract_zip_symlink(zf, info, target, ctx, password)
            return
        if info.is_dir() or stat.S_ISDIR(mode):
            self._extract_zip_dir(info, target, mode, ctx)
            return
        self._extract_zip_file(zf, info, target, mode, ctx, password)

    @staticmethod
    def _extract_zip_symlink(zf, info, target, ctx: _ExtractContext, password=None) -> None:
        if ctx.symlinks == "skip":
            ctx.report.skipped.append(info.filename)
            return
        if info.file_size > 65536:
            raise UnsafeArchiveError(f"symlink target is too large: {info.filename!r}")
        payload = zf.read(info, pwd=_password_bytes(password))
        ctx.budget.consume(_zip_entry(info), 0, len(payload))
        link_target = payload.decode("utf-8", "surrogateescape")
        _prepare_target(ctx.dest_real, target)
        if _make_symlink(ctx.dest_real, target, link_target, ctx.overwrite):
            ctx.report.symlinks += 1
        else:
            ctx.report.skipped.append(info.filename)

    @staticmethod
    def _extract_zip_dir(info, target, mode, ctx: _ExtractContext) -> None:
        _extract_entry(ctx, _zip_entry(info))

    @staticmethod
    def _extract_zip_file(zf, info, target, mode, ctx: _ExtractContext, password=None) -> None:
        def chunks():
            with zf.open(info, pwd=_password_bytes(password)) as src:
                yield from iter(lambda: src.read(CHUNK_SIZE), b'')
        _extract_entry(ctx, _zip_entry(info), chunks=chunks())

    # -- TAR extraction -------------------------------------------------- #

    def _extract_tar(self, archive_path, ctx: _ExtractContext) -> None:
        with tarfile.open(archive_path, "r:*") as tf:
            members = [m for m in tf.getmembers() if _selected(m.name, ctx.members)]
            for member in members:
                # Direct backend callers also need validation before any writes.
                _clean_parts(member.name)
                if member.islnk():
                    _clean_parts(member.linkname)
            total_bytes = sum(m.size for m in members if m.isfile())
            ctx.progress.start(total_bytes, len(members))

            for member in members:
                ctx.progress.item(member.name)
                self._extract_tar_member(tf, member, ctx)
            _consume_tar_trailer(tf)

    def _extract_tar_member(self, tf, member: tarfile.TarInfo,
                            ctx: _ExtractContext) -> None:
        if member.isfile():
            self._extract_tar_file(tf, member, ctx)
            return
        target = _resolve_member(ctx.dest_real, member.name, ctx.strip)
        if target is None:
            return

        if member.isdir():
            self._extract_tar_dir(member, target, ctx)
            return
        if member.issym():
            self._extract_tar_symlink(member, target, ctx)
            return
        if member.islnk():
            self._extract_tar_hardlink(member, target, ctx)
            return
        ctx.report.skipped.append(member.name)

    @staticmethod
    def _extract_tar_dir(member, target, ctx: _ExtractContext) -> None:
        _extract_entry(ctx, _tar_entry(member))

    @staticmethod
    def _extract_tar_symlink(member, target, ctx: _ExtractContext) -> None:
        if ctx.symlinks == "skip":
            ctx.report.skipped.append(member.name)
            return
        _prepare_target(ctx.dest_real, target)
        if _make_symlink(ctx.dest_real, target, member.linkname, ctx.overwrite):
            ctx.report.symlinks += 1
        else:
            ctx.report.skipped.append(member.name)

    @staticmethod
    def _extract_tar_hardlink(member, target, ctx: _ExtractContext) -> None:
        _extract_entry(ctx, _tar_entry(member), hardlink=member.linkname)

    @staticmethod
    def _extract_tar_file(tf, member, ctx: _ExtractContext) -> None:
        def chunks():
            src = tf.extractfile(member)
            if src is None:
                raise ArchiveError(f"unreadable archive member: {member.name!r}")
            with src:
                yield from iter(lambda: src.read(CHUNK_SIZE), b'')
        _extract_entry(ctx, _tar_entry(member), chunks=chunks())


# --------------------------------------------------------------------------- #
#  Entry conversion
# --------------------------------------------------------------------------- #

def _zip_entry(info: zipfile.ZipInfo) -> ArchiveEntry:
    mode = info.external_attr >> 16
    return ArchiveEntry(
        name=info.orig_filename,
        size=info.file_size,
        compressed_size=info.compress_size,
        is_dir=info.is_dir() or stat.S_ISDIR(mode),
        is_symlink=stat.S_ISLNK(mode),
        is_special=bool(stat.S_IFMT(mode)) and not (stat.S_ISREG(mode) or stat.S_ISDIR(mode) or stat.S_ISLNK(mode)),
        mode=stat.S_IMODE(mode) if mode else None,
        mtime=_zip_mtime(info),
    )


def _tar_entry(member: tarfile.TarInfo) -> ArchiveEntry:
    return ArchiveEntry(
        name=member.name,
        size=member.size,
        is_dir=member.isdir(),
        is_symlink=member.issym(),
        is_hardlink=member.islnk(),
        is_special=not (member.isreg() or member.isdir() or member.issym() or member.islnk()),
        link_target=member.linkname or None,
        mode=stat.S_IMODE(member.mode),
        mtime=float(member.mtime),
    )


def _consume_tar_trailer(archive: tarfile.TarFile) -> None:
    # TAR's end marker can precede the compression trailer. Read to decoder EOF
    # to validate that trailer before accepting or publishing the payload.
    if isinstance(archive.fileobj, (gzip.GzipFile, bz2.BZ2File, lzma.LZMAFile)):
        while archive.fileobj.read(CHUNK_SIZE):
            # Remaining decoded TAR padding is intentionally discarded.
            pass


def _read_chunks(source) -> Iterable[bytes]:
    while True:
        chunk = source.read(CHUNK_SIZE)
        if not chunk:
            return
        yield chunk


def _test_chunks(entry: ArchiveEntry, chunks: Iterable[bytes], progress: ProgressSink) -> int:
    """Consume bounded payload chunks and validate size and stored link targets."""
    count = 0
    link = bytearray() if entry.is_symlink else None
    try:
        for chunk in chunks:
            count += len(chunk)
            progress.chunk(len(chunk))
            if link is not None:
                if count > 65536:
                    raise UnsafeArchiveError(f"symlink target is too large: {entry.name!r}")
                link.extend(chunk)
        if entry.size_known and count != entry.size:
            raise ArchiveError(f"member {entry.name!r}: expected {entry.size} bytes, read {count}")
        if link is not None:
            from dataclasses import replace
            _validate_structure([replace(entry, link_target=link.decode("utf-8", "surrogateescape"))])
        return count
    except ArchiveError:
        raise
    except Exception as exc:
        raise ArchiveError(f"member {entry.name!r}: {exc}") from exc

# --------------------------------------------------------------------------- #
#  Standalone compression streams
# --------------------------------------------------------------------------- #

class StreamBackend:
    """Single-file GZIP, BZIP2, XZ and LZMA-alone streams."""

    name = "native-stream"
    read_formats = {ArchiveFormat.GZIP, ArchiveFormat.BZIP2,
                    ArchiveFormat.XZ, ArchiveFormat.LZMA}
    write_formats = set(read_formats)

    @staticmethod
    def available() -> bool:
        return True

    def can_write(self, fmt: ArchiveFormat) -> bool:
        return fmt in self.write_formats

    def can_read(self, path: Path) -> bool:
        return (_detect_by_magic(path) or _extension_format(path)) in self.read_formats

    @staticmethod
    def validate_sources(sources, symlinks: str,
                         skip_errors: list[CreateSkip] | None = None) -> bool:
        if len(sources) != 1:
            raise ArchiveError("standalone compression requires exactly one regular file; use a TAR variant for multiple files or directories")
        source = Path(sources[0])
        if not _require_source(source, skip_errors):
            return False
        mode = _create_source_mode(source, symlinks, skip_errors)
        if mode is None:
            return False
        if not stat.S_ISREG(mode):
            raise ArchiveError("standalone compression requires one regular file; directories and stored symlinks are unsupported")
        return True

    @staticmethod
    def _open(path, fmt: ArchiveFormat, mode: str, level=None):
        if fmt is ArchiveFormat.GZIP:
            return gzip.open(path, mode, compresslevel=9 if level is None else level)
        if fmt is ArchiveFormat.BZIP2:
            return bz2.open(path, mode, compresslevel=9 if level is None else max(1, level))
        container = lzma.FORMAT_ALONE if fmt is ArchiveFormat.LZMA else lzma.FORMAT_XZ
        preset = None
        if "w" in mode:
            preset = 6 if level is None else level
        return lzma.open(path, mode, format=container, preset=preset)

    @staticmethod
    def _name(path: Path) -> str:
        name = path.name
        # Do not honor attacker-controlled GZIP header filenames.
        for suffix in (".gzip", ".bzip2", ".lzma", ".bz2", ".gz", ".xz"):
            if name.lower().endswith(suffix):
                return name[:-len(suffix)] or "decompressed"
        return name + ".out"

    def inspect(self, path: Path, password=None, *, streaming: bool = False) -> ArchiveInspection:
        if password is not None:
            raise ArchiveError(_STREAM_PASSWORD_MESSAGE)
        fmt = detect_format(path)
        size = 0
        if not streaming:
            with self._open(path, fmt, "rb") as src:
                while True:
                    buf = src.read(CHUNK_SIZE)
                    if not buf:
                        break
                    size += len(buf)
        return ArchiveInspection([ArchiveEntry(self._name(path), size=size,
            compressed_size=path.stat().st_size, size_known=not streaming)], {"encrypted": False})

    def list_entries(self, path: Path, password=None) -> list[ArchiveEntry]:
        return self.inspect(path, password).entries

    def metadata(self, path: Path, password=None) -> dict:
        return self.inspect(path, password).metadata

    def test(self, path: Path, inspection: ArchiveInspection, progress: ProgressSink,
             password=None) -> int:
        if password is not None:
            raise ArchiveError(_STREAM_PASSWORD_MESSAGE)
        entry = inspection.entries[0]
        progress.item(entry.name)
        try:
            with self._open(path, detect_format(path), "rb") as source:
                return _test_chunks(entry, _read_chunks(source), progress)
        except ArchiveError:
            raise
        except Exception as exc:
            raise ArchiveError(f"member {entry.name!r}: {exc}") from exc

    def create(self, archive_path, items, fmt, compresslevel, symlinks,
               report, progress, password=None) -> None:
        if password is not None:
            raise ArchiveError(_STREAM_PASSWORD_MESSAGE)
        if len(items) != 1:
            raise ArchiveError("standalone compression requires exactly one regular file")
        source, name = items[0]
        mode = _create_source_mode(source, symlinks, report.skip_errors)
        if mode is None:
            report.accidental_skips = len(report.skip_errors)
            return
        if not stat.S_ISREG(mode):
            raise ArchiveError("standalone compression requires exactly one regular file")
        progress.item(name)
        with source.open("rb") as src, self._open(archive_path, fmt, "wb", compresslevel) as dst:
            while True:
                buf = src.read(CHUNK_SIZE)
                if not buf:
                    break
                dst.write(buf)
                progress.chunk(len(buf))
                report.bytes_in += len(buf)
        report.files += 1
        report.included_inputs += 1

    def extract(self, archive_path, ctx: _ExtractContext, password=None) -> None:
        if password is not None:
            raise ArchiveError(_STREAM_PASSWORD_MESSAGE)
        # Unknown decoded size avoids a redundant unbounded preflight decode.
        inspection = ctx.inspection or self.inspect(archive_path, password, streaming=True)
        entry = inspection.entries[0]
        if not _selected(entry.name, ctx.members):
            ctx.progress.start(0, 0)
            return
        _resolve_member(ctx.dest_real, entry.name, ctx.strip)
        ctx.progress.start(entry.size, 1)
        ctx.progress.item(entry.name)
        fmt = detect_format(archive_path)
        with self._open(archive_path, fmt, "rb") as src:
            _extract_entry(ctx, entry, chunks=iter(lambda: src.read(CHUNK_SIZE), b""))


# --------------------------------------------------------------------------- #
#  Common archive lifecycle
# --------------------------------------------------------------------------- #

def _backends() -> list[ArchiveBackend]:
    backends = [NativeBackend(), StreamBackend()]
    try:
        from snug_ext import LibarchiveBackend, SevenZipBackend
    except ImportError:
        return backends
    # py7zr exposes reliable password support and creation for 7z.
    backends.extend((SevenZipBackend(), LibarchiveBackend()))
    return backends


_BACKEND_HINTS = {
    ArchiveFormat.SEVEN_ZIP: "7z support requires the py7zr or libarchive backend (install snug-archives[7z] or snug-archives[extended])",
}


def _backend_error(fmt: ArchiveFormat, *, writing: bool) -> FormatError:
    if writing:
        if fmt is ArchiveFormat.SEVEN_ZIP:
            return FormatError("7z creation requires the py7zr backend (install snug-archives[7z])")
        if fmt in {ArchiveFormat.RAR, ArchiveFormat.RAR5, ArchiveFormat.ZIPX,
                   ArchiveFormat.CAB, ArchiveFormat.ISO, ArchiveFormat.LHA,
                   ArchiveFormat.LZH, ArchiveFormat.RPM, ArchiveFormat.DEB,
                   ArchiveFormat.XAR, ArchiveFormat.WARC}:
            return FormatError(f"{fmt.value} creation is not supported; choose a writable format")
        return FormatError(f"{fmt.value} creation requires an available backend that supports it")
    return FormatError(_BACKEND_HINTS.get(fmt, f"{fmt.value} support requires the libarchive backend (install snug-archives[extended])"))


@contextmanager
def _defer_staging_sigint():
    """Keep SIGINT from losing a newly opened descriptor before ownership is recorded."""
    if threading.current_thread() is not threading.main_thread():
        yield
        return
    previous = signal.getsignal(signal.SIGINT)
    if previous == signal.SIG_IGN:
        yield
        return
    pending: list[tuple[int, FrameType | None]] = []

    def defer(number: int, frame: FrameType | None) -> None:
        if not pending:
            pending.append((number, frame))

    signal.signal(signal.SIGINT, defer)
    try:
        yield
    finally:
        signal.signal(signal.SIGINT, previous)
        if pending:
            if callable(previous):
                previous(*pending[0])
            else:
                os.kill(os.getpid(), signal.SIGINT)


def _abort_create_staging(created: tuple[int, str] | None,
                          identity: os.stat_result | None, closed: bool) -> None:
    """Remove the acquired inode only; an unrelated replacement must survive."""
    if created is None:
        return
    fd, name = created
    if not closed:
        try:
            opened = os.fstat(fd)
            identity = identity or opened
            if (opened.st_dev, opened.st_ino) == (identity.st_dev, identity.st_ino):
                os.close(fd)
        except OSError:
            pass
    if identity is None:
        return
    try:
        current = os.stat(name, follow_symlinks=False)
        if (current.st_dev, current.st_ino) == (identity.st_dev, identity.st_ino):
            Path(name).unlink()
    except OSError:
        pass


@contextmanager
def _create_staging_file(archive_path: Path):
    created: tuple[int, str] | None = None
    identity: os.stat_result | None = None
    closed = False
    try:
        with _defer_staging_sigint():
            created = tempfile.mkstemp(prefix=f".{archive_path.name}.", suffix=".part",
                                       dir=str(archive_path.parent))
            identity = os.fstat(created[0])
            path = Path(created[1])
            os.close(created[0])
            closed = True
        yield path
    except BaseException:
        _abort_create_staging(created, identity, closed)
        raise


def _validate_create_sources(backend: ArchiveBackend, sources, symlinks: str,
                             report: CreateReport, existing_output: bool) -> None:
    if not isinstance(backend, StreamBackend):
        return
    if backend.validate_sources(sources, symlinks, report.skip_errors):
        return
    report.accidental_skips = len(report.skip_errors)
    raise CreateError(
        f"cannot create archive {report.archive}: no inputs could be included; "
        "inputs were skipped because of an error; no archive was created",
        report, preserved_existing=existing_output,
    )


class ArchiveEngine:
    """Select a backend while preserving atomic creation and shared safety."""

    def __init__(self, backends: Sequence[ArchiveBackend] | None = None) -> None:
        self.backends = list(backends) if backends is not None else _backends()

    def writable_formats(self) -> list[ArchiveFormat]:
        return [fmt for fmt in ArchiveFormat
                if any(backend.available() and backend.can_write(fmt)
                       for backend in self.backends)]

    def _read_backend(self, path: Path, fmt: ArchiveFormat) -> ArchiveBackend:
        candidates = [b for b in self.backends if fmt in b.read_formats and b.available()]
        for backend in candidates:
            if backend.can_read(path):
                return backend
        if candidates:
            raise FormatError(f"the installed backend cannot read this {fmt.value} archive or its compression method")
        raise _backend_error(fmt, writing=False)

    def _write_backend(self, fmt: ArchiveFormat) -> ArchiveBackend:
        for backend in self.backends:
            if backend.available() and backend.can_write(fmt):
                return backend
        raise _backend_error(fmt, writing=True)

    @staticmethod
    def _resolve_format(fmt, archive_path: Path, *, for_write: bool) -> ArchiveFormat:
        if fmt is None:
            return detect_format(archive_path, for_write=for_write)
        return _normalize_format(fmt)

    @staticmethod
    def _archive_path(archive) -> Path:
        path = Path(archive)
        if not path.is_file():
            raise ArchiveError(f"no such archive: {path}")
        return path

    @contextmanager
    def _operation(self):
        try:
            yield
        except ArchiveError:
            raise
        except (OSError, EOFError, RuntimeError,
                zipfile.BadZipFile, tarfile.TarError, lzma.LZMAError, zlib.error) as exc:
            raise ArchiveError(str(exc)) from exc

    def inspect(self, archive, password=None) -> ArchiveInspection:
        path = self._archive_path(archive)
        with self._operation():
            fmt = detect_format(path)
            return self._read_backend(path, fmt).inspect(path, password=password)

    def list_entries(self, archive, password=None) -> list[ArchiveEntry]:
        return self.inspect(archive, password).entries

    def info(self, archive, password=None) -> dict:
        path = self._archive_path(archive)
        with self._operation():
            fmt = detect_format(path)
            backend = self._read_backend(path, fmt)
            inspection = backend.inspect(path, password=password)
            entries = inspection.entries
            info = {
                "path": str(path), "format": fmt.value, "backend": backend.name,
                "archive_size": path.stat().st_size, "entries": len(entries),
                "files": sum(1 for e in entries if not e.is_dir and not e.is_symlink and not e.is_special),
                "directories": sum(1 for e in entries if e.is_dir),
                "symlinks": sum(1 for e in entries if e.is_symlink),
                "uncompressed_size": sum(e.size for e in entries if not e.is_dir),
                "can_extract": True,
                "can_create": any(b.available() and b.can_write(fmt) for b in self.backends),
            }
            # Backends supply only metadata actually established by their APIs.
            info.update({key: value for key, value in inspection.metadata.items()
                         if key not in info})
            return info

    @staticmethod
    def _inspect_stream(backend: StreamBackend, path: Path, password=None) -> ArchiveInspection:
        return backend.inspect(path, password, streaming=True)

    def test(self, archive, *, password=None, progress: ProgressSink | None = None) -> TestReport:
        path = self._archive_path(archive)
        progress = progress or NullProgress()
        start = time.monotonic()
        with self._operation():
            fmt = detect_format(path)
            backend = self._read_backend(path, fmt)
            inspection = (self._inspect_stream(backend, path, password) if isinstance(backend, StreamBackend)
                          else backend.inspect(path, password=password))
            entries = inspection.entries
            _validate_structure(entries)
            if fmt in _TAR_WRITE_MODE:
                _validate_tar_hardlinks(entries)
            payload = [entry for entry in entries if not (entry.is_dir or entry.is_hardlink or entry.is_special)]
            progress.start(sum(entry.size for entry in payload) if all(entry.size_known for entry in payload) else 0,
                           len(entries))
            report = TestReport(path, fmt, entries=len(entries),
                files=sum(1 for entry in payload if not entry.is_symlink))
            report.bytes_read = backend.test(path, inspection, progress, password=password)
            report.elapsed = time.monotonic() - start
            progress.done()
            return report

    @staticmethod
    def _collect_items(sources, *, root, symlinks: str, archive_real: str,
                       skip_errors: list[CreateSkip] | None = None):
        items = list(_iter_items(sources, root=root, symlinks=symlinks,
                                 archive_real=archive_real, skip_errors=skip_errors))
        total_bytes = sum(_file_size(p, follow=symlinks == "follow") for p, _ in items)
        return items, total_bytes

    @staticmethod
    def _publish_created_archive(tmp_path: Path, archive_path: Path,
                                 report: CreateReport, existing_output: bool):
        if report.accidental_skips:
            if not report.included_inputs:
                raise CreateError(
                    f"cannot create archive {archive_path}: no inputs could be included; "
                    "inputs were skipped because of an error; no archive was created", report,
                    preserved_existing=existing_output,
                )
            if os.path.lexists(archive_path):
                raise CreateError(
                    f"cannot replace archive {archive_path}: inputs were skipped "
                    "because of an error; the existing archive was preserved", report,
                    preserved_existing=True,
                )
            try:
                # Link publication is exclusive: an output appearing
                # after the existence check must also be preserved.
                os.link(tmp_path, archive_path)
            except FileExistsError as exc:
                raise CreateError(
                    f"cannot replace archive {archive_path}: inputs were skipped "
                    "because of an error; the existing archive was preserved", report,
                    preserved_existing=True,
                ) from exc
            try:
                tmp_path.unlink()
            except OSError as exc:
                report.cleanup_warning = (
                    f"could not remove temporary archive {tmp_path}: {exc.strerror or str(exc)}"
                )
        else:
            os.replace(tmp_path, archive_path)

    def create(self, archive, sources: Iterable[str | os.PathLike[str]], *,
               fmt: ArchiveFormat | str | None = None,
               root: str | os.PathLike[str] | None = None,
               compresslevel: int | None = None, symlinks: str = "store",
               progress: ProgressSink | None = None,
               precollected: (tuple[list[tuple[Path, str]], int]
                              | tuple[list[tuple[Path, str]], int, list[CreateSkip]]
                              | None) = None,
               password=None) -> CreateReport:
        if symlinks not in ("store", "follow", "skip"):
            raise ValueError("symlinks must be 'store', 'follow' or 'skip'")
        if compresslevel is not None and not 0 <= compresslevel <= 9:
            raise ValueError("compresslevel must be between 0 and 9")
        progress = progress or NullProgress()
        archive_path = Path(archive)
        fmt = self._resolve_format(fmt, archive_path, for_write=True)
        backend = self._write_backend(fmt)
        sources = list(sources)
        archive_real = os.path.realpath(archive_path)
        with self._operation():
            report = CreateReport(archive=archive_path, format=fmt)
            existing_output = os.path.lexists(archive_path)
            try:
                _validate_create_sources(backend, sources, symlinks, report, existing_output)
                if precollected is not None:
                    items, total_bytes = precollected[:2]
                    if len(precollected) == 3:
                        report.skip_errors.extend(precollected[2])
                else:
                    items, total_bytes = self._collect_items(
                        sources, root=root, symlinks=symlinks, archive_real=archive_real,
                        skip_errors=report.skip_errors)
                report.accidental_skips = len(report.skip_errors)
                archive_path.parent.mkdir(parents=True, exist_ok=True)
                progress.start(total_bytes, len(items))
                start = time.monotonic()
                with _create_staging_file(archive_path) as tmp_path:
                    backend.create(tmp_path, items, fmt, compresslevel, symlinks,
                                   report, progress, password=password)
                    self._publish_created_archive(tmp_path, archive_path, report, existing_output)
            except BaseException as exc:
                report.accidental_skips = len(report.skip_errors)
                if report.accidental_skips and isinstance(exc, Exception) and not isinstance(exc, CreateError):
                    raise CreateError(
                        str(exc), report, preserved_existing=existing_output,
                    ) from exc
                raise
            report.elapsed = time.monotonic() - start
            report.entries = report.files + report.directories + report.symlinks
            report.bytes_out = archive_path.stat().st_size
            progress.done()
            return report

    def extract(self, archive, destination=".", *,
                members: Sequence[str] | Callable[[str], bool] | None = None,
                overwrite: bool = True, preserve_metadata: bool = True,
                symlinks: str = "store", strip_components: int = 0,
                progress: ProgressSink | None = None, password=None,
                limits: ExtractionLimits | None = None) -> ExtractReport:
        if symlinks not in ("store", "skip"):
            raise ValueError("symlinks must be 'store' or 'skip'")
        if strip_components < 0:
            raise ValueError("strip_components must be >= 0")
        path = self._archive_path(archive)
        progress = progress or NullProgress()
        with self._operation():
            fmt = detect_format(path)
            backend = self._read_backend(path, fmt)
            selected_members = set(members) if isinstance(members, (list, tuple, set, frozenset)) else members
            budget = _ExtractionBudget(limits)
            if isinstance(backend, StreamBackend):
                inspection = self._inspect_stream(backend, path, password)
            else:
                inspection = backend.inspect(path, password=password)
            entries = inspection.entries
            _validate_structure(entries, selected_members, strip_components, symlinks=symlinks)
            hardlink_warnings = {}
            if fmt in _TAR_WRITE_MODE and any(entry.is_hardlink for entry in entries):
                _validate_tar_hardlinks(entries)
                hardlink_warnings = _omitted_hardlink_warnings(entries, selected_members, strip_components)
            budget.preflight([entry for entry in entries if _selected(entry.name, selected_members)])
            dest = Path(destination)
            dest.mkdir(parents=True, exist_ok=True)
            report = ExtractReport(archive=path, destination=dest)
            ctx = _ExtractContext(
                dest_real=Path(os.path.realpath(dest)),
                members=selected_members, budget=budget, inspection=inspection,
                overwrite=overwrite, preserve_metadata=preserve_metadata,
                symlinks=symlinks, strip=strip_components, report=report, progress=progress,
                hardlink_warnings=hardlink_warnings)
            start = time.monotonic()
            try:
                backend.extract(path, ctx, password=password)
                for output in ctx.pending_outputs:
                    output.commit()
                for entry, target, hardlink in ctx.deferred_hardlinks:
                    _commit_hardlink(ctx, entry, target, hardlink)
            finally:
                _abort_outputs(ctx.pending_outputs)
            for directory, mode, mtime in sorted(ctx.deferred_dirs,
                                                  key=lambda item: len(item[0].parts), reverse=True):
                _check_inside(ctx.dest_real, directory)
                if not directory.is_symlink() and directory.is_dir():
                    _apply_metadata(directory, mode, mtime, ctx.preserve_metadata)
            report.elapsed = time.monotonic() - start
            progress.done()
            return report
