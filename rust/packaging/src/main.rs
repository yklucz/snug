#![forbid(unsafe_code)]

use serde_json::Value;
use sha2::{Digest, Sha256};
use std::env;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

const MAX_BINARY_SIZE: u64 = 16 * 1024 * 1024;
const PROBE_TIMEOUT: Duration = Duration::from_secs(30);
const NATIVE_MARKER: &[u8] = b"{\"schema\":2,\"kind\":\"homebrew\",\"branch\":\"main\"}\n";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Target {
    MacArm64,
    MacX64,
    LinuxArm64,
    LinuxX64,
}

impl Target {
    fn host() -> Option<Self> {
        match (env::consts::OS, env::consts::ARCH) {
            ("macos", "aarch64") => Some(Self::MacArm64),
            ("macos", "x86_64") => Some(Self::MacX64),
            ("linux", "aarch64") => Some(Self::LinuxArm64),
            ("linux", "x86_64") => Some(Self::LinuxX64),
            _ => None,
        }
    }

    fn triple(self) -> &'static str {
        match self {
            Self::MacArm64 => "aarch64-apple-darwin",
            Self::MacX64 => "x86_64-apple-darwin",
            Self::LinuxArm64 => "aarch64-unknown-linux-gnu",
            Self::LinuxX64 => "x86_64-unknown-linux-gnu",
        }
    }

    fn matches(self, header: &[u8; 20]) -> bool {
        match self {
            Self::MacArm64 => macho(header, 0x0100_000c),
            Self::MacX64 => macho(header, 0x0100_0007),
            Self::LinuxArm64 => elf(header, 183),
            Self::LinuxX64 => elf(header, 62),
        }
    }
}

fn elf(header: &[u8; 20], machine: u16) -> bool {
    header.starts_with(b"\x7fELF\x02\x01\x01")
        && matches!(u16::from_le_bytes([header[16], header[17]]), 2 | 3)
        && u16::from_le_bytes([header[18], header[19]]) == machine
}

fn macho(header: &[u8; 20], cpu: u32) -> bool {
    header.starts_with(b"\xcf\xfa\xed\xfe")
        && u32::from_le_bytes([header[4], header[5], header[6], header[7]]) == cpu
        && header[12..16] == [2, 0, 0, 0]
}

fn stable_version(version: &str) -> bool {
    if version.len() > 128 {
        return false;
    }
    let core = match version.split_once('+') {
        Some((core, build)) => {
            if !build.split('.').all(|part| {
                !part.is_empty()
                    && part
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            }) {
                return false;
            }
            core
        }
        None => version,
    };
    let parts = core.split('.');
    parts.clone().count() == 3
        && parts.into_iter().all(|part| {
            !part.is_empty()
                && part.bytes().all(|byte| byte.is_ascii_digit())
                && (part.len() == 1 || !part.starts_with('0'))
        })
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn copy_binary(mut source: File, mut staged: File, target: Target) -> io::Result<[u8; 32]> {
    let mut header = [0; 20];
    if source.read_exact(&mut header).is_err() || !target.matches(&header) {
        return Err(invalid(format!(
            "expected a native {} executable",
            target.triple()
        )));
    }
    let mut hasher = Sha256::new();
    staged.write_all(&header)?;
    hasher.update(header);
    let mut buffer = [0; 64 * 1024];
    let mut total = header.len() as u64;
    loop {
        let read = source.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        total += read as u64;
        if total > MAX_BINARY_SIZE {
            return Err(invalid("binary exceeds the updater's 16 MiB limit"));
        }
        staged.write_all(&buffer[..read])?;
        hasher.update(&buffer[..read]);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        staged.set_permissions(fs::Permissions::from_mode(0o755))?;
    }
    staged.sync_all()?;
    Ok(hasher.finalize().into())
}

fn probe(binary: &Path, root: &Path, args: &[&str], limit: u64) -> io::Result<Vec<u8>> {
    let mut child = Command::new(binary)
        .args(args)
        .current_dir(root)
        .env("PATH", root)
        .env("SNUG_NO_UPDATE_CHECK", "1")
        .env("SNUG_MANAGED_ROOT", root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()?;
    let run = (|| {
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| invalid("missing probe output"))?;
        let (send, receive) = mpsc::channel();
        thread::Builder::new()
            .name("release-probe".into())
            .spawn(move || {
                let mut output = Vec::new();
                let result = stdout
                    .take(limit + 1)
                    .read_to_end(&mut output)
                    .map(|_| output);
                let _ = send.send(result);
            })?;
        let timeout = || io::Error::new(io::ErrorKind::TimedOut, "release probe timed out");
        let start = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if start.elapsed() >= PROBE_TIMEOUT {
                return Err(timeout());
            }
            thread::sleep(Duration::from_millis(10));
        };
        if !status.success() {
            return Err(invalid(format!(
                "release probe {} failed with {status}",
                args.join(" ")
            )));
        }
        let remaining = PROBE_TIMEOUT
            .checked_sub(start.elapsed())
            .ok_or_else(timeout)?;
        let output = receive.recv_timeout(remaining).map_err(|_| timeout())??;
        if output.len() as u64 > limit {
            return Err(invalid("release probe exceeded its output limit"));
        }
        Ok(output)
    })();
    if run.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    run
}

fn validate(binary: &Path, root: &Path, version: &str) -> io::Result<()> {
    let actual = probe(binary, root, &["--version"], 4096)?;
    let actual = std::str::from_utf8(&actual).map_err(|_| invalid("unexpected version output"))?;
    if actual.trim() != format!("snug {version}") {
        return Err(invalid(format!("expected the CLI version snug {version}")));
    }
    let doctor = probe(binary, root, &["doctor", "--json"], 1024 * 1024)?;
    let healthy = serde_json::from_slice::<Value>(&doctor)
        .is_ok_and(|report| report["ok"].as_bool() == Some(true));
    if !healthy {
        return Err(invalid("binary failed the offline health check"));
    }
    verify_zip_round_trip(binary, root)
}

fn verify_zip_round_trip(binary: &Path, root: &Path) -> io::Result<()> {
    let payload = b"Snug native release check\n";
    fs::write(root.join("payload.txt"), payload)?;
    probe(
        binary,
        root,
        &["create", "smoke.zip", "payload.txt", "-q"],
        4096,
    )?;
    let mut signature = [0; 4];
    File::open(root.join("smoke.zip"))?.read_exact(&mut signature)?;
    if &signature != b"PK\x03\x04" {
        return Err(invalid("release smoke test did not create a ZIP archive"));
    }
    if probe(binary, root, &["list", "smoke.zip"], 4096)? != b"payload.txt\n" {
        return Err(invalid("release smoke test found unexpected ZIP members"));
    }
    probe(binary, root, &["test", "smoke.zip", "-q"], 4096)?;
    probe(
        binary,
        root,
        &["extract", "smoke.zip", "-C", "restored", "-q"],
        4096,
    )?;
    let mut restored = Vec::new();
    File::open(root.join("restored/payload.txt"))?
        .take(payload.len() as u64 + 1)
        .read_to_end(&mut restored)?;
    if restored != payload {
        return Err(invalid("release smoke test restored the wrong ZIP bytes"));
    }
    Ok(())
}

fn prepare(
    version: &str,
    binary: &Path,
    output: &Path,
    target: Target,
) -> io::Result<(PathBuf, [u8; 32])> {
    if !stable_version(version) {
        return Err(invalid(
            "expected a stable semantic version without the v prefix",
        ));
    }
    let metadata = fs::symlink_metadata(binary)?;
    if !metadata.is_file() {
        return Err(invalid("expected a regular release binary"));
    }
    if metadata.len() > MAX_BINARY_SIZE {
        return Err(invalid("binary exceeds the updater's 16 MiB limit"));
    }
    fs::create_dir_all(output)?;
    let output = output.canonicalize()?;
    let work = tempfile::Builder::new()
        .prefix(".snug-release-")
        .tempdir_in(&output)?;
    let staged = work.path().join("snug");
    let digest = copy_binary(File::open(binary)?, File::create_new(&staged)?, target)?;
    fs::write(work.path().join(".snug-install.json"), NATIVE_MARKER)?;
    validate(&staged, work.path(), version)?;

    let artifact = output.join(format!("snug-{version}-{}", target.triple()));
    fs::hard_link(staged, &artifact).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("could not publish {}: {error}", artifact.display()),
        )
    })?;
    Ok((artifact, digest))
}

fn main() -> ExitCode {
    let arguments: Vec<_> = env::args_os().skip(1).collect();
    let [version, binary, output] = arguments.as_slice() else {
        eprintln!("Usage: snug-packaging VERSION BINARY OUTPUT-DIRECTORY");
        return ExitCode::from(2);
    };
    let Some(target) = Target::host() else {
        eprintln!("error: no native release target for this platform");
        return ExitCode::FAILURE;
    };
    match prepare(
        version.to_str().unwrap_or_default(),
        Path::new(binary),
        Path::new(output),
        target,
    ) {
        Ok((artifact, digest)) => {
            let digest = digest
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>();
            let name = artifact
                .file_name()
                .and_then(OsStr::to_str)
                .unwrap_or("snug");
            println!("{digest}  {name}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_release_paths_require_stable_semantic_versions() {
        for version in ["0.0.0", "1.10.0", "1.10.0+native.2"] {
            assert!(stable_version(version), "{version}");
        }
        for version in [
            "v1.2.3",
            "1.02.3",
            "1.2.3-rc.1",
            "1.2.3+",
            "1.2.3+x/y",
            "1.2.3\n",
            "1.2",
        ] {
            assert!(!stable_version(version), "{version}");
        }
    }

    #[test]
    fn validates_file_type_and_architecture() {
        let mut header = [0; 20];
        header[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        header[16] = 3;
        header[18] = 183;
        assert!(Target::LinuxArm64.matches(&header));
        assert!(!Target::LinuxX64.matches(&header));
        header[16] = 1;
        assert!(!Target::LinuxArm64.matches(&header));
        header[..4].copy_from_slice(b"\xcf\xfa\xed\xfe");
        header[4..8].copy_from_slice(&0x0100_000c_u32.to_le_bytes());
        header[12] = 2;
        assert!(Target::MacArm64.matches(&header));
        assert!(!Target::MacX64.matches(&header));
    }

    #[test]
    fn copying_a_wrong_architecture_does_not_produce_an_asset() {
        let work = tempfile::tempdir().unwrap();
        let binary = work.path().join("binary");
        fs::write(&binary, [0; 20]).unwrap();
        assert!(prepare("1.2.3", &binary, work.path(), Target::MacArm64).is_err());
        assert_eq!(fs::read_dir(work.path()).unwrap().count(), 1);
    }
}
