use std::path::{Path, PathBuf};

use bfm_core::db::{self, Database};
use tempfile::TempDir;

pub fn fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/fonts")
        .join(name)
}

pub fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(fixture_path(name)).unwrap_or_else(|e| panic!("read fixture {name}: {e}"))
}

/// A fresh library in its own temporary directory.
pub struct TestLibrary {
    pub dir: TempDir,
    pub db: Database,
}

impl TestLibrary {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db = db::open(&dir.path().join("fonts.db")).unwrap().database;
        Self { dir, db }
    }

    pub fn count(&self, table: &str) -> i64 {
        self.db
            .conn()
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap()
    }

    /// Copies fixtures into a folder of the test directory and returns it.
    pub fn folder_with(&self, name: &str, files: &[(&str, &str)]) -> PathBuf {
        let folder = self.dir.path().join(name);
        for (relative, fixture_name) in files {
            let path = folder.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::copy(fixture_path(fixture_name), path).unwrap();
        }
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }
}
