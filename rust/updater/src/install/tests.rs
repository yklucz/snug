use std::cell::{Cell, RefCell};
use std::io::Cursor;

use serde_json::json;

use super::*;
use crate::API_URL;

const CURRENT: &str = "1.10.0";
const LATEST: &str = "1.10.2";

struct Fixture {
    directory: Workspace,
    managed: Managed,
    target: Target,
    interrupt: Interrupt,
    body: Vec<u8>,
    url: String,
    metadata: Value,
}

impl Fixture {
    fn new() -> Self {
        let directory = Workspace::new(&env::temp_dir(), "snug-install-test").unwrap();
        let root = directory.path.join("snug-install");
        let binary = root.join("snug");
        fs::create_dir(&root).unwrap();
        fs::write(root.join(INSTALL_MARKER), MANAGED_MARKER).unwrap();
        fs::write(root.join("runtime-state"), b"retained").unwrap();
        fs::write(&binary, b"original binary").unwrap();
        let managed = identified_installation(&binary, Some(&root)).unwrap();
        let target = release_target("linux", "x86_64").unwrap();
        let mut body = vec![0; 1024];
        body[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        body[16] = 2;
        body[18] = 62;
        let filename = format!("snug-{LATEST}-{}", target.triple);
        let url = format!("https://github.com/yklucz/snug/releases/download/v{LATEST}/{filename}");
        let metadata = json!({
            "tag_name": format!("v{LATEST}"),
            "draft": false,
            "prerelease": false,
            "assets": [{
                "name": filename,
                "state": "uploaded",
                "browser_download_url": url,
                "digest": format!("sha256:{:x}", Sha256::digest(&body)),
                "size": body.len(),
            }],
        });
        Self {
            directory,
            managed,
            target,
            interrupt: Interrupt(Arc::new(AtomicBool::new(false))),
            body,
            url,
            metadata,
        }
    }

    fn update(
        &self,
        verify: impl Fn(&Path, &str, &Interrupt) -> Result<(), UpdateError>,
    ) -> Result<String, UpdateError> {
        perform_with(
            &self.managed,
            CURRENT,
            None,
            self,
            self.target,
            &self.interrupt,
            verify,
        )
    }

    fn original_survived(&self) {
        assert_eq!(fs::read(&self.managed.binary).unwrap(), b"original binary");
        assert_eq!(fs::read_dir(&self.directory.path).unwrap().count(), 1);
    }
}

impl Transport for Fixture {
    fn get(&self, url: &str, timeout: Duration) -> Result<Box<dyn Read>, UpdateError> {
        if url == API_URL {
            assert_eq!(timeout, crate::CHECK_TIMEOUT);
            Ok(Box::new(Cursor::new(
                serde_json::to_vec(&self.metadata).unwrap(),
            )))
        } else {
            assert_eq!(url, self.url);
            assert_eq!(timeout, DOWNLOAD_TIMEOUT);
            Ok(Box::new(Cursor::new(self.body.clone())))
        }
    }
}

#[test]
fn installation_ownership_requires_a_native_marker_and_matching_launcher() {
    let setup = Fixture::new();
    let (binary, root) = (&setup.managed.binary, &setup.managed.root);
    assert!(identified_installation(binary, None).is_err());
    assert!(identified_installation(binary, root.parent()).is_err());
    fs::write(
        root.join(INSTALL_MARKER),
        b"{\"schema\":1,\"kind\":\"homebrew\",\"branch\":\"main\"}",
    )
    .unwrap();
    assert!(identified_installation(binary, Some(root)).is_err());
    fs::write(root.join(INSTALL_MARKER), MANAGED_MARKER).unwrap();
    fs::create_dir(root.join(".repair-lock")).unwrap();
    assert_eq!(
        identified_installation(binary, Some(root))
            .err()
            .unwrap()
            .to_string(),
        REPAIR_IN_PROGRESS
    );
}

#[cfg(unix)]
#[test]
fn installer_can_link_to_a_managed_binary_but_marker_must_be_a_real_file() {
    use std::os::unix::fs::symlink;

    let setup = Fixture::new();
    let (binary, root) = (&setup.managed.binary, &setup.managed.root);
    let launcher = setup.directory.path.join("snug");
    symlink(binary, &launcher).unwrap();
    assert!(identified_installation(&launcher, Some(root)).is_ok());

    let marker = root.join(INSTALL_MARKER);
    let elsewhere = setup.directory.path.join(INSTALL_MARKER);
    fs::rename(&marker, &elsewhere).unwrap();
    symlink(&elsewhere, &marker).unwrap();
    assert!(identified_installation(binary, Some(root)).is_err());
}

#[test]
fn installation_validates_staged_and_published_binary_and_preserves_other_files() {
    let setup = Fixture::new();
    let observed = RefCell::new(Vec::new());
    let text = setup
        .update(|binary, version, _| {
            assert_eq!(version, LATEST);
            assert_eq!(fs::read(binary).unwrap(), setup.body);
            assert_eq!(
                fs::read(binary.with_file_name(INSTALL_MARKER)).unwrap(),
                MANAGED_MARKER
            );
            observed.borrow_mut().push(binary.to_owned());
            Ok(())
        })
        .unwrap();
    assert_eq!(text, format!("Updated Snug from {CURRENT} to {LATEST}."));
    assert_eq!(observed.borrow().len(), 2);
    assert_ne!(observed.borrow()[0], setup.managed.binary);
    assert_eq!(observed.borrow()[1], setup.managed.binary);
    assert_eq!(fs::read(&setup.managed.binary).unwrap(), setup.body);
    assert_eq!(
        fs::read(setup.managed.root.join("runtime-state")).unwrap(),
        b"retained"
    );
    assert_eq!(fs::read_dir(&setup.directory.path).unwrap().count(), 1);
}

#[test]
fn asset_metadata_requires_an_exact_official_asset_digest_and_size() {
    let mut setup = Fixture::new();
    let base = setup.metadata.clone();
    for (field, value, message) in [
        (
            "digest",
            json!("sha256:missing"),
            "missing its GitHub SHA-256 digest",
        ),
        (
            "browser_download_url",
            json!("https://github.com/example/unexpected"),
            "official Snug HTTPS download",
        ),
        (
            "state",
            json!("new"),
            "uploaded official Snug HTTPS download",
        ),
        ("size", json!(DOWNLOAD_LIMIT + 1), "excessive download size"),
        ("size", json!(true), "invalid or excessive download size"),
    ] {
        setup.metadata["assets"][0][field] = value;
        let error = setup
            .update(|_, _, _| panic!("must not run the asset"))
            .unwrap_err();
        assert!(error.to_string().contains(message), "{error}");
        setup.original_survived();
        setup.metadata = base.clone();
    }
    let asset = setup.metadata["assets"][0].clone();
    setup.metadata["assets"] = json!([asset, asset]);
    assert!(
        setup
            .update(|_, _, _| panic!("must not run duplicate assets"))
            .unwrap_err()
            .to_string()
            .contains("exactly one")
    );
    setup.original_survived();
}

#[test]
fn payload_size_checksum_and_executable_header_are_verified_before_launch() {
    let mut setup = Fixture::new();
    let expected = setup.body.clone();
    setup.body.push(0);
    assert!(
        setup
            .update(|_, _, _| panic!("oversized body"))
            .unwrap_err()
            .to_string()
            .contains("exceeds the expected size")
    );
    setup.original_survived();
    setup.body = expected[..expected.len() - 1].to_vec();
    assert!(
        setup
            .update(|_, _, _| panic!("partial body"))
            .unwrap_err()
            .to_string()
            .contains("download is incomplete")
    );
    setup.original_survived();
    setup.body = expected;
    setup.body[0] = b'!';
    assert!(
        setup
            .update(|_, _, _| panic!("bad checksum"))
            .unwrap_err()
            .to_string()
            .contains("checksum mismatch")
    );
    setup.original_survived();
    setup.metadata["assets"][0]["digest"] =
        json!(format!("sha256:{:x}", Sha256::digest(&setup.body)));
    assert!(
        setup
            .update(|_, _, _| panic!("bad executable"))
            .unwrap_err()
            .to_string()
            .contains("not a native executable")
    );
    setup.original_survived();
}

#[test]
fn validation_before_or_after_publication_preserves_the_original_on_failure() {
    for failure_call in [1, 2] {
        let setup = Fixture::new();
        let calls = Cell::new(0);
        let error = setup
            .update(|_, _, _| {
                calls.set(calls.get() + 1);
                if calls.get() == failure_call {
                    Err(UpdateError::new(
                        "new Snug runtime did not pass its offline startup check",
                    ))
                } else {
                    Ok(())
                }
            })
            .unwrap_err();
        assert_eq!(calls.get(), failure_call);
        assert!(error.to_string().contains("offline startup check"));
        setup.original_survived();
    }
}

#[test]
fn interruption_after_publication_rolls_back_and_exits_130() {
    let setup = Fixture::new();
    let error = setup
        .update(|binary, _, interrupt| {
            if binary == setup.managed.binary {
                interrupt.0.store(true, Ordering::Relaxed);
            }
            Ok(())
        })
        .unwrap_err();
    assert_eq!(error.exit_code(), 130);
    setup.original_survived();
}

#[test]
fn a_failed_rollback_keeps_the_backup_and_reports_its_location() {
    let setup = Fixture::new();
    let error = setup
        .update(|binary, _, _| {
            if binary != setup.managed.binary {
                return Ok(());
            }
            fs::remove_file(binary).unwrap();
            fs::create_dir(binary).unwrap();
            Err(UpdateError::new(
                "forced post-publication validation failure",
            ))
        })
        .unwrap_err();
    let workspace = fs::read_dir(&setup.directory.path)
        .unwrap()
        .flatten()
        .find(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(".snug-update-")
        })
        .unwrap();
    let backup = workspace.path().join("previous-snug");
    assert_eq!(fs::read(&backup).unwrap(), b"original binary");
    assert!(error.to_string().contains(backup.to_str().unwrap()));
}

#[test]
fn updater_refuses_to_remove_a_lock_it_does_not_own() {
    let setup = Fixture::new();
    let lock = UpdateLock::acquire(&setup.managed.root).unwrap();
    let error = setup
        .update(|_, _, _| panic!("must not run under another update's lock"))
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Another Snug update is in progress")
    );
    assert!(lock.0.exists());
    drop(lock);
    setup.original_survived();
}
