# Snug Rust updater

`snug_updater::run` handles explicit checks, preferences, and managed installation. It returns the CLI text without the final newline. Use `UpdateError::exit_code()` for failures. `start_automatic_check` returns a handle whose `take_notice` method polls once without blocking. Keep terminal and quiet-mode decisions in the CLI.

Native installs own the `snug` binary in the directory identified by `SNUG_MANAGED_ROOT`. The running executable must resolve to that directory's `snug` file. The installer records ownership in a regular `.snug-install.json` file with `{"schema":2,"kind":"homebrew","branch":"main"}`. The updater preserves the marker and other files in the installed directory.

Publish one raw binary per supported platform as `snug-VERSION-TARGET` in the official `vVERSION` release. The updater accepts uploaded assets with the expected URL, a GitHub SHA-256 digest, and a size of at most 16 MiB. It checks the native executable header, runs `--version` and `doctor --json` offline before publication, then repeats validation on the installed binary. Publication uses an atomic rename and retains the previous binary until those checks succeed.

Schema 1 Python installations expect a source distribution that contains Python modules. The native rollout needs a migration or a fresh installation using the Rust installer. The user update preference and check state retain the previous JSON path and keys.

Run `cargo test --manifest-path rust/updater/Cargo.toml` from the repository root. The tests use disposable installs and mocked release downloads.
