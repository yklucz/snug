use std::env;
use std::path::Path;

fn main() {
    println!("cargo:rerun-if-env-changed=LIBARCHIVE_LIB_DIR");
    if let Some(path) = env::var_os("LIBARCHIVE_LIB_DIR") {
        println!(
            "cargo:rustc-link-search=native={}",
            Path::new(&path).display()
        );
    } else if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        // The system framework remains a fallback if Homebrew is unavailable.
        for path in [
            "/opt/homebrew/opt/libarchive/lib",
            "/usr/local/opt/libarchive/lib",
        ] {
            if Path::new(path).join("libarchive.dylib").is_file() {
                println!("cargo:rustc-link-search=native={path}");
                break;
            }
        }
    }
    println!("cargo:rustc-link-lib=archive");
}
