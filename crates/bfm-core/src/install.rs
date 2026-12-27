//! Installing library faces into the per-user font folder.
//!
//! Choosing targets and deciding what to do with each face are pure
//! functions. [`install`] then writes files and calls the registration step it
//! was given, so tests never touch real OS state.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use thiserror::Error;

use crate::ids::{CancelToken, FontFileId, FontId};
use crate::library::{self, FaceReader, FontRow};
use crate::sysfonts::{self, InstalledSet, LocationError, Locations, ScanError};

/// What to install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallTarget {
    /// Every face of each file.
    Files(Vec<FontFileId>),
    /// Only these faces, which may be single faces of a collection.
    Faces(Vec<FontId>),
    /// Every face in the library that is not installed.
    AllUninstalled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallFailure {
    pub font_id: FontId,
    pub message: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InstallResult {
    pub installed: Vec<FontId>,
    pub already_installed: Vec<FontId>,
    /// File IDs (for [`InstallTarget::Files`]) with no faces in the library.
    pub not_found: Vec<FontFileId>,
    pub failed: Vec<InstallFailure>,
}

/// The registration step: path of the written file and display name.
pub type Register<'a> = &'a dyn Fn(&Path, &str) -> Result<(), String>;

/// Tells the OS and running apps that fonts in the install directory changed.
/// Called once per install, after every face is registered.
pub type Announce<'a> = &'a dyn Fn(&Path);

/// What install needs from the OS. Tests build one by hand.
pub struct InstallEnv<'a> {
    pub locations: Locations,
    pub installed: InstalledSet,
    pub register: Register<'a>,
    pub announce: Announce<'a>,
}

/// How many of the faces to write have been written, failures included.
/// Reported once with `done == 0` before the first face, then after each.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InstallProgress {
    pub done: usize,
    pub total: usize,
}

#[derive(Debug, Error)]
pub enum InstallError {
    #[error(transparent)]
    Locations(#[from] LocationError),
    #[error(transparent)]
    Scan(#[from] ScanError),
    #[error(transparent)]
    Db(#[from] rusqlite::Error),
    #[error("create {}: {source}", path.display())]
    CreateDir {
        path: PathBuf,
        source: std::io::Error,
    },
}

/// Where install learns which faces are already installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstalledSource {
    /// A set the caller already has, such as an earlier scan's. If it is out
    /// of date, a face may be written again: install filenames are stable, so
    /// that overwrites the file and registry value instead of duplicating them.
    Known(InstalledSet),
    /// Scan every system font now.
    Scan,
}

impl InstallEnv<'static> {
    /// The real OS: discover the font locations, take the installed set from
    /// `source`, and register with [`sysfonts::register_installed`].
    pub fn system(source: InstalledSource, cancel: &CancelToken) -> Result<Self, InstallError> {
        let locations = sysfonts::discover_locations()?;
        let installed = match source {
            InstalledSource::Known(installed) => installed,
            InstalledSource::Scan => sysfonts::scan(&locations, cancel)?.installed_set(),
        };
        Ok(Self {
            locations,
            installed,
            register: &sysfonts::register_installed,
            announce: &sysfonts::announce_installed,
        })
    }
}

/// Resolves a target to library rows, recording IDs that do not exist. Pure.
pub fn select_targets(rows: &[FontRow], target: &InstallTarget) -> (Vec<FontRow>, InstallResult) {
    let mut result = InstallResult::default();
    let targets = match target {
        InstallTarget::AllUninstalled => rows.to_vec(),
        InstallTarget::Files(ids) => {
            let mut by_file: HashMap<FontFileId, Vec<&FontRow>> = HashMap::new();
            for row in rows {
                by_file.entry(row.font_file_id).or_default().push(row);
            }
            let mut targets = Vec::new();
            for id in ids {
                match by_file.get(id) {
                    Some(faces) => targets.extend(faces.iter().map(|&row| row.clone())),
                    None => result.not_found.push(*id),
                }
            }
            targets
        }
        InstallTarget::Faces(ids) => {
            let by_id: HashMap<FontId, &FontRow> = rows.iter().map(|r| (r.font_id, r)).collect();
            let mut seen = HashSet::new();
            let mut targets = Vec::new();
            for id in ids.iter().filter(|id| seen.insert(**id)) {
                match by_id.get(id) {
                    Some(row) => targets.push((*row).clone()),
                    None => result.failed.push(InstallFailure {
                        font_id: *id,
                        message: "font face no longer exists".into(),
                    }),
                }
            }
            targets
        }
    };
    (targets, result)
}

/// What to do with one face.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FaceAction {
    AlreadyInstalled(FontId),
    Write(FontRow),
}

/// Pure: a face whose key is installed is skipped.
pub fn plan(targets: Vec<FontRow>, installed: &InstalledSet) -> Vec<FaceAction> {
    targets
        .into_iter()
        .map(|row| {
            if installed.contains(&row) {
                FaceAction::AlreadyInstalled(row.font_id)
            } else {
                FaceAction::Write(row)
            }
        })
        .collect()
}

/// Installs `target`. `env` is only built when there is something to install,
/// because building the real one scans every system font. `progress` hears
/// about each face written; it is not called when there is nothing to write.
pub fn install<'a>(
    conn: &Connection,
    target: &InstallTarget,
    env: impl FnOnce() -> Result<InstallEnv<'a>, InstallError>,
    progress: &dyn Fn(InstallProgress),
) -> Result<InstallResult, InstallError> {
    let rows = library::list_fonts(conn)?;
    let (targets, mut result) = select_targets(&rows, target);
    if targets.is_empty() {
        return Ok(result);
    }
    let env = env()?;
    let mut writes = Vec::new();
    for action in plan(targets, &env.installed) {
        match action {
            FaceAction::AlreadyInstalled(id) => result.already_installed.push(id),
            FaceAction::Write(row) => writes.push(row),
        }
    }
    if writes.is_empty() {
        return Ok(result);
    }
    std::fs::create_dir_all(&env.locations.install_dir).map_err(|source| {
        InstallError::CreateDir {
            path: env.locations.install_dir.clone(),
            source,
        }
    })?;
    let total = writes.len();
    let mut reader = FaceReader::new(conn);
    progress(InstallProgress { done: 0, total });
    for (ix, row) in writes.into_iter().enumerate() {
        match write_face(&mut reader, &row, &env) {
            Ok(()) => result.installed.push(row.font_id),
            Err(message) => result.failed.push(InstallFailure {
                font_id: row.font_id,
                message,
            }),
        }
        progress(InstallProgress {
            done: ix + 1,
            total,
        });
    }
    if !result.installed.is_empty() {
        (env.announce)(&env.locations.install_dir);
    }
    Ok(result)
}

fn write_face(
    reader: &mut FaceReader<'_>,
    row: &FontRow,
    env: &InstallEnv<'_>,
) -> Result<(), String> {
    let data = reader
        .face(row.font_file_id, row.collection_index)
        .map_err(|e| e.to_string())?;
    let path = env.locations.install_dir.join(install_filename(row, &data));
    std::fs::write(&path, &data).map_err(|e| e.to_string())?;
    (env.register)(&path, &row.display_name())
}

/// A stable, filesystem-safe name, so reinstalling overwrites instead of
/// duplicating: `<sanitized PostScript or Family-Subfamily>-<FontID>.<ext>`.
pub fn install_filename(row: &FontRow, data: &[u8]) -> String {
    let base = match row.postscript_name.as_deref() {
        Some(name) if !name.is_empty() => name.to_string(),
        _ => format!("{}-{}", row.family_name, row.subfamily_name),
    };
    format!(
        "{}-{}.{}",
        sanitize(&base),
        row.font_id,
        sniff_extension(data)
    )
}

/// Keeps `[A-Za-z0-9._-]` and maps everything else to `-`.
pub fn sanitize(name: &str) -> String {
    let out: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect();
    if out.is_empty() { "font".into() } else { out }
}

/// `otf` for CFF outlines, otherwise `ttf`. The input is a standalone face.
pub fn sniff_extension(data: &[u8]) -> &'static str {
    if data.starts_with(b"OTTO") {
        "otf"
    } else {
        "ttf"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fontparse::FontFormat;

    fn row(font: i64, file: i64, family: &str) -> FontRow {
        FontRow {
            font_id: FontId(font),
            family_name: family.into(),
            subfamily_name: "Regular".into(),
            full_name: None,
            postscript_name: None,
            font_file_id: FontFileId(file),
            file_sha256: String::new(),
            format: FontFormat::Ttf,
            collection_index: 0,
            style: Default::default(),
        }
    }

    #[test]
    fn sanitize_keeps_safe_characters() {
        assert_eq!(sanitize("Go Regular/É"), "Go-Regular--");
        assert_eq!(sanitize(""), "font");
        assert_eq!(sanitize("a.b_c-d"), "a.b_c-d");
    }

    #[test]
    fn filenames_prefer_the_postscript_name() {
        let mut r = row(7, 1, "Go");
        assert_eq!(install_filename(&r, b"\0\x01\0\0"), "Go-Regular-7.ttf");
        r.postscript_name = Some("GoRegular".into());
        assert_eq!(install_filename(&r, b"OTTO"), "GoRegular-7.otf");
    }

    #[test]
    fn face_targets_drop_duplicates_and_report_missing() {
        let rows = [row(1, 10, "A"), row(2, 10, "B")];
        let target = InstallTarget::Faces(vec![FontId(2), FontId(2), FontId(9)]);
        let (targets, result) = select_targets(&rows, &target);
        assert_eq!(targets, [rows[1].clone()]);
        assert_eq!(result.failed[0].font_id, FontId(9));
        assert_eq!(result.failed[0].message, "font face no longer exists");
    }

    #[test]
    fn file_targets_expand_to_every_face() {
        let rows = [row(1, 10, "A"), row(2, 10, "B"), row(3, 11, "C")];
        let (targets, result) = select_targets(
            &rows,
            &InstallTarget::Files(vec![FontFileId(10), FontFileId(5)]),
        );
        assert_eq!(targets.len(), 2);
        assert_eq!(result.not_found, [FontFileId(5)]);
    }

    #[test]
    fn plan_skips_installed_keys() {
        let rows = vec![row(1, 10, "A"), row(2, 11, "B")];
        let installed = InstalledSet([rows[0].key()].into_iter().collect());
        let actions = plan(rows.clone(), &installed);
        assert_eq!(
            actions,
            [
                FaceAction::AlreadyInstalled(FontId(1)),
                FaceAction::Write(rows[1].clone())
            ]
        );
    }
}
