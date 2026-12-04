use std::ffi::OsStr;
use std::io::{self, IsTerminal, Write};
use std::time::{Duration, Instant};

use snug_tui::Progress as Snapshot;

use crate::cli::{format_duration, human_bytes};
use crate::error::terminal_text;

pub struct Progress<'a> {
    sink: Option<&'a dyn Fn(Snapshot)>,
    snapshot: Snapshot,
    start: Option<Instant>,
    last_frame: Option<Instant>,
    terminal: bool,
    operation: &'a str,
    quiet: bool,
    line_open: bool,
}

impl<'a> Progress<'a> {
    pub fn new(operation: &'a str, quiet: bool, sink: Option<&'a dyn Fn(Snapshot)>) -> Self {
        Self {
            sink,
            snapshot: Snapshot::default(),
            start: None,
            last_frame: None,
            terminal: sink.is_none() && io::stderr().is_terminal(),
            operation,
            quiet,
            line_open: false,
        }
    }

    pub fn start(&mut self, items: usize, bytes: Option<u128>) {
        self.start = Some(Instant::now());
        self.snapshot.items_total = Some(items as u64);
        self.snapshot.bytes_total = bytes.and_then(|n| u64::try_from(n).ok());
        self.publish(true);
    }

    pub fn item(&mut self, name: &OsStr) {
        self.snapshot.items_done = self.snapshot.items_done.saturating_add(1);
        if !self.quiet && (self.sink.is_some() || self.terminal) {
            self.snapshot.item = Some(terminal_text(&name.to_string_lossy()));
        }
        self.publish(false);
    }

    pub fn chunk(&mut self, bytes: usize) {
        self.snapshot.bytes_done = self.snapshot.bytes_done.saturating_add(bytes as u64);
        self.publish(false);
    }

    fn publish(&mut self, force: bool) {
        if self.quiet || self.sink.is_none() && !self.terminal {
            return;
        }
        let now = Instant::now();
        if !force
            && self
                .last_frame
                .is_some_and(|last| now.duration_since(last) < Duration::from_millis(100))
        {
            return;
        }
        self.last_frame = Some(now);
        if let Some(sink) = self.sink {
            sink(self.snapshot.clone());
        } else {
            self.render(false, 0);
        }
    }

    pub fn finish(&mut self, skipped: usize, stderr: &mut dyn Write) {
        if self.quiet {
            return;
        }
        let Some(start) = self.start else {
            return;
        };
        if let Some(sink) = self.sink {
            sink(self.snapshot.clone());
        } else if self.terminal {
            self.render(true, skipped);
        } else {
            let elapsed = start.elapsed();
            let total = self
                .snapshot
                .items_total
                .unwrap_or(self.snapshot.items_done);
            let items = if skipped > 0 {
                total
            } else {
                self.snapshot.items_done
            };
            let _ = write!(stderr, "{}: {items}/{total} items", self.operation);
            if self.snapshot.bytes_total.unwrap_or_default() > 0 {
                let bytes = self.snapshot.bytes_done as f64;
                let _ = write!(
                    stderr,
                    ", {} in {} (avg {}/s)",
                    human_bytes(bytes),
                    format_duration(elapsed),
                    human_bytes(rate(bytes, elapsed))
                );
            } else {
                let _ = write!(stderr, " in {}", format_duration(elapsed));
            }
            if skipped > 0 {
                let _ = write!(stderr, ", {skipped} skipped");
            }
            let _ = writeln!(stderr);
        }
    }

    pub fn abort(&mut self) {
        if self.line_open {
            let _ = writeln!(io::stderr().lock(), "\r\x1b[K");
            self.line_open = false;
        }
    }

    fn render(&mut self, complete: bool, skipped: usize) {
        let duration = self.start.map_or(Duration::ZERO, |start| start.elapsed());
        let bytes = self.snapshot.bytes_done as f64;
        let speed = rate(bytes, duration);
        let mut line = if let Some(total) = self.snapshot.bytes_total.filter(|&total| total > 0) {
            let percent = if complete {
                100.0
            } else {
                (100.0 * bytes / total as f64).min(100.0)
            };
            let done = human_bytes(bytes);
            let total_text = human_bytes(total as f64);
            let remaining = (total as f64 - bytes).max(0.0);
            let timing = if complete {
                format!("elapsed {}", format_duration(duration))
            } else if speed > 0.0 {
                format!(
                    "ETA {}",
                    format_duration(
                        Duration::try_from_secs_f64(remaining / speed).unwrap_or(Duration::MAX)
                    )
                )
            } else {
                "ETA --:--".into()
            };
            format!(
                "{} {percent:.1}% {done}/{total_text} | {timing} | {}/s",
                self.operation,
                human_bytes(speed)
            )
        } else {
            let state = if complete { "done" } else { "working" };
            let items = self.snapshot.items_done;
            let total = self.snapshot.items_total.unwrap_or(items);
            format!(
                "{} {state} {items}/{total} items | elapsed {} | {}/s",
                self.operation,
                format_duration(duration),
                human_bytes(speed)
            )
        };
        if skipped > 0 {
            line.push_str(&format!(" | skip {skipped}"));
        }
        if let Some(item) = &self.snapshot.item {
            line.push_str(" | ");
            line.push_str(item);
        }
        let width = terminal_width().saturating_sub(1).max(1);
        let fitted = fit_progress(&line, width);
        let mut stderr = io::stderr().lock();
        let _ = write!(
            stderr,
            "\r{fitted}\x1b[K{}",
            if complete { "\n" } else { "" }
        );
        let _ = stderr.flush();
        self.line_open = !complete;
    }
}

impl Drop for Progress<'_> {
    fn drop(&mut self) {
        self.abort();
    }
}

fn rate(bytes: f64, elapsed: Duration) -> f64 {
    bytes / elapsed.as_secs_f64().max(1e-9)
}

fn terminal_width() -> usize {
    let mut size = libc::winsize {
        ws_row: 0,
        ws_col: 0,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: TIOCGWINSZ writes a winsize to a writable pointer for the current terminal.
    if unsafe { libc::ioctl(libc::STDERR_FILENO, libc::TIOCGWINSZ, &mut size) } == 0
        && size.ws_col > 0
    {
        usize::from(size.ws_col)
    } else {
        80
    }
}

fn fit_progress(line: &str, width: usize) -> String {
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
    if UnicodeWidthStr::width(line) <= width {
        return line.into();
    }
    let mut used = 0;
    let mut fitted = String::new();
    for character in line.chars() {
        let cells = character.width().unwrap_or(0);
        if used + cells >= width {
            break;
        }
        fitted.push(character);
        used += cells;
    }
    fitted.push('…');
    fitted
}
