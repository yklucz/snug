# Architecture

[← Back to README](../README.md)

The Cargo workspace builds the `snug` executable and contains the archive codec, terminal menu, updater, and release preparation crates.

| Path | Responsibility |
|---|---|
| [`rust/app`](../rust/app) | CLI parsing, archive detection, ZIP/TAR and stream operations, extraction policy, and diagnostics |
| [`rust/archive-codecs`](../rust/archive-codecs) | Bounded libarchive FFI and 7z reading and writing |
| [`rust/tui`](../rust/tui) | Terminal menus, file pickers, prompts, progress, and terminal cleanup |
| [`rust/updater`](../rust/updater) | Release metadata, local state, download verification, and binary replacement |
| [`rust/packaging`](../rust/packaging) | Native release validation and installer tests |

## Archive operations

Both user interfaces enter the same command service. An archive operation starts with format detection and inspection. ZIP uses central-directory order, including duplicate names, for listing and validation. TAR uses Rust streaming readers and libarchive for global PAX and sparse records that need it. The 7z writer preserves solid archives and can encrypt both headers and payloads. Extended libarchive readers stream entries and bytes into Snug's own output policy.

Creation collects sources, prepares the archive in a sibling temporary file, then publishes it after the writer closes. Extraction validates member paths, collisions, and declared limits before creating output. It stages regular files until decoding and archive closure succeed, then publishes each file. Hardlinks follow regular files and directory metadata is restored last.

Archive limits, containment, and publication checks are shared across decoders and apply to the CLI and terminal menu. [Security model](security.md)

## Runtime and updates

Managed installation starts with `install.sh`. The launcher identifies the installer-owned directory to the Rust updater. Release preparation, the installer, and the updater verify executable type, version, and offline diagnostics. The updater shares the installer lock and retains the previous binary through final validation. [Updates](updates.md)
