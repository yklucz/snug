#![cfg(unix)]

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::Write;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use zip::write::SimpleFileOptions;

struct Cli {
    temp: TempDir,
}

impl Cli {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir(temp.path().join("empty-path")).unwrap();
        Self { temp }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.temp.path().join(name)
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_snug"));
        command
            .current_dir(self.temp.path())
            .env("PATH", self.path("empty-path"))
            .env("HOME", self.temp.path())
            .env("XDG_STATE_HOME", self.path("state"))
            .env("SNUG_NO_UPDATE_CHECK", "1")
            .env_remove("SNUG_MANAGED_ROOT");
        command
    }

    fn run(&self, args: impl IntoIterator<Item = impl AsRef<OsStr>>, code: i32) -> Output {
        let output = self.command().args(args).output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(code),
            "stdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        output
    }

    fn ok(&self, args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> String {
        String::from_utf8(self.run(args, 0).stdout).unwrap()
    }
}

#[test]
fn writable_formats_round_trip_with_only_the_rust_executable() {
    let cli = Cli::new();
    let payload = b"Snug round-trip test\n";
    fs::create_dir(cli.path("tree")).unwrap();
    fs::write(cli.path("payload.txt"), payload).unwrap();
    fs::write(cli.path("tree/café.txt"), payload).unwrap();
    fs::write(cli.path("tree/other"), b"second payload").unwrap();
    fs::set_permissions(cli.path("tree/café.txt"), fs::Permissions::from_mode(0o640)).unwrap();
    symlink("café.txt", cli.path("tree/link")).unwrap();
    for (format, source) in [
        ("zip", "tree"),
        ("tar", "tree"),
        ("tar.gz", "tree"),
        ("tar.bz2", "tree"),
        ("tar.xz", "tree"),
        ("7z", "tree"),
        ("cpio", "tree"),
        ("ar", "payload.txt"),
        ("gz", "payload.txt"),
        ("bz2", "payload.txt"),
        ("xz", "payload.txt"),
        ("lzma", "payload.txt"),
    ] {
        let name = if source == "tree" {
            "tree"
        } else {
            "payload.txt"
        };
        let archive = format!("{name}.{format}");
        let output = format!("output-{format}");
        cli.ok(["create", &archive, source, "-q"]);
        let listing = cli.ok(["list", &archive]);
        cli.ok(["test", &archive, "-q"]);
        cli.ok(["extract", &archive, "-C", &output, "-q"]);
        if source == "tree" {
            assert!(listing.contains("tree/café.txt"), "{format}: {listing}");
            assert_eq!(
                fs::read(cli.path(&format!("{output}/tree/café.txt"))).unwrap(),
                payload,
                "{format}"
            );
            assert_eq!(
                fs::read(cli.path(&format!("{output}/tree/other"))).unwrap(),
                b"second payload",
                "{format}"
            );
            assert_eq!(
                fs::read_link(cli.path(&format!("{output}/tree/link"))).unwrap(),
                Path::new("café.txt"),
                "{format}"
            );
            let mode = fs::metadata(cli.path(&format!("{output}/tree/café.txt")))
                .unwrap()
                .mode();
            assert_eq!(mode & 0o777, 0o640, "{format}");
        } else {
            assert_eq!(listing, "payload.txt\n");
            assert_eq!(
                fs::read(cli.path(&format!("{output}/payload.txt"))).unwrap(),
                payload,
                "{format}"
            );
        }
    }
}

#[test]
fn independent_readers_verify_and_extract_vendored_fixtures() {
    let cli = Cli::new();
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
    let manifest: Vec<Value> =
        serde_json::from_slice(&fs::read(fixtures.join("manifest.json")).unwrap()).unwrap();
    fs::write(cli.path("zip-secret"), b"fixture-password\n").unwrap();
    for row in manifest {
        let name = row["name"].as_str().unwrap();
        let bytes = fs::read(fixtures.join(name)).unwrap();
        assert_eq!(bytes.len() as u64, row["size"].as_u64().unwrap());
        assert_eq!(
            format!("{:x}", Sha256::digest(&bytes)),
            row["sha256"].as_str().unwrap()
        );
        fs::write(cli.path(name), bytes).unwrap();
        let extra: &[&str] = if name == "sample-traditional.zip" {
            &["--password-file", "zip-secret"]
        } else {
            &[]
        };
        assert!(
            !cli.ok(["list", name].into_iter().chain(extra.iter().copied()))
                .is_empty()
        );
        cli.ok(["test", name, "-q"]
            .into_iter()
            .chain(extra.iter().copied()));
        let output = format!("{name}-out");
        cli.ok(["extract", name, "-C", &output, "-q"]
            .into_iter()
            .chain(extra.iter().copied()));
        assert!(
            cli.path(&output).read_dir().unwrap().next().is_some(),
            "{name}"
        );
    }
    assert_eq!(
        fs::read(cli.path("sample-traditional.zip-out/hello.txt")).unwrap(),
        b"ZIP password fixture\n"
    );
    assert_eq!(
        fs::read(cli.path("sample.xar-out/nested/hello.txt")).unwrap(),
        b"XAR round trip\n"
    );
    let error = cli.run(["test", "sample-traditional.zip", "-q"], 2);
    assert!(String::from_utf8_lossy(&error.stderr).contains("--password-file"));
    fs::write(cli.path("wrong-secret"), b"incorrect\n").unwrap();
    let error = cli.run(
        [
            "test",
            "sample-traditional.zip",
            "--password-file",
            "wrong-secret",
            "-q",
        ],
        2,
    );
    assert!(String::from_utf8_lossy(&error.stderr).contains("incorrect password"));
}

#[test]
fn solid_encrypted_7z_preserves_multiple_payloads() {
    let cli = Cli::new();
    fs::write(cli.path("secret"), b"  example password  \n").unwrap();
    fs::write(cli.path("wrong"), b"unrelated password\n").unwrap();
    let first = vec![b'a'; 150_003];
    let second = vec![b'z'; 390_002];
    fs::write(cli.path("first"), &first).unwrap();
    fs::write(cli.path("second"), &second).unwrap();
    cli.ok([
        "create",
        "data.7z",
        "first",
        "second",
        "--password-file",
        "secret",
        "-q",
    ]);
    assert!(
        cli.ok(["info", "data.7z", "--password-file", "secret"])
            .contains("encrypted")
    );
    for password in ["secret", "wrong"] {
        let result = cli.run(
            ["test", "data.7z", "--password-file", password, "-q"],
            if password == "secret" { 0 } else { 2 },
        );
        for secret in ["example password", "unrelated password"] {
            assert!(!String::from_utf8_lossy(&result.stderr).contains(secret));
        }
    }
    cli.run(["list", "data.7z"], 2);
    cli.ok([
        "extract",
        "data.7z",
        "--password-file",
        "secret",
        "-C",
        "out",
        "--max-ratio",
        "1",
        "-q",
    ]);
    assert_eq!(fs::read(cli.path("out/first")).unwrap(), first);
    assert_eq!(fs::read(cli.path("out/second")).unwrap(), second);
}

#[test]
fn zip_integrity_failure_preserves_existing_files_and_cleans_staging() {
    let cli = Cli::new();
    let path = cli.path("damaged.zip");
    let mut zip = zip::ZipWriter::new(File::create(&path).unwrap());
    for (name, bytes) in [
        ("first.txt", b"original-zip-first"),
        ("second.txt", b"unique-zip-content"),
    ] {
        zip.start_file(
            name,
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored),
        )
        .unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap();
    let mut zip = fs::read(&path).unwrap();
    let second = zip
        .windows(b"unique-zip-content".len())
        .position(|bytes| bytes == b"unique-zip-content")
        .unwrap();
    zip[second] ^= 1;
    fs::write(&path, zip).unwrap();
    fs::create_dir(cli.path("out")).unwrap();
    fs::write(cli.path("out/first.txt"), b"keep").unwrap();
    let failure = cli.run(["extract", "damaged.zip", "-C", "out", "-q"], 2);
    assert!(String::from_utf8_lossy(&failure.stderr).contains("integrity check"));
    cli.run(["test", "damaged.zip", "-q"], 2);
    assert_eq!(fs::read(cli.path("out/first.txt")).unwrap(), b"keep");
    assert_eq!(fs::read_dir(cli.path("out")).unwrap().count(), 1);
}

#[test]
fn extraction_handles_selection_hardlinks_limits_and_no_overwrite() {
    let cli = Cli::new();
    fs::create_dir(cli.path("tree")).unwrap();
    fs::write(cli.path("tree/a"), b"contents").unwrap();
    fs::hard_link(cli.path("tree/a"), cli.path("tree/b")).unwrap();
    cli.ok(["create", "tree.tar", "tree", "-q"]);
    cli.run(
        [
            "extract",
            "tree.tar",
            "--max-file-size",
            "1",
            "-C",
            "limited",
            "-q",
        ],
        4,
    );
    assert!(!cli.path("limited").exists());
    let selected = cli.run(
        [
            "extract",
            "tree.tar",
            "-m",
            "tree/b",
            "--strip-components",
            "1",
            "-C",
            "selected",
            "-q",
        ],
        0,
    );
    assert!(String::from_utf8_lossy(&selected.stderr).contains("target is not selected"));
    assert!(!cli.path("selected/b").exists());
    cli.ok([
        "extract",
        "tree.tar",
        "--strip-components",
        "1",
        "-C",
        "out",
        "-q",
    ]);
    assert_eq!(
        fs::metadata(cli.path("out/a")).unwrap().ino(),
        fs::metadata(cli.path("out/b")).unwrap().ino()
    );
    fs::create_dir(cli.path("preserve")).unwrap();
    fs::write(cli.path("preserve/a"), b"existing contents").unwrap();
    cli.ok([
        "extract",
        "tree.tar",
        "--strip-components",
        "1",
        "-C",
        "preserve",
        "--no-overwrite",
        "-q",
    ]);
    assert_eq!(
        fs::read(cli.path("preserve/a")).unwrap(),
        b"existing contents"
    );
}

#[test]
fn truncated_tar_stream_keeps_destination_absent() {
    let cli = Cli::new();
    fs::write(cli.path("payload"), b"contents").unwrap();
    for format in ["tar", "tar.gz"] {
        let archive = format!("example.{format}");
        cli.ok(["create", &archive, "payload", "-q"]);
        let mut contents = fs::read(cli.path(&archive)).unwrap();
        let trim = if format == "tar" {
            514
        } else {
            contents.len() - 5
        };
        contents.truncate(trim);
        fs::write(cli.path(&archive), contents).unwrap();
        cli.run(["test", &archive, "-q"], 2);
        cli.run(["extract", &archive, "-C", "out", "-q"], 2);
        assert!(!cli.path("out").exists());
    }
}

#[test]
fn sparse_tar_uses_logical_size_for_extraction_and_limits() {
    let cli = Cli::new();
    let mut writer = tar::Builder::new(File::create(cli.path("sparse.tar")).unwrap());
    writer
        .append_pax_extensions([
            ("GNU.sparse.realsize", &b"9999"[..]),
            ("GNU.sparse.map", &b"0,3,9996,3"[..]),
        ])
        .unwrap();
    let mut header = tar::Header::new_ustar();
    header.set_entry_type(tar::EntryType::Regular);
    header.set_mode(0o644);
    header.set_size(6);
    writer
        .append_data(&mut header, "sparse", &b"abcxyz"[..])
        .unwrap();
    writer.finish().unwrap();
    drop(writer);
    cli.ok(["test", "sparse.tar", "-q"]);
    cli.run(
        [
            "extract",
            "sparse.tar",
            "--max-file-size",
            "6",
            "-C",
            "limited",
            "-q",
        ],
        4,
    );
    assert!(!cli.path("limited").exists());
    cli.ok(["extract", "sparse.tar", "-C", "out", "-q"]);
    let data = fs::read(cli.path("out/sparse")).unwrap();
    assert_eq!(data.len(), 9999);
    assert_eq!(&data[..3], b"abc");
    assert!(data[3..9996].iter().all(|&byte| byte == 0));
    assert_eq!(&data[9996..], b"xyz");
}

#[test]
fn gzip_and_lzma_decode_each_member_and_check_later_truncation() {
    let cli = Cli::new();
    fs::write(cli.path("first"), b"alpha").unwrap();
    fs::write(cli.path("second"), b"beta").unwrap();
    for extension in ["gz", "lzma"] {
        let first = format!("first.{extension}");
        let second = format!("second.{extension}");
        let joined = format!("joined.{extension}");
        cli.ok(["create", &first, "first", "-q"]);
        cli.ok(["create", &second, "second", "-q"]);
        let mut data = fs::read(cli.path(&first)).unwrap();
        if extension == "gz" {
            data.extend([0; 512]);
        }
        let next = fs::read(cli.path(&second)).unwrap();
        data.extend_from_slice(&next);
        fs::write(cli.path(&joined), &data).unwrap();
        cli.ok(["test", &joined, "-q"]);
        let destination = format!("out-{extension}");
        cli.ok(["extract", &joined, "-C", &destination, "-q"]);
        assert_eq!(
            fs::read(cli.path(&format!("{destination}/joined"))).unwrap(),
            b"alphabeta"
        );

        data.truncate(data.len() - 4);
        fs::write(cli.path(&joined), &data).unwrap();
        cli.run(["test", &joined, "-q"], 2);
    }
}

#[test]
fn diagnostic_and_update_preferences_have_native_entry_points() {
    let cli = Cli::new();
    assert!(cli.ok(["--help"]).contains("usage: snug"));
    assert_eq!(
        cli.ok(["--version"]),
        concat!("snug ", env!("CARGO_PKG_VERSION"), "\n")
    );
    let doctor: Value = serde_json::from_str(&cli.ok(["doctor", "--json"])).unwrap();
    assert_eq!(doctor["ok"], true);
    assert_eq!(doctor["schema_version"], 2);
    let formats: Value = serde_json::from_str(&cli.ok(["formats", "--json"])).unwrap();
    assert_eq!(formats["schema_version"], 1);
    assert_eq!(formats["formats"].as_array().unwrap().len(), 23);
    assert!(
        cli.ok(["update", "--disable-checks"])
            .contains("checks disabled")
    );
    assert!(
        cli.ok(["update", "--enable-checks"])
            .contains("checks enabled")
    );
}
