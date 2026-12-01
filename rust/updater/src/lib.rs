//! Stable release checks and verified updates for managed Snug binaries.

#![forbid(unsafe_code)]

use std::cmp::Ordering;
use std::env;
use std::fmt;
use std::io::Read;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::Value;

mod http;
mod install;
mod state;
mod version;
mod workspace;

use http::{GitHub, Transport};
use state::Store;
use version::Version;

const API_URL: &str = "https://api.github.com/repos/yklucz/snug/releases/latest";
const CHECK_TIMEOUT: Duration = Duration::from_secs(5);
const METADATA_LIMIT: u64 = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Check,
    EnableChecks,
    DisableChecks,
    Install,
}

#[derive(Debug)]
pub struct UpdateError {
    message: String,
    interrupted: bool,
}

impl UpdateError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            interrupted: false,
        }
    }

    fn interrupted() -> Self {
        Self {
            message: "interrupted".to_owned(),
            interrupted: true,
        }
    }

    /// All update errors use exit status 2, except an interrupted command (130).
    pub fn exit_code(&self) -> u8 {
        if self.interrupted { 130 } else { 2 }
    }
}

impl fmt::Display for UpdateError {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        output.write_str(&self.message)
    }
}

impl std::error::Error for UpdateError {}

#[derive(Debug, Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    #[serde(default)]
    assets: Value,
}

struct CheckedRelease {
    latest: String,
    available: bool,
    release: Option<Release>,
}

impl CheckedRelease {
    fn status_text(&self, current: &str) -> String {
        if self.available {
            format!(
                "Current version: {current}\nLatest version:  {}\n\nUpdate available.\nRun `snug update` to install it.",
                self.latest
            )
        } else {
            format!("Snug {current} is up to date.")
        }
    }
}

fn check_release(
    current: &str,
    store: Option<&Store>,
    source: &impl Transport,
) -> Result<CheckedRelease, UpdateError> {
    let current_version = Version::parse(current)?;
    if let Some(store) = store {
        store.record_check(None);
    }
    let started = Instant::now();
    let mut input = source.get(API_URL, CHECK_TIMEOUT)?.take(METADATA_LIMIT + 1);
    let mut raw = Vec::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = input.read(&mut buffer).map_err(http::read_error)?;
        if started.elapsed() > CHECK_TIMEOUT {
            return Err(UpdateError::new("network request timed out"));
        }
        if read == 0 {
            break;
        }
        raw.extend_from_slice(&buffer[..read]);
        if raw.len() as u64 > METADATA_LIMIT {
            return Err(UpdateError::new(
                "GitHub release metadata exceeds the size limit",
            ));
        }
    }
    let json: Value = serde_json::from_slice(&raw)
        .map_err(|_| UpdateError::new("GitHub returned invalid release JSON"))?;
    let release: Release = serde_json::from_value(json)
        .map_err(|_| UpdateError::new("GitHub returned unexpected release metadata"))?;
    let latest = release
        .tag_name
        .strip_prefix('v')
        .unwrap_or(&release.tag_name);
    let latest_version = Version::parse(latest)?;
    if release.draft || release.prerelease || latest_version.is_prerelease() {
        return Ok(CheckedRelease {
            latest: current.to_owned(),
            available: false,
            release: None,
        });
    }
    if let Some(store) = store {
        store.record_check(Some(latest));
    }
    Ok(CheckedRelease {
        latest: latest.to_owned(),
        available: latest_version.precedence(&current_version) == Ordering::Greater,
        release: Some(release),
    })
}

fn automatic_checks_disabled() -> bool {
    env::var_os("SNUG_NO_UPDATE_CHECK").is_some_and(|value| !value.is_empty())
}

pub struct AutomaticCheck {
    receiver: Option<Receiver<CheckedRelease>>,
    store: Store,
}

impl AutomaticCheck {
    /// Poll without waiting. The caller chooses whether to print on this terminal.
    pub fn take_notice(&mut self) -> Option<String> {
        let result = self.receiver.as_ref()?.try_recv().ok()?;
        self.receiver = None;
        if automatic_checks_disabled() || !self.store.enabled() || !result.available {
            return None;
        }
        Some(format!(
            "Update available: Snug {}\nRun `snug update` to install.",
            result.latest
        ))
    }
}

/// Start a throttled background update check. A failed attempt still starts the
/// throttle interval, and the caller never waits for the background thread.
pub fn start_automatic_check(current_version: &str) -> Option<AutomaticCheck> {
    if automatic_checks_disabled() {
        return None;
    }
    start_with(current_version, Store(state::default_path()?), GitHub)
}

fn start_with(
    current_version: &str,
    store: Store,
    source: impl Transport + Send + 'static,
) -> Option<AutomaticCheck> {
    Version::parse(current_version).ok()?;
    if !store.claim_automatic_check() {
        return None;
    }
    let current = current_version.to_owned();
    let worker_store = Store(store.0.clone());
    let (sender, receiver) = mpsc::channel();
    thread::Builder::new()
        .name("snug-update-check".to_owned())
        .spawn(move || {
            if let Ok(result) = check_release(&current, Some(&worker_store), &source) {
                let _ = sender.send(result);
            }
        })
        .ok()?;
    Some(AutomaticCheck {
        receiver: Some(receiver),
        store,
    })
}

/// Run an explicit update operation and return the CLI message without a final newline.
pub fn run(mode: Mode, current_version: &str) -> Result<String, UpdateError> {
    let store = state::default_path().map(Store);
    match mode {
        Mode::EnableChecks | Mode::DisableChecks => {
            let enabled = mode == Mode::EnableChecks;
            let store = store.ok_or_else(|| {
                UpdateError::new(
                    "unable to save update-check preference; update state is unwritable",
                )
            })?;
            store.set_enabled(enabled)?;
            Ok(format!(
                "Automatic update checks {}.",
                if enabled { "enabled" } else { "disabled" }
            ))
        }
        Mode::Check => install::with_interrupt(|interrupted| {
            let result = check_release(current_version, store.as_ref(), &GitHub);
            interrupted.check()?;
            result.map(|result| result.status_text(current_version))
        }),
        Mode::Install => install::perform(current_version, store.as_ref(), &GitHub),
    }
}

#[cfg(test)]
mod tests {
    use std::io::{self, Cursor};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use serde_json::json;

    use super::*;
    use crate::workspace::Workspace;

    struct Metadata(Vec<u8>);

    impl Transport for Metadata {
        fn get(&self, url: &str, timeout: Duration) -> Result<Box<dyn Read>, UpdateError> {
            assert_eq!(url, API_URL);
            assert_eq!(timeout, CHECK_TIMEOUT);
            Ok(Box::new(Cursor::new(self.0.clone())))
        }
    }

    fn release(tag: &str, draft: bool, prerelease: bool) -> Metadata {
        Metadata(
            serde_json::to_vec(&json!({"tag_name":tag,"draft":draft,"prerelease":prerelease}))
                .unwrap(),
        )
    }

    #[test]
    fn stable_release_check_works_with_automatic_checks_disabled() {
        let tmp = Workspace::new(&env::temp_dir(), "snug-check-test").unwrap();
        let store = Store(tmp.path.join("update.json"));
        store.set_enabled(false).unwrap();
        let result =
            check_release("1.9.0", Some(&store), &release("v1.10.0", false, false)).unwrap();
        assert_eq!(result.latest, "1.10.0");
        assert!(result.available);
        assert_eq!(
            result.status_text("1.9.0"),
            "Current version: 1.9.0\nLatest version:  1.10.0\n\nUpdate available.\nRun `snug update` to install it."
        );
        assert!(!store.enabled());
    }

    #[test]
    fn previews_and_drafts_are_never_offered() {
        for source in [
            release("v2.0.0", true, false),
            release("v2.0.0", false, true),
            release("v2.0.0-rc.1", false, false),
        ] {
            let result = check_release("1.9.0", None, &source).unwrap();
            assert_eq!(result.latest, "1.9.0");
            assert!(!result.available);
            assert!(result.release.is_none());
        }
    }

    #[test]
    fn checks_metadata_bounds_and_types() {
        for (body, expected) in [
            (b"[".to_vec(), "GitHub returned invalid release JSON"),
            (
                b"[]".to_vec(),
                "GitHub returned unexpected release metadata",
            ),
            (
                b"{\"tag_name\":\"v2.0.0\",\"draft\":false,\"prerelease\":0}".to_vec(),
                "GitHub returned unexpected release metadata",
            ),
            (
                vec![b' '; METADATA_LIMIT as usize + 1],
                "GitHub release metadata exceeds the size limit",
            ),
        ] {
            assert_eq!(
                check_release("1.9.0", None, &Metadata(body))
                    .err()
                    .unwrap()
                    .to_string(),
                expected
            );
        }
    }

    #[test]
    fn an_unfinished_automatic_check_returns_immediately_and_throttles() {
        struct Slow {
            release: mpsc::Receiver<()>,
            finished: Arc<AtomicBool>,
        }
        impl Transport for Slow {
            fn get(&self, _: &str, _: Duration) -> Result<Box<dyn Read>, UpdateError> {
                self.release.recv_timeout(Duration::from_secs(2)).unwrap();
                self.finished.store(true, Ordering::SeqCst);
                Ok(Box::new(io::Cursor::new(b"{}")))
            }
        }
        let tmp = Workspace::new(&env::temp_dir(), "snug-background-test").unwrap();
        let state = tmp.path.join("update.json");
        let (release, wait) = mpsc::channel();
        let finished = Arc::new(AtomicBool::new(false));
        let mut check = start_with(
            "1.9.0",
            Store(state.clone()),
            Slow {
                release: wait,
                finished: finished.clone(),
            },
        )
        .unwrap();
        assert!(!finished.load(Ordering::SeqCst));
        assert!(check.take_notice().is_none());
        assert!(start_with("1.9.0", Store(state), Metadata(Vec::new())).is_none());
        release.send(()).unwrap();
    }
}
