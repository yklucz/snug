# Usage

[← Back to README](../README.md)

## Interactive mode and command reference

```bash
snug
snug --help
snug --version
snug create --help
snug extract --help
snug list --help
snug info --help
snug test --help
snug doctor --help
snug formats --help
snug update --help
```

Run `snug` without arguments to open the terminal menu. Both stdin and stdout must be terminals. Otherwise Snug prints command help and exits with status 1. [`snug.main`](../snug.py), [`snug._launch_interactive`](../snug.py).

Use explicit commands for scripts:

```text
snug create ARCHIVE SOURCE [SOURCE ...] [options]
snug extract ARCHIVE [options]
snug list ARCHIVE [options]
snug info ARCHIVE [options]
snug test ARCHIVE [options]
snug doctor [--json]
snug formats [--json]
snug update [--check | --enable-checks | --disable-checks]
```

Use the full command name. `snug PATH` and single-letter command aliases are invalid. `extract` accepts one archive; `create` accepts one or more sources. [`snug._build_parser`](../snug.py).

### Terminal layout

Full layout needs at least 80 columns and 24 rows. Compact layout needs at least 40 columns and 10 rows. Smaller terminals show a too-small message and accept cancellation. Escape keeps its current back action, including clearing a picker filter first. Ctrl+C keeps the screen's cancellation or quit action. [`snug._size_mode`](../snug.py), [`snug._run_screen`](../snug.py), [`snug._PickerScreen._handle_filter_or_action`](../snug.py), [`snug._read_screen_key`](../snug.py).

Compact layout uses shorter hints and scrolls option lists around the selected row. It keeps action rows visible. Menu text is clipped to the available cells. [`snug._MenuScreen.draw`](../snug.py), [`snug._MenuScreen._compact_indices`](../snug.py), [`snug._MenuScreen.footer`](../snug.py), [`snug._draw_lines`](../snug.py).

Result and error pauses wrap messages and shorten long paths in the middle. Up, Down, Page Up, Page Down, Home and End scroll the details. An overflow row shows the hidden line count and visible range. The key footer stays on screen. [`snug._tui_pause_lines`](../snug.py), [`snug._PauseScreen.draw`](../snug.py), [`snug._PauseScreen.footer`](../snug.py), [`snug._PauseScreen.handle`](../snug.py).

### Main menu and option menus

The main menu offers creation, extraction, listing, information and integrity testing. Option menus use the same navigation. Single-key shortcuts activate immediately; they do not need Enter. [`snug._MENU_OPTIONS`](../snug.py), [`snug._MenuScreen.handle`](../snug.py).

| Screen | Keys | Action | Code |
|---|---|---|---|
| Main or option menu | Up, Down | Move the selected row. | [`snug._MenuScreen.handle`](../snug.py) |
| Main or option menu | Enter, shown single-key shortcut | Activate the row or shortcut. | [`snug._MenuScreen.handle`](../snug.py) |
| Main menu | Escape, q, Q, 0 | Quit with status 0. | [`snug._MenuScreen.handle`](../snug.py), [`snug._run_menu_choice`](../snug.py) |
| Main menu | Ctrl+C | Quit with status 130. | [`snug._run_menu_choice`](../snug.py) |
| Option menu | Escape, q, Q, Ctrl+C | Leave the menu. A shown b shortcut goes Back. | [`snug._read_screen_key`](../snug.py), [`snug._MenuScreen.handle`](../snug.py), [`snug._configure_create`](../snug.py), [`snug._configure_extract`](../snug.py) |

Creation options show sources, output, installed writers, compression, password status and symlink policy. Extraction options show destination, members, overwrite, metadata, symlinks, stripping, password status and limits. Unsupported settings are marked unavailable. Password labels show only whether a password is set. [`snug._CreateOptions.menu_options`](../snug.py), [`snug._ExtractOptions.menu_options`](../snug.py), [`snug._menu_password_label`](../snug.py).

The TUI calls the same archive engine as the CLI. [`snug._menu_create_archive`](../snug.py), [`snug._menu_extract`](../snug.py), [`snug._menu_test`](../snug.py), [`snug._cmd_create`](../snug.py), [`snug._cmd_extract`](../snug.py).

### Source picker and archive browser

Creation opens a multi-select source picker. The archive path prompt opens a single-file browser with Tab. Cancelling that browser returns to the path prompt with its draft preserved. Choosing a file still checks that it is a file before continuing. [`snug._menu_create`](../snug.py), [`snug._prompt_manual_archive_path`](../snug.py), [`snug._handle_manual_path`](../snug.py).

| Screen | Keys | Action | Code |
|---|---|---|---|
| Either picker | Up, Down | Move through visible entries. | [`snug._PickerScreen._handle_nav`](../snug.py) |
| Either picker | Enter, Right | Open the highlighted directory. Enter retries a failed directory read. | [`snug._PickerScreen.handle`](../snug.py), [`snug._PickerScreen._enter`](../snug.py) |
| Either picker | Left | Go to the parent. The source picker stops at its starting directory; the archive browser can go above it. | [`snug._PickerScreen._go_up`](../snug.py) |
| Source picker | Space | Toggle a mark on the highlighted entry. | [`snug._PickerScreen._handle_filter_or_action`](../snug.py), [`snug._PickerScreen._toggle_mark`](../snug.py) |
| Source picker | Tab | Accept the marked set. Stay if nothing is marked. | [`snug._PickerScreen.handle`](../snug.py), [`snug._PickerScreen._confirm`](../snug.py) |
| Source picker | Enter on a file | Accept the marked set if there are marks; otherwise accept the highlighted file. | [`snug._PickerScreen.handle`](../snug.py), [`snug._PickerScreen._confirm`](../snug.py) |
| Archive browser | Enter on a file, Tab | Choose one highlighted file. Space does not mark entries. | [`snug._PickerScreen._confirm`](../snug.py), [`snug._PickerScreen._handle_filter_or_action`](../snug.py) |
| Either picker | /, printable text | Start a name filter. q and Q cancel when no filter is active; while filtering they are text. | [`snug._PickerScreen.handle`](../snug.py), [`snug._PickerScreen._handle_text`](../snug.py) |
| Either picker | Backspace | Remove the last filter character. | [`snug._PickerScreen._handle_filter_or_action`](../snug.py) |
| Either picker | Escape | Clear active filter text or empty filter mode first. A second Escape cancels. | [`snug._PickerScreen._handle_filter_or_action`](../snug.py) |
| Either picker | Ctrl+C | Cancel immediately, even while filtering. | [`snug._select_sources_arrow`](../snug.py) |

Marking a directory marks only that source entry, without marking each child. Creation still walks the selected directory. Directory symlinks listed in the picker are not opened. [`snug._PickerScreen._toggle_mark`](../snug.py), [`snug_core._iter_items`](../snug_core.py), [`snug._is_enterable`](../snug.py), [`snug._PickerScreen._can_enter`](../snug.py).

Filters compare names and filter text in NFC form, ignoring case. Selected paths keep their original spelling. [`snug._PickerScreen._visible`](../snug.py), [`snug._PickerScreen._toggle_mark`](../snug.py), [`snug._PickerScreen._confirm_single_target`](../snug.py).

### Archive members

Members are exact archive names, as with CLI `--member`. Selecting a directory member does not select its descendants. [`snug._menu_selected_members`](../snug.py), [`snug._menu_extract`](../snug.py), [`snug._cmd_extract`](../snug.py), [`snug_core._selected`](../snug_core.py).

| Keys | Action | Code |
|---|---|---|
| Up, Down | Move between member and action rows. | [`snug._MembersScreen.handle`](../snug.py) |
| Space | Toggle the highlighted member; action rows are unchanged. | [`snug._MembersScreen.handle`](../snug.py) |
| Enter, shown single-key shortcut | Activate that member or action row. | [`snug._MembersScreen.handle`](../snug.py) |
| a, n | Mark all members, or clear all marks. | [`snug._MembersScreen._activate`](../snug.py) |
| Tab, r | Use the selection. An empty selection stays on this screen. | [`snug._MembersScreen.handle`](../snug.py), [`snug._MembersScreen._activate`](../snug.py) |
| Escape, b, q, Q, Ctrl+C | Discard changes and return to extraction options. | [`snug._read_screen_key`](../snug.py), [`snug._MembersScreen._activate`](../snug.py), [`snug._MembersScreen.handle`](../snug.py) |

### Extraction limits

Limits apply to the current extraction review. Returning from the limits screen with Apply keeps those edits in that review. A new extraction starts with no limits enabled. [`snug._ExtractOptions.select_limits`](../snug.py), [`snug._menu_extract`](../snug.py), [`snug._ExtractOptions.limits`](../snug.py), [`snug_core.ExtractionLimits`](../snug_core.py).

| Screen | Keys | Action | Code |
|---|---|---|---|
| Limits overview | Up, Down, Enter | Move and activate a row. | [`snug._LimitsScreen.handle`](../snug.py) |
| Limits overview | e, s, f, r | Edit entry count, total bytes, bytes per member, or compression ratio. | [`snug._LimitsScreen._FIELDS`](../snug.py), [`snug._LimitsScreen.handle`](../snug.py) |
| Limits overview | Tab, a | Apply edits and return to extraction options. | [`snug._LimitsScreen.handle`](../snug.py) |
| Limits overview | Escape, b, q, Q, Ctrl+C | Discard edits and return to extraction options. | [`snug._read_screen_key`](../snug.py), [`snug._LimitsScreen.handle`](../snug.py) |
| Limit field | Printable text, Backspace | Append text or erase the last character. | [`snug._LimitsScreen._handle_field`](../snug.py) |
| Limit field | Enter | Save a valid field value to the overview. Empty keeps the value; none clears it. Apply is still needed. | [`snug._LimitsScreen._handle_field`](../snug.py), [`snug._LimitsScreen.handle`](../snug.py) |
| Limit field | Escape, Ctrl+C | Discard only this field draft and return to the overview. | [`snug._read_screen_key`](../snug.py), [`snug._LimitsScreen._handle_field`](../snug.py) |

Size fields accept decimal K/KB and binary KiB units. Limit fields use a small append-and-backspace editor, rather than the line editor below. While editing a field, b, q and Q are text, not discard shortcuts. [`snug_core.parse_size`](../snug_core.py), [`snug._LimitsScreen._handle_field`](../snug.py), [`snug._LimitsScreen.handle`](../snug.py).

### Line prompts and history

TTY line prompts use Snug's editor. Escape and Ctrl+C cancel the current prompt. Ctrl+D on an empty line ends the session with status 0. Cancelling a setting keeps its previous value. Rejected archive paths are prefilled for editing; spaces in that path are preserved. [`snug._LineEditor.handle`](../snug.py), [`snug._prompt`](../snug.py), [`snug._run_menu_handler`](../snug.py), [`snug._CreateOptions.select_output`](../snug.py), [`snug._prompt_manual_archive_path`](../snug.py), [`snug._handle_manual_path`](../snug.py).

| Keys | Action | Code |
|---|---|---|
| Printable text, Space | Insert at the cursor. | [`snug._LineEditor._insert_text`](../snug.py) |
| Left, Right | Move the cursor. | [`snug._LineEditor._edit_key`](../snug.py) |
| Home, Ctrl+A; End, Ctrl+E | Move to the start or end. | [`snug._LineEditor._edit_key`](../snug.py) |
| Backspace | Delete before the cursor. | [`snug._LineEditor._edit_key`](../snug.py) |
| Delete, Ctrl+D on a nonempty line | Delete at the cursor. | [`snug._LineEditor._edit_key`](../snug.py) |
| Ctrl+K | Delete from the cursor to the end. | [`snug._LineEditor._edit_key`](../snug.py) |
| Ctrl+U | Delete before the cursor. | [`snug._LineEditor._edit_key`](../snug.py) |
| Ctrl+W | Delete the preceding whitespace and word. | [`snug._LineEditor._edit_key`](../snug.py) |
| Up, Down | Recall history for this prompt kind; Down can restore the current draft. | [`snug._LineEditor._recall_history`](../snug.py) |
| Enter | Submit the line. | [`snug._LineEditor.handle`](../snug.py) |
| Escape, Ctrl+C | Cancel the prompt. | [`snug._LineEditor.handle`](../snug.py), [`snug._prompt`](../snug.py) |
| Ctrl+D on an empty line | End the session with status 0. | [`snug._LineEditor.handle`](../snug.py), [`snug._prompt`](../snug.py), [`snug._run_menu_handler`](../snug.py) |
| Tab in the archive path prompt | Browse for one file. | [`snug._prompt_manual_archive_path`](../snug.py) |

Submitted nonempty lines are kept in memory by prompt kind for this process. Prompt history is not written to disk. TTY prompts do not use readline history, Ctrl+R reverse search, Ctrl+V quoted insertion, ~/.inputrc bindings, or vi mode. [`snug._PROMPT_HISTORY`](../snug.py), [`snug._edit_line`](../snug.py), [`snug._remember_editor_text`](../snug.py), [`snug._prompt`](../snug.py), [`snug._read_key_unix`](../snug.py), [`snug._decode_simple_char`](../snug.py).

### Results, errors and interrupts

| Keys | Action | Code |
|---|---|---|
| Up, Down | Scroll result and error details one line. | [`snug._PauseScreen.handle`](../snug.py) |
| PgUp, PgDn | Scroll one page. | [`snug._PauseScreen.handle`](../snug.py) |
| Home, End | Show the first or last page. | [`snug._PauseScreen.handle`](../snug.py) |
| Enter, Escape, Ctrl+C | Dismiss a result or error pause and return to the main menu. | [`snug._PauseScreen.handle`](../snug.py), [`snug._read_screen_key`](../snug.py), [`snug._run_menu_handler`](../snug.py) |

Create, extract and test results show status and counts before warning details. Error causes and messages wrap; long paths shorten in the middle to keep the end of the filename visible. When details exceed the screen, a reserved row reports the hidden line count and the visible range; the key footer stays on screen at 80×24 and 40×10. [`snug._print_menu_create_result`](../snug.py), [`snug._print_menu_extract_result`](../snug.py), [`snug._print_menu_test_result`](../snug.py), [`snug._tui_middle`](../snug.py), [`snug._tui_wrap`](../snug.py), [`snug._PauseScreen.draw`](../snug.py).

Ctrl+C acts like Escape in option menus, members, limits and line prompts. In either picker it cancels immediately, while Escape clears filtering first. At the main menu Ctrl+C quits with status 130. [`snug._read_screen_key`](../snug.py), [`snug._prompt`](../snug.py), [`snug._PickerScreen.handle`](../snug.py), [`snug._select_sources_arrow`](../snug.py), [`snug._run_menu_choice`](../snug.py).

During TUI create, extract or test, Ctrl+C cancels the operation, shows a result pause and returns to the menu after dismissal. Before create publication, no archive is created and any existing archive is unchanged. If the output changed before cancellation, the pause says the current archive was kept and may already have been published; if its state cannot be verified, it asks you to check the output path. Extraction keeps files already published and removes unfinished staging where possible. Test makes no file changes. A second Ctrl+C during engine cleanup is ignored until cleanup finishes; the previous interrupt handler is then restored. CLI operation interrupts still exit 130. [`snug._menu_archive_stamp`](../snug.py), [`snug._menu_create_cancel_message`](../snug.py), [`snug._print_menu_cancel`](../snug.py), [`snug._menu_operation_signals`](../snug.py), [`snug._menu_run_operation`](../snug.py), [`snug._run_archive_command`](../snug.py).

TUI progress uses the CLI completion rules: unknown byte totals stay indeterminate until success; skipped work reaches completion without claiming skipped bytes were processed. The progress line fits the screen by terminal cell width. [`snug._TuiProgressDisplay`](../snug.py), [`snug._cli_progress_state`](../snug.py), [`snug._CliProgressDisplay.finish`](../snug.py).

Passwords use the CLI's secure getpass prompt, not this line editor. Ctrl+C at that prompt can still end the session with status 130. Source enumeration before creation can be cancelled with Escape, q, Q or Ctrl+C. [`snug._menu_password`](../snug.py), [`snug._interactive_menu`](../snug.py), [`snug._interactive_enumerate`](../snug.py).

Extraction is transactional per regular file. Files are staged and published after decoding succeeds. A later publication failure can leave earlier files, directories or links in place. There is no whole-archive rollback. [`snug_core.SafeOutputFile`](../snug_core.py), [`snug_core.ArchiveEngine.extract`](../snug_core.py).

### Piped and non-TTY input

With no arguments, Snug requires both standard input and standard output to be terminals. If either stream is piped, redirected or otherwise non-TTY, Snug prints command-line help and exits with status 1 without starting the menu. Use an explicit CLI command for non-interactive operation. [`snug.main`](../snug.py), [`snug._launch_interactive`](../snug.py).

## Paths inserted by terminals

Dragging a file into a terminal may insert its quoted or escaped path. Keep the explicit command and pass that path as one argument:

```bash
snug create backup.zip "/Users/lucas/Desktop/My Folder"
snug extract "/Users/lucas/Downloads/My Archive.7z" -C "restored files/"
snug create notes.zip "Tài liệu 📦/" "author's notes.txt" 'double "quotes".txt'
```

Quoting is handled by your shell; Snug receives argument values directly and does not evaluate path strings as shell commands. Spaces, Unicode, Vietnamese text, emoji, quotes, apostrophes, dots, parentheses, and brackets are preserved subject to filesystem limits.

For positional filenames beginning with `-`, use the normal `--` separator. Put options before the separator:

```bash
snug create archive.zip -- -important-file.txt
snug create -q -- -backup.zip -important-file.txt
snug list -- -backup.zip
snug info -- -backup.zip
snug test -- -backup.zip
snug extract -C output/ -- -backup.zip
```

For a leading-hyphen option value, use `=` or an explicit relative path: `snug extract --directory=-output -- -backup.zip` or `snug extract -C ./-output -- -backup.zip`. Quoting a leading hyphen alone does not stop argparse from treating it as an option. All paths after `--` are positional arguments.

## Create archives

```bash
snug create backup.zip folder/
snug create backup.tar.gz folder/ notes.txt
snug create backup.7z folder/ --level 7
snug create backup.bin folder/ --format zip
snug create backup.zip folder/ --force
```

Creation selects the format from the output suffix unless `--format` overrides it. An unknown suffix requires `--format`. Options accepted by the parser include read-only formats, but requesting creation of one fails; see [Supported formats](supported-formats.md).

| Option | Behavior |
|---|---|
| `-f`, `--format FORMAT` | Choose the format explicitly, such as `zip`, `tar.gz`, or `7z`. |
| `-r`, `--root DIR` | Store source paths relative to this directory. Without it, each source starts with its basename. Sources must be within the specified root. |
| `-l`, `--level 0–9` | Set the compression level or preset where supported. Omit for the backend default. |
| `--symlinks store\|follow\|skip` | Store links by default, follow their targets, or omit them. Format limitations still apply. |
| `--force` | Allow replacement after complete creation. Accidental skips preserve an existing archive. Without this option, creation refuses an existing output. |
| `-q`, `--quiet` | Suppress progress and normal summaries. Accidental skip warnings and errors still appear. |

For example, to store `folder/notes.txt` as `notes.txt`:

```bash
snug create notes.zip folder/notes.txt --root folder/
```

ZIP and GZIP use levels 0–9. BZIP2 uses 1–9, with a requested 0 mapped to 1. XZ and LZMA use presets 0–9; 7z uses an LZMA2 preset when a level is supplied. Uncompressed TAR, CPIO, and AR have no compression-level effect. Higher levels generally trade time for compression; the CLI does not select arbitrary codecs.

Snug streams large regular-file payloads and supports ZIP64. In a terminal, CLI byte progress shows a percentage when the total is known. Item-only progress shows the entry counter. Unknown byte totals show processed bytes without a percentage or bar. The final line confirms completion and shows a skipped count when nonzero. Skipped work counts as processed without counting its bytes as read or written. Archive creation writes a temporary sibling file before publishing the result.

CLI progress uses stderr's terminal width. It drops speed below 80 columns, ETA or elapsed time below 60, and the bar below 40. Fields also drop when the counter needs more space. Narrow layouts shorten units and operation names to retain the counter. Member names are shortened by terminal cell width. Non-terminal stderr receives only the final progress line. `-q` suppresses progress.

If an input is omitted because of an error, Snug warns on stderr with its path and cause, even with `-q`. It prints the first 20 accidental skips and a count of any remaining skips. A published partial archive returns status 5, including when stderr is closed. The final warning gives the included and skipped input counts. [`snug._print_create_skips`](../snug.py), [`snug._emit_cli_create_warning`](../snug.py), [`snug._cmd_create`](../snug.py).

An accidental skip prevents replacement of an existing archive, including with `--force`. Snug discards its temporary file, preserves the existing archive, and returns status 2. If no inputs could be included because of errors, Snug returns status 2 and publishes no archive. Some backends abort on input read errors instead of continuing with a partial archive. [`snug_core.ArchiveEngine.create`](../snug_core.py), [`snug._report_cli_archive_error`](../snug.py).

Intentional omissions keep status 0. These include `--symlinks skip`, unsupported source types, and duplicate names that refer to the same real file. Different files with the same archive name cause an accidental skip. If file identity cannot be determined, Snug keeps the existing silent deduplication behavior. [`snug_core._iter_items`](../snug_core.py), [`snug._cmd_create`](../snug.py).

## Extract archives

```bash
snug extract backup.zip -C output/
snug extract backup.tar.gz -C output/ --strip-components 1
snug extract backup.7z -C output/ --no-overwrite
snug extract archive.rar -C output/
snug extract image.iso -C image-files/ --symlinks skip
```

The default destination is the current directory. Regular files replace existing file/link targets only after their payloads succeed; a regular-file member cannot replace a conflicting directory. Prefer a new destination or use `--no-overwrite` when existing content must be retained.

TAR hardlink targets must exist among earlier archive members. A missing or later target is a corrupt archive and returns exit 2 before the destination is created. The check uses the full archive list and the extractor's name cleaning. If a selected link's target exists but is excluded by member selection or removed by `--strip-components`, Snug skips the link with a stderr warning naming both paths. The warning remains visible with `-q`, and exit stays 0. [`snug_core._validate_tar_hardlinks`](../snug_core.py), [`snug_core._omitted_hardlink_warnings`](../snug_core.py), [`snug._cmd_extract`](../snug.py).

Snug extracts regular files into temporary sibling files and commits each completed file atomically where supported. This prevents incomplete regular files from appearing at their final paths. Publication starts after decoding and archive closure succeed. A later commit failure can leave earlier completed files, directories, or links in place; extraction has no whole-operation rollback. See [Security](security.md#temporary-files-and-backend-authority) for filesystem and interruption limits.

| Option | Behavior |
|---|---|
| `-C`, `--directory DIR` | Select the destination directory, creating it if necessary. |
| `-m`, `--member NAME` | Extract an exact member name; repeat to select more. Names match archive paths before stripping. This is not a glob or recursive directory selector. |
| `--strip-components N` | Drop N leading path components; members with no remaining components are omitted. N must be nonnegative. |
| `--no-overwrite` | Skip existing file/link targets and conflicting entries. Existing directories may still receive restored metadata unless `--no-metadata` is also set. |
| `--no-metadata` | Do not restore archived permissions or timestamps. |
| `--symlinks store\|skip` | Create validated links by default, or skip symbolic links. There is no extraction `follow` mode. |
| `--max-files N` | Limit selected archive entries, including directory and link entries. |
| `--max-size SIZE` | Limit total decoded payload bytes. |
| `--max-file-size SIZE` | Limit decoded bytes for each payload member. |
| `--max-ratio RATIO` | Limit decoded/compressed size when reliable compressed sizes are available. |
| `-q`, `--quiet` | Suppress progress and summary output. |

List first to obtain exact member names:

```bash
snug list backup.zip
snug extract backup.zip -C selected/ --member folder/notes.txt --member folder/photo.jpg
```

Extraction detects content signatures before falling back to the suffix. A ZIP renamed to `.bin` can still be read:

```bash
snug create backup.bin folder/ --format zip
snug info backup.bin
snug extract backup.bin -C output/
```

There is no extraction `--format` override. A corrupt header or a recognized suffix does not guarantee that a reader can decode the archive.

### Extraction limits

No limits are enabled by default. Use the full option names; abbreviated extraction options are rejected:

```bash
snug extract backup.zip -C output/ \
  --max-files 100000 --max-size 20G --max-file-size 5G --max-ratio 1000
snug extract backup.zip -C small-output/ --max-size 1M --max-file-size 100K
```

Counts and sizes must be nonnegative; zero permits only entries/payloads within that limit. Ratios must be finite positive numbers. The entry count and known declared sizes are checked before creating the destination, then actual streamed bytes are checked while decoding. Declared-size checks can include selected entries later omitted by stripping, link policy, or `--no-overwrite`; selecting exact members narrows the preflight.

Bare numbers and `B` mean bytes. `K`, `KB`, `M`, `MB`, `G`, `GB`, `T`, and `TB` use powers of 1000; `KiB`, `MiB`, `GiB`, and `TiB` use powers of 1024. For example, `500M` is 500,000,000 bytes, `2G` is 2,000,000,000 bytes, and `1GiB` is 1,073,741,824 bytes. Units are case-sensitive. Fractions are accepted only when they resolve to a whole number of bytes, such as `1.5KiB`; spaces, lowercase/ambiguous units, and fractional bytes are rejected.

Ratio checks are skipped when a member's compressed size is unknown, including solid 7z members and many libarchive formats. Byte limits still apply. These controls do not limit decoder memory, CPU time, or the memory needed to inspect an entry table.

## Standalone compression

Each standalone stream contains exactly one regular-file payload in Snug. Use one source file per command:

```bash
snug create notes.txt.gz notes.txt
snug create notes.txt.bz2 notes.txt
snug create notes.txt.xz notes.txt
snug create notes.txt.lzma notes.txt
snug extract notes.txt.gz -C gzip-output/
snug extract notes.txt.bz2 -C bzip2-output/
snug extract notes.txt.xz -C xz-output/
snug extract notes.txt.lzma -C lzma-output/
```

Each example produces `notes.txt` in its destination. For multiple files or directories, create `tar.gz`, `tar.bz2`, or `tar.xz` instead. See [stream limitations](supported-formats.md#standalone-compression-streams) for naming and inspection behavior.

## List and inspect

```bash
snug list backup.7z
snug list backup.zip --verbose
snug info backup.7z
```

`list` prints member names. `--verbose` adds entry type, permissions, size, modification time, and link target when available. `info` reports the detected format, selected backend, archive size, entry counts, uncompressed size, and current create/extract capabilities. Backends add encryption information only when their APIs establish it. These commands do not guarantee that every data member can be extracted successfully.

## Test archive integrity

```bash
snug test backup.zip
snug test backup.tar.gz
snug test protected.7z --password
snug test notes.txt.xz --quiet
```

`test` consumes real payloads without creating extracted files. ZIP regular-file and symlink payloads are read fully to verify CRCs; TAR regular files and standalone streams are fully decoded; 7z uses a counting null-sink writer; libarchive consumes regular-file blocks. Compressed TAR trailers are also read. Payload transfers are bounded, although codecs retain their own memory requirements.

Success reports entry/file counts, decoded size, and `Archive is OK.` Failures identify the member when available and report the decoder or validation error. `--quiet` suppresses progress and the success summary. CLI progress for unknown totals stays indeterminate until decoding finishes. Unsafe member structures are rejected before payload testing.

TAR hardlinks are checked against earlier archive members before payload testing. A missing or later target fails with exit 2 and advice to obtain a complete copy. `list` and `info` can still inspect these archives. [`snug_core.ArchiveEngine.test`](../snug_core.py), [`snug_core.ArchiveEngine.inspect`](../snug_core.py).

Testing verifies only what the format and decoder can establish. Plain TAR and other formats without payload checksums cannot detect every content change, and a successful test is neither an authenticity check nor a malware scan. `test` does not recursively test archives stored as members.

## Installation diagnostics and capabilities

```bash
snug doctor
snug doctor --json
snug formats
snug formats --json
```

`doctor` is offline and read-only: it performs no update checks, downloads, repairs, or update-state writes. It reports Snug/Python/platform versions, backend availability, py7zr version/streaming API/AES support, libarchive binding/native versions and registered capabilities, runtime state/lock/inventories, and updater installation ownership. Missing optional backends can be healthy for source/pip installs; broken required managed components return status 2. Managed diagnostics need an existing usable Python and do not bootstrap one.

`formats` reports installed read/write capabilities and backend names, including unavailable optional components. It combines backend declarations with successful native reader/filter/writer registrations. Individual codecs, encryption schemes, and archive variants remain conditional; see [Supported formats](supported-formats.md).

Both JSON reports use `schema_version: 1`. Doctor exposes `ok`, `snug_version`, `python`, `platform`, `backends`, `runtime`, and `updater`. Formats exposes `formats` rows with `format`, `read`, `write`, `read_backends`, `write_backends`, `status`, and `details`, plus a capability note. JSON is available only for these diagnostics.

Invalid arguments and operational diagnostic errors produce plain text on stderr and leave stdout empty. They do not produce a JSON error object. An unhealthy `doctor --json` report still uses schema 1, includes `ok: false`, and returns status 2.

## Passwords

`create`, `extract`, `list`, `info`, and `test` accept either `--password` or `--password-file FILE`; the options are mutually exclusive. `--password` takes no value and prompts securely:

```bash
snug create protected.7z folder/ --password
snug extract protected.7z -C output/ --password
snug list protected.7z --password
snug info protected.7z --password
snug test protected.7z --password
```

Use an existing UTF-8 file containing one password line for noninteractive commands:

```bash
snug extract protected.7z -C output/ --password-file password.txt
```

The final LF or CRLF is removed; spaces are preserved, and embedded line breaks are rejected. Snug refuses a prompt that cannot hide input. It does not print passwords as part of normal output, and optional-backend error messages redact the supplied password. Protect password files yourself; see [Security](security.md#passwords-and-terminal-output).

Only 7z creation supports password protection. Traditional encrypted ZIP can be extracted by the native reader. TAR and standalone streams have no password support, and encrypted RAR extraction is unsupported. See [Supported formats](supported-formats.md) for backend-specific limits.

## Updates

```bash
snug update --check
snug update
snug update --disable-checks
snug update --enable-checks
```

Checks report the latest stable release; only `snug update` requests installation. Supported installer-owned copies update from a verified staged release. Source checkouts, pip installations, and older managed copies receive installation-method guidance. Automatic checks never install a release. See [Updates](updates.md) for network behavior, check interval, state, and failed-update recovery.

## Exit status

| Status | Meaning |
|---|---|
| `0` | Command completed; check summaries for skipped entries. |
| `1` | Interactive mode lacks a terminal, a managed dependency check/repair failed, or an error could not be written to closed stderr. |
| `2` | Invalid CLI arguments, an archive/format/I/O error, or unhealthy required components reported by `doctor`. |
| `3` | Extraction or integrity testing rejected an unsafe archive. |
| `4` | An explicit extraction resource limit was exceeded. |
| `5` | An archive was created but is incomplete because inputs were skipped due to errors. [`snug._cmd_create`](../snug.py). |
| `130` | CLI command interrupted. TUI main-menu and secure-password interruptions can exit with 130. Ctrl+C during TUI create, extract, or test shows a cancellation pause and returns to the menu. [`snug._menu_run_operation`](../snug.py), [`snug._run_menu_choice`](../snug.py), [`snug._interactive_menu`](../snug.py). |

Archive command errors start with `error:` on stderr. They identify the archive and the file or member when available. They state the cause and give a next step where one is clear. Interrupted CLI operations return status 130. Active progress ends before an error or interruption message.

If the stdout consumer closes its pipe early, `list`, `info`, `formats`, and `doctor` exit 0 silently. A closed consumer may receive only part of the output, including a JSON report. If stderr closes during create, extract, or test progress, Snug disables progress and continues the operation with its normal result and exit status. Progress uses no ANSI controls when stderr is not a terminal.

For error messages and fixes, see [Troubleshooting](troubleshooting.md).
