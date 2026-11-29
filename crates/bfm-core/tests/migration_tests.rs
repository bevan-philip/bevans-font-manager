use bfm_core::db;
use bfm_core::library;

use crate::common::{TestLibrary, fixture_path};

fn weights(conn: &rusqlite::Connection) -> Vec<(String, u16)> {
    library::list_fonts(conn)
        .unwrap()
        .into_iter()
        .map(|row| (row.subfamily_name, row.style.weight))
        .collect()
}

#[test]
fn migrating_from_version_1_reads_styles_from_the_stored_files() {
    let mut lib = TestLibrary::new();
    library::import_file(lib.db.conn_mut(), &fixture_path("go-regular-bold.ttc")).unwrap();
    let path = lib.db.path().to_path_buf();
    // Back to the version 1 schema, as a library from before the migration.
    lib.db
        .conn()
        .execute_batch(
            "ALTER TABLE fonts DROP COLUMN weight;
             ALTER TABLE fonts DROP COLUMN width;
             ALTER TABLE fonts DROP COLUMN italic;
             PRAGMA user_version = 1;",
        )
        .unwrap();
    lib.db.close().unwrap();

    let reopened = db::open(&path).unwrap();
    assert!(reopened.migrated);
    assert_eq!(
        weights(reopened.database.conn()),
        [("Regular".to_string(), 400), ("Bold".to_string(), 600)]
    );
}
