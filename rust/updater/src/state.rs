use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::Value;

use crate::{UpdateError, version::Version, workspace::Workspace};

pub(super) const STATE_LIMIT: u64 = 16 * 1024;
const CHECK_INTERVAL: f64 = 86_400.0;

pub(super) fn default_path() -> Option<PathBuf> {
    platform_path(
        env::consts::OS,
        env::home_dir(),
        env::var_os("XDG_STATE_HOME").map(PathBuf::from),
        env::var_os("LOCALAPPDATA").map(PathBuf::from),
    )
}

fn platform_path(
    os: &str,
    home: Option<PathBuf>,
    xdg: Option<PathBuf>,
    local: Option<PathBuf>,
) -> Option<PathBuf> {
    match os {
        "macos" => Some(home?.join("Library/Application Support/Snug/update.json")),
        "windows" => {
            let root = local
                .filter(|path| path.is_absolute())
                .or_else(|| home.map(|path| path.join("AppData/Local")))?;
            Some(root.join("Snug/state/update.json"))
        }
        _ => {
            let root = xdg
                .filter(|path| path.is_absolute())
                .or_else(|| home.map(|path| path.join(".local/state")))?;
            Some(root.join("snug/update.json"))
        }
    }
}

#[derive(Debug, Default, Serialize)]
struct State {
    #[serde(skip_serializing_if = "Option::is_none")]
    automatic_checks: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_check: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    latest_version: Option<String>,
}

pub(super) struct Store(pub(super) PathBuf);

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

impl Store {
    fn read(&self) -> State {
        let Ok(raw) = read_bounded(&self.0, STATE_LIMIT) else {
            return State::default();
        };
        let Ok(data) = serde_json::from_slice::<Value>(&raw) else {
            return State::default();
        };
        State {
            automatic_checks: data["automatic_checks"].as_bool(),
            last_check: data["last_check"]
                .as_f64()
                .filter(|stamp| (0.0..=1e12).contains(stamp)),
            latest_version: data["latest_version"]
                .as_str()
                .filter(|version| Version::parse(version).is_ok())
                .map(str::to_owned),
        }
    }

    fn lock(&self) -> io::Result<File> {
        let lock_path = self.0.with_extension("lock");
        fs::create_dir_all(lock_path.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let lock = options.open(lock_path)?;
        lock.try_lock().map_err(io::Error::from)?;
        Ok(lock)
    }

    fn write(&self, state: &State) -> io::Result<()> {
        let parent = self.0.parent().ok_or(io::ErrorKind::InvalidInput)?;
        let workspace = Workspace::new(parent, ".update")?;
        let path = workspace.path.join("update.json");
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&path)?;
        serde_json::to_writer(&mut file, state)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        drop(file);
        fs::rename(path, &self.0)
    }

    pub(super) fn enabled(&self) -> bool {
        self.read().automatic_checks.unwrap_or(true)
    }

    pub(super) fn set_enabled(&self, enabled: bool) -> Result<(), UpdateError> {
        let _lock = self.lock().map_err(|_| {
            UpdateError::new(
                "unable to save update-check preference; update state is busy or unwritable",
            )
        })?;
        let mut state = self.read();
        state.automatic_checks = Some(enabled);
        self.write(&state).map_err(|_| {
            UpdateError::new("unable to save update-check preference; update state is unwritable")
        })
    }

    pub(super) fn claim_automatic_check(&self) -> bool {
        let Ok(_lock) = self.lock() else { return false };
        let mut state = self.read();
        let now = now();
        if !state.automatic_checks.unwrap_or(true)
            || (0.0..CHECK_INTERVAL).contains(&(now - state.last_check.unwrap_or_default()))
        {
            return false;
        }
        state.last_check = Some(now);
        self.write(&state).is_ok()
    }

    pub(super) fn record_check(&self, latest: Option<&str>) {
        if let Ok(_lock) = self.lock() {
            let mut state = self.read();
            if let Some(latest) = latest {
                state.latest_version = Some(latest.to_owned());
            } else {
                state.last_check = Some(now());
            }
            let _ = self.write(&state);
        }
    }
}

pub(super) fn read_bounded(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let mut raw = Vec::new();
    File::open(path)?.take(limit + 1).read_to_end(&mut raw)?;
    if raw.len() as u64 > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "file exceeds the size limit",
        ));
    }
    Ok(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_paths_follow_existing_platform_conventions() {
        let home = Some(PathBuf::from("/home/example"));
        let relative = Some(PathBuf::from("relative"));
        assert_eq!(
            platform_path("macos", home.clone(), None, None).unwrap(),
            Path::new("/home/example/Library/Application Support/Snug/update.json")
        );
        assert_eq!(
            platform_path("linux", home.clone(), relative, None).unwrap(),
            Path::new("/home/example/.local/state/snug/update.json")
        );
        assert_eq!(
            platform_path("linux", None, Some(PathBuf::from("/xdg")), None).unwrap(),
            Path::new("/xdg/snug/update.json")
        );
        assert_eq!(
            platform_path("windows", home, None, None).unwrap(),
            Path::new("/home/example/AppData/Local/Snug/state/update.json")
        );
    }

    #[test]
    fn preference_and_state_lock_control_automatic_checks() {
        let workspace = Workspace::new(&env::temp_dir(), "snug-state-test").unwrap();
        let store = Store(workspace.path.join("state/update.json"));
        store.set_enabled(false).unwrap();
        assert!(!store.claim_automatic_check());
        store.set_enabled(true).unwrap();
        let busy = store.lock().unwrap();
        assert!(!store.claim_automatic_check());
        assert!(store.set_enabled(false).is_err());
        drop(busy);
        assert!(store.claim_automatic_check());
        assert!(!store.claim_automatic_check());
        store.record_check(Some("1.10.0"));
        assert_eq!(store.read().latest_version.as_deref(), Some("1.10.0"));
        assert!(store.read().last_check.unwrap() > 0.0);
    }

    #[test]
    fn bad_and_future_state_does_not_suppress_automatic_checks() {
        let workspace = Workspace::new(&env::temp_dir(), "snug-state-test").unwrap();
        let store = Store(workspace.path.join("update.json"));
        for content in [
            b"malformed".as_slice(),
            b"{\"last_check\":1000000000000}",
            b"{\"last_check\":true}",
        ] {
            fs::write(&store.0, content).unwrap();
            assert!(store.claim_automatic_check());
        }
    }
}
