use std::collections::{HashMap, VecDeque};
use std::ffi::{OsStr, OsString};
use std::fs::{self, FileTimes, Metadata, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt, symlink};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use snug_archive_codecs::{Entry, EntryKind};
use tempfile::{Builder, TempPath};

use crate::archive::{Archive, is_tar};
use crate::error::{Error, quoted};
use crate::policy::{self, Budget, Limits};

pub struct Options {
    pub destination: PathBuf,
    pub members: Vec<OsString>,
    pub strip: usize,
    pub overwrite: bool,
    pub metadata: bool,
    pub store_links: bool,
    pub limits: Limits,
}

#[derive(Default)]
pub struct Report {
    pub files: u64,
    pub directories: u64,
    pub symlinks: u64,
    pub bytes: u128,
    pub skipped: Vec<OsString>,
    pub warnings: Vec<String>,
    pub elapsed: Duration,
}

struct StagedFile {
    name: TempPath,
    target: PathBuf,
    entry: Entry,
}

pub fn run(
    archive: &Archive,
    password: Option<&str>,
    options: &Options,
    cancelled: &dyn Fn() -> bool,
    progress: &mut crate::progress::Progress<'_>,
) -> Result<Report, Error> {
    let inspection = archive.inspect(password, false)?;
    archive.require_readable_payloads(inspection.encrypted, "extraction")?;
    let entries = inspection.entries;
    let paths = policy::validate_structure(
        &entries,
        &options.members,
        options.strip,
        options.store_links,
    )?;
    let budget = Budget::new(options.limits);
    let mut warnings = HashMap::new();
    if is_tar(archive.format) {
        policy::validate_hardlinks(&entries)?;
        warnings = omitted_hardlinks(&entries, &paths, options)?;
    }
    budget.preflight(&entries, &options.members)?;
    check_cancelled(cancelled)?;
    fs::create_dir_all(&options.destination).map_err(|error| Error::filesystem(error, true))?;
    let root = options.destination.canonicalize()?;
    let selected = entries
        .iter()
        .filter(|entry| policy::selected(&entry.name, &options.members));
    let bytes = selected
        .clone()
        .filter(|entry| entry.kind == EntryKind::File)
        .map(|entry| entry.size.map(u128::from))
        .sum::<Option<u128>>();
    progress.start(selected.count(), bytes);
    let mut state = Extraction {
        root,
        options,
        budget,
        warnings,
        cancelled,
        progress,
        report: Report::default(),
        files: Vec::new(),
        dirs: Vec::new(),
        links: Vec::new(),
        buffer: vec![0; 1024 * 1024],
    };
    let start = Instant::now();
    let mut seen = 0;
    archive.visit(password, |entry, reader| {
        let Some(before) = entries.get(seen) else {
            return Err(changed());
        };
        if (
            entry.name.as_os_str(),
            entry.kind,
            entry.size,
            &entry.link_target,
        ) != (
            before.name.as_os_str(),
            before.kind,
            before.size,
            &before.link_target,
        ) {
            return Err(changed());
        }
        let path = paths[seen].as_ref();
        seen += 1;
        check_cancelled(state.cancelled)?;
        if policy::selected(&entry.name, &options.members) {
            state.progress.item(&entry.name);
        }
        if let Some(path) = path {
            state.entry(entry, path, reader)?;
        }
        Ok(())
    })?;
    if seen != entries.len() {
        return Err(changed());
    }
    state.publish()?;
    state.report.elapsed = start.elapsed();
    Ok(state.report)
}

fn changed() -> Error {
    Error::archive("archive changed while its entries were being read")
}

pub fn check_cancelled(cancelled: &dyn Fn() -> bool) -> Result<(), Error> {
    if cancelled() {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "interrupted").into());
    }
    Ok(())
}

struct Extraction<'a, 'p> {
    root: PathBuf,
    options: &'a Options,
    budget: Budget,
    warnings: HashMap<OsString, String>,
    cancelled: &'a dyn Fn() -> bool,
    progress: &'a mut crate::progress::Progress<'p>,
    report: Report,
    files: Vec<StagedFile>,
    dirs: Vec<(PathBuf, Entry)>,
    links: Vec<(PathBuf, Entry)>,
    buffer: Vec<u8>,
}

impl Extraction<'_, '_> {
    fn entry(&mut self, entry: &Entry, path: &Path, reader: &mut dyn Read) -> Result<(), Error> {
        if entry.kind == EntryKind::Junction {
            return Err(Error::unsafe_member(format!(
                "unsupported junction in archive: {}",
                quoted(&entry.name)
            )));
        }
        if entry.kind == EntryKind::Special
            || entry.kind == EntryKind::Symlink && !self.options.store_links
        {
            self.report.skipped.push(entry.name.clone());
            return Ok(());
        }
        let target = self.root.join(path);
        let parent = target.parent().ok_or_else(changed)?;
        contained(&self.root, parent)?;
        fs::create_dir_all(parent)
            .map_err(|error| Error::filesystem(error, true).at("member", &entry.name))?;
        contained(&self.root, parent)?;
        let existing = metadata_if_present(&target)?;
        match entry.kind {
            EntryKind::Directory => {
                if existing.as_ref().is_some_and(|value| !value.is_dir())
                    && !remove_target(&target, existing, self.options.overwrite)?
                {
                    self.report.skipped.push(entry.name.clone());
                    return Ok(());
                }
                contained(&self.root, &target)?;
                fs::create_dir_all(&target)?;
                self.dirs.push((target, entry.clone()));
                self.report.directories += 1;
            }
            EntryKind::Symlink => {
                let link = match &entry.link_target {
                    Some(link) => link.clone(),
                    None => self.read_link(entry, reader)?,
                };
                let parts = path.iter().map(OsStr::to_os_string).collect::<Vec<_>>();
                let normalized = policy::validate_link(&entry.name, &parts, &link)?;
                if !resolve_missing(&parent.join(&normalized))?.starts_with(&self.root)
                    || !resolve_missing(&parent.join(&link))?.starts_with(&self.root)
                {
                    return Err(Error::unsafe_member(format!(
                        "refusing to create escaping symlink {} -> {}",
                        quoted(&entry.name),
                        quoted(&link)
                    )));
                }
                if remove_target(&target, existing, self.options.overwrite)? {
                    symlink(&link, &target)?;
                    self.report.symlinks += 1;
                } else {
                    self.report.skipped.push(entry.name.clone());
                }
            }
            EntryKind::Hardlink => {
                if let Some(warning) = self.warnings.get(&entry.name) {
                    self.report.skipped.push(entry.name.clone());
                    self.report.warnings.push(warning.clone());
                } else {
                    self.links.push((target, entry.clone()));
                }
            }
            EntryKind::File => self.stage_file(entry, target, existing, reader)?,
            EntryKind::Special | EntryKind::Junction => unreachable!("handled above"),
        }
        Ok(())
    }

    fn read_link(&mut self, entry: &Entry, reader: &mut dyn Read) -> Result<OsString, Error> {
        let mut value = Vec::new();
        reader
            .take(65_537)
            .read_to_end(&mut value)
            .map_err(|error| Error::payload(error, &entry.name))?;
        if value.len() > 65_536 {
            return Err(Error::unsafe_member(format!(
                "symlink target is too large: {}",
                quoted(&entry.name)
            )));
        }
        self.budget.consume(entry, 0, value.len())?;
        Ok(OsString::from_vec(value))
    }

    fn stage_file(
        &mut self,
        entry: &Entry,
        target: PathBuf,
        existing: Option<Metadata>,
        reader: &mut dyn Read,
    ) -> Result<(), Error> {
        if !self.options.overwrite && existing.is_some() {
            self.report.skipped.push(entry.name.clone());
            return Ok(());
        }
        if existing.is_some_and(|value| value.is_dir()) {
            return Err(directory_conflict(entry));
        }
        let mut temporary = Builder::new()
            .prefix(".snug-part-")
            .tempfile_in(target.parent().ok_or_else(changed)?)
            .map_err(|error| Error::filesystem(error, true).at("member", &entry.name))?;
        let mut length = 0u128;
        loop {
            check_cancelled(self.cancelled)?;
            let count = match reader.read(&mut self.buffer) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(Error::payload(error, &entry.name)),
                Ok(count) => count,
            };
            if count == 0 {
                break;
            }
            self.budget.consume(entry, length, count)?;
            temporary
                .write_all(&self.buffer[..count])
                .map_err(|error| Error::filesystem(error, true).at("member", &entry.name))?;
            self.progress.chunk(count);
            length += count as u128;
        }
        if let Some(size) = entry.size
            && length != u128::from(size)
        {
            return Err(Error::archive(format!(
                "incomplete archive member {}: expected {size} bytes, read {length}",
                quoted(&entry.name)
            )));
        }
        temporary.flush()?;
        let _ = temporary.as_file().sync_all();
        let name = temporary.into_temp_path();
        self.files.push(StagedFile {
            name,
            target,
            entry: entry.clone(),
        });
        self.report.bytes += length;
        Ok(())
    }

    fn publish(&mut self) -> Result<(), Error> {
        for staged in self.files.drain(..) {
            check_cancelled(self.cancelled)?;
            contained(&self.root, staged.target.parent().ok_or_else(changed)?)?;
            let existing = metadata_if_present(&staged.target)?;
            if !self.options.overwrite && existing.is_some() {
                self.report.skipped.push(staged.entry.name);
                continue;
            }
            if existing.is_some_and(|value| value.is_dir()) {
                return Err(directory_conflict(&staged.entry));
            }
            if self.options.overwrite {
                staged
                    .name
                    .persist(&staged.target)
                    .map_err(|error| error.error)?;
            } else if let Err(error) = staged.name.persist_noclobber(&staged.target) {
                if error.error.kind() == io::ErrorKind::AlreadyExists {
                    self.report.skipped.push(staged.entry.name);
                    continue;
                }
                return Err(Error::archive(format!(
                    "exclusive atomic file publication is unavailable for {}: {}",
                    quoted(&staged.entry.name),
                    error.error
                )));
            }
            if self.options.metadata {
                apply_metadata(&staged.target, &staged.entry);
            }
            self.report.files += 1;
        }
        for (target, entry) in self.links.drain(..) {
            check_cancelled(self.cancelled)?;
            contained(&self.root, target.parent().ok_or_else(changed)?)?;
            let name = entry
                .link_target
                .as_deref()
                .unwrap_or_else(|| OsStr::new(""));
            let components = policy::clean_parts(name)?;
            let source = components
                .get(self.options.strip..)
                .filter(|parts| !parts.is_empty());
            if let Some(parts) = source {
                let relative: PathBuf = parts.iter().collect();
                let source = contained(&self.root, &self.root.join(relative))?;
                if source.is_file()
                    && source != resolve_missing(&target)?
                    && remove_target(
                        &target,
                        metadata_if_present(&target)?,
                        self.options.overwrite,
                    )?
                {
                    fs::hard_link(&source, &target)?;
                    self.report.files += 1;
                    continue;
                }
            }
            self.report.skipped.push(entry.name);
        }
        if self.options.metadata {
            self.dirs
                .sort_by_key(|(path, _)| std::cmp::Reverse(path.components().count()));
            for (path, entry) in &self.dirs {
                contained(&self.root, path)?;
                apply_metadata(path, entry);
            }
        }
        Ok(())
    }
}

fn directory_conflict(entry: &Entry) -> Error {
    Error::archive(format!(
        "cannot atomically replace directory with file: {}",
        quoted(&entry.name)
    ))
}

fn omitted_hardlinks(
    entries: &[Entry],
    paths: &[Option<PathBuf>],
    options: &Options,
) -> Result<HashMap<OsString, String>, Error> {
    let mut unavailable = HashMap::new();
    let mut warnings = HashMap::new();
    for (entry, path) in entries.iter().zip(paths) {
        let reason = if !policy::selected(&entry.name, &options.members) {
            Some("target is not selected")
        } else if path.is_none() {
            Some("target was removed by --strip-components")
        } else if entry.kind == EntryKind::Hardlink {
            let link = entry
                .link_target
                .as_deref()
                .unwrap_or_else(|| OsStr::new(""));
            unavailable
                .get(&policy::clean_parts(link)?)
                .copied()
                .map(|reason| {
                    warnings.insert(
                        entry.name.clone(),
                        format!(
                            "hardlink {} -> {} skipped: {reason}",
                            quoted(&entry.name),
                            quoted(link)
                        ),
                    );
                    "target was not extracted because its hardlink source was omitted"
                })
        } else {
            None
        };
        let name = policy::clean_parts(&entry.name)?;
        if let Some(reason) = reason {
            unavailable.insert(name, reason);
        } else {
            unavailable.remove(&name);
        }
    }
    Ok(warnings)
}

fn metadata_if_present(path: &Path) -> io::Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn remove_target(path: &Path, existing: Option<Metadata>, overwrite: bool) -> io::Result<bool> {
    let Some(existing) = existing else {
        return Ok(true);
    };
    if !overwrite {
        return Ok(false);
    }
    if existing.is_dir() {
        fs::remove_dir_all(path)?;
    } else {
        fs::remove_file(path)?;
    }
    Ok(true)
}

fn contained(root: &Path, path: &Path) -> Result<PathBuf, Error> {
    let resolved = resolve_missing(path)?;
    if resolved.starts_with(root) {
        Ok(resolved)
    } else {
        Err(Error::unsafe_member(format!(
            "refusing to write outside destination through a symlink: {}",
            path.display()
        )))
    }
}

pub fn resolve_missing(path: &Path) -> Result<PathBuf, Error> {
    let mut resolved = PathBuf::from("/");
    let mut pending = VecDeque::new();
    let absolute = std::path::absolute(path)?;
    pending.extend(
        absolute
            .components()
            .map(|part| part.as_os_str().to_os_string()),
    );
    let mut links = 0;
    while let Some(part) = pending.pop_front() {
        match Path::new(&part).components().next() {
            Some(Component::RootDir) => resolved = PathBuf::from("/"),
            Some(Component::ParentDir) => {
                resolved.pop();
            }
            Some(Component::Normal(_)) => {
                resolved.push(part);
                let is_link = match fs::symlink_metadata(&resolved) {
                    Ok(metadata) => metadata.is_symlink(),
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                        ) =>
                    {
                        false
                    }
                    Err(error) => return Err(error.into()),
                };
                if is_link {
                    links += 1;
                    if links > 40 {
                        return Err(Error::unsafe_member(
                            "too many symbolic links while resolving destination",
                        ));
                    }
                    let target = fs::read_link(&resolved)?;
                    resolved.pop();
                    for component in target.components().rev() {
                        pending.push_front(component.as_os_str().to_os_string());
                    }
                }
            }
            _ => (),
        }
    }
    Ok(resolved)
}

fn apply_metadata(path: &Path, entry: &Entry) {
    let Ok(file) = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    else {
        return;
    };
    if let Some(mode) = entry.mode.filter(|&mode| mode != 0) {
        let _ = file.set_permissions(fs::Permissions::from_mode(mode & 0o777));
    }
    if let Some(seconds) = entry.mtime.and_then(system_time) {
        let _ = file.set_times(FileTimes::new().set_accessed(seconds).set_modified(seconds));
    }
}

fn system_time(seconds: f64) -> Option<SystemTime> {
    let duration = Duration::try_from_secs_f64(seconds.abs()).ok()?;
    if seconds < 0.0 {
        SystemTime::UNIX_EPOCH.checked_sub(duration)
    } else {
        SystemTime::UNIX_EPOCH.checked_add(duration)
    }
}
