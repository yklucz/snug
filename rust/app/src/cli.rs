use std::ffi::{OsStr, OsString};
use std::fs::OpenOptions;
use std::io::{self, BufRead, BufReader, IsTerminal, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::{Arg, ArgAction, ArgGroup, ArgMatches, Command, error::ErrorKind, value_parser};
use snug_archive_codecs::EntryKind;

use crate::archive::{self, Archive};
use crate::create;
use crate::diagnostic;
use crate::error::{Error, quoted, terminal_text};
use crate::extract;
use crate::policy::Limits;
use crate::progress::Progress;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const COMMANDS: [&str; 8] = [
    "create", "extract", "list", "info", "test", "doctor", "formats", "update",
];

fn help(command: &str) -> &'static str {
    match command {
        "create" => include_str!("../help/create.txt"),
        "extract" => include_str!("../help/extract.txt"),
        "list" => include_str!("../help/list.txt"),
        "info" => include_str!("../help/info.txt"),
        "test" => include_str!("../help/test.txt"),
        "doctor" => include_str!("../help/doctor.txt"),
        "formats" => include_str!("../help/formats.txt"),
        "update" => include_str!("../help/update.txt"),
        _ => include_str!("../help/main.txt"),
    }
}

fn flag(name: &'static str) -> Arg {
    Arg::new(name).long(name).action(ArgAction::SetTrue)
}

fn path_arg(name: &'static str) -> Arg {
    Arg::new(name).value_parser(value_parser!(PathBuf))
}

fn archive_command(name: &'static str) -> Command {
    Command::new(name)
        .args_override_self(true)
        .arg(path_arg("archive").required(true))
        .arg(flag("password"))
        .arg(path_arg("password-file").long("password-file"))
        .group(ArgGroup::new("password-source").args(["password", "password-file"]))
}

fn parser() -> Command {
    let create = archive_command("create")
        .infer_long_args(true)
        .arg(path_arg("sources").num_args(1..).required(true))
        .arg(
            Arg::new("format")
                .short('f')
                .long("format")
                .value_parser(diagnostic::FORMATS.map(|format| format.as_str())),
        )
        .arg(path_arg("root").short('r').long("root"))
        .arg(
            Arg::new("level")
                .short('l')
                .long("level")
                .value_parser(value_parser!(u8).range(0..=9)),
        )
        .arg(
            Arg::new("symlinks")
                .long("symlinks")
                .value_parser(["store", "follow", "skip"])
                .default_value("store"),
        )
        .arg(flag("force"))
        .arg(flag("quiet").short('q'));
    let extract = archive_command("extract")
        .arg(
            path_arg("directory")
                .short('C')
                .long("directory")
                .default_value("."),
        )
        .arg(
            Arg::new("member")
                .short('m')
                .long("member")
                .action(ArgAction::Append)
                .value_parser(value_parser!(OsString)),
        )
        .arg(
            Arg::new("strip-components")
                .long("strip-components")
                .value_parser(value_parser!(i64))
                .allow_negative_numbers(true)
                .default_value("0"),
        )
        .arg(flag("no-overwrite"))
        .arg(flag("no-metadata"))
        .arg(
            Arg::new("symlinks")
                .long("symlinks")
                .value_parser(["store", "skip"])
                .default_value("store"),
        )
        .arg(flag("quiet").short('q'))
        .arg(Arg::new("max-files").long("max-files").value_parser(count))
        .arg(
            Arg::new("max-size")
                .long("max-size")
                .value_parser(parse_size),
        )
        .arg(
            Arg::new("max-file-size")
                .long("max-file-size")
                .value_parser(parse_size),
        )
        .arg(
            Arg::new("max-ratio")
                .long("max-ratio")
                .value_parser(parse_ratio),
        );
    let update = Command::new("update")
        .infer_long_args(true)
        .args_override_self(true)
        .arg(flag("check"))
        .arg(flag("enable-checks"))
        .arg(flag("disable-checks"))
        .group(ArgGroup::new("update-action").args(["check", "enable-checks", "disable-checks"]));
    Command::new("snug")
        .version(VERSION)
        .infer_long_args(true)
        .disable_help_subcommand(true)
        .subcommand_required(true)
        .subcommand(create)
        .subcommand(extract)
        .subcommand(
            archive_command("list")
                .infer_long_args(true)
                .arg(flag("verbose").short('v')),
        )
        .subcommand(archive_command("info").infer_long_args(true))
        .subcommand(archive_command("test").arg(flag("quiet").short('q')))
        .subcommand(Command::new("doctor").arg(flag("json")))
        .subcommand(Command::new("formats").arg(flag("json")))
        .subcommand(update)
}

fn count(text: &str) -> Result<u64, &'static str> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err("count must be a nonnegative integer");
    }
    Ok(text.parse().unwrap_or(u64::MAX))
}

pub fn parse_size(text: &str) -> Result<u64, &'static str> {
    const INVALID: &str =
        "size must be bytes or a decimal K/KB/MB/GB/TB or binary KiB/MiB/GiB/TiB amount";
    if text.len() > 128 {
        return Err(INVALID);
    }
    let suffix = text
        .find(|character: char| character != '.' && !character.is_ascii_digit())
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(suffix);
    let multiplier = match unit.as_bytes() {
        b"" | b"B" => 1u128,
        [prefix @ (b'K' | b'M' | b'G' | b'T'), rest @ ..] if matches!(rest, b"" | b"B" | b"iB") => {
            let power = match prefix {
                b'K' => 1,
                b'M' => 2,
                b'G' => 3,
                _ => 4,
            };
            if rest == b"iB" {
                1024u128.pow(power)
            } else {
                1000u128.pow(power)
            }
        }
        _ => return Err(INVALID),
    };
    let (whole, fraction) = match number.split_once('.') {
        Some((whole, fraction))
            if !fraction.is_empty() && fraction.bytes().all(|byte| byte.is_ascii_digit()) =>
        {
            (whole, fraction)
        }
        Some(_) => return Err(INVALID),
        None => (number, ""),
    };
    if whole.is_empty() || !whole.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(INVALID);
    }
    // Multiplying the fraction from its least significant digit avoids large decimal intermediates.
    let mut carry = 0;
    let mut fractional_byte = false;
    for digit in fraction.bytes().rev() {
        carry += u128::from(digit - b'0') * multiplier;
        fractional_byte |= carry % 10 != 0;
        carry /= 10;
    }
    if fractional_byte {
        return Err("size must resolve to an exact whole number of bytes");
    }
    let value = whole
        .parse::<u128>()
        .unwrap_or(u128::MAX)
        .saturating_mul(multiplier)
        .saturating_add(carry);
    Ok(u64::try_from(value).unwrap_or(u64::MAX))
}

pub fn parse_ratio(text: &str) -> Result<f64, &'static str> {
    text.parse::<f64>()
        .ok()
        .filter(|value| value.is_finite() && *value > 0.0)
        .ok_or("ratio must be a finite positive number")
}

pub fn run(
    args: &[OsString],
    supplied_password: Option<&str>,
    cancel: &dyn Fn() -> bool,
    on_progress: Option<&dyn Fn(snug_tui::Progress)>,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> io::Result<u8> {
    let args = std::iter::once(OsString::from("snug")).chain(args.iter().cloned());
    let matches = match parser().try_get_matches_from(args.clone()) {
        Ok(matches) => matches,
        Err(error) => return parse_error(error, args.skip(1).collect(), stdout, stderr),
    };
    let Some((command, matches)) = matches.subcommand() else {
        return Ok(2);
    };
    if matches!(command, "doctor" | "formats") {
        return diagnostic::run(command, matches.get_flag("json"), stdout);
    }
    if command == "update" {
        return update(matches, stdout, stderr);
    }
    let Some(path) = matches.get_one::<PathBuf>("archive") else {
        return Ok(2);
    };
    let mut notice = snug_updater::start_automatic_check(VERSION);
    let password = match supplied_password {
        Some(value) => Some(value.to_string()),
        None => match read_password(matches, cancel) {
            Ok(password) => password,
            Err(error) => return archive_error(path, None, error, None, stderr),
        },
    };
    let quiet = !matches!(command, "create" | "extract" | "test") || matches.get_flag("quiet");
    let mut progress = Progress::new(command, quiet, on_progress);
    let result = dispatch(
        command,
        matches,
        password.as_deref(),
        cancel,
        &mut progress,
        stdout,
        stderr,
    );
    match result {
        Ok(0) => {
            if matches!(command, "create" | "extract")
                && !matches.get_flag("quiet")
                && std::io::IsTerminal::is_terminal(&io::stderr())
                && let Some(message) = notice
                    .as_mut()
                    .and_then(snug_updater::AutomaticCheck::take_notice)
            {
                let _ = writeln!(stderr, "{message}");
            }
            Ok(0)
        }
        Ok(code) => Ok(code),
        Err(error) => {
            progress.abort();
            let destination = if command == "extract" && error.output {
                matches
                    .get_one::<PathBuf>("directory")
                    .map(PathBuf::as_path)
            } else {
                None
            };
            archive_error(path, destination, error, password.as_deref(), stderr)
        }
    }
}

fn parse_error(
    error: clap::Error,
    args: Vec<OsString>,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> io::Result<u8> {
    let first = args
        .first()
        .and_then(|argument| argument.to_str())
        .unwrap_or_default();
    let command = if COMMANDS.contains(&first) { first } else { "" };
    match error.kind() {
        ErrorKind::DisplayHelp => {
            write!(stdout, "{}", help(command))?;
            Ok(0)
        }
        ErrorKind::DisplayVersion => {
            writeln!(stdout, "snug {VERSION}")?;
            Ok(0)
        }
        ErrorKind::InvalidSubcommand => {
            let usage = help("").split("\n\n").next().unwrap_or_default();
            let _ = writeln!(stderr, "{usage}");
            let _ = writeln!(
                stderr,
                "snug: error: argument command: invalid choice: {} (choose from {})",
                quoted(OsStr::new(first)),
                COMMANDS.join(", ")
            );
            Ok(2)
        }
        _ => {
            let usage = help(command).split("\n\n").next().unwrap_or_default();
            let message = error.to_string();
            let detail = message
                .lines()
                .next()
                .unwrap_or_default()
                .trim_start_matches("error: ");
            let detail = if error.kind() == ErrorKind::UnknownArgument {
                let argument = if args.iter().any(|argument| argument == "--password") {
                    "<redacted>".into()
                } else {
                    error
                        .get(clap::error::ContextKind::InvalidArg)
                        .map(ToString::to_string)
                        .unwrap_or_default()
                };
                format!("unrecognized arguments: {argument}")
            } else {
                detail.to_owned()
            };
            let program = if command.is_empty() {
                "snug".into()
            } else {
                format!("snug {command}")
            };
            let _ = writeln!(
                stderr,
                "{usage}\n{program}: error: {}",
                terminal_text(&detail)
            );
            Ok(2)
        }
    }
}

fn dispatch(
    command: &str,
    matches: &ArgMatches,
    password: Option<&str>,
    cancel: &dyn Fn() -> bool,
    progress: &mut Progress<'_>,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Result<u8, Error> {
    let path = matches
        .get_one::<PathBuf>("archive")
        .ok_or_else(|| Error::archive("archive path is required"))?;
    extract::check_cancelled(cancel)?;
    if command == "create" {
        let options = create::Options {
            archive: path.to_path_buf(),
            sources: matches
                .get_many::<PathBuf>("sources")
                .into_iter()
                .flatten()
                .cloned()
                .collect(),
            format: matches
                .get_one::<String>("format")
                .and_then(|name| create::format_name(name)),
            root: matches.get_one::<PathBuf>("root").cloned(),
            level: matches.get_one::<u8>("level").copied(),
            links: match matches.get_one::<String>("symlinks").map(String::as_str) {
                Some("follow") => create::Symlinks::Follow,
                Some("skip") => create::Symlinks::Skip,
                _ => create::Symlinks::Store,
            },
            force: matches.get_flag("force"),
        };
        let report = create::run(&options, password, cancel, progress)?;
        progress.finish(report.omitted.len() + report.skips.len(), stderr);
        for (path, reason) in report.skips.iter().take(20) {
            let reason = redact(reason, password);
            let _ = writeln!(
                stderr,
                "warning: skipped input {}: {}",
                terminal_text(&path.to_string_lossy()),
                terminal_text(&reason)
            );
        }
        if report.skips.len() > 20 {
            let _ = writeln!(
                stderr,
                "  and {} more skipped inputs",
                report.skips.len() - 20
            );
        }
        if !matches.get_flag("quiet") {
            print_create(path, &report, stdout)?;
            for name in &report.omitted {
                let _ = writeln!(
                    stderr,
                    "  skipped: {}",
                    terminal_text(&name.to_string_lossy())
                );
            }
        }
        return Ok(if report.skips.is_empty() {
            0
        } else {
            let included = report.files + report.directories + report.links;
            let _ = writeln!(
                stderr,
                "warning: archive is incomplete: {included} included, {} skipped; check the input paths and permissions, then create the archive again",
                report.skips.len()
            );
            5
        });
    }
    let archive = Archive::open(path.to_path_buf())?;
    match command {
        "list" => {
            for entry in archive.inspect(password, true)?.entries {
                if matches.get_flag("verbose") {
                    verbose(&entry, stdout).map_err(Error::report)?;
                } else {
                    writeln!(stdout, "{}", terminal_text(&entry.name.to_string_lossy()))
                        .map_err(Error::report)?;
                }
            }
        }
        "info" => print_info(&archive, password, stdout)?,
        "test" => {
            let (entries, files, bytes) =
                archive::test_archive(&archive, password, cancel, progress)?;
            progress.finish(0, stderr);
            if !matches.get_flag("quiet") {
                writeln!(
                    stdout,
                    "Tested {}  [{}]",
                    terminal_text(&path.to_string_lossy()),
                    archive.format
                )?;
                writeln!(
                    stdout,
                    "  {entries} entries, {files} files, {} decoded",
                    human_bytes(bytes as f64)
                )?;
                writeln!(stdout, "Archive is OK.")?;
            }
        }
        "extract" => {
            let strip = matches
                .get_one::<i64>("strip-components")
                .copied()
                .unwrap_or_default();
            let strip = usize::try_from(strip)
                .map_err(|_| Error::archive("strip_components must be >= 0"))?;
            let options = extract::Options {
                destination: matches
                    .get_one::<PathBuf>("directory")
                    .cloned()
                    .unwrap_or_else(|| ".".into()),
                members: matches
                    .get_many::<OsString>("member")
                    .into_iter()
                    .flatten()
                    .cloned()
                    .collect(),
                strip,
                overwrite: !matches.get_flag("no-overwrite"),
                metadata: !matches.get_flag("no-metadata"),
                store_links: matches
                    .get_one::<String>("symlinks")
                    .is_none_or(|value| value == "store"),
                limits: Limits {
                    entries: matches.get_one::<u64>("max-files").copied(),
                    total_bytes: matches.get_one::<u64>("max-size").copied(),
                    member_bytes: matches.get_one::<u64>("max-file-size").copied(),
                    ratio: matches.get_one::<f64>("max-ratio").copied(),
                },
            };
            let report = extract::run(&archive, password, &options, cancel, progress)?;
            progress.finish(report.skipped.len(), stderr);
            for warning in &report.warnings {
                let _ = writeln!(stderr, "warning: {}", terminal_text(warning));
            }
            if !matches.get_flag("quiet") {
                print_extract(&options.destination, &report, stdout)?;
                for name in &report.skipped {
                    let _ = writeln!(
                        stderr,
                        "  skipped: {}",
                        terminal_text(&name.to_string_lossy())
                    );
                }
            }
        }
        _ => return Err(Error::archive("unknown archive command")),
    }
    Ok(0)
}

fn update(matches: &ArgMatches, stdout: &mut dyn Write, stderr: &mut dyn Write) -> io::Result<u8> {
    use snug_updater::Mode;
    let mode = if matches.get_flag("check") {
        Mode::Check
    } else if matches.get_flag("enable-checks") {
        Mode::EnableChecks
    } else if matches.get_flag("disable-checks") {
        Mode::DisableChecks
    } else {
        Mode::Install
    };
    match snug_updater::run(mode, VERSION) {
        Ok(text) => {
            writeln!(stdout, "{text}")?;
            Ok(0)
        }
        Err(error) => {
            let _ = writeln!(stderr, "error: {}", terminal_text(&error.to_string()));
            Ok(error.exit_code())
        }
    }
}

fn read_password(matches: &ArgMatches, cancel: &dyn Fn() -> bool) -> Result<Option<String>, Error> {
    if let Some(path) = matches.get_one::<PathBuf>("password-file") {
        let value = std::fs::read_to_string(path).map_err(|error| {
            Error::filesystem(error, false).at("password file", path.as_os_str())
        })?;
        let value = value
            .strip_suffix("\r\n")
            .or_else(|| value.strip_suffix(['\r', '\n']))
            .unwrap_or(&value);
        if value.contains(['\n', '\r']) {
            return Err(Error::trusted(
                "password file must contain exactly one line; put one password on one line",
            )
            .at("password file", path.as_os_str()));
        }
        return Ok(Some(value.into()));
    }
    if matches.get_flag("password") {
        return prompt_password(cancel).map(Some);
    }
    Ok(None)
}

struct RestoreTerminal {
    fd: RawFd,
    stored: libc::termios,
    status_flags: libc::c_int,
}
impl Drop for RestoreTerminal {
    fn drop(&mut self) {
        // SAFETY: The caller holds the descriptor open for the duration of the guard.
        unsafe {
            libc::tcsetattr(self.fd, libc::TCSANOW, &self.stored);
            libc::fcntl(self.fd, libc::F_SETFL, self.status_flags);
        }
    }
}

fn prompt_password(cancel: &dyn Fn() -> bool) -> Result<String, Error> {
    if let Ok(mut terminal) = OpenOptions::new().read(true).write(true).open("/dev/tty") {
        let input = terminal.try_clone()?;
        let fd = input.as_raw_fd();
        return password_from_terminal(fd, &mut BufReader::new(input), &mut terminal, cancel);
    }
    let mut input = io::stdin().lock();
    let mut output = io::stderr().lock();
    if !input.is_terminal() || !output.is_terminal() {
        return Err(Error::trusted(
            "cannot securely prompt here; use --password-file",
        ));
    }
    password_from_terminal(input.as_raw_fd(), &mut input, &mut output, cancel)
}

fn password_from_terminal(
    fd: RawFd,
    input: &mut dyn BufRead,
    output: &mut dyn Write,
    cancel: &dyn Fn() -> bool,
) -> Result<String, Error> {
    let unavailable = || Error::archive("cannot securely prompt here; use --password-file");
    let mut stored = std::mem::MaybeUninit::<libc::termios>::uninit();
    // SAFETY: The provided descriptor and out slot remain live for the system call.
    if unsafe { libc::tcgetattr(fd, stored.as_mut_ptr()) } != 0 {
        return Err(unavailable());
    }
    // SAFETY: The successful tcgetattr initialized the slot.
    let stored = unsafe { stored.assume_init() };
    let echo_off = libc::termios {
        c_lflag: (stored.c_lflag | libc::ICANON | libc::ISIG) & !libc::ECHO,
        ..stored
    };
    // SAFETY: fd is a live terminal descriptor. Nonblocking input keeps SIGINT cancellable.
    let status_flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if status_flags == -1
        || unsafe { libc::fcntl(fd, libc::F_SETFL, status_flags | libc::O_NONBLOCK) } == -1
    {
        return Err(unavailable());
    }
    let guard = RestoreTerminal {
        fd,
        stored,
        status_flags,
    };
    // SAFETY: echo_off is an initialized termios and the descriptor is a live terminal.
    if unsafe { libc::tcsetattr(fd, libc::TCSAFLUSH, &echo_off) } != 0 {
        return Err(unavailable());
    }
    write!(output, "Password: ")?;
    output.flush()?;
    let result = read_terminal_line(fd, input, cancel);
    drop(guard);
    let _ = writeln!(output);
    let Some(mut line) = result? else {
        return Err(unavailable());
    };
    if line.ends_with('\n') {
        line.pop();
    }
    Ok(line)
}

fn read_terminal_line(
    fd: RawFd,
    reader: &mut dyn BufRead,
    cancel: &dyn Fn() -> bool,
) -> Result<Option<String>, Error> {
    let mut line = String::new();
    let mut fd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        extract::check_cancelled(cancel)?;
        // SAFETY: fd is a live pollfd for the borrowed terminal descriptor.
        match unsafe { libc::poll(&mut fd, 1, 100) } {
            0 => continue,
            -1 => {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error.into());
            }
            _ => (),
        }
        extract::check_cancelled(cancel)?;
        match reader.read_line(&mut line) {
            Ok(_) => return Ok((!line.is_empty()).then_some(line)),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
            Err(error) => return Err(error.into()),
        }
    }
}

fn redact(message: &str, password: Option<&str>) -> String {
    match password.filter(|value| !value.is_empty()) {
        Some(password) => {
            let escaped = quoted(OsStr::new(password));
            message.replace(password, "<redacted>").replace(
                escaped.get(1..escaped.len() - 1).unwrap_or(password),
                "<redacted>",
            )
        }
        None => message.into(),
    }
}

fn archive_error(
    path: &Path,
    destination: Option<&Path>,
    error: Error,
    password: Option<&str>,
    output: &mut dyn Write,
) -> io::Result<u8> {
    if error.status == 0 {
        return Ok(0);
    }
    if error.status == 130 {
        if writeln!(output, "Interrupted.")
            .is_err_and(|error| error.kind() == io::ErrorKind::BrokenPipe)
        {
            return Ok(1);
        }
        return Ok(130);
    }
    let mut message = if error.trusted_message {
        error.message
    } else {
        redact(&error.message, password)
    };
    if error.status == 4 {
        let limit = if message.starts_with("archive contains ") {
            "--max-files"
        } else if message.contains(" exceeds file limit ") {
            "--max-file-size"
        } else if message.contains(" exceeds compression ratio limit ") {
            "--max-ratio"
        } else {
            "--max-size"
        };
        message.push_str(&format!("; extract fewer members or adjust {limit}"));
    }
    let unsafe_prefix = if error.status == 3 {
        message.push_str("; use an archive with safe member paths and link targets");
        "unsafe archive: "
    } else {
        ""
    };
    let mut context = redact(&quoted(path.as_os_str()), password);
    if let Some(destination) = destination {
        context.push_str(", destination ");
        context.push_str(&redact(&quoted(destination.as_os_str()), password));
    }
    if let Some((label, location)) = error.context {
        context.push_str(&format!(
            ", {label} {}",
            redact(&quoted(&location), password)
        ));
    }
    let message = writeln!(
        output,
        "error: {unsafe_prefix}archive {context}: {}",
        terminal_text(&message)
    );
    if message.is_err_and(|error| error.kind() == io::ErrorKind::BrokenPipe) {
        return Ok(1);
    }
    Ok(error.status)
}

fn print_info(
    archive: &Archive,
    password: Option<&str>,
    output: &mut dyn Write,
) -> Result<(), Error> {
    let info = archive.inspect(password, true)?;
    let entries = &info.entries;
    let count = |kind| entries.iter().filter(|entry| entry.kind == kind).count();
    let files = entries
        .iter()
        .filter(|entry| matches!(entry.kind, EntryKind::File | EntryKind::Hardlink))
        .count();
    let size = entries
        .iter()
        .filter(|entry| entry.kind != EntryKind::Directory)
        .map(|entry| u128::from(entry.size.unwrap_or_default()))
        .sum::<u128>();
    let mut rows = vec![
        ("path", archive.path.to_string_lossy().into_owned()),
        ("format", archive.format.to_string()),
        ("backend", archive.backend_name().into()),
        (
            "archive_size",
            human_bytes(archive.path.metadata()?.len() as f64),
        ),
        ("entries", entries.len().to_string()),
        ("files", files.to_string()),
        ("directories", count(EntryKind::Directory).to_string()),
        ("symlinks", count(EntryKind::Symlink).to_string()),
        ("uncompressed_size", human_bytes(size as f64)),
        ("can_extract", "yes".into()),
        (
            "can_create",
            if create::can_write(archive.format) {
                "yes"
            } else {
                "no"
            }
            .into(),
        ),
    ];
    if let Some(encrypted) = info.encrypted {
        rows.push(("encrypted", if encrypted { "yes" } else { "no" }.into()));
    }
    let width = rows
        .iter()
        .map(|(label, _)| label.len())
        .max()
        .unwrap_or_default();
    for (label, value) in rows {
        writeln!(output, "{label:<width$} : {}", terminal_text(&value)).map_err(Error::report)?;
    }
    Ok(())
}

fn verbose(entry: &snug_archive_codecs::Entry, output: &mut dyn Write) -> io::Result<()> {
    let mode = entry
        .mode
        .map_or_else(|| "----".into(), |mode| format!("{mode:04o}"));
    let time = entry
        .mtime
        .and_then(local_time)
        .unwrap_or_else(|| " ".repeat(16));
    let kind = match entry.kind {
        EntryKind::Directory => 'd',
        EntryKind::Symlink => 'l',
        _ => '-',
    };
    let size = thousands(entry.size.unwrap_or_default());
    let mut name = terminal_text(&entry.name.to_string_lossy());
    if let Some(link) = &entry.link_target {
        name.push_str(" -> ");
        name.push_str(&terminal_text(&link.to_string_lossy()));
    }
    writeln!(output, "  {kind}{mode} {size:>12}  {time}  {name}")
}

fn thousands(size: u64) -> String {
    let digits = size.to_string();
    let mut result = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index != 0 && (digits.len() - index).is_multiple_of(3) {
            result.push(',');
        }
        result.push(digit);
    }
    result
}

fn local_time(seconds: f64) -> Option<String> {
    if !seconds.is_finite()
        || seconds < libc::time_t::MIN as f64
        || seconds >= libc::time_t::MAX as f64
    {
        return None;
    }
    let seconds = seconds.floor() as libc::time_t;
    let mut out = std::mem::MaybeUninit::<libc::tm>::uninit();
    // SAFETY: Seconds and the writable result remain valid for the call.
    if unsafe { libc::localtime_r(&seconds, out.as_mut_ptr()) }.is_null() {
        return None;
    }
    // SAFETY: A successful call initialized the result.
    let value = unsafe { out.assume_init() };
    Some(format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        value.tm_year + 1900,
        value.tm_mon + 1,
        value.tm_mday,
        value.tm_hour,
        value.tm_min
    ))
}

pub fn human_bytes(mut amount: f64) -> String {
    if amount < 1024.0 {
        return format!("{amount:.0} B");
    }
    for unit in ["KB", "MB", "GB", "TB"] {
        amount /= 1024.0;
        if amount < 1024.0 {
            return format!("{amount:.1} {unit}");
        }
    }
    format!("{:.1} PB", amount / 1024.0)
}

pub fn format_duration(duration: Duration) -> String {
    let seconds = duration.as_secs();
    if seconds >= 3600 {
        format!(
            "{}:{:02}:{:02}",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60
        )
    } else {
        format!("{:02}:{:02}", seconds / 60, seconds % 60)
    }
}

fn average_speed(bytes: u128, time: Duration) -> String {
    human_bytes(if time.is_zero() {
        0.0
    } else {
        bytes as f64 / time.as_secs_f64()
    })
}

fn print_create(path: &Path, report: &create::Report, output: &mut dyn Write) -> io::Result<()> {
    let ratio = if report.bytes == 0 {
        "n/a".into()
    } else {
        format!(
            "{:.1}% of input",
            100.0 * report.output_bytes as f64 / report.bytes as f64
        )
    };
    writeln!(
        output,
        "Created {}  [{}]",
        terminal_text(&path.to_string_lossy()),
        report.format
    )?;
    writeln!(
        output,
        "  entries    : {} ({} files, {} dirs, {} links)",
        report.files + report.directories + report.links,
        report.files,
        report.directories,
        report.links
    )?;
    writeln!(
        output,
        "  input      : {}",
        human_bytes(report.bytes as f64)
    )?;
    writeln!(
        output,
        "  output     : {}  ({ratio})",
        human_bytes(report.output_bytes as f64)
    )?;
    writeln!(output, "  elapsed    : {}", format_duration(report.elapsed))?;
    writeln!(
        output,
        "  avg speed  : {}/s",
        average_speed(report.bytes, report.elapsed)
    )
}

fn print_extract(
    destination: &Path,
    report: &extract::Report,
    output: &mut dyn Write,
) -> io::Result<()> {
    writeln!(
        output,
        "Extracted {} items to {}",
        report.files + report.directories + report.symlinks,
        terminal_text(&destination.to_string_lossy())
    )?;
    writeln!(output, "  files      : {}", report.files)?;
    writeln!(output, "  directories: {}", report.directories)?;
    writeln!(output, "  symlinks   : {}", report.symlinks)?;
    writeln!(
        output,
        "  bytes      : {}",
        human_bytes(report.bytes as f64)
    )?;
    writeln!(output, "  elapsed    : {}", format_duration(report.elapsed))?;
    writeln!(
        output,
        "  avg speed  : {}/s",
        average_speed(report.bytes, report.elapsed)
    )?;
    if !report.skipped.is_empty() {
        writeln!(output, "  skipped    : {} item(s)", report.skipped.len())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_limits_accept_decimal_and_binary_units() {
        assert_eq!(parse_size("1.5KiB"), Ok(1536));
        assert_eq!(parse_size("0.001KB"), Ok(1));
        assert!(parse_size("0.001KiB").is_err());
        assert!(parse_size("12kb").is_err());
        assert!(parse_ratio("NaN").is_err());
    }
}
