//! Library operations: import, folder import, list, delete and face bytes.
//!
//! Each operation takes an open connection. The decisions (which file, which
//! faces, duplicates within a file) are pure functions; only `store` and the
//! queries touch the database.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use rusqlite::blob::Blob;
use rusqlite::{Connection, DatabaseName, OptionalExtension, Transaction, TransactionBehavior};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::db::sql;
use crate::fontparse::{self, FaceKey, FaceStyle, FontFormat, ParseError, ParsedFace};
use crate::ids::{CancelToken, Cancelled, FontFileId, FontId};
use crate::sfnt::{self, SfntError};
use crate::sparse::SparseFile;

/// The row every front end works with. Never carries font bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FontRow {
    pub font_id: FontId,
    pub family_name: String,
    pub subfamily_name: String,
    pub full_name: Option<String>,
    pub postscript_name: Option<String>,
    pub font_file_id: FontFileId,
    /// The hex SHA-256 of the file. With the collection index it identifies
    /// the face's bytes, which IDs do not: SQLite reuses them.
    pub file_sha256: String,
    pub format: FontFormat,
    pub collection_index: u32,
    pub style: FaceStyle,
}

impl FontRow {
    pub fn key(&self) -> FaceKey {
        FaceKey::new(&self.family_name, &self.subfamily_name)
    }

    /// `FullName`, or `Family Subfamily` when there is no full name. Used for
    /// OS registration.
    pub fn display_name(&self) -> String {
        match &self.full_name {
            Some(full) => full.clone(),
            None if self.subfamily_name.is_empty() => self.family_name.clone(),
            None => format!("{} {}", self.family_name, self.subfamily_name),
        }
    }
}

#[derive(Debug, Error)]
pub enum ImportError {
    #[error("unsupported font file: {0}")]
    UnsupportedExtension(PathBuf),
    #[error("unsupported font file: {0}")]
    Unparseable(#[from] ParseError),
    #[error("duplicate font file: {0}")]
    DuplicateFile(PathBuf),
    #[error("duplicate font face: {family} {subfamily}")]
    DuplicateFace { family: String, subfamily: String },
    #[error("duplicate font face in file: {family} {subfamily}")]
    DuplicateFaceInFile { family: String, subfamily: String },
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Db(#[from] rusqlite::Error),
}

impl ImportError {
    /// The three duplicate errors, which folder import reports as skipped
    /// rather than failed.
    pub fn is_duplicate(&self) -> bool {
        matches!(
            self,
            Self::DuplicateFile(_) | Self::DuplicateFace { .. } | Self::DuplicateFaceInFile { .. }
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Imported {
    pub font_file_id: FontFileId,
    pub face_count: usize,
}

/// A file that has been read and parsed and is ready to be stored.
#[derive(Debug, Clone)]
pub struct PreparedImport {
    pub path: PathBuf,
    pub original_filename: String,
    pub format: FontFormat,
    pub sha256: String,
    pub data: Vec<u8>,
    pub faces: Vec<ParsedFace>,
}

/// The decisions of an import, for bytes already read from `path`: format,
/// digest, parse, and duplicate faces within the file. Pure.
pub fn prepare_import(path: &Path, data: Vec<u8>) -> Result<PreparedImport, ImportError> {
    let format = FontFormat::from_path(path)
        .ok_or_else(|| ImportError::UnsupportedExtension(path.to_path_buf()))?;
    let sha256 = hex::encode(Sha256::digest(&data));
    let parsed = fontparse::parse(&data)?;
    let mut seen = HashSet::with_capacity(parsed.faces.len());
    for face in &parsed.faces {
        if !seen.insert(FaceKey::new(&face.names.family, &face.names.subfamily)) {
            return Err(ImportError::DuplicateFaceInFile {
                family: face.names.family.clone(),
                subfamily: face.names.subfamily.clone(),
            });
        }
    }
    Ok(PreparedImport {
        path: path.to_path_buf(),
        original_filename: path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        format,
        sha256,
        data,
        faces: parsed.faces,
    })
}

/// Imports one file in one transaction. A collection is all or nothing.
pub fn import_file(conn: &mut Connection, path: &Path) -> Result<Imported, ImportError> {
    if FontFormat::from_path(path).is_none() {
        return Err(ImportError::UnsupportedExtension(path.to_path_buf()));
    }
    let data = std::fs::read(path)?;
    let prepared = prepare_import(path, data)?;
    // Immediate: `store` reads before it writes, and a deferred transaction
    // that must upgrade to a write lock fails at once if another connection
    // holds it, without waiting out the busy timeout.
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let imported = store(&tx, &prepared)?;
    tx.commit()?;
    Ok(imported)
}

fn store(tx: &Transaction<'_>, prepared: &PreparedImport) -> Result<Imported, ImportError> {
    // Cached: a folder import runs all of these for every file.
    let existing: Option<i64> = tx
        .prepare_cached(sql::GET_FONT_FILE_BY_SHA256)?
        .query_row([&prepared.sha256], |row| row.get(0))
        .optional()?;
    if existing.is_some() {
        return Err(ImportError::DuplicateFile(prepared.path.clone()));
    }
    let mut find_font = tx.prepare_cached(sql::GET_FONT_BY_NORMALIZED_NAMES)?;
    for face in &prepared.faces {
        let existing: Option<i64> = find_font
            .query_row(
                (
                    fontparse::normalize_comparison(&face.names.family),
                    fontparse::normalize_comparison(&face.names.subfamily),
                ),
                |row| row.get(0),
            )
            .optional()?;
        if existing.is_some() {
            return Err(ImportError::DuplicateFace {
                family: face.names.family.clone(),
                subfamily: face.names.subfamily.clone(),
            });
        }
    }

    let file_id: i64 = tx.prepare_cached(sql::CREATE_FONT_FILE)?.query_row(
        (
            &prepared.sha256,
            &prepared.original_filename,
            prepared.format.as_str(),
            prepared.data.len() as i64,
            prepared.faces.len() as i64,
            &prepared.data,
        ),
        |row| row.get(0),
    )?;

    let mut insert_font = tx.prepare_cached(sql::CREATE_FONT)?;
    let mut insert_face = tx.prepare_cached(sql::CREATE_FONT_FILE_FACE)?;
    let mut insert_name = tx.prepare_cached(sql::CREATE_FONT_NAME)?;
    for face in &prepared.faces {
        let names = &face.names;
        let normalized_optional =
            |value: &Option<String>| value.as_deref().map(fontparse::normalize_comparison);
        let font_id: i64 = insert_font.query_row(
            rusqlite::params![
                names.family,
                names.subfamily,
                blank_to_null(&names.full_name),
                blank_to_null(&names.postscript_name),
                fontparse::normalize_comparison(&names.family),
                fontparse::normalize_comparison(&names.subfamily),
                normalized_optional(&names.full_name),
                normalized_optional(&names.postscript_name),
                blank_to_null(&names.version),
                blank_to_null(&names.manufacturer),
                blank_to_null(&names.designer),
                blank_to_null(&names.license),
                blank_to_null(&names.description),
                face.style.weight,
                face.style.width,
                face.style.italic,
            ],
            |row| row.get(0),
        )?;
        insert_face.execute((file_id, font_id, face.collection_index as i64))?;
        for record in &face.raw_names {
            insert_name.execute((
                font_id,
                record.name_id,
                record.platform_id,
                record.encoding_id,
                record.language_id,
                &record.value,
            ))?;
        }
    }

    Ok(Imported {
        font_file_id: FontFileId(file_id),
        face_count: prepared.faces.len(),
    })
}

/// Optional fields are stored as NULL when blank after trimming. Canonical
/// selection already trims, so this only guards the invariant.
fn blank_to_null(value: &Option<String>) -> Option<&str> {
    value.as_deref().map(str::trim).filter(|v| !v.is_empty())
}

/// A file that exists but could not be read, parsed or imported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileError {
    pub path: PathBuf,
    pub message: String,
}

impl std::fmt::Display for FileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.path.display(), self.message)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedFile {
    pub path: PathBuf,
    pub font_file_id: FontFileId,
    pub face_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedFile {
    pub path: PathBuf,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FolderImport {
    pub imported: Vec<ImportedFile>,
    pub skipped: Vec<SkippedFile>,
    pub file_errors: Vec<FileError>,
}

impl FolderImport {
    pub fn imported_face_count(&self) -> usize {
        self.imported.iter().map(|file| file.face_count).sum()
    }
}

#[derive(Debug, Error)]
pub enum FolderImportError {
    #[error("folder not found: {0}")]
    NotFound(PathBuf),
    #[error("folder not found: {0} is not a directory")]
    NotADirectory(PathBuf),
    #[error(transparent)]
    Cancelled(#[from] Cancelled),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Every file under `root` with a supported extension, in a stable order.
/// Entries that cannot be read go to `errors`; they do not stop the walk.
pub(crate) fn font_files_under(
    root: &Path,
    cancel: &CancelToken,
) -> impl Iterator<Item = Result<Result<PathBuf, FileError>, Cancelled>> {
    let cancel = cancel.clone();
    walkdir::WalkDir::new(root)
        .sort_by_file_name()
        .into_iter()
        .filter_map(move |entry| {
            if cancel.is_cancelled() {
                return Some(Err(Cancelled));
            }
            match entry {
                Ok(entry) if entry.file_type().is_dir() => None,
                Ok(entry) => FontFormat::from_path(entry.path()).map(|_| Ok(Ok(entry.into_path()))),
                Err(error) => Some(Ok(Err(FileError {
                    path: error.path().map(Path::to_path_buf).unwrap_or_default(),
                    message: error.to_string(),
                }))),
            }
        })
}

/// Imports every supported file under `root`, each in its own transaction.
pub fn import_folder(
    conn: &mut Connection,
    root: &Path,
    cancel: &CancelToken,
) -> Result<FolderImport, FolderImportError> {
    match std::fs::metadata(root) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(FolderImportError::NotFound(root.to_path_buf()));
        }
        Err(e) => return Err(e.into()),
        Ok(meta) if !meta.is_dir() => {
            return Err(FolderImportError::NotADirectory(root.to_path_buf()));
        }
        Ok(_) => {}
    }

    let mut result = FolderImport::default();
    for entry in font_files_under(root, cancel) {
        let path = match entry? {
            Ok(path) => path,
            Err(error) => {
                result.file_errors.push(error);
                continue;
            }
        };
        match import_file(conn, &path) {
            Ok(imported) => result.imported.push(ImportedFile {
                path,
                font_file_id: imported.font_file_id,
                face_count: imported.face_count,
            }),
            Err(error) if error.is_duplicate() => result.skipped.push(SkippedFile {
                path,
                reason: error.to_string(),
            }),
            Err(error) => result.file_errors.push(FileError {
                path,
                message: error.to_string(),
            }),
        }
    }
    Ok(result)
}

/// Every face, without BLOBs, in `ListFonts` order.
pub fn list_fonts(conn: &Connection) -> Result<Vec<FontRow>, rusqlite::Error> {
    let mut statement = conn.prepare_cached(sql::LIST_FONTS)?;
    let rows = statement.query_map([], |row| {
        let format: String = row.get(6)?;
        Ok(FontRow {
            font_id: FontId(row.get(0)?),
            family_name: row.get(1)?,
            subfamily_name: row.get(2)?,
            full_name: row.get(3)?,
            postscript_name: row.get(4)?,
            font_file_id: FontFileId(row.get(5)?),
            format: FontFormat::from_name(&format).ok_or_else(|| {
                rusqlite::Error::FromSqlConversionFailure(
                    6,
                    rusqlite::types::Type::Text,
                    format!("unknown font format {format:?}").into(),
                )
            })?,
            collection_index: row.get(7)?,
            style: FaceStyle {
                weight: row.get(8)?,
                width: row.get(9)?,
                italic: row.get(10)?,
            },
            file_sha256: row.get(11)?,
        })
    })?;
    rows.collect()
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeleteResult {
    pub deleted: Vec<FontFileId>,
    pub not_found: Vec<FontFileId>,
}

/// Deletes a batch of files in one transaction. Missing IDs are recorded and
/// do not stop the batch; any other error rolls back the whole batch. Faces
/// and raw names go with their file (cascade and trigger).
pub fn delete_files(
    conn: &mut Connection,
    ids: &[FontFileId],
) -> Result<DeleteResult, rusqlite::Error> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut result = DeleteResult::default();
    for &id in ids {
        match tx.execute(sql::DELETE_FONT_FILE, [id])? {
            0 => result.not_found.push(id),
            _ => result.deleted.push(id),
        }
    }
    tx.commit()?;
    Ok(result)
}

#[derive(Debug, Error)]
pub enum FaceDataError {
    #[error("font file not found")]
    FileNotFound(FontFileId),
    #[error(transparent)]
    Sfnt(#[from] SfntError),
    #[error(transparent)]
    Db(#[from] rusqlite::Error),
    #[error("read font file: {0}")]
    Read(#[from] std::io::Error),
}

/// Reads faces out of the library one after another.
///
/// It keeps the last file open, so consecutive faces of a collection read
/// their shared parts once, and it reads nothing a face does not use.
pub struct FaceReader<'conn> {
    conn: &'conn Connection,
    open: Option<(FontFileId, SparseFile<Blob<'conn>>)>,
}

impl<'conn> FaceReader<'conn> {
    pub fn new(conn: &'conn Connection) -> Self {
        Self { conn, open: None }
    }

    /// The standalone bytes of one face: the stored file, or the face
    /// extracted from a collection.
    pub fn face(
        &mut self,
        file: FontFileId,
        collection_index: u32,
    ) -> Result<Vec<u8>, FaceDataError> {
        let stored = self.load(file, collection_index)?;
        Ok(sfnt::extract_face(stored, collection_index)?.into_owned())
    }

    /// [`Self::face`] with the names replaced by the synthetic `family`.
    pub fn renamed_face(
        &mut self,
        file: FontFileId,
        collection_index: u32,
        family: &str,
    ) -> Result<Vec<u8>, FaceDataError> {
        let stored = self.load(file, collection_index)?;
        Ok(sfnt::extract_renamed(stored, collection_index, family)?)
    }

    /// The bytes of `file` with at least this face loaded.
    fn load(&mut self, file: FontFileId, collection_index: u32) -> Result<&[u8], FaceDataError> {
        let stored = match self.open.take() {
            Some((id, stored)) if id == file => stored,
            _ => open_stored(self.conn, file)?,
        };
        let (_, stored) = self.open.insert((file, stored));
        stored.load_face(collection_index)?;
        Ok(stored.bytes())
    }
}

fn open_stored(conn: &Connection, file: FontFileId) -> Result<SparseFile<Blob<'_>>, FaceDataError> {
    // Opening a BLOB of a missing row fails with a generic error.
    conn.prepare_cached(sql::GET_FONT_FILE_ID)?
        .query_row([file], |_| Ok(()))
        .optional()?
        .ok_or(FaceDataError::FileNotFound(file))?;
    let blob = conn.blob_open(DatabaseName::Main, "font_files", "data", file.0, true)?;
    Ok(SparseFile::open(blob)?)
}

/// [`FaceReader::face`] for a single face.
pub fn face_data(
    conn: &Connection,
    file: FontFileId,
    collection_index: u32,
) -> Result<Vec<u8>, FaceDataError> {
    FaceReader::new(conn).face(file, collection_index)
}
