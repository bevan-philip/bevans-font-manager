//! Drawing a library face with GPUI's text system.
//!
//! GPUI draws text by family name only, and fonts it has loaded can never be
//! removed. So each face is extracted, renamed to a family no other face can
//! have (`bfm-` plus a hash of its bytes, which also keeps specimens correct
//! after a restore reuses IDs), loaded once per process, and drawn with its
//! own weight and style.

use std::borrow::Cow;
use std::collections::HashMap;

use bfm_core::FontId;
use bfm_core::fontparse::{self, FaceStyle};
use bfm_core::sfnt;
use gpui_kit::{App, Font, FontFeatures, FontStyle, FontWeight, SharedString};
use sha2::{Digest, Sha256};

/// A face ready to load: renamed bytes and how to ask for it.
pub struct PreparedFace {
    pub family: SharedString,
    pub style: FaceStyle,
    pub bytes: Vec<u8>,
}

/// Pure: standalone face bytes to a renamed face. Runs off the UI thread.
pub fn prepare(face: &[u8]) -> Result<PreparedFace, String> {
    let digest = hex::encode(Sha256::digest(face));
    let family = format!("bfm-{}", &digest[..16]);
    let bytes = sfnt::rename_face(face, &family).map_err(|e| e.to_string())?;
    Ok(PreparedFace {
        family: family.into(),
        style: fontparse::face_style(face),
        bytes,
    })
}

pub fn font(family: SharedString, style: FaceStyle) -> Font {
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
    /// Loads `face` if it is new, checking that the text system resolves its
    /// family to the face itself rather than silently falling back.
    pub fn load(&mut self, face: PreparedFace, cx: &App) -> Result<Font, String> {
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

/// One face of a family specimen: its style name and how it loaded.
#[derive(Clone)]
pub struct FamilyLine {
    pub font_id: FontId,
    pub style_name: String,
    pub font: Result<Font, String>,
}

/// What the specimen area shows.
#[derive(Clone)]
pub enum Specimen {
    /// Nothing is selected.
    None,
    /// The selection's bytes are being read; `request` identifies this load,
    /// so a load that finishes after the selection changed is discarded.
    Loading {
        request: u64,
    },
    /// A selected face.
    Ready(Font),
    Unavailable(String),
    /// A selected family: a line for each listed face.
    Family(Vec<FamilyLine>),
}
