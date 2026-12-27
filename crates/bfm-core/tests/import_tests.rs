use bfm_core::fontparse::FontFormat;
use bfm_core::library::{self, FolderImportError, ImportError};
use bfm_core::{CancelToken, FontFileId};

use crate::common::{TestLibrary, fixture_path};

#[test]
fn ttf_otf_and_ttc_store_files_and_faces() {
    let mut lib = TestLibrary::new();
    let ttf = library::import_file(lib.db.conn_mut(), &fixture_path("go-regular.ttf")).unwrap();
    assert_eq!(ttf.face_count, 1);
    // The OTF fixture has the same bytes (TrueType outlines included), so it is
    // a duplicate file.
    let otf = library::import_file(lib.db.conn_mut(), &fixture_path("go-regular.otf"));
    assert!(matches!(otf, Err(ImportError::DuplicateFile(_))), "{otf:?}");

    let mut other = TestLibrary::new();
    let otf = library::import_file(other.db.conn_mut(), &fixture_path("go-regular.otf")).unwrap();
    assert_eq!(otf.face_count, 1);
    let rows = library::list_fonts(other.db.conn()).unwrap();
    assert_eq!(rows[0].format, FontFormat::Otf);

    let mut collection = TestLibrary::new();
    let ttc = library::import_file(
        collection.db.conn_mut(),
        &fixture_path("go-regular-bold.ttc"),
    )
    .unwrap();
    assert_eq!(ttc.face_count, 2);
    assert_eq!(collection.count("font_files"), 1);
    assert_eq!(collection.count("fonts"), 2);
    assert_eq!(collection.count("font_file_faces"), 2);
    let rows = library::list_fonts(collection.db.conn()).unwrap();
    let indexes: Vec<_> = rows
        .iter()
        .map(|r| (r.subfamily_name.as_str(), r.collection_index))
        .collect();
    assert_eq!(indexes, [("Regular", 0), ("Bold", 1)]);
}

#[test]
fn file_metadata_and_raw_names_are_stored() {
    let mut lib = TestLibrary::new();
    let imported =
        library::import_file(lib.db.conn_mut(), &fixture_path("go-regular.ttf")).unwrap();
    let (name, format, size, faces, sha): (String, String, i64, i64, String) = lib
        .db
        .conn()
        .query_row(
            "SELECT original_filename, format, byte_size, face_count, sha256 FROM font_files WHERE id = ?1",
            [imported.font_file_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .unwrap();
    assert_eq!(name, "go-regular.ttf");
    assert_eq!(format, "ttf");
    assert_eq!(
        size as usize,
        std::fs::read(fixture_path("go-regular.ttf")).unwrap().len()
    );
    assert_eq!(faces, 1);
    assert_eq!(sha.len(), 64);
    assert_eq!(sha, sha.to_lowercase());
    assert!(lib.count("font_names") > 5);
    let (family, normalized): (String, String) = lib
        .db
        .conn()
        .query_row(
            "SELECT family_name, normalized_family_name FROM fonts",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((family.as_str(), normalized.as_str()), ("Go", "go"));
}

#[test]
fn duplicate_files_and_faces_are_rejected() {
    let mut lib = TestLibrary::new();
    library::import_file(lib.db.conn_mut(), &fixture_path("go-regular.ttf")).unwrap();
    let again = library::import_file(lib.db.conn_mut(), &fixture_path("go-regular.ttf"));
    assert!(matches!(again, Err(ImportError::DuplicateFile(_))));
    // The collection's Regular face is already in the library.
    let ttc = library::import_file(lib.db.conn_mut(), &fixture_path("go-regular-bold.ttc"));
    assert!(matches!(ttc, Err(ImportError::DuplicateFace { .. })));
    assert_eq!(lib.count("font_files"), 1);
    assert_eq!(lib.count("fonts"), 1);
}

/// The fixture is a collection of two Go Regular faces.
#[test]
fn conflicting_collection_is_rejected_whole() {
    let mut lib = TestLibrary::new();
    let result = library::import_file(
        lib.db.conn_mut(),
        &fixture_path("conflicting-collection.ttc"),
    );
    assert!(matches!(
        result,
        Err(ImportError::DuplicateFaceInFile { .. })
    ));
    assert!(result.unwrap_err().is_duplicate());
    assert_eq!(lib.count("font_files"), 0);
}

#[test]
fn a_failed_insert_rolls_back_everything() {
    let mut lib = TestLibrary::new();
    // Make the first face_names insert fail after the BLOB row was written.
    lib.db
        .conn()
        .execute_batch(
            "CREATE TRIGGER fail_names BEFORE INSERT ON font_names
             BEGIN SELECT RAISE(ABORT, 'boom'); END;",
        )
        .unwrap();
    let result = library::import_file(lib.db.conn_mut(), &fixture_path("go-regular-bold.ttc"));
    assert!(matches!(result, Err(ImportError::Db(_))), "{result:?}");
    assert_eq!(lib.count("font_files"), 0);
    assert_eq!(lib.count("fonts"), 0);
    assert_eq!(lib.count("font_file_faces"), 0);
}

#[test]
fn unsupported_extensions_and_corrupt_files_are_unsupported() {
    let mut lib = TestLibrary::new();
    let txt = lib.dir.path().join("notes.txt");
    std::fs::write(&txt, "hello").unwrap();
    assert!(matches!(
        library::import_file(lib.db.conn_mut(), &txt),
        Err(ImportError::UnsupportedExtension(_))
    ));
    let corrupt = lib.dir.path().join("corrupt.ttf");
    std::fs::write(&corrupt, "definitely not a font").unwrap();
    assert!(matches!(
        library::import_file(lib.db.conn_mut(), &corrupt),
        Err(ImportError::Unparseable(_))
    ));
    let missing = library::import_file(lib.db.conn_mut(), &fixture_path("missing-family.ttf"));
    assert!(matches!(missing, Err(ImportError::Unparseable(_))));
}

#[test]
fn folder_import_walks_nested_folders_and_classifies_outcomes() {
    let mut lib = TestLibrary::new();
    let folder = lib.folder_with(
        "fonts",
        &[
            ("a/go-regular.ttf", "go-regular.ttf"),
            ("b/c/go-regular-copy.ttf", "go-regular.ttf"),
            ("b/go-regular.otf", "go-regular.otf"),
            ("missing-subfamily.ttf", "missing-subfamily.ttf"),
            ("readme.md", "README.md"),
        ],
    );
    std::fs::write(folder.join("corrupt.ttf"), "nope").unwrap();

    let result = library::import_folder(lib.db.conn_mut(), &folder, &CancelToken::new()).unwrap();
    assert_eq!(result.imported.len(), 1, "{result:#?}");
    // A duplicate file (the copy) and a duplicate face (the OTF, then the
    // missing-subfamily variant shares Go/Regular too).
    assert_eq!(result.skipped.len(), 3, "{result:#?}");
    assert_eq!(result.file_errors.len(), 1);
    assert!(result.file_errors[0].path.ends_with("corrupt.ttf"));
    assert_eq!(result.imported_face_count(), 1);
}

#[test]
fn folder_import_rejects_missing_roots_and_files() {
    let mut lib = TestLibrary::new();
    let missing = lib.dir.path().join("nope");
    assert!(matches!(
        library::import_folder(lib.db.conn_mut(), &missing, &CancelToken::new()),
        Err(FolderImportError::NotFound(_))
    ));
    assert!(matches!(
        library::import_folder(
            lib.db.conn_mut(),
            &fixture_path("go-regular.ttf"),
            &CancelToken::new()
        ),
        Err(FolderImportError::NotADirectory(_))
    ));
}

#[test]
fn folder_import_of_an_empty_folder_is_empty() {
    let mut lib = TestLibrary::new();
    let folder = lib.folder_with("empty", &[]);
    let result = library::import_folder(lib.db.conn_mut(), &folder, &CancelToken::new()).unwrap();
    assert_eq!(result, Default::default());
}

#[test]
fn folder_import_stops_on_cancellation() {
    let mut lib = TestLibrary::new();
    let folder = lib.folder_with("fonts", &[("go-regular.ttf", "go-regular.ttf")]);
    let cancel = CancelToken::new();
    cancel.cancel();
    assert!(matches!(
        library::import_folder(lib.db.conn_mut(), &folder, &cancel),
        Err(FolderImportError::Cancelled(_))
    ));
    assert_eq!(lib.count("font_files"), 0);
}

#[test]
fn delete_removes_file_faces_and_names_and_records_missing_ids() {
    let mut lib = TestLibrary::new();
    let imported =
        library::import_file(lib.db.conn_mut(), &fixture_path("go-regular-bold.ttc")).unwrap();
    let result =
        library::delete_files(lib.db.conn_mut(), &[imported.font_file_id, FontFileId(999)])
            .unwrap();
    assert_eq!(result.deleted, [imported.font_file_id]);
    assert_eq!(result.not_found, [FontFileId(999)]);
    for table in ["font_files", "fonts", "font_file_faces", "font_names"] {
        assert_eq!(lib.count(table), 0, "{table}");
    }
}

#[test]
fn list_rows_are_by_family_then_by_weight() {
    let mut lib = TestLibrary::new();
    library::import_file(
        lib.db.conn_mut(),
        &fixture_path("typographic-family-precedence.ttf"),
    )
    .unwrap();
    library::import_file(lib.db.conn_mut(), &fixture_path("go-regular-bold.ttc")).unwrap();
    let rows = library::list_fonts(lib.db.conn()).unwrap();
    let names: Vec<_> = rows
        .iter()
        .map(|r| format!("{} {}", r.family_name, r.subfamily_name))
        .collect();
    assert_eq!(names, ["Foo Black", "Go Regular", "Go Bold"]);
}
