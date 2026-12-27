//! Encrypted backup and restore of the whole library.
//!
//! A backup is an age (scrypt passphrase) stream of a raw SQLite file, so any
//! conforming age implementation can read it.

use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};

use age::secrecy::SecretString;
use rusqlite::Connection;
use thiserror::Error;

use crate::db::{self, Database, DbError};

/// What to do when the destination exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Overwrite {
    Refuse,
    /// Backup: replace the file. Restore: move the current library to `.bak`.
    Force,
}

/// The scrypt work factor for new backups.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WorkFactor {
    /// age's calibrated default (about one second).
    #[default]
    Default,
    /// A fixed log2 work factor. Tests lower it to stay fast.
    Fixed(u8),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupResult {
    pub dest_path: PathBuf,
    pub plaintext_bytes: u64,
    pub encrypted_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreResult {
    pub dest_path: PathBuf,
    /// Where the displaced library went, if there was one.
    pub backed_up_to: Option<PathBuf>,
    pub bytes: u64,
    /// Whether the restored snapshot needed a schema migration.
    pub migrated: bool,
}

#[derive(Debug, Error)]
pub enum BackupError {
    #[error("a destination file is required")]
    NoDestination,
    #[error("a backup file is required")]
    NoSource,
    #[error("a passphrase is required")]
    NoPassphrase,
    #[error("{} already exists", .0.display())]
    DestinationExists(PathBuf),
    #[error("temporary destination {} already exists; choose another filename", .0.display())]
    PartExists(PathBuf),
    #[error("integrity check failed: {0}")]
    Integrity(String),
    #[error("incorrect passphrase or corrupted backup")]
    WrongPassphraseOrCorrupt,
    #[error("{context}: {source}")]
    Io { context: String, source: io::Error },
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error(transparent)]
    Db(#[from] DbError),
    #[error("encrypt: {0}")]
    Encrypt(String),
}

fn io_error(context: impl Into<String>) -> impl FnOnce(io::Error) -> BackupError {
    let context = context.into();
    move |source| BackupError::Io { context, source }
}

fn parent_dir(path: &Path) -> PathBuf {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

/// Writes an encrypted, transactionally consistent snapshot of `database` to
/// `dest`. Plaintext never reaches the destination directory.
pub fn create(
    database: &Database,
    dest: &Path,
    passphrase: &SecretString,
    overwrite: Overwrite,
    work_factor: WorkFactor,
) -> Result<BackupResult, BackupError> {
    if dest.as_os_str().is_empty() {
        return Err(BackupError::NoDestination);
    }
    if age::secrecy::ExposeSecret::expose_secret(passphrase).is_empty() {
        return Err(BackupError::NoPassphrase);
    }
    if dest.exists() && overwrite == Overwrite::Refuse {
        return Err(BackupError::DestinationExists(dest.to_path_buf()));
    }
    std::fs::create_dir_all(parent_dir(dest)).map_err(io_error("create backup folder"))?;

    // Calibrates the default work factor by timing itself, so it runs before
    // anything competes for the CPU and could make it settle for less.
    let recipient = recipient(passphrase, work_factor);
    // Deriving the key takes a second or more and needs nothing from the
    // snapshot, so it runs beside it.
    let (snapshot, encryptor) = std::thread::scope(|scope| {
        let encryptor = scope.spawn(|| encryptor(&recipient));
        let snapshot = checked_snapshot(database);
        let encryptor = encryptor
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        Ok::<_, BackupError>((snapshot?, encryptor?))
    })?;
    let plaintext_bytes = file_size(&snapshot)?;
    encrypt_file(&snapshot, dest, encryptor)?;
    drop(snapshot);
    Ok(BackupResult {
        dest_path: dest.to_path_buf(),
        plaintext_bytes,
        encrypted_bytes: file_size(dest)?,
    })
}

fn checked_snapshot(database: &Database) -> Result<tempfile::TempPath, BackupError> {
    let snapshot = vacuum_into(database)?;
    check_integrity(&snapshot).map_err(|e| match e {
        BackupError::Integrity(m) => {
            BackupError::Integrity(format!("snapshot of {}: {m}", database.path().display()))
        }
        other => other,
    })?;
    Ok(snapshot)
}

fn recipient(passphrase: &SecretString, work_factor: WorkFactor) -> age::scrypt::Recipient {
    let mut recipient = age::scrypt::Recipient::new(passphrase.clone());
    if let WorkFactor::Fixed(log_n) = work_factor {
        recipient.set_work_factor(log_n);
    }
    recipient
}

/// Derives the key from the passphrase, which is slow by design.
fn encryptor(recipient: &age::scrypt::Recipient) -> Result<age::Encryptor, BackupError> {
    age::Encryptor::with_recipients(std::iter::once(recipient as &dyn age::Recipient))
        .map_err(|e| BackupError::Encrypt(e.to_string()))
}

/// Snapshots the database beside itself, never in the destination directory
/// (which may be cloud-synced) or the system temp directory (which may be too
/// small). The returned path deletes the snapshot when dropped.
fn vacuum_into(database: &Database) -> Result<tempfile::TempPath, BackupError> {
    let dir = parent_dir(database.path());
    let path = tempfile::Builder::new()
        .prefix(".bfm-snapshot-")
        .suffix(".db")
        .tempfile_in(&dir)
        .map_err(io_error("create snapshot file"))?
        .into_temp_path();
    // VACUUM INTO refuses to write to a file that already exists.
    std::fs::remove_file(&path).map_err(io_error("prepare snapshot file"))?;
    database
        .conn()
        .execute("VACUUM INTO ?1", [path.to_string_lossy()])?;
    Ok(path)
}

/// `PRAGMA integrity_check` on a SQLite file.
fn check_integrity(path: &Path) -> Result<(), BackupError> {
    let conn = Connection::open(path)?;
    let result: String = conn
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .map_err(|e| BackupError::Integrity(e.to_string()))?;
    drop(conn);
    if result == "ok" {
        Ok(())
    } else {
        Err(BackupError::Integrity(result))
    }
}

fn file_size(path: &Path) -> Result<u64, BackupError> {
    Ok(std::fs::metadata(path)
        .map_err(io_error(format!("stat {}", path.display())))?
        .len())
}

/// Removes a file it created unless told the file was kept.
struct RemoveOnDrop(Option<PathBuf>);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Encrypts into `<dest>.part`, syncs it, then renames it into place, so an
/// interrupted backup never leaves a file that looks complete.
fn encrypt_file(src: &Path, dest: &Path, encryptor: age::Encryptor) -> Result<(), BackupError> {
    let mut part_path = dest.as_os_str().to_owned();
    part_path.push(".part");
    let part_path = PathBuf::from(part_path);
    // Never truncate a `.part` this call did not create.
    let part = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&part_path)
        .map_err(|e| match e.kind() {
            io::ErrorKind::AlreadyExists => BackupError::PartExists(part_path.clone()),
            _ => BackupError::Io {
                context: format!("create {}", part_path.display()),
                source: e,
            },
        })?;
    let mut cleanup = RemoveOnDrop(Some(part_path.clone()));

    let mut source = BufReader::new(File::open(src).map_err(io_error("open snapshot"))?);
    let mut writer = encryptor
        .wrap_output(BufWriter::new(part))
        .map_err(io_error("write backup"))?;
    io::copy(&mut source, &mut writer).map_err(io_error("write backup"))?;
    // Finishing writes the final authenticated chunk.
    let buffered = writer.finish().map_err(io_error("write backup"))?;
    let part = buffered.into_inner().map_err(|e| BackupError::Io {
        context: "write backup".into(),
        source: e.into_error(),
    })?;
    part.sync_all().map_err(io_error("sync backup"))?;
    drop(part);
    std::fs::rename(&part_path, dest).map_err(io_error("move backup into place"))?;
    cleanup.0 = None;
    Ok(())
}

/// The files SQLite keeps beside a database. A stale journal replayed against
/// the restored database would corrupt it.
const SIDECAR_SUFFIXES: [&str; 3] = ["-journal", "-wal", "-shm"];

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

fn remove_if_exists(path: &Path) -> Result<(), BackupError> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(BackupError::Io {
            context: format!("remove {}", path.display()),
            source: e,
        }),
        _ => Ok(()),
    }
}

/// Decrypts `src` and installs it at `dest`. With [`Overwrite::Force`] an
/// existing library is moved to `<dest>.bak` (replacing any previous one).
///
/// The snapshot is decrypted, integrity-checked, opened and migrated before
/// the current library is touched, so a failure leaves it intact. The caller
/// must have closed any connection to `dest`.
pub fn restore(
    src: &Path,
    dest: &Path,
    passphrase: &SecretString,
    overwrite: Overwrite,
) -> Result<RestoreResult, BackupError> {
    if src.as_os_str().is_empty() {
        return Err(BackupError::NoSource);
    }
    if age::secrecy::ExposeSecret::expose_secret(passphrase).is_empty() {
        return Err(BackupError::NoPassphrase);
    }
    // Checked before decrypting, so a refusal costs nothing.
    let dest_exists = dest.exists();
    if dest_exists && overwrite == Overwrite::Refuse {
        return Err(BackupError::DestinationExists(dest.to_path_buf()));
    }
    let dir = parent_dir(dest);
    std::fs::create_dir_all(&dir).map_err(io_error("create library folder"))?;

    let temp = decrypt_to_temp(src, &dir, passphrase)?;
    check_integrity(&temp).map_err(|e| match e {
        BackupError::Integrity(m) => BackupError::Integrity(format!("{}: {m}", src.display())),
        other => other,
    })?;
    let opened = db::open(&temp)?;
    let migrated = opened.migrated;
    opened.database.close()?;
    let bytes = file_size(&temp)?;

    let backed_up_to = if dest_exists {
        let bak = with_suffix(dest, ".bak");
        remove_if_exists(&bak)?;
        std::fs::rename(dest, &bak).map_err(io_error("move the current library aside"))?;
        Some(bak)
    } else {
        None
    };
    for suffix in SIDECAR_SUFFIXES {
        remove_if_exists(&with_suffix(dest, suffix))?;
    }
    temp.persist(dest).map_err(|e| BackupError::Io {
        context: "move the restored library into place".into(),
        source: e.error,
    })?;

    Ok(RestoreResult {
        dest_path: dest.to_path_buf(),
        backed_up_to,
        bytes,
        migrated,
    })
}

/// Decrypts into a temp file in `dir` (the destination's own directory, so
/// installing it is a rename). The temp file is deleted when dropped.
fn decrypt_to_temp(
    src: &Path,
    dir: &Path,
    passphrase: &SecretString,
) -> Result<tempfile::TempPath, BackupError> {
    let input =
        BufReader::new(File::open(src).map_err(io_error(format!("open {}", src.display())))?);
    let decryptor = age::Decryptor::new_buffered(input).map_err(map_decrypt_error)?;
    let identity = age::scrypt::Identity::new(passphrase.clone());
    let mut reader = decryptor
        .decrypt(std::iter::once(&identity as &dyn age::Identity))
        .map_err(map_decrypt_error)?;

    let mut temp = tempfile::Builder::new()
        .prefix(".bfm-restore-")
        .suffix(".db")
        .tempfile_in(dir)
        .map_err(io_error("create restore file"))?;
    {
        let mut writer = BufWriter::new(temp.as_file_mut());
        // A failure here is a truncated or tampered stream.
        io::copy(&mut reader, &mut writer).map_err(|_| BackupError::WrongPassphraseOrCorrupt)?;
        writer.flush().map_err(io_error("write restore file"))?;
    }
    temp.as_file()
        .sync_all()
        .map_err(io_error("sync restore file"))?;
    Ok(temp.into_temp_path())
}

fn map_decrypt_error(error: age::DecryptError) -> BackupError {
    match error {
        age::DecryptError::Io(source) => BackupError::Io {
            context: "read backup".into(),
            source,
        },
        _ => BackupError::WrongPassphraseOrCorrupt,
    }
}
