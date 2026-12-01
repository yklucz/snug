use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::menu::{OptionRow, rows};
use crate::reviews::{Limits, count};
use crate::session::{Session, cancelled};
use crate::text::{safe, safe_path};
use crate::{Abort, Backend, Result, file_reason};

const READ_PASSWORD_UNAVAILABLE: &str = "This format does not support passwords in Snug.";
const WRITE_PASSWORD_UNAVAILABLE: &str =
    "Password-protected creation requires an installed 7z writer.";

const SUFFIXES: &[(&str, &str)] = &[
    (".tar.gz", "tar.gz"),
    (".tar.bz2", "tar.bz2"),
    (".tar.xz", "tar.xz"),
    (".zip", "zip"),
    (".tgz", "tar.gz"),
    (".tbz2", "tar.bz2"),
    (".tbz", "tar.bz2"),
    (".txz", "tar.xz"),
    (".tar", "tar"),
    (".zipx", "zipx"),
    (".7z", "7z"),
    (".rar5", "rar5"),
    (".rar", "rar"),
    (".gz", "gz"),
    (".gzip", "gz"),
    (".bz2", "bz2"),
    (".bzip2", "bz2"),
    (".xz", "xz"),
    (".lzma", "lzma"),
    (".cab", "cab"),
    (".iso", "iso"),
    (".cpio", "cpio"),
    (".ar", "ar"),
    (".a", "ar"),
    (".xar", "xar"),
    (".lha", "lha"),
    (".lzh", "lzh"),
    (".warc", "warc"),
    (".rpm", "rpm"),
    (".deb", "deb"),
];

fn matched_suffix(path: &Path) -> Option<(&'static str, &'static str)> {
    let name = path.file_name()?.to_string_lossy().to_ascii_lowercase();
    SUFFIXES
        .iter()
        .find(|(suffix, _)| name.ends_with(suffix))
        .copied()
}

pub(crate) fn archive_format(path: &Path) -> Option<&'static str> {
    matched_suffix(path).map(|(_, format)| format)
}

fn with_format(path: &Path, format: &str) -> PathBuf {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return path.to_path_buf();
    };
    let stem = matched_suffix(path).map_or(name, |(suffix, _)| &name[..name.len() - suffix.len()]);
    path.with_file_name(format!("{stem}.{format}"))
}

fn password_label(password: Option<&str>, supported: bool, kind: &str) -> String {
    if supported {
        format!(
            "Password: {}",
            if password.is_some() { "set" } else { "none" }
        )
    } else {
        format!("Password: unavailable for this {kind}")
    }
}

fn compression_supported(format: &str) -> bool {
    !matches!(format, "tar" | "cpio" | "ar")
}

struct CreateOptions {
    sources: Vec<PathBuf>,
    supported: Vec<String>,
    output: PathBuf,
    format: String,
    level: Option<String>,
    password: Option<String>,
    symlinks: &'static str,
}

impl CreateOptions {
    fn new(cwd: &Path, sources: Vec<PathBuf>, supported: Vec<String>) -> Result<Self> {
        let format = supported
            .iter()
            .find(|value| value.as_str() == "tar.gz")
            .or_else(|| supported.first())
            .cloned()
            .ok_or_else(|| Abort::Message("no archive writers are available".into()))?;
        let output = cwd.join(format!("archive.{format}"));
        Ok(Self {
            sources,
            supported,
            output,
            format,
            level: None,
            password: None,
            symlinks: "store",
        })
    }

    fn rows(&self) -> Vec<OptionRow> {
        let paths = self
            .sources
            .iter()
            .map(|path| safe_path(path))
            .collect::<Vec<_>>()
            .join(", ");
        let level = if compression_supported(&self.format) {
            self.level.as_deref().unwrap_or("default")
        } else {
            "unavailable for this writer"
        };
        vec![
            (
                "s".into(),
                format!("Sources: {} selected — {paths}", self.sources.len()),
            ),
            ("o".into(), format!("Output: {}", safe_path(&self.output))),
            ("f".into(), format!("Format: {}", self.format)),
            ("l".into(), format!("Compression: {level}")),
            (
                "p".into(),
                password_label(self.password.as_deref(), self.format == "7z", "writer"),
            ),
            ("y".into(), format!("Symlinks: {}", self.symlinks)),
            ("r".into(), "Create archive".into()),
            ("b".into(), "Back".into()),
        ]
    }

    fn set_writer(&mut self, format: String) {
        self.format = format;
        if self.format != "7z" {
            self.password = None;
        }
        if !compression_supported(&self.format) {
            self.level = None;
        }
    }

    fn select_output(&mut self, session: &mut Session<'_, impl Backend>, cwd: &Path) -> Result<()> {
        let default = self.output.to_string_lossy();
        let Some(output) = session.prompt("Output archive", &default, Vec::new())? else {
            return Ok(());
        };
        let path = cwd.join(output);
        if let Some(format) = archive_format(&path) {
            if !self.supported.iter().any(|writer| writer == format) {
                return Err(Abort::Message(format!(
                    "cannot create {format}; choose an installed writer"
                )));
            }
            self.set_writer(format.into());
            self.output = path;
        } else {
            self.output = with_format(&path, &self.format);
        }
        Ok(())
    }

    fn select_format(&mut self, session: &mut Session<'_, impl Backend>) -> Result<()> {
        let mut options: Vec<_> = self
            .supported
            .iter()
            .enumerate()
            .map(|(index, format)| ((index + 1).to_string(), format.clone()))
            .collect();
        options.push(("b".into(), "Back".into()));
        let selected = session.choose("Choose an installed writer", options, None)?;
        if let Some(index) = selected.and_then(|key| key.parse::<usize>().ok())
            && let Some(format) = self.supported.get(index.saturating_sub(1)).cloned()
        {
            self.set_writer(format);
            self.output = with_format(&self.output, &self.format);
        }
        Ok(())
    }

    fn select_level(&mut self, session: &mut Session<'_, impl Backend>) -> Result<()> {
        if !compression_supported(&self.format) {
            return session.pause(&["  This writer does not support a compression level.".into()]);
        }
        let default = self.level.as_deref().unwrap_or("default");
        let mut context = Vec::new();
        loop {
            let Some(level) = session.prompt("Compression (0-9/default)", default, context)? else {
                return Ok(());
            };
            if level.eq_ignore_ascii_case("default") {
                self.level = None;
                return Ok(());
            }
            if let Ok(level) = count(&level)
                && level.len() == 1
            {
                self.level = Some(level);
                return Ok(());
            }
            context = vec!["Use 0-9, or default.".into()];
        }
    }

    fn select_symlinks(&mut self, session: &mut Session<'_, impl Backend>) -> Result<()> {
        let choice = session.choose(
            "Symlink policy",
            rows(&[
                ("s", "Store links"),
                ("f", "Follow links"),
                ("k", "Skip links"),
                ("b", "Back"),
            ]),
            None,
        )?;
        self.symlinks = match choice.as_deref() {
            Some("s") => "store",
            Some("f") => "follow",
            Some("k") => "skip",
            _ => self.symlinks,
        };
        Ok(())
    }

    fn args(&self, cwd: &Path, overwrite: bool) -> Vec<OsString> {
        let mut args = vec![
            "create".into(),
            "--format".into(),
            self.format.as_str().into(),
            "--root".into(),
            cwd.as_os_str().to_owned(),
            "--symlinks".into(),
            self.symlinks.into(),
        ];
        if let Some(level) = &self.level {
            args.extend(["--level".into(), level.into()]);
        }
        if overwrite {
            args.push("--force".into());
        }
        args.push(self.output.as_os_str().to_owned());
        args.extend(self.sources.iter().map(|path| path.as_os_str().to_owned()));
        args
    }
}

pub(crate) fn create(session: &mut Session<'_, impl Backend>, cwd: &Path) -> Result<Vec<String>> {
    let Some(sources) = session.sources(cwd)?.filter(|sources| !sources.is_empty()) else {
        return Ok(vec!["  No sources selected; cancelled.".into()]);
    };
    let mut options = CreateOptions::new(cwd, sources, session.backend.writable_formats())?;
    loop {
        let choice = session.choose(
            "Create archive options",
            options.rows(),
            Some(safe_path(cwd)),
        )?;
        match choice.as_deref() {
            None | Some("b") => return Ok(Vec::new()),
            Some("r") => break,
            Some("s") => {
                if let Some(sources) = session.sources(cwd)?.filter(|sources| !sources.is_empty()) {
                    options.sources = sources;
                }
            }
            Some("o") => options.select_output(session, cwd)?,
            Some("f") => options.select_format(session)?,
            Some("l") => options.select_level(session)?,
            Some("p") => {
                options.password = session.password(
                    options.password.as_deref(),
                    options.format == "7z",
                    WRITE_PASSWORD_UNAVAILABLE,
                )?;
            }
            Some("y") => options.select_symlinks(session)?,
            _ => {}
        }
    }
    let overwrite = match fs::metadata(&options.output) {
        Ok(_) => {
            let prompt = format!("{} exists. Overwrite? (y/N)", options.output.display());
            let response = session.prompt(&prompt, "n", Vec::new())?;
            if !response.is_some_and(|answer| {
                answer.eq_ignore_ascii_case("y") || answer.eq_ignore_ascii_case("yes")
            }) {
                return Ok(vec![
                    "  Cancelled; existing archive was not changed.".into(),
                ]);
            }
            true
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => {
            return Err(Abort::Message(format!(
                "archive {}: {}",
                safe_path(&options.output),
                file_reason(&error)
            )));
        }
    };
    let description = format!("Creating {}…", safe_path(&options.output));
    session.perform(
        &options.args(cwd, overwrite),
        options.password.as_deref(),
        &options.output,
        &description,
    )
}

struct ExtractOptions {
    archive: PathBuf,
    destination: String,
    members: Option<Vec<String>>,
    overwrite: bool,
    preserve_metadata: bool,
    store_symlinks: bool,
    strip_components: String,
    password_supported: bool,
    password: Option<String>,
    limits: Limits,
}

impl ExtractOptions {
    fn new(archive: PathBuf, password_supported: bool) -> Self {
        Self {
            archive,
            destination: ".".into(),
            members: None,
            overwrite: true,
            preserve_metadata: true,
            store_symlinks: true,
            strip_components: "0".into(),
            password_supported,
            password: None,
            limits: Limits::default(),
        }
    }

    fn rows(&self) -> Vec<OptionRow> {
        let members = self.members.as_ref().map_or_else(
            || "all".into(),
            |names| format!("{} exact member(s)", names.len()),
        );
        let overwrite = if self.overwrite { "yes" } else { "no" };
        let metadata = if self.preserve_metadata {
            "preserve"
        } else {
            "skip"
        };
        let symlinks = if self.store_symlinks { "store" } else { "skip" };
        let limits = if self.limits.is_set() { "set" } else { "none" };
        vec![
            (
                "d".into(),
                format!("Destination: {}", safe(&self.destination)),
            ),
            ("m".into(), format!("Members: {members}")),
            ("o".into(), format!("Overwrite: {overwrite}")),
            ("t".into(), format!("Metadata: {metadata}")),
            ("y".into(), format!("Symlinks: {symlinks}")),
            (
                "s".into(),
                format!("Strip components: {}", self.strip_components),
            ),
            (
                "p".into(),
                password_label(self.password.as_deref(), self.password_supported, "format"),
            ),
            ("l".into(), format!("Limits: {limits}")),
            ("r".into(), "Extract archive".into()),
            ("b".into(), "Back".into()),
        ]
    }

    fn select_strip(&mut self, session: &mut Session<'_, impl Backend>) -> Result<()> {
        let mut context = Vec::new();
        loop {
            let Some(raw) = session.prompt("Strip components", &self.strip_components, context)?
            else {
                return Ok(());
            };
            match count(&raw) {
                Ok(count) => {
                    self.strip_components = count;
                    return Ok(());
                }
                Err(message) => context = vec![message.into()],
            }
        }
    }

    fn args(&self) -> Vec<OsString> {
        let symlinks = if self.store_symlinks { "store" } else { "skip" };
        let mut args = vec![
            "extract".into(),
            self.archive.as_os_str().to_owned(),
            "--directory".into(),
            self.destination.as_str().into(),
            "--strip-components".into(),
            self.strip_components.as_str().into(),
            "--symlinks".into(),
            symlinks.into(),
        ];
        if let Some(members) = &self.members {
            for member in members {
                args.push(format!("--member={member}").into());
            }
        }
        if !self.overwrite {
            args.push("--no-overwrite".into());
        }
        if !self.preserve_metadata {
            args.push("--no-metadata".into());
        }
        self.limits.append_args(&mut args);
        args
    }
}

pub(crate) fn extract(session: &mut Session<'_, impl Backend>, cwd: &Path) -> Result<Vec<String>> {
    let Some(archive) = session.archive(cwd)? else {
        return Ok(cancelled());
    };
    let supported = session.backend.supports_password(&archive);
    let mut options = ExtractOptions::new(archive, supported);
    loop {
        let choice = session.choose(
            "Extract archive options",
            options.rows(),
            Some(safe_path(&options.archive)),
        )?;
        match choice.as_deref() {
            None | Some("b") => return Ok(Vec::new()),
            Some("r") => break,
            Some("d") => {
                if let Some(path) =
                    session.prompt("Destination directory", &options.destination, Vec::new())?
                {
                    options.destination = path;
                }
            }
            Some("m") => {
                if let Some(members) = session.member_review(
                    &options.archive,
                    options.password.as_deref(),
                    options.members.as_deref(),
                )? {
                    options.members = members;
                }
            }
            Some("o") => options.overwrite = !options.overwrite,
            Some("t") => options.preserve_metadata = !options.preserve_metadata,
            Some("y") => options.store_symlinks = !options.store_symlinks,
            Some("s") => options.select_strip(session)?,
            Some("p") => {
                options.password = session.password(
                    options.password.as_deref(),
                    supported,
                    READ_PASSWORD_UNAVAILABLE,
                )?
            }
            Some("l") => {
                if let Some(limits) = session.limit_review(&options.limits)? {
                    options.limits = limits;
                }
            }
            _ => {}
        }
    }
    let name = options
        .archive
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    let description = format!(
        "Extracting {} into {}…",
        safe(&name),
        safe(&options.destination)
    );
    session.perform(
        &options.args(),
        options.password.as_deref(),
        &options.archive,
        &description,
    )
}

pub(crate) fn test(session: &mut Session<'_, impl Backend>, cwd: &Path) -> Result<Vec<String>> {
    let Some(archive) = session.archive(cwd)? else {
        return Ok(Vec::new());
    };
    let mut password: Option<String> = None;
    let supported = session.backend.supports_password(&archive);
    loop {
        let choices = vec![
            (
                "p".into(),
                password_label(password.as_deref(), supported, "format"),
            ),
            ("r".into(), "Test archive".into()),
            ("b".into(), "Back".into()),
        ];
        let choice =
            session.choose("Test archive integrity", choices, Some(safe_path(&archive)))?;
        match choice.as_deref() {
            None | Some("b") => return Ok(Vec::new()),
            Some("r") => break,
            Some("p") => {
                password =
                    session.password(password.as_deref(), supported, READ_PASSWORD_UNAVAILABLE)?
            }
            _ => {}
        }
    }
    let args = ["test".into(), archive.as_os_str().to_owned()];
    let description = format!("Testing {}…", safe_path(&archive));
    session.perform(&args, password.as_deref(), &archive, &description)
}
