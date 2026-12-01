use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use snug_archive_codecs::{Entry, EntryKind, Format, ReadMode};
use zip::{ZipArchive, read::ZipFile, result::ZipError};

use crate::error::{Error, quoted};
use crate::zip_directory;

const SUFFIXES: &[(&str, Format)] = &[
    (".tar.gz", Format::TarGz),
    (".tar.bz2", Format::TarBz2),
    (".tar.xz", Format::TarXz),
    (".zip", Format::Zip),
    (".tgz", Format::TarGz),
    (".tbz2", Format::TarBz2),
    (".tbz", Format::TarBz2),
    (".txz", Format::TarXz),
    (".tar", Format::Tar),
    (".zipx", Format::Zipx),
    (".7z", Format::SevenZip),
    (".rar5", Format::Rar5),
    (".rar", Format::Rar),
    (".gz", Format::Gzip),
    (".gzip", Format::Gzip),
    (".bz2", Format::Bzip2),
    (".bzip2", Format::Bzip2),
    (".xz", Format::Xz),
    (".lzma", Format::Lzma),
    (".cab", Format::Cab),
    (".iso", Format::Iso),
    (".cpio", Format::Cpio),
    (".ar", Format::Ar),
    (".a", Format::Ar),
    (".xar", Format::Xar),
    (".lha", Format::Lha),
    (".lzh", Format::Lzh),
    (".warc", Format::Warc),
    (".rpm", Format::Rpm),
    (".deb", Format::Deb),
];

pub fn by_suffix(path: &Path) -> Option<Format> {
    let name = path.file_name()?.to_string_lossy().to_ascii_lowercase();
    SUFFIXES
        .iter()
        .find_map(|(suffix, format)| name.ends_with(suffix).then_some(*format))
}

fn is_tar_header(header: &[u8]) -> bool {
    let Some(header) = header.get(..512) else {
        return false;
    };
    if &header[257..262] == b"ustar" {
        return true;
    }
    let checksum = std::str::from_utf8(&header[148..156])
        .ok()
        .and_then(|field| u32::from_str_radix(field.trim_matches(['\0', ' ']), 8).ok());
    let sum = header[..148]
        .iter()
        .chain(&header[156..])
        .map(|&byte| u32::from(byte))
        .sum::<u32>();
    checksum == Some(sum + 8 * 32)
}

fn detect(path: &Path) -> Result<Option<Format>, Error> {
    let extension = by_suffix(path);
    let mut file = File::open(path).map_err(|error| Error::filesystem(error, false))?;
    let mut header = Vec::with_capacity(512);
    (&mut file).take(512).read_to_end(&mut header)?;
    let header = header.as_slice();
    if [b"PK\x03\x04", b"PK\x05\x06", b"PK\x07\x08"]
        .iter()
        .any(|magic| header.starts_with(*magic))
    {
        return Ok(Some(if extension == Some(Format::Zipx) {
            Format::Zipx
        } else {
            Format::Zip
        }));
    }
    for (magic, stream, tar) in [
        (&b"\x1f\x8b"[..], Format::Gzip, Format::TarGz),
        (b"BZh", Format::Bzip2, Format::TarBz2),
        (b"\xfd7zXZ\x00", Format::Xz, Format::TarXz),
    ] {
        if header.starts_with(magic) {
            let mut decoded = Vec::with_capacity(512);
            let is_tar = decoder(path, stream)
                .and_then(|reader| reader.take(512).read_to_end(&mut decoded).map(|_| ()))
                .is_ok()
                && (is_tar_header(&decoded) || extension == Some(tar) && decoded == [0; 512]);
            return Ok(Some(if is_tar { tar } else { stream }));
        }
    }
    for (magic, format) in [
        (&b"7z\xbc\xaf\x27\x1c"[..], Format::SevenZip),
        (b"Rar!\x1a\x07\x01\x00", Format::Rar5),
        (b"Rar!\x1a\x07\x00", Format::Rar),
        (b"MSCF", Format::Cab),
        (b"xar!", Format::Xar),
        (b"\xed\xab\xee\xdb", Format::Rpm),
        (b"WARC/", Format::Warc),
        (b"070701", Format::Cpio),
        (b"070702", Format::Cpio),
        (b"070707", Format::Cpio),
        (b"\xc7\x71", Format::Cpio),
        (b"\x71\xc7", Format::Cpio),
    ] {
        if header.starts_with(magic) {
            return Ok(Some(format));
        }
    }
    if header.starts_with(b"!<thin>\n") {
        return Err(Error::archive(
            "thin AR archives reference external files and are unsupported",
        ));
    }
    if header.starts_with(b"!<arch>\n") {
        let deb = header
            .get(8..24)
            .is_some_and(|name| name.trim_ascii_end() == b"debian-binary/");
        return Ok(Some(if deb { Format::Deb } else { Format::Ar }));
    }
    if matches!(header.get(2..7), Some([b'-', b'l', b'h' | b'z', _, b'-'])) {
        return Ok(Some(Format::Lha));
    }
    file.seek(SeekFrom::Start(32_769))?;
    let mut iso = [0; 5];
    if file.read_exact(&mut iso).is_ok() && &iso == b"CD001" {
        return Ok(Some(Format::Iso));
    }
    if is_tar_header(header) || header == [0; 512] && file.metadata()?.len() >= 1024 {
        return Ok(Some(Format::Tar));
    }
    if let [properties, dictionary @ .., _, _, _, _, _, _, _, _] =
        header.get(..13).unwrap_or_default()
        && *properties < 225
        && let Ok(bytes) = <[u8; 4]>::try_from(dictionary)
    {
        let size = u32::from_le_bytes(bytes);
        if ((12..31).any(|power| size == 1 << power) || (11..30).any(|power| size == 3 << power))
            && decoder(path, Format::Lzma)
                .and_then(|reader| reader.take(512).read_to_end(&mut Vec::new()))
                .is_ok()
        {
            return Ok(Some(Format::Lzma));
        }
    }
    Ok(extension)
}

pub fn is_tar(format: Format) -> bool {
    matches!(
        format,
        Format::Tar | Format::TarGz | Format::TarBz2 | Format::TarXz
    )
}

pub fn is_stream(format: Format) -> bool {
    matches!(
        format,
        Format::Gzip | Format::Bzip2 | Format::Xz | Format::Lzma
    )
}

pub fn decoder(path: &Path, format: Format) -> io::Result<Box<dyn Read>> {
    let file = BufReader::new(File::open(path)?);
    match format {
        Format::Tar => Ok(Box::new(file)),
        Format::TarGz | Format::Gzip => Ok(Box::new(MemberReader {
            current: Some(flate2::bufread::GzDecoder::new(file)),
            start: |file| Ok(flate2::bufread::GzDecoder::new(file)),
            finish: |member| Ok(member.into_inner()),
            zero_padding: true,
        })),
        Format::TarBz2 | Format::Bzip2 => Ok(Box::new(bzip2::read::MultiBzDecoder::new(file))),
        Format::TarXz | Format::Xz => Ok(Box::new(lzma_rust2::XzReader::new(file, true))),
        Format::Lzma => {
            let start = |file| lzma_rust2::LzmaReader::new_mem_limit(file, u32::MAX, None);
            Ok(Box::new(MemberReader {
                current: Some(start(file)?),
                start,
                finish: |member| {
                    let (mut file, buffered) = member.into_parts();
                    file.seek_relative(-(buffered.len() as i64))?;
                    Ok(file)
                },
                zero_padding: false,
            }))
        }
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "format is not a compression stream",
        )),
    }
}

struct MemberReader<D> {
    current: Option<D>,
    start: fn(BufReader<File>) -> io::Result<D>,
    finish: fn(D) -> io::Result<BufReader<File>>,
    zero_padding: bool,
}

impl<D: Read> Read for MemberReader<D> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() {
            return Ok(0);
        }
        while let Some(member) = self.current.as_mut() {
            let count = member.read(output)?;
            if count != 0 {
                return Ok(count);
            }
            let mut file = (self.finish)(self.current.take().expect("completed member"))?;
            loop {
                let bytes = file.fill_buf()?;
                if bytes.is_empty() {
                    return Ok(0);
                }
                let padding = if self.zero_padding {
                    bytes.iter().take_while(|&&byte| byte == 0).count()
                } else {
                    0
                };
                if padding < bytes.len() {
                    file.consume(padding);
                    self.current = Some((self.start)(file)?);
                    break;
                }
                file.consume(padding);
            }
        }
        Ok(0)
    }
}

fn stream_entry(path: &Path, size: Option<u64>) -> Entry {
    let basename = path.file_name().unwrap_or_else(|| OsStr::new(""));
    let bytes = basename.as_bytes();
    let lower = bytes.to_ascii_lowercase();
    let suffix = [
        b".gz".as_slice(),
        b".gzip",
        b".bz2",
        b".bzip2",
        b".xz",
        b".lzma",
    ]
    .into_iter()
    .find(|suffix| lower.ends_with(suffix));
    let name = match suffix {
        Some(suffix) if basename.len() > suffix.len() => {
            OsString::from_vec(bytes[..bytes.len() - suffix.len()].to_vec())
        }
        _ => {
            let mut name = basename.to_os_string();
            name.push(".out");
            name
        }
    };
    Entry {
        name,
        size,
        compressed_size: None,
        kind: EntryKind::File,
        link_target: None,
        mode: None,
        mtime: None,
    }
}

pub struct Archive {
    pub path: PathBuf,
    pub format: Format,
    native_zip: Option<Vec<zip_directory::Record>>,
    libarchive_tar: Cell<bool>,
}

pub struct Info {
    pub entries: Vec<Entry>,
    pub encrypted: Option<bool>,
}

impl Archive {
    pub fn open(path: PathBuf) -> Result<Self, Error> {
        if !path.is_file() {
            return Err(Error::archive(
                "archive file does not exist; check the path",
            ));
        }
        let mut format = detect(&path)?.ok_or_else(|| {
            Error::trusted(
                "cannot determine archive format; run snug formats to see installed formats",
            )
        })?;
        let native_zip = if matches!(format, Format::Zip | Format::Zipx) {
            let archive = open_zip(&path)?;
            let records = zip_directory::read(&path, archive.central_directory_start())?;
            if records
                .iter()
                .all(|record| matches!(record.method, 0 | 8 | 12 | 14 | 20 | 93))
            {
                Some(records)
            } else {
                format = Format::Zipx;
                None
            }
        } else {
            None
        };
        Ok(Self {
            path,
            format,
            native_zip,
            libarchive_tar: Cell::new(false),
        })
    }

    pub fn backend_name(&self) -> &'static str {
        match self.format {
            Format::Zip | Format::Zipx if self.native_zip.is_some() => "native",
            format if is_tar(format) && !self.libarchive_tar.get() => "native",
            format if is_stream(format) => "native-stream",
            Format::SevenZip => "sevenz-rust2",
            _ => "libarchive",
        }
    }

    fn validate_password(&self, password: Option<&str>) -> Result<(), Error> {
        if password.is_some() && (is_tar(self.format) || is_stream(self.format)) {
            return Err(Error::archive(if is_tar(self.format) {
                "TAR archives do not support passwords"
            } else {
                "standalone compression streams do not support passwords"
            }));
        }
        Ok(())
    }

    pub fn require_readable_payloads(
        &self,
        encrypted: Option<bool>,
        operation: &str,
    ) -> Result<(), Error> {
        if matches!(self.format, Format::Rar | Format::Rar5) && encrypted == Some(true) {
            return Err(Error::archive(format!(
                "encrypted RAR {operation} is not supported by the installed libarchive backend"
            )));
        }
        Ok(())
    }

    pub fn inspect(&self, password: Option<&str>, count_stream: bool) -> Result<Info, Error> {
        self.validate_password(password)?;
        if let Some(records) = &self.native_zip {
            return Ok(Info {
                entries: records.iter().map(|record| record.entry.clone()).collect(),
                encrypted: Some(records.iter().any(|record| record.encrypted)),
            });
        }
        match self.format {
            format if is_tar(format) => {
                let mut entries = Vec::new();
                let complete = self.visit_tar(|entry, _| {
                    entries.push(entry.clone());
                    Ok(())
                })?;
                if !complete {
                    // Libarchive handles global PAX attributes and GNU sparse layouts.
                    let info =
                        snug_archive_codecs::inspect(&self.path, password, ReadMode::Container)?;
                    self.libarchive_tar.set(true);
                    entries = info.entries;
                }
                Ok(Info {
                    entries,
                    encrypted: Some(false),
                })
            }
            format if is_stream(format) => {
                let size = if count_stream {
                    Some(io::copy(
                        &mut decoder(&self.path, format)?,
                        &mut io::sink(),
                    )?)
                } else {
                    None
                };
                Ok(Info {
                    entries: vec![stream_entry(&self.path, size)],
                    encrypted: None,
                })
            }
            _ => snug_archive_codecs::inspect(&self.path, password, ReadMode::Container)
                .map(|info| Info {
                    entries: info.entries,
                    encrypted: info.encrypted,
                })
                .map_err(Error::from),
        }
    }

    pub fn visit(
        &self,
        password: Option<&str>,
        mut visitor: impl FnMut(&Entry, &mut dyn Read) -> Result<(), Error>,
    ) -> Result<(), Error> {
        self.validate_password(password)?;
        match self.format {
            Format::Zip | Format::Zipx if self.native_zip.is_some() => {
                let mut archive = open_zip(&self.path)?;
                let records = zip_directory::read(&self.path, archive.central_directory_start())?;
                let mut indices = HashMap::with_capacity(archive.len());
                for index in 0..archive.len() {
                    if let Ok(member) = archive.by_index_raw(index) {
                        indices.insert(member.central_header_start(), index);
                    }
                }
                for record in records {
                    let index = indices.get(&record.header_start).copied();
                    let mut payload = ZipPayload {
                        archive: Some(&mut archive),
                        index,
                        password,
                        encrypted: record.encrypted,
                        reader: None,
                    };
                    // Read the decoded member only if the caller needs its body or its checksum.
                    visitor(&record.entry, &mut payload)?;
                }
                Ok(())
            }
            format if is_tar(format) && !self.libarchive_tar.get() => {
                if self.visit_tar(visitor)? {
                    Ok(())
                } else {
                    Err(Error::archive(
                        "archive changed while reading the TAR entries",
                    ))
                }
            }
            format if is_stream(format) => visitor(
                &stream_entry(&self.path, None),
                &mut decoder(&self.path, format)?,
            ),
            _ => snug_archive_codecs::visit(&self.path, password, ReadMode::Container, visitor),
        }
    }

    fn visit_tar(
        &self,
        mut visitor: impl FnMut(&Entry, &mut dyn Read) -> Result<(), Error>,
    ) -> Result<bool, Error> {
        let mut tar = tar::Archive::new(decoder(&self.path, self.format)?);
        for item in tar.entries().map_err(tar_error)? {
            let mut item = match item {
                Ok(item) => item,
                Err(error)
                    if error.to_string()
                        == "previous block in sparse file was not aligned to 512-byte boundary" =>
                {
                    return Ok(false);
                }
                Err(error) => return Err(tar_error(error)),
            };
            let Some(entry) = tar_entry(&mut item)? else {
                return Ok(false);
            };
            visitor(&entry, &mut item)?;
        }
        // An archive terminator may precede the decoder's integrity trailer.
        io::copy(&mut tar.into_inner(), &mut io::sink()).map_err(tar_error)?;
        Ok(true)
    }
}

fn open_zip(path: &Path) -> Result<ZipArchive<BufReader<File>>, Error> {
    ZipArchive::new(BufReader::new(File::open(path)?)).map_err(zip_error)
}

fn tar_error(error: io::Error) -> Error {
    if error.kind() == io::ErrorKind::UnexpectedEof
        || matches!(
            error.to_string().as_str(),
            "failed to read entire block"
                | "unexpected EOF during skip"
                | "members found describing a future member but no future member found"
        )
    {
        Error::trusted("archive is truncated; obtain a complete copy")
    } else {
        Error::trusted("TAR archive has an invalid header or is corrupt; obtain a complete copy")
    }
}

fn zip_error(error: ZipError) -> Error {
    match error {
        ZipError::InvalidArchive(_) | ZipError::Io(_) => {
            Error::archive("ZIP archive is corrupt or truncated; obtain a complete copy")
        }
        ZipError::UnsupportedArchive(ZipError::PASSWORD_REQUIRED) => Error::password_required(),
        ZipError::InvalidPassword => Error::incorrect_password(),
        _ => Error::archive(error.to_string()),
    }
}

// The lazy reader keeps skipped members from prompting for passwords or opening decoders.
struct ZipPayload<'a> {
    archive: Option<&'a mut ZipArchive<BufReader<File>>>,
    index: Option<usize>,
    password: Option<&'a str>,
    encrypted: bool,
    reader: Option<ZipFile<'a, BufReader<File>>>,
}

impl Read for ZipPayload<'_> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if let Some(archive) = self.archive.take() {
            let index = self.index.ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "unreadable ZIP member")
            })?;
            let reader = match self.password.filter(|_| self.encrypted) {
                Some(password) => archive.by_index_decrypt(index, password.as_bytes()),
                None => archive.by_index(index),
            };
            self.reader = Some(reader.map_err(|error| io::Error::other(zip_error(error)))?);
        }
        let result = self
            .reader
            .as_mut()
            .ok_or_else(|| io::Error::other("unreadable ZIP member"))?
            .read(output);
        result.map_err(|error| {
            if error.kind() == io::ErrorKind::InvalidData && error.to_string() == "Invalid checksum"
            {
                return io::Error::other(Error::trusted(
                    "member data failed its integrity check; obtain a complete copy of the archive",
                ));
            }
            error
        })
    }
}

fn tar_entry<R: Read>(item: &mut tar::Entry<'_, R>) -> Result<Option<Entry>, Error> {
    let header = item.header();
    let kind = match header.entry_type() {
        tar::EntryType::Regular | tar::EntryType::Continuous | tar::EntryType::GNUSparse => {
            EntryKind::File
        }
        tar::EntryType::Directory => EntryKind::Directory,
        tar::EntryType::Symlink => EntryKind::Symlink,
        tar::EntryType::Link => EntryKind::Hardlink,
        tar::EntryType::XGlobalHeader => return Ok(None),
        _ => EntryKind::Special,
    };
    let mut name = item.path_bytes().into_owned();
    if kind == EntryKind::Directory {
        while name.last() == Some(&b'/') {
            name.pop();
        }
    }
    let mut entry = Entry {
        name: OsString::from_vec(name),
        size: Some(item.size()),
        compressed_size: None,
        kind,
        link_target: item
            .link_name_bytes()
            .filter(|value| !value.is_empty())
            .map(|value| OsString::from_vec(value.into_owned())),
        mode: Some(header.mode()? & 0o7777),
        mtime: header.mtime().ok().map(|value| value as f64),
    };
    if let Some(extensions) = item.pax_extensions()? {
        for key in extensions {
            let value = key?;
            if value.key_bytes().starts_with(b"GNU.sparse.") {
                return Ok(None);
            }
            if value.key_bytes() == b"mtime" {
                entry.mtime = value.value().ok().and_then(|text| text.parse().ok());
            }
        }
    }
    Ok(Some(entry))
}

pub fn test_archive(
    archive: &Archive,
    password: Option<&str>,
    cancelled: &dyn Fn() -> bool,
    progress: &mut crate::progress::Progress<'_>,
) -> Result<(usize, usize, u64), Error> {
    let info = archive.inspect(password, false)?;
    archive.require_readable_payloads(info.encrypted, "integrity testing")?;
    crate::policy::validate_structure(&info.entries, &[], 0, true)?;
    if is_tar(archive.format) {
        crate::policy::validate_hardlinks(&info.entries)?;
    }
    let mut files = 0;
    let mut bytes = 0u64;
    let payload_total = info
        .entries
        .iter()
        .filter(|entry| matches!(entry.kind, EntryKind::File | EntryKind::Symlink))
        .map(|entry| entry.size.map(u128::from))
        .sum::<Option<u128>>();
    progress.start(info.entries.len(), payload_total);
    let mut buffer = vec![0; 1024 * 1024];
    archive.visit(password, |entry, payload| {
        crate::extract::check_cancelled(cancelled)?;
        progress.item(&entry.name);
        if entry.kind == EntryKind::File
            || entry.kind == EntryKind::Symlink && entry.link_target.is_none()
        {
            let mut size = 0u64;
            loop {
                crate::extract::check_cancelled(cancelled)?;
                let read = match payload.read(&mut buffer) {
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) => return Err(Error::payload(error, &entry.name)),
                    Ok(read) => read,
                };
                if read == 0 {
                    break;
                }
                progress.chunk(read);
                size = size
                    .checked_add(read as u64)
                    .ok_or_else(|| Error::archive("decoded size exceeds the supported range"))?;
            }
            if let Some(expected) = entry.size
                && size != expected
            {
                return Err(Error::archive(format!(
                    "incomplete archive member {}: expected {expected} bytes, read {size}",
                    quoted(&entry.name)
                )));
            }
            if entry.kind == EntryKind::File {
                files += 1;
            }
            bytes = bytes
                .checked_add(size)
                .ok_or_else(|| Error::archive("decoded size exceeds the supported range"))?;
        }
        Ok(())
    })?;
    Ok((info.entries.len(), files, bytes))
}
