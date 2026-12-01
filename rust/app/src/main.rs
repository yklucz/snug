mod archive;
mod cli;
mod create;
mod diagnostic;
mod error;
mod extract;
mod policy;
mod progress;
mod zip_directory;

use std::ffi::OsString;
use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::process::ExitCode;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

struct TerminalBackend;

impl snug_tui::Backend for TerminalBackend {
    fn recognizes_archive(&mut self, path: &Path) -> bool {
        archive::by_suffix(path).is_some() || archive::Archive::open(path.to_path_buf()).is_ok()
    }

    fn writable_formats(&mut self) -> Vec<String> {
        diagnostic::writable_formats()
    }

    fn supports_password(&mut self, path: &Path) -> bool {
        use snug_archive_codecs::Format;
        archive::Archive::open(path.to_path_buf()).is_ok_and(|archive| {
            matches!(archive.format, Format::Zip | Format::SevenZip)
                || archive.format == Format::Zipx && archive.backend_name() == "native"
        })
    }

    fn members(&mut self, path: &Path, password: Option<&str>) -> Result<Vec<String>, String> {
        let run = || -> Result<Vec<String>, error::Error> {
            let archive = archive::Archive::open(path.to_path_buf())?;
            let info = archive.inspect(password, true)?;
            Ok(info
                .entries
                .iter()
                .map(|entry| entry.name.to_string_lossy().into_owned())
                .collect())
        };
        run().map_err(|error| error.to_string())
    }

    fn invoke(&mut self, args: &[OsString], password: Option<&str>) -> snug_tui::Outcome {
        terminal_command(args, password, &|| false, None)
    }

    fn invoke_operation(
        &mut self,
        args: &[OsString],
        password: Option<&str>,
        operation: &snug_tui::Operation,
    ) -> snug_tui::Outcome {
        terminal_command(
            args,
            password,
            &|| operation.is_cancelled(),
            Some(&|progress| operation.report_progress(progress)),
        )
    }
}

fn terminal_command(
    args: &[OsString],
    password: Option<&str>,
    cancel: &dyn Fn() -> bool,
    on_progress: Option<&dyn Fn(snug_tui::Progress)>,
) -> snug_tui::Outcome {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let status = cli::run(
        args,
        password,
        cancel,
        on_progress,
        &mut stdout,
        &mut stderr,
    )
    .unwrap_or(2);
    let lines = String::from_utf8_lossy(&stdout)
        .lines()
        .chain(String::from_utf8_lossy(&stderr).lines())
        .map(str::to_string)
        .collect();
    snug_tui::Outcome { status, lines }
}

fn main() -> ExitCode {
    if let Some(path) = std::env::var_os("RUST_ANYTHING_FALLBACK_LOG") {
        // The replay tool distinguishes an empty log from a binary without fallback reporting.
        let _ = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(path);
    }
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    if args.is_empty() {
        let mut notice = if io::stdin().is_terminal() && io::stdout().is_terminal() {
            snug_updater::start_automatic_check(cli::VERSION)
        } else {
            None
        };
        let code = snug_tui::run(&mut TerminalBackend);
        if code == 0
            && io::stderr().is_terminal()
            && let Some(message) = notice
                .as_mut()
                .and_then(snug_updater::AutomaticCheck::take_notice)
        {
            let _ = writeln!(io::stderr(), "{message}");
        }
        return code.into();
    }
    let interrupted = Arc::new(AtomicBool::new(false));
    let signal = signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(&interrupted));
    let result = cli::run(
        &args,
        None,
        &|| interrupted.load(Ordering::Relaxed),
        None,
        &mut io::stdout().lock(),
        &mut io::stderr().lock(),
    );
    if let Ok(signal) = signal {
        signal_hook::low_level::unregister(signal);
    }
    match result {
        Ok(code) => code.into(),
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Err(error) => {
            let _ = writeln!(
                io::stderr(),
                "error: {}",
                error::terminal_text(&error.to_string())
            );
            ExitCode::FAILURE
        }
    }
}
