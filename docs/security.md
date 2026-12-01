# Security

[← Back to README](../README.md)

Snug treats archive member names and link targets as untrusted. Decoders supply metadata and bytes. Snug decides which paths to create and where to write them. Review the [security policy](../SECURITY.md) for private reporting.

## Paths and links

Snug normalizes member separators and rejects absolute paths, drive paths, NUL bytes, and `..` traversal before stripping components. The selected outputs must have compatible parent directories and unique paths. Repeated directory entries are allowed.

Extraction resolves output parents against the destination before and after directory creation. If the destination itself is a symlink, its resolved path becomes the root. Symbolic links must have nonempty relative targets that remain inside that root. ZIP and 7z symbolic-link payloads are limited to 64 KiB during extraction.

TAR hardlinks must refer to an earlier archive member. A selected hardlink whose source was omitted is skipped with a warning. Hardlinks are restored after regular-file publication and require a contained regular source. Thin AR archives and 7z junction extraction are rejected.

## Publication and metadata

Regular files are staged beside the final paths and published after decoding and archive closure succeed. With `--no-overwrite`, publication requires an exclusive filesystem operation. Publication is atomic per regular file. A later failure can leave earlier publications, directories, or links in place.

Snug skips special files such as devices and FIFOs. Ordinary permission bits and timestamps are restored on a best-effort basis. Ownership, ACLs, and extended attributes are omitted. Concurrent changes to the extraction directory can interfere with path validation. Extract into a directory controlled by the invoking user.

## Passwords and limits

`--password` reads from a terminal with input echo disabled. `--password-file` reads a single UTF-8 line. Diagnostic output escapes terminal controls and redacts passwords in backend errors. Passwords remain in process memory during the operation.

Optional extraction limits cover selected entry count, decoded size, and compression ratio when compressed member sizes are available. Codecs have their own memory and CPU requirements. Integrity testing consumes payloads without writing output and detects corruption to the extent supported by the format. [Extraction limits](usage.md#extraction-limits)

## Runtime and update trust

Malformed input reaches the linked archive codecs, including native libarchive. Keep the runtime and system library current. The installer and updater verify release asset size, SHA-256, platform, version, and offline startup before accepting a replacement. [Updates](updates.md)
