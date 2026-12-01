# Troubleshooting

[← Back to README](../README.md)

## Command or library unavailable

Use `command -v snug` to see the executable on `PATH`. For a Cargo install, add `~/.cargo/bin`. For a managed install, add the directory printed by the installer, which defaults to `~/.local/bin`.

If the executable fails to load libarchive, install a compatible library through your platform package manager. Rebuild source installations after changing the libarchive build. The managed release binary needs a compatible system and library version. [Installation](installation.md)

## Archive format or password failure

Use `snug formats` for the current build's readers and writers. Corrupt, truncated, encrypted RAR, and unsupported codec variants can still fail even if the container is listed. Run `snug test ARCHIVE` to verify available payloads. [Supported formats](supported-formats.md)

For a password-protected archive, use `--password` in a terminal or `--password-file FILE`. The file should contain a single UTF-8 password line. Password protection is available when creating 7z archives.

## Destination and extraction limits

Use a writable directory for `-C`. If a directory or link conflicts with an archive entry, select a fresh destination or use `--no-overwrite` to keep existing files. A nonzero extraction limit error includes the applicable setting and advice to extract fewer members or adjust that limit.

An unsafe archive error means Snug rejected a member path, collision, or link. The exit status is 3. Use `snug list ARCHIVE` to inspect its member names. [Security model](security.md)

## Installation and update failures

Run `snug doctor` to check the runtime and installation marker. A source checkout or Cargo install is updated through its original installation method. The managed installer and updater need an official native release asset for the running platform.

If a managed update reports a saved copy, preserve it while recovering the installation. See [Updates](updates.md) for lock, rollback, and offline behavior.
