use std::path::Path;
use std::process::ExitCode;
use std::{fs, io};

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args == ["--version"] {
        println!("snug 1.2.3");
        return ExitCode::SUCCESS;
    }
    if args == ["doctor", "--json"] {
        let root = std::env::var_os("SNUG_MANAGED_ROOT").unwrap_or_default();
        let root = Path::new(&root);
        let sandboxed = std::env::var("SNUG_NO_UPDATE_CHECK").as_deref() == Ok("1");
        let managed = root.join(".snug-install.json").is_file();
        let fail_install =
            std::env::var_os("FAIL_INSTALLED_PROBE").is_some() && root.ends_with("share/snug");
        println!("{{\"ok\":{}}}", sandboxed && managed && !fail_install);
        return ExitCode::SUCCESS;
    }
    if archive_command(&args).is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn archive_command(args: &[String]) -> io::Result<()> {
    // The installer test uses a native executable with scripted results.
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["create", "smoke.zip", "payload.txt", "-q"] => {
            let mut bytes = b"PK\x03\x04".to_vec();
            bytes.extend(fs::read("payload.txt")?);
            fs::write("smoke.zip", bytes)
        }
        ["list", "smoke.zip"] => {
            println!("payload.txt");
            Ok(())
        }
        ["test", "smoke.zip", "-q"] => fs::metadata("smoke.zip").map(|_| ()),
        ["extract", "smoke.zip", "-C", "restored", "-q"] => {
            fs::create_dir("restored")?;
            let bytes = fs::read("smoke.zip")?;
            let body = if std::env::var_os("BROKEN_ROUND_TRIP").is_some() {
                &b"unexpected"[..]
            } else {
                &bytes[4..]
            };
            fs::write("restored/payload.txt", body)
        }
        _ => Err(io::Error::other("unsupported fixture command")),
    }
}
