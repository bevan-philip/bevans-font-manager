# Bevan's Font Manager

A font library manager with a GPUI desktop app.

## Layout

- `crates/bfm-core`: everything except the user interface. It has no GPUI
  dependency, and tests drive it directly.
  - `db`: opening the database and running migrations. The schema version is
    SQLite's `user_version`. A migration is SQL, or SQL followed by a Rust
    backfill that reads the stored files (as for each face's weight, width
    and italic flag).
  - `fontparse`: file formats, the raw `name` reader (`read-fonts`), canonical
    name selection and normalisation.
  - `sfnt`: the collection header and table directory, face extraction, and
    the specimen rename.
  - `library`: import, folder import, list, delete and face bytes.
  - `sysfonts`: OS font locations, the installed-font scan and OS registration.
  - `install`: choosing install targets, planning, and writing files.
  - `backup`: age-encrypted backup and restore.
- `crates/bfm-desktop`: the GPUI app (binary `bfm-desktop`).
  - `model`: the pure UI state and text: scopes, install knowledge,
    filtering, grouping into families, the list's rows and selection,
    messages and form validation.
  - `worker`: the shared database handle and worker threads.
  - `specimen`: loading library faces into GPUI's text system.
  - `app`: the library window. `passphrase`: the backup passphrase form.
  - `appearance`: the light and dark setting and where it is saved.
- `testdata/fonts`: font fixtures for the tests.

## Commands

```sh
cargo run -p bfm-desktop -- -db path/to/fonts.db   # default ./fonts.db
cargo test --workspace
cargo clippy --workspace --all-targets
cargo fmt --check
cargo build --release -p bfm-desktop               # Windows: GUI subsystem
```

## Behaviour notes

- The database handle is a mutex, because `rusqlite::Connection` is not
  `Sync`. Specimen loads and library work are serialised through it.
- Folder import and the system scan record an unreadable directory entry in
  the file errors and carry on.
- A face is accepted when `read-fonts` can read its `head`, `maxp` and `cmap`
  tables.
- A `<backup>.part` file that already exists is never truncated: export fails
  instead.
- Export uses the native save dialog, which returns only a path. Import
  accepts any picked file and rejects one without an `.age` extension,
  because GPUI's open dialog has no extension filter. Import font likewise
  rejects unsupported files after they are picked, and allows several files.
- The list groups faces into families by typographic family name (name ID
  16, else 1), as Windows Settings does. Families are collapsed until
  expanded, and a family's faces are ordered by width, weight, then upright
  before italic. Selecting a family previews one line in each listed face,
  and its Install and Delete buttons act on the listed faces and their
  files. Search and the installed filter apply to faces; a family is listed
  when any of its faces is.
- Up and Down move the selection in the list and keep it centred. Right
  expands a family or steps into it; Left collapses it or steps out of a
  face to its family.
- The window has a System / Light / Dark appearance setting. It is saved in
  `bevans-font-manager/appearance` under `%APPDATA%` (Windows),
  `~/Library/Application Support` (macOS) or `$XDG_CONFIG_HOME`/`~/.config`,
  not in the library.
- The passphrase is held in a `SecretString`, which is zeroed when dropped.
  The text input widget keeps its own copy, which cannot be zeroed; the form
  blanks it as soon as the dialog closes.

## Verified by hand

On Windows 11, against a copy of the real 886-face library: the window, list
and counts, and the specimen of a face extracted from a 64-face OTC, drawn in
its own weight. The startup error window. Simulated input was not available,
so clicks, drag and drop, dialogs, install and the native file pickers were
not exercised by hand; the headless tests in `crates/bfm-desktop/tests` drive
import, search, selection, delete, backup and restore through the view.
macOS and Linux have not been run.
