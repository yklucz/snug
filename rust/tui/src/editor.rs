use crate::terminal::{Frame, Key, Screen, Window};
use crate::text::{Style, boundaries, printable, safe, width};

#[derive(Clone, Copy)]
pub(crate) enum Action {
    Submit,
    Browse,
    Cancel,
    Quit,
    Interrupt,
}

pub(crate) struct Editor {
    pub buffer: String,
    cursor: usize,
    history: Vec<String>,
    history_position: usize,
    draft: Option<(String, usize)>,
    label: String,
    context: Vec<String>,
    browse: bool,
    secret: bool,
}

impl Editor {
    pub fn new(
        label: String,
        initial: String,
        context: Vec<String>,
        history: Vec<String>,
        browse: bool,
    ) -> Self {
        Self {
            cursor: initial.len(),
            buffer: initial,
            history_position: history.len(),
            history,
            draft: None,
            label,
            context,
            browse,
            secret: false,
        }
    }

    pub fn password() -> Self {
        let mut editor = Self::new(
            "  Password:".into(),
            String::new(),
            Vec::new(),
            Vec::new(),
            false,
        );
        editor.secret = true;
        editor
    }

    fn recall(&mut self, key: Key) {
        if key == Key::Up && self.history_position > 0 {
            if self.history_position == self.history.len() {
                self.draft = Some((self.buffer.clone(), self.cursor));
            }
            self.history_position -= 1;
            self.buffer.clone_from(&self.history[self.history_position]);
            self.cursor = self.buffer.len();
        } else if key == Key::Down && self.history_position < self.history.len() {
            self.history_position += 1;
            if self.history_position == self.history.len() {
                if let Some((draft, cursor)) = self.draft.take() {
                    self.buffer = draft;
                    self.cursor = cursor;
                }
            } else {
                self.buffer.clone_from(&self.history[self.history_position]);
                self.cursor = self.buffer.len();
            }
        }
    }

    fn insert(&mut self, ch: char) {
        self.buffer.insert(self.cursor, ch);
        let target = self.cursor + ch.len_utf8();
        self.cursor = boundaries(&self.buffer)
            .into_iter()
            .find(|&pos| pos >= target)
            .unwrap_or(self.buffer.len());
    }

    fn erase_word(&mut self, positions: &[usize], cursor: usize) {
        let word_space = |at: usize| {
            self.buffer[positions[at - 1]..positions[at]]
                .chars()
                .all(char::is_whitespace)
        };
        let mut start = cursor;
        while start > 0 && word_space(start) {
            start -= 1;
        }
        while start > 0 && !word_space(start) {
            start -= 1;
        }
        let start = positions[start];
        self.buffer.replace_range(start..self.cursor, "");
        self.cursor = start;
    }

    fn edit(&mut self, key: Key) {
        let positions = boundaries(&self.buffer);
        let at = positions.partition_point(|&pos| pos < self.cursor);
        let previous = positions[at.saturating_sub(1)];
        let following = positions.get(at + 1).copied().unwrap_or(self.buffer.len());
        match key {
            Key::Left => self.cursor = previous,
            Key::Right => self.cursor = following,
            Key::Home | Key::CtrlA => self.cursor = 0,
            Key::End | Key::CtrlE => self.cursor = self.buffer.len(),
            Key::Backspace => {
                self.buffer.replace_range(previous..self.cursor, "");
                self.cursor = previous;
            }
            Key::Delete | Key::CtrlD => self.buffer.replace_range(self.cursor..following, ""),
            Key::CtrlK => self.buffer.truncate(self.cursor),
            Key::CtrlU => {
                self.buffer.replace_range(..self.cursor, "");
                self.cursor = 0;
            }
            Key::CtrlW => self.erase_word(&positions, at),
            Key::Up | Key::Down if !self.secret => self.recall(key),
            Key::Space => self.insert(' '),
            Key::Text(ch) if printable(ch) || matches!(ch, '\u{200c}' | '\u{200d}') => {
                self.insert(ch)
            }
            _ => {}
        }
    }

    fn view(&self, budget: usize) -> (String, usize) {
        if self.secret {
            return (String::new(), 0);
        }
        let positions = boundaries(&self.buffer);
        let units: Vec<_> = positions
            .windows(2)
            .map(|range| {
                let text = safe(&self.buffer[range[0]..range[1]]);
                let cells = width(&text);
                (text, cells)
            })
            .collect();
        let at = positions.partition_point(|&pos| pos < self.cursor);
        let mut start = at;
        let mut cursor_cells = 0;
        while start > 0 && cursor_cells + units[start - 1].1 <= budget {
            start -= 1;
            cursor_cells += units[start].1;
        }
        let mut visible = String::new();
        let mut cells = 0;
        for (text, next) in &units[start..] {
            if cells + next > budget {
                break;
            }
            cells += next;
            visible.push_str(text);
        }
        (visible, cursor_cells)
    }
}

impl Screen for Editor {
    type Output = Action;

    fn draw(&mut self, window: Window, _style: Style) -> Frame {
        let mut body: Vec<_> = self
            .context
            .iter()
            .take(window.rows.saturating_sub(3))
            .cloned()
            .collect();
        let hint = if self.browse {
            "Enter OK · Tab Browse · Esc/Ctrl+C Back"
        } else {
            "Enter: submit · Esc/Ctrl+C: cancel"
        };
        let (visible, cursor) = self.view(window.cols.saturating_sub(4));
        let col = if self.secret {
            body.push(self.label.clone());
            width(&self.label) + 2
        } else {
            body.push(self.label.clone());
            body.push(format!("> {visible}"));
            3 + cursor
        };
        let row = body.len();
        let mut frame = Frame::new(body, vec![hint.into()]);
        frame.cursor = Some((row, col));
        frame
    }

    fn handle(&mut self, key: Key) -> Option<Self::Output> {
        match key {
            Key::Enter => Some(Action::Submit),
            Key::CtrlC if self.secret => Some(Action::Interrupt),
            Key::Escape | Key::CtrlC => Some(Action::Cancel),
            Key::CtrlD if self.buffer.is_empty() && self.secret => Some(Action::Cancel),
            Key::Eof if self.secret => Some(Action::Cancel),
            Key::CtrlD if self.buffer.is_empty() => Some(Action::Quit),
            Key::Eof => Some(Action::Quit),
            Key::Tab if self.browse => Some(Action::Browse),
            key => {
                self.edit(key);
                None
            }
        }
    }

    fn allow_small(&self, key: Key) -> bool {
        matches!(key, Key::Escape | Key::CtrlC | Key::CtrlD | Key::Eof)
    }

    fn require_bare_escape(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editor(initial: &str, history: &[&str]) -> Editor {
        Editor::new(
            "path".into(),
            initial.into(),
            Vec::new(),
            history.iter().map(|s| (*s).into()).collect(),
            false,
        )
    }

    #[test]
    fn editing_moves_by_original_combining_unit_and_preserves_text() {
        let mut editor = editor("a e\u{301} 📦", &[]);
        editor.handle(Key::Left);
        editor.handle(Key::Left);
        editor.handle(Key::Backspace);
        assert_eq!(editor.buffer, "a  📦");
        editor.handle(Key::Text('好'));
        assert_eq!(editor.buffer, "a 好 📦");
        editor.handle(Key::CtrlW);
        assert_eq!(editor.buffer, "a  📦");
    }

    #[test]
    fn history_restores_unsubmitted_draft_and_cursor() {
        let mut editor = editor("draft", &["first", "last"]);
        editor.handle(Key::Left);
        editor.handle(Key::Up);
        assert_eq!(editor.buffer, "last");
        editor.handle(Key::Up);
        assert_eq!(editor.buffer, "first");
        editor.handle(Key::Down);
        editor.handle(Key::Down);
        assert_eq!(editor.buffer, "draft");
        assert_eq!(editor.cursor, 4);
    }

    #[test]
    fn secure_editor_retains_input_without_displaying_it() {
        let mut editor = Editor::password();
        for ch in " top-secret ".chars() {
            editor.handle(Key::Text(ch));
        }
        let frame = editor.draw(Window { cols: 80, rows: 24 }, Style { color: false });
        assert_eq!(editor.buffer, " top-secret ");
        assert!(frame.body.iter().all(|line| !line.contains("top-secret")));
        assert!(matches!(editor.handle(Key::CtrlC), Some(Action::Interrupt)));
    }
}
