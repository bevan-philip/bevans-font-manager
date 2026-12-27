use bfm_core::fontparse::{self, ParseError};

use crate::common::fixture;

#[test]
fn fixtures_parse_with_the_right_face_counts() {
    for (name, faces) in [
        ("go-regular.ttf", 1),
        ("go-regular.otf", 1),
        ("go-regular-bold.ttc", 2),
    ] {
        let parsed = fontparse::parse(&fixture(name)).unwrap();
        assert_eq!(parsed.faces.len(), faces, "{name}");
    }
}

#[test]
fn go_regular_has_names_and_raw_records() {
    let parsed = fontparse::parse(&fixture("go-regular.ttf")).unwrap();
    let face = &parsed.faces[0];
    assert_eq!(face.collection_index, 0);
    assert_eq!(face.names.family, "Go");
    assert_eq!(face.names.subfamily, "Regular");
    assert!(face.names.full_name.is_some());
    assert!(
        face.raw_names
            .iter()
            .any(|r| r.name_id == 1 && !r.value.is_empty())
    );
}

#[test]
fn collection_faces_are_regular_and_bold() {
    let parsed = fontparse::parse(&fixture("go-regular-bold.ttc")).unwrap();
    let styles: Vec<_> = parsed
        .faces
        .iter()
        .map(|f| f.names.subfamily.as_str())
        .collect();
    assert_eq!(styles, ["Regular", "Bold"]);
    assert_eq!(parsed.faces[1].collection_index, 1);
}

/// The fixture is Go Regular with its name ID 2 records zeroed.
#[test]
fn missing_subfamily_defaults_to_regular() {
    let parsed = fontparse::parse(&fixture("missing-subfamily.ttf")).unwrap();
    assert_eq!(parsed.faces[0].names.subfamily, "Regular");
}

/// The fixture is Go Regular with its name ID 1 records zeroed.
#[test]
fn missing_family_rejects_the_file() {
    let error = fontparse::parse(&fixture("missing-family.ttf")).unwrap_err();
    assert_eq!(error, ParseError::MissingFamily { index: 0 });
    assert!(error.to_string().contains("missing family name"));
}

/// The fixture is Go Regular with name IDs 1, 4 and 6 set to `"false"` and a
/// valid name ID 16 added, as some webfont kits leave a font.
#[test]
fn placeholder_family_with_typographic_name_imports_under_it() {
    let parsed = fontparse::parse(&fixture("sentinel-family-with-typographic.ttf")).unwrap();
    assert_eq!(parsed.faces[0].names.family, "Anton");
}

/// The same corruption without a name ID 16, so no real family name is left.
#[test]
fn placeholder_family_without_typographic_name_is_rejected() {
    let error = fontparse::parse(&fixture("sentinel-family-without-typographic.ttf")).unwrap_err();
    let message = error.to_string();
    assert!(message.contains("placeholder value"), "{message}");
    assert!(message.contains("\"false\""), "{message}");
}

/// The fixture is Go Regular with valid but different legacy names (IDs 1 and
/// 2: `Foo Black`, `Regular`) and typographic names (IDs 16 and 17: `Foo`,
/// `Black`), so the typographic names are not just a fallback for broken ones.
#[test]
fn typographic_names_take_precedence() {
    let parsed = fontparse::parse(&fixture("typographic-family-precedence.ttf")).unwrap();
    assert_eq!(parsed.faces[0].names.family, "Foo");
    assert_eq!(parsed.faces[0].names.subfamily, "Black");
}

#[test]
fn garbage_is_rejected() {
    assert!(fontparse::parse(b"this is not a font at all").is_err());
    let mut truncated = fixture("go-regular.ttf");
    truncated.truncate(200);
    assert!(fontparse::parse(&truncated).is_err());
}

#[test]
fn face_style_reads_os2() {
    let parsed = fixture("go-regular-bold.ttc");
    let bold = bfm_core::sfnt::extract_face(&parsed, 1).unwrap();
    assert_eq!(fontparse::face_style(&bold).weight, 600);
    assert_eq!(
        fontparse::face_style(&fixture("go-regular.ttf")).weight,
        400
    );
}

#[test]
fn face_style_at_reads_a_collection_face_in_place() {
    let collection = fixture("go-regular-bold.ttc");
    let bold = fontparse::face_style_at(&collection, 1);
    assert_eq!((bold.weight, bold.width, bold.italic), (600, 5, false));
    assert_eq!(fontparse::face_style_at(&collection, 0).weight, 400);
    // A face that cannot be read is regular.
    assert_eq!(
        fontparse::face_style_at(&collection, 9),
        fontparse::FaceStyle::default()
    );
}

#[test]
fn parsed_faces_carry_their_style() {
    let parsed = fontparse::parse(&fixture("go-regular-bold.ttc")).unwrap();
    let weights: Vec<u16> = parsed.faces.iter().map(|f| f.style.weight).collect();
    assert_eq!(weights, [400, 600]);
}
