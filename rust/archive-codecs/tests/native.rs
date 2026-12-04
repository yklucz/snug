use snug_archive_codecs::{
    CodecError, Entry, EntryKind, ErrorKind, Format, ReadMode, Writer, can_read, can_write,
    inspect, visit,
};
use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Cursor, Read};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("snug-native-codecs-{}-{n}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
}

fn file_payloads(path: &Path, mode: ReadMode) -> Result<HashMap<OsString, Vec<u8>>, CodecError> {
    let mut payloads = HashMap::new();
    visit(
        path,
        None,
        mode,
        |entry, payload| -> Result<(), CodecError> {
            if entry.kind == EntryKind::File {
                let mut bytes = Vec::new();
                payload.read_to_end(&mut bytes)?;
                if let Some(size) = entry.size {
                    assert_eq!(bytes.len() as u64, size, "{}", entry.name.to_string_lossy());
                }
                payloads.insert(entry.name.clone(), bytes);
            }
            Ok(())
        },
    )?;
    Ok(payloads)
}

#[test]
fn independent_fixtures_decode_through_the_streaming_visitor() -> Result<(), CodecError> {
    for (name, format, known_file, expected) in [
        (
            "test_read_format_rar.rar",
            Format::Rar,
            "test.txt",
            &b"test text document\r\n"[..],
        ),
        ("test_read_format_cab_1.cab", Format::Cab, "empty", &b""[..]),
        (
            "test_read_format_iso_2.iso",
            Format::Iso,
            "A/B",
            &b"hello\n"[..],
        ),
        (
            "test_read_format_cpio_svr4_gzip_rpm.rpm",
            Format::Rpm,
            "./etc/file1",
            &b"hello\n"[..],
        ),
        (
            "sample.xar",
            Format::Xar,
            "nested/hello.txt",
            &b"XAR round trip\n"[..],
        ),
        (
            "test_read_format_warc.warc",
            Format::Warc,
            "sometest.txt",
            &b"This is a sample text file for libarchive's WARC reader/writer.\n\n"[..],
        ),
    ] {
        assert!(can_read(format), "{format}");
        let path = fixture(name);
        assert_eq!(
            inspect(&path, None, ReadMode::Container)?.format,
            Some(format),
            "{name}"
        );
        let payloads = file_payloads(&path, ReadMode::Container)?;
        assert_eq!(
            payloads.get(&OsString::from(known_file)).map(Vec::as_slice),
            Some(expected),
            "{name}"
        );
    }
    for (name, format) in [
        ("test_read_format_rar5_compressed.rar", Format::Rar5),
        ("test_read_format_zip_ppmd8.zipx", Format::Zipx),
        ("test_read_format_lha_header0.lzh", Format::Lha),
    ] {
        assert!(can_read(format), "{format}");
        let path = fixture(name);
        assert_eq!(
            inspect(&path, None, ReadMode::Container)?.format,
            Some(format),
            "{name}"
        );
        assert!(
            !file_payloads(&path, ReadMode::Container)?.is_empty(),
            "{name}"
        );
    }
    Ok(())
}

fn regular(name: &str, size: u64) -> Entry {
    Entry {
        name: name.into(),
        size: Some(size),
        compressed_size: None,
        kind: EntryKind::File,
        link_target: None,
        mode: Some(0o644),
        mtime: Some(1_700_000_001.0),
    }
}

#[test]
fn cpio_and_ar_write_only_to_the_provided_stage() -> Result<(), CodecError> {
    let scratch = Scratch::new();
    for format in [Format::Cpio, Format::Ar] {
        assert!(can_write(format));
        let path = scratch.join(format.as_str());
        let mut writer = Writer::new(File::create(&path)?, format, None, None)?;
        writer.append(&regular("file.txt", 5), &mut Cursor::new(b"hello"))?;
        if format == Format::Cpio {
            let mut link = regular("alias", 0);
            link.kind = EntryKind::Symlink;
            link.link_target = Some("file.txt".into());
            writer.append(&link, &mut io::empty())?;
        }
        writer.finish()?.sync_all()?;
        let inspection = inspect(&path, None, ReadMode::Container)?;
        assert_eq!(inspection.format, Some(format));
        assert_eq!(
            inspection.entries[0].mode.map(|mode| mode & 0o777),
            Some(0o644)
        );
        assert_eq!(inspection.entries[0].mtime, Some(1_700_000_001.0));
        assert_eq!(
            file_payloads(&path, ReadMode::Container)?[&OsString::from("file.txt")],
            b"hello"
        );
        if format == Format::Cpio {
            let link = &inspection.entries[1];
            assert_eq!(link.kind, EntryKind::Symlink);
            assert_eq!(link.link_target, Some("file.txt".into()));
        }
    }
    Ok(())
}

#[test]
fn raw_read_mode_keeps_the_caller_in_charge_of_the_name() -> Result<(), CodecError> {
    let scratch = Scratch::new();
    let path = scratch.join("sample.gz");
    let mut writer = Writer::new(File::create(&path)?, Format::Gzip, None, None)?;
    writer.append(&regular("ignored.txt", 5), &mut Cursor::new(b"hello"))?;
    writer.finish()?.sync_all()?;
    let mode = ReadMode::Stream(Format::Gzip);
    let inspection = inspect(&path, None, mode)?;
    assert_eq!(inspection.format, Some(Format::Gzip));
    assert_eq!(inspection.entries[0].size, None);
    assert_eq!(
        file_payloads(&path, mode)?[&OsString::from("data")],
        b"hello"
    );
    Ok(())
}

#[test]
fn thin_ar_and_truncated_rar5_are_rejected_before_visiting() -> Result<(), CodecError> {
    let scratch = Scratch::new();
    for (name, data, kind) in [
        ("thin.ar", &b"!<thin>\n"[..], ErrorKind::Unsupported),
        (
            "short.rar",
            &b"Rar!\x1a\x07\x01\x00"[..],
            ErrorKind::InvalidData,
        ),
    ] {
        let path = scratch.join(name);
        fs::write(&path, data)?;
        let result = visit::<CodecError>(&path, None, ReadMode::Container, |_, _| {
            panic!("invalid archive produced an entry")
        });
        assert_eq!(result.unwrap_err().kind(), kind);
    }
    Ok(())
}

#[test]
fn independent_7z_fixture_streams_through_the_rust_reader() -> Result<(), CodecError> {
    let path = fixture("test_read_format_7zip_lzma1_2.7z");
    let inspection = inspect(&path, None, ReadMode::Container)?;
    assert_eq!(inspection.format, Some(Format::SevenZip));
    assert_eq!(inspection.encrypted, Some(false));
    let payloads = file_payloads(&path, ReadMode::Container)?;
    assert!(!payloads.is_empty());
    assert!(payloads.values().any(|payload| !payload.is_empty()));
    Ok(())
}

#[test]
fn encrypted_7z_streams_file_and_link_payloads_with_an_encrypted_header() -> Result<(), CodecError>
{
    let scratch = Scratch::new();
    let path = scratch.join("protected.7z");
    let password = "test-only-archive-protection";
    let mut writer = Writer::new(
        File::create(&path)?,
        Format::SevenZip,
        Some(password),
        Some(0),
    )?;
    let mut directory = regular("folder", 0);
    directory.kind = EntryKind::Directory;
    writer.append(&directory, &mut io::empty())?;
    writer.append(&regular("folder/file.txt", 5), &mut Cursor::new(b"hello"))?;
    let mut link = regular("folder/alias", 0);
    link.kind = EntryKind::Symlink;
    link.link_target = Some("file.txt".into());
    writer.append(&link, &mut io::empty())?;
    writer.finish()?.sync_all()?;

    assert_eq!(
        inspect(&path, None, ReadMode::Container)
            .unwrap_err()
            .kind(),
        ErrorKind::PasswordRequired
    );
    let bad_password = inspect(&path, Some("invalid"), ReadMode::Container).unwrap_err();
    assert_eq!(bad_password.kind(), ErrorKind::IncorrectPassword);
    assert!(!bad_password.to_string().contains("invalid"));

    let info = inspect(&path, Some(password), ReadMode::Container)?;
    assert_eq!(info.encrypted, Some(true));
    assert_eq!(info.entries[0].kind, EntryKind::Directory);
    assert_eq!(info.entries[1].mtime, Some(1_700_000_001.0));
    assert_eq!(info.entries[2].kind, EntryKind::Symlink);
    let mut payloads = HashMap::new();
    let mut visited_names = Vec::new();
    visit(
        &path,
        Some(password),
        ReadMode::Container,
        |entry, bytes| -> Result<(), CodecError> {
            visited_names.push(entry.name.clone());
            let mut data = Vec::new();
            bytes.read_to_end(&mut data)?;
            payloads.insert(entry.name.clone(), data);
            Ok(())
        },
    )?;
    assert_eq!(
        visited_names,
        info.entries
            .into_iter()
            .map(|entry| entry.name)
            .collect::<Vec<_>>()
    );
    assert_eq!(payloads[&OsString::from("folder/file.txt")], b"hello");
    assert_eq!(payloads[&OsString::from("folder/alias")], b"file.txt");
    Ok(())
}

#[test]
fn solid_7z_preserves_order_and_opens_one_payload_at_a_time() -> Result<(), CodecError> {
    struct LazyInput {
        active_count: Rc<Cell<usize>>,
        opened: bool,
        payload: Cursor<&'static [u8]>,
    }

    impl Read for LazyInput {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            if !self.opened {
                assert_eq!(self.active_count.replace(1), 0);
                self.opened = true;
            }
            self.payload.read(buffer)
        }
    }

    impl Drop for LazyInput {
        fn drop(&mut self) {
            if self.opened {
                assert_eq!(self.active_count.replace(0), 1);
            }
        }
    }

    let scratch = Scratch::new();
    let path = scratch.join("solid.7z");
    let mut writer = Writer::new(File::create(&path)?, Format::SevenZip, None, Some(0))?;
    let active_count = Rc::new(Cell::new(0));
    let archive_order = [
        ("folder", None),
        ("folder/first", Some(&b"first"[..])),
        ("folder/empty-directory", None),
        ("folder/second", Some(&b"second"[..])),
        ("folder/last-directory", None),
    ];
    writer.append_solid_7z(archive_order.iter().map(|&(name, payload)| {
        let mut entry = regular(name, payload.unwrap_or_default().len() as u64);
        let reader: Box<dyn Read> = match payload {
            Some(payload) => Box::new(LazyInput {
                active_count: active_count.clone(),
                opened: false,
                payload: Cursor::new(payload),
            }),
            None => {
                entry.kind = EntryKind::Directory;
                Box::new(io::empty())
            }
        };
        (entry, reader)
    }))?;
    assert_eq!(active_count.get(), 0);
    writer.finish()?.sync_all()?;

    let info = inspect(&path, None, ReadMode::Container)?;
    assert_eq!(info.entries.len(), archive_order.len());
    let mut next = 0;
    visit(
        &path,
        None,
        ReadMode::Container,
        |entry, reader| -> Result<(), CodecError> {
            let (name, expected) = archive_order[next];
            assert_eq!(entry.name, name);
            assert_eq!(*entry, info.entries[next]);
            next += 1;
            let mut payload = Vec::new();
            reader.read_to_end(&mut payload)?;
            assert_eq!(payload, expected.unwrap_or_default());
            if expected.is_some() {
                assert_eq!(entry.compressed_size, None);
            }
            Ok(())
        },
    )?;
    assert_eq!(next, archive_order.len());
    Ok(())
}

#[test]
fn failed_entry_prevents_finishing_the_stage() -> Result<(), CodecError> {
    let scratch = Scratch::new();
    for format in [Format::Cpio, Format::SevenZip] {
        let file = File::create(scratch.join(format.as_str()))?;
        let mut writer = Writer::new(file, format, None, Some(0))?;
        assert!(
            writer
                .append(&regular("short.txt", 10), &mut Cursor::new(b"hello"))
                .is_err()
        );
        assert!(writer.finish().is_err());
    }
    Ok(())
}

#[test]
fn encrypted_7z_writer_preserves_io_failures_without_leaking_a_password() -> Result<(), CodecError>
{
    struct FailingInput;

    const PASSWORD: &str = "test-only-archive-protection";

    impl Read for FailingInput {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other(PASSWORD))
        }
    }

    let scratch = Scratch::new();
    let stage = File::create(scratch.join("encrypted.7z"))?;
    let mut writer = Writer::new(stage, Format::SevenZip, Some(PASSWORD), Some(0))?;
    let error = writer
        .append(&regular("unreadable.txt", 1), &mut FailingInput)
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Io);
    assert!(!error.to_string().contains(PASSWORD));
    assert!(writer.finish().is_err());
    Ok(())
}

#[test]
fn writer_and_visitor_handle_payloads_larger_than_a_single_buffer() -> Result<(), CodecError> {
    struct ChunkedInput(usize);

    impl Read for ChunkedInput {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            assert!(buffer.len() <= 64 * 1024);
            let count = self.0.min(buffer.len()).min(281);
            buffer[..count].fill(b'x');
            self.0 -= count;
            Ok(count)
        }
    }

    const PAYLOAD: usize = 384 * 1024 + 7;
    let scratch = Scratch::new();
    for format in [Format::Cpio, Format::SevenZip] {
        let path = scratch.join(format.as_str());
        let mut writer = Writer::new(File::create(&path)?, format, None, Some(0))?;
        writer.append(
            &regular("large.txt", PAYLOAD as u64),
            &mut ChunkedInput(PAYLOAD),
        )?;
        writer.finish()?.sync_all()?;

        let mut visited = 0;
        visit(
            &path,
            None,
            ReadMode::Container,
            |entry, stream| -> Result<(), CodecError> {
                assert_eq!(entry.name, "large.txt");
                let mut buffer = [0; 843];
                loop {
                    let count = stream.read(&mut buffer)?;
                    if count == 0 {
                        break;
                    }
                    assert!(buffer[..count].iter().all(|&byte| byte == b'x'));
                    visited += count;
                }
                Ok(())
            },
        )?;
        assert_eq!(visited, PAYLOAD);
    }
    Ok(())
}
