mod ffi;

use crate::{CodecError, Entry, EntryKind, ErrorKind, Format, Inspection, ReadMode};
use libc::{S_IFDIR, S_IFLNK, S_IFMT, S_IFREG, c_char, c_int, mode_t};
use std::ffi::{CStr, CString, OsStr, OsString};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
use std::ptr::{self, NonNull};

const BLOCK_SIZE: usize = 64 * 1024;
const RAR5_SIGNATURE: &[u8] = b"Rar!\x1a\x07\x01\x00";

pub fn libarchive_version() -> String {
    // SAFETY: The library owns this static NUL-terminated version string.
    let version = unsafe { copy_string(ffi::archive_version_string()) };
    version
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default()
}

pub fn can_read(format: Format) -> bool {
    let Ok(handle) = ReadHandle::new() else {
        return false;
    };
    // SAFETY: The handle is a live, unused reader. Registration doesn't open I/O.
    unsafe {
        match read_filter(format) {
            Some(filter) if archive_format_code(format).is_none() => {
                ffi::archive_read_support_filter_by_code(handle.as_ptr(), filter) == ffi::OK
                    && ffi::archive_read_support_format_by_code(handle.as_ptr(), ffi::FORMAT_RAW)
                        == ffi::OK
            }
            filter => archive_format_code(format).is_some_and(|code| {
                ffi::archive_read_support_format_by_code(handle.as_ptr(), code) == ffi::OK
                    && filter.is_none_or(|filter| {
                        ffi::archive_read_support_filter_by_code(handle.as_ptr(), filter) == ffi::OK
                    })
            }),
        }
    }
}

pub fn can_write(format: Format) -> bool {
    WriteHandle::new()
        .and_then(|handle| configure_writer(&handle, format, None))
        .is_ok()
}

pub fn inspect(
    path: &Path,
    password: Option<&str>,
    mode: ReadMode,
) -> Result<Inspection, CodecError> {
    let mut reader = Reader::open(path, password, mode)?;
    let mut entries = Vec::new();
    while let Some(entry) = reader.next_entry()? {
        entries.push(entry);
    }
    let format = reader.format(entries.first().map(|entry| entry.name.as_os_str()));
    // SAFETY: The handle is a live reader. This only reads the current metadata.
    let encrypted = unsafe { ffi::archive_read_has_encrypted_entries(reader.handle.as_ptr()) };
    reader.close()?;
    Ok(Inspection {
        entries,
        format,
        encrypted: (encrypted >= 0).then_some(encrypted != 0),
    })
}

pub fn visit<E: From<CodecError>>(
    path: &Path,
    password: Option<&str>,
    mode: ReadMode,
    visitor: &mut impl FnMut(&Entry, &mut dyn Read) -> Result<(), E>,
) -> Result<(), E> {
    let mut reader = Reader::open(path, password, mode)?;
    while let Some(entry) = reader.next_entry()? {
        let format = reader.format(Some(&entry.name));
        if matches!(format, Some(Format::Rar | Format::Rar5)) {
            // SAFETY: The handle is a live reader positioned on the current header.
            let encrypted =
                unsafe { ffi::archive_read_has_encrypted_entries(reader.handle.as_ptr()) };
            if encrypted > 0 {
                return Err(CodecError::new(
                    ErrorKind::Unsupported,
                    "encrypted RAR extraction is not supported by the installed libarchive backend",
                )
                .into());
            }
        }
        let remaining = if format == Some(Format::Warc) {
            entry.size
        } else {
            None
        };
        let mut payload = Payload {
            reader: &mut reader,
            remaining,
            eof: false,
        };
        visitor(&entry, &mut payload)?;
    }
    reader.close()?;
    Ok(())
}

struct ReadHandle(NonNull<ffi::Archive>);

impl ReadHandle {
    fn new() -> Result<Self, CodecError> {
        // SAFETY: libarchive's reader allocator has no preconditions.
        NonNull::new(unsafe { ffi::archive_read_new() })
            .map(Self)
            .ok_or_else(allocation_error)
    }

    fn as_ptr(&self) -> *mut ffi::Archive {
        self.0.as_ptr()
    }
}

impl Drop for ReadHandle {
    fn drop(&mut self) {
        // SAFETY: The handle is uniquely owned and is freed exactly once.
        unsafe { ffi::archive_read_free(self.as_ptr()) };
    }
}

struct Reader {
    // Drop the libarchive reader before closing its borrowed descriptor.
    handle: ReadHandle,
    _file: File,
    mode: ReadMode,
    extension: Option<OsString>,
    password_supplied: bool,
}

impl Reader {
    fn open(path: &Path, password: Option<&str>, mode: ReadMode) -> Result<Self, CodecError> {
        let mut file = File::open(path)?;
        check_signature(&mut file)?;
        let reader = Self {
            handle: ReadHandle::new()?,
            _file: file,
            mode,
            extension: path.extension().map(OsStr::to_os_string),
            password_supplied: password.is_some_and(|password| !password.is_empty()),
        };
        let handle = reader.handle.as_ptr();
        // SAFETY: The unused reader supports these registrations before opening.
        unsafe {
            match mode {
                ReadMode::Container => {
                    reader.check(
                        ffi::archive_read_support_filter_all(handle),
                        "register archive filters",
                    )?;
                    reader.check(
                        ffi::archive_read_support_format_all(handle),
                        "register archive formats",
                    )?;
                }
                ReadMode::Stream(format) => {
                    let filter = raw_filter(format).ok_or_else(|| {
                        CodecError::new(
                            ErrorKind::InvalidInput,
                            format!("not a standalone compression format: {format}"),
                        )
                    })?;
                    reader.check(
                        ffi::archive_read_set_format(handle, ffi::FORMAT_RAW),
                        "select raw format",
                    )?;
                    reader.check(
                        ffi::archive_read_append_filter(handle, filter),
                        "select compression filter",
                    )?;
                }
            }
        }
        if let Some(password) = password {
            let password = CString::new(password).map_err(|_| {
                CodecError::new(ErrorKind::InvalidInput, "password contains a NUL character")
            })?;
            // SAFETY: This function copies the NUL-terminated string into the live reader.
            let status = unsafe { ffi::archive_read_add_passphrase(handle, password.as_ptr()) };
            reader.check(status, "set archive password")?;
        }
        // SAFETY: The live reader borrows the descriptor, which Reader owns until after close.
        let status =
            unsafe { ffi::archive_read_open_fd(handle, reader._file.as_raw_fd(), BLOCK_SIZE) };
        reader.check(status, "open archive")?;
        Ok(reader)
    }

    fn next_entry(&mut self) -> Result<Option<Entry>, CodecError> {
        let mut raw = ptr::null_mut();
        // SAFETY: The handle is open and raw points to writable space for a native entry pointer.
        let status = unsafe { ffi::archive_read_next_header(self.handle.as_ptr(), &mut raw) };
        if status == ffi::EOF {
            return Ok(None);
        }
        // Libarchive can return a usable entry along with a recoverable warning.
        if status < ffi::WARN || raw.is_null() {
            return Err(self.error("read archive header"));
        }
        if matches!(self.mode, ReadMode::Stream(_)) {
            return Ok(Some(Entry {
                name: "data".into(),
                size: None,
                compressed_size: None,
                kind: EntryKind::File,
                link_target: None,
                mode: None,
                mtime: None,
            }));
        }
        // SAFETY: Libarchive owns raw until the next header. All values are copied now.
        unsafe { read_entry(raw) }.map(Some)
    }

    fn format(&self, first: Option<&OsStr>) -> Option<Format> {
        if let ReadMode::Stream(format) = self.mode {
            return Some(format);
        }
        let handle = self.handle.as_ptr();
        // SAFETY: Read-only format/filter queries on an open reader.
        let (code, filters) = unsafe {
            (
                ffi::archive_format(handle) & ffi::FORMAT_MASK,
                ffi::archive_filter_count(handle),
            )
        };
        let has_filter = |filter| {
            (0..filters).any(|index| {
                // SAFETY: index is within the live reader's filter count.
                unsafe { ffi::archive_filter_code(handle, index) == filter }
            })
        };
        if has_filter(ffi::FILTER_RPM) {
            return Some(Format::Rpm);
        }
        match code {
            ffi::FORMAT_CPIO => Some(Format::Cpio),
            ffi::FORMAT_TAR if has_filter(ffi::FILTER_GZIP) => Some(Format::TarGz),
            ffi::FORMAT_TAR if has_filter(ffi::FILTER_BZIP2) => Some(Format::TarBz2),
            ffi::FORMAT_TAR if has_filter(ffi::FILTER_XZ) => Some(Format::TarXz),
            ffi::FORMAT_TAR => Some(Format::Tar),
            ffi::FORMAT_ISO => Some(Format::Iso),
            ffi::FORMAT_ZIP if self.has_extension("zipx") => Some(Format::Zipx),
            ffi::FORMAT_ZIP => Some(Format::Zip),
            ffi::FORMAT_AR if first == Some(OsStr::new("debian-binary")) => Some(Format::Deb),
            ffi::FORMAT_AR => Some(Format::Ar),
            ffi::FORMAT_XAR => Some(Format::Xar),
            ffi::FORMAT_LHA => Some(Format::Lha),
            ffi::FORMAT_CAB => Some(Format::Cab),
            ffi::FORMAT_RAR => Some(Format::Rar),
            ffi::FORMAT_7ZIP => Some(Format::SevenZip),
            ffi::FORMAT_WARC => Some(Format::Warc),
            ffi::FORMAT_RAR5 => Some(Format::Rar5),
            _ => None,
        }
    }

    fn has_extension(&self, expected: &str) -> bool {
        self.extension
            .as_ref()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case(expected))
    }

    fn error(&self, action: &str) -> CodecError {
        archive_error(self.handle.as_ptr(), action, self.password_supplied)
    }

    fn check(&self, status: c_int, action: &str) -> Result<(), CodecError> {
        if status >= ffi::OK {
            Ok(())
        } else {
            Err(self.error(action))
        }
    }

    fn close(self) -> Result<(), CodecError> {
        // SAFETY: The reader is live and the descriptor remains open through close.
        self.check(
            unsafe { ffi::archive_read_close(self.handle.as_ptr()) },
            "close archive",
        )
    }

    fn read_payload(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        // SAFETY: The reader owns a live current entry. buffer is writable for its length.
        let count = unsafe {
            ffi::archive_read_data(
                self.handle.as_ptr(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
            )
        };
        usize::try_from(count)
            .ok()
            .filter(|&count| count <= buffer.len())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    self.error("read archive payload"),
                )
            })
    }
}

struct Payload<'reader> {
    reader: &'reader mut Reader,
    // WARC may expose alignment padding after the declared payload.
    remaining: Option<u64>,
    eof: bool,
}

impl Read for Payload<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() || self.eof {
            return Ok(0);
        }
        if self.remaining == Some(0) {
            while self.reader.read_payload(buffer)? != 0 {}
            self.eof = true;
            return Ok(0);
        }
        let amount = self.remaining.map_or(buffer.len(), |limit| {
            limit.min(buffer.len() as u64) as usize
        });
        let read = self.reader.read_payload(&mut buffer[..amount])?;
        if let Some(remaining) = &mut self.remaining {
            if read == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated WARC member",
                ));
            }
            *remaining -= read as u64;
        }
        self.eof = read == 0;
        Ok(read)
    }
}

fn check_signature(file: &mut File) -> Result<(), CodecError> {
    let mut header = Vec::with_capacity(15);
    (&mut *file).take(15).read_to_end(&mut header)?;
    file.seek(SeekFrom::Start(0))?;
    if header.starts_with(b"!<thin>\n") {
        return Err(CodecError::new(
            ErrorKind::Unsupported,
            "thin AR archives reference external files and are unsupported",
        ));
    }
    if header.starts_with(RAR5_SIGNATURE) && header.len() < 15 {
        return Err(CodecError::new(
            ErrorKind::InvalidData,
            "truncated RAR5 archive header",
        ));
    }
    Ok(())
}

// SAFETY: raw must point to a current libarchive entry for this call.
unsafe fn read_entry(raw: *mut ffi::Entry) -> Result<Entry, CodecError> {
    // SAFETY: This function copies the strings before the next reader call.
    let (name, hardlink, symlink, mode, size, mtime) = unsafe {
        let name = copy_string(ffi::archive_entry_pathname_utf8(raw))
            .or_else(|| copy_string(ffi::archive_entry_pathname(raw)));
        let hardlink = copy_string(ffi::archive_entry_hardlink_utf8(raw))
            .or_else(|| copy_string(ffi::archive_entry_hardlink(raw)));
        let symlink = copy_string(ffi::archive_entry_symlink_utf8(raw))
            .or_else(|| copy_string(ffi::archive_entry_symlink(raw)));
        let size = (ffi::archive_entry_size_is_set(raw) != 0)
            .then(|| ffi::archive_entry_size(raw).max(0) as u64);
        let mtime = (ffi::archive_entry_mtime_is_set(raw) != 0).then(|| {
            ffi::archive_entry_mtime(raw) as f64 + ffi::archive_entry_mtime_nsec(raw) as f64 / 1e9
        });
        (
            name,
            hardlink,
            symlink,
            ffi::archive_entry_mode(raw),
            size,
            mtime,
        )
    };
    let name =
        name.ok_or_else(|| CodecError::new(ErrorKind::InvalidData, "archive entry has no name"))?;
    let kind = if hardlink.is_some() {
        EntryKind::Hardlink
    } else {
        match mode & S_IFMT {
            S_IFREG => EntryKind::File,
            S_IFDIR => EntryKind::Directory,
            S_IFLNK => EntryKind::Symlink,
            _ => EntryKind::Special,
        }
    };
    Ok(Entry {
        name,
        size,
        compressed_size: None,
        kind,
        link_target: hardlink.or(symlink),
        mode: Some(widen_mode(mode)),
        mtime,
    })
}

// macOS uses u16 for mode_t, whereas the supported Linux targets use u32.
#[cfg_attr(target_os = "linux", expect(clippy::useless_conversion))]
fn widen_mode(mode: mode_t) -> u32 {
    mode.into()
}

struct WriteHandle(NonNull<ffi::Archive>);

impl WriteHandle {
    fn new() -> Result<Self, CodecError> {
        // SAFETY: libarchive's writer allocator has no preconditions.
        NonNull::new(unsafe { ffi::archive_write_new() })
            .map(Self)
            .ok_or_else(allocation_error)
    }

    fn as_ptr(&self) -> *mut ffi::Archive {
        self.0.as_ptr()
    }

    fn check(&self, status: c_int, action: &str) -> Result<(), CodecError> {
        if status >= ffi::OK {
            Ok(())
        } else {
            Err(archive_error(self.as_ptr(), action, false))
        }
    }
}

impl Drop for WriteHandle {
    fn drop(&mut self) {
        // SAFETY: The handle is uniquely owned. Mark it failed before releasing so
        // aborted creation doesn't implicitly flush an incomplete archive.
        unsafe {
            ffi::archive_write_fail(self.as_ptr());
            ffi::archive_write_free(self.as_ptr());
        }
    }
}

struct WriteEntry(NonNull<ffi::Entry>);

impl WriteEntry {
    fn new(entry: &Entry) -> Result<Self, CodecError> {
        let name = native_string(&entry.name, "archive entry name")?;
        let target = entry
            .link_target
            .as_ref()
            .map(|target| native_string(target, "link target"))
            .transpose()?;
        let kind = match entry.kind {
            EntryKind::File | EntryKind::Hardlink => S_IFREG,
            EntryKind::Directory => S_IFDIR,
            EntryKind::Symlink => S_IFLNK,
            _ => {
                return Err(CodecError::new(
                    ErrorKind::Unsupported,
                    "cannot write special archive entries",
                ));
            }
        };
        let size = if entry.kind == EntryKind::File {
            entry
                .size
                .and_then(|size| i64::try_from(size).ok())
                .ok_or_else(|| {
                    CodecError::new(
                        ErrorKind::InvalidInput,
                        "archive file size is unknown or out of range",
                    )
                })?
        } else {
            0
        };
        if matches!(entry.kind, EntryKind::Symlink | EntryKind::Hardlink) && target.is_none() {
            return Err(CodecError::new(
                ErrorKind::InvalidInput,
                "archive link has no target",
            ));
        }
        // SAFETY: libarchive's entry allocator has no preconditions.
        let raw = NonNull::new(unsafe { ffi::archive_entry_new() })
            .map(Self)
            .ok_or_else(allocation_error)?;
        let ptr = raw.0.as_ptr();
        // SAFETY: ptr is owned by raw. The entry setters copy both C strings.
        unsafe {
            ffi::archive_entry_set_pathname(ptr, name.as_ptr());
            ffi::archive_entry_set_filetype(ptr, widen_mode(kind));
            ffi::archive_entry_set_perm(ptr, (entry.mode.unwrap_or(0o644) & 0o7777) as mode_t);
            ffi::archive_entry_set_size(ptr, size);
            if let Some(time) = entry.mtime.filter(|time| time.is_finite()) {
                let seconds = time.floor();
                ffi::archive_entry_set_mtime(
                    ptr,
                    seconds as libc::time_t,
                    ((time - seconds) * 1e9) as libc::c_long,
                );
            }
            if let Some(target) = target {
                match entry.kind {
                    EntryKind::Symlink => ffi::archive_entry_set_symlink(ptr, target.as_ptr()),
                    EntryKind::Hardlink => ffi::archive_entry_set_hardlink(ptr, target.as_ptr()),
                    _ => {}
                }
            }
        }
        Ok(raw)
    }
}

impl Drop for WriteEntry {
    fn drop(&mut self) {
        // SAFETY: The handle is uniquely owned and is freed exactly once.
        unsafe { ffi::archive_entry_free(self.0.as_ptr()) };
    }
}

pub struct Writer {
    // Drop the writer before closing the descriptor it borrows.
    handle: WriteHandle,
    file: File,
    format: Format,
}

impl Writer {
    pub fn new(
        file: File,
        format: Format,
        password: Option<&str>,
        level: Option<u8>,
    ) -> Result<Self, CodecError> {
        if password.is_some() {
            return Err(CodecError::new(
                ErrorKind::Unsupported,
                format!("password protection is not supported for {format} creation"),
            ));
        }
        let handle = WriteHandle::new()?;
        configure_writer(&handle, format, level)?;
        // SAFETY: The configured handle borrows the live descriptor through close.
        let status = unsafe { ffi::archive_write_open_fd(handle.as_ptr(), file.as_raw_fd()) };
        handle.check(status, "open archive output")?;
        Ok(Self {
            handle,
            file,
            format,
        })
    }

    pub fn append(&mut self, entry: &Entry, contents: &mut dyn Read) -> Result<(), CodecError> {
        if self.format == Format::Ar
            && (entry.kind != EntryKind::File
                || entry
                    .name
                    .as_bytes()
                    .iter()
                    .any(|&b| b == b'/' || b == b'\\'))
        {
            return Err(CodecError::new(
                ErrorKind::InvalidInput,
                "AR creation requires regular files with flat archive names; directories and symbolic links are unsupported",
            ));
        }
        let raw = WriteEntry::new(entry)?;
        let handle = self.handle.as_ptr();
        // SAFETY: Both handles are live. The archive writer copies header data.
        self.handle.check(
            unsafe { ffi::archive_write_header(handle, raw.0.as_ptr()) },
            "write archive header",
        )?;
        if entry.kind == EntryKind::File {
            self.write_file(entry.size.unwrap_or(0), contents)?;
        }
        // SAFETY: The archive writer is open with the current entry.
        self.handle.check(
            unsafe { ffi::archive_write_finish_entry(handle) },
            "finish archive entry",
        )
    }

    fn write_file(&self, size: u64, contents: &mut dyn Read) -> Result<(), CodecError> {
        let handle = self.handle.as_ptr();
        let mut buffer = [0; BLOCK_SIZE];
        let mut remaining = size;
        while remaining > 0 {
            let amount = remaining.min(buffer.len() as u64) as usize;
            let read = contents.read(&mut buffer[..amount])?;
            if read == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "archive input shrank during creation",
                )
                .into());
            }
            let mut data = &buffer[..read];
            while !data.is_empty() {
                // SAFETY: The data buffer is readable for its length during this synchronous call.
                let written =
                    unsafe { ffi::archive_write_data(handle, data.as_ptr().cast(), data.len()) };
                let written = usize::try_from(written)
                    .ok()
                    .filter(|&n| n > 0 && n <= data.len())
                    .ok_or_else(|| archive_error(handle, "write archive payload", false))?;
                data = &data[written..];
            }
            remaining -= read as u64;
        }
        Ok(())
    }

    pub fn finish(self) -> Result<File, CodecError> {
        // SAFETY: The writer and its descriptor are live until close completes.
        self.handle.check(
            unsafe { ffi::archive_write_close(self.handle.as_ptr()) },
            "close archive output",
        )?;
        drop(self.handle);
        Ok(self.file)
    }
}

fn configure_writer(
    handle: &WriteHandle,
    format: Format,
    level: Option<u8>,
) -> Result<(), CodecError> {
    let ptr = handle.as_ptr();
    // SAFETY: These setters configure a newly allocated writer before it is opened.
    let status = unsafe {
        match format {
            Format::Cpio => ffi::archive_write_set_format_cpio_newc(ptr),
            Format::Ar => ffi::archive_write_set_format_ar_bsd(ptr),
            Format::Tar | Format::TarGz | Format::TarBz2 | Format::TarXz => {
                ffi::archive_write_set_format_pax(ptr)
            }
            Format::Zip => ffi::archive_write_set_format_zip(ptr),
            Format::Gzip | Format::Bzip2 | Format::Lzma | Format::Xz => {
                ffi::archive_write_set_format_raw(ptr)
            }
            _ => {
                return Err(CodecError::new(
                    ErrorKind::Unsupported,
                    format!("libarchive cannot create {format} archives"),
                ));
            }
        }
    };
    handle.check(status, "set archive format")?;
    if let Some(filter) = read_filter(format) {
        // SAFETY: The writer is configured but unopened; the filter code is a native constant.
        handle.check(
            unsafe { ffi::archive_write_add_filter(ptr, filter) },
            "set compression filter",
        )?;
        if let Some(level) = level {
            let level = native_string(OsStr::new(&level.to_string()), "compression level")?;
            // SAFETY: Option strings remain live for the call and the writer is unopened.
            let status = unsafe {
                ffi::archive_write_set_filter_option(
                    ptr,
                    ptr::null(),
                    c"compression-level".as_ptr(),
                    level.as_ptr(),
                )
            };
            handle.check(status, "set compression level")?;
        }
    }
    // SAFETY: The writer is unopened. This prevents padding in standalone streams.
    handle.check(
        unsafe { ffi::archive_write_set_bytes_in_last_block(ptr, 1) },
        "set archive block size",
    )
}

fn archive_format_code(format: Format) -> Option<c_int> {
    match format {
        Format::Zip | Format::Zipx => Some(ffi::FORMAT_ZIP),
        Format::Tar | Format::TarGz | Format::TarBz2 | Format::TarXz => Some(ffi::FORMAT_TAR),
        Format::Gzip | Format::Bzip2 | Format::Xz | Format::Lzma => None,
        Format::SevenZip => Some(ffi::FORMAT_7ZIP),
        Format::Rar => Some(ffi::FORMAT_RAR),
        Format::Rar5 => Some(ffi::FORMAT_RAR5),
        Format::Cab => Some(ffi::FORMAT_CAB),
        Format::Iso => Some(ffi::FORMAT_ISO),
        Format::Cpio | Format::Rpm => Some(ffi::FORMAT_CPIO),
        Format::Ar | Format::Deb => Some(ffi::FORMAT_AR),
        Format::Xar => Some(ffi::FORMAT_XAR),
        Format::Lha | Format::Lzh => Some(ffi::FORMAT_LHA),
        Format::Warc => Some(ffi::FORMAT_WARC),
    }
}

fn raw_filter(format: Format) -> Option<c_int> {
    match format {
        Format::Gzip => Some(ffi::FILTER_GZIP),
        Format::Bzip2 => Some(ffi::FILTER_BZIP2),
        Format::Xz => Some(ffi::FILTER_XZ),
        Format::Lzma => Some(ffi::FILTER_LZMA),
        _ => None,
    }
}

fn read_filter(format: Format) -> Option<c_int> {
    match format {
        Format::TarGz => Some(ffi::FILTER_GZIP),
        Format::TarBz2 => Some(ffi::FILTER_BZIP2),
        Format::TarXz => Some(ffi::FILTER_XZ),
        Format::Rpm => Some(ffi::FILTER_RPM),
        _ => raw_filter(format),
    }
}

// SAFETY: value is null or a live NUL-terminated string for this call.
unsafe fn copy_string(value: *const c_char) -> Option<OsString> {
    if value.is_null() {
        return None;
    }
    // SAFETY: The caller supplies a valid string; it is copied immediately.
    let bytes = unsafe { CStr::from_ptr(value) }.to_bytes();
    Some(OsString::from_vec(bytes.to_vec()))
}

fn native_string(value: &OsStr, field: &str) -> Result<CString, CodecError> {
    CString::new(value.as_bytes()).map_err(|_| {
        CodecError::new(
            ErrorKind::InvalidInput,
            format!("{field} contains a NUL byte"),
        )
    })
}

fn allocation_error() -> CodecError {
    CodecError::new(ErrorKind::Io, "libarchive could not allocate a handle")
}

fn archive_error(archive: *mut ffi::Archive, action: &str, password_supplied: bool) -> CodecError {
    // SAFETY: All callers have a live archive handle; the error is copied immediately.
    let message = unsafe { copy_string(ffi::archive_error_string(archive)) };
    let detail = message
        .as_deref()
        .map(OsStr::to_string_lossy)
        .unwrap_or_default();
    let lower = detail.to_ascii_lowercase();
    let (kind, fallback) = if lower.contains("passphrase") || lower.contains("password") {
        if password_supplied {
            (
                ErrorKind::IncorrectPassword,
                "incorrect password or corrupt archive",
            )
        } else {
            (ErrorKind::PasswordRequired, "a password is required")
        }
    } else if lower.contains("support") || lower.contains("encrypt") {
        (ErrorKind::Unsupported, "archive feature unavailable")
    } else {
        (ErrorKind::InvalidData, "native archive operation failed")
    };
    // Do not forward external diagnostics capable of exposing a supplied secret.
    let detail = if password_supplied || detail.is_empty() {
        fallback.to_owned()
    } else {
        detail
            .chars()
            .map(|ch| {
                if ch.is_control() {
                    ch.escape_default().to_string()
                } else {
                    ch.to_string()
                }
            })
            .collect()
    };
    CodecError::new(kind, format!("{action}: {detail}"))
}
