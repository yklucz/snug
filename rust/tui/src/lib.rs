//! Snug's interactive terminal interface.

use std::ffi::OsString;
use std::io;
use std::path::Path;

mod editor;
mod menu;
mod operation;
mod picker;
mod reviews;
mod session;
mod signals;
mod terminal;
mod text;
mod workflows;

pub use operation::{Operation, Progress};

/// Output from an operation, in the display order chosen by the archive service.
pub struct Outcome {
    pub status: u8,
    pub lines: Vec<String>,
}

/// The archive operations shared by the CLI and terminal menu.
pub trait Backend: Send {
    fn recognizes_archive(&mut self, path: &Path) -> bool;
    fn writable_formats(&mut self) -> Vec<String>;
    fn supports_password(&mut self, path: &Path) -> bool;
    fn members(
        &mut self,
        path: &Path,
        password: Option<&str>,
    ) -> std::result::Result<Vec<String>, String>;

    /// Run one operation. Passwords are passed separately from command arguments.
    fn invoke(&mut self, args: &[OsString], password: Option<&str>) -> Outcome;

    /// Run an operation that can report progress and cancel cooperatively during I/O.
    fn invoke_operation(
        &mut self,
        args: &[OsString],
        password: Option<&str>,
        _operation: &Operation,
    ) -> Outcome {
        self.invoke(args, password)
    }
}

/// Run the terminal menu and return Snug's process exit status.
pub fn run(backend: &mut impl Backend) -> u8 {
    if !terminal::available() {
        let usage = backend.invoke(&["--help".into()], None);
        for line in usage.lines {
            println!("{line}");
        }
        return 1;
    }

    match session::run(backend) {
        Ok(()) | Err(Abort::Quit) => 0,
        Err(Abort::Interrupt) => 130,
        Err(Abort::Terminate(signal)) => 128 + signal,
        Err(Abort::Io(error)) => {
            eprintln!("error: {}", text::safe(&error.to_string()));
            2
        }
        Err(Abort::Message(message)) => {
            eprintln!("error: {}", text::safe(&message));
            2
        }
    }
}

type Result<T> = std::result::Result<T, Abort>;

enum Abort {
    Quit,
    Interrupt,
    Terminate(u8),
    Io(io::Error),
    Message(String),
}

impl From<io::Error> for Abort {
    fn from(error: io::Error) -> Self {
        match error
            .get_ref()
            .and_then(|cause| cause.downcast_ref::<signals::Terminated>())
        {
            Some(signal) => Self::Terminate(signal.0),
            None => Self::Io(error),
        }
    }
}

fn file_reason(error: &io::Error) -> String {
    match error.kind() {
        io::ErrorKind::NotFound => "file does not exist; check the path".into(),
        io::ErrorKind::PermissionDenied => "permission denied; check read permissions".into(),
        _ => error.to_string(),
    }
}
