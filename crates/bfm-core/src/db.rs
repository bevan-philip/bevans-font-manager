//! Opening the library database and running migrations
//! (rust-port-feature-guide.md §2.3).
//!
//! Migration state is kept in golang-migrate's `schema_migrations (version,
//! dirty)` table, in the same format golang-migrate writes, so libraries and
//! backups made by the Go app open here without conversion, and the other way
//! round.

use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension};
use thiserror::Error;

/// The default library, relative to the working directory, as in the Go app.
pub const DEFAULT_PATH: &str = "./fonts.db";

/// Every migration, in order. The version numbers are golang-migrate's.
const MIGRATIONS: &[Migration] = &[Migration {
    version: 1,
    up: include_str!("../migrations/000001_initial.up.sql"),
}];

struct Migration {
    version: i64,
    up: &'static str,
}

#[derive(Debug, Error)]
pub enum DbError {
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error("Dirty database version {0}. Fix and force version.")]
    Dirty(i64),
    #[error("database schema version {0} is newer than this app supports")]
    UnknownVersion(i64),
}

/// An open library database: one connection with foreign keys on.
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
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.busy_timeout(Duration::from_millis(5000))?;
    let migrated = migrate(&mut conn)?;
    Ok(Opened {
        database: Database {
            conn,
            path: path.to_path_buf(),
        },
        migrated,
    })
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

    /// Closes the connection, reporting any error. Dropping also closes it.
    pub fn close(self) -> Result<(), DbError> {
        self.conn.close().map_err(|(_, e)| DbError::Sqlite(e))
    }
}

/// golang-migrate's state: no row means no migration has run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SchemaState {
    Empty,
    Clean(i64),
    Dirty(i64),
}

fn schema_state(conn: &Connection) -> Result<SchemaState, DbError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (version uint64,dirty bool);
         CREATE UNIQUE INDEX IF NOT EXISTS version_unique ON schema_migrations (version);",
    )?;
    let row: Option<(i64, bool)> = conn
        .query_row(
            "SELECT version, dirty FROM schema_migrations LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    Ok(match row {
        None => SchemaState::Empty,
        Some((version, true)) => SchemaState::Dirty(version),
        Some((version, false)) => SchemaState::Clean(version),
    })
}

/// Applies every migration newer than the recorded version, each in its own
/// transaction together with the version update. Returns whether any ran.
fn migrate(conn: &mut Connection) -> Result<bool, DbError> {
    let current = match schema_state(conn)? {
        SchemaState::Dirty(version) => return Err(DbError::Dirty(version)),
        SchemaState::Empty => None,
        SchemaState::Clean(version) => {
            if !MIGRATIONS.iter().any(|m| m.version == version) {
                return Err(DbError::UnknownVersion(version));
            }
            Some(version)
        }
    };
    let pending = MIGRATIONS
        .iter()
        .filter(|m| current.is_none_or(|v| m.version > v));
    let mut migrated = false;
    for migration in pending {
        let tx = conn.transaction()?;
        tx.execute_batch(migration.up)?;
        tx.execute("DELETE FROM schema_migrations", [])?;
        tx.execute(
            "INSERT INTO schema_migrations (version, dirty) VALUES (?1, ?2)",
            (migration.version, false),
        )?;
        tx.commit()?;
        migrated = true;
    }
    Ok(migrated)
}

/// The SQL of every query. Kept in one place so the lazy-BLOB test (§2.4) can
/// check that no list or search query selects `font_files.data`.
pub mod sql {
    pub const LIST_FONTS: &str = "
        SELECT fonts.id, fonts.family_name, fonts.subfamily_name, fonts.full_name,
               fonts.postscript_name, font_files.id, font_files.format,
               font_file_faces.collection_index
        FROM fonts
        JOIN font_file_faces ON font_file_faces.font_id = fonts.id
        JOIN font_files ON font_files.id = font_file_faces.font_file_id
        ORDER BY fonts.normalized_family_name, fonts.normalized_subfamily_name, fonts.id";

    pub const GET_FONT_FILE: &str = "
        SELECT id, sha256, original_filename, format, byte_size, face_count, imported_at
        FROM font_files WHERE id = ?1";

    pub const GET_FONT_FILE_BY_SHA256: &str = "SELECT id FROM font_files WHERE sha256 = ?1";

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
                           version, manufacturer, designer, license, description)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13) RETURNING id";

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
            [
                "font_file_faces",
                "font_files",
                "font_names",
                "fonts",
                "schema_migrations"
            ]
        );
        let state = schema_state(opened.database.conn()).unwrap();
        assert_eq!(state, SchemaState::Clean(1));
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
    fn dirty_and_unknown_versions_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fonts.db");
        let opened = open(&path).unwrap();
        opened
            .database
            .conn()
            .execute("UPDATE schema_migrations SET dirty = 1", [])
            .unwrap();
        drop(opened);
        assert!(matches!(open(&path), Err(DbError::Dirty(1))));

        let conn = Connection::open(&path).unwrap();
        conn.execute("UPDATE schema_migrations SET version = 7, dirty = 0", [])
            .unwrap();
        drop(conn);
        assert!(matches!(open(&path), Err(DbError::UnknownVersion(7))));
    }
}
