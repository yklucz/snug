# Development

[← Back to README](../README.md)

The repository root is a Cargo workspace. Install stable Rust with rustfmt and Clippy, plus the appropriate [libarchive development package](installation.md).

```sh
cargo build --locked
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
```

Once dependency downloads are cached, add `--offline` to Cargo commands that resolve dependencies. The tests create disposable archives and installation directories. The archive fixtures include a size and checksum manifest and upstream provenance. The terminal tests use POSIX pseudoterminals. [Archive fixtures](../tests/fixtures/README.md)

## CLI behavior replay

The 25 cases in `rust/app-cases` capture exit statuses, output, and extraction files from the former CLI. With Rust Anything installed, run the current Rust binary against those cases.

```sh
cargo build --locked
rust-anything app replay . --build target/debug/snug
```

The replay checks existing CLI behavior. The Rust workspace tests also cover errors, archive integrity, archive formats, the terminal menu, and update behavior.

## Release validation

Run `bash rust/packaging/tests/installer.sh` to test the bootstrap against a mocked release. Build and verify each release asset on its target platform. The CI matrix exercises macOS and both x86-64 and ARM64 Linux. [CI workflow](../.github/workflows/tests.yml)

```sh
cargo build --locked --release -p snug
version=$(target/release/snug --version | cut -d ' ' -f 2)
cargo run --locked --release -p snug-packaging -- "$version" target/release/snug dist
```

The prep command checks the native executable header, version, offline diagnostics, and a ZIP round trip. It publishes the validated asset to the supplied local directory and prints its SHA-256 digest. See [Updates](updates.md) for the official release asset naming and metadata requirements.
