# Bevan's Font Manager (Rust)

A port of `bevans-font-manager` to Rust with a GPUI desktop app. The behaviour
it reproduces is described in `rust-port-feature-guide.md`.

## Layout

- `crates/bfm-core`: everything except the user interface. It has no GPUI
  dependency, and tests drive it directly.
  - `db`: opening the database and running migrations. Migration state is kept
    in golang-migrate's `schema_migrations` table, so libraries and backups
    made by the Go app open without conversion.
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
    filtering, messages and form validation.
  - `worker`: the shared database handle and worker threads.
  - `specimen`: loading library faces into GPUI's text system.
  - `app`: the library window. `passphrase`: the backup passphrase form.
  - `appearance`: the light and dark setting and where it is saved.
- `testdata/fonts`: the fixtures from the Go repository.

## Commands

```sh
cargo run -p bfm-desktop -- -db path/to/fonts.db   # default ./fonts.db
cargo test --workspace
cargo clippy --workspace --all-targets
cargo fmt --check
cargo build --release -p bfm-desktop               # Windows: GUI subsystem
```

## Differences from the Go app

- The database handle is a mutex, not a read/write lock, because
  `rusqlite::Connection` is not `Sync`. Specimen loads and library work were
  already serialised by the Go app's single connection, so the behaviour is
  the same.
- Folder import and the system scan record an unreadable directory entry in
  the file errors and carry on. The Go walk stopped at the first one.
- A face is accepted when `read-fonts` can read its `head`, `maxp` and `cmap`
  tables. Go's `sfnt` parser was stricter in some places (for example
  bitmap-only fonts), so the installed scan may count a few more system faces.
- The Go code fell back to the sfnt library's own name lookup when no raw
  record supplied a value. That lookup reads the same records in the same
  encodings as the raw reader, so the fallback is not needed.
- A `<backup>.part` file that already exists is never truncated: export fails
  instead.
- Export uses the native save dialog, which returns only a path (guide §7.1).
  Import accepts any picked file and rejects one without an `.age` extension,
  because GPUI's open dialog has no extension filter. Import font likewise
  rejects unsupported files after they are picked, and allows several files.
- The scope selector is a segmented button group rather than a drop-down.
- Up and Down move the selection in the face list and keep it centred, as the
  TUI did.
- The window has a System / Light / Dark appearance setting. It is saved in
  `bevans-font-manager/appearance` under `%APPDATA%` (Windows),
  `~/Library/Application Support` (macOS) or `$XDG_CONFIG_HOME`/`~/.config`,
  not in the library, so the schema stays the same as the Go app's.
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
