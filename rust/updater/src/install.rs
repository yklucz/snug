use std::env;
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::http::{Transport, read_error};
use crate::state::{STATE_LIMIT, Store, read_bounded};
use crate::workspace::Workspace;
use crate::{CheckedRelease, UpdateError, check_release};

const EXTERNAL_INSTALL: &str = "This Snug installation is managed externally. Please update it using the installation method that installed it.";
const REPAIR_IN_PROGRESS: &str =
    "A Snug dependency repair is in progress; try updating again when it finishes";
const INSTALL_MARKER: &str = ".snug-install.json";
const MANAGED_MARKER: &[u8] = b"{\"schema\":2,\"kind\":\"homebrew\",\"branch\":\"main\"}\n";
const DOWNLOAD_LIMIT: u64 = 16 * 1024 * 1024;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30);
const VALIDATION_TIMEOUT: Duration = Duration::from_secs(30);

pub(super) struct Interrupt(Arc<AtomicBool>);

impl Interrupt {
    pub(super) fn check(&self) -> Result<(), UpdateError> {
        if self.0.load(Ordering::Relaxed) {
            Err(UpdateError::interrupted())
        } else {
            Ok(())
        }
    }
}

#[cfg(unix)]
struct SignalRegistration(signal_hook::SigId);

#[cfg(unix)]
impl Drop for SignalRegistration {
    fn drop(&mut self) {
        signal_hook::low_level::unregister(self.0);
    }
}

pub(super) fn with_interrupt<T>(
    run: impl FnOnce(&Interrupt) -> Result<T, UpdateError>,
) -> Result<T, UpdateError> {
    let interrupt = Interrupt(Arc::new(AtomicBool::new(false)));
    #[cfg(unix)]
    let _signal = SignalRegistration(
        signal_hook::flag::register(signal_hook::consts::SIGINT, interrupt.0.clone())
            .map_err(|_| UpdateError::new("unable to handle an interrupted update safely"))?,
    );
    run(&interrupt)
}

struct Managed {
    root: PathBuf,
    binary: PathBuf,
}

fn identified_installation(
    binary: &Path,
    configured: Option<&Path>,
) -> Result<Managed, UpdateError> {
    let external = || UpdateError::new(EXTERNAL_INSTALL);
    let binary = binary.canonicalize().map_err(|_| external())?;
    let root = binary.parent().ok_or_else(external)?;
    let configured = configured.ok_or_else(external)?;
    let configured = configured.canonicalize().map_err(|_| {
        UpdateError::new(format!(
            "unable to identify a managed Snug installation. {EXTERNAL_INSTALL}"
        ))
    })?;
    if configured != root || binary.file_name() != Some(OsStr::new("snug")) || !binary.is_file() {
        return Err(external());
    }
    if root.ancestors().any(|parent| parent.join(".git").exists()) {
        return Err(UpdateError::new(format!(
            "Source checkouts must be updated with Git. {EXTERNAL_INSTALL}"
        )));
    }
    let root_items = fs::read_dir(root).map_err(|_| external())?;
    for item in root_items {
        let item = item.map_err(|_| external())?;
        let name = item.file_name();
        if name
            .to_str()
            .is_some_and(|name| name.ends_with(".egg-info") || name.ends_with(".dist-info"))
        {
            return Err(UpdateError::new(format!(
                "Pip installations must be updated with pip. {EXTERNAL_INSTALL}"
            )));
        }
    }
    let marker = root.join(INSTALL_MARKER);
    let metadata = fs::symlink_metadata(&marker).map_err(|_| external())?;
    if !metadata.is_file() || metadata.len() > STATE_LIMIT {
        return Err(external());
    }
    let marker = read_bounded(&marker, STATE_LIMIT).map_err(|_| external())?;
    let marker: Value = serde_json::from_slice(&marker).map_err(|_| external())?;
    if marker["schema"].as_u64() != Some(2)
        || marker["kind"].as_str() != Some("homebrew")
        || marker["branch"].as_str() != Some("main")
    {
        return Err(external());
    }
    check_repair(root)?;
    Ok(Managed {
        root: root.to_owned(),
        binary,
    })
}

fn check_repair(root: &Path) -> Result<(), UpdateError> {
    if root.join(".repair-lock").exists() {
        return Err(UpdateError::new(REPAIR_IN_PROGRESS));
    }
    Ok(())
}

struct UpdateLock(PathBuf);

impl UpdateLock {
    fn acquire(root: &Path) -> Result<Self, UpdateError> {
        let (Some(parent), Some(name)) = (root.parent(), root.file_name()) else {
            return Err(UpdateError::new(EXTERNAL_INSTALL));
        };
        let mut lock = std::ffi::OsString::from(".");
        lock.push(name);
        lock.push(".update-lock");
        let lock = parent.join(lock);
        fs::create_dir(&lock).map_err(|error| {
            if error.kind() == io::ErrorKind::AlreadyExists {
                UpdateError::new("Another Snug update is in progress; try again when it finishes")
            } else {
                UpdateError::new("Snug's installation directory is not writable")
            }
        })?;
        Ok(Self(lock))
    }
}

impl Drop for UpdateLock {
    fn drop(&mut self) {
        let _ = fs::remove_dir(&self.0);
    }
}

#[derive(Clone, Copy)]
struct Target {
    triple: &'static str,
    header: fn(&[u8; 20]) -> bool,
}

fn elf_header(bytes: &[u8; 20], machine: u16) -> bool {
    let kind = u16::from_le_bytes([bytes[16], bytes[17]]);
    bytes.starts_with(b"\x7fELF\x02\x01\x01")
        && matches!(kind, 2 | 3)
        && u16::from_le_bytes([bytes[18], bytes[19]]) == machine
}

fn macho_header(bytes: &[u8; 20], cpu: u32) -> bool {
    bytes.starts_with(b"\xcf\xfa\xed\xfe")
        && u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) == cpu
        && bytes[12..16] == [2, 0, 0, 0]
}

fn release_target(os: &str, arch: &str) -> Option<Target> {
    let (triple, header): (_, fn(&[u8; 20]) -> bool) = match (os, arch) {
        ("macos", "aarch64") => ("aarch64-apple-darwin", |bytes| {
            macho_header(bytes, 0x0100_000c)
        }),
        ("macos", "x86_64") => ("x86_64-apple-darwin", |bytes| {
            macho_header(bytes, 0x0100_0007)
        }),
        ("linux", "aarch64") => ("aarch64-unknown-linux-gnu", |bytes| elf_header(bytes, 183)),
        ("linux", "x86_64") => ("x86_64-unknown-linux-gnu", |bytes| elf_header(bytes, 62)),
        _ => return None,
    };
    Some(Target { triple, header })
}

struct Asset {
    url: String,
    digest: [u8; 32],
    size: u64,
}

fn parse_sha256(text: &str) -> Option<[u8; 32]> {
    let hex = text.strip_prefix("sha256:")?;
    if hex.len() != 64 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let mut result = [0; 32];
    for (index, byte) in result.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(result)
}

fn release_asset(checked: &CheckedRelease, target: Target) -> Result<Asset, UpdateError> {
    let version = &checked.latest;
    let tag = format!("v{version}");
    let release = checked
        .release
        .as_ref()
        .filter(|release| release.tag_name == tag)
        .ok_or_else(|| {
            UpdateError::new("the stable release must use a vSEMVER tag for managed updates")
        })?;
    let name = format!("snug-{version}-{}", target.triple);
    let assets = release
        .assets
        .as_array()
        .ok_or_else(|| UpdateError::new("the release has no verified native binary asset"))?;
    let mut matching = assets
        .iter()
        .filter(|asset| asset["name"].as_str() == Some(&name));
    let exactly_one =
        || UpdateError::new(format!("the release must provide exactly one {name} asset"));
    let asset = matching.next().ok_or_else(exactly_one)?;
    if matching.next().is_some() {
        return Err(exactly_one());
    }
    let digest = asset["digest"]
        .as_str()
        .and_then(parse_sha256)
        .ok_or_else(|| {
            UpdateError::new("the release asset is missing its GitHub SHA-256 digest")
        })?;
    let url = format!(
        "https://github.com/yklucz/snug/releases/download/{}/{}",
        tag.replace('+', "%2B"),
        name.replace('+', "%2B")
    );
    if asset["browser_download_url"].as_str() != Some(&url)
        || asset["state"].as_str() != Some("uploaded")
    {
        return Err(UpdateError::new(
            "the release asset must be an uploaded official Snug HTTPS download",
        ));
    }
    let size = asset["size"]
        .as_u64()
        .filter(|size| (1..=DOWNLOAD_LIMIT).contains(size))
        .ok_or_else(|| {
            UpdateError::new("the release asset has an invalid or excessive download size")
        })?;
    Ok(Asset { url, digest, size })
}

fn download(
    asset: &Asset,
    destination: &Path,
    source: &impl Transport,
    interrupt: &Interrupt,
) -> Result<(), UpdateError> {
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)
        .map_err(|_| staging_error())?;
    let started = Instant::now();
    let input = source.get(&asset.url, DOWNLOAD_TIMEOUT);
    interrupt.check()?;
    let mut input = input?.take(asset.size + 1);
    let mut hasher = Sha256::new();
    let mut count = 0;
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = input.read(&mut buffer);
        interrupt.check()?;
        let read = read.map_err(read_error)?;
        if started.elapsed() > DOWNLOAD_TIMEOUT {
            return Err(UpdateError::new("release download timed out"));
        }
        if read == 0 {
            break;
        }
        count += read as u64;
        if count > asset.size {
            return Err(UpdateError::new(
                "release download exceeds the expected size",
            ));
        }
        hasher.update(&buffer[..read]);
        output
            .write_all(&buffer[..read])
            .map_err(|_| staging_error())?;
    }
    if count != asset.size {
        return Err(UpdateError::new("release download is incomplete"));
    }
    let actual: [u8; 32] = hasher.finalize().into();
    if actual != asset.digest {
        return Err(UpdateError::new("release download checksum mismatch"));
    }
    output.sync_all().map_err(|_| staging_error())
}

fn stage_binary(binary: &Path, target: Target) -> Result<(), UpdateError> {
    let mut header = [0_u8; 20];
    let file = File::open(binary).map_err(|_| staging_error())?;
    if (&file).read_exact(&mut header).is_err() || !(target.header)(&header) {
        return Err(UpdateError::new(
            "the release asset is not a native executable for this platform",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o755))
            .map_err(|_| staging_error())?;
    }
    Ok(())
}

fn staging_error() -> UpdateError {
    UpdateError::new("unable to stage the update; the previous Snug installation was preserved")
}

fn validation_error() -> UpdateError {
    UpdateError::new("new Snug installation could not complete offline validation")
}

fn run_probe(
    binary: &Path,
    arguments: &[&str],
    limit: u64,
    interrupt: &Interrupt,
) -> Result<(ExitStatus, Vec<u8>), UpdateError> {
    let root = binary.parent().ok_or_else(validation_error)?;
    let start = Instant::now();
    let mut child = Command::new(binary)
        .args(arguments)
        .current_dir(root)
        .env("SNUG_NO_UPDATE_CHECK", "1")
        .env("SNUG_MANAGED_ROOT", root)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|_| validation_error())?;
    let result = (|| {
        let stdout = child.stdout.take().ok_or_else(validation_error)?;
        let (write_output, output) = mpsc::channel();
        thread::Builder::new()
            .name("snug-update-validate".into())
            .spawn(move || {
                let mut bytes = Vec::new();
                let result = stdout
                    .take(limit + 1)
                    .read_to_end(&mut bytes)
                    .map(|_| bytes);
                let _ = write_output.send(result);
            })
            .map_err(|_| validation_error())?;
        let status = loop {
            interrupt.check()?;
            if let Some(status) = child.try_wait().map_err(|_| validation_error())? {
                break status;
            }
            if start.elapsed() >= VALIDATION_TIMEOUT {
                return Err(validation_error());
            }
            thread::sleep(Duration::from_millis(10));
        };
        let remaining = VALIDATION_TIMEOUT
            .checked_sub(start.elapsed())
            .ok_or_else(validation_error)?;
        let output = output
            .recv_timeout(remaining)
            .map_err(|_| validation_error())?
            .map_err(|_| validation_error())?;
        interrupt.check()?;
        if output.len() as u64 > limit {
            return Err(validation_error());
        }
        Ok((status, output))
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

fn validate(binary: &Path, version: &str, interrupt: &Interrupt) -> Result<(), UpdateError> {
    let (status, output) = run_probe(binary, &["--version"], 4096, interrupt)?;
    let output = std::str::from_utf8(&output).map_err(|_| validation_error())?;
    if !status.success() || output.trim() != format!("snug {version}") {
        return Err(UpdateError::new(
            "new Snug CLI did not pass version validation",
        ));
    }
    let (status, output) = run_probe(binary, &["doctor", "--json"], 1024 * 1024, interrupt)?;
    let healthy = serde_json::from_slice::<Value>(&output)
        .is_ok_and(|report| report["ok"].as_bool() == Some(true));
    if !status.success() || !healthy {
        return Err(UpdateError::new(
            "new Snug runtime did not pass its offline startup check",
        ));
    }
    Ok(())
}

fn replace_binary(
    managed: &Managed,
    mut work: Workspace,
    staged: &Path,
    verify: impl FnOnce(&Path) -> Result<(), UpdateError>,
) -> Result<(), UpdateError> {
    let backup = work.path.join("previous-snug");
    fs::hard_link(&managed.binary, &backup).map_err(|_| staging_error())?;
    work.keep = true;
    if fs::rename(staged, &managed.binary).is_err() {
        work.keep = false;
        return Err(UpdateError::new(
            "installation replacement failed; the previous Snug installation was preserved",
        ));
    }
    if let Err(error) = verify(&managed.binary) {
        if fs::rename(&backup, &managed.binary).is_err() {
            return Err(UpdateError {
                message: format!(
                    "update rollback could not finish; the previous Snug binary is preserved at {}. Restore that file to the original installation path before retrying",
                    backup.display()
                ),
                interrupted: error.interrupted,
            });
        }
        work.keep = false;
        return if error.interrupted {
            Err(error)
        } else {
            Err(UpdateError::new(format!(
                "{error}; the previous Snug installation was preserved"
            )))
        };
    }
    work.keep = false;
    Ok(())
}

fn perform_with(
    managed: &Managed,
    current: &str,
    store: Option<&Store>,
    source: &impl Transport,
    target: Target,
    interrupt: &Interrupt,
    verify: impl Fn(&Path, &str, &Interrupt) -> Result<(), UpdateError>,
) -> Result<String, UpdateError> {
    let _lock = UpdateLock::acquire(&managed.root)?;
    check_repair(&managed.root)?;
    interrupt.check()?;
    let checked = check_release(current, store, source);
    interrupt.check()?;
    let checked = checked?;
    if !checked.available {
        return Ok(checked.status_text(current));
    }
    let asset = release_asset(&checked, target)?;
    let parent = managed.root.parent().ok_or_else(staging_error)?;
    let work = Workspace::new(parent, ".snug-update").map_err(|_| staging_error())?;
    let staged_dir = work.path.join("staged");
    fs::create_dir(&staged_dir).map_err(|_| staging_error())?;
    fs::write(staged_dir.join(INSTALL_MARKER), MANAGED_MARKER).map_err(|_| staging_error())?;
    let staged = staged_dir.join("snug");
    download(&asset, &staged, source, interrupt)?;
    stage_binary(&staged, target)?;
    verify(&staged, &checked.latest, interrupt)?;
    check_repair(&managed.root)?;
    interrupt.check()?;
    replace_binary(managed, work, &staged, |binary| {
        verify(binary, &checked.latest, interrupt)?;
        interrupt.check()
    })?;
    Ok(format!(
        "Updated Snug from {current} to {}.",
        checked.latest
    ))
}

pub(super) fn perform(
    current: &str,
    store: Option<&Store>,
    source: &impl Transport,
) -> Result<String, UpdateError> {
    if cfg!(target_os = "windows") {
        return Err(UpdateError::new(format!(
            "Windows managed updates are maintained on the windows branch. {EXTERNAL_INSTALL}"
        )));
    }
    let current_exe = env::current_exe().map_err(|_| UpdateError::new(EXTERNAL_INSTALL))?;
    let configured = env::var_os("SNUG_MANAGED_ROOT").map(PathBuf::from);
    let managed = identified_installation(&current_exe, configured.as_deref())?;
    let target = release_target(env::consts::OS, env::consts::ARCH).ok_or_else(|| {
        UpdateError::new(format!(
            "no native managed update is available for this platform. {EXTERNAL_INSTALL}"
        ))
    })?;
    with_interrupt(|interrupt| {
        perform_with(
            &managed, current, store, source, target, interrupt, validate,
        )
    })
}

#[cfg(test)]
mod tests;
