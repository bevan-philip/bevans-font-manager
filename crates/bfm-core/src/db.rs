//! Opening the library database and running migrations.
//!
//! The schema version is SQLite's `user_version`: the number of migrations
//! applied, 0 for a new database. Each migration sets it in the same
//! transaction as its own changes, so a failed migration leaves both as they
//! were.

use std::path::{Path, PathBuf};
use std::time::Duration;

pub use rusqlite::Connection;
use rusqlite::{OpenFlags, Transaction};
use thiserror::Error;

use crate::fontparse;

/// The default library, relative to the working directory.
pub const DEFAULT_PATH: &str = "./fonts.db";

/// One schema change. Most are plain SQL; one that must derive values from
/// the stored font files runs SQL and then a Rust step in the same
/// transaction.
#[derive(Clone, Copy)]
enum Migration {
    Sql(&'static str),
    SqlThenBackfill(&'static str, fn(&Transaction<'_>) -> rusqlite::Result<()>),
}

/// Every migration, in order. Migration `n` (from 1) takes the schema from
/// version `n - 1` to `n`.
const MIGRATIONS: &[Migration] = &[
    Migration::Sql(include_str!("../migrations/0001_initial.sql")),
    Migration::SqlThenBackfill(
        include_str!("../migrations/0002_face_styles.sql"),
        backfill_face_styles,
    ),
];

#[derive(Debug, Error)]
pub enum DbError {
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error("database schema version {0} is newer than this app supports")]
    UnknownVersion(i64),
}

/// An open library database: one connection in WAL mode with foreign keys on.
#[derive(Debug)]
pub struct Database {
    conn: Connection,
    path: PathBuf,
}

/// The result of [`open`]: the database and whether a migration ran.
#[derive(Debug)]
pub struct Opened {
    pub database: Database,
    pub migrated: bool,
}

/// Opens (creating if needed) the database at `path` and applies pending
/// migrations. Every open goes through here, including restore's validation of
/// a decrypted snapshot.
pub fn open(path: &Path) -> Result<Opened, DbError> {
    let mut conn = Connection::open(path)?;
    configure(&conn)?;
    let migrated = migrate(&mut conn)?;
    // Recommended once on opening a long-lived connection: analyzes only the
    // tables that need it, with a bounded cost.
    conn.execute_batch("PRAGMA optimize = 0x10002")?;
    Ok(Opened {
        database: Database {
            conn,
            path: path.to_path_buf(),
        },
        migrated,
    })
}

/// Opens a second connection to the database at `path` that can only read. It
/// neither creates nor migrates, and in WAL mode it is not held up by a
/// writer: it sees the last commit from before it started reading.
pub fn open_reader(path: &Path) -> Result<Connection, DbError> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_URI,
    )?;
    conn.busy_timeout(BUSY_TIMEOUT)?;
    Ok(conn)
}

const BUSY_TIMEOUT: Duration = Duration::from_millis(5000);

/// Per-connection settings. WAL with `synchronous = NORMAL` makes a commit a
/// WAL append with no fsync; the WAL is synced at checkpoints. A crash cannot
/// corrupt the database, but a power loss can drop the last few commits.
///
/// The journal mode is stored in the file and persists; the others do not.
fn configure(conn: &Connection) -> Result<(), DbError> {
    conn.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get::<_, String>(0))?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.busy_timeout(BUSY_TIMEOUT)?;
    Ok(())
}

impl Database {
    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    pub fn conn_mut(&mut self) -> &mut Connection {
        &mut self.conn
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Runs `PRAGMA optimize`, then closes the connection, checkpointing and
    /// removing the WAL. The connection is closed even if optimizing fails;
    /// either error is reported. Dropping also closes it, without optimizing.
    pub fn close(self) -> Result<(), DbError> {
        let optimized = self.conn.execute_batch("PRAGMA optimize");
        self.conn.close().map_err(|(_, e)| DbError::Sqlite(e))?;
        Ok(optimized?)
    }
}

/// The migrations still to apply to a database at schema `version`, with the
/// version each one leaves it at. Pure.
fn pending(version: i64) -> Result<impl Iterator<Item = (i64, Migration)>, DbError> {
    let applied = usize::try_from(version)
        .ok()
        .filter(|&n| n <= MIGRATIONS.len())
        .ok_or(DbError::UnknownVersion(version))?;
    Ok((applied..MIGRATIONS.len()).map(|i| (i as i64 + 1, MIGRATIONS[i])))
}

/// Applies every pending migration, each in its own transaction together with
/// the version update. Returns whether any ran.
fn migrate(conn: &mut Connection) -> Result<bool, DbError> {
    let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let mut migrated = false;
    for (version, migration) in pending(version)? {
        let tx = conn.transaction()?;
        match migration {
            Migration::Sql(sql) => tx.execute_batch(sql)?,
            Migration::SqlThenBackfill(sql, backfill) => {
                tx.execute_batch(sql)?;
                backfill(&tx)?;
            }
        }
        tx.pragma_update(None, "user_version", version)?;
        tx.commit()?;
        migrated = true;
    }
    Ok(migrated)
}

/// Sets every face's style from its stored file, one file's bytes at a time.
fn backfill_face_styles(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    let files: Vec<i64> = tx
        .prepare("SELECT id FROM font_files ORDER BY id")?
        .query_map([], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    let mut faces = tx.prepare(sql::LIST_FONT_FILE_FACES_BY_FILE_ID)?;
    let mut update = tx.prepare(sql::SET_FONT_STYLE)?;
    for file in files {
        let data: Vec<u8> = tx.query_row(sql::GET_FONT_FILE_DATA, [file], |row| row.get(0))?;
        let file_faces: Vec<(i64, u32)> = faces
            .query_map([file], |row| Ok((row.get(1)?, row.get(2)?)))?
            .collect::<Result<_, _>>()?;
        for (font, index) in file_faces {
            let style = fontparse::face_style_at(&data, index);
            update.execute((style.weight, style.width, style.italic, font))?;
        }
    }
    Ok(())
}

/// The SQL of every query. Kept in one place so the lazy-BLOB test can
/// check that no list or search query selects `font_files.data`.
pub mod sql {
    /// Families in name order; within one, faces by width, weight, then
    /// upright before italic.
    pub const LIST_FONTS: &str = "
        SELECT fonts.id, fonts.family_name, fonts.subfamily_name, fonts.full_name,
               fonts.postscript_name, font_files.id, font_files.format,
               font_file_faces.collection_index, fonts.weight, fonts.width, fonts.italic,
               font_files.sha256
        FROM fonts
        JOIN font_file_faces ON font_file_faces.font_id = fonts.id
        JOIN font_files ON font_files.id = font_file_faces.font_file_id
        ORDER BY fonts.normalized_family_name, fonts.width, fonts.weight, fonts.italic,
                 fonts.normalized_subfamily_name, fonts.id";

    pub const GET_FONT_FILE: &str = "
        SELECT id, sha256, original_filename, format, byte_size, face_count, imported_at
        FROM font_files WHERE id = ?1";

    pub const GET_FONT_FILE_BY_SHA256: &str = "SELECT id FROM font_files WHERE sha256 = ?1";

    pub const GET_FONT_FILE_ID: &str = "SELECT id FROM font_files WHERE id = ?1";

    pub const GET_FONT_FILE_DATA: &str = "SELECT data FROM font_files WHERE id = ?1";

    pub const DELETE_FONT_FILE: &str = "DELETE FROM font_files WHERE id = ?1";

    pub const GET_FONT_BY_NORMALIZED_NAMES: &str = "
        SELECT id FROM fonts
        WHERE normalized_family_name = ?1 AND normalized_subfamily_name = ?2";

    pub const CREATE_FONT_FILE: &str = "
        INSERT INTO font_files (sha256, original_filename, format, byte_size, face_count, data)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6) RETURNING id";

    pub const CREATE_FONT: &str = "
        INSERT INTO fonts (family_name, subfamily_name, full_name, postscript_name,
                           normalized_family_name, normalized_subfamily_name,
                           normalized_full_name, normalized_postscript_name,
                           version, manufacturer, designer, license, description,
                           weight, width, italic)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
        RETURNING id";

    pub const SET_FONT_STYLE: &str =
        "UPDATE fonts SET weight = ?1, width = ?2, italic = ?3 WHERE id = ?4";

    pub const CREATE_FONT_FILE_FACE: &str = "
        INSERT INTO font_file_faces (font_file_id, font_id, collection_index) VALUES (?1, ?2, ?3)";

    pub const CREATE_FONT_NAME: &str = "
        INSERT INTO font_names (font_id, name_id, platform_id, encoding_id, language_id, value)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6)";

    pub const LIST_FONT_FILE_FACES_BY_FILE_ID: &str = "
        SELECT font_file_id, font_id, collection_index FROM font_file_faces
        WHERE font_file_id = ?1 ORDER BY collection_index";

    pub const LIST_FONT_NAMES_BY_FONT_ID: &str = "
        SELECT name_id, platform_id, encoding_id, language_id, value FROM font_names
        WHERE font_id = ?1 ORDER BY name_id, platform_id, encoding_id, language_id, value";

    /// Queries that list or look up rows. None of them may read the BLOB.
    pub const NO_BLOB_QUERIES: &[&str] = &[
        LIST_FONTS,
        GET_FONT_FILE,
        GET_FONT_FILE_BY_SHA256,
        GET_FONT_FILE_ID,
        GET_FONT_BY_NORMALIZED_NAMES,
        LIST_FONT_FILE_FACES_BY_FILE_ID,
        LIST_FONT_NAMES_BY_FONT_ID,
    ];
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identifiers(sql: &str) -> Vec<String> {
        sql.split(|c: char| !(c.is_alphanumeric() || c == '_'))
            .filter(|t| !t.is_empty())
            .map(str::to_lowercase)
            .collect()
    }

    #[test]
    fn list_queries_do_not_select_font_file_data() {
        for query in sql::NO_BLOB_QUERIES {
            assert!(
                !identifiers(query).iter().any(|t| t == "data"),
                "query reads the BLOB: {query}"
            );
        }
        assert!(
            identifiers(sql::GET_FONT_FILE_DATA)
                .iter()
                .any(|t| t == "data")
        );
    }

    #[test]
    fn migrations_create_the_schema_on_an_empty_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fonts.db");
        let opened = open(&path).unwrap();
        assert!(opened.migrated);
        let tables: Vec<String> = opened
            .database
            .conn()
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(
            tables,
            ["font_file_faces", "font_files", "font_names", "fonts"]
        );
        assert_eq!(
            user_version(opened.database.conn()),
            MIGRATIONS.len() as i64
        );
        opened.database.close().unwrap();

        let reopened = open(&path).unwrap();
        assert!(!reopened.migrated);
    }

    #[test]
    fn foreign_keys_are_on() {
        let dir = tempfile::tempdir().unwrap();
        let opened = open(&dir.path().join("fonts.db")).unwrap();
        let on: bool = opened
            .database
            .conn()
            .query_row("PRAGMA foreign_keys", [], |row| row.get(0))
            .unwrap();
        assert!(on);
    }

    #[test]
    fn the_connection_uses_wal_with_normal_sync() {
        let dir = tempfile::tempdir().unwrap();
        let opened = open(&dir.path().join("fonts.db")).unwrap();
        let conn = opened.database.conn();
        let mode: String = conn
            .pragma_query_value(None, "journal_mode", |row| row.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
        // 1 is NORMAL.
        let sync: i64 = conn
            .pragma_query_value(None, "synchronous", |row| row.get(0))
            .unwrap();
        assert_eq!(sync, 1);
    }

    #[test]
    fn closing_removes_the_wal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fonts.db");
        let opened = open(&path).unwrap();
        assert!(dir.path().join("fonts.db-wal").exists());
        opened.database.close().unwrap();
        assert!(!dir.path().join("fonts.db-wal").exists());
        assert!(!dir.path().join("fonts.db-shm").exists());
    }

    fn user_version(conn: &Connection) -> i64 {
        conn.pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap()
    }

    #[test]
    fn pending_migrations_follow_the_recorded_version() {
        let versions = |v| pending(v).map(|p| p.map(|(n, _)| n).collect::<Vec<_>>());
        assert_eq!(versions(0).unwrap(), [1, 2]);
        assert_eq!(versions(1).unwrap(), [2]);
        assert_eq!(versions(2).unwrap(), [] as [i64; 0]);
        assert!(matches!(versions(3), Err(DbError::UnknownVersion(3))));
        assert!(matches!(versions(-1), Err(DbError::UnknownVersion(-1))));
    }

    #[test]
    fn a_newer_version_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fonts.db");
        drop(open(&path).unwrap());
        let conn = Connection::open(&path).unwrap();
        conn.pragma_update(None, "user_version", 7).unwrap();
        drop(conn);
        assert!(matches!(open(&path), Err(DbError::UnknownVersion(7))));
    }

    #[test]
    fn a_failed_migration_leaves_the_version_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fonts.db");
        // A table the first migration also creates, so it fails part way.
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch("CREATE TABLE font_names (id INTEGER)")
            .unwrap();
        drop(conn);
        assert!(matches!(open(&path), Err(DbError::Sqlite(_))));
        let conn = Connection::open(&path).unwrap();
        assert_eq!(user_version(&conn), 0);
        let fonts: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE name = 'fonts'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(fonts, 0);
    }
}
