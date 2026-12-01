# Snug

A Rust archive manager for macOS and Linux with a command line and an interactive terminal menu.

Windows development is maintained separately on the [`windows` branch](https://github.com/yklucz/snug/tree/windows).

## Supported platforms

Supported: macOS on Apple Silicon and Linux. Intel Macs may work but are not tested.

Platform priority is macOS on Apple Silicon, then Linux.

## Install

```sh
cargo install --path rust/app --locked
```

Build from the repository root with stable Rust and a system libarchive development package. Managed installation is available when a release supplies a native binary for your platform. [Installation](docs/installation.md)

## Usage

```bash
snug
snug create backup.zip folder/
snug create backup.7z folder/
snug extract archive.rar -C output/
snug list backup.7z
snug info backup.7z
snug test backup.7z
snug doctor
snug formats
snug update --check
snug update
```

Run `snug` to open the terminal menu and file picker. Archive commands require their full names; paths are never interpreted as implicit commands.

Regular-file extraction stages each payload before atomic publication where supported. Optional [extraction limits](docs/usage.md#extraction-limits) bound selected entry counts and decoded sizes. Use `test` to verify payloads and `doctor` for offline installation diagnostics.

## Supported formats

Creates ZIP, TAR variants, standalone compression streams, 7z, CPIO, and AR. Extracts these and additional formats including RAR, ZIPX, CAB, ISO, XAR, LHA/LZH, WARC, RPM, and DEB when the required backend is installed.

See [Supported formats](docs/supported-formats.md) for creation support, backend requirements, and limitations.

## Documentation

- [Installation](docs/installation.md)
- [Usage](docs/usage.md)
- [Supported formats](docs/supported-formats.md)
- [Architecture](docs/architecture.md)
- [Security](docs/security.md)
- [Development](docs/development.md)
- [Runtime](docs/runtime.md)
- [Updates](docs/updates.md)
- [Troubleshooting](docs/troubleshooting.md)

For contributions, see [CONTRIBUTING.md](CONTRIBUTING.md). For vulnerability reports, see [SECURITY.md](SECURITY.md).

## License

See [LICENSE](LICENSE).
