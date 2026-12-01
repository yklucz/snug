use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use unicode_normalization::UnicodeNormalization;

use crate::menu::{indented, move_selection, visible};
use crate::terminal::{Frame, Key, Screen, Window};
use crate::text::{Style, printable, safe, safe_path, width};

struct Entry {
    path: PathBuf,
    label: String,
    sort_key: String,
    search_key: String,
    directory: bool,
    symlink: bool,
}

impl Entry {
    fn read(item: fs::DirEntry) -> Self {
        let name = item.file_name();
        let name = name.to_string_lossy();
        let kind = item.file_type().ok();
        Self {
            path: item.path(),
            label: safe(&name),
            sort_key: name.to_lowercase(),
            search_key: normalize(&name),
            directory: kind.is_some_and(|kind| kind.is_dir()),
            symlink: kind.is_some_and(|kind| kind.is_symlink()),
        }
    }
}

fn normalize(text: &str) -> String {
    text.nfc().collect::<String>().to_lowercase()
}

pub(crate) struct Picker {
    origin: PathBuf,
    pub current: PathBuf,
    single: bool,
    entries: Vec<Entry>,
    cursor: usize,
    filter: String,
    filter_mode: bool,
    marked: BTreeSet<PathBuf>,
    read_error: Option<String>,
    notice: Option<String>,
}

impl Picker {
    pub fn new(origin: PathBuf, single: bool) -> Self {
        let mut picker = Self {
            current: origin.clone(),
            origin,
            single,
            entries: Vec::new(),
            cursor: 0,
            filter: String::new(),
            filter_mode: false,
            marked: BTreeSet::new(),
            read_error: None,
            notice: None,
        };
        picker.reload();
        picker
    }

    fn reload(&mut self) {
        match fs::read_dir(&self.current).and_then(|stream| {
            stream
                .map(|entry| entry.map(Entry::read))
                .collect::<io::Result<Vec<_>>>()
        }) {
            Ok(mut entries) => {
                entries.sort_by(|left, right| {
                    right
                        .directory
                        .cmp(&left.directory)
                        .then_with(|| left.sort_key.cmp(&right.sort_key))
                });
                self.entries = entries;
                self.read_error = None;
            }
            Err(error) => {
                self.entries.clear();
                self.read_error = Some(safe(&error.to_string()));
            }
        }
        self.notice = None;
    }

    fn visible_indices(&self) -> Vec<usize> {
        let needle = normalize(&self.filter);
        self.entries
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| entry.search_key.contains(&needle).then_some(index))
            .collect()
    }

    fn highlighted(&self) -> Option<&Entry> {
        let needle = normalize(&self.filter);
        self.entries
            .iter()
            .filter(|entry| entry.search_key.contains(&needle))
            .nth(self.cursor)
    }

    fn reset_filter(&mut self) {
        self.filter.clear();
        self.filter_mode = false;
        self.cursor = 0;
    }

    fn enter(&mut self) -> bool {
        let Some(entry) = self.highlighted() else {
            return false;
        };
        let can_enter = match fs::symlink_metadata(&entry.path) {
            Ok(metadata) => metadata.is_dir(),
            Err(error) => entry.directory && error.kind() == io::ErrorKind::NotFound,
        };
        if !can_enter {
            return false;
        }
        self.current = entry.path.clone();
        self.reload();
        self.reset_filter();
        true
    }

    fn go_up(&mut self) {
        if !self.single && self.current == self.origin {
            return;
        }
        let Some(parent) = self.current.parent().map(Path::to_path_buf) else {
            return;
        };
        let previous = std::mem::replace(&mut self.current, parent);
        self.reload();
        self.reset_filter();
        self.cursor = self
            .entries
            .iter()
            .position(|entry| entry.path == previous)
            .unwrap_or(0);
    }

    fn toggle_mark(&mut self) {
        if self.single {
            return;
        }
        if let Some(path) = self.highlighted().map(|entry| entry.path.clone()) {
            if !self.marked.remove(&path) {
                self.marked.insert(path);
            }
            self.notice = None;
        }
    }

    fn confirm(&mut self, from_enter: bool) -> Option<Option<Vec<PathBuf>>> {
        if self.single {
            let Some(entry) = self.highlighted() else {
                self.notice = Some("No file highlighted.".into());
                return None;
            };
            match fs::metadata(&entry.path) {
                Ok(metadata) if metadata.is_dir() => {
                    let symlink = fs::symlink_metadata(&entry.path)
                        .is_ok_and(|metadata| metadata.file_type().is_symlink());
                    self.notice = Some(
                        if symlink {
                            "Symlinked directories stay closed."
                        } else {
                            "Choose a file; Enter/→ opens dirs."
                        }
                        .into(),
                    );
                    return None;
                }
                Err(error) if error.kind() != io::ErrorKind::NotFound => {
                    self.notice = Some(safe(&crate::file_reason(&error)));
                    return None;
                }
                _ => {}
            }
            return Some(Some(vec![entry.path.clone()]));
        }
        if !self.marked.is_empty() {
            return Some(Some(self.marked.iter().cloned().collect()));
        }
        if from_enter {
            return Some(self.highlighted().map(|entry| vec![entry.path.clone()]));
        }
        self.notice = Some("Nothing marked. Space marks; Tab OK.".into());
        None
    }

    fn footer(&self, window: Window, style: Style) -> Vec<String> {
        let filtered = self.filter_mode || !self.filter.is_empty();
        if !window.full() {
            let hint = match (self.single, filtered) {
                (true, true) => "↑↓ ←→ Tab OK · Esc Clear · Ctrl+C Back",
                (true, false) => "↑↓ ←→ Tab OK · Esc/Ctrl+C Back / Filter",
                (false, true) => "Space Mark Tab OK Esc Clear Ctrl+C Back",
                (false, false) => "Space Mark Tab OK Esc/Ctrl+C Back",
            };
            return vec![style.paint(hint, "2")];
        }
        if self.single {
            return vec![
                indented(style, "Enter/→ open dir · Enter/Tab choose file", "2"),
                indented(
                    style,
                    "↑↓ move · ← back · Type or / filter · Backspace erase filter",
                    "2",
                ),
                indented(
                    style,
                    "Esc clears filter/cancels · Ctrl+C returns to path · q/Q cancel unfiltered",
                    "2",
                ),
            ];
        }
        let marks = if self.marked.is_empty() {
            style.paint(
                "  Marked (0): Space marks; Tab confirms marked sources",
                "2",
            )
        } else {
            let mut names: Vec<_> = self
                .marked
                .iter()
                .filter_map(|p| p.file_name())
                .map(|name| safe(&name.to_string_lossy()))
                .collect();
            names.sort();
            style.paint(
                format!("  Marked ({}): {}", self.marked.len(), names.join(", ")),
                "1;33",
            )
        };
        vec![
            indented(
                style,
                "Enter/→ open dir · Space mark · Tab use marks · Enter file: marks or file",
                "2",
            ),
            indented(
                style,
                "↑↓ · ← up · Type or / filter · Esc clear/back · Ctrl+C back · q/Q unfiltered",
                "2",
            ),
            marks,
        ]
    }

    fn headers(&self, window: Window, style: Style) -> Vec<String> {
        if window.full() {
            return vec![
                String::new(),
                indented(
                    style,
                    if self.single {
                        "Select an archive"
                    } else {
                        "Select sources to archive"
                    },
                    "1",
                ),
                indented(style, &"─".repeat((window.cols - 6).min(50)), "36"),
                format!(
                    "  {}",
                    breadcrumb(&self.current, &self.origin, window.cols - 4, style)
                ),
                if self.filter.is_empty() {
                    String::new()
                } else {
                    indented(style, &format!("Filter: {}", safe(&self.filter)), "1;33")
                },
            ];
        }
        let location = if self.filter.is_empty() {
            safe_path(&self.current)
        } else {
            format!("Filter: {}", safe(&self.filter))
        };
        let header = if self.single {
            "↵ Open/OK · ".into()
        } else {
            format!("Marked ({}) · ↵ Open/OK · ", self.marked.len())
        };
        vec![style.paint(header, "1") + &location]
    }

    fn entry_line(&self, entry: &Entry, selected: bool, style: Style) -> String {
        let cursor = if selected {
            style.paint("❯", "1;32")
        } else {
            " ".to_owned()
        };
        let name = if entry.directory {
            style.paint(format!("{}/  ▸", entry.label), "1;34")
        } else if entry.symlink {
            style.paint(format!("{}@", entry.label), "36")
        } else {
            entry.label.clone()
        };
        if self.single {
            format!("  {cursor} {name}")
        } else {
            let mark = if self.marked.contains(&entry.path) {
                style.paint("✓", "1;33")
            } else {
                " ".to_owned()
            };
            format!("  {cursor} {mark} {name}")
        }
    }
}

impl Screen for Picker {
    type Output = crate::Result<Option<Vec<PathBuf>>>;

    fn draw(&mut self, window: Window, style: Style) -> Frame {
        let mut body = self.headers(window, style);
        let footer = self.footer(window, style);
        if let Some(notice) = &self.notice {
            body.push(indented(style, notice, "1;33"));
        }
        let room = window.rows.saturating_sub(body.len() + footer.len());
        let indices = self.visible_indices();
        self.cursor = self.cursor.min(indices.len().saturating_sub(1));
        if let Some(error) = &self.read_error {
            body.push(indented(style, &format!("Error: {error}"), "1;31"));
            body.push("  Enter Retry · ← Back".to_owned());
        } else if indices.is_empty() {
            body.push(indented(
                style,
                if self.entries.is_empty() {
                    "(empty directory)"
                } else {
                    "(no matches)"
                },
                "2",
            ));
        } else {
            body.extend(
                visible(indices.len(), self.cursor, room)
                    .map(|i| self.entry_line(&self.entries[indices[i]], i == self.cursor, style)),
            );
        }
        Frame::new(body, footer)
    }

    fn handle(&mut self, key: Key) -> Option<Self::Output> {
        match key {
            Key::Escape if self.filter_mode || !self.filter.is_empty() => self.reset_filter(),
            Key::Eof => return Some(Err(crate::Abort::Interrupt)),
            Key::Escape | Key::CtrlC => return Some(Ok(None)),
            Key::Text('q' | 'Q') if !self.filter_mode && self.filter.is_empty() => {
                return Some(Ok(None));
            }
            Key::Up | Key::Down => {
                self.cursor =
                    move_selection(self.cursor, self.visible_indices().len(), key == Key::Down);
            }
            Key::Left => self.go_up(),
            Key::Right => {
                self.enter();
            }
            Key::Enter if self.read_error.is_some() => self.reload(),
            Key::Enter => {
                if !self.enter() {
                    return self.confirm(true).map(Ok);
                }
            }
            Key::Tab => return self.confirm(false).map(Ok),
            Key::Space => self.toggle_mark(),
            Key::Backspace => {
                if self.filter.pop().is_some() {
                    self.cursor = 0;
                }
            }
            Key::Text('/') => self.filter_mode = true,
            Key::Text(ch) if printable(ch) => {
                self.filter_mode = true;
                self.filter.push(ch);
                self.cursor = 0;
            }
            _ => {}
        }
        None
    }
}

fn breadcrumb(current: &Path, origin: &Path, budget: usize, style: Style) -> String {
    let labels: Vec<_> = current
        .components()
        .map(|part| safe(&part.as_os_str().to_string_lossy()))
        .collect();
    let origin_index = current
        .starts_with(origin)
        .then(|| origin.components().count().saturating_sub(1));
    let widths = |indices: &[Option<usize>]| {
        indices
            .iter()
            .map(|&index| index.map_or(1, |i| width(&labels[i])))
            .sum::<usize>()
            + 3 * indices.len().saturating_sub(1)
    };
    let mut indices = (0..labels.len()).map(Some).collect::<Vec<_>>();
    let budget = budget.saturating_sub(2).max(8);
    if labels.len() > 3 && widths(&indices) > budget {
        indices = vec![
            Some(0),
            None,
            Some(labels.len() - 2),
            Some(labels.len() - 1),
        ];
        if widths(&indices) > budget {
            indices = vec![None];
        }
    }
    let labels = indices
        .into_iter()
        .map(|index| match index {
            Some(i) if Some(i) == origin_index => style.paint(&labels[i], "1;33"),
            Some(i) => labels[i].clone(),
            None => "…".into(),
        })
        .collect::<Vec<_>>();
    format!(
        "{} {}",
        style.paint("⬤", "1;36"),
        labels.join(&style.paint(" › ", "2"))
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nfc_search_preserves_original_path() {
        let name = "Vie\u{323}\u{302}t cafe\u{301} 📦.txt";
        let path = PathBuf::from(name);
        let mut picker = Picker::new(PathBuf::from("."), false);
        picker.entries = vec![Entry {
            path: path.clone(),
            label: safe(name),
            sort_key: name.to_lowercase(),
            search_key: normalize(name),
            directory: false,
            symlink: false,
        }];
        picker.handle(Key::Text('/'));
        for ch in "CAFÉ".chars() {
            picker.handle(Key::Text(ch));
        }
        assert_eq!(picker.highlighted().unwrap().path, path);
        picker.handle(Key::Space);
        assert!(
            matches!(picker.handle(Key::Tab), Some(Ok(Some(paths))) if paths == [path.clone()])
        );
        assert!(picker.handle(Key::Escape).is_none());
        assert_eq!(picker.marked.into_iter().collect::<Vec<_>>(), [path]);
    }

    #[test]
    fn ctrl_c_cancels_instead_of_clearing_the_filter_first() {
        let mut picker = Picker::new(PathBuf::from("."), true);
        picker.handle(Key::Text('/'));
        for ch in "docs".chars() {
            picker.handle(Key::Text(ch));
        }
        assert!(matches!(picker.handle(Key::CtrlC), Some(Ok(None))));
        assert_eq!(picker.filter, "docs");
    }
}
