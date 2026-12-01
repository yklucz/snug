use std::collections::HashMap;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use crate::editor::{Action, Editor};
use crate::menu::{Menu, OptionRow, Pause, rows};
use crate::operation::{self, Cancelled};
use crate::picker::Picker;
use crate::signals::SignalScope;
use crate::terminal::{Terminal, Window};
use crate::text::{human_bytes, printable, safe, safe_path, truncate};
use crate::{Abort, Backend, Outcome, Result, file_reason, workflows};

const CANCELLED: &str = "  Cancelled.";
const HISTORY_LIMIT: usize = 20;

pub(crate) fn run(backend: &mut impl Backend) -> Result<()> {
    let _signals = SignalScope::enter()?;
    Session {
        terminal: Terminal::enter()?,
        backend,
        history: HashMap::new(),
        last_browse: None,
    }
    .run()
}

pub(crate) struct Session<'a, B> {
    terminal: Terminal,
    pub backend: &'a mut B,
    history: HashMap<String, Vec<String>>,
    last_browse: Option<PathBuf>,
}

impl<B: Backend> Session<'_, B> {
    fn run(mut self) -> Result<()> {
        loop {
            let cwd = std::env::current_dir()?;
            let mut menu = Menu::main(format!("  Working directory: {}", safe_path(&cwd)));
            let Some(choice) = self.terminal.run(&mut menu)?? else {
                return Ok(());
            };
            let output = match choice.as_str() {
                "1" => workflows::create(&mut self, &cwd),
                "2" => workflows::extract(&mut self, &cwd),
                "3" => self.inspect(&cwd, "list"),
                "4" => self.inspect(&cwd, "info"),
                "5" => workflows::test(&mut self, &cwd),
                "0" => return Ok(()),
                _ => continue,
            };
            let lines = match output {
                Ok(lines) => lines,
                Err(Abort::Message(message)) => vec![format!("  error: {}", safe(&message))],
                Err(Abort::Io(error)) if error.kind() != io::ErrorKind::BrokenPipe => {
                    vec![format!("  error: {}", safe(&error.to_string()))]
                }
                Err(abort) => return Err(abort),
            };
            self.pause(&lines)?;
        }
    }

    pub fn choose(
        &mut self,
        title: &str,
        options: Vec<OptionRow>,
        subtitle: Option<String>,
    ) -> Result<Option<String>> {
        self.terminal
            .run(&mut Menu::new(title, options, subtitle))?
    }

    pub fn pause(&mut self, lines: &[String]) -> Result<()> {
        self.terminal.run(&mut Pause::new(lines))?
    }

    pub fn sources(&mut self, cwd: &Path) -> Result<Option<Vec<PathBuf>>> {
        self.pick(cwd.to_path_buf(), false)
    }

    fn pick(&mut self, start: PathBuf, single: bool) -> Result<Option<Vec<PathBuf>>> {
        let mut picker = Picker::new(start, single);
        let result = self.terminal.run(&mut picker)??;
        if single {
            self.last_browse = Some(picker.current);
        }
        Ok(result)
    }

    pub fn archive(&mut self, cwd: &Path) -> Result<Option<PathBuf>> {
        let mut files = Vec::new();
        if let Ok(entries) = fs::read_dir(cwd) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file()
                    && (workflows::archive_format(&path).is_some()
                        || self.backend.recognizes_archive(&path))
                {
                    files.push(path);
                }
            }
        }
        files.sort_by(|left, right| left.file_name().cmp(&right.file_name()));
        if files.is_empty() {
            return self.manual_archive(
                cwd,
                vec!["  (no archives found in the current directory)".into()],
            );
        }
        let mut options: Vec<OptionRow> = files
            .iter()
            .enumerate()
            .map(|(index, path)| {
                let name = safe(&path.file_name().unwrap_or_default().to_string_lossy());
                let size =
                    fs::metadata(path).map_or_else(|_| "?".into(), |meta| human_bytes(meta.len()));
                ((index + 1).to_string(), format!("{name}  ({size})"))
            })
            .collect();
        options.extend(rows(&[("m", "Enter a path manually"), ("b", "Back")]));
        loop {
            let choice = self.choose("Choose an archive", options.clone(), Some(safe_path(cwd)))?;
            match choice.as_deref() {
                None | Some("b") => return Ok(None),
                Some("m") => {
                    if let Some(path) = self.manual_archive(cwd, Vec::new())? {
                        return Ok(Some(path));
                    }
                }
                Some(index) => {
                    if let Ok(index) = index.parse::<usize>()
                        && let Some(path) = files.get(index.saturating_sub(1))
                    {
                        return Ok(Some(path.clone()));
                    }
                }
            }
        }
    }

    fn manual_archive(&mut self, cwd: &Path, mut context: Vec<String>) -> Result<Option<PathBuf>> {
        let mut draft = String::new();
        loop {
            let (action, text) = self.edit("Archive path", "", draft, context.clone(), true)?;
            draft = text;
            let candidate = match action {
                Action::Cancel => return Ok(None),
                Action::Browse => {
                    let start = self.browse_start(cwd, &draft);
                    let Some(picked) = self.pick(start, true)? else {
                        continue;
                    };
                    let Some(path) = picked.into_iter().next() else {
                        continue;
                    };
                    path
                }
                Action::Submit if draft.is_empty() => return Ok(None),
                Action::Submit => PathBuf::from(&draft),
                Action::Quit | Action::Interrupt => unreachable!("edit translates terminal aborts"),
            };
            let metadata = candidate.metadata();
            if metadata.as_ref().is_ok_and(fs::Metadata::is_file) {
                self.remember("Archive path", &candidate.to_string_lossy());
                return Ok(Some(candidate));
            }
            draft = candidate.to_string_lossy().into_owned();
            context = manual_error(&draft, metadata.err().as_ref());
        }
    }

    fn browse_start(&self, cwd: &Path, draft: &str) -> PathBuf {
        if draft.is_empty() {
            return self
                .last_browse
                .as_ref()
                .filter(|folder| folder.is_dir())
                .cloned()
                .unwrap_or_else(|| cwd.into());
        }
        let typed = cwd.join(draft);
        if typed.is_dir() {
            return typed;
        }
        typed
            .parent()
            .filter(|path| path.is_dir())
            .unwrap_or(cwd)
            .to_path_buf()
    }

    fn edit(
        &mut self,
        title: &str,
        default: &str,
        initial: String,
        context: Vec<String>,
        browse: bool,
    ) -> Result<(Action, String)> {
        let default = if default.is_empty() {
            String::new()
        } else {
            format!(" [{}]", safe(default))
        };
        let label = format!("  {}{default}:", safe(title));
        let history = self.history.get(title).cloned().unwrap_or_default();
        let mut editor = Editor::new(label, initial, context, history, browse);
        let action = self.terminal.run(&mut editor)?;
        match action {
            Action::Quit => Err(Abort::Quit),
            Action::Interrupt => Err(Abort::Interrupt),
            _ => Ok((action, editor.buffer)),
        }
    }

    pub fn prompt(
        &mut self,
        title: &str,
        default: &str,
        context: Vec<String>,
    ) -> Result<Option<String>> {
        let (action, text) = self.edit(title, default, String::new(), context, false)?;
        if matches!(action, Action::Cancel) {
            return Ok(None);
        }
        let text = text.trim();
        self.remember(title, text);
        Ok(Some(if text.is_empty() {
            default.to_owned()
        } else {
            text.to_owned()
        }))
    }

    fn remember(&mut self, title: &str, value: &str) {
        if value.is_empty() {
            return;
        }
        let history = self.history.entry(title.to_owned()).or_default();
        if history.last().is_some_and(|previous| previous == value) {
            return;
        }
        if history.len() == HISTORY_LIMIT {
            history.remove(0);
        }
        history.push(value.to_owned());
    }

    pub fn password(
        &mut self,
        current: Option<&str>,
        supported: bool,
        unavailable: &str,
    ) -> Result<Option<String>> {
        if !supported {
            self.pause(&[format!("  {unavailable}")])?;
            return Ok(current.map(str::to_owned));
        }
        let selection = self.choose(
            "Archive password",
            rows(&[
                ("p", "Prompt securely"),
                ("f", "Read a password file"),
                ("n", "Clear password"),
                ("b", "Back"),
            ]),
            None,
        )?;
        match selection.as_deref() {
            Some("n") => Ok(None),
            Some("p") => {
                let mut editor = Editor::password();
                match self.terminal.run(&mut editor)? {
                    Action::Submit => Ok(Some(editor.buffer)),
                    Action::Interrupt => Err(Abort::Interrupt),
                    _ => Ok(current.map(str::to_owned)),
                }
            }
            Some("f") => match self.prompt("Password file", "", Vec::new())? {
                Some(path) if !path.is_empty() => Ok(Some(read_password(Path::new(&path))?)),
                _ => Ok(current.map(str::to_owned)),
            },
            _ => Ok(current.map(str::to_owned)),
        }
    }

    pub fn member_review(
        &mut self,
        archive: &Path,
        password: Option<&str>,
        current: Option<&[String]>,
    ) -> Result<Option<Option<Vec<String>>>> {
        let names = self
            .backend
            .members(archive, password)
            .map_err(|message| Abort::Message(redact(&message, password)))?;
        self.terminal
            .run(&mut crate::reviews::Members::new(names, current))?
    }

    pub fn limit_review(
        &mut self,
        limits: &crate::reviews::Limits,
    ) -> Result<Option<crate::reviews::Limits>> {
        self.terminal
            .run(&mut crate::reviews::LimitReview::new(limits.clone()))?
    }

    fn inspect(&mut self, cwd: &Path, action: &str) -> Result<Vec<String>> {
        let Some(archive) = self.archive(cwd)? else {
            return Ok(vec![CANCELLED.into()]);
        };
        self.terminal.clear()?;
        let mut args = vec![action.into(), archive.as_os_str().to_owned()];
        if action == "list" {
            args.push("-v".into());
        }
        let mut outcome = self.backend.invoke(&args, None);
        clean_lines(&mut outcome, None);
        if outcome.status == 0 && action == "list" {
            let name = archive.file_name().unwrap_or_default().to_string_lossy();
            outcome.lines.insert(
                0,
                format!("  {} — {} entries", safe(&name), outcome.lines.len()),
            );
        }
        Ok(outcome.lines)
    }

    pub fn perform(
        &mut self,
        args: &[OsString],
        password: Option<&str>,
        archive: &Path,
        description: &str,
    ) -> Result<Vec<String>> {
        let action = args
            .first()
            .and_then(|action| action.to_str())
            .unwrap_or_default();
        let before = (action == "create").then(|| archive_stamp(archive));
        let (mut outcome, cancelled) = operation::run(
            &mut self.terminal,
            self.backend,
            args,
            password,
            description,
        )
        .map_err(|error| match error.kind() {
            io::ErrorKind::UnexpectedEof => Abort::Interrupt,
            _ => error.into(),
        })?;
        if outcome.status == 0 && cancelled != Some(Cancelled::Operation) {
            ensure_result_heading(action, &mut outcome.lines);
        }
        clean_lines(&mut outcome, password);
        if cancelled == Some(Cancelled::Enumeration) && outcome.status != 0 {
            return Ok(vec!["  Enumeration cancelled.".into()]);
        }
        if outcome.status == 130 || cancelled == Some(Cancelled::Operation) {
            return Ok(cancellation(action, archive, before, outcome.lines));
        }
        Ok(outcome.lines)
    }
}

fn ensure_result_heading(action: &str, lines: &mut Vec<String>) {
    let heading = match action {
        "create" => "  Creation complete.",
        "extract" => "  Extraction complete.",
        "test" => "Archive is OK.",
        _ => return,
    };
    if let Some(index) = lines.iter().position(|line| {
        line.trim() == heading.trim()
            || action == "create" && line.trim() == "Archive is incomplete."
    }) {
        lines[..=index].rotate_right(1);
    } else {
        lines.insert(0, heading.into());
    }
}

fn manual_error(text: &str, error: Option<&io::Error>) -> Vec<String> {
    let shown = truncate(&safe(text), Window::current().cols.saturating_sub(13));
    let mut lines = vec!["Not a file.".into(), format!("Rejected: \"{shown}\"")];
    let leading = text.len() - text.trim_start_matches(' ').len();
    let trailing = text.len() - text.trim_end_matches(' ').len();
    if leading != 0 || trailing != 0 {
        lines.extend([
            format!("Leading spaces: {leading}"),
            format!("Trailing spaces: {trailing}"),
        ]);
    }
    let stripped = text.trim();
    if stripped != text
        && !stripped.is_empty()
        && !Path::new(text).exists()
        && Path::new(stripped).exists()
    {
        lines.push("Hint: the stripped path exists.".into());
    }
    if let Some(error) = error {
        lines.push(safe(&file_reason(error)));
    }
    lines.extend([
        "Edit the path below.".into(),
        "Enter another path; empty returns.".into(),
    ]);
    lines
}

fn read_password(path: &Path) -> Result<String> {
    let mut text = fs::read_to_string(path).map_err(|error| Abort::Message(file_reason(&error)))?;
    if text.ends_with("\r\n") {
        text.truncate(text.len() - 2);
    } else if text.ends_with(['\r', '\n']) {
        text.pop();
    }
    if text.contains(['\r', '\n']) {
        return Err(Abort::Message(
            "password file must contain exactly one line".into(),
        ));
    }
    Ok(text)
}

fn clean_lines(outcome: &mut Outcome, password: Option<&str>) {
    for line in &mut outcome.lines {
        *line = safe(&redact(line, password));
    }
}

fn redact(line: &str, password: Option<&str>) -> String {
    let Some(password) = password.filter(|secret| !secret.is_empty()) else {
        return line.to_owned();
    };
    let repr = escape_secret(password, false);
    let ascii = escape_secret(password, true);
    let mut patterns = [password, &repr, &ascii];
    patterns.sort_by_key(|text| std::cmp::Reverse(text.len()));
    // Match original text once so a secret shared with the replacement cannot reappear.
    let mut output = String::with_capacity(line.len());
    let mut remaining = line;
    while let Some(ch) = remaining.chars().next() {
        if let Some(secret) = patterns
            .iter()
            .find(|secret| remaining.starts_with(**secret))
        {
            output.push_str("[redacted]");
            remaining = &remaining[secret.len()..];
        } else {
            output.push(ch);
            remaining = &remaining[ch.len_utf8()..];
        }
    }
    output
}

fn escape_secret(secret: &str, ascii: bool) -> String {
    let quote = if secret.contains('\'') && !secret.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut text = String::new();
    for ch in secret.chars() {
        if ch == quote || ch == '\\' {
            text.push('\\');
            text.push(ch);
        } else if ch == '\n' {
            text.push_str("\\n");
        } else if ch == '\r' {
            text.push_str("\\r");
        } else if ch == '\t' {
            text.push_str("\\t");
        } else if !printable(ch) || ascii && !ch.is_ascii() {
            let code = ch as u32;
            let _ = if code <= 0xff {
                write!(text, "\\x{code:02x}")
            } else if code <= 0xffff {
                write!(text, "\\u{code:04x}")
            } else {
                write!(text, "\\U{code:08x}")
            };
        } else {
            text.push(ch);
        }
    }
    text
}

type Stamp = (u64, u64, i64, i64, i64, i64, i64);

fn archive_stamp(path: &Path) -> io::Result<Option<Stamp>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some((
            meta.dev(),
            meta.ino(),
            meta.ctime(),
            meta.ctime_nsec(),
            meta.mtime(),
            meta.mtime_nsec(),
            meta.size() as i64,
        ))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn cancellation(
    action: &str,
    archive: &Path,
    before: Option<io::Result<Option<Stamp>>>,
    notes: Vec<String>,
) -> Vec<String> {
    let mut lines = if action == "create" {
        let state = match (before, archive_stamp(archive)) {
            (Some(Ok(before)), Ok(after)) if before == after => {
                "No archive was created; any existing archive was left unchanged."
            }
            (Some(Ok(_)), Ok(Some(_))) => {
                "The current archive was kept; it may already have been published."
            }
            _ => "Archive state could not be verified; check the output path.",
        };
        vec![
            "Create cancelled.".into(),
            state.into(),
            format!("Output: {}", safe_path(archive)),
        ]
    } else if action == "extract" {
        vec!["Extraction cancelled.".into(), "Files already published were kept; unfinished staged files were removed where possible.".into(),
             format!("Archive: {}", safe_path(archive))]
    } else {
        vec![
            "Test cancelled. No changes were made.".into(),
            format!("Archive: {}", safe_path(archive)),
        ]
    };
    lines.extend(
        notes
            .into_iter()
            .filter(|line| line.starts_with("warning:")),
    );
    lines
}

pub(crate) fn cancelled() -> Vec<String> {
    vec![CANCELLED.into()]
}
