# Supported formats

[← Back to README](../README.md)

| Format | Read | Create | Backend |
|---|---|---|---|
| ZIP | Yes | Yes | Rust ZIP reader and writer |
| TAR, TAR.GZ, TAR.BZ2, TAR.XZ | Yes | Yes | Rust TAR and stream codecs, with libarchive for global and sparse PAX records |
| 7z | Yes | Yes | sevenz-rust2, including solid and encrypted archives |
| GZIP, BZIP2, XZ, LZMA-alone | Yes | Yes | Rust stream codecs |
| CPIO, AR | Yes | Yes | libarchive |
| RAR and RAR5 | Yes |  | libarchive, for unencrypted archives |
| ZIPX | Yes |  | Rust ZIP codecs or libarchive for methods such as PPMd |
| CAB, ISO, XAR, LHA/LZH, WARC | Yes |  | libarchive |
| RPM and DEB | Yes |  | libarchive, for inspecting and extracting package contents |

Run `snug formats` to see registered capabilities for your build. Individual codecs and archive variants depend on the decoding library.

## ZIP and 7z

Snug creates Deflate ZIP archives with ZIP64 as needed. ZIP can read stored, Deflate, BZIP2, LZMA, and Zstandard members, including traditional ZIP encryption where supported. ZIPX methods outside the Rust ZIP reader's capabilities use libarchive. Encrypted archive creation uses 7z. The 7z writer stores regular files in a solid stream and encrypts headers and payloads when given a password.

Symbolic links can be stored in ZIP, TAR, 7z, and CPIO. Link restoration checks the destination and can be disabled with `--symlinks skip`. [Security](security.md#paths-and-links)

## Extended containers

RAR and RAR5 use libarchive and require a single archive file. Encrypted RAR payload extraction and testing are unsupported. AR creation accepts regular files with flat names. Snug rejects thin AR because it references files outside the archive.

RPM extraction reads its wrapped CPIO payload. DEB extraction exposes the outer AR members such as `debian-binary`, `control.tar.*`, and `data.tar.*`. These commands extract files without installing packages. Use a separate archive command to inspect nested members.

## Standalone compression

GZIP, BZIP2, XZ, and LZMA-alone wrap one file. Extraction derives the output name from the archive basename, removing the compression suffix when present. Use a TAR variant for directories or multiple members. Standalone streams carry no extracted ownership or permission metadata.

## Verification and limits

Use `snug test ARCHIVE` to consume decoded data and verify the integrity information carried by the format. Optional extraction limits apply to declared sizes and streamed output. A ratio limit requires a reliable compressed size for an individual member, which is unavailable for many libarchive formats and members in solid 7z streams. [Usage](usage.md) · [Archive fixtures](../tests/fixtures/README.md)
