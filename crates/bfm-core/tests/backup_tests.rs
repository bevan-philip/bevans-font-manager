use std::path::Path;

use bfm_core::SecretString;
use bfm_core::backup::{self, BackupError, Overwrite, WorkFactor};
use bfm_core::db;
use bfm_core::library;

use crate::common::{TestLibrary, fixture_path};

/// Low enough to keep the suite fast.
const FAST: WorkFactor = WorkFactor::Fixed(10);

fn passphrase(value: &str) -> SecretString {
    SecretString::from(value.to_string())
}

fn library_with_font() -> TestLibrary {
    let mut lib = TestLibrary::new();
    library::import_file(lib.db.conn_mut(), &fixture_path("go-regular-bold.ttc")).unwrap();
    lib
}

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn backup_and_restore_round_trip() {
    let lib = library_with_font();
    let out = tempfile::tempdir().unwrap();
    let archive = out.path().join("fonts.db.age");
    let created = backup::create(
        &lib.db,
        &archive,
        &passphrase("secret"),
        Overwrite::Refuse,
        FAST,
    )
    .unwrap();
    assert!(created.plaintext_bytes > 0);
    assert!(created.encrypted_bytes > created.plaintext_bytes);
    // No working files are left in either folder. The library is still open,
    // so its WAL and shared-memory files are there.
    assert_eq!(entries(out.path()), ["fonts.db.age"]);
    assert_eq!(
        entries(lib.dir.path()),
        ["fonts.db", "fonts.db-shm", "fonts.db-wal"]
    );

    let restore_dir = tempfile::tempdir().unwrap();
    let dest = restore_dir.path().join("restored.db");
    let restored =
        backup::restore(&archive, &dest, &passphrase("secret"), Overwrite::Refuse).unwrap();
    assert_eq!(restored.backed_up_to, None);
    assert!(!restored.migrated);
    assert_eq!(entries(restore_dir.path()), ["restored.db"]);
    let reopened = db::open(&dest).unwrap().database;
    assert_eq!(library::list_fonts(reopened.conn()).unwrap().len(), 2);
}

#[test]
fn the_output_is_encrypted() {
    let lib = library_with_font();
    let out = tempfile::tempdir().unwrap();
    let archive = out.path().join("b.age");
    backup::create(
        &lib.db,
        &archive,
        &passphrase("secret"),
        Overwrite::Refuse,
        FAST,
    )
    .unwrap();
    let bytes = std::fs::read(&archive).unwrap();
    assert!(bytes.starts_with(b"age-encryption.org/v1\n-> scrypt "));
    assert!(!bytes.windows(15).any(|w| w == b"SQLite format 3"));
    assert!(!bytes.windows(14).any(|w| w == b"go-regular-bol"));
}

#[test]
fn a_wrong_passphrase_is_reported_and_changes_nothing() {
    let lib = library_with_font();
    let out = tempfile::tempdir().unwrap();
    let archive = out.path().join("b.age");
    backup::create(
        &lib.db,
        &archive,
        &passphrase("right"),
        Overwrite::Refuse,
        FAST,
    )
    .unwrap();
    let dest = out.path().join("library.db");
    std::fs::write(&dest, "original").unwrap();
    let error =
        backup::restore(&archive, &dest, &passphrase("wrong"), Overwrite::Force).unwrap_err();
    assert!(matches!(error, BackupError::WrongPassphraseOrCorrupt));
    assert_eq!(
        error.to_string(),
        "incorrect passphrase or corrupted backup"
    );
    assert_eq!(std::fs::read(&dest).unwrap(), b"original");
    assert_eq!(entries(out.path()), ["b.age", "library.db"]);
}

#[test]
fn a_corrupted_stream_is_reported() {
    let lib = library_with_font();
    let out = tempfile::tempdir().unwrap();
    let archive = out.path().join("b.age");
    backup::create(&lib.db, &archive, &passphrase("p"), Overwrite::Refuse, FAST).unwrap();
    let mut bytes = std::fs::read(&archive).unwrap();
    let last = bytes.len() - 10;
    bytes[last] ^= 0xFF;
    std::fs::write(&archive, bytes).unwrap();
    let dest = out.path().join("library.db");
    let error = backup::restore(&archive, &dest, &passphrase("p"), Overwrite::Refuse).unwrap_err();
    assert!(
        matches!(error, BackupError::WrongPassphraseOrCorrupt),
        "{error}"
    );
    assert_eq!(entries(out.path()), ["b.age"]);
}

#[test]
fn overwrite_is_refused_without_force() {
    let lib = library_with_font();
    let out = tempfile::tempdir().unwrap();
    let archive = out.path().join("b.age");
    std::fs::write(&archive, "precious").unwrap();
    let error =
        backup::create(&lib.db, &archive, &passphrase("p"), Overwrite::Refuse, FAST).unwrap_err();
    assert!(matches!(error, BackupError::DestinationExists(_)));
    assert_eq!(std::fs::read(&archive).unwrap(), b"precious");

    let fresh = out.path().join("fresh.age");
    backup::create(&lib.db, &fresh, &passphrase("p"), Overwrite::Refuse, FAST).unwrap();
    let dest = out.path().join("library.db");
    std::fs::write(&dest, "original").unwrap();
    let error = backup::restore(&fresh, &dest, &passphrase("p"), Overwrite::Refuse).unwrap_err();
    assert!(matches!(error, BackupError::DestinationExists(_)));
    assert_eq!(std::fs::read(&dest).unwrap(), b"original");
}

#[test]
fn an_existing_part_file_is_never_truncated() {
    let lib = library_with_font();
    let out = tempfile::tempdir().unwrap();
    let archive = out.path().join("b.age");
    std::fs::write(out.path().join("b.age.part"), "someone else's").unwrap();
    let error =
        backup::create(&lib.db, &archive, &passphrase("p"), Overwrite::Refuse, FAST).unwrap_err();
    assert!(matches!(error, BackupError::PartExists(_)));
    assert_eq!(
        std::fs::read(out.path().join("b.age.part")).unwrap(),
        b"someone else's"
    );
}

#[test]
fn force_restore_keeps_a_bak_and_removes_a_stale_journal() {
    let lib = library_with_font();
    let out = tempfile::tempdir().unwrap();
    let archive = out.path().join("b.age");
    backup::create(&lib.db, &archive, &passphrase("p"), Overwrite::Refuse, FAST).unwrap();

    let dest = out.path().join("fonts.db");
    std::fs::write(&dest, "original").unwrap();
    std::fs::write(out.path().join("fonts.db.bak"), "older bak").unwrap();
    std::fs::write(out.path().join("fonts.db-journal"), "stale journal").unwrap();
    let restored = backup::restore(&archive, &dest, &passphrase("p"), Overwrite::Force).unwrap();
    assert_eq!(restored.backed_up_to, Some(out.path().join("fonts.db.bak")));
    assert_eq!(
        std::fs::read(out.path().join("fonts.db.bak")).unwrap(),
        b"original"
    );
    assert_eq!(entries(out.path()), ["b.age", "fonts.db", "fonts.db.bak"]);
    let reopened = db::open(&dest).unwrap().database;
    assert_eq!(library::list_fonts(reopened.conn()).unwrap().len(), 2);
}

#[test]
fn an_invalid_schema_leaves_the_destination_intact() {
    let lib = TestLibrary::new();
    lib.db
        .conn()
        .pragma_update(None, "user_version", 7)
        .unwrap();
    let out = tempfile::tempdir().unwrap();
    let archive = out.path().join("newer.age");
    backup::create(&lib.db, &archive, &passphrase("p"), Overwrite::Refuse, FAST).unwrap();
    let dest = out.path().join("original.db");
    std::fs::write(&dest, "original library contents").unwrap();
    let error = backup::restore(&archive, &dest, &passphrase("p"), Overwrite::Force).unwrap_err();
    assert!(
        matches!(error, BackupError::Db(db::DbError::UnknownVersion(7))),
        "{error}"
    );
    assert_eq!(std::fs::read(&dest).unwrap(), b"original library contents");
    assert_eq!(entries(out.path()), ["newer.age", "original.db"]);
}

#[test]
fn an_older_snapshot_is_migrated_forward() {
    // A snapshot from before the first migration: no tables, version 0.
    let lib = TestLibrary::new();
    lib.db
        .conn()
        .execute_batch(
            "DROP TABLE font_names; DROP TABLE font_file_faces; DROP TABLE fonts;
             DROP TABLE font_files; PRAGMA user_version = 0;",
        )
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("old.age");
    backup::create(&lib.db, &archive, &passphrase("p"), Overwrite::Refuse, FAST).unwrap();
    let restored = backup::restore(
        &archive,
        &dir.path().join("new.db"),
        &passphrase("p"),
        Overwrite::Refuse,
    )
    .unwrap();
    assert!(restored.migrated);
}

#[test]
fn empty_passphrases_are_refused() {
    let lib = TestLibrary::new();
    let out = tempfile::tempdir().unwrap();
    let error = backup::create(
        &lib.db,
        &out.path().join("a.age"),
        &passphrase(""),
        Overwrite::Refuse,
        FAST,
    )
    .unwrap_err();
    assert!(matches!(error, BackupError::NoPassphrase));
}
