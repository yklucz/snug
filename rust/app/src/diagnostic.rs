use std::fs;
use std::io::{self, Write};
use std::path::Path;

use serde_json::{Value, json};
use snug_archive_codecs::Format;

use crate::archive::{is_stream, is_tar};
use crate::cli::VERSION;
use crate::create;
use crate::error::terminal_text;

pub const FORMATS: [Format; 23] = [
    Format::Zip,
    Format::Zipx,
    Format::Tar,
    Format::TarGz,
    Format::TarBz2,
    Format::TarXz,
    Format::SevenZip,
    Format::Rar,
    Format::Rar5,
    Format::Gzip,
    Format::Bzip2,
    Format::Xz,
    Format::Lzma,
    Format::Cab,
    Format::Iso,
    Format::Cpio,
    Format::Ar,
    Format::Xar,
    Format::Lha,
    Format::Lzh,
    Format::Warc,
    Format::Rpm,
    Format::Deb,
];

const NOTE: &str = "Capabilities describe installed backends and registered readers; individual codecs, encryption, and archive variants can still be unsupported.";

fn readers(format: Format) -> Vec<&'static str> {
    let mut names = Vec::new();
    if is_tar(format) || matches!(format, Format::Zip | Format::Zipx) {
        names.push("native");
    }
    if is_stream(format) {
        names.push("native-stream");
    }
    if format == Format::SevenZip {
        names.push("sevenz-rust2");
    }
    if !is_tar(format)
        && !is_stream(format)
        && format != Format::SevenZip
        && snug_archive_codecs::can_read(format)
    {
        names.push("libarchive");
    }
    names
}

fn writers(format: Format) -> Vec<&'static str> {
    if !create::can_write(format) {
        return Vec::new();
    }
    vec![match format {
        Format::Zip => "native",
        format if is_tar(format) => "native",
        format if is_stream(format) => "native-stream",
        Format::SevenZip => "sevenz-rust2",
        _ => "libarchive",
    }]
}

pub fn writable_formats() -> Vec<String> {
    FORMATS
        .into_iter()
        .filter(|&format| create::can_write(format))
        .map(|format| format.to_string())
        .collect()
}

pub fn run(command: &str, structured: bool, output: &mut dyn Write) -> io::Result<u8> {
    if command == "formats" {
        formats(structured, output)?;
        return Ok(0);
    }
    doctor(structured, output)
}

fn formats(structured: bool, output: &mut dyn Write) -> io::Result<()> {
    let mut rows = Vec::new();
    if !structured {
        writeln!(
            output,
            "{:<9} {:<5} {:<5} Backend / status",
            "Format", "Read", "Write"
        )?;
    }
    for format in FORMATS {
        let readers = readers(format);
        let writers = writers(format);
        let read = !readers.is_empty();
        let write = !writers.is_empty();
        let status = match (read, write) {
            (true, true) => "read/write",
            (true, false) => "read only",
            (false, true) => "write only",
            (false, false) => "unavailable",
        };
        let details = if matches!(format, Format::Rar | Format::Rar5) {
            vec!["encrypted RAR is unsupported"]
        } else if format == Format::Zipx {
            vec!["ZIPX codecs depend on the installed libarchive"]
        } else {
            Vec::new()
        };
        if structured {
            rows.push(json!({"format":format.as_str(),"read":read,"write":write,"read_backends":readers,"write_backends":writers,"status":status,"details":details}));
        } else {
            let mut backends = readers;
            for writer in writers {
                if !backends.contains(&writer) {
                    backends.push(writer);
                }
            }
            let mut info = if backends.is_empty() {
                status.into()
            } else {
                backends.join(", ")
            };
            if !details.is_empty() {
                info.push_str("; ");
                info.push_str(&details.join("; "));
            }
            writeln!(
                output,
                "{:<9} {:<5} {:<5} {info}",
                format.as_str(),
                yes_no(read),
                yes_no(write)
            )?;
        }
    }
    if structured {
        writeln!(
            output,
            "{}",
            json!({"schema_version":1,"formats":rows,"note":NOTE})
        )
    } else {
        writeln!(output, "{NOTE}")
    }
}

fn yes_no(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

fn marker(root: &Path) -> &'static str {
    let path = root.join(".snug-install.json");
    let metadata = match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return "missing",
        Ok(metadata) if metadata.is_file() && metadata.len() <= 16 * 1024 => metadata,
        _ => return "invalid",
    };
    if metadata.len() == 0 {
        return "invalid";
    }
    match fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
    {
        Some(value)
            if value["schema"] == 2 && value["kind"] == "homebrew" && value["branch"] == "main" =>
        {
            "ok"
        }
        _ => "invalid",
    }
}

fn doctor(structured: bool, output: &mut dyn Write) -> io::Result<u8> {
    let root = std::env::var_os("SNUG_MANAGED_ROOT").map(std::path::PathBuf::from);
    let marker = root.as_deref().map_or("missing", marker);
    let managed = root.is_some() && marker == "ok";
    let ownership = if managed { "managed" } else { "external" };
    let version = snug_archive_codecs::libarchive_version();
    let ok = !version.is_empty() && (root.is_none() || managed);
    let system = if cfg!(target_os = "macos") {
        "Darwin"
    } else {
        "Linux"
    };
    let machine = if cfg!(target_os = "macos") && cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        std::env::consts::ARCH
    };
    if structured {
        let backends: Vec<_> = ["native", "native-stream", "sevenz-rust2", "libarchive"].into_iter().map(|name| {
            let read_formats = FORMATS.iter().filter(|&&format| readers(format).contains(&name)).map(|format| format.as_str()).collect::<Vec<_>>();
            let write_formats = FORMATS.iter().filter(|&&format| writers(format).contains(&name)).map(|format| format.as_str()).collect::<Vec<_>>();
            let available = !read_formats.is_empty() || !write_formats.is_empty();
            let mut row = json!({"available":available,"name":name,"status":if available {"ok"} else {"unavailable"},"required":true,"read_formats":read_formats,"write_formats":write_formats});
            if name == "libarchive" { row["native_version_string"] = json!(version); }
            if name == "sevenz-rust2" { row["aes"] = json!(true); }
            row
        }).collect();
        let report = json!({
            "schema_version":2,"ok":ok,"snug_version":VERSION,
            "platform":{"system":system,"architecture":machine},"backends":backends,
            "runtime":{"managed":managed,"kind":if managed {"homebrew"} else {"standalone"}},
            "updater":{"ownership":ownership,"marker":{"status":marker},
                "reason":if managed {"installer-owned main installation"} else {"update using the original installation method"}},
        });
        writeln!(output, "{report}")?;
    } else {
        writeln!(output, "Snug {VERSION}  Rust")?;
        writeln!(output, "Platform: {system} {machine}")?;
        writeln!(
            output,
            "Native archive support: {}",
            terminal_text(&version)
        )?;
        writeln!(output, "Updater installation: {ownership}")?;
        writeln!(
            output,
            "{}",
            if ok {
                "Required components are healthy."
            } else {
                "Required components need attention."
            }
        )?;
    }
    Ok(if ok { 0 } else { 2 })
}
