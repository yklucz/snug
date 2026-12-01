use std::fmt::Write;
use std::path::Path;

use unicode_general_category::{GeneralCategory as Category, get_general_category};
use unicode_normalization::char::canonical_combining_class;
use unicode_width::UnicodeWidthChar;

#[derive(Clone, Copy)]
pub(crate) struct Style {
    pub color: bool,
}

impl Style {
    pub fn paint(self, text: impl AsRef<str>, codes: &str) -> String {
        let text = text.as_ref();
        if self.color {
            format!("\x1b[{codes}m{text}\x1b[0m")
        } else {
            text.to_owned()
        }
    }
}

pub(crate) fn safe(text: &str) -> String {
    let mut clean = String::with_capacity(text.len());
    for ch in text.chars() {
        if matches!(ch, '\u{0}'..='\u{1f}' | '\u{7f}'..='\u{9f}') {
            let _ = write!(clean, "\\x{:02x}", ch as u32);
        } else {
            clean.push(ch);
        }
    }
    clean
}

pub(crate) fn safe_path(path: &Path) -> String {
    safe(&path.to_string_lossy())
}

pub(crate) fn printable(ch: char) -> bool {
    ch == ' '
        || !matches!(
            get_general_category(ch),
            Category::Control
                | Category::Format
                | Category::Surrogate
                | Category::PrivateUse
                | Category::Unassigned
                | Category::SpaceSeparator
                | Category::LineSeparator
                | Category::ParagraphSeparator
        )
}

pub(crate) fn cell(ch: char) -> usize {
    if canonical_combining_class(ch) != 0
        || matches!(
            get_general_category(ch),
            Category::NonspacingMark
                | Category::EnclosingMark
                | Category::Format
                | Category::Control
                | Category::Surrogate
        )
    {
        return 0;
    }
    if ch.width() == Some(2) { 2 } else { 1 }
}

fn sgr_len(text: &str) -> Option<usize> {
    let tail = text.strip_prefix("\x1b[")?;
    let end = tail.find(|ch: char| !ch.is_ascii_digit() && ch != ';')?;
    (tail.as_bytes()[end] == b'm').then_some(end + 3)
}

fn pieces(mut text: &str) -> impl Iterator<Item = (&str, usize)> {
    std::iter::from_fn(move || {
        if let Some(n) = sgr_len(text) {
            let (part, rest) = text.split_at(n);
            text = rest;
            return Some((part, 0));
        }
        let ch = text.chars().next()?;
        let (part, rest) = text.split_at(ch.len_utf8());
        text = rest;
        Some((part, cell(ch)))
    })
}

pub(crate) fn width(text: &str) -> usize {
    pieces(text).map(|(_, cells)| cells).sum()
}

pub(crate) fn truncate(text: &str, budget: usize) -> String {
    if budget == 0 {
        return String::new();
    }
    if width(text) <= budget {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut used = 0;
    let mut styled = false;
    for (part, cells) in pieces(text) {
        if used + cells >= budget {
            break;
        }
        used += cells;
        styled |= part.starts_with("\x1b[");
        out.push_str(part);
    }
    out.push('…');
    if styled {
        out.push_str("\x1b[0m");
    }
    out
}

pub(crate) fn boundaries(text: &str) -> Vec<usize> {
    let mut result = vec![0];
    result.extend(
        text.char_indices()
            .filter(|&(index, ch)| index != 0 && cell(ch) != 0)
            .map(|(index, _)| index),
    );
    if !text.is_empty() {
        result.push(text.len());
    }
    result
}

fn clusters(text: &str) -> impl DoubleEndedIterator<Item = (&str, usize)> {
    let mut ranges = Vec::new();
    let mut start = 0;
    let mut size = 0;
    for (index, ch) in text.char_indices() {
        let cells = cell(ch);
        if index != 0 && cells != 0 {
            ranges.push((&text[start..index], size));
            start = index;
            size = 0;
        }
        size += cells;
    }
    if !text.is_empty() {
        ranges.push((&text[start..], size));
    }
    ranges.into_iter()
}

fn middle(text: &str, budget: usize) -> String {
    if width(text) <= budget {
        return text.to_owned();
    }
    if budget <= 1 {
        return if budget == 1 {
            "…".into()
        } else {
            String::new()
        };
    }
    let spans: Vec<_> = clusters(text).collect();
    let head_budget = (budget - 1) / 3;
    let mut left = 0;
    let mut right = text.len();
    let mut used = 0;
    for &(group, cells) in &spans {
        if used + cells > head_budget {
            break;
        }
        left += group.len();
        used += cells;
    }
    for (group, cells) in spans.into_iter().rev() {
        if used + cells >= budget {
            break;
        }
        right -= group.len();
        used += cells;
    }
    format!("{}…{}", &text[..left], &text[right..])
}

fn quoted_paths(line: &str, budget: usize) -> String {
    let mut start = None;
    let mut copied = 0;
    let mut out = String::new();
    for (end, quote) in line.match_indices(['\'', '"']) {
        if let Some((index, opening)) = start {
            let path: &str = &line[index + 1..end];
            if opening == quote && path.contains(['/', '\\']) && !url_scheme(path) {
                out.push_str(&line[copied..index + 1]);
                out.push_str(&middle(path, budget));
                out.push_str(quote);
                copied = end + 1;
                start = None;
                continue;
            }
        }
        start = Some((end, quote));
    }
    if copied == 0 {
        return line.to_owned();
    }
    out.push_str(&line[copied..]);
    out
}

fn url_scheme(text: &str) -> bool {
    let Some((scheme, _)) = text.split_once("://") else {
        return false;
    };
    scheme
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphabetic)
        && scheme
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"+.-".contains(&byte))
}

fn bare_paths(line: &str, budget: usize) -> String {
    let mut out = String::with_capacity(line.len());
    let mut cursor = 0;
    let mut word_start = true;
    while cursor < line.len() {
        let rest = &line[cursor..];
        let path_prefix = if rest.starts_with('/') {
            1
        } else if matches!(
            rest.as_bytes(),
            [b'a'..=b'z' | b'A'..=b'Z', b':', b'/' | b'\\', ..]
        ) {
            3
        } else {
            0
        };
        if word_start && path_prefix > 0 {
            let end = rest[path_prefix..]
                .find(|ch: char| ch.is_whitespace() || matches!(ch, '\'' | '"'))
                .map_or(rest.len(), |index| index + path_prefix);
            if end > path_prefix {
                out.push_str(&middle(&rest[..end], budget));
                cursor += end;
                word_start = false;
                continue;
            }
        }
        let Some(ch) = rest.chars().next() else { break };
        out.push(ch);
        word_start = ch.is_whitespace();
        cursor += ch.len_utf8();
    }
    out
}

fn shorten_paths(line: &str, cols: usize) -> String {
    let budget = cols.saturating_sub(10).max(1);
    if let Some(value) = line.strip_prefix("warning: skipped ") {
        return match value.split_once(": ") {
            Some((name, cause)) => format!("warning: skipped {}: {cause}", middle(name, budget)),
            None => format!("warning: skipped {}", middle(value, budget)),
        };
    }
    if let Some((prefix, value)) = line.split_once(' ')
        && matches!(prefix, "Created" | "Tested")
        && let Some((path, rest)) = value.rsplit_once("  [")
    {
        return format!("{prefix} {}  [{rest}", middle(path, budget));
    }
    if line.starts_with("Extracted ")
        && let Some((prefix, path)) = line.split_once(" items to ")
    {
        return format!("{prefix} items to {}", middle(path, budget));
    }
    if let Some((prefix, path)) = line.split_once(": ")
        && matches!(prefix, "Output" | "Archive" | "skipped")
    {
        return format!("{prefix}: {}", middle(path, budget));
    }
    bare_paths(&quoted_paths(line, budget), budget)
}

fn wrap(text: &str, budget: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut used = 0;
    for word in text.split_whitespace() {
        let cells = width(word);
        if !current.is_empty() && used + cells < budget {
            current.push(' ');
            current.push_str(word);
            used += cells + 1;
            continue;
        }
        if !current.is_empty() {
            lines.push(std::mem::take(&mut current));
            used = 0;
        }
        for (group, cells) in clusters(word) {
            if !current.is_empty() && used + cells > budget {
                lines.push(std::mem::take(&mut current));
                used = 0;
            }
            current.push_str(group);
            used += cells;
        }
    }
    lines.push(current);
    lines
}

pub(crate) fn result_lines(lines: &[String], cols: usize) -> Vec<String> {
    let plain: Vec<_> = lines
        .iter()
        .map(|line| {
            let line: String = pieces(line)
                .filter(|(part, _)| !part.starts_with("\x1b["))
                .map(|(part, _)| part)
                .collect();
            safe(line.trim())
        })
        .collect();
    match (
        plain.iter().position(|line| !line.is_empty()),
        plain.iter().rposition(|line| !line.is_empty()),
    ) {
        (Some(first), Some(last)) => plain[first..=last]
            .iter()
            .flat_map(|line| wrap(&shorten_paths(line, cols), cols))
            .collect(),
        _ => Vec::new(),
    }
}

pub(crate) fn human_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut size = bytes as f64;
    for unit in ["KB", "MB", "GB", "TB"] {
        size /= 1024.0;
        if size < 1024.0 {
            return format!("{size:.1} {unit}");
        }
    }
    format!("{size:.1} PB")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trims_at_cell_boundaries_and_closes_style() {
        assert_eq!(width("\x1b[1mấ👀a\x1b[0m"), 4);
        assert_eq!(width("ế\u{301}\u{200d}📦"), 3);
        assert_eq!(truncate("\x1b[1mé好!", 3), "\x1b[1mé…\x1b[0m");
        assert_eq!(safe("☕\x1b\x07"), "☕\\x1b\\x07");
    }

    #[test]
    fn keeps_filename_and_does_not_shorten_urls() {
        let line = "error: '/alpha/beta/file.txt'";
        assert_eq!(shorten_paths(line, 24), "error: '/alp…/file.txt'");
        assert_eq!(
            shorten_paths("error: 'https://example.invalid/alpha/beta/file.txt'", 24),
            "error: 'https://example.invalid/alpha/beta/file.txt'"
        );
        let unclosed = format!("error: '{}", "/".repeat(1_000_000));
        assert_eq!(shorten_paths(&unclosed, 79), unclosed);
    }
}
