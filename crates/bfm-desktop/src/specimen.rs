//! Drawing a library face with GPUI's text system.
//!
//! GPUI draws text by family name only, and fonts it has loaded can never be
//! removed. So each face is extracted, renamed to a family no other face can
//! have (`bfm-`, its file's hash and its index in the file, which stays
//! correct after a delete or restore reuses IDs), loaded once per process, and
//! drawn with its own weight and style.

use std::borrow::Cow;
use std::collections::HashMap;

use bfm_core::db::Connection;
use bfm_core::fontparse::FaceStyle;
use bfm_core::library::{FaceReader, FontRow};
use bfm_core::{CancelToken, Cancelled, FontId};
use gpui_kit::{App, Font, FontFeatures, FontStyle, FontWeight, SharedString};

/// A face ready to load: renamed bytes and how to ask for it.
pub struct PreparedFace {
    pub family: SharedString,
    pub style: FaceStyle,
    pub bytes: Vec<u8>,
}

/// The synthetic family of a library face, the same for as long as its file's
/// bytes are.
pub fn family(row: &FontRow) -> SharedString {
    let digest = row.file_sha256.get(..16).unwrap_or(&row.file_sha256);
    format!("bfm-{digest}-{}", row.collection_index).into()
}

/// Reads and renames a face.
fn prepare(reader: &mut FaceReader<'_>, row: &FontRow) -> Result<PreparedFace, String> {
    let family = family(row);
    let bytes = reader
        .renamed_face(row.font_file_id, row.collection_index, &family)
        .map_err(|e| e.to_string())?;
    Ok(PreparedFace {
        family,
        style: row.style,
        bytes,
    })
}

fn font(family: SharedString, style: FaceStyle) -> Font {
    Font {
        family,
        features: FontFeatures::default(),
        fallbacks: None,
        weight: FontWeight(style.weight as f32),
        style: if style.italic {
            FontStyle::Italic
        } else {
            FontStyle::Normal
        },
    }
}

/// Every face given to the text system this process, by synthetic family,
/// with the outcome of loading it.
///
/// The outcome is decided once, straight after the face is added. Adding
/// fonts clears the text system's font cache, and the check asks that cache
/// which font a resolved ID belongs to; later, other fonts can map to the
/// same ID and the answer stops being about this face.
#[derive(Default)]
pub struct LoadedFonts(HashMap<SharedString, Result<Font, String>>);

impl LoadedFonts {
    /// How loading this face went, if it has been tried.
    pub fn get(&self, row: &FontRow) -> Option<&Result<Font, String>> {
        self.0.get(&family(row))
    }

    /// The font of a fetched face, loading it if it is only prepared.
    pub fn take_in(&mut self, face: Fetched, cx: &App) -> Result<Font, String> {
        match face {
            Fetched::Loaded(font) => font,
            Fetched::Prepared(face) => face.and_then(|face| self.load(face, cx)),
        }
    }

    /// Loads `face` if it is new, checking that the text system resolves its
    /// family to the face itself rather than silently falling back.
    fn load(&mut self, face: PreparedFace, cx: &App) -> Result<Font, String> {
        if let Some(outcome) = self.0.get(&face.family) {
            return outcome.clone();
        }
        let text_system = cx.text_system();
        let font = font(face.family.clone(), face.style);
        let outcome = text_system
            .add_fonts(vec![Cow::Owned(face.bytes)])
            .map_err(|e| e.to_string())
            .and_then(|()| {
                let resolved = text_system.get_font_for_id(text_system.resolve_font(&font));
                match resolved {
                    Some(found) if found.family == face.family => Ok(font),
                    _ => Err("the system text renderer could not load this face".into()),
                }
            });
        self.0.insert(face.family, outcome.clone());
        outcome
    }
}

/// A face a worker hands back: one the text system already had when the load
/// started, or one read since.
pub enum Fetched {
    Loaded(Result<Font, String>),
    Prepared(Result<PreparedFace, String>),
}

/// Reads the faces not loaded yet, keeping the order. Stops between faces once
/// any of `stops` is cancelled. Runs off the UI thread.
pub fn fetch(
    conn: &Connection,
    faces: Vec<(FontRow, Option<Result<Font, String>>)>,
    stops: &[&CancelToken],
) -> Result<Vec<(FontRow, Fetched)>, Cancelled> {
    let mut reader = FaceReader::new(conn);
    faces
        .into_iter()
        .map(|(row, loaded)| {
            for stop in stops {
                stop.check()?;
            }
            let face = match loaded {
                Some(font) => Fetched::Loaded(font),
                None => Fetched::Prepared(prepare(&mut reader, &row)),
            };
            Ok((row, face))
        })
        .collect()
}

/// One face of a family specimen: its style name and how it loaded.
#[derive(Clone)]
pub struct FamilyLine {
    pub font_id: FontId,
    pub style_name: String,
    pub font: Result<Font, String>,
}

impl FamilyLine {
    pub fn new(row: FontRow, font: Result<Font, String>) -> Self {
        Self {
            font_id: row.font_id,
            style_name: row.subfamily_name,
            font,
        }
    }
}

/// Which specimen a selection gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    Face,
    Family,
}

impl Layout {
    /// The finished specimen of these faces.
    pub fn specimen(self, lines: Vec<FamilyLine>) -> Specimen {
        match self {
            Layout::Family => Specimen::Family(lines),
            Layout::Face => match lines.into_iter().next().map(|line| line.font) {
                Some(Ok(font)) => Specimen::Ready(font),
                Some(Err(e)) => Specimen::Unavailable(e),
                None => Specimen::Unavailable("the face is no longer in the library".into()),
            },
        }
    }
}

/// What the specimen area shows.
#[derive(Clone)]
pub enum Specimen {
    /// Nothing is selected.
    None,
    /// The selection's bytes are being read; `request` identifies this load,
    /// so a load that finishes after the selection changed is discarded.
    /// Cancelling `superseded` stops one that has not finished.
    Loading {
        request: u64,
        superseded: CancelToken,
    },
    /// A selected face.
    Ready(Font),
    Unavailable(String),
    /// A selected family: a line for each listed face.
    Family(Vec<FamilyLine>),
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use bfm_core::{db, library};

    use super::*;

    #[test]
    fn fetching_reads_missing_faces_in_order_until_cancelled() {
        let dir = tempfile::tempdir().unwrap();
        let mut database = db::open(&dir.path().join("fonts.db")).unwrap().database;
        let file =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/fonts/go-regular-bold.ttc");
        library::import_file(database.conn_mut(), &file).unwrap();
        let rows = library::list_fonts(database.conn()).unwrap();
        let known = font(family(&rows[0]), rows[0].style);
        let wanted = || {
            vec![
                (rows[0].clone(), Some(Ok(known.clone()))),
                (rows[1].clone(), None),
            ]
        };

        let stop = CancelToken::new();
        let faces = fetch(database.conn(), wanted(), &[&stop]).unwrap();
        assert!(matches!(&faces[0].1, Fetched::Loaded(Ok(font)) if *font == known));
        let Fetched::Prepared(Ok(bold)) = &faces[1].1 else {
            panic!("expected a prepared face");
        };
        assert_eq!(bold.family, family(&rows[1]));
        assert_ne!(family(&rows[0]), family(&rows[1]));

        stop.cancel();
        let running = CancelToken::new();
        assert!(fetch(database.conn(), wanted(), &[&running, &stop]).is_err());
    }
}
