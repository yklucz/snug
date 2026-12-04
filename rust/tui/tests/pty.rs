#![cfg(unix)]

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, IsTerminal, Read, Write};
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use snug_tui::{Backend, Operation, Outcome, Progress};

const DRIVER: &str = "SNUG_TUI_TEST_DRIVER";
const SECRET: &str = "  test-key  ";
static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);

struct BackendStub {
    hold_operation: bool,
}

impl Backend for BackendStub {
    fn recognizes_archive(&mut self, path: &Path) -> bool {
        path.is_file() && path.extension().is_some_and(|suffix| suffix == "zip")
    }

    fn writable_formats(&mut self) -> Vec<String> {
        ["zip", "tar", "tar.gz", "7z"]
            .into_iter()
            .map(str::to_owned)
            .collect()
    }

    fn supports_password(&mut self, _: &Path) -> bool {
        true
    }

    fn members(&mut self, _: &Path, _: Option<&str>) -> Result<Vec<String>, String> {
        Ok(vec!["folder/plain.txt".into(), "folder/café.txt".into()])
    }

    fn invoke(&mut self, args: &[OsString], password: Option<&str>) -> Outcome {
        let command = args[0].to_str().unwrap();
        let lines = match command {
            "--help" => vec!["usage: snug [-h] [--version]".into()],
            "list" => vec!["plain.txt".into(), "café.txt".into()],
            "extract" => {
                let mut lines: Vec<_> = args[2..]
                    .iter()
                    .map(|arg| arg.to_string_lossy().into_owned())
                    .collect();
                if password == Some(SECRET) {
                    lines.push("Password accepted.".into());
                }
                lines
            }
            "create" => {
                let mut lines = vec![
                    "  Creation complete.".into(),
                    "  1 included, 0 skipped.".into(),
                ];
                lines.extend(
                    args[1..]
                        .iter()
                        .map(|arg| arg.to_string_lossy().into_owned()),
                );
                lines
            }
            _ => vec!["Archive is OK.".into()],
        };
        Outcome { status: 0, lines }
    }

    fn invoke_operation(
        &mut self,
        args: &[OsString],
        password: Option<&str>,
        operation: &Operation,
    ) -> Outcome {
        if self.hold_operation {
            operation.report_progress(Progress {
                item: Some("plain.txt".into()),
                items_done: 1,
                items_total: Some(2),
                bytes_done: 500,
                bytes_total: Some(1000),
            });
            let start = Instant::now();
            while !operation.is_cancelled() && start.elapsed() < Duration::from_secs(5) {
                thread::sleep(Duration::from_millis(5));
            }
            if operation.is_cancelled() {
                // Leave enough time for a second signal to arrive during cleanup.
                thread::sleep(Duration::from_millis(150));
                return Outcome {
                    status: 130,
                    lines: vec!["warning: cleanup finished".into()],
                };
            }
        }
        self.invoke(args, password)
    }
}

#[test]
fn terminal_driver() {
    if let Ok(mode) = std::env::var(DRIVER) {
        let before = io::stdin()
            .is_terminal()
            .then(|| settings(libc::STDIN_FILENO));
        let status = snug_tui::run(&mut BackendStub {
            hold_operation: mode == "hold",
        });
        if let Some(before) = before {
            let actual = settings(libc::STDIN_FILENO);
            assert_eq!(actual.c_iflag, before.c_iflag);
            assert_eq!(actual.c_oflag, before.c_oflag);
            assert_eq!(actual.c_cflag, before.c_cflag);
            assert_eq!(actual.c_lflag, before.c_lflag);
            assert_eq!(actual.c_cc, before.c_cc);
        }
        std::process::exit(i32::from(status));
    }
}

fn driver(cwd: &Path, mode: &str) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "terminal_driver",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(DRIVER, mode)
        .env("NO_COLOR", "1")
        .env_remove("LINES")
        .env_remove("COLUMNS")
        .current_dir(cwd);
    command
}

struct Directory(PathBuf);

impl Directory {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "snug-tui-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn archive(&self, name: &str) {
        fs::write(self.0.join(name), b"archive fixture").unwrap();
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Terminal {
    child: Child,
    master: File,
    slave: File,
    transcript: Vec<u8>,
    scanned: usize,
}

impl Terminal {
    fn open(cwd: &Path, mode: &str, cols: u16, rows: u16) -> Self {
        let mut master = -1;
        let mut slave = -1;
        let size = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: openpty writes both descriptor slots. The optional inputs can be null.
        let code = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        assert_eq!(code, 0, "openpty: {}", io::Error::last_os_error());
        // SAFETY: openpty returned two newly owned file descriptors.
        let (master, slave) = unsafe { (File::from_raw_fd(master), File::from_raw_fd(slave)) };
        // SAFETY: ioctl reads a valid dimensions structure on the open slave.
        assert_eq!(
            unsafe { libc::ioctl(slave.as_raw_fd(), libc::TIOCSWINSZ, &size) },
            0
        );
        for fd in [master.as_raw_fd(), slave.as_raw_fd()] {
            // SAFETY: fcntl sets close-on-exec on the open descriptors owned above.
            assert_eq!(
                unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) },
                0
            );
        }
        let mut command = driver(cwd, mode);
        command
            .stdin(Stdio::from(slave.try_clone().unwrap()))
            .stdout(Stdio::from(slave.try_clone().unwrap()))
            .stderr(Stdio::from(slave.try_clone().unwrap()));
        // SAFETY: The closure runs after stdio is attached and makes only direct system calls.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1
                    || libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY as _, 0) == -1
                {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn().unwrap();
        Self {
            child,
            master,
            slave,
            transcript: Vec::new(),
            scanned: 0,
        }
    }

    fn send(&mut self, text: impl AsRef<[u8]>) {
        self.master.write_all(text.as_ref()).unwrap();
    }

    fn signal(&self, signal: libc::c_int) {
        // SAFETY: Send only to the test driver just spawned.
        assert_eq!(
            unsafe { libc::kill(self.child.id() as libc::pid_t, signal) },
            0
        );
    }

    fn resize(&self, cols: u16, rows: u16) {
        let size = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: The ioctl reads a valid dimensions structure on this test pseudo-terminal.
        assert_eq!(
            unsafe { libc::ioctl(self.slave.as_raw_fd(), libc::TIOCSWINSZ, &size) },
            0
        );
    }

    fn read(&mut self, milliseconds: libc::c_int) {
        let mut fd = libc::pollfd {
            fd: self.master.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: poll has one valid descriptor and writable result.
        if unsafe { libc::poll(&mut fd, 1, milliseconds) } <= 0 {
            return;
        }
        let mut buffer = [0; 16384];
        if let Ok(read) = self.master.read(&mut buffer) {
            self.transcript.extend_from_slice(&buffer[..read]);
        }
    }

    fn see(&mut self, text: &str) {
        let start = Instant::now();
        loop {
            if let Some(index) = self.transcript[self.scanned..]
                .windows(text.len())
                .position(|candidate| candidate == text.as_bytes())
            {
                self.scanned += index + text.len();
                return;
            }
            let status = self.child.try_wait().unwrap();
            assert!(
                start.elapsed() < Duration::from_secs(5) && status.is_none(),
                "waiting for {text:?}, driver {status:?}\n{}",
                String::from_utf8_lossy(&self.transcript)
            );
            self.read(30);
        }
    }

    fn finish(&mut self, status: i32) {
        let start = Instant::now();
        let exit: ExitStatus = loop {
            self.read(20);
            if let Some(exit) = self.child.try_wait().unwrap() {
                break exit;
            }
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "driver did not exit"
            );
        };
        self.read(20);
        assert_eq!(exit.code(), Some(status));
        assert!(
            self.transcript
                .windows(8)
                .any(|bytes| bytes == b"\x1b[?1049l")
        );
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn settings(terminal: libc::c_int) -> libc::termios {
    let mut value = MaybeUninit::uninit();
    // SAFETY: tcgetattr writes to valid storage and initializes it on success.
    assert_eq!(unsafe { libc::tcgetattr(terminal, value.as_mut_ptr()) }, 0);
    // SAFETY: tcgetattr succeeded above.
    unsafe { value.assume_init() }
}

#[test]
fn noninteractive_invocation_prints_the_same_usage_provider_and_returns_one() {
    let directory = Directory::new();
    let result = driver(&directory.0, "ordinary").output().unwrap();
    assert_eq!(result.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&result.stdout).contains("usage: snug [-h] [--version]"));
    assert!(
        !result
            .stdout
            .windows(8)
            .any(|bytes| bytes == b"\x1b[?1049h")
    );
}

#[test]
fn list_uses_archive_menu_and_result_interrupt_returns_to_main() {
    let directory = Directory::new();
    directory.archive("box.zip");
    let mut terminal = Terminal::open(&directory.0, "ordinary", 80, 24);
    terminal.see("Select an action");
    terminal.send("3");
    terminal.see("Choose an archive");
    terminal.send("1");
    terminal.see("box.zip — 2 entries");
    terminal.see("café.txt");
    terminal.send("\x03");
    terminal.see("Select an action");
    terminal.send("0");
    terminal.finish(0);
}

#[test]
fn creation_reviews_sources_writer_and_level_and_confirms_overwrite() {
    let directory = Directory::new();
    directory.archive("Tiếng Việt 🎉.txt");
    let mut terminal = Terminal::open(&directory.0, "ordinary", 120, 34);
    terminal.see("Select an action");
    terminal.send("1");
    terminal.see("Select sources to archive");
    terminal.send("\r");
    terminal.see("Create archive options");
    terminal.send("f");
    terminal.see("Choose an installed writer");
    terminal.send("1");
    terminal.see("Format: zip");
    terminal.send("l");
    terminal.see("Compression (0-9/default)");
    terminal.send("10\r");
    terminal.see("Use 0-9, or default.");
    terminal.send("0\r");
    terminal.see("Compression: 0");
    terminal.send("y");
    terminal.see("Symlink policy");
    terminal.send("k");
    terminal.see("Symlinks: skip");
    terminal.send("r");
    terminal.see("Creation complete.");
    terminal.see("1 included, 0 skipped.");
    terminal.see("--format");
    terminal.see("zip");
    terminal.see("--root");
    terminal.see("--symlinks");
    terminal.see("skip");
    terminal.see("--level");
    terminal.see("0");
    terminal.see("archive.zip");
    terminal.see("Ti"); // The filesystem may decompose the Unicode basename.
    assert_eq!(
        String::from_utf8_lossy(&terminal.transcript)
            .matches("Creation complete.")
            .count(),
        1
    );
    terminal.send("\r");
    terminal.see("Select an action");
    directory.archive("archive.tar.gz");
    terminal.send("1");
    terminal.see("Select sources to archive");
    terminal.send("\x1b[B\r");
    terminal.see("Create archive options");
    terminal.send("r");
    terminal.see("Overwrite? (y/N)");
    terminal.send("\r");
    terminal.see("Cancelled; existing archive was not changed.");
    assert_eq!(
        fs::read(directory.0.join("archive.tar.gz")).unwrap(),
        b"archive fixture"
    );
    terminal.send("\r");
    terminal.see("Select an action");
    terminal.send("0");
    terminal.finish(0);
}

#[test]
fn extraction_review_forwards_limits_exact_members_and_unprinted_password() {
    let directory = Directory::new();
    directory.archive("fixture.zip");
    let mut terminal = Terminal::open(&directory.0, "ordinary", 90, 32);
    terminal.see("Select an action");
    terminal.send("2");
    terminal.see("Choose an archive");
    terminal.send("1");
    terminal.see("Extract archive options");
    terminal.send("d");
    terminal.see("Destination directory");
    terminal.send("out dir\r");
    terminal.see("Destination: out dir");
    terminal.send("oty");
    terminal.see("Symlinks: skip");
    terminal.send("m");
    terminal.see("Exact archive members");
    terminal.send("n2\t");
    terminal.see("Members: 1 exact member(s)");
    terminal.send("l");
    terminal.see("Extraction limits");
    terminal.send("s");
    terminal.see("Total decoded bytes");
    terminal.send("1KiB\r\t");
    terminal.see("Limits: set");
    terminal.send("p");
    terminal.see("Archive password");
    terminal.send("p");
    terminal.see("Password:");
    terminal.send(format!("{SECRET}\r"));
    terminal.see("Password: set");
    terminal.send("r");
    terminal.see("Extraction complete.");
    terminal.see("out dir");
    terminal.see("--member=folder/café.txt");
    terminal.see("--no-overwrite");
    terminal.see("--no-metadata");
    terminal.see("--max-size");
    terminal.see("1024");
    terminal.see("Password accepted.");
    assert!(!String::from_utf8_lossy(&terminal.transcript).contains(SECRET));
    terminal.send("\r");
    terminal.see("Select an action");
    terminal.send("q");
    terminal.finish(0);
}

#[test]
fn prompt_can_retry_literal_paths_and_browse_after_terminal_resize() {
    let directory = Directory::new();
    fs::create_dir(directory.0.join("sub")).unwrap();
    directory.archive("sub/ café .zip");
    let mut terminal = Terminal::open(&directory.0, "ordinary", 80, 24);
    terminal.see("Select an action");
    terminal.send("3");
    terminal.see("Archive path:");
    terminal.send("  sub/missing.zip \r");
    terminal.see("Leading spaces: 2");
    terminal.see("Trailing spaces: 1");
    terminal.send("\x15sub/\t");
    terminal.see("Select an archive");
    terminal.resize(39, 9);
    terminal.see("Terminal too small");
    terminal.send("\r");
    thread::sleep(Duration::from_millis(150));
    terminal.resize(80, 24);
    terminal.see("Select an archive");
    terminal.send("\r");
    terminal.see("café .zip — 2 entries");
    terminal.send("\r");
    terminal.see("Select an action");
    terminal.send("0");
    terminal.finish(0);
}

#[test]
fn repeated_sigint_protects_cleanup_and_keeps_main_menu_usable() {
    let directory = Directory::new();
    directory.archive("fixture.zip");
    let mut terminal = Terminal::open(&directory.0, "hold", 80, 24);
    terminal.see("Select an action");
    terminal.send("5");
    terminal.see("Choose an archive");
    terminal.send("1");
    terminal.see("Test archive integrity");
    terminal.send("r");
    terminal.see("1/2 items");
    terminal.signal(libc::SIGINT);
    terminal.see("Cancelling");
    terminal.signal(libc::SIGINT);
    terminal.see("Test cancelled. No changes were made.");
    terminal.see("cleanup finished");
    terminal.send("\r");
    terminal.see("Select an action");
    terminal.send("\x03");
    terminal.finish(130);
}

#[test]
fn termination_signal_unwinds_prompt_tty_and_fullscreen() {
    let directory = Directory::new();
    let mut terminal = Terminal::open(&directory.0, "ordinary", 80, 24);
    terminal.see("Select an action");
    terminal.send("3");
    terminal.see("Archive path:");
    terminal.signal(libc::SIGTERM);
    terminal.finish(128 + libc::SIGTERM);
}
