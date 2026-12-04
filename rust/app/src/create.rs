use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use snug_archive_codecs::{Entry, EntryKind, Format};
use zip::write::SimpleFileOptions;

use crate::archive::{by_suffix, is_stream, is_tar};
use crate::error::{Error, quoted};
use crate::extract::{check_cancelled, resolve_missing};
use crate::progress::Progress;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Symlinks {
    Store,
    Follow,
    Skip,
}

pub struct Options {
    pub archive: PathBuf,
    pub sources: Vec<PathBuf>,
    pub format: Option<Format>,
    pub root: Option<PathBuf>,
    pub level: Option<u8>,
    pub links: Symlinks,
    pub force: bool,
}

pub struct Report {
    pub format: Format,
    pub files: u64,
    pub directories: u64,
    pub links: u64,
    pub bytes: u128,
    pub output_bytes: u64,
    pub elapsed: Duration,
    pub skips: Vec<(PathBuf, String)>,
    pub omitted: Vec<OsString>,
}

struct Item {
    source: PathBuf,
    relative: PathBuf,
    metadata: Metadata,
}

pub fn can_write(format: Format) -> bool {
    format == Format::Zip
        || is_tar(format)
        || is_stream(format)
        || matches!(format, Format::SevenZip | Format::Cpio | Format::Ar)
            && snug_archive_codecs::can_write(format)
}

pub fn format_name(value: &str) -> Option<Format> {
    match value {
        "rar5" => Some(Format::Rar5),
        "zipx" => Some(Format::Zipx),
        _ => by_suffix(Path::new(&format!("archive.{value}")))
            .filter(|format| format.as_str() == value),
    }
}

pub fn run(
    options: &Options,
    password: Option<&str>,
    cancelled: &dyn Fn() -> bool,
    progress: &mut Progress<'_>,
) -> Result<Report, Error> {
    let format = options
        .format
        .or_else(|| by_suffix(&options.archive))
        .ok_or_else(|| Error::archive("cannot determine archive format; use --format"))?;
    if !can_write(format) {
        return Err(Error::archive(format!(
            "creation of {format} archives is not supported"
        )));
    }
    if options.archive.exists() && !options.force {
        return Err(Error::archive(
            "archive already exists; use --force to replace it",
        ));
    }
    if password.is_some() && format != Format::SevenZip {
        return Err(Error::archive(format!(
            "password-protected {format} creation is not supported"
        )));
    }
    let mut report = Report {
        format,
        files: 0,
        directories: 0,
        links: 0,
        bytes: 0,
        output_bytes: 0,
        elapsed: Duration::ZERO,
        skips: Vec::new(),
        omitted: Vec::new(),
    };
    let items = collect(options, &mut report.skips, cancelled)?;
    if is_stream(format)
        && (options.sources.len() != 1 || items.len() != 1 || !items[0].metadata.is_file())
    {
        return Err(Error::archive(
            "standalone compression requires exactly one regular-file source",
        ));
    }
    if format == Format::Ar
        && items
            .iter()
            .any(|item| !item.metadata.is_file() || item.relative.components().count() != 1)
    {
        return Err(Error::archive(
            "AR creation requires regular files with flat archive names",
        ));
    }
    let parent = options
        .archive
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|error| Error::filesystem(error, true))?;
    let temporary = tempfile::Builder::new()
        .prefix(".snug-part-")
        .tempfile_in(parent)
        .map_err(|error| Error::filesystem(error, true))?;
    let stage = temporary.reopen()?;
    let start = Instant::now();
    let total = items
        .iter()
        .filter(|item| item.metadata.is_file())
        .map(|item| u128::from(item.metadata.len()))
        .sum();
    progress.start(items.len(), Some(total));
    let mut writer = Writer::new(stage, format, password, options.level)?;
    if let Writer::Codec(codec) = &mut writer
        && format == Format::SevenZip
    {
        write_solid(
            codec,
            &items,
            options.links,
            cancelled,
            progress,
            &mut report,
        )?;
    } else {
        write_entries(
            &mut writer,
            &items,
            options,
            cancelled,
            progress,
            &mut report,
        )?;
    }
    if !report.skips.is_empty() {
        let reason = &report.skips[0].1;
        if options.archive.symlink_metadata().is_ok() {
            return Err(Error::archive(format!(
                "inputs were skipped because of an error ({reason}); the existing archive was preserved"
            )));
        }
        if report.files + report.directories + report.links == 0 {
            return Err(Error::archive(format!(
                "no inputs could be included ({reason}); no archive was created"
            )));
        }
    }
    let file = writer.finish()?;
    let _ = file.sync_all();
    report.output_bytes = file.metadata()?.len();
    drop(file);
    check_cancelled(cancelled)?;
    let staged = temporary.into_temp_path();
    if options.force && report.skips.is_empty() {
        staged
            .persist(&options.archive)
            .map_err(|error| error.error)?;
    } else {
        staged
            .persist_noclobber(&options.archive)
            .map_err(|error| error.error)?;
    }
    report.elapsed = start.elapsed();
    Ok(report)
}

fn write_entries(
    writer: &mut Writer,
    items: &[Item],
    options: &Options,
    cancelled: &dyn Fn() -> bool,
    progress: &mut Progress<'_>,
    report: &mut Report,
) -> Result<(), Error> {
    let mut inodes = HashMap::new();
    for item in items {
        check_cancelled(cancelled)?;
        progress.item(item.relative.as_os_str());
        let Some(mut entry) = prepare_entry(item, report) else {
            continue;
        };
        if is_tar(report.format)
            && options.links != Symlinks::Follow
            && item.metadata.nlink() > 1
            && entry.kind == EntryKind::File
        {
            let key = (item.metadata.dev(), item.metadata.ino());
            if let Some(previous) = inodes.get(&key) {
                entry.kind = EntryKind::Hardlink;
                entry.size = Some(0);
                entry.link_target = Some(OsString::from(previous));
            } else {
                inodes.insert(key, entry.name.clone());
            }
        }
        if entry.kind == EntryKind::File {
            let (file, size) = match open_input(item, options.links) {
                Ok(input) => input,
                Err(error) => {
                    report.skips.push((item.source.clone(), error.to_string()));
                    continue;
                }
            };
            entry.size = Some(size);
            let mut input = Input {
                file,
                cancelled,
                progress,
                count: 0,
            };
            let result = writer.append(&entry, &mut input, options.level);
            check_cancelled(cancelled)?;
            result?;
            if u128::from(size) != input.count {
                return Err(Error::archive(format!(
                    "input size changed during archive creation: {}",
                    quoted(&entry.name)
                )));
            }
            report.bytes += input.count;
            report.files += 1;
        } else {
            writer.append(&entry, &mut io::empty(), options.level)?;
            if entry.kind == EntryKind::Directory {
                report.directories += 1;
            } else {
                report.links += 1;
            }
        }
    }
    Ok(())
}

fn prepare_entry(item: &Item, report: &mut Report) -> Option<Entry> {
    match metadata_entry(item) {
        Ok(entry) if entry.kind == EntryKind::Special => {
            report.omitted.push(entry.name);
            None
        }
        Ok(entry) => Some(entry),
        Err(error) => {
            report.skips.push((item.source.clone(), error.to_string()));
            None
        }
    }
}

fn open_input(item: &Item, links: Symlinks) -> io::Result<(File, u64)> {
    let mut flags = libc::O_NONBLOCK;
    if links != Symlinks::Follow {
        flags |= libc::O_NOFOLLOW;
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open(&item.source)?;
    let current = file.metadata()?;
    if !current.is_file()
        || (current.dev(), current.ino()) != (item.metadata.dev(), item.metadata.ino())
    {
        return Err(io::Error::other("input changed during archive creation"));
    }
    Ok((file, current.len()))
}

fn write_solid(
    writer: &mut snug_archive_codecs::Writer,
    items: &[Item],
    links: Symlinks,
    cancelled: &dyn Fn() -> bool,
    progress: &mut Progress<'_>,
    report: &mut Report,
) -> Result<(), Error> {
    let progress = RefCell::new(progress);
    let mut entries: Vec<(Entry, Box<dyn Read + '_>)> = Vec::with_capacity(items.len());
    for item in items {
        check_cancelled(cancelled)?;
        let Some(mut entry) = prepare_entry(item, report) else {
            progress.borrow_mut().item(item.relative.as_os_str());
            continue;
        };
        if entry.kind == EntryKind::File {
            let size = match open_input(item, links) {
                Ok((_, size)) => size,
                Err(error) => {
                    report.skips.push((item.source.clone(), error.to_string()));
                    progress.borrow_mut().item(item.relative.as_os_str());
                    continue;
                }
            };
            entry.size = Some(size);
            report.files += 1;
            report.bytes += u128::from(size);
            if size > 0 {
                // The solid stream takes one reader per entry. Open only the active file.
                let source = SolidSource {
                    item,
                    file: None,
                    links,
                    size,
                    cancelled,
                    progress: &progress,
                };
                entries.push((entry, Box::new(source)));
                continue;
            }
        } else if entry.kind == EntryKind::Directory {
            report.directories += 1;
        } else {
            report.links += 1;
        }
        progress.borrow_mut().item(&entry.name);
        entries.push((entry, Box::new(io::empty())));
    }
    let result = writer.append_solid_7z(entries);
    check_cancelled(cancelled)?;
    result.map_err(Error::from)
}

struct SolidSource<'a, 'p, 's> {
    item: &'a Item,
    file: Option<File>,
    links: Symlinks,
    size: u64,
    cancelled: &'a dyn Fn() -> bool,
    progress: &'a RefCell<&'p mut Progress<'s>>,
}

impl Read for SolidSource<'_, '_, '_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if (self.cancelled)() {
            return Err(io::Error::other("interrupted"));
        }
        if self.file.is_none() {
            let (file, size) = open_input(self.item, self.links)?;
            if size != self.size {
                return Err(io::Error::other(
                    "input size changed during archive creation",
                ));
            }
            self.file = Some(file);
            self.progress
                .borrow_mut()
                .item(self.item.relative.as_os_str());
        }
        let count = self.file.as_mut().expect("input was opened").read(buffer)?;
        self.progress.borrow_mut().chunk(count);
        Ok(count)
    }
}

fn lexical_absolute(path: &Path) -> io::Result<PathBuf> {
    let mut result = PathBuf::new();
    for part in std::path::absolute(path)?.components() {
        if part == Component::ParentDir {
            result.pop();
        } else {
            result.push(part.as_os_str());
        }
    }
    Ok(result)
}

fn collect(
    options: &Options,
    errors: &mut Vec<(PathBuf, String)>,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<Item>, Error> {
    let root = options.root.as_deref().map(lexical_absolute).transpose()?;
    let archive = resolve_missing(&options.archive)?;
    let mut state = Collection {
        items: Vec::new(),
        archive,
        names: HashMap::new(),
        errors,
        links: options.links,
        cancelled,
    };
    for path in &options.sources {
        check_cancelled(cancelled)?;
        let absolute = lexical_absolute(path)?;
        let relative = match &root {
            Some(root) => absolute
                .strip_prefix(root)
                .map(Path::to_path_buf)
                .map_err(|_| {
                    Error::archive(format!(
                        "{} is not inside root {}",
                        path.display(),
                        root.display()
                    ))
                })?,
            None => absolute.file_name().map(PathBuf::from).unwrap_or_default(),
        };
        match path.symlink_metadata() {
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                return Err(Error::archive(format!(
                    "no such file or directory: {}; check the input path",
                    path.display()
                )));
            }
            Err(error) => state.errors.push((path.clone(), error.to_string())),
            Ok(_) => state.walk(path.clone(), relative, &mut HashSet::new())?,
        }
    }
    Ok(state.items)
}

struct Collection<'a> {
    items: Vec<Item>,
    archive: PathBuf,
    names: HashMap<PathBuf, (PathBuf, u64, u64)>,
    errors: &'a mut Vec<(PathBuf, String)>,
    links: Symlinks,
    cancelled: &'a dyn Fn() -> bool,
}

impl Collection<'_> {
    fn walk(
        &mut self,
        source: PathBuf,
        relative: PathBuf,
        ancestors: &mut HashSet<(u64, u64)>,
    ) -> Result<(), Error> {
        check_cancelled(self.cancelled)?;
        let metadata = match if self.links == Symlinks::Follow {
            source.metadata()
        } else {
            source.symlink_metadata()
        } {
            Ok(metadata) => metadata,
            Err(error) => {
                self.errors.push((source, error.to_string()));
                return Ok(());
            }
        };
        if metadata.is_symlink() && self.links == Symlinks::Skip {
            return Ok(());
        }
        let is_dir = metadata.is_dir();
        let device = metadata.dev();
        let inode = metadata.ino();
        if is_dir && !ancestors.insert((device, inode)) {
            return Ok(());
        }
        if !relative.as_os_str().is_empty() && resolve_missing(&source)? != self.archive {
            if let Some((previous, earlier_device, earlier_inode)) = self.names.get(&relative) {
                if (*earlier_device, *earlier_inode) != (device, inode) {
                    self.errors.push((
                        source.clone(),
                        format!(
                            "archive name {} also belongs to {}",
                            quoted(relative.as_os_str()),
                            previous.display()
                        ),
                    ));
                }
            } else {
                self.names
                    .insert(relative.clone(), (source.clone(), device, inode));
                self.items.push(Item {
                    source: source.clone(),
                    relative: relative.clone(),
                    metadata,
                });
            }
        }
        if is_dir {
            let mut children = source.read_dir()?.collect::<io::Result<Vec<_>>>()?;
            children.sort_by_key(|entry| entry.file_name());
            for child in children {
                self.walk(child.path(), relative.join(child.file_name()), ancestors)?;
            }
            ancestors.remove(&(device, inode));
        }
        Ok(())
    }
}

fn metadata_entry(item: &Item) -> io::Result<Entry> {
    let kind = if item.metadata.is_file() {
        EntryKind::File
    } else if item.metadata.is_dir() {
        EntryKind::Directory
    } else if item.metadata.is_symlink() {
        EntryKind::Symlink
    } else {
        EntryKind::Special
    };
    let link_target = if kind == EntryKind::Symlink {
        Some(fs::read_link(&item.source)?.into_os_string())
    } else {
        None
    };
    let modified = item.metadata.mtime() as f64 + item.metadata.mtime_nsec() as f64 / 1e9;
    Ok(Entry {
        name: item.relative.clone().into_os_string(),
        size: Some(if kind == EntryKind::File {
            item.metadata.len()
        } else {
            0
        }),
        compressed_size: None,
        kind,
        link_target,
        mode: Some(item.metadata.mode() & 0o7777),
        mtime: Some(modified),
    })
}

struct Input<'a, 'p> {
    file: File,
    cancelled: &'a dyn Fn() -> bool,
    progress: &'a mut Progress<'p>,
    count: u128,
}

impl Read for Input<'_, '_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if (self.cancelled)() {
            return Err(io::Error::other("interrupted"));
        }
        let count = self.file.read(buffer)?;
        self.progress.chunk(count);
        self.count += count as u128;
        Ok(count)
    }
}

enum Writer {
    Zip(Box<zip::ZipWriter<File>>),
    Tar(Box<tar::Builder<Encoder>>),
    Stream(Box<Encoder>),
    Codec(Box<snug_archive_codecs::Writer>),
}

impl Writer {
    fn new(
        file: File,
        format: Format,
        password: Option<&str>,
        level: Option<u8>,
    ) -> Result<Self, Error> {
        if format == Format::Zip {
            Ok(Self::Zip(Box::new(zip::ZipWriter::new(file))))
        } else if is_tar(format) {
            Ok(Self::Tar(Box::new(tar::Builder::new(Encoder::new(
                file, format, level,
            )?))))
        } else if is_stream(format) {
            Ok(Self::Stream(Box::new(Encoder::new(file, format, level)?)))
        } else {
            Ok(Self::Codec(Box::new(snug_archive_codecs::Writer::new(
                file, format, password, level,
            )?)))
        }
    }

    fn append(
        &mut self,
        entry: &Entry,
        source: &mut dyn Read,
        level: Option<u8>,
    ) -> Result<(), Error> {
        let writer = match self {
            Self::Zip(writer) => writer,
            Self::Tar(writer) => return append_tar(writer, entry, source),
            Self::Stream(writer) => {
                io::copy(source, writer)?;
                return Ok(());
            }
            Self::Codec(writer) => {
                writer.append(entry, source)?;
                return Ok(());
            }
        };
        let name = entry
            .name
            .to_str()
            .ok_or_else(|| Error::archive("ZIP entry names must be valid UTF-8"))?;
        let options = SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::DEFLATE)
            .compression_level(level.map(i64::from))
            .large_file(entry.size.is_some_and(|size| size >= u64::from(u32::MAX)))
            .unix_permissions(entry.mode.unwrap_or(0o600))
            .last_modified_time(zip_date(entry.mtime));
        match entry.kind {
            EntryKind::Directory => writer.add_directory(name, options).map_err(zip_error),
            EntryKind::Symlink => {
                let link = entry
                    .link_target
                    .as_ref()
                    .and_then(|link| link.to_str())
                    .ok_or_else(|| Error::archive("ZIP symlink target must be valid UTF-8"))?;
                writer.add_symlink(name, link, options).map_err(zip_error)
            }
            _ => {
                writer.start_file(name, options).map_err(zip_error)?;
                io::copy(source, writer)?;
                Ok(())
            }
        }
    }

    fn finish(self) -> Result<File, Error> {
        match self {
            Self::Zip(writer) => writer.finish().map_err(zip_error),
            Self::Tar(writer) => writer.into_inner()?.finish(),
            Self::Stream(writer) => writer.finish(),
            Self::Codec(writer) => writer.finish().map_err(Error::from),
        }
    }
}

fn append_tar(
    writer: &mut tar::Builder<Encoder>,
    entry: &Entry,
    source: &mut dyn Read,
) -> Result<(), Error> {
    let mut header = tar::Header::new_gnu();
    header.set_mode(entry.mode.unwrap_or(0o600));
    header.set_size(entry.size.unwrap_or_default());
    if let Some(seconds) = entry.mtime {
        header.set_mtime(seconds.max(0.0) as u64);
        if seconds < 0.0 || seconds.fract() != 0.0 {
            let precise = seconds.to_string();
            writer.append_pax_extensions([("mtime", precise.as_bytes())])?;
        }
    }
    let kind = match entry.kind {
        EntryKind::Directory => tar::EntryType::Directory,
        EntryKind::Symlink => tar::EntryType::Symlink,
        EntryKind::Hardlink => tar::EntryType::Link,
        _ => tar::EntryType::Regular,
    };
    header.set_entry_type(kind);
    let path = Path::new(&entry.name);
    if let Some(link) = &entry.link_target {
        writer.append_link(&mut header, path, Path::new(link))?;
    } else {
        writer.append_data(&mut header, path, source)?;
    }
    Ok(())
}

enum Encoder {
    Plain(File),
    Gzip(flate2::write::GzEncoder<File>),
    Bzip2(bzip2::write::BzEncoder<File>),
    Xz(Box<lzma_rust2::XzWriter<File>>),
    Lzma(Box<lzma_rust2::LzmaWriter<File>>),
}

impl Encoder {
    fn new(file: File, format: Format, level: Option<u8>) -> Result<Self, Error> {
        let level = u32::from(level.unwrap_or(match format {
            Format::TarGz | Format::TarBz2 | Format::Gzip | Format::Bzip2 => 9,
            _ => 6,
        }));
        match format {
            Format::Tar => Ok(Self::Plain(file)),
            Format::TarGz | Format::Gzip => Ok(Self::Gzip(flate2::write::GzEncoder::new(
                file,
                flate2::Compression::new(level),
            ))),
            Format::TarBz2 | Format::Bzip2 => Ok(Self::Bzip2(bzip2::write::BzEncoder::new(
                file,
                bzip2::Compression::new(level.max(1)),
            ))),
            Format::TarXz | Format::Xz => Ok(Self::Xz(Box::new(lzma_rust2::XzWriter::new(
                file,
                lzma_rust2::XzOptions::with_preset(level),
            )?))),
            Format::Lzma => Ok(Self::Lzma(Box::new(
                lzma_rust2::LzmaWriter::new_use_header(
                    file,
                    &lzma_rust2::LzmaOptions::with_preset(level),
                    None,
                )?,
            ))),
            _ => Err(Error::archive(
                "format cannot be written as a compression stream",
            )),
        }
    }

    fn body(&mut self) -> &mut dyn Write {
        match self {
            Self::Plain(writer) => writer,
            Self::Gzip(writer) => writer,
            Self::Bzip2(writer) => writer,
            Self::Xz(writer) => writer,
            Self::Lzma(writer) => writer,
        }
    }

    fn finish(self) -> Result<File, Error> {
        Ok(match self {
            Self::Plain(file) => file,
            Self::Gzip(writer) => writer.finish()?,
            Self::Bzip2(writer) => writer.finish()?,
            Self::Xz(writer) => writer.finish()?,
            Self::Lzma(writer) => writer.finish()?,
        })
    }
}

impl Write for Encoder {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.body().write(buffer)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.body().flush()
    }
}

fn zip_date(value: Option<f64>) -> zip::DateTime {
    let Some(seconds) = value else {
        return zip::DateTime::default();
    };
    let seconds = seconds as libc::time_t;
    let mut result = std::mem::MaybeUninit::<libc::tm>::uninit();
    // SAFETY: localtime_r initializes the provided result slot on success.
    if unsafe { libc::localtime_r(&seconds, result.as_mut_ptr()) }.is_null() {
        return zip::DateTime::default();
    }
    // SAFETY: The call above returned successfully.
    let value = unsafe { result.assume_init() };
    zip::DateTime::from_date_and_time(
        (value.tm_year + 1900).clamp(1980, 2107) as u16,
        (value.tm_mon + 1) as u8,
        value.tm_mday as u8,
        value.tm_hour as u8,
        value.tm_min as u8,
        value.tm_sec.min(59) as u8,
    )
    .unwrap_or_default()
}

fn zip_error(error: zip::result::ZipError) -> Error {
    Error::archive(error.to_string())
}
