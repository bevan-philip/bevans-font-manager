//! Drawing a library face with GPUI's text system
//! (rust-port-feature-guide.md §9.1).
//!
//! GPUI draws text by family name only, and fonts it has loaded can never be
//! removed. So each face is extracted, renamed to a family no other face can
//! have (`bfm-` plus a hash of its bytes, which also keeps specimens correct
//! after a restore reuses IDs), loaded once per process, and drawn with its
//! own weight and style.

use std::borrow::Cow;
use std::collections::HashSet;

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

/// The synthetic families already given to the text system this process.
#[derive(Default)]
pub struct LoadedFonts(HashSet<SharedString>);

impl LoadedFonts {
    /// Loads `face` if it is new, then checks that the text system resolves
    /// its family to the face itself rather than silently falling back.
    pub fn load(&mut self, face: PreparedFace, cx: &App) -> Result<Font, String> {
        let text_system = cx.text_system();
        if !self.0.contains(&face.family) {
            text_system
                .add_fonts(vec![Cow::Owned(face.bytes)])
                .map_err(|e| e.to_string())?;
            self.0.insert(face.family.clone());
        }
        let font = font(face.family.clone(), face.style);
        let resolved = text_system.get_font_for_id(text_system.resolve_font(&font));
        match resolved {
            Some(found) if found.family == face.family => Ok(font),
            _ => Err("the system text renderer could not load this face".into()),
        }
    }
}

/// What the specimen area shows.
#[derive(Clone)]
pub enum Specimen {
    /// Nothing is selected.
    None,
    /// The face's bytes are being read; `request` identifies this load, so a
    /// load that finishes after the selection changed is discarded.
    Loading {
        font_id: FontId,
        request: u64,
    },
    Ready(Font),
    Unavailable(String),
}
