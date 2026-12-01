use crate::{CodecError, Entry, EntryKind, ErrorKind, Format, Inspection};
use sevenz_rust2::encoder_options::{AesEncoderOptions, Lzma2Options};
use sevenz_rust2::{
    Archive, ArchiveEntry, ArchiveReader, ArchiveWriter, EncoderConfiguration, EntryDecision,
    Error, NtTime, Password, SourceReader,
};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Cursor, Read};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
use std::ptr;
use std::time::{Duration, UNIX_EPOCH};

const SIGNATURE: [u8; 6] = *b"7z\xbc\xaf\x27\x1c";
const UNIX_EXTENSION: u32 = 0x8000;
const DIRECTORY: u32 = 0x10;
const REPARSE_POINT: u32 = 0x400;
const SYMLINK: u32 = 0o120000;
const SOCKET: u32 = 0o140000;
const FILE_TYPE: u32 = 0o170000;
const PASSWORD_REQUIRED: &str = "7z archive requires a password; use --password or --password-file";
const BAD_PASSWORD: &str = "could not read 7z archive: incorrect password or corrupt archive";

pub fn matches_signature(path: &Path) -> Result<bool, CodecError> {
    let mut file = File::open(path)?;
    let mut header = [0; SIGNATURE.len()];
    match file.read_exact(&mut header) {
        Ok(()) => Ok(header == SIGNATURE),
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
        Err(error) => Err(error.into()),
    }
}

pub fn inspect(path: &Path, password: Option<&str>) -> Result<Inspection, CodecError> {
    let reader = open(path, password)?;
    let archive = reader.archive();
    let mut encrypted = (0..archive.files.len()).any(|index| archive.is_file_encrypted(index));
    if !encrypted && password.is_some() {
        // A header-only archive can require a password even with no encrypted payload.
        encrypted =
            matches!(open(path, None), Err(error) if error.kind() == ErrorKind::PasswordRequired);
    }
    Ok(Inspection {
        entries: entries(archive),
        format: Some(Format::SevenZip),
        encrypted: Some(encrypted),
    })
}

pub fn visit<E: From<CodecError>>(
    path: &Path,
    password: Option<&str>,
    visitor: &mut impl FnMut(&Entry, &mut dyn Read) -> Result<(), E>,
) -> Result<(), E> {
    let mut reader = open(path, password)?;
    let archive = reader.archive();
    let encrypted = (0..archive.files.len()).any(|index| archive.is_file_encrypted(index));
    if password.is_none() && encrypted {
        return Err(CodecError::new(ErrorKind::PasswordRequired, PASSWORD_REQUIRED).into());
    }
    let entries = entries(archive);
    if let Some(entry) = entries
        .iter()
        .find(|entry| entry.kind == EntryKind::Junction)
    {
        return Err(CodecError::new(
            ErrorKind::Unsupported,
            format!("7z junction is unsupported: {:?}", entry.name),
        )
        .into());
    }
    let indices = archive
        .files
        .iter()
        .enumerate()
        .map(|(index, raw)| (ptr::from_ref(raw), index))
        .collect::<HashMap<_, _>>();
    let block_indexes = archive.stream_map.file_block_index.clone();
    let mut block_last_stream = vec![None; archive.blocks.len()];
    for (index, raw) in archive.files.iter().enumerate() {
        if let Some(block) = block_indexes[index].filter(|_| raw.has_stream) {
            block_last_stream[block] = Some(index);
        }
    }
    let entry_encryption: Vec<_> = (0..entries.len())
        .map(|index| archive.is_file_encrypted(index))
        .collect();
    let mut visitor_error = None;
    let mut next = 0;
    let decoded = reader.for_each_entries_with_decision_allowing_surplus(|raw, payload| {
        let &index = indices.get(&ptr::from_ref(raw)).ok_or_else(|| {
            Error::Other("7z decoder returned an entry absent from its directory".into())
        })?;
        if index < next && block_indexes[index].is_none() {
            // The decoder revisits entries outside compression blocks after all data.
            return Ok(EntryDecision::Continue);
        }
        if index < next || block_indexes[next..index].iter().any(Option::is_some) {
            return Err(Error::Other(
                "7z decoder returned entries out of order".into(),
            ));
        }
        // Emit directories and empty members outside blocks at their original positions.
        for entry in &entries[next..index] {
            if let Err(error) = visitor(entry, &mut io::empty()) {
                visitor_error = Some(error);
                return Ok(EntryDecision::Stop);
            }
        }
        next = index + 1;
        let mut payload = Payload {
            reader: payload,
            encrypted: entry_encryption[index],
            read_attempted: false,
        };
        match visitor(&entries[index], &mut payload) {
            Ok(()) => {
                let last_stream = block_indexes[index]
                    .is_some_and(|block| block_last_stream[block] == Some(index));
                if last_stream && !payload.read_attempted {
                    Ok(EntryDecision::SkipBlock)
                } else {
                    Ok(EntryDecision::Continue)
                }
            }
            Err(error) => {
                visitor_error = Some(error);
                Ok(EntryDecision::Stop)
            }
        }
    });
    if let Some(error) = visitor_error {
        return Err(error);
    }
    decoded.map_err(|error| translate_read(error, encrypted))?;
    if next != entries.len() {
        return Err(CodecError::new(
            ErrorKind::InvalidData,
            "7z decoder did not return every archive entry",
        )
        .into());
    }
    Ok(())
}

struct Payload<'reader> {
    reader: &'reader mut dyn Read,
    encrypted: bool,
    read_attempted: bool,
}

impl Read for Payload<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.read_attempted |= !buffer.is_empty();
        self.reader.read(buffer).map_err(|error| {
            if self.encrypted && possible_password_error(&error) {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    CodecError::new(ErrorKind::IncorrectPassword, BAD_PASSWORD),
                )
            } else {
                error
            }
        })
    }
}

fn open(path: &Path, password: Option<&str>) -> Result<ArchiveReader<File>, CodecError> {
    let file = File::open(path)?;
    let mut reader = ArchiveReader::new(file, Password::from(password.unwrap_or_default()))
        .map_err(|error| translate_read(error, password.is_some()))?;
    // A streaming visitor should not spawn decoder workers that might outlive it.
    reader.set_thread_count(1);
    Ok(reader)
}

fn entries(archive: &Archive) -> Vec<Entry> {
    let block_indexes = &archive.stream_map.file_block_index;
    let mut counts = vec![0u64; archive.blocks.len()];
    for (entry, block) in archive.files.iter().zip(block_indexes) {
        if let Some(block) = block
            .filter(|_| entry.has_stream)
            .and_then(|index| counts.get_mut(index))
        {
            *block += 1;
        }
    }
    archive
        .files
        .iter()
        .enumerate()
        .map(|(index, raw)| {
            // The original reader reports the first packed stream for a non-solid
            // member, and omits the ratio for files sharing a solid block.
            let packed_size = if raw.has_stream {
                block_indexes
                    .get(index)
                    .copied()
                    .flatten()
                    .and_then(|block| {
                        if counts.get(block) != Some(&1) {
                            return None;
                        }
                        let start = *archive
                            .stream_map
                            .block_first_pack_stream_index()
                            .get(block)?;
                        archive.pack_sizes().get(start).copied()
                    })
            } else {
                Some(0)
            };
            read_entry(raw, packed_size)
        })
        .collect()
}

fn read_entry(raw: &ArchiveEntry, compressed_size: Option<u64>) -> Entry {
    let attributes = if raw.has_windows_attributes {
        raw.windows_attributes
    } else {
        0
    };
    let unix = (attributes & UNIX_EXTENSION != 0).then_some(attributes >> 16);
    let mode = unix.map(|mode| mode & 0o7777);
    let kind = match unix.map(|mode| mode & FILE_TYPE) {
        _ if attributes & (DIRECTORY | REPARSE_POINT) == (DIRECTORY | REPARSE_POINT) => {
            EntryKind::Junction
        }
        Some(SYMLINK) => EntryKind::Symlink,
        Some(SOCKET) => EntryKind::Special,
        _ if raw.is_directory => EntryKind::Directory,
        _ if raw.is_anti_item => EntryKind::Special,
        None if attributes & REPARSE_POINT != 0 => EntryKind::Symlink,
        _ => EntryKind::File,
    };
    let mtime = raw.has_last_modified_date.then(|| {
        let time = i128::from(u64::from(raw.last_modified_date));
        let epoch = i128::from(u64::from(NtTime::UNIX_EPOCH));
        (time - epoch) as f64 / 10_000_000.0
    });
    Entry {
        name: raw.name.clone().into(),
        size: Some(raw.size),
        compressed_size,
        kind,
        link_target: None,
        mode,
        mtime,
    }
}

pub struct Writer {
    inner: ArchiveWriter<File>,
    password: Option<Password>,
    level: u8,
}

struct ExactSource<'a> {
    reader: Option<Box<dyn Read + 'a>>,
    remaining: u64,
}

impl Read for ExactSource<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        if self.remaining == 0 {
            // Dropping the completed reader also closes any file it owns.
            if let Some(mut reader) = self.reader.take()
                && reader.read(&mut [0])? != 0
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "archive input grew during creation",
                ));
            }
            return Ok(0);
        }
        let size = self.remaining.min(buffer.len() as u64) as usize;
        let reader = self
            .reader
            .as_mut()
            .ok_or_else(|| io::Error::other("missing archive input"))?;
        let read = reader.read(&mut buffer[..size])?;
        if read == 0 || read > size {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "archive input changed size during creation",
            ));
        }
        self.remaining -= read as u64;
        Ok(read)
    }
}

impl Writer {
    pub fn new(file: File, password: Option<&str>, level: Option<u8>) -> Result<Self, CodecError> {
        if password == Some("") {
            return Err(CodecError::new(
                ErrorKind::InvalidInput,
                "7z password cannot be empty",
            ));
        }
        let level = level.unwrap_or(7);
        if level > 9 {
            return Err(CodecError::new(
                ErrorKind::InvalidInput,
                "invalid 7z compression level",
            ));
        }
        let mut inner = ArchiveWriter::new(file).map_err(translate_write)?;
        inner.set_encrypt_header(password.is_some());
        Ok(Self {
            inner,
            password: password.map(Password::from),
            level,
        })
    }

    fn archive_entry(entry: &Entry) -> Result<ArchiveEntry, CodecError> {
        let name = entry.name.to_str().ok_or_else(|| {
            CodecError::new(
                ErrorKind::InvalidInput,
                "7z entry name is not valid Unicode",
            )
        })?;
        let (kind, attributes) = match entry.kind {
            EntryKind::File => (0o100000, 0x20),
            EntryKind::Directory => (0o040000, DIRECTORY),
            EntryKind::Symlink => (SYMLINK, 0x20),
            _ => {
                return Err(CodecError::new(
                    ErrorKind::Unsupported,
                    "cannot store this entry type in 7z",
                ));
            }
        };
        let mut raw = if entry.kind == EntryKind::Directory {
            ArchiveEntry::new_directory(name)
        } else {
            ArchiveEntry::new_file(name)
        };
        raw.has_windows_attributes = true;
        let mode = entry.mode.unwrap_or(if entry.kind == EntryKind::Directory {
            0o755
        } else {
            0o644
        });
        raw.windows_attributes = ((kind | mode & 0o7777) << 16) | UNIX_EXTENSION | attributes;
        if let Some(mtime) = entry.mtime {
            let duration = Duration::try_from_secs_f64(mtime.abs()).ok();
            let time = duration.and_then(|duration| {
                if mtime < 0.0 {
                    UNIX_EPOCH.checked_sub(duration)
                } else {
                    UNIX_EPOCH.checked_add(duration)
                }
            });
            if let Some(time) = time.and_then(|time| NtTime::try_from(time).ok()) {
                raw.has_last_modified_date = true;
                raw.last_modified_date = time;
            }
        }
        Ok(raw)
    }

    pub fn append(&mut self, entry: &Entry, contents: &mut dyn Read) -> Result<(), CodecError> {
        let raw = Self::archive_entry(entry)?;
        match entry.kind {
            EntryKind::File => {
                let size = entry.size.ok_or_else(|| {
                    CodecError::new(ErrorKind::InvalidInput, "7z file size is unknown")
                })?;
                let payload = contents.take(size.saturating_add(1));
                self.push_data(raw, payload, size)
            }
            EntryKind::Symlink => {
                let target = entry
                    .link_target
                    .as_ref()
                    .ok_or_else(|| {
                        CodecError::new(ErrorKind::InvalidInput, "7z symbolic link has no target")
                    })?
                    .as_bytes();
                self.push_data(raw, Cursor::new(target), target.len() as u64)
            }
            _ => {
                self.inner
                    .push_archive_entry::<io::Empty>(raw, None)
                    .map_err(translate_write)?;
                Ok(())
            }
        }
    }

    pub fn append_solid<'a>(
        &mut self,
        entries: impl IntoIterator<Item = (Entry, Box<dyn Read + 'a>)>,
    ) -> Result<(), CodecError> {
        let mut records = Vec::new();
        let mut readers = Vec::new();
        for (entry, reader) in entries {
            records.push(Self::archive_entry(&entry)?);
            let source = match entry.kind {
                EntryKind::File => ExactSource {
                    reader: Some(reader),
                    remaining: entry.size.ok_or_else(|| {
                        CodecError::new(ErrorKind::InvalidInput, "7z file size is unknown")
                    })?,
                },
                EntryKind::Symlink => {
                    let target = entry.link_target.ok_or_else(|| {
                        CodecError::new(ErrorKind::InvalidInput, "7z symbolic link has no target")
                    })?;
                    let remaining = target.len() as u64;
                    ExactSource {
                        reader: Some(Box::new(Cursor::new(target.into_vec()))),
                        remaining,
                    }
                }
                _ => ExactSource {
                    reader: None,
                    remaining: 0,
                },
            };
            readers.push(SourceReader::new(source));
        }
        if records.iter().any(|entry| entry.has_stream) {
            self.configure_methods()?;
            self.inner
                .push_archive_entries(records, readers)
                .map_err(translate_write)?;
        } else {
            for record in records {
                self.inner
                    .push_archive_entry::<io::Empty>(record, None)
                    .map_err(translate_write)?;
            }
        }
        Ok(())
    }

    fn push_data(
        &mut self,
        raw: ArchiveEntry,
        payload: impl Read,
        size: u64,
    ) -> Result<(), CodecError> {
        self.configure_methods()?;
        let written = self
            .inner
            .push_archive_entry(raw, Some(payload))
            .map_err(translate_write)?;
        if written.size != size {
            return Err(CodecError::new(
                ErrorKind::InvalidData,
                "archive input changed size during creation",
            ));
        }
        Ok(())
    }

    fn configure_methods(&mut self) -> Result<(), CodecError> {
        let codec = EncoderConfiguration::from(Lzma2Options::from_level(u32::from(self.level)));
        let mut methods = Vec::with_capacity(if self.password.is_some() { 2 } else { 1 });
        if let Some(password) = &self.password {
            let mut iv = [0; 16];
            let mut salt = [0; 16];
            getrandom::fill(&mut iv)
                .and_then(|()| getrandom::fill(&mut salt))
                .map_err(|_| {
                    CodecError::new(ErrorKind::Io, "could not generate 7z encryption parameters")
                })?;
            methods.push(EncoderConfiguration::from(AesEncoderOptions {
                password: password.clone(),
                iv,
                salt,
                // Match py7zr's key derivation cost.
                num_cycles_power: 19,
            }));
        }
        methods.push(codec);
        self.inner.set_content_methods(methods);
        Ok(())
    }

    pub fn finish(mut self) -> Result<File, CodecError> {
        // ArchiveWriter uses the current AES options to encode the header.
        self.configure_methods()?;
        self.inner.finish().map_err(write_io_error)
    }
}

fn possible_password_error(error: &io::Error) -> bool {
    error.raw_os_error().is_none()
        && matches!(
            error.kind(),
            io::ErrorKind::InvalidData
                | io::ErrorKind::InvalidInput
                | io::ErrorKind::UnexpectedEof
                | io::ErrorKind::Other
        )
}

fn translate_read(error: Error, password_supplied: bool) -> CodecError {
    match error {
        Error::PasswordRequired => CodecError::new(ErrorKind::PasswordRequired, PASSWORD_REQUIRED),
        Error::Io(error, _) | Error::FileOpen(error, _) | Error::MaybeBadPassword(error) => {
            if password_supplied && possible_password_error(&error) {
                CodecError::new(ErrorKind::IncorrectPassword, BAD_PASSWORD)
            } else {
                error.into()
            }
        }
        Error::Unsupported(_)
        | Error::UnsupportedCompressionMethod(_)
        | Error::ExternalUnsupported => CodecError::new(
            ErrorKind::Unsupported,
            "7z archive uses an unsupported feature",
        ),
        _ if password_supplied => CodecError::new(ErrorKind::IncorrectPassword, BAD_PASSWORD),
        _ => {
            let message = error
                .to_string()
                .chars()
                .flat_map(char::escape_debug)
                .collect::<String>();
            CodecError::new(
                ErrorKind::InvalidData,
                format!("could not read 7z archive: {message}"),
            )
        }
    }
}

fn translate_write(error: Error) -> CodecError {
    match error {
        Error::Io(error, _) | Error::FileOpen(error, _) => write_io_error(error),
        _ => CodecError::new(ErrorKind::InvalidData, "could not write 7z archive"),
    }
}

fn write_io_error(error: io::Error) -> CodecError {
    if let Some(code) = error.raw_os_error() {
        return io::Error::from_raw_os_error(code).into();
    }
    io::Error::new(error.kind(), "could not write 7z archive data").into()
}
