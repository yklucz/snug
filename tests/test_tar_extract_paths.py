"""Native TAR path refactors retain pre-write validation and output policy."""

import io
import os
from pathlib import Path
import subprocess
import sys
import tarfile

import pytest

import snug_core as core


SCRIPT = Path(__file__).resolve().parents[1] / "snug.py"


def write_tar(path, entries):
    with tarfile.open(path, "w", format=tarfile.PAX_FORMAT) as archive:
        for name, kind, value in entries:
            member = tarfile.TarInfo(name)
            if kind == "directory":
                member.type = tarfile.DIRTYPE
            elif kind in {"symlink", "hardlink"}:
                member.type = tarfile.SYMTYPE if kind == "symlink" else tarfile.LNKTYPE
                member.linkname = value
            else:
                member.size = len(value)
            archive.addfile(member, io.BytesIO(value) if kind == "file" else None)
    return path


def extract(route, archive, destination, *, overwrite=True, strip=0):
    backend = core.NativeBackend()
    if route == "engine":
        return core.ArchiveEngine([backend]).extract(
            archive, destination, overwrite=overwrite, strip_components=strip)
    # Deliberately bypass ArchiveEngine inspection and structural preflight.
    destination.mkdir(parents=True, exist_ok=True)
    report = core.ExtractReport(archive, destination)
    ctx = core._ExtractContext(
        dest_real=Path(os.path.realpath(destination)), members=None,
        overwrite=overwrite, preserve_metadata=True, symlinks="store", strip=strip,
        report=report, progress=core.NullProgress())
    try:
        backend.extract(archive, ctx)
        for output in ctx.pending_outputs:
            output.commit()
    finally:
        core._abort_outputs(ctx.pending_outputs)
    return report


@pytest.mark.parametrize("route", ["engine", "direct"])
@pytest.mark.parametrize("early_kind", ["file", "directory", "symlink"])
@pytest.mark.parametrize("strip", [0, 9])
@pytest.mark.parametrize("name, message", [
    ("../escape", "path traversal in member: '../escape'"),
    ("/absolute", "absolute or invalid path in member: '/absolute'"),
    ("C:\\escape", "absolute or invalid path in member: 'C:/escape'"),
])
def test_late_unsafe_name_fails_before_any_output(route, early_kind, strip,
                                                name, message, tmp_path):
    value = b"payload" if early_kind == "file" else "safe-target"
    archive = write_tar(tmp_path / "late.tar", [
        ("early", early_kind, value), (name, "file", b"bad"),
    ])
    destination = tmp_path / "output"
    with pytest.raises(core.UnsafeArchiveError) as caught:
        extract(route, archive, destination, strip=strip)
    assert str(caught.value) == message
    assert not destination.exists() or list(destination.iterdir()) == []
    assert not (tmp_path / "escape").exists()


@pytest.mark.parametrize("route", ["engine", "direct"])
def test_late_unsafe_hardlink_target_prevents_earlier_output(route, tmp_path):
    archive = write_tar(tmp_path / "links.tar", [
        ("early", "directory", ""), ("late", "hardlink", "../outside"),
    ])
    destination = tmp_path / "output"
    with pytest.raises(core.UnsafeArchiveError) as caught:
        extract(route, archive, destination)
    expected = "path traversal in member: '../outside'"
    if route == "engine":
        expected = "unsafe hardlink 'late' -> '../outside': " + expected
    assert str(caught.value) == expected
    assert not destination.exists() or list(destination.iterdir()) == []


def test_cli_late_unsafe_name_keeps_exact_error_and_exit(tmp_path):
    archive = write_tar(tmp_path / "late.tar", [
        ("early", "file", b"good"), ("../escape", "file", b"bad"),
    ])
    destination = tmp_path / "output"
    result = subprocess.run(
        [sys.executable, "-B", str(SCRIPT), "extract", str(archive), "-C", str(destination), "-q"],
        env=dict(os.environ, SNUG_NO_UPDATE_CHECK="1", PYTHONDONTWRITEBYTECODE="1"),
        capture_output=True, text=True, timeout=15)
    assert result.returncode == 3
    assert result.stdout == ""
    assert result.stderr == (
        f"error: unsafe archive: archive {str(archive)!r}: "
        "path traversal in member: '../escape'; use an archive with safe member paths and link targets\n")
    assert not destination.exists()


@pytest.mark.parametrize("route", ["engine", "direct"])
@pytest.mark.parametrize("overwrite", [False, True])
@pytest.mark.parametrize("existing", ["absent", "file", "directory"])
def test_regular_target_policy_is_preserved(route, overwrite, existing, tmp_path):
    archive = write_tar(tmp_path / "target.tar", [("payload", "file", b"new")])
    destination = tmp_path / "output"
    destination.mkdir()
    target = destination / "payload"
    if existing == "file":
        target.write_bytes(b"old")
    elif existing == "directory":
        target.mkdir()
        (target / "keep").write_bytes(b"old")
    if existing == "directory" and overwrite:
        with pytest.raises(core.ArchiveError) as caught:
            extract(route, archive, destination, overwrite=overwrite)
        assert str(caught.value) == "cannot atomically replace directory with file: 'payload'"
        assert (target / "keep").read_bytes() == b"old"
    else:
        report = extract(route, archive, destination, overwrite=overwrite)
        skipped = existing != "absent" and not overwrite
        assert report.files == int(not skipped)
        assert report.skipped == (["payload"] if skipped else [])
        assert report.warnings == []
        if existing == "directory":
            assert (target / "keep").read_bytes() == b"old"
        else:
            assert target.read_bytes() == (b"old" if skipped else b"new")
    assert not list(destination.rglob(".snug-part-*"))


@pytest.mark.parametrize("overwrite", [False, True])
@pytest.mark.parametrize("existing", ["file", "directory"])
def test_cli_regular_target_keeps_error_warning_and_exit(overwrite, existing, tmp_path):
    archive = write_tar(tmp_path / "target.tar", [("payload", "file", b"new")])
    destination = tmp_path / "output"
    destination.mkdir()
    target = destination / "payload"
    if existing == "directory":
        target.mkdir()
        (target / "keep").write_bytes(b"old")
    else:
        target.write_bytes(b"old")
    args = [sys.executable, "-B", str(SCRIPT), "extract", str(archive), "-C", str(destination), "-q"]
    if not overwrite:
        args.append("--no-overwrite")
    result = subprocess.run(
        args, env=dict(os.environ, SNUG_NO_UPDATE_CHECK="1", PYTHONDONTWRITEBYTECODE="1"),
        capture_output=True, text=True, timeout=15)
    conflict = existing == "directory" and overwrite
    assert result.returncode == (2 if conflict else 0)
    assert result.stdout == ""
    assert result.stderr == (
        f"error: archive {str(archive)!r}, member 'payload': "
        "cannot atomically replace directory with file: 'payload'; "
        "extract into an empty directory, or rename or remove the existing directory\n"
        if conflict else "")
    if existing == "directory":
        assert (target / "keep").read_bytes() == b"old"
    else:
        assert target.read_bytes() == (b"new" if overwrite else b"old")
    assert not list(destination.rglob(".snug-part-*"))


@pytest.mark.parametrize("route", ["engine", "direct"])
def test_escaping_existing_parent_is_rejected_before_mkdir(route, tmp_path):
    archive = write_tar(tmp_path / "escape.tar", [("link/new/payload", "file", b"bad")])
    outside = tmp_path / "outside"
    outside.mkdir()
    destination = tmp_path / "output"
    destination.mkdir()
    (destination / "link").symlink_to(outside, target_is_directory=True)
    with pytest.raises(core.UnsafeArchiveError) as caught:
        extract(route, archive, destination)
    assert str(caught.value) == (
        f"refusing to write outside destination through a symlink: {destination / 'link/new'}")
    assert list(outside.iterdir()) == []
    assert sorted(path.name for path in destination.iterdir()) == ["link"]


@pytest.mark.parametrize("route", ["engine", "direct"])
@pytest.mark.parametrize("strip, expected_names", [
    (0, ["short", "deep/payload"]), (1, ["payload"]), (2, []), (3, []),
])
def test_stripped_members_never_open_payload(route, strip, expected_names, tmp_path, monkeypatch):
    archive = write_tar(tmp_path / "strip.tar", [
        ("short", "file", b"short"), ("deep/payload", "file", b"deep"),
    ])
    opened = []
    original = tarfile.TarFile.extractfile

    def observe(reader, member):
        opened.append(member.name)
        return original(reader, member)

    monkeypatch.setattr(tarfile.TarFile, "extractfile", observe)
    destination = tmp_path / "output"
    report = extract(route, archive, destination, strip=strip)
    assert opened == (["short", "deep/payload"] if strip == 0 else ["deep/payload"] if strip == 1 else [])
    assert report.files == len(expected_names)
    assert report.skipped == [] and report.warnings == []
    assert sorted(path.relative_to(destination).as_posix() for path in destination.rglob("*")
                  if path.is_file()) == sorted(expected_names)
    for name in expected_names:
        assert (destination / name).read_bytes() == (b"short" if name == "short" else b"deep")
