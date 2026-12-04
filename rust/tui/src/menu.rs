use std::ops::Range;

use crate::terminal::{Frame, Key, Screen, Window};
use crate::text::{Style, result_lines, truncate};
use crate::{Abort, Result};

pub(crate) type OptionRow = (String, String);

pub(crate) fn rows(options: &[(&str, &str)]) -> Vec<OptionRow> {
    options
        .iter()
        .map(|&(key, label)| (key.into(), label.into()))
        .collect()
}

pub(crate) fn visible(total: usize, cursor: usize, room: usize) -> Range<usize> {
    if total <= room {
        return 0..total;
    }
    let start = cursor.saturating_sub(room / 2).min(total - room);
    start..start + room
}

pub(crate) fn move_selection(selected: usize, total: usize, down: bool) -> usize {
    if total == 0 || (down && selected + 1 >= total) {
        0
    } else if down {
        selected + 1
    } else if selected == 0 {
        total - 1
    } else {
        selected - 1
    }
}

pub(crate) fn indented(style: Style, text: &str, code: &str) -> String {
    format!("  {}", style.paint(text, code))
}

pub(crate) struct Menu {
    pub title: String,
    pub options: Vec<OptionRow>,
    subtitle: Option<String>,
    pub selected: usize,
    main: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Choice {
    Activate(usize),
    Back,
    Interrupt,
    Unchanged,
}

impl Menu {
    pub fn new(
        title: impl Into<String>,
        options: Vec<OptionRow>,
        subtitle: Option<String>,
    ) -> Self {
        Self {
            title: title.into(),
            options,
            subtitle,
            selected: 0,
            main: false,
        }
    }

    pub fn main(subtitle: String) -> Self {
        let options = rows(&[
            ("1", "Create an archive"),
            ("2", "Extract an archive"),
            ("3", "List archive contents"),
            ("4", "Show archive info"),
            ("5", "Test archive integrity"),
            ("0", "Quit"),
        ]);
        let mut menu = Self::new("Select an action", options, Some(subtitle));
        menu.main = true;
        menu
    }

    pub fn input(&mut self, key: Key) -> Choice {
        match key {
            Key::Up | Key::Down => {
                self.selected = move_selection(self.selected, self.options.len(), key == Key::Down);
                Choice::Unchanged
            }
            Key::Enter if self.selected < self.options.len() => Choice::Activate(self.selected),
            Key::Eof => Choice::Interrupt,
            Key::CtrlC if self.main => Choice::Interrupt,
            Key::Escape | Key::CtrlC | Key::Text('q' | 'Q') => Choice::Back,
            Key::Text(ch) => self
                .options
                .iter()
                .position(|(key, _)| {
                    let mut chars = key.chars();
                    chars.next() == Some(ch) && chars.next().is_none()
                })
                .map_or(Choice::Unchanged, Choice::Activate),
            _ => Choice::Unchanged,
        }
    }

    pub fn render(
        &self,
        window: Window,
        style: Style,
        footer: Vec<String>,
        notice: Option<&str>,
    ) -> Frame {
        let mut lines = if window.full() {
            let bar_width = (window.cols - 6).min(60);
            let bar = "═".repeat(bar_width);
            let header = format!(
                "Snug — archive creation & extraction  v{}",
                env!("CARGO_PKG_VERSION")
            );
            let mut lines = vec![
                String::new(),
                indented(style, &bar, "36"),
                indented(style, &format!("{header:^bar_width$}"), "1;36"),
                indented(style, &bar, "36"),
                String::new(),
            ];
            if let Some(subtitle) = &self.subtitle {
                lines.push(indented(style, &truncate(subtitle, window.cols - 4), "2"));
                lines.push(String::new());
            }
            lines.push(indented(style, &self.title, "1"));
            lines.push(notice.map_or_else(String::new, |notice| indented(style, notice, "1;33")));
            lines
        } else {
            let mut title = self.title.clone();
            if let Some(subtitle) = &self.subtitle {
                title.push_str(" · ");
                title.push_str(subtitle);
            }
            let mut lines = vec![style.paint(title, "1")];
            if let Some(notice) = notice {
                lines.push(indented(style, notice, "1;33"));
            }
            lines
        };
        let room = window.rows.saturating_sub(lines.len() + footer.len());
        if window.full() || self.options.len() <= room {
            lines.extend(
                visible(self.options.len(), self.selected, room)
                    .map(|i| self.option_line(i, style)),
            );
        } else {
            let (pinned, scrolling): (Vec<_>, Vec<_>) = (0..self.options.len()).partition(|&i| {
                matches!(
                    self.options[i].1.as_str(),
                    "Back"
                        | "Quit"
                        | "Create archive"
                        | "Extract archive"
                        | "Test archive"
                        | "Use this selection"
                        | "Use these limits"
                )
            });
            let cursor = scrolling
                .iter()
                .position(|&i| i == self.selected)
                .unwrap_or(0);
            let range = visible(scrolling.len(), cursor, room.saturating_sub(pinned.len()));
            lines.extend(
                scrolling[range]
                    .iter()
                    .chain(&pinned)
                    .map(|&i| self.option_line(i, style)),
            );
        }
        Frame::new(lines, footer)
    }

    fn option_line(&self, index: usize, style: Style) -> String {
        let (key, label) = &self.options[index];
        if index == self.selected {
            format!(
                "  {}{}",
                style.paint("❯", "1;32"),
                style.paint(format!(" {key})  {label}"), "1;37")
            )
        } else {
            format!("    {key})  {label}")
        }
    }

    fn footer(&self, window: Window, style: Style) -> Vec<String> {
        if window.full() {
            let cancel = if self.main {
                "Esc/q/Q/0 quit · Ctrl+C quits with 130"
            } else {
                "Esc/q/Q/Ctrl+C back"
            };
            return vec![
                indented(
                    style,
                    "↑/↓ move · Enter select · single-key shortcut activates",
                    "2",
                ),
                indented(style, cancel, "2"),
            ];
        }
        vec![style.paint(
            if self.main {
                "↑↓ Enter · Esc/q/Q quit · Ctrl+C 130"
            } else {
                "↑↓ Enter · Esc/q/Q/Ctrl+C back"
            },
            "2",
        )]
    }
}

impl Screen for Menu {
    type Output = Result<Option<String>>;

    fn draw(&mut self, window: Window, style: Style) -> Frame {
        self.render(window, style, self.footer(window, style), None)
    }

    fn handle(&mut self, key: Key) -> Option<Self::Output> {
        match self.input(key) {
            Choice::Activate(i) => Some(Ok(Some(self.options[i].0.clone()))),
            Choice::Back => Some(Ok(None)),
            Choice::Interrupt => Some(Err(Abort::Interrupt)),
            Choice::Unchanged => None,
        }
    }
}

pub(crate) struct Pause<'a> {
    lines: &'a [String],
    wrapped: Vec<String>,
    columns: Option<usize>,
    offset: usize,
    page: usize,
}

impl<'a> Pause<'a> {
    pub fn new(lines: &'a [String]) -> Self {
        Self {
            lines,
            wrapped: Vec::new(),
            columns: None,
            offset: 0,
            page: 1,
        }
    }
}

impl Screen for Pause<'_> {
    type Output = Result<()>;

    fn draw(&mut self, window: Window, style: Style) -> Frame {
        if self.columns != Some(window.cols) {
            self.wrapped = result_lines(self.lines, window.cols - 1);
            self.columns = Some(window.cols);
        }
        let footer = if window.full() {
            vec![
                style.paint("↑/↓ scroll · PgUp/PgDn page · Home/End first/last", "2"),
                style.paint("Enter/Esc/Ctrl+C Continue", "2"),
            ]
        } else {
            vec![style.paint("↑↓ PgUp/PgDn Home/End Enter/Esc/Ctrl+C", "2")]
        };
        let room = window.rows.saturating_sub(footer.len());
        let overflow = self.wrapped.len() > room;
        self.page = room.saturating_sub(usize::from(overflow)).max(1);
        self.offset = self
            .offset
            .min(self.wrapped.len().saturating_sub(self.page));
        let end = (self.offset + self.page).min(self.wrapped.len());
        let mut body = self.wrapped[self.offset..end].to_vec();
        if overflow {
            body.push(format!(
                "{} hidden · lines {}-{end} of {}",
                self.wrapped.len() - body.len(),
                self.offset + 1,
                self.wrapped.len()
            ));
        }
        Frame::new(body, footer)
    }

    fn handle(&mut self, key: Key) -> Option<Self::Output> {
        let last = self.wrapped.len().saturating_sub(self.page);
        self.offset = match key {
            Key::Enter | Key::Escape | Key::CtrlC => return Some(Ok(())),
            Key::Eof => return Some(Err(Abort::Interrupt)),
            Key::Up => self.offset.saturating_sub(1),
            Key::Down => (self.offset + 1).min(last),
            Key::PageUp => self.offset.saturating_sub(self.page),
            Key::PageDown => (self.offset + self.page).min(last),
            Key::Home => 0,
            Key::End => last,
            _ => self.offset,
        };
        None
    }
}
