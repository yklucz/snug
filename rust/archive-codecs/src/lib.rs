//! Bounded archive I/O. Output paths, resource limits and publication belong to Snug.

#![deny(unsafe_op_in_unsafe_fn)]

mod native;
mod seven_zip;

use std::error::Error;
use std::ffi::OsString;
use std::fmt;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Format {
    Zip,
    Zipx,
    Tar,
    TarGz,
    TarBz2,
    TarXz,
    Gzip,
    Bzip2,
    Xz,
    Lzma,
    SevenZip,
    Rar,
    Rar5,
    Cab,
    Iso,
    Cpio,
    Ar,
    Xar,
    Lha,
    Lzh,
    Warc,
    Rpm,
    Deb,
}

impl Format {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Zip => "zip",
            Self::Zipx => "zipx",
            Self::Tar => "tar",
            Self::TarGz => "tar.gz",
            Self::TarBz2 => "tar.bz2",
            Self::TarXz => "tar.xz",
            Self::Gzip => "gz",
            Self::Bzip2 => "bz2",
            Self::Xz => "xz",
            Self::Lzma => "lzma",
            Self::SevenZip => "7z",
            Self::Rar => "rar",
            Self::Rar5 => "rar5",
            Self::Cab => "cab",
            Self::Iso => "iso",
            Self::Cpio => "cpio",
            Self::Ar => "ar",
            Self::Xar => "xar",
            Self::Lha => "lha",
            Self::Lzh => "lzh",
            Self::Warc => "warc",
            Self::Rpm => "rpm",
            Self::Deb => "deb",
        }
    }
}

impl fmt::Display for Format {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        output.write_str(self.as_str())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReadMode {
    Container,
    /// Only Gzip, Bzip2, Xz and Lzma are valid stream formats.
    Stream(Format),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EntryKind {
    File,
    Directory,
    Symlink,
    Hardlink,
    Special,
    Junction,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub name: OsString,
    pub size: Option<u64>,
    pub compressed_size: Option<u64>,
    pub kind: EntryKind,
    pub link_target: Option<OsString>,
    pub mode: Option<u32>,
    pub mtime: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Inspection {
    pub entries: Vec<Entry>,
    pub format: Option<Format>,
    pub encrypted: Option<bool>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ErrorKind {
    Io,
    InvalidData,
    InvalidInput,
    Unsupported,
    PasswordRequired,
    IncorrectPassword,
}

#[derive(Debug)]
pub struct CodecError {
    kind: ErrorKind,
    message: String,
    source: Option<io::Error>,
}

impl CodecError {
    pub const fn kind(&self) -> ErrorKind {
        self.kind
    }

    fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            source: None,
        }
    }
}

impl fmt::Display for CodecError {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        output.write_str(&self.message)
    }
}

impl Error for CodecError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.source
            .as_ref()
            .map(|error| error as &(dyn Error + 'static))
    }
}

impl From<io::Error> for CodecError {
    fn from(error: io::Error) -> Self {
        let error = match error.downcast::<Self>() {
            Ok(error) => return error,
            Err(error) => error,
        };
        let kind = match error.kind() {
            io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof => ErrorKind::InvalidData,
            io::ErrorKind::InvalidInput => ErrorKind::InvalidInput,
            _ => ErrorKind::Io,
        };
        Self {
            kind,
            message: error.to_string(),
            source: Some(error),
        }
    }
}

/// Inspect headers. A raw compression stream has one entry with an unknown size.
pub fn inspect(
    path: &Path,
    password: Option<&str>,
    mode: ReadMode,
) -> Result<Inspection, CodecError> {
    if mode == ReadMode::Container && seven_zip::matches_signature(path)? {
        return seven_zip::inspect(path, password);
    }
    native::inspect(path, password, mode)
}

/// Visit entries without creating any files on disk.
///
/// Read the payload to EOF to verify it. For a 7z archive, advancing to another
/// entry can also decode unread payloads in the current compression block.
/// In stream mode the caller supplies the name derived from the input filename.
pub fn visit<E: From<CodecError>>(
    path: &Path,
    password: Option<&str>,
    mode: ReadMode,
    mut visitor: impl FnMut(&Entry, &mut dyn Read) -> Result<(), E>,
) -> Result<(), E> {
    if mode == ReadMode::Container && seven_zip::matches_signature(path)? {
        return seven_zip::visit(path, password, &mut visitor);
    }
    native::visit(path, password, mode, &mut visitor)
}

/// Writes an archive to a stage file supplied by the caller.
pub struct Writer {
    inner: WriterBackend,
    failed: bool,
}

enum WriterBackend {
    Native(native::Writer),
    SevenZip(seven_zip::Writer),
}

impl Writer {
    pub fn new(
        file: File,
        format: Format,
        password: Option<&str>,
        level: Option<u8>,
    ) -> Result<Self, CodecError> {
        let inner = if format == Format::SevenZip {
            WriterBackend::SevenZip(seven_zip::Writer::new(file, password, level)?)
        } else {
            WriterBackend::Native(native::Writer::new(file, format, password, level)?)
        };
        Ok(Self {
            inner,
            failed: false,
        })
    }

    pub fn append(&mut self, entry: &Entry, contents: &mut dyn Read) -> Result<(), CodecError> {
        if self.failed {
            return Err(writer_failed());
        }
        let result = match &mut self.inner {
            WriterBackend::Native(writer) => writer.append(entry, contents),
            WriterBackend::SevenZip(writer) => writer.append(entry, contents),
        };
        self.failed = result.is_err();
        result
    }

    /// Append a solid 7z block, matching Snug's default 7z creation behavior.
    ///
    /// File readers may open their source on their first read. Each is dropped
    /// at EOF before opening the next file. Link and directory data comes from
    /// the entry metadata.
    pub fn append_solid_7z<'a>(
        &mut self,
        entries: impl IntoIterator<Item = (Entry, Box<dyn Read + 'a>)>,
    ) -> Result<(), CodecError> {
        if self.failed {
            return Err(writer_failed());
        }
        let result = match &mut self.inner {
            WriterBackend::SevenZip(writer) => writer.append_solid(entries),
            WriterBackend::Native(_) => Err(CodecError::new(
                ErrorKind::InvalidInput,
                "solid blocks require a 7z writer",
            )),
        };
        self.failed = result.is_err();
        result
    }

    pub fn finish(self) -> Result<File, CodecError> {
        if self.failed {
            return Err(writer_failed());
        }
        match self.inner {
            WriterBackend::Native(writer) => writer.finish(),
            WriterBackend::SevenZip(writer) => writer.finish(),
        }
    }
}

fn writer_failed() -> CodecError {
    CodecError::new(
        ErrorKind::InvalidData,
        "archive writer was aborted by an earlier failure",
    )
}

pub fn can_read(format: Format) -> bool {
    format == Format::SevenZip || native::can_read(format)
}

pub fn can_write(format: Format) -> bool {
    format == Format::SevenZip || native::can_write(format)
}

pub use native::libarchive_version;
