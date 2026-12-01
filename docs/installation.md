# Installation

[← Back to README](../README.md)

Snug runs on Apple Silicon Macs and on Linux. Windows development is maintained on the [Windows branch](https://github.com/yklucz/snug/tree/windows). This checkout builds a native binary and uses your system's libarchive for extended archive formats.

## Build from source

Install stable Rust and the system libarchive development package.

### macOS

```sh
brew install libarchive
```

### Linux

On Debian or Ubuntu:

```sh
sudo apt-get install libarchive-dev
```

On Fedora, install `libarchive-devel`. On Arch Linux, install `libarchive`. If you use a custom build of libarchive, set `LIBARCHIVE_LIB_DIR` to its library directory before building.

From the repository root:

```sh
cargo install --path rust/app --locked
snug doctor
snug formats
```

Cargo normally installs to `~/.cargo/bin`. To try Snug without installing it, run `cargo run --locked -- --help` or `cargo run --locked` to open the terminal menu.

## Managed installation

The bootstrap needs Bash, curl, jq, a SHA-256 utility, and a compatible libarchive runtime. It requires a published stable release with a native binary for the current platform. You can run the installer from this checkout after those assets are available.

```sh
bash install.sh
```

Leave `SNUG_PREFIX` unset to install under `~/.local`. The installer places the launcher in `$SNUG_PREFIX/bin` and the binary in `$SNUG_PREFIX/share/snug`. Add the launcher directory to `PATH`, using the path printed by the installer. The launcher identifies the installation to `snug update`.

Choose a prefix outside a Git checkout to use managed updates. To migrate an installation managed by the older Python installer, rerun the bootstrap from the Rust release. The installer checks the new binary before and after replacement and restores the previous installation if validation fails. See [Updates](updates.md) and [Troubleshooting](troubleshooting.md).
