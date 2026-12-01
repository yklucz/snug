# Snug migration glossary

| Term | Meaning in the application |
| --- | --- |
| Archive entry | A member and the metadata the selected codec can establish |
| Codec | A reader or writer for archive data. Destination checks and filesystem writes belong to the archive engine |
| Inspection | Archive format, member metadata, and encryption information that can be read without extracting files |
| Extraction budget | Limits checked against declared entry sizes and actual decoded bytes |
| Staged output | An exclusively created temporary sibling of a file. The engine publishes it after decoding and closing the writer succeed |
| Replay | A CLI check against recorded stdout, stderr, exit status, and file changes |
| Managed installation | A Snug-owned installation identified by a launcher and installation marker |
