use bfm_core::FontFileId;
use bfm_core::fontparse::{self, FaceKey};
use bfm_core::library::{self, FaceDataError};
use bfm_core::sfnt;

use crate::common::{TestLibrary, fixture, fixture_path};

/// A standalone font's whole-file checksum, which `checkSumAdjustment` makes
/// equal to the magic number.
fn assert_valid_standalone(font: &[u8]) {
    assert!(!sfnt::is_collection(font));
    assert_eq!(font.len() % 4, 0);
    assert_eq!(sfnt::checksum(font), 0xB1B0_AFBA);
    let directory = sfnt::table_directory(font, 0).unwrap();
    for record in &directory.records {
        assert_eq!(record.offset % 4, 0);
        let bytes = &font[record.offset as usize..(record.offset + record.length) as usize];
        if &record.tag != b"head" {
            assert_eq!(sfnt::checksum(bytes), record.checksum, "{:?}", record.tag);
        }
    }
    let tags: Vec<_> = directory.records.iter().map(|r| r.tag).collect();
    let mut sorted = tags.clone();
    sorted.sort();
    assert_eq!(tags, sorted);
    read_fonts::FontRef::new(font).unwrap();
}

#[test]
fn both_faces_of_a_collection_round_trip() {
    let ttc = fixture("go-regular-bold.ttc");
    for (index, style) in [(0, "Regular"), (1, "Bold")] {
        let face = sfnt::extract_face(&ttc, index).unwrap();
        assert_valid_standalone(&face);
        let parsed = fontparse::parse(&face).unwrap();
        assert_eq!(parsed.faces.len(), 1);
        assert_eq!(parsed.faces[0].names.subfamily, style);
    }
    assert!(sfnt::extract_face(&ttc, 2).is_err());
}

#[test]
fn non_collections_are_returned_unchanged() {
    let ttf = fixture("go-regular.ttf");
    assert_eq!(&*sfnt::extract_face(&ttf, 0).unwrap(), &ttf[..]);
}

#[test]
fn face_data_extracts_from_the_library() {
    let mut lib = TestLibrary::new();
    let imported =
        library::import_file(lib.db.conn_mut(), &fixture_path("go-regular-bold.ttc")).unwrap();
    let bold = library::face_data(lib.db.conn(), imported.font_file_id, 1).unwrap();
    assert_valid_standalone(&bold);
    assert!(matches!(
        library::face_data(lib.db.conn(), FontFileId(42), 0),
        Err(FaceDataError::FileNotFound(FontFileId(42)))
    ));
}

#[test]
fn face_data_on_a_broken_database_is_an_error() {
    let lib = TestLibrary::new();
    lib.db
        .conn()
        .execute_batch("DROP TABLE font_file_faces; DROP TABLE font_files;")
        .unwrap();
    assert!(matches!(
        library::face_data(lib.db.conn(), FontFileId(1), 0),
        Err(FaceDataError::Db(_))
    ));
}

#[test]
fn renamed_faces_carry_only_the_synthetic_family() {
    let ttc = fixture("go-regular-bold.ttc");
    let renamed = sfnt::extract_renamed(&ttc, 1, "bfm-0123456789abcdef").unwrap();
    assert_valid_standalone(&renamed);
    let parsed = fontparse::parse(&renamed).unwrap();
    let names = &parsed.faces[0].names;
    assert_eq!(
        FaceKey::new(&names.family, &names.subfamily),
        FaceKey::new("bfm-0123456789abcdef", "Regular")
    );
    assert_eq!(
        names.postscript_name.as_deref(),
        Some("bfm-0123456789abcdef")
    );
    assert_eq!(names.full_name.as_deref(), Some("bfm-0123456789abcdef"));
    // The rename keeps the face's own weight.
    assert_eq!(fontparse::face_style(&renamed).weight, 600);
    for platform in [1, 3] {
        assert!(
            parsed.faces[0]
                .raw_names
                .iter()
                .any(|r| r.platform_id == platform && r.name_id == 16)
        );
    }
    // A standalone copy of the face renames to the same bytes.
    let bold = sfnt::extract_face(&ttc, 1).unwrap();
    assert!(sfnt::extract_renamed(&bold, 0, "bfm-0123456789abcdef").unwrap() == renamed);
    assert!(sfnt::extract_renamed(&ttc, 2, "x").is_err());
}
