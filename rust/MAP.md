# Snug Rust migration

The workspace now builds Snug's CLI, terminal menu, archive engine, and updater in Rust. Extended formats still use native libarchive. See [decisions](DECISIONS.md) and the [development guide](../docs/development.md).

| Unit | Evidence |
|---|---|
| CLI and packaging | 25 recorded Rust Anything cases matched the original output and filesystem results with zero fallback. The release preparation command verified a native ZIP round trip on Apple Silicon. |
| Archive engine | Rust tests cover all 12 writable formats, independent read fixtures, encrypted 7z, archive integrity, selected extraction, and staged file publication. |
| Terminal interface | POSIX pseudoterminal tests cover the picker, archive and extraction reviews, and cleanup. A local run of the release executable verified real archive listing, hidden password entry, and prompt interruption. |
| Managed installation and updater | Disposable installations exercised binary verification, replacement, and rollback. The installer needs a compatible native asset in an official stable release. |
| Python removal | The old Python sources, unit tests, runtime provisioning, and binding scaffolds were retired after replay and native verification. |

The earlier ZIP timestamp bridge passed its Rust Anything unit gate and 214 differential cases. Timestamp conversion now runs inside the native ZIP reader. The whole application links its Rust crates directly. Rust Anything's automatic lift requires a unit attached with its wire command, so this cutover used the verified native entry point and application replay.

Linux x86-64 and ARM64 are included in CI. Local executable, release and installation checks ran on Apple Silicon. The native updater preserves the existing per-user check state, while the first native managed install requires the updated bootstrap. `doctor --json` uses schema 2 for native diagnostics.
