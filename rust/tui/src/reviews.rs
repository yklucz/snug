use std::collections::HashSet;
use std::ffi::OsString;

use crate::menu::{Choice, Menu, indented, rows};
use crate::terminal::{Frame, Key, Screen, Window};
use crate::text::{Style, printable, safe};
use crate::{Abort, Result};

const MEMBER_ACTIONS: [(&str, &str); 4] = [
    ("a", "Select all members"),
    ("n", "Select no members"),
    ("r", "Use this selection"),
    ("b", "Back"),
];

pub(crate) struct Members {
    names: Vec<String>,
    marked: Vec<bool>,
    menu: Menu,
    notice: Option<&'static str>,
}

impl Members {
    pub fn new(mut names: Vec<String>, selected: Option<&[String]>) -> Self {
        let mut seen = HashSet::new();
        names.retain(|name| seen.insert(name.clone()));
        let selected =
            selected.map(|names| names.iter().map(String::as_str).collect::<HashSet<_>>());
        let marked = names
            .iter()
            .map(|name| {
                selected
                    .as_ref()
                    .is_none_or(|selected| selected.contains(name.as_str()))
            })
            .collect();
        let mut members = Self {
            names,
            marked,
            menu: Menu::new("Exact archive members", Vec::new(), None),
            notice: None,
        };
        members.refresh();
        members
    }

    fn refresh(&mut self) {
        let count = self.marked.iter().filter(|&&marked| marked).count();
        self.menu.title = format!("Marked ({count}) · Exact archive members");
        let mut options = rows(&MEMBER_ACTIONS);
        options.extend(self.names.iter().zip(&self.marked).enumerate().map(
            |(index, (name, &marked))| {
                let mark = if marked { 'x' } else { ' ' };
                ((index + 1).to_string(), format!("[{mark}] {}", safe(name)))
            },
        ));
        self.menu.options = options;
    }

    fn confirm(&mut self) -> Option<<Self as Screen>::Output> {
        let chosen: Vec<_> = self
            .names
            .iter()
            .zip(&self.marked)
            .filter(|(_, marked)| **marked)
            .map(|(name, _)| name.clone())
            .collect();
        if chosen.is_empty() {
            self.notice = Some("Nothing marked. Space marks; Tab OK.");
            return None;
        }
        let result = (chosen.len() != self.names.len()).then_some(chosen);
        Some(Ok(Some(result)))
    }

    fn activate(&mut self, index: usize) -> Option<<Self as Screen>::Output> {
        match index {
            0 => self.marked.fill(true),
            1 => self.marked.fill(false),
            2 => return self.confirm(),
            3 => return Some(Ok(None)),
            index => {
                if let Some(marked) = self.marked.get_mut(index - MEMBER_ACTIONS.len()) {
                    *marked = !*marked;
                }
            }
        }
        self.notice = None;
        self.refresh();
        None
    }
}

impl Screen for Members {
    /// The outer option means Apply was chosen. The inner option is None for all members.
    type Output = Result<Option<Option<Vec<String>>>>;

    fn draw(&mut self, window: Window, style: Style) -> Frame {
        let footer = if window.full() {
            vec![
                indented(
                    style,
                    "Space toggles member · Enter activates row · Tab / r confirm",
                    "2",
                ),
                indented(
                    style,
                    "↑↓ move · a all · n none · Esc/b/q/Q/Ctrl+C discard",
                    "2",
                ),
            ]
        } else {
            vec![style.paint("Space Mark Tab/r OK Esc/Ctrl+C Cancel", "2")]
        };
        self.menu.render(window, style, footer, self.notice)
    }

    fn handle(&mut self, key: Key) -> Option<Self::Output> {
        match key {
            Key::Tab => self.confirm(),
            Key::Space if self.menu.selected >= MEMBER_ACTIONS.len() => {
                self.activate(self.menu.selected)
            }
            key => match self.menu.input(key) {
                Choice::Activate(index) => self.activate(index),
                Choice::Back => Some(Ok(None)),
                Choice::Interrupt => Some(Err(Abort::Interrupt)),
                Choice::Unchanged => None,
            },
        }
    }
}

const LIMIT_FIELDS: [(char, &str, &str); 4] = [
    ('e', "Selected entries", "--max-files"),
    ('s', "Total decoded bytes", "--max-size"),
    ('f', "Decoded bytes per member", "--max-file-size"),
    ('r', "Compression ratio", "--max-ratio"),
];

#[derive(Clone, Default)]
pub(crate) struct Limits([Option<String>; 4]);

impl Limits {
    pub fn is_set(&self) -> bool {
        self.0.iter().any(Option::is_some)
    }

    pub fn append_args(&self, args: &mut Vec<OsString>) {
        for ((_, _, flag), value) in LIMIT_FIELDS.iter().zip(&self.0) {
            if let Some(value) = value {
                args.push((*flag).into());
                args.push(value.into());
            }
        }
    }
}

pub(crate) struct LimitReview {
    limits: Limits,
    menu: Menu,
    edit: Option<usize>,
    buffer: String,
    notice: Option<&'static str>,
}

impl LimitReview {
    pub fn new(limits: Limits) -> Self {
        let mut review = Self {
            limits,
            menu: Menu::new(
                "Extraction limits",
                Vec::new(),
                Some("K/KB decimal · KiB binary · none clears".into()),
            ),
            edit: None,
            buffer: String::new(),
            notice: None,
        };
        review.refresh();
        review
    }

    fn refresh(&mut self) {
        self.menu.options = LIMIT_FIELDS
            .iter()
            .zip(&self.limits.0)
            .map(|((key, label, _), value)| {
                (
                    key.to_string(),
                    format!("{label}: {}", value.as_deref().unwrap_or("none")),
                )
            })
            .chain(rows(&[
                ("a", "Apply limits"),
                ("b", "Back (discard edits)"),
            ]))
            .collect();
    }

    fn edit_field(&mut self, index: usize, key: Key) -> Option<<Self as Screen>::Output> {
        match key {
            Key::Escape | Key::CtrlC => self.close_edit(),
            Key::Eof => return Some(Err(Abort::Quit)),
            Key::Backspace => {
                self.buffer.pop();
            }
            Key::Space => self.buffer.push(' '),
            Key::Text(ch) if printable(ch) => self.buffer.push(ch),
            Key::Enter => {
                let value = self.buffer.trim();
                let parsed = if value.is_empty() {
                    Ok(self.limits.0[index].clone())
                } else if value.eq_ignore_ascii_case("none") {
                    Ok(None)
                } else {
                    [count, size, size, ratio][index](value).map(Some)
                };
                match parsed {
                    Ok(parsed) => {
                        self.limits.0[index] = parsed;
                        self.close_edit();
                        self.refresh();
                    }
                    Err(reason) => self.notice = Some(reason),
                }
            }
            _ => {}
        }
        None
    }

    fn close_edit(&mut self) {
        self.edit = None;
        self.buffer.clear();
        self.notice = None;
    }
}

impl Screen for LimitReview {
    type Output = Result<Option<Limits>>;

    fn draw(&mut self, window: Window, style: Style) -> Frame {
        if let Some(index) = self.edit {
            let current = self.limits.0[index].as_deref().unwrap_or("none");
            let mut lines = vec![
                style.paint(LIMIT_FIELDS[index].1, "1"),
                format!("Current: {current}"),
                if self.buffer.is_empty() {
                    format!("Value: [{current}]")
                } else {
                    format!("Value: {}", safe(&self.buffer))
                },
            ];
            if let Some(notice) = self.notice {
                lines.push(style.paint(format!("error: {notice}"), "1;33"));
            }
            lines.push("Empty keeps value · none clears".into());
            if matches!(index, 1 | 2) {
                lines.push("K/KB decimal · KiB binary".into());
            }
            let hint = "Enter Save · Esc/Ctrl+C Discard field";
            let footer = if window.full() {
                vec![
                    indented(style, hint, "2"),
                    indented(style, "Apply on the limits screen keeps edits", "2"),
                ]
            } else {
                vec![style.paint(hint, "2")]
            };
            return Frame::new(lines, footer);
        }
        let footer = if window.full() {
            vec![
                indented(style, "↑↓ move · Enter activates · e/s/f/r edit", "2"),
                indented(style, "Tab/a apply · b/Esc/q/Q/Ctrl+C discard edits", "2"),
            ]
        } else {
            vec![style.paint("Tab/a Apply b/Esc/q/Q/Ctrl+C Discard", "2")]
        };
        self.menu.render(window, style, footer, None)
    }

    fn handle(&mut self, key: Key) -> Option<Self::Output> {
        if let Some(index) = self.edit {
            return self.edit_field(index, key);
        }
        if key == Key::Tab {
            return Some(Ok(Some(self.limits.clone())));
        }
        match self.menu.input(key) {
            Choice::Activate(4) => Some(Ok(Some(self.limits.clone()))),
            Choice::Activate(5) | Choice::Back => Some(Ok(None)),
            Choice::Interrupt => Some(Err(Abort::Interrupt)),
            Choice::Activate(field) => {
                self.edit = Some(field);
                None
            }
            Choice::Unchanged => None,
        }
    }
}

pub(crate) fn count(value: &str) -> std::result::Result<String, &'static str> {
    if value.is_empty() || !value.bytes().all(|ch| ch.is_ascii_digit()) {
        return Err("count must be a nonnegative integer");
    }
    let number = value.trim_start_matches('0');
    Ok(if number.is_empty() { "0" } else { number }.to_owned())
}

fn ratio(value: &str) -> std::result::Result<String, &'static str> {
    let value: f64 = value
        .parse()
        .map_err(|_| "ratio must be a finite positive number")?;
    if !value.is_finite() || value <= 0.0 {
        return Err("ratio must be a finite positive number");
    }
    Ok(format!("{value:?}"))
}

fn size(value: &str) -> std::result::Result<String, &'static str> {
    const INVALID: &str =
        "size must be bytes or a decimal K/KB/MB/GB/TB or binary KiB/MiB/GiB/TiB amount";
    if value.len() > 128 {
        return Err(INVALID);
    }
    let end = value
        .find(|ch: char| !ch.is_ascii_digit() && ch != '.')
        .unwrap_or(value.len());
    let (number, unit) = value.split_at(end);
    let scale = match unit {
        "" | "B" => 1,
        "K" | "KB" => 1000,
        "M" | "MB" => 1_000_000,
        "G" | "GB" => 1_000_000_000,
        "T" | "TB" => 1_000_000_000_000,
        "KiB" => 1 << 10,
        "MiB" => 1 << 20,
        "GiB" => 1 << 30,
        "TiB" => 1 << 40,
        _ => return Err(INVALID),
    };
    let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
    if whole.is_empty()
        || (fraction.is_empty() && number.ends_with('.'))
        || !fraction.bytes().all(|ch| ch.is_ascii_digit())
    {
        return Err(INVALID);
    }

    // Convert exactly, including values larger than a machine integer. Digits
    // after the decimal point must all become zero after applying the unit.
    let mut carry = 0;
    for ch in fraction.bytes().rev() {
        let product = u64::from(ch - b'0') * scale + carry;
        if product % 10 != 0 {
            return Err("size must resolve to an exact whole number of bytes");
        }
        carry = product / 10;
    }
    let mut digits = Vec::with_capacity(whole.len() + 13);
    for ch in whole.bytes().rev() {
        let product = u64::from(ch - b'0') * scale + carry;
        digits.push((product % 10) as u8 + b'0');
        carry = product / 10;
    }
    while carry != 0 {
        digits.push((carry % 10) as u8 + b'0');
        carry /= 10;
    }
    let text: String = digits.into_iter().rev().map(char::from).collect();
    count(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_limits_parse_decimal_and_binary_units_exactly() {
        assert_eq!(size("1.25KiB"), Ok("1280".into()));
        assert_eq!(size("0.001K"), Ok("1".into()));
        assert!(size("0.1KiB").is_err());
        assert!(size(".5KiB").is_err());
        assert!(size("1.2.5KiB").is_err());
        assert_eq!(
            size("12345678901234567890123456789012345678901234567890K"),
            Ok("12345678901234567890123456789012345678901234567890000".into())
        );
        assert!(ratio("inf").is_err());
    }

    #[test]
    fn member_edits_preserve_order_and_require_explicit_selection() {
        let mut screen = Members::new(vec!["a/b".into(), "a".into(), "a/b".into()], None);
        screen.handle(Key::Text('n'));
        assert!(screen.handle(Key::Tab).is_none());
        screen.handle(Key::Text('2'));
        let Some(Ok(Some(Some(selection)))) = screen.handle(Key::Tab) else {
            panic!("missing selection")
        };
        assert_eq!(selection, ["a"]);
        assert_eq!(screen.names, ["a/b", "a"]);
    }

    #[test]
    fn limit_draft_requires_apply() {
        let current = Limits::default();
        let mut review = LimitReview::new(current.clone());
        review.handle(Key::Text('e'));
        review.handle(Key::Text('2'));
        review.handle(Key::Enter);
        assert!(matches!(review.handle(Key::Text('b')), Some(Ok(None))));
        assert!(!current.is_set());
        let Some(Ok(Some(applied))) = review.handle(Key::Tab) else {
            panic!("missing apply")
        };
        let mut args = Vec::new();
        applied.append_args(&mut args);
        assert_eq!(args, ["--max-files", "2"]);
    }
}
