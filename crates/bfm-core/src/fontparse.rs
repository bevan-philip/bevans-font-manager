//! Font parsing: which files are fonts, the raw `name` records of every face,
//! and the canonical names derived from them.
//!
//! Everything here is pure: it works on bytes and returns values.

use std::collections::HashSet;
use std::fmt;
use std::path::Path;

use read_fonts::tables::name::{Encoding, Name};
use read_fonts::tables::os2::SelectionFlags;
use read_fonts::{FontData, FontRead, FontRef, TableProvider};
use thiserror::Error;

use crate::sfnt::{self, SfntError};

/// The stored file format, decided by the file extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FontFormat {
    Ttf,
    Otf,
    Ttc,
    Otc,
}

impl FontFormat {
    pub const EXTENSIONS: [&'static str; 4] = ["ttf", "otf", "ttc", "otc"];

    /// The format for a path's extension, matched case-insensitively. `None`
    /// means the file is not attempted at all.
    pub fn from_path(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        Self::from_name(&ext)
    }

    /// The format stored in `font_files.format`.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "ttf" => Some(Self::Ttf),
            "otf" => Some(Self::Otf),
            "ttc" => Some(Self::Ttc),
            "otc" => Some(Self::Otc),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ttf => "ttf",
            Self::Otf => "otf",
            Self::Ttc => "ttc",
            Self::Otc => "otc",
        }
    }
}

impl fmt::Display for FontFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One decoded `name` record.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RawName {
    pub name_id: u16,
    pub platform_id: u16,
    pub encoding_id: u16,
    pub language_id: u16,
    pub value: String,
}

/// The canonical value of every field the library stores. Family and
/// subfamily are always present; the rest are `None` when absent or blank.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanonicalNames {
    pub family: String,
    pub subfamily: String,
    pub full_name: Option<String>,
    pub postscript_name: Option<String>,
    pub version: Option<String>,
    pub manufacturer: Option<String>,
    pub designer: Option<String>,
    pub license: Option<String>,
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedFace {
    pub collection_index: u32,
    pub names: CanonicalNames,
    pub style: FaceStyle,
    /// Every decoded record, with exact duplicates removed.
    pub raw_names: Vec<RawName>,
}

/// A parsed file. It always holds at least one face.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedFile {
    pub faces: Vec<ParsedFace>,
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ParseError {
    #[error(transparent)]
    Sfnt(#[from] SfntError),
    #[error("parse face {index}: {reason}")]
    Face { index: u32, reason: String },
    #[error("parse names for face {index}: {reason}")]
    Names { index: u32, reason: String },
    #[error("face {index} missing family name")]
    MissingFamily { index: u32 },
    #[error("face {index} family name is a placeholder value {value:?}")]
    PlaceholderFamily { index: u32, value: String },
}

mod name_id {
    pub const FAMILY: u16 = 1;
    pub const SUBFAMILY: u16 = 2;
    pub const FULL: u16 = 4;
    pub const VERSION: u16 = 5;
    pub const POSTSCRIPT: u16 = 6;
    pub const MANUFACTURER: u16 = 8;
    pub const DESIGNER: u16 = 9;
    pub const DESCRIPTION: u16 = 10;
    pub const LICENSE: u16 = 13;
    pub const TYPOGRAPHIC_FAMILY: u16 = 16;
    pub const TYPOGRAPHIC_SUBFAMILY: u16 = 17;
}

/// Parses every face of a file. Any face without a family name rejects the
/// whole file.
pub fn parse(data: &[u8]) -> Result<ParsedFile, ParseError> {
    let offsets = sfnt::face_offsets(data)?;
    let faces = offsets
        .iter()
        .enumerate()
        .map(|(index, &offset)| parse_face(data, index as u32, offset))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(ParsedFile { faces })
}

fn parse_face(data: &[u8], index: u32, offset: u32) -> Result<ParsedFace, ParseError> {
    validate_face(data, index)?;
    let raw_names =
        read_raw_names(data, offset).map_err(|reason| ParseError::Names { index, reason })?;
    let names = canonical_names(&raw_names, index)?;
    Ok(ParsedFace {
        collection_index: index,
        names,
        style: face_style_at(data, index),
        raw_names: dedupe(raw_names),
    })
}

/// Checks that the face parses as a font with the tables every consumer needs.
fn validate_face(data: &[u8], index: u32) -> Result<(), ParseError> {
    let face_error = |reason: String| ParseError::Face { index, reason };
    let font = FontRef::from_index(data, index).map_err(|e| face_error(e.to_string()))?;
    font.head().map_err(|e| face_error(format!("head: {e}")))?;
    font.maxp().map_err(|e| face_error(format!("maxp: {e}")))?;
    font.cmap().map_err(|e| face_error(format!("cmap: {e}")))?;
    Ok(())
}

/// Reads and decodes every `name` record of the face whose table directory is
/// at `offset`. Records in unsupported encodings, records that fail to decode
/// and records that decode to an empty string are skipped silently. A record
/// whose string lies outside the table fails the whole table.
pub fn read_raw_names(data: &[u8], offset: u32) -> Result<Vec<RawName>, String> {
    let table = sfnt::find_table(data, offset, b"name").map_err(|e| e.to_string())?;
    if table.len() < 6 {
        return Err("name table too short".into());
    }
    let storage_offset = u16::from_be_bytes([table[4], table[5]]) as usize;
    if storage_offset > table.len() {
        return Err("name string offset exceeds name table length".into());
    }
    let name = Name::read(FontData::new(table))
        .map_err(|_| "name records exceed name table length".to_string())?;
    let strings = name.string_data();

    let mut records = Vec::new();
    for record in name.name_record() {
        let platform_id = record.platform_id();
        let encoding_id = record.encoding_id();
        let decoded = record
            .string(strings)
            .map_err(|_| "name string exceeds name table length".to_string())?;
        let Some(value) = decode(platform_id, encoding_id, record.length(), decoded) else {
            continue;
        };
        if value.is_empty() {
            continue;
        }
        records.push(RawName {
            name_id: record.name_id().to_u16(),
            platform_id,
            encoding_id,
            language_id: record.language_id(),
            value,
        });
    }
    Ok(records)
}

/// Decodes one record. `None` means skip the record.
fn decode(
    platform_id: u16,
    encoding_id: u16,
    length: u16,
    string: read_fonts::tables::name::NameString<'_>,
) -> Option<String> {
    let supported = match platform_id {
        0 => true,
        3 => is_windows_unicode_encoding(encoding_id),
        1 => encoding_id == 0,
        _ => false,
    };
    if !supported {
        return None;
    }
    let encoding = Encoding::new(platform_id, encoding_id);
    // read-fonts drops a trailing odd byte; an odd-length UTF-16 string is a
    // decode failure here.
    if encoding == Encoding::Utf16Be && !length.is_multiple_of(2) {
        return None;
    }
    Some(string.chars().collect())
}

fn dedupe(records: Vec<RawName>) -> Vec<RawName> {
    let mut seen = HashSet::with_capacity(records.len());
    records
        .into_iter()
        .filter(|record| seen.insert(record.clone()))
        .collect()
}

/// The result of choosing one value for a name ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selection {
    /// A real value was found.
    Found(String),
    /// No real value exists, but a placeholder (for example `"false"`) was
    /// seen and discarded.
    OnlyPlaceholder(String),
    /// No record supplied a value.
    Absent,
}

impl Selection {
    fn found(self) -> Option<String> {
        match self {
            Self::Found(value) => Some(value),
            Self::OnlyPlaceholder(_) | Self::Absent => None,
        }
    }

    /// `self` if it found a value, otherwise `fallback`; a placeholder from
    /// the fallback wins over one from `self`.
    fn or_else(self, fallback: impl FnOnce() -> Selection) -> Selection {
        match self {
            Self::Found(_) => self,
            Self::OnlyPlaceholder(_) => match fallback() {
                Self::Absent => self,
                other => other,
            },
            Self::Absent => fallback(),
        }
    }
}

/// Chooses one value for `name_id`. The preference order is Windows Unicode
/// English, Macintosh English, any Unicode record, then any record.
pub fn select(raw: &[RawName], name_id: u16) -> Selection {
    let preferences: [fn(&RawName) -> bool; 4] = [
        is_windows_unicode_english,
        is_macintosh_english,
        is_unicode,
        |_| true,
    ];
    let mut placeholder = None;
    for prefer in preferences {
        for record in raw.iter().filter(|r| r.name_id == name_id && prefer(r)) {
            let value = record.value.trim();
            if value.is_empty() {
                continue;
            }
            if is_placeholder(value) {
                placeholder = Some(value.to_string());
                continue;
            }
            return Selection::Found(value.to_string());
        }
    }
    placeholder.map_or(Selection::Absent, Selection::OnlyPlaceholder)
}

fn canonical_names(raw: &[RawName], index: u32) -> Result<CanonicalNames, ParseError> {
    // The typographic names win unconditionally.
    let family =
        match select(raw, name_id::TYPOGRAPHIC_FAMILY).or_else(|| select(raw, name_id::FAMILY)) {
            Selection::Found(family) => family,
            Selection::OnlyPlaceholder(value) => {
                return Err(ParseError::PlaceholderFamily { index, value });
            }
            Selection::Absent => return Err(ParseError::MissingFamily { index }),
        };
    let subfamily = select(raw, name_id::TYPOGRAPHIC_SUBFAMILY)
        .or_else(|| select(raw, name_id::SUBFAMILY))
        .found()
        .unwrap_or_else(|| "Regular".to_string());
    let field = |id| select(raw, id).found();
    Ok(CanonicalNames {
        family,
        subfamily,
        full_name: field(name_id::FULL),
        postscript_name: field(name_id::POSTSCRIPT),
        version: field(name_id::VERSION),
        manufacturer: field(name_id::MANUFACTURER),
        designer: field(name_id::DESIGNER),
        license: field(name_id::LICENSE),
        description: field(name_id::DESCRIPTION),
    })
}

/// Values that broken webfont conversions write in place of a name.
pub fn is_placeholder(value: &str) -> bool {
    matches!(
        value.trim().to_lowercase().as_str(),
        "false" | "true" | "null" | "undefined"
    )
}

fn is_windows_unicode_encoding(encoding_id: u16) -> bool {
    matches!(encoding_id, 0 | 1 | 10)
}

fn is_windows_unicode_english(r: &RawName) -> bool {
    r.platform_id == 3
        && is_windows_unicode_encoding(r.encoding_id)
        && (r.language_id == 0x0409 || r.language_id & 0x00ff == 0x0009)
}

fn is_macintosh_english(r: &RawName) -> bool {
    r.platform_id == 1 && r.language_id == 0
}

fn is_unicode(r: &RawName) -> bool {
    r.platform_id == 0 || (r.platform_id == 3 && is_windows_unicode_encoding(r.encoding_id))
}

/// Splits on whitespace, joins with single spaces and lowercases (Unicode
/// aware).
pub fn normalize_comparison(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// The identity of a face everywhere: normalised family and subfamily.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FaceKey(String);

impl FaceKey {
    pub fn new(family: &str, subfamily: &str) -> Self {
        Self(format!(
            "{}\0{}",
            normalize_comparison(family),
            normalize_comparison(subfamily)
        ))
    }
}

/// The weight, width and slant a face declares. The text system is asked
/// for a face by weight and slant; the library orders a family's faces by
/// width, then weight, then slant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FaceStyle {
    /// `OS/2.usWeightClass`, 1 to 1000.
    pub weight: u16,
    /// `OS/2.usWidthClass`, 1 (ultra-condensed) to 9 (ultra-expanded).
    pub width: u16,
    pub italic: bool,
}

impl FaceStyle {
    pub const NORMAL_WIDTH: u16 = 5;
}

impl Default for FaceStyle {
    fn default() -> Self {
        Self {
            weight: 400,
            width: Self::NORMAL_WIDTH,
            italic: false,
        }
    }
}

/// The style of a standalone face. See [`face_style_at`].
pub fn face_style(face: &[u8]) -> FaceStyle {
    face_style_at(face, 0)
}

/// Reads `OS/2.usWeightClass`, `usWidthClass` and `fsSelection` bit 0 of face
/// `index` of a file or collection. A face without a readable `OS/2` table is
/// regular weight, normal width and upright; out-of-range values are clamped.
pub fn face_style_at(data: &[u8], index: u32) -> FaceStyle {
    let Ok(font) = FontRef::from_index(data, index) else {
        return FaceStyle::default();
    };
    match font.os2() {
        Ok(os2) => FaceStyle {
            weight: match os2.us_weight_class() {
                0 => 400,
                weight => weight.clamp(1, 1000),
            },
            width: match os2.us_width_class() {
                0 => FaceStyle::NORMAL_WIDTH,
                width => width.clamp(1, 9),
            },
            italic: os2.fs_selection().contains(SelectionFlags::ITALIC),
        },
        Err(_) => FaceStyle::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(
        name_id: u16,
        platform_id: u16,
        encoding_id: u16,
        language_id: u16,
        value: &str,
    ) -> RawName {
        RawName {
            name_id,
            platform_id,
            encoding_id,
            language_id,
            value: value.into(),
        }
    }

    #[test]
    fn formats_come_from_the_extension() {
        let cases = [
            ("Inter.ttf", Some(FontFormat::Ttf)),
            ("Inter.OTF", Some(FontFormat::Otf)),
            ("collection.ttc", Some(FontFormat::Ttc)),
            ("collection.OTC", Some(FontFormat::Otc)),
            ("not-a-font.woff2", None),
            ("no-extension", None),
        ];
        for (path, want) in cases {
            assert_eq!(FontFormat::from_path(Path::new(path)), want, "{path}");
        }
    }

    #[test]
    fn selection_prefers_windows_then_mac_then_unicode_then_any() {
        let mut raw = vec![
            record(1, 1, 0, 0, "Mac"),
            record(1, 0, 4, 0, "Unicode"),
            record(1, 3, 1, 0x0409, "Windows"),
        ];
        assert_eq!(select(&raw, 1), Selection::Found("Windows".into()));
        raw.truncate(2);
        assert_eq!(select(&raw, 1), Selection::Found("Mac".into()));
        raw.remove(0);
        assert_eq!(select(&raw, 1), Selection::Found("Unicode".into()));
        let raw = [record(1, 2, 2, 2, "Fallback")];
        assert_eq!(select(&raw, 1), Selection::Found("Fallback".into()));
    }

    #[test]
    fn selection_accepts_any_english_windows_language() {
        let raw = [
            record(1, 0, 3, 0, "Unicode"),
            record(1, 3, 1, 0x0809, "British"),
        ];
        assert_eq!(select(&raw, 1), Selection::Found("British".into()));
    }

    #[test]
    fn selection_skips_placeholders() {
        let raw = [
            record(1, 3, 1, 0x0409, "false"),
            record(1, 1, 0, 0, "Real Name"),
        ];
        assert_eq!(select(&raw, 1), Selection::Found("Real Name".into()));
        let raw = [record(1, 3, 1, 0x0409, " False ")];
        assert_eq!(select(&raw, 1), Selection::OnlyPlaceholder("False".into()));
        assert_eq!(select(&raw, 2), Selection::Absent);
    }

    #[test]
    fn normalisation_collapses_whitespace_and_lowercases() {
        assert_eq!(
            normalize_comparison("  Font\tName \n Regular  "),
            "font name regular"
        );
        assert_eq!(normalize_comparison("ÉCOLE"), "école");
        assert_eq!(
            FaceKey::new("Foo  Bar", "BOLD"),
            FaceKey::new("foo bar", "bold")
        );
        assert_ne!(FaceKey::new("a b", "c"), FaceKey::new("a", "b c"));
    }

    #[test]
    fn odd_length_utf16_is_a_decode_failure() {
        let bytes = [0u8, b'A', 0];
        let name = build_name_table(&[(3, 1, 0x409, 1, &bytes)]);
        let font = wrap_in_font(&name);
        assert!(read_raw_names(&font, 0).unwrap().is_empty());
    }

    #[test]
    fn lone_high_surrogate_becomes_replacement_character() {
        let bytes = [0u8, b'A', 0xD8, 0x00];
        let name = build_name_table(&[(3, 1, 0x409, 1, &bytes)]);
        let font = wrap_in_font(&name);
        let names = read_raw_names(&font, 0).unwrap();
        assert_eq!(names[0].value, "A\u{FFFD}");
    }

    #[test]
    fn mac_roman_and_unsupported_encodings() {
        let name = build_name_table(&[(1, 0, 0, 1, &[b'C', 0x8E]), (3, 2, 0, 1, b"\x00X")]);
        let font = wrap_in_font(&name);
        let names = read_raw_names(&font, 0).unwrap();
        assert_eq!(names.len(), 1);
        assert_eq!(names[0].value, "Cé");
    }

    #[test]
    fn strings_outside_the_table_fail_the_table() {
        let mut name = build_name_table(&[(3, 1, 0x409, 1, b"\x00A")]);
        // Grow the record's length past the end of the string storage.
        name[6 + 8..6 + 10].copy_from_slice(&40u16.to_be_bytes());
        let font = wrap_in_font(&name);
        assert!(read_raw_names(&font, 0).is_err());
    }

    fn build_name_table(records: &[(u16, u16, u16, u16, &[u8])]) -> Vec<u8> {
        let storage = 6 + records.len() * 12;
        let mut table = Vec::new();
        table.extend_from_slice(&0u16.to_be_bytes());
        table.extend_from_slice(&(records.len() as u16).to_be_bytes());
        table.extend_from_slice(&(storage as u16).to_be_bytes());
        let mut strings = Vec::new();
        for (p, e, l, id, bytes) in records {
            for v in [*p, *e, *l, *id, bytes.len() as u16, strings.len() as u16] {
                table.extend_from_slice(&v.to_be_bytes());
            }
            strings.extend_from_slice(bytes);
        }
        table.extend_from_slice(&strings);
        table
    }

    /// A minimal sfnt holding only a `name` table, enough for the raw reader.
    fn wrap_in_font(name: &[u8]) -> Vec<u8> {
        let mut font = vec![0, 1, 0, 0, 0, 1, 0, 16, 0, 0, 0, 0];
        font.extend_from_slice(b"name");
        font.extend_from_slice(&0u32.to_be_bytes());
        font.extend_from_slice(&28u32.to_be_bytes());
        font.extend_from_slice(&(name.len() as u32).to_be_bytes());
        font.extend_from_slice(name);
        font
    }
}
