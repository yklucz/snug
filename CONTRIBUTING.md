# Contributing

Build with stable Rust and install libarchive for your platform. See [Installation](docs/installation.md).

```sh
cargo build --locked
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
```

Keep CLI options, archive format detection, and extraction safety checks consistent across the CLI and terminal menu. Put extraction path and limit policy in `rust/app/src/policy.rs` so both entry points share it. Include regression coverage when changing archive compatibility, filesystem publication, or updater ownership.

See the [development guide](docs/development.md) for release and replay checks and [SECURITY.md](SECURITY.md) for private vulnerability reporting.
