//! Low-level sfnt container handling: the collection header, the table
//! directory, and writing a standalone font from a set of tables.
//!
//! Everything here is a pure function of byte slices. `read-fonts` is used for
//! reading table contents elsewhere; it does not write fonts, so extraction and
//! the specimen rename are done here.

use std::borrow::Cow;

use thiserror::Error;

/// `ttcf`, the tag that starts a TrueType/OpenType collection.
const TTC_TAG: [u8; 4] = *b"ttcf";
const TRUETYPE: [u8; 4] = [0x00, 0x01, 0x00, 0x00];
const CFF: [u8; 4] = *b"OTTO";
const APPLE_TRUETYPE: [u8; 4] = *b"true";

/// The value `head.checkSumAdjustment` makes the whole file sum to.
const CHECKSUM_MAGIC: u32 = 0xB1B0_AFBA;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SfntError {
    #[error("font data too short")]
    TooShort,
    #[error("unsupported sfnt collection header")]
    UnsupportedHeader,
    #[error("collection has no faces")]
    EmptyCollection,
    #[error("collection offset table is truncated")]
    TruncatedOffsets,
    #[error("collection face offset {0} is outside file")]
    FaceOffsetOutside(u32),
    #[error("collection index {index} out of range ({count} faces)")]
    IndexOutOfRange { index: u32, count: u32 },
    #[error("font table directory is truncated")]
    TruncatedDirectory,
    #[error("font table records exceed file length")]
    TruncatedRecords,
    #[error("{0} table exceeds file length")]
    TableOutside(String),
    #[error("{0} table not found")]
    TableMissing(String),
    #[error("{0} table is malformed")]
    MalformedTable(String),
}

/// One entry of a face's table directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TableRecord {
    pub tag: [u8; 4],
    pub checksum: u32,
    pub offset: u32,
    pub length: u32,
}

impl TableRecord {
    fn tag_name(&self) -> String {
        String::from_utf8_lossy(&self.tag).into_owned()
    }

    /// The table's bytes, already bounds-checked by [`table_directory`].
    fn bytes<'a>(&self, data: &'a [u8]) -> &'a [u8] {
        &data[self.offset as usize..self.offset as usize + self.length as usize]
    }
}

/// A face's table directory, with every table checked against the file length.
#[derive(Debug, Clone)]
pub struct TableDirectory {
    pub sfnt_version: [u8; 4],
    pub records: Vec<TableRecord>,
}

impl TableDirectory {
    pub fn find(&self, tag: &[u8; 4]) -> Option<&TableRecord> {
        self.records.iter().find(|record| &record.tag == tag)
    }
}

fn be_u16(data: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([data[at], data[at + 1]])
}

fn be_u32(data: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]])
}

/// Whether `data` starts with a collection header.
pub fn is_collection(data: &[u8]) -> bool {
    data.len() >= 4 && data[..4] == TTC_TAG
}

/// The offset of every face's table directory. A single-font file is a
/// collection of one face at offset 0. Only `ttcf`, `0x00010000`, `OTTO` and
/// `true` headers are accepted.
pub fn face_offsets(data: &[u8]) -> Result<Vec<u32>, SfntError> {
    if data.len() < 12 {
        return Err(SfntError::TooShort);
    }
    let header: [u8; 4] = data[..4].try_into().expect("four bytes");
    match header {
        TTC_TAG => {
            let count = be_u32(data, 8);
            if count == 0 {
                return Err(SfntError::EmptyCollection);
            }
            if count as usize > (data.len() - 12) / 4 {
                return Err(SfntError::TruncatedOffsets);
            }
            (0..count as usize)
                .map(|i| {
                    let offset = be_u32(data, 12 + i * 4);
                    if offset as usize >= data.len() {
                        Err(SfntError::FaceOffsetOutside(offset))
                    } else {
                        Ok(offset)
                    }
                })
                .collect()
        }
        TRUETYPE | CFF | APPLE_TRUETYPE => Ok(vec![0]),
        _ => Err(SfntError::UnsupportedHeader),
    }
}

/// The offset of one face's table directory in a collection. The other faces'
/// offsets are not looked at.
pub fn face_offset(collection: &[u8], index: u32) -> Result<u32, SfntError> {
    if collection.len() < 12 {
        return Err(SfntError::TooShort);
    }
    let count = be_u32(collection, 8);
    if index >= count {
        return Err(SfntError::IndexOutOfRange { index, count });
    }
    let offset_at = 12 + index as usize * 4;
    if offset_at + 4 > collection.len() {
        return Err(SfntError::TruncatedOffsets);
    }
    Ok(be_u32(collection, offset_at))
}

/// How many bytes at the start of a file [`face_offsets`] reads, as its first
/// 12 bytes declare. May be more than the file holds.
pub fn header_len(data: &[u8]) -> usize {
    if data.len() >= 12 && is_collection(data) {
        (be_u32(data, 8) as usize)
            .saturating_mul(4)
            .saturating_add(12)
    } else {
        12
    }
}

/// The part of a table directory before its records.
pub const DIRECTORY_HEADER_LEN: usize = 12;

/// How many bytes at `base` [`table_directory`] reads, as the directory's
/// header declares. May be more than the file holds.
pub fn directory_len(data: &[u8], base: u32) -> usize {
    let count_at = base as usize + 4;
    if count_at + 2 > data.len() {
        return DIRECTORY_HEADER_LEN;
    }
    DIRECTORY_HEADER_LEN + be_u16(data, count_at) as usize * 16
}

/// Reads the table directory at `base`, bounds-checking the directory and
/// every table against the file length.
pub fn table_directory(data: &[u8], base: u32) -> Result<TableDirectory, SfntError> {
    let base = base as usize;
    if base.checked_add(12).is_none_or(|end| end > data.len()) {
        return Err(SfntError::TruncatedDirectory);
    }
    let sfnt_version: [u8; 4] = data[base..base + 4].try_into().expect("four bytes");
    let count = be_u16(data, base + 4) as usize;
    let directory_end = base + 12 + count * 16;
    if directory_end > data.len() {
        return Err(SfntError::TruncatedRecords);
    }
    let records = (0..count)
        .map(|i| {
            let at = base + 12 + i * 16;
            let record = TableRecord {
                tag: data[at..at + 4].try_into().expect("four bytes"),
                checksum: be_u32(data, at + 4),
                offset: be_u32(data, at + 8),
                length: be_u32(data, at + 12),
            };
            let end = record.offset as u64 + record.length as u64;
            if end > data.len() as u64 {
                return Err(SfntError::TableOutside(record.tag_name()));
            }
            Ok(record)
        })
        .collect::<Result<_, _>>()?;
    Ok(TableDirectory {
        sfnt_version,
        records,
    })
}

/// The bytes of one table of the face at `base`.
pub fn find_table<'a>(data: &'a [u8], base: u32, tag: &[u8; 4]) -> Result<&'a [u8], SfntError> {
    let directory = table_directory(data, base)?;
    directory
        .find(tag)
        .map(|record| record.bytes(data))
        .ok_or_else(|| SfntError::TableMissing(String::from_utf8_lossy(tag).into_owned()))
}

/// Returns a standalone font for the face at `index`. A file that is not a
/// collection is returned unchanged.
pub fn extract_face(data: &[u8], index: u32) -> Result<Cow<'_, [u8]>, SfntError> {
    if data.len() < 12 {
        return Err(SfntError::TooShort);
    }
    if !is_collection(data) {
        return Ok(Cow::Borrowed(data));
    }
    let base = face_offset(data, index)?;
    let directory = table_directory(data, base)?;
    let tables = directory
        .records
        .iter()
        .map(|record| OutputTable {
            tag: record.tag,
            checksum: record.checksum,
            bytes: Cow::Borrowed(record.bytes(data)),
        })
        .collect();
    Ok(Cow::Owned(assemble(directory.sfnt_version, tables)))
}

struct OutputTable<'a> {
    tag: [u8; 4],
    checksum: u32,
    bytes: Cow<'a, [u8]>,
}

/// Writes a standalone sfnt: tables sorted by tag, each 4-byte aligned and
/// padded, the binary-search fields recomputed, and `head.checkSumAdjustment`
/// recomputed over the whole output.
fn assemble(sfnt_version: [u8; 4], mut tables: Vec<OutputTable<'_>>) -> Vec<u8> {
    tables.sort_by_key(|table| table.tag);
    let count = tables.len();
    let header_len = 12 + count * 16;
    let body_len: usize = tables.iter().map(|t| align4(t.bytes.len())).sum();
    let mut out = Vec::with_capacity(header_len + body_len);
    out.extend_from_slice(&sfnt_version);
    out.extend_from_slice(&(count as u16).to_be_bytes());
    let (search_range, entry_selector, range_shift) = directory_sizing(count);
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_selector.to_be_bytes());
    out.extend_from_slice(&range_shift.to_be_bytes());
    out.resize(header_len, 0);

    let mut head_at = None;
    for (i, table) in tables.iter().enumerate() {
        let offset = out.len();
        if &table.tag == b"head" {
            head_at = Some(offset);
        }
        out.extend_from_slice(&table.bytes);
        out.resize(offset + align4(table.bytes.len()), 0);

        let at = 12 + i * 16;
        out[at..at + 4].copy_from_slice(&table.tag);
        out[at + 4..at + 8].copy_from_slice(&table.checksum.to_be_bytes());
        out[at + 8..at + 12].copy_from_slice(&(offset as u32).to_be_bytes());
        out[at + 12..at + 16].copy_from_slice(&(table.bytes.len() as u32).to_be_bytes());
    }

    if let Some(head) = head_at
        && head + 12 <= out.len()
    {
        out[head + 8..head + 12].fill(0);
        let adjustment = CHECKSUM_MAGIC.wrapping_sub(checksum(&out));
        out[head + 8..head + 12].copy_from_slice(&adjustment.to_be_bytes());
    }
    out
}

/// `searchRange`, `entrySelector` and `rangeShift` for a table count.
pub fn directory_sizing(count: usize) -> (u16, u16, u16) {
    let mut entries = 1usize;
    let mut log2 = 0u16;
    while entries * 2 <= count {
        entries *= 2;
        log2 += 1;
    }
    let search_range = entries * 16;
    (
        search_range as u16,
        log2,
        (count * 16).saturating_sub(search_range) as u16,
    )
}

/// The sfnt checksum: the sum of big-endian u32 words, with the last partial
/// word zero-padded.
pub fn checksum(data: &[u8]) -> u32 {
    // Whole words apart from the tail, so the loop vectorises.
    let (words, tail) = data.as_chunks::<4>();
    let mut last = [0u8; 4];
    last[..tail.len()].copy_from_slice(tail);
    words.iter().chain([&last]).fold(0u32, |sum, word| {
        sum.wrapping_add(u32::from_be_bytes(*word))
    })
}

fn align4(n: usize) -> usize {
    (n + 3) & !3
}

/// Returns a standalone font for the face at `index` whose `name` table
/// carries only the synthetic `family`, with subfamily `Regular`. Every other
/// table is kept verbatim. The index of a file that is not a collection is
/// ignored, as in [`extract_face`].
pub fn extract_renamed(data: &[u8], index: u32, family: &str) -> Result<Vec<u8>, SfntError> {
    let base = if is_collection(data) {
        face_offset(data, index)?
    } else {
        face_offsets(data)?;
        0
    };
    let directory = table_directory(data, base)?;
    let name = synthetic_name_table(family);
    let mut tables: Vec<OutputTable<'_>> = directory
        .records
        .iter()
        .filter(|record| &record.tag != b"name")
        .map(|record| OutputTable {
            tag: record.tag,
            checksum: record.checksum,
            bytes: Cow::Borrowed(record.bytes(data)),
        })
        .collect();
    tables.push(OutputTable {
        tag: *b"name",
        checksum: checksum(&name),
        bytes: Cow::Owned(name),
    });
    // The head table's own checksum is computed with checkSumAdjustment as 0,
    // so rewriting the adjustment never invalidates the directory entry.
    Ok(assemble(directory.sfnt_version, tables))
}

/// A PostScript-safe form of a name: printable ASCII without the characters
/// PostScript reserves, at most 63 characters.
pub fn postscript_safe(name: &str) -> String {
    let safe: String = name
        .chars()
        .filter(|c| c.is_ascii_graphic() && !"[](){}<>/%".contains(*c))
        .take(63)
        .collect();
    if safe.is_empty() { "font".into() } else { safe }
}

/// A format-0 `name` table with Windows (3/1/0x409) and Macintosh (1/0/0)
/// records for name IDs 1, 2, 4, 6, 16 and 17.
fn synthetic_name_table(family: &str) -> Vec<u8> {
    let postscript = postscript_safe(family);
    let values: [(u16, &str); 6] = [
        (1, family),
        (2, "Regular"),
        (4, family),
        (6, &postscript),
        (16, family),
        (17, "Regular"),
    ];
    // Records must be sorted by platform, encoding, language, then name ID.
    let platforms: [(u16, u16, u16); 2] = [(1, 0, 0), (3, 1, 0x0409)];

    let mut records = Vec::new();
    let mut strings = Vec::new();
    for (platform, encoding, language) in platforms {
        for (name_id, value) in values {
            let encoded: Vec<u8> = if platform == 3 {
                value.encode_utf16().flat_map(u16::to_be_bytes).collect()
            } else {
                // The synthetic names are ASCII, which Mac Roman shares.
                value
                    .chars()
                    .map(|c| if c.is_ascii() { c as u8 } else { b'?' })
                    .collect()
            };
            records.push((
                platform,
                encoding,
                language,
                name_id,
                encoded.len() as u16,
                strings.len() as u16,
            ));
            strings.extend_from_slice(&encoded);
        }
    }

    let storage_offset = 6 + records.len() * 12;
    let mut table = Vec::with_capacity(storage_offset + strings.len());
    table.extend_from_slice(&0u16.to_be_bytes());
    table.extend_from_slice(&(records.len() as u16).to_be_bytes());
    table.extend_from_slice(&(storage_offset as u16).to_be_bytes());
    for (platform, encoding, language, name_id, length, offset) in records {
        for field in [platform, encoding, language, name_id, length, offset] {
            table.extend_from_slice(&field.to_be_bytes());
        }
    }
    table.extend_from_slice(&strings);
    table
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directory_sizing_matches_the_spec() {
        assert_eq!(directory_sizing(1), (16, 0, 0));
        assert_eq!(directory_sizing(10), (128, 3, 32));
        assert_eq!(directory_sizing(16), (256, 4, 0));
    }

    #[test]
    fn checksum_pads_the_last_word() {
        assert_eq!(checksum(&[0, 0, 0, 1, 0, 0, 0, 2]), 3);
        assert_eq!(checksum(&[1]), 0x0100_0000);
        assert_eq!(checksum(&[0, 0, 0, 1, 0, 2, 3]), 0x0002_0301);
        assert_eq!(checksum(&[]), 0);
    }

    #[test]
    fn unknown_headers_are_rejected() {
        assert_eq!(
            face_offsets(b"wOFFxxxxxxxxxxxx"),
            Err(SfntError::UnsupportedHeader)
        );
        assert_eq!(face_offsets(b"OTTO"), Err(SfntError::TooShort));
    }

    #[test]
    fn collection_offsets_are_bounds_checked() {
        let mut data = b"ttcf\x00\x01\x00\x00".to_vec();
        data.extend_from_slice(&2u32.to_be_bytes());
        data.extend_from_slice(&0u32.to_be_bytes());
        assert_eq!(face_offsets(&data), Err(SfntError::TruncatedOffsets));
        data.extend_from_slice(&999u32.to_be_bytes());
        assert_eq!(face_offsets(&data), Err(SfntError::FaceOffsetOutside(999)));
    }

    #[test]
    fn postscript_safe_strips_reserved_characters() {
        assert_eq!(postscript_safe("bfm-0123 (x)"), "bfm-0123x");
        assert_eq!(postscript_safe("é"), "font");
    }
}
