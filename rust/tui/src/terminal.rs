use std::env;
use std::io::{self, IsTerminal, Write};
use std::mem::MaybeUninit;

use crate::text::{Style, printable, truncate};

const POLL_MS: i32 = 100;
const KEY_MS: i32 = 50;
const RESET: &str = "\x1b[0m";
const HIDE_CURSOR: &str = "\x1b[?25l";
const SHOW_CURSOR: &str = "\x1b[?25h";
const CLEAR: &str = "\x1b[H\x1b[J";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Key {
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Enter,
    Escape,
    Space,
    Tab,
    Backspace,
    Delete,
    CtrlA,
    CtrlC,
    CtrlD,
    CtrlE,
    CtrlK,
    CtrlU,
    CtrlW,
    Text(char),
    Eof,
    Other,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Window {
    pub cols: usize,
    pub rows: usize,
}

impl Window {
    pub fn small(self) -> bool {
        self.cols < 40 || self.rows < 10
    }

    pub fn full(self) -> bool {
        self.cols >= 80 && self.rows >= 24
    }

    pub fn current() -> Self {
        let mut size = MaybeUninit::<libc::winsize>::uninit();
        // SAFETY: `size` is writable and TIOCGWINSZ initializes it on success.
        let result =
            unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, size.as_mut_ptr()) };
        // SAFETY: only read the buffer after ioctl reports success.
        let size = (result == 0).then(|| unsafe { size.assume_init() });
        Self {
            cols: dimension("COLUMNS", size.map(|size| size.ws_col), 100),
            rows: dimension("LINES", size.map(|size| size.ws_row), 30),
        }
    }
}

fn dimension(name: &str, measured: Option<u16>, fallback: usize) -> usize {
    env::var(name)
        .ok()
        .and_then(|value| value.parse::<u16>().ok())
        .filter(|size| *size > 0)
        .or(measured.filter(|size| *size > 0))
        .map_or(fallback, usize::from)
}

pub(crate) struct Frame {
    pub body: Vec<String>,
    pub footer: Vec<String>,
    pub cursor: Option<(usize, usize)>,
}

impl Frame {
    pub fn new(body: Vec<String>, footer: Vec<String>) -> Self {
        Self {
            body,
            footer,
            cursor: None,
        }
    }

    fn too_small() -> Self {
        Self::new(
            [
                "Terminal too small",
                "Minimum: 40x10",
                "Esc: back · Ctrl+C: cancel/quit",
            ]
            .map(str::to_owned)
            .to_vec(),
            Vec::new(),
        )
    }
}

pub(crate) trait Screen {
    type Output;

    fn draw(&mut self, window: Window, style: Style) -> Frame;
    fn handle(&mut self, key: Key) -> Option<Self::Output>;

    fn allow_small(&self, key: Key) -> bool {
        matches!(key, Key::Escape | Key::CtrlC | Key::Eof)
    }

    fn require_bare_escape(&self) -> bool {
        false
    }
}

pub(crate) fn available() -> bool {
    io::stdin().is_terminal() && io::stdout().is_terminal()
}

pub(crate) struct Terminal {
    style: Style,
    pending: Option<u8>,
}

impl Terminal {
    pub fn enter() -> io::Result<Self> {
        let color = !env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty())
            && !env::var("TERM").is_ok_and(|value| value.eq_ignore_ascii_case("dumb"));
        let terminal = Self {
            style: Style { color },
            pending: None,
        };
        let mut stdout = io::stdout().lock();
        write!(stdout, "\x1b[?1049h{HIDE_CURSOR}{CLEAR}")?;
        stdout.flush()?;
        Ok(terminal)
    }

    pub fn run<S: Screen>(&mut self, screen: &mut S) -> io::Result<S::Output> {
        let _raw = RawMode::enter()?;
        let mut rendered = None;
        loop {
            let window = Window::current();
            if rendered != Some(window) {
                let frame = if window.small() {
                    Frame::too_small()
                } else {
                    screen.draw(window, self.style)
                };
                present(&frame, window)?;
                rendered = Some(window);
            }
            let Some(key) = self.read_key()? else {
                continue;
            };
            // The window can shrink while waiting for input.
            if Window::current().small() && !screen.allow_small(key) {
                continue;
            }
            if key == Key::Escape && self.pending.is_some() && screen.require_bare_escape() {
                continue;
            }
            if let Some(outcome) = screen.handle(key) {
                present_cursor(false)?;
                return Ok(outcome);
            }
            rendered = None;
        }
    }

    pub fn clear(&self) -> io::Result<()> {
        let mut stdout = io::stdout().lock();
        write!(stdout, "{CLEAR}")?;
        stdout.flush()
    }

    pub fn read_key(&mut self) -> io::Result<Option<Key>> {
        match crate::signals::pending() {
            Some(libc::SIGINT) => return Ok(Some(Key::CtrlC)),
            Some(signal) => {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    crate::signals::Terminated(signal as u8),
                ));
            }
            None => {}
        }
        let key = match self.read_byte(POLL_MS)? {
            Byte::Timeout => return Ok(None),
            Byte::Eof => Key::Eof,
            Byte::Value(0x1b) => self.escape()?,
            Byte::Value(value @ 0x80..=0xff) => self.utf8(value)?,
            Byte::Value(value) => ascii(value),
        };
        Ok(Some(key))
    }

    fn read_byte(&mut self, wait: i32) -> io::Result<Byte> {
        if let Some(value) = self.pending.take() {
            return Ok(Byte::Value(value));
        }
        let mut fd = libc::pollfd {
            fd: libc::STDIN_FILENO,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `fd` is a single valid pollfd for the duration of the call.
        let ready = unsafe { libc::poll(&mut fd, 1, wait) };
        if ready == 0 {
            return Ok(Byte::Timeout);
        }
        if ready < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                return Ok(Byte::Timeout);
            }
            return Err(error);
        }
        let mut value = 0_u8;
        // SAFETY: `value` is writable for exactly one byte and stdin is borrowed.
        match unsafe { libc::read(fd.fd, std::ptr::from_mut(&mut value).cast(), 1) } {
            0 => Ok(Byte::Eof),
            1 => Ok(Byte::Value(value)),
            _ => {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    Ok(Byte::Timeout)
                } else {
                    Err(error)
                }
            }
        }
    }

    fn escape(&mut self) -> io::Result<Key> {
        let introducer = match self.read_byte(KEY_MS)? {
            Byte::Value(value @ (b'[' | b'O')) => value,
            Byte::Value(value) => {
                self.pending = Some(value);
                return Ok(Key::Escape);
            }
            Byte::Timeout | Byte::Eof => return Ok(Key::Escape),
        };
        // Only the first CSI parameter matters for home, end, delete and paging.
        let mut first = None::<u16>;
        let mut done = false;
        loop {
            let value = match self.read_byte(KEY_MS)? {
                Byte::Value(0x03) => return Ok(Key::CtrlC),
                Byte::Value(value) => value,
                Byte::Timeout => return Ok(Key::Other),
                Byte::Eof => return Ok(Key::Eof),
            };
            if (0x40..=0x7e).contains(&value) {
                return Ok(escape_final(introducer, first, value));
            }
            if !done {
                if value.is_ascii_digit() {
                    first = Some(
                        first
                            .unwrap_or(0)
                            .saturating_mul(10)
                            .saturating_add(u16::from(value - b'0')),
                    );
                } else {
                    if value != b';' {
                        first = None;
                    }
                    done = true;
                }
            }
        }
    }

    fn utf8(&mut self, lead: u8) -> io::Result<Key> {
        let length = match lead {
            0xc2..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf4 => 4,
            _ => return Ok(Key::Other),
        };
        let mut bytes = [lead, 0, 0, 0];
        for (index, byte) in bytes.iter_mut().enumerate().take(length).skip(1) {
            let next = match self.read_byte(KEY_MS)? {
                Byte::Value(0x03) => return Ok(Key::CtrlC),
                Byte::Value(value @ 0x80..=0xbf) => value,
                Byte::Value(value) => {
                    self.pending = Some(value);
                    return Ok(Key::Other);
                }
                Byte::Timeout | Byte::Eof => return Ok(Key::Other),
            };
            if index == 1
                && matches!(
                    (lead, next),
                    (0xe0, 0x80..=0x9f)
                        | (0xed, 0xa0..=0xbf)
                        | (0xf0, 0x80..=0x8f)
                        | (0xf4, 0x90..=0xbf)
                )
            {
                return Ok(Key::Other);
            }
            *byte = next;
        }
        Ok(std::str::from_utf8(&bytes[..length])
            .ok()
            .and_then(|text| text.chars().next())
            .filter(|&ch| printable(ch) || matches!(ch, '\u{200c}' | '\u{200d}'))
            .map_or(Key::Other, Key::Text))
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let mut stdout = io::stdout().lock();
        let _ = write!(stdout, "{SHOW_CURSOR}\x1b[?1049l");
        let _ = stdout.flush();
    }
}

enum Byte {
    Value(u8),
    Timeout,
    Eof,
}

fn ascii(value: u8) -> Key {
    match value {
        0x01 => Key::CtrlA,
        0x03 => Key::CtrlC,
        0x04 => Key::CtrlD,
        0x05 => Key::CtrlE,
        0x0b => Key::CtrlK,
        0x15 => Key::CtrlU,
        0x17 => Key::CtrlW,
        b'\r' | b'\n' => Key::Enter,
        b'\t' => Key::Tab,
        b' ' => Key::Space,
        0x7f | 0x08 => Key::Backspace,
        b'!'..=b'~' => Key::Text(char::from(value)),
        _ => Key::Other,
    }
}

fn escape_final(introducer: u8, first: Option<u16>, value: u8) -> Key {
    match value {
        b'A' => Key::Up,
        b'B' => Key::Down,
        b'C' => Key::Right,
        b'D' => Key::Left,
        b'H' => Key::Home,
        b'F' => Key::End,
        b'~' if introducer == b'[' => match first {
            Some(1 | 7) => Key::Home,
            Some(4 | 8) => Key::End,
            Some(3) => Key::Delete,
            Some(5) => Key::PageUp,
            Some(6) => Key::PageDown,
            _ => Key::Other,
        },
        _ => Key::Other,
    }
}

fn present_cursor(visible: bool) -> io::Result<()> {
    let mut out = io::stdout().lock();
    out.write_all(if visible { SHOW_CURSOR } else { HIDE_CURSOR }.as_bytes())?;
    out.flush()
}

pub(crate) fn present(frame: &Frame, window: Window) -> io::Result<()> {
    let mut out = io::stdout().lock();
    out.write_all(CLEAR.as_bytes())?;
    let footer_count = frame.footer.len().min(window.rows);
    let body_count = window.rows - footer_count;
    let max_width = window.cols.saturating_sub(1).max(1);
    for (row, line) in frame.body.iter().take(body_count).enumerate() {
        let line = truncate(line, max_width);
        write!(out, "\x1b[{};1H{RESET}{line}\x1b[K", row + 1)?;
    }
    for (row, line) in frame
        .footer
        .iter()
        .rev()
        .take(footer_count)
        .rev()
        .enumerate()
    {
        let line = truncate(line, max_width);
        write!(out, "\x1b[{};1H{RESET}\x1b[K{line}", body_count + row + 1)?;
    }
    if let Some((row, col)) = frame.cursor {
        write!(
            out,
            "\x1b[{};{}H{SHOW_CURSOR}",
            row.clamp(1, window.rows),
            col.clamp(1, window.cols)
        )?;
    } else {
        out.write_all(HIDE_CURSOR.as_bytes())?;
    }
    out.flush()
}

pub(crate) struct RawMode(libc::termios);

impl RawMode {
    pub fn enter() -> io::Result<Self> {
        let mut old = MaybeUninit::<libc::termios>::uninit();
        // SAFETY: `old` is writable and tcgetattr initializes it on success.
        if unsafe { libc::tcgetattr(libc::STDIN_FILENO, old.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: tcgetattr succeeded and initialized the original settings.
        let old = unsafe { old.assume_init() };
        let mut raw = old;
        // SAFETY: `raw` is a valid local terminal settings structure.
        unsafe { libc::cfmakeraw(&mut raw) };
        raw.c_cc[libc::VMIN] = 1;
        raw.c_cc[libc::VTIME] = 0;
        let guard = Self(old);
        // SAFETY: `raw` remains valid for the call and stdin is the checked terminal.
        if unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSADRAIN, &raw) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(guard)
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        // SAFETY: restore the complete termios snapshot to the descriptor it came from.
        unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSADRAIN, &self.0) };
        #[cfg(target_os = "macos")]
        if self.0.c_lflag & libc::PENDIN == 0 {
            let mut fd = libc::pollfd {
                fd: libc::STDIN_FILENO,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: a readiness check on stdin lets Darwin settle PENDIN without consuming input.
            unsafe { libc::poll(&mut fd, 1, 0) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Key, ascii, escape_final};

    #[test]
    fn decodes_documented_terminal_sequences() {
        assert_eq!(escape_final(b'[', None, b'A'), Key::Up);
        assert_eq!(escape_final(b'O', None, b'F'), Key::End);
        assert_eq!(escape_final(b'[', Some(5), b'~'), Key::PageUp);
        assert_eq!(escape_final(b'[', Some(6), b'~'), Key::PageDown);
        assert_eq!(escape_final(b'[', Some(3), b'~'), Key::Delete);
        assert_eq!(ascii(3), Key::CtrlC);
        assert_eq!(ascii(b'\t'), Key::Tab);
    }
}
