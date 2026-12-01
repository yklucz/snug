use std::ffi::OsString;
use std::io;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Instant;

use crate::terminal::{Frame, Key, RawMode, Terminal, Window, present};
use crate::text::{human_bytes, safe};
use crate::{Backend, Outcome};

/// A snapshot of archive processing counters for the terminal.
#[derive(Clone, Default)]
pub struct Progress {
    pub item: Option<String>,
    pub items_done: u64,
    pub items_total: Option<u64>,
    pub bytes_done: u64,
    pub bytes_total: Option<u64>,
}

/// Cancellation and progress shared between Snug's engine and terminal menu.
#[derive(Default)]
pub struct Operation {
    cancelled: AtomicBool,
    progress: Mutex<Option<Progress>>,
}

impl Operation {
    /// Check at safe points so the backend can clean up its staging files.
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    pub fn report_progress(&self, progress: Progress) {
        if let Ok(mut state) = self.progress.lock() {
            *state = Some(progress);
        }
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    fn snapshot(&self) -> Option<Progress> {
        self.progress.lock().ok().and_then(|state| state.clone())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cancelled {
    Enumeration,
    Operation,
}

pub(crate) fn run(
    terminal: &mut Terminal,
    backend: &mut impl Backend,
    args: &[OsString],
    password: Option<&str>,
    description: &str,
) -> io::Result<(Outcome, Option<Cancelled>)> {
    let _raw = RawMode::enter()?;
    let operation = Operation::default();
    let start = Instant::now();
    thread::scope(|scope| {
        let worker = scope.spawn(|| backend.invoke_operation(args, password, &operation));
        let creating = args.first().is_some_and(|arg| arg == "create");
        let mut cancelled = None;
        let mut render_error = None;
        let mut tick = 0;
        while !worker.is_finished() {
            let progress = operation.snapshot();
            let scanning = creating && progress.is_none();
            let frame = operation_frame(
                description,
                progress.as_ref(),
                start,
                scanning,
                tick,
                cancelled,
            );
            let event = present(&frame, Window::current()).and_then(|()| terminal.read_key());
            match event {
                Ok(Some(Key::CtrlC)) => cancelled = Some(Cancelled::Operation),
                Ok(Some(Key::Escape | Key::Text('q' | 'Q'))) if scanning => {
                    cancelled.get_or_insert(Cancelled::Enumeration);
                }
                Ok(Some(Key::Eof)) => {
                    render_error = Some(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "terminal input closed",
                    ));
                    break;
                }
                Ok(_) => {}
                Err(error) => {
                    render_error = Some(error);
                    break;
                }
            }
            if cancelled.is_some() {
                operation.cancel();
            }
            tick += 1;
        }
        if render_error.is_some() {
            operation.cancel();
        }
        let outcome = match worker.join() {
            Ok(outcome) => outcome,
            Err(error) => std::panic::resume_unwind(error),
        };
        match render_error {
            Some(error) => Err(error),
            None => Ok((outcome, cancelled)),
        }
    })
}

fn operation_frame(
    description: &str,
    progress: Option<&Progress>,
    start: Instant,
    scanning: bool,
    tick: usize,
    cancelled: Option<Cancelled>,
) -> Frame {
    let mut lines = vec![String::new(), format!("  {description}"), String::new()];
    if cancelled.is_some() {
        lines.push("  Cancelling…".to_owned());
    } else if let Some(progress) = progress {
        if let Some(item) = &progress.item {
            lines.push(format!("  {}", safe(item)));
        }
        lines.push(counters(progress, start));
    } else {
        let spinner = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
        let label = if scanning {
            "Scanning sources…"
        } else {
            "Working…"
        };
        lines.push(format!("  {} {label}", spinner[tick % spinner.len()]));
    }
    let shortcut = if scanning {
        "Esc/q/Ctrl+C cancel"
    } else {
        "Ctrl+C cancel"
    };
    Frame::new(lines, vec![shortcut.to_owned()])
}

fn counters(progress: &Progress, start: Instant) -> String {
    let items = match progress.items_total {
        Some(total) => format!("{}/{total} items", progress.items_done),
        None => format!("{} items", progress.items_done),
    };
    if progress.bytes_done == 0 && progress.bytes_total.unwrap_or_default() == 0 {
        return format!("  {items}");
    }
    let bytes = match progress.bytes_total {
        Some(total) => format!(
            "{}/{}",
            human_bytes(progress.bytes_done),
            human_bytes(total)
        ),
        None => human_bytes(progress.bytes_done),
    };
    let elapsed = start.elapsed().as_secs_f64().max(0.001);
    let speed = progress.bytes_done as f64 / elapsed;
    let eta = progress.bytes_total.filter(|_| speed > 0.0).map_or_else(
        || "—".into(),
        |total| {
            let seconds = (total.saturating_sub(progress.bytes_done) as f64 / speed).ceil() as u64;
            format!("{}:{:02}", seconds / 60, seconds % 60)
        },
    );
    format!(
        "  {items} · {bytes} · {}/s · ETA {eta}",
        human_bytes(speed as u64)
    )
}
