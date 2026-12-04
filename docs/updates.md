# Updates

[← Back to README](../README.md)

## Check or install

```sh
snug update --check
snug update
```

`--check` compares the running version with GitHub's latest stable release. `snug update` replaces the binary only in a managed installation created by the native installer. An external installation uses its original update method, such as rebuilding with Cargo.

When migrating an installation from the older Python release, run the native bootstrap once a suitable native asset is available. [Installation](installation.md)

## Automatic checks

Background discovery can run once per 24 hours and does not block archive commands. Completed checks can show a notice on terminal stderr after a successful create, extract, or terminal-menu session. Automatic checks only discover releases.

```sh
snug update --disable-checks
snug update --enable-checks
```

These commands save the preference locally. Set `SNUG_NO_UPDATE_CHECK=1` for a single offline invocation. Explicit checks remain available with automatic checks disabled.

State is stored outside the repository.

| Platform | State file |
|---|---|
| macOS | `~/Library/Application Support/Snug/update.json` |
| Linux | `$XDG_STATE_HOME/snug/update.json` or `~/.local/state/snug/update.json` |

Release discovery requests GitHub release metadata over HTTPS. The request includes a static updater user agent. Archive paths, contents, and local usage stay on the machine. [GitHub Releases API endpoint](https://api.github.com/repos/yklucz/snug/releases/latest)

## Release assets

A release needs one uploaded raw executable named `snug-VERSION-TARGET` per supported platform, attached to the official `vVERSION` release. The asset must have a matching official URL, GitHub SHA-256 digest, and a size within the 16 MiB limit. Native builds require compatible system libraries. [Release preparation](development.md#release-validation)

## Replacement and recovery

The updater takes the shared installation lock, downloads into a disposable location, and checks the size, digest, executable header, CLI version, and offline diagnostics. It atomically replaces the executable, repeats the validation, and then discards its saved copy. The existing ownership marker and other installed files stay in place.

Failures after publication trigger rollback. If rollback fails, the updater reports the backup path. Preserve that backup until the installation is recovered. Power loss or forced termination can leave a lock or staging files behind. Confirm that no update is running before moving a stale installer or updater lock.
