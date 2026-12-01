# Snug native packaging

The root [installer](../../install.sh) is the managed installation bootstrap. It uses Bash, curl, jq, and a SHA-256 utility. The native build needs a compatible libarchive runtime. Install the library appropriate for the build on the target machine, such as Homebrew `libarchive` on macOS or the distribution libarchive package on Linux. [Archive codec build configuration](../archive-codecs/build.rs)

The installer selects the binary for the current OS and CPU, validates the GitHub release digest, and checks the staged CLI version and diagnostics offline. It installs the executable and ownership marker in `$SNUG_PREFIX/share/snug` and the launcher in `$SNUG_PREFIX/bin/snug`. `SNUG_PREFIX` defaults to `~/.local`. The launcher sets `SNUG_MANAGED_ROOT` for subsequent `snug update` calls. [Native updater layout](../updater/README.md)

Run the managed installer again to migrate an installation owned by the schema-1 installer. The new installation uses schema 2. A failed startup check restores the previous directory and launcher. The migration shares the lock with `snug update`. An interrupted replacement may retain recovery files and report their paths.

## Prepare a release asset

Build and validate on the target host. The release targets exercised by the existing Snug CI matrix are Apple Silicon macOS, x86-64 Linux, and ARM64 Linux. The installer and updater also recognize an x86-64 macOS asset when a release provides one. [Existing platform matrix](../../.github/workflows/tests.yml)

```sh
cargo build --locked --release -p snug
RELEASE_VERSION=$(target/release/snug --version | cut -d ' ' -f 2)
cargo run --locked --release -p snug-packaging -- \
  "$RELEASE_VERSION" target/release/snug dist
```

Use the application version for `RELEASE_VERSION`. The preparation command checks the executable type, version, offline diagnostics, and a ZIP create, list, test, and extract round trip. All CLI probes run with a `PATH` confined to a disposable directory. The verified raw asset is named `snug-VERSION-TARGET`, and the command prints its SHA-256 digest. Use the printed digest when reviewing the uploaded asset for the official `vVERSION` release.

## Verification

```sh
cargo test --locked --offline --manifest-path rust/packaging/Cargo.toml
bash rust/packaging/tests/installer.sh
```

The installer test compiles a small fixture executable and uses mocked downloads and disposable prefixes. It covers initial installation, replacement of an existing install, schema-1 migration, rollback of the app and launcher, size and digest validation, redirect restrictions, and the shared lock. The release preparation test checks the staged probe workflow with the fixture executable. Run release preparation with the full application binary for end-to-end archive verification.
