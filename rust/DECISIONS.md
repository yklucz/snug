# Snug migration decisions

## ADR-001 Keep the full Snug application

Accepted by the user on 2026-11-30. The Rust application keeps the current CLI, terminal menu, archive formats, and updater. The existing native libarchive dependency is allowed. The final application and development checks have no Python requirement. This checkout serves Apple Silicon macOS and Linux. The Windows branch has its own implementation and packaging.

## ADR-002 Verify the Rust application before deleting its reference

The migration uses an application replay and incremental cutover. Existing commands stay usable as the native implementations replace each fallback. Preserve command flags, exit statuses, filesystem results, format capabilities, and security behavior. Compare deterministic output exactly and explicitly document any later output normalization. Port the meaningful Python test coverage to Rust before removing it. The verified Rust build and installer are the prerequisite for deleting the Python files they supersede.

## ADR-003 Use platform binaries for managed Rust installations

The legacy updater requires a Python source archive with an exact allowlist of application files. Plan a fresh installation for the first managed Rust release and then verified native binary updates by target. Exercise download, digest verification, failed replacement, and rollback with disposable installations. The migration work stays local, and publication requires its own authorization.
