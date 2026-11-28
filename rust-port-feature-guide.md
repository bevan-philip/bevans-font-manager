# Rust port feature guide

This document lists the functions, features and behaviours of
`bevans-font-manager` (Go; Fyne desktop, Bubble Tea TUI, CLI) that the Rust
port (GPUI and GPUI-Kit) needs to reproduce. It is based on the source tree at
commit `f0b5183` and on the full commit history (45 commits, June to October
2026). It covers what the program does and the mistakes it already made and
fixed. It does not describe how the Rust project should be laid out.

Section 9 collects the lessons from the commit history in one place. Each one
is a defect or design decision that should not have to be rediscovered.

## 1. Product summary

The application is a personal font library. Font files are imported into a
single SQLite database, which stores both metadata and the raw font bytes. The
database is the whole library: backing it up backs up everything. From the
library the user can browse and preview faces, check which faces are already
installed on the OS, install faces into the per-user font directory, delete
files from the library, and export or import encrypted backups.

The library in use has 886 faces in 787 files (402 TTF, 380 OTF, 4 TTC,
1 OTC). The largest collection has 64 faces. There are 27,533 raw name records,
and `fonts.db` is about 270 MB. Every UI decision has to work at this size, and
the library will grow.

Three front ends exist today:

| Front end | Entry point | Status in the Go repo |
|---|---|---|
| CLI | `cmd/bfm` | Complete; used for scripting and verification |
| TUI | `bfm ui` (Bubble Tea) | Complete; includes a browser-based preview |
| Desktop | `cmd/bfm-desktop` (Fyne, `-tags desktop`) | Newest; the only front end shipped in releases |

The port is a single GPUI desktop app that replaces the Fyne app. The CLI, the
TUI and the browser preview are not ported (section 8). Sections 5, 7.2 and
7.3 keep a short record of what they did, because some of their behaviour
moves into the desktop app or the test suite.

## 2. Data model

### 2.1 Concepts

Fonts and files do not map one to one, and the schema keeps the two apart:

- **Face** (`fonts` table): one logical font. Its identity is the normalised
  family plus the normalised subfamily. The code calls this a `FontID`.
- **File** (`font_files` table): one imported physical file, with its BLOB. A
  TTF or OTF holds one face; a TTC or OTC holds one or more. The code calls
  this a `FontFileID`.
- **File face** (`font_file_faces` table): joins a file to a face and records
  the face's `collection_index` inside the file.
- **Raw names** (`font_names` table): every decoded name-table record for a
  face, kept so that future matching can compare platform-specific aliases.

### 2.2 Schema

The port must create and read this schema unchanged (see section 2.3):

- `fonts`: `id`, `family_name`, `subfamily_name` (default `'Regular'`),
  `full_name`, `postscript_name`, the four `normalized_*` variants, `version`,
  `manufacturer`, `designer`, `license`, `description`, `created_at`,
  `updated_at` (ISO-8601 UTC with milliseconds, set by SQLite).
  `UNIQUE (normalized_family_name, normalized_subfamily_name)`. Indexes on
  normalised family, PostScript name and full name.
- `font_files`: `id`, `sha256` (UNIQUE, hex), `original_filename` (base name
  only; original paths are never stored), `format` (CHECK in
  `ttf|otf|ttc|otc`), `byte_size`, `face_count` (> 0), `data BLOB NOT NULL`,
  `imported_at`. Indexes on `imported_at` and `format`.
- `font_file_faces`: `font_file_id` → `font_files` ON DELETE CASCADE,
  `font_id` → `fonts` ON DELETE CASCADE, `collection_index` (≥ 0).
  `PRIMARY KEY (font_file_id, font_id)`, `UNIQUE (font_file_id,
  collection_index)`, `UNIQUE (font_id)`. The last constraint enforces the v1
  rule that a face is provided by exactly one stored file.
- Trigger `delete_font_after_file_face_delete`: after a `font_file_faces` row
  is deleted, delete the matching `fonts` row. Deleting a file is therefore
  enough to remove its faces and their raw names.
- `font_names`: `font_id` → `fonts` ON DELETE CASCADE, `name_id`,
  `platform_id`, `encoding_id`, `language_id`, `value`. UNIQUE over all six
  columns. Indexes on `font_id` and `name_id`.

### 2.3 Compatibility with existing libraries and backups

The existing `fonts.db` and existing `.db.age` backups should open in the Rust
port without conversion. That requires the following:

- Migrations are applied with `golang-migrate`, which records state in a
  `schema_migrations (version, dirty)` table. The current version is `1`. The
  Rust migration runner must recognise that table, or the port must ship a
  one-time adoption step that does. Otherwise it will try to re-create tables
  that already exist.
- Every database open runs pending migrations. Restore depends on this: an
  older snapshot is migrated forward (section 6.2).
- The connection settings are `PRAGMA foreign_keys = ON` (cascades depend on
  it) and `PRAGMA busy_timeout = 5000`, with exactly one open connection
  (`SetMaxOpenConns(1)`). Journal mode is the default rollback journal, not
  WAL. Backup and restore assume `-journal`, `-wal` and `-shm` sidecars may
  exist.
- Backups are age (scrypt, passphrase) encrypted streams of a raw SQLite file.
  Any conforming age implementation can read them.

### 2.4 Lazy BLOB rule

List and search queries must never select `font_files.data`. Font bytes are
fetched only by explicit file ID (`GetFontFileData`) when an operation needs
them: preview, install, or browser serving. The Go project has a test for this
(`TestListQueriesDoNotSelectFontFileData`). Keep an equivalent test: at 270 MB,
loading BLOBs to render the list would be very slow.

### 2.5 Queries in use

`CreateFontFile`, `GetFontFile`, `GetFontFileBySHA256`, `GetFontFileData`,
`DeleteFontFile`, `CreateFontFileFace`, `GetFontFileFace`,
`ListFontFileFacesByFileID` (ordered by collection index),
`ListFontFileFacesByFontID`, `CreateFont`, `GetFont`,
`GetFontByNormalizedNames`, `ListFonts`, `SearchFonts` (LIKE over the
normalised names; defined but unused, since every front end filters in
memory), `CreateFontName`, `ListFontNamesByFontID`.

`ListFonts` joins faces to files and orders by
`normalized_family_name, normalized_subfamily_name, fonts.id`. Every front end
inherits this order.

The row that every front end works with (`library.FontRow`) holds: `FontID`,
`FamilyName`, `SubfamilyName`, `FullName`, `PostScriptName`, `FontFileID`,
`Format`, `CollectionIndex`.

## 3. Font parsing (`internal/fontparse`)

### 3.1 Formats

- Accept `.ttf`, `.otf`, `.ttc` and `.otc`, matching the extension case
  insensitively. The extension decides whether a file is attempted at all, and
  the stored `format` comes from the extension.
- Parse every file as a collection. A single-font file is a collection with
  one face at offset 0.
- Recognised headers: `ttcf` (collection), `0x00010000` (TrueType), `OTTO`
  (CFF), `true` (Apple TrueType). Anything else is rejected.
- Bounds-check the collection offset table and every face offset against the
  file length.
- The number of collection offsets must match the number of faces the sfnt
  parser reports. A mismatch is an error.

### 3.2 Raw name-table reader

`sfnt.Font.Name` returns a single value per name ID, so the Go code includes
its own `name` table reader.

The port uses `read-fonts` (fontations) for parsing. Checked against
`read-fonts 0.40.1`:

- It accepts all four headers in section 3.1 and has `FileRef` and
  `CollectionRef` for collections.
- It exposes raw name records with their platform, encoding and language IDs.
- Its `Encoding::new` matches the decoding rules below exactly, including
  Mac Roman.
- It reads `OS/2` weight and `fsSelection`, which section 9.1 needs.
- It is already in the GPUI dependency tree through `skrifa`. Use the
  version that `gpui-kit`'s `skrifa` pulls in, to avoid another copy.
  fontations is pre-1.0, so expect API changes when GPUI is upgraded.

Two gaps must be handled by the port:

- `read-fonts` does not treat an odd-length UTF-16 string as a failure. It
  drops the last byte. Check the record length before decoding. A lone high
  surrogate decodes to U+FFFD.
- `read-fonts` does not write fonts. Collection extraction (section 4.6) and
  the specimen rename (section 9.1) are hand-written, as in Go, or use
  `write-fonts` for the `name` table.

Rejected alternatives: `ttf-parser` works, but it does not decode Mac Roman
names. `rusttype` (retired) and `fontdue` are rasterizers built on
`ttf-parser`, and they do not expose raw name records.

The reader must do the following:

- Locate the `name` table through the face's table directory at its
  collection offset. Bounds-check the directory, the record array and every
  string range.
- For each record, keep `name_id`, `platform_id`, `encoding_id`,
  `language_id` and the decoded value.
- Decoding:
  - Platform 0 (Unicode): UTF-16BE.
  - Platform 3 (Windows) with encoding 0, 1 or 10: UTF-16BE.
  - Platform 1 (Macintosh) with encoding 0: Mac Roman.
  - Any other platform or encoding: skip the record silently.
- Skip records that fail to decode or decode to an empty string. An
  odd-length UTF-16 string counts as a decode failure (`read-fonts` does not
  check this; see above).
- Remove exact duplicate records before inserting them.

### 3.3 Canonical name selection

For each name ID, select one value deterministically. The order of preference
is:

1. Windows Unicode English: platform 3, encoding 0, 1 or 10, and language
   `0x0409` or any language whose low byte is `0x09`.
2. Macintosh English: platform 1, language 0.
3. Any Unicode record: platform 0, or platform 3 with a Unicode encoding.
4. The first non-empty record of any kind.
5. If no raw record supplies a value, fall back to the sfnt library's own
   `Name()`.

Trim values before comparing them.

Field mapping:

- **Family**: prefer name ID 16 (Typographic Family) and fall back to ID 1.
  The typographic name wins unconditionally, not only when ID 1 is missing.
  Fixture `typographic-family-precedence.ttf` has ID 1/2 =
  `Foo Black`/`Regular` and ID 16/17 = `Foo`/`Black`. The expected result is
  `Foo`/`Black`.
- **Subfamily**: prefer ID 17 and fall back to ID 2.
- **Other fields**: full name (4), PostScript name (6), version (5),
  manufacturer (8), designer (9), license (13), description (10).

### 3.4 Rejection and defaults

- If any face lacks a family name, reject the whole file.
- If a face lacks a subfamily name, use `Regular`.
- Sentinel values (commit `823eab3`). Some broken webfont-kit conversions
  write JavaScript literals into name tables. The values `false`, `true`,
  `null` and `undefined` (case insensitive, trimmed) are treated as absent. A
  sentinel is remembered so that when it was the only value present, the error
  can say "family name is a placeholder value "false"" rather than only
  "missing family name". The fallback still applies: a legacy ID 1 of `false`
  combined with a valid ID 16 imports under the ID 16 name. Fixtures:
  `sentinel-family-with-typographic.ttf` (imports as `Anton`) and
  `sentinel-family-without-typographic.ttf` (rejected).

### 3.5 Normalisation

- `normalize_comparison(s)`: split on whitespace, join with single spaces,
  then lowercase.
- `normalize_key(family, subfamily)`: `normalize(family) + "\0" +
  normalize(subfamily)`. This key is the identity of a face everywhere: when
  deduplicating imports and when matching installed fonts.
- Go's `strings.ToLower` is Unicode-aware. Rust's `str::to_lowercase` behaves
  closely enough for this purpose; do not use ASCII-only lowercasing.

## 4. Library operations (`internal/library`)

In Go, most operations come in two forms: `XFrom(ctx, db, …)`, which takes an
open connection, and a bare `X(…)`, which opens the default database itself.
The GUI always passes its own connection, so the port only needs the form that
takes a connection.

### 4.1 Import one file

1. Check the extension; an unsupported one returns `UnsupportedFontFile`.
2. Read the bytes and compute their SHA-256 as lowercase hex.
3. Parse them (section 3). A parse failure or zero faces returns
   `UnsupportedFontFile`.
4. Normalise every face. Two faces in the same file with the same key return
   `DuplicateFaceInFile`.
5. In one transaction:
   - Look up the SHA-256. If it exists, return `DuplicateFontFile`.
   - Look up each face's normalised key. If one exists, return
     `DuplicateFontFace`.
   - Insert the `font_files` row (with the BLOB), then one `fonts` row, one
     `font_file_faces` row and the raw `font_names` rows for each face.
6. Commit. Any failure rolls back everything, so no BLOB is left behind.

Collections are all or nothing: if one face of a 10-face TTC conflicts, none
of the file is stored. Optional fields are stored as NULL when blank after
trimming. Return `{ font_file_id, face_count }`.

### 4.2 Import a folder

- Return `FolderNotFound` if the root does not exist or is not a directory.
- Walk the tree recursively, considering only files with a supported
  extension. Each import runs in its own transaction.
- Classify each outcome:
  - `imported`: path, file ID and face count.
  - `skipped`: any of the three duplicate errors.
  - `file_errors`: every other failure, recorded with its path.

  None of these stops the walk.
- Check for cancellation at every entry.
- Result: imported files, skipped files, file errors, and the total number of
  imported faces.

### 4.3 List

Return `ListFonts` as `FontRow`s (section 2.5), without BLOBs.

### 4.4 Delete files

- Delete a batch of file IDs in one transaction.
- An ID that does not exist goes into `not_found` and does not stop the
  batch. Any other error rolls back the whole batch.
- The delete cascades to faces and raw names (section 2.2).
- Deleting from the library never uninstalls anything from the OS, and every
  UI must say so.

### 4.5 Face bytes

`get_face_data(file_id, collection_index)`:

1. Confirm the file exists. If not, return `FontFileNotFound`.
2. Fetch the BLOB.
3. If it is a collection, extract the requested face as a standalone sfnt
   (section 4.6). Otherwise return the bytes unchanged.

Preview, install and browser serving all use this function.

### 4.6 Collection face extraction (`internal/fontpack`, commit `d7ee2b1`)

Consumers such as CSS `@font-face`, OS installation, and probably GPUI's text
system cannot select one face out of a raw TTC or OTC, so a single face is
written out as its own file:

- For input that is not `ttcf`, return it unchanged.
- Validate the index against `numFonts`, then read the face's table directory
  at its offset.
- Copy each table's bytes verbatim, so each table's checksum stays valid. Sort
  the table records by tag. Align every table to 4 bytes and pad it.
- Recompute `searchRange`, `entrySelector` and `rangeShift` from the table
  count.
- Recompute `head.checkSumAdjustment`: set it to 0, sum the whole output as
  big-endian u32 words, and store `0xB1B0AFBA - sum`.
- Bounds-check every table against the input length.

Tables shared between faces of a collection are duplicated into each extracted
face. That is expected.

### 4.7 Installed-font detection (commit `1eb20bb`)

- System font locations:

  | OS | Scan directories | Install directory |
  |---|---|---|
  | Windows | `%SystemRoot%\Fonts` (default `C:\Windows`), install directory | `%LOCALAPPDATA%\Microsoft\Windows\Fonts` |
  | macOS | `/System/Library/Fonts`, `/Library/Fonts`, install directory | `~/Library/Fonts` |
  | Linux | `/usr/share/fonts`, `/usr/local/share/fonts`, install directory, `~/.fonts` | `$XDG_DATA_HOME/fonts`, falling back to `~/.local/share/fonts` |

  The install directory is always one of the scan directories.
- Scanning: walk each directory and skip any that does not exist. Parse every
  supported file with the same parser used for import. A file that cannot be
  read or parsed goes into `file_errors` (with its path) and does not stop the
  walk. Support cancellation.
- Matching: build a set of normalised keys from the scan. A library face is
  installed if its key is in the set. This is name-based matching, not
  byte-based. `MatchInstalled` is a pure function of the rows and the scan
  result; keep it that way so it can be tested.
- The scan is slow, because it parses every system font, so every UI runs it
  only on demand (section 7).

### 4.8 Install (commits `ff51683`, `dc81aa2`, `09d7aff`, `f0b5183`)

There are three ways to choose targets:

- `install_files(file_ids)`: every face of each file. An unknown file ID goes
  into `not_found`.
- `install_faces(font_ids)`: only the listed faces, which may be individual
  faces of a collection. Duplicate IDs are dropped. An unknown ID goes into
  `failed` with the message "font face no longer exists". An empty list does
  nothing. The desktop app's "Install filtered" uses this.
- `install_all_uninstalled()`: every face in the library.

All three share the same per-face procedure:

1. Discover the OS font locations and scan them (section 4.7).
2. If the face's normalised key is already installed, record it in
   `already_installed` and skip it.
3. Create the install directory lazily, only once a face actually needs
   writing.
4. Get the standalone face bytes (section 4.5) and write them to
   `install_dir/<sanitize(PostScriptName or "Family-Subfamily")>-<FontID>.<ext>`.
   - `sanitize` keeps `[A-Za-z0-9._-]` and maps everything else to `-`. An
     empty result becomes `font`.
   - The extension is `otf` if the bytes start with `OTTO`, otherwise `ttf`.
   - The name is stable, so installing the same face again overwrites the
     file instead of creating a duplicate.
5. Register the file with the OS (see the list below). A registration failure
   goes into `failed`.
6. Record the face in `installed`.

The result is `{ installed, already_installed, not_found, failed }`. Errors
for one face never stop the batch.

OS registration (`RegisterInstalled(path, display_name)`):

- **Windows.** Write a value to
  `HKCU\Software\Microsoft\Windows NT\CurrentVersion\Fonts`:
  - Value name: `"<display name> (TrueType)"`, or `"(OpenType)"` for `.otf`
    (case insensitive).
  - Value data: the absolute path. A bare filename is resolved against
    `%WINDIR%\Fonts`, so DirectWrite drops the font and apps that enumerate
    fonts through it, Obsidian for example, do not show it. Commit `f0b5183`
    fixed this.

  Then, best effort: call `AddFontResourceW(path)` and
  `SendMessageTimeoutW(HWND_BROADCAST, WM_FONTCHANGE, 0, 0, SMTO_ABORTIFHUNG,
  1000)`. Without the registry value, a font file sitting in the per-user
  folder is never recognised as installed (commit `dc81aa2`).
- **Linux.** Best effort: run `fc-cache -f <dir>` and ignore any failure.
- **macOS.** Nothing to do; `~/Library/Fonts` is watched by the OS.
- The display name is `FullName`, or `Family Subfamily` when there is no full
  name.
- Tests must never touch the real registry. Go skips registration when
  `testing.Testing()` is true, and `installFacesInto` takes the register
  function as a parameter. `AddFontResourceW` also locks the file for the life
  of the process, which breaks temp-directory cleanup in tests. Use an
  injectable registration step in the port as well.

## 5. Browser preview (not ported)

`internal/preview` served an HTML specimen page from `127.0.0.1` so the TUI
could show fonts. It is dropped, because the GPUI app renders specimens
itself. Two of its ideas carry over:

- **Synthetic family names.** Each face was loaded under the name
  `bfm-face-<fileID>-<index>`, so that faces with the same real name could not
  collide. The GPUI specimen needs the same protection (section 9.1).
- **Lazy work at library scale** (commit `9469354`). The page only did work
  for rows the user had opened. The GPUI list and specimen must likewise
  never do work for all 886 faces at once.

## 6. Encrypted backup and restore (`internal/backup`, commit `4ecbde4`)

`docs/backup-research.md` covers the alternatives that were rejected:
keypair-mode age, Litestream, restic, rclone, cloud SDKs, scheduling and
retention. The shipped design is deliberately minimal and manual. Keep it that
way unless a change is decided explicitly.

### 6.1 Create backup

- Require a destination and a non-empty passphrase.
- Refuse an existing destination unless `force` is set.
- Snapshot with `VACUUM INTO`, which gives a transactionally consistent copy
  of a live database. Write the snapshot to a temp file
  (`.bfm-snapshot-*.db`) in the source database's directory. Never write it to
  the destination directory, which may be cloud-synced and must never contain
  library plaintext, and never to the system temp directory, which may be too
  small. `VACUUM INTO` refuses to write to an existing file, so create the temp
  name and then delete it before vacuuming.
- Run `PRAGMA integrity_check` on the snapshot. Anything other than `ok` is an
  error.
- Encrypt with age in scrypt passphrase mode, using the default work factor
  (about one second). Tests lower the work factor so they stay fast.
- Write to `<dest>.part`, sync it, then rename it into place. An interrupted
  backup never leaves a file that looks complete. The `.part` file is removed
  in every case.
- Delete the plaintext snapshot in every case.
- Return `{ dest_path, plaintext_bytes, encrypted_bytes }`.

### 6.2 Restore backup

- Require a source and a non-empty passphrase. The destination defaults to
  `./fonts.db`.
- Check whether the destination exists before decrypting, so a refusal costs
  nothing. Without `force`, refuse.
- Decrypt into a temp file (`.bfm-restore-*.db`) in the destination's
  directory, so installing it is an atomic rename. A wrong passphrase, and a
  corrupted stream, both produce "incorrect passphrase or corrupted backup".
- Run `PRAGMA integrity_check` on the decrypted file.
- Open the decrypted file through the normal open path, which runs
  migrations. This validates the schema and migrates an older snapshot
  forward. Record whether a migration ran. This happens before the current
  library is displaced, so a snapshot with an incompatible schema leaves the
  current library intact (`TestRestoreInvalidSchemaPreservesDestination`).
- Displace the current library: delete any old `.bak`, then rename the
  database to `<db>.bak`.
- Delete the destination's `-journal`, `-wal` and `-shm` sidecars. A stale
  journal replayed against the restored database is a real corruption path
  (`TestRestoreRemovesStaleJournal`).
- Rename the temp file into place.
- Return `{ dest_path, backed_up_to, bytes, migrated }`.

### 6.3 Passphrase handling

- Backup asks for the passphrase twice and requires the entries to match and
  be non-empty. Restore asks once.
- Passphrase buffers are zeroed after use (Go uses `clear(secret)`). Password fields are blanked as soon as the
  dialog closes, whether it was confirmed or cancelled. In Rust, use
  `zeroize`/`secrecy`.
- There is no passphrase recovery, and every UI says so.

## 7. Front-end features

### 7.1 Desktop app (Fyne → GPUI)

This is the main target. The GPUI app needs at least the following.

**Window and launch**

- Window title: "Bevan's Font Manager". Initial size 1120×760. App icon.
- `-db <path>` flag. The default is `./fonts.db`, relative to the working
  directory, as in the Go app. The window shows the absolute library path.
- If the database fails to open at startup, show an error window and quit
  when it is dismissed.
- Windows: no console window. Release builds use the GUI subsystem. A console
  build calls `FreeConsole` for its own process only and never hides a
  terminal shared with the parent shell. In Rust,
  `#![windows_subsystem = "windows"]` covers this; embed the icon with
  `winres` or `embed-resource`.

**Layout**

- Toolbar: Import font, Import folder, Check installed, Refresh, Export
  backup, Import backup. A second row has Install filtered and Install entire
  library.
- Split view, about 36% / 64%.
- Left side:
  - Search field, placeholder "Search family, style or PostScript name".
  - Scope selector: All fonts / Installed / Not installed.
  - Count: "N of M font faces".
  - Virtualised face list. Each row shows the family in bold, then
    `Subfamily · FORMAT · <state>`, where state is "Not checked", "Installed"
    or "Not installed".
- Right side:
  - Title `Family · Subfamily`.
  - Metadata line `PostScriptName · FORMAT · file N · face I`.
  - Scrollable specimen.
  - Multi-line preview text, default "The quick brown fox\njumps over the lazy
    dog.\n0123456789 & @ # ! ?".
  - Size slider, 16–96 px, step 1, default 40, with a "N px" label.
  - Buttons: Install font file and Delete from library.
- Footer: progress indicator, wrapping status line, library path.

**Filtering** (`filterRows`)

- Case-insensitive substring match on the joined string
  `family subfamily fullname postscript format`. The query is trimmed first.
  The desktop search also matches format; the TUI filter does not.
- Scope Installed or Not installed keeps only rows whose state is known and
  matches. An unscanned row is hidden by both scopes.
- Choosing a non-All scope before any scan has run starts a scan
  automatically.
- Re-filtering keeps the current selection if it is still visible. Otherwise
  it selects the first visible row. Empty states:
  - Empty library: "Build a font collection", with the hint "Import a font or
    folder, or drop files into this window. TTF, OTF, TTC and OTC are
    supported."
  - No matches: "No matching fonts", with "Change the search or installed
    filter."

**Specimen**

- Loading a face's bytes happens off the UI thread under the read lock
  (section 7.1, concurrency).
- A `preview_version` counter is incremented on every selection change. A
  load that finishes after the selection has changed is discarded.
- Each line of the preview text is drawn at the chosen size.
- If loading fails, show "Preview unavailable: <err>".
- The Fyne resource name is a hash of the face bytes, not its ID. After a
  restore, the same IDs refer to different fonts, and an ID-keyed cache would
  show stale specimens. The GPUI specimen must also be keyed on content: the
  synthetic family name in section 9.1 is derived from the hash of the face
  bytes.
- Section 9.1 explains how a face is loaded into GPUI and drawn.

**Actions**

- Import font: a file picker filtered to `.ttf .otf .ttc .otc`.
- Import folder: a folder picker.
- Drag and drop of files and folders onto the window, ignored while busy.
  Each dropped path is imported as a folder or a file as appropriate.
- Import summary: "Imported N files; skipped N duplicates; N errors." The
  library reloads afterwards and the installed state is reset.
- Check installed: runs the scan. Summary: "Checked N faces; N system files
  unreadable."
- Install font file (selection): confirmation "Install all N faces in file F
  into the system's per-user font folder?". This installs every face of the
  file.
- Install filtered: installs only the visible `FontID`s, including individual
  collection faces. The confirmation says that already installed faces will be
  skipped and other faces in a collection will not be installed. It is
  disabled when nothing is visible.
- Install entire library: confirmation, then `install_all_uninstalled`.
- After any install, the faces in `installed` and `already_installed` are
  marked installed without a rescan. Summary: "Installed N faces; N already
  installed; N errors."
- Delete from library: confirmation "Remove file F and all N linked faces
  from the library? This cannot be undone. Installed system fonts remain
  installed."
- Failure lists are shown in a dialog capped at 20 lines plus "...and N more
  errors". The full count is in the status line.
- Errors from an operation set the status to "Operation failed: …" and show
  an error dialog.

**Export backup**

- Go flow: choose a folder, then fill in a form with the filename (default
  `fonts-YYYY-MM-DD-HHMMSS.db.age`), the passphrase, the passphrase again,
  and the notice "Keep the passphrase safe. It cannot be recovered. Existing
  files will not be overwritten." The last point in this list explains why
  the port can use a save dialog instead.
- Validation:
  - The filename must not be blank, `.` or `..`, and must not contain any of
    ``/ \ : * ? " < > |``.
  - The passphrase must not be empty.
  - The two passphrases must match. Changing the first field re-validates the
    second.
- Append `.age` if it is missing.
- Never overwrite: call create with `force = false`, and also refuse if
  `<path>.part` already exists.
- Fyne's save dialog opened and truncated a writer before its callback ran,
  which could destroy an existing backup. GPUI's
  `cx.prompt_for_new_path(dir, suggested_name)` only returns a `PathBuf`, so
  a native save dialog is safe here (checked in gpui-pre 0.3.11). The native
  dialog may still ask "replace?". Even if the user confirms, the backup
  still refuses the existing file. The passphrase form then holds only the
  passphrase fields and the notice.

**Import backup**

- A file picker filtered to `.age`, then a form with the passphrase and the
  notice: the backup replaces the library and does not merge with it; the
  current database is kept as `<db>.bak`; any previous `.bak` is replaced;
  installed system fonts are unchanged. The confirm button reads "Replace
  library".
- Sequence:
  1. Clear the selection.
  2. Take the exclusive lock, so specimen readers finish first.
  3. Close the connection.
  4. Restore with `force = true`.
  5. Reopen the database whatever happened. After a wrong passphrase, the
     original library must stay usable.
  6. Only reopen if the file exists, so a failed file swap never silently
     creates an empty library.
  7. Reload the rows, reset the search, the scope and the installed state.
- Restore errors and reopen errors are reported together.
- On success: "Backup imported. Previous library saved to <bak>".

**Concurrency** (the `run` helper)

- Only one library operation runs at a time. While it runs, the action
  buttons and the scope selector are disabled and the progress indicator
  spins. The selection buttons are also disabled while busy or when nothing
  is selected.
- Library work takes an exclusive (write) lock on the database handle.
  Specimen loads take a shared (read) lock. Restore relies on this to wait for
  readers before it replaces the connection.
- Results are applied on the UI thread (`fyne.Do`; in GPUI, `cx.spawn` and
  `update`).
- A cancellation token is cancelled when the window closes. Work that
  finishes afterwards is discarded. On close, wait for workers to finish, then
  close the connection.
- In Rust, the shared handle could be `Arc<RwLock<Option<Connection>>>`, or a
  dedicated database thread that receives messages. `rusqlite::Connection` is
  `Send` but not `Sync`.

### 7.2 TUI (not ported)

`bfm ui` is dropped. Two of its behaviours are worth keeping in the desktop
app:

- **Multi-selection by file.** Space toggles a file, `a` toggles every
  filtered row, and the selection survives filter changes. With nothing
  selected, the cursor row is the target. The Fyne app has single selection
  only. Multi-selection for install and delete is a candidate addition, not a
  parity requirement.
- **Centred scrolling** (commits `48e4f09`, `82b8de7`). The TUI keeps the
  cursor in the middle of the list, like Vim's `scrolloff=9999`, when moving
  with the keyboard. If the GPUI list supports keyboard navigation, consider
  the same behaviour.

### 7.3 CLI (not ported)

`bfm` is dropped. As a result:

- Backup and restore exist only in the desktop app. The CLI's `--force`
  overwrite has no GUI equivalent: export never overwrites, and import always
  replaces the library and keeps a `.bak`.
- The `-db <path>` flag on the desktop app is the only way to choose a
  library.
- The library operations stay separate from the UI, in a crate or module
  that tests can drive without a window. In Go, the CLI tests
  (`cmd/bfm/main_test.go`) covered init, import, list, delete, install,
  install-all, backup and restore end to end. Those cases move to tests of
  the library layer.

## 8. Scope of the port

Decided on 2026-11-28:

| Area | Decision |
|---|---|
| Core library: schema, parsing, import, list, delete, face extraction, installed-font scan, install, OS registration, backup and restore | Port in full |
| GPUI desktop app with feature parity to section 7.1 | Port in full |
| Reading existing `fonts.db` libraries and `.db.age` backups | Required (section 2.3) |
| CLI | Dropped |
| TUI | Dropped |
| Browser preview server | Dropped. `extract_face` stays, because install and the specimen need it |
| Unused `SearchFonts` query | Dropped |

## 9. Challenges from the commit history

These are the problems that took commits to resolve, or design decisions that
are easy to undo by accident.

1. **Name identity is fragile.** Different tools report different names for
   the same font. v1 uses normalised family plus subfamily for dedupe and
   install matching. It keeps every raw record and the PostScript name for a
   future, stronger matching scheme. Do not switch to a display name as the
   key.
2. **Typographic names (16/17) beat legacy names (1/2) unconditionally**
   (commit `823eab3`). Otherwise families such as "Foo Black" split into
   separate families.
3. **Broken webfont conversions** write `"false"` and similar literals into
   name tables (commit `823eab3`). Treat them as absent, fall back to the
   other name ID, and reject the file with a specific message only when no
   real name remains.
4. **Collections need special handling everywhere.** Import is all or
   nothing, deletion is per file, install can target single faces, and faces
   must be extracted to standalone sfnt files with a correct
   `checkSumAdjustment` (commit `d7ee2b1`).
5. **Writing the file is not enough to install a font on Windows**
   (commit `dc81aa2`). A per-user registry value is needed, followed by
   `AddFontResourceW` and a `WM_FONTCHANGE` broadcast.
6. **The registry value must hold the absolute path** (commit `f0b5183`). A
   bare filename resolves to `%WINDIR%\Fonts`, and DirectWrite-based apps do
   not see the font.
7. **Tests must not touch real OS state**: the registry, the real font
   directories, or process-wide font locks. Inject the registration step and
   the font locations. macOS CI once failed because a test assumed the Linux
   XDG layout (commit `400d8da`).
8. **The installed-font scan is expensive.** Run it only on demand, cache the
   result for the session, update it after installs without rescanning, and
   reset it after import, reload or restore.
9. **Backup safety:**
   - Snapshot with `VACUUM INTO`; copying the file directly is not safe.
   - Never let plaintext reach the destination directory.
   - Write to `.part` and rename.
   - Run an integrity check before encrypting and after decrypting.
   - Validate and migrate before displacing the current library.
   - Remove journal sidecars before restoring.
   - Never overwrite a file without explicit force.
10. **GUI restore and connection lifetime.** Wait for readers, close the
    connection, swap the file, and always reopen the original library on
    failure. Never create an empty library by accident.
11. **Stale specimens after restore.** Database IDs are reused across
    libraries, so any font cache must be keyed on content.
12. **Save dialogs can truncate files.** Fyne's save dialog opens a writer
    before its callback runs, so the Go app picks a folder and then asks for
    a filename. GPUI's `prompt_for_new_path` returns only a path, so the port
    can use a save dialog (section 7.1). Export must still refuse an existing
    file.
13. **Size of the library.** Never load BLOBs for the list. Virtualise the
    list. The browser preview needed `content-visibility` and lazy work to
    stay responsive (commit `9469354`). In GPUI, fonts loaded for previews
    cannot be removed (section 9.1).
14. **Windows GUI builds.** Getting a console-free executable needed explicit
    linker flags, plus a check that the PE subsystem is 2 (GUI). Cross-compiling
    the Windows desktop build from Linux cut release time from about 9 minutes
    to about 2 (commit `da5f923`). The equivalent decision for Rust is whether
    to build GPUI for Windows natively or cross-compile it.
15. **Repository hygiene.** On Windows checkout, `CLAUDE.md` as a symlink blob
    whose content was text rather than a path failed with "Filename too long"
    (commit `400d8da`). If the new repo uses an `AGENTS.md` → `CLAUDE.md`
    symlink, create it as a real symlink.

### 9.1 Loading library fonts into GPUI (verified)

The findings below come from reading the GPUI source in insula's cargo
registry: `gpui-kit 0.9.0`, which pins `gpui-pre 0.3.11` (a Zed snapshot) and
`gpui-component 0.9.0`. They were not tested in a running app.

**What GPUI provides.**

- `cx.text_system().add_fonts(Vec<Cow<'static, [u8]>>)` registers font bytes
  at runtime. After that, text styled with `.font_family(name)` uses the
  registered font.
- Text is drawn by `Font { family, weight, style, features, fallbacks }`
  only. A render call cannot take a `FontId` or bytes. The family name
  therefore has to identify one face, with nothing ambiguous.
- No backend has a way to remove a font. `PlatformTextSystem` has
  `add_fonts`, `all_font_names` and `font_id`, and nothing that unloads.
- When a family cannot be found, `resolve_font` falls back to the default
  font stack without an error and logs `failed to load font`.

**How each backend resolves a family.**

| | Windows (DirectWrite, `gpui-pre-windows`) | Linux (cosmic-text, `gpui-pre-wgpu`) | macOS (Core Text, `gpui-pre-apple`) |
|---|---|---|---|
| Added bytes held | Copied by `CreateInMemoryFontFileReference`. One builder is shared and accumulates; every `add_fonts` call rebuilds the whole custom font set | `Arc` in fontdb | `Arc` in font-kit `MemSource` |
| Search order | Custom collection, then system | One fontdb holds system and added faces together, and the best weight/style match wins | Memory source, then system |
| Platform cache cleared by `add_fonts` | No (`font_to_font_id`) | Yes | No (`font_selections`, `font_ids_by_font_key`) |
| Faces skipped | None | None | Faces with no `m` glyph, faces with no PostScript name, faces with unreadable traits |

**What this means for the specimen.**

1. **Real family names do not work.** On Linux, a library face that is also
   installed resolves against the system copy just as readily as the
   library copy. Installed library fonts are exactly this case, and the
   installed copy may be a different version. On Windows and macOS, a family
   resolved once is cached for the life of the process, even after more
   fonts are added. Two library faces with the same family and style would
   also be ambiguous on every platform.
2. **Fix: rename each face before loading it.** Take the standalone face
   bytes (section 4.6). Rewrite its `name` table so IDs 1 and 16 become a
   synthetic family that no other face can have, for example
   `bfm-<first 16 hex chars of SHA-256 of the face bytes>`. Set IDs 2 and 17
   to `Regular`, ID 4 to the same name, and ID 6 to a PostScript-safe form of
   it. Write Windows (3/1/0x409) and Mac (1/0/0) records. Recompute the
   `name` table checksum and `head.checkSumAdjustment`. The directory-rebuild
   code from `fontpack` can be extended to replace one table. This is the
   GPUI version of the browser preview's `bfm-face-<file>-<index>`. Basing the
   name on a content hash also covers the restore problem in section 9,
   item 11.
3. **Request the face's own weight and style.** Read the weight from
   `OS/2.usWeightClass` and italic from `fsSelection` bit 0, and set them on
   the `Font`. Each synthetic family has exactly one face, so asking for its
   own weight and style avoids any simulated bold or oblique.
4. **Load before drawing.** Call `add_fonts` before any frame uses the
   synthetic family. Otherwise the Windows and macOS caches never recover
   from a family that resolved to the fallback font.
5. **Load each face once per process.** Keep a set of loaded content hashes.
   Memory only grows, because fonts cannot be removed. The worst case is
   roughly the size of the font BLOBs (about 270 MB) if every face is opened
   in one session. On Windows each `add_fonts` call also rebuilds the font
   set from everything added so far. Both costs are acceptable for one
   preview at a time. If they turn out not to be, the options are a session
   cap with a "restart to preview more" message, or rendering specimens to
   images with `swash` or `skrifa` instead of the GPUI text system.
6. **Detect a silent fallback.** After loading, check that
   `get_font_for_id(resolve_font(&font))` returns the synthetic family. If it
   returns something else, show "Preview unavailable" rather than a specimen
   drawn in the fallback font. On macOS this will happen for symbol and icon
   fonts with no `m` glyph. Renaming handles the missing-PostScript-name case.
7. **Collections.** All three backends would accept collection bytes, but the
   specimen always loads extracted, renamed single faces.
8. **Thread.** `add_fonts` takes the text system's write lock. Do the
   extraction and renaming on a background executor, then call `add_fonts`
   and update the view on the foreground.

These points should be confirmed with a small GPUI prototype before the full
app is built. Load two faces with the same real family, one of them also
installed on the system, and check that each specimen draws its own face on
Windows. Then repeat on macOS and Linux.

### 9.2 Widgets and platform APIs (checked)

These were checked in `gpui-component 0.9.0` and `gpui-pre 0.3.11`.

| Need | Available |
|---|---|
| Virtualised face list | `list`, `virtual_list`, `table` |
| Search field, password fields | `input` (`mask_toggle`, `ContentType::Password`/`NewPassword`) |
| Multi-line preview text | `input/textarea` |
| Size slider | `slider` |
| Scope selector | `select` |
| Confirmations and forms | `dialog`, `alert_dialog`, `form` |
| Progress, status | `progress`, `spinner`, `status_bar`, `notification` |
| Open file or folder | `cx.prompt_for_paths(PathPromptOptions { files, directories, multiple, prompt })`. It has no extension filter, so unsupported files are rejected after they are picked |
| Save backup | `cx.prompt_for_new_path(dir, suggested_name)`, which returns a path only |
| Drag and drop of files | `ExternalPaths` and `div().on_drop::<ExternalPaths>(..)` |

insula (`~/Documents/insula/docs/gpui-stack.md`) already records how to pin
this stack, the import paths, the vendored documentation and known pitfalls.
Reuse it instead of rediscovering them.

## 10. Test fixtures and coverage to carry over

Fixtures are in `testdata/fonts`. They are generated by
`testdata/fonts/genfixtures/main.go` from Go Regular and Go Bold, which are
under a BSD-style licence. Copy the binary files and their README into the
Rust repo; there is no need to port the generator.

| Fixture | Purpose |
|---|---|
| `go-regular.ttf` | Single TTF face |
| `go-regular.otf` | `.otf` extension path; TrueType outlines |
| `go-regular-bold.ttc` | 2-face collection (Regular, Bold) |
| `missing-subfamily.ttf` | Name ID 2 zeroed; subfamily defaults to `Regular` |
| `missing-family.ttf` | Name ID 1 zeroed; file rejected |
| `conflicting-collection.ttc` | Two Go Regular faces; duplicate within the file |
| `sentinel-family-with-typographic.ttf` | IDs 1/4/6 = `"false"`, ID 16 = `Anton`; imports as `Anton` |
| `sentinel-family-without-typographic.ttf` | Same without ID 16; rejected with the placeholder message |
| `typographic-family-precedence.ttf` | ID 1/2 `Foo Black`/`Regular` vs 16/17 `Foo`/`Black`; expects `Foo`/`Black` |

Behaviours the Go tests check, which the port should test as well:

- **Database:** migrations on an empty database; list queries never select
  `data`.
- **Import:**
  - TTF, OTF and TTC store the correct numbers of files and faces.
  - Raw names are kept alongside the canonical fields.
  - A duplicate SHA-256 is rejected, and so is a duplicate logical face.
  - A conflicting collection is rejected as a whole and leaves no BLOB.
  - A failed insert rolls back everything.
- **Folder import:**
  - Imports nested folders.
  - Skips non-font files.
  - Records a corrupt file and keeps going.
  - Skips duplicate files and duplicate faces across files.
  - Rejects a root that is missing or is a file.
  - Returns an empty result for an empty folder.
  - Stops on cancellation.
- **Delete:** removes the file, its faces and its names; records missing IDs.
- **Extraction:** both faces of a TTC round-trip as valid standalone fonts;
  a missing file and an invalid database are handled.
- **Scan:**
  - Finds and normalises the fixtures.
  - Skips non-font files and missing directories.
  - Records a corrupt font and keeps going.
  - Stops on cancellation.
  - The per-OS location tables are correct, including the `XDG_DATA_HOME` and
    `SystemRoot` fallbacks.
- **Install:**
  - Writes to the install directory.
  - A registration failure is recorded in `failed`.
  - An already installed face is skipped.
  - Reinstalling overwrites instead of duplicating.
  - Each face of a collection is written.
  - A filtered collection face installs on its own.
  - A missing file is recorded.
  - The Windows kind suffix is correct.
- **Backup:**
  - Round trip.
  - The output is actually encrypted.
  - A wrong passphrase is reported.
  - Overwrite is refused without force, for both backup and restore.
  - A stale journal is removed.
  - No working files are left behind.
  - An invalid schema leaves the destination intact.
- **Desktop:**
  - Filter logic.
  - Library window: collection specimens, search, selection, duplicate
    import.
  - Backup UI round trip.
  - Wrong passphrase.
  - Overwrite protection.

  The Go suite runs these headless through Fyne's test driver; check what
  GPUI's `TestAppContext` can do.

## 11. Build and release (reference only)

- **CI:** a matrix of Ubuntu, macOS and Windows runs build, vet and test.
  Linting checks formatting, verifies dependencies and runs golangci-lint. The
  Rust equivalents are `fmt --check` and `clippy -D warnings`.
- **Release:** started manually with a `version` input matching
  `vMAJOR.MINOR.PATCH[-suffix]`; a hyphenated version is a prerelease. It
  refuses a version whose tag already exists. It builds Windows x64 (a ZIP,
  cross-compiled from Linux with MinGW) and macOS arm64 (a tar.gz containing
  the standalone binary and `Bevan's Font Manager.app` with an ICNS icon).
  `SHA256SUMS.txt` is published with them. The tag and the release are created
  only after both builds succeed. Only the desktop executable ships. Binaries
  are not signed or notarised.
- **Icons:** the source is `internal/desktop/assets/icon.svg`. PNG, ICO, ICNS
  and Windows `.syso` resources are generated from it and committed, so
  ordinary builds need no icon tools.
