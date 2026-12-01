# Runtime

[← Back to README](../README.md)

Snug is a native executable. The archive codecs link to libarchive at build time, and the executable needs a compatible copy of that library at runtime. See [Installation](installation.md) for dependency packages.

Run `snug doctor` to check the executable, linked libarchive version, and managed installation marker without contacting the network. Run `snug formats` to see the format readers and writers registered in the current build.

## Installation layout

| Location under `SNUG_PREFIX` | Purpose |
|---|---|
| `bin/snug` | Managed launcher and its installation-directory setting |
| `share/snug/snug` | Native executable |
| `share/snug/.snug-install.json` | Installer ownership marker |
| `share/.snug.update-lock` | Shared installer and updater lock while an operation is active |

Cargo source installs use Cargo's binary directory and can be rebuilt with the same `cargo install` command.

## Offline operation

Archive commands and diagnostics use local files and the installed archive libraries. Set `SNUG_NO_UPDATE_CHECK=1` or run `snug update --disable-checks` to disable background release discovery. A managed reinstall or explicit release check requires network access. [Update state and behavior](updates.md)
