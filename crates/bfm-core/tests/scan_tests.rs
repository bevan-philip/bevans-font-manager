use std::path::PathBuf;

use bfm_core::CancelToken;
use bfm_core::fontparse::FaceKey;
use bfm_core::library;
use bfm_core::sysfonts::{self, Locations, ScanError};

use crate::common::{TestLibrary, fixture_path};

fn locations(dirs: Vec<PathBuf>) -> Locations {
    Locations {
        install_dir: dirs[0].clone(),
        scan_dirs: dirs,
    }
}

#[test]
fn scan_finds_fixtures_and_skips_other_files() {
    let lib = TestLibrary::new();
    let system = lib.folder_with(
        "system",
        &[
            ("go-regular-bold.ttc", "go-regular-bold.ttc"),
            (
                "nested/typographic.ttf",
                "typographic-family-precedence.ttf",
            ),
            ("README.md", "README.md"),
        ],
    );
    std::fs::write(system.join("corrupt.otf"), "garbage").unwrap();
    let missing = lib.dir.path().join("does-not-exist");

    let result = sysfonts::scan(&locations(vec![system, missing]), &CancelToken::new()).unwrap();
    assert_eq!(result.faces.len(), 3);
    assert_eq!(result.file_errors.len(), 1);
    assert!(result.file_errors[0].path.ends_with("corrupt.otf"));
    let set = result.installed_set();
    assert!(set.0.contains(&FaceKey::new("GO", " bold ")));
    assert!(set.0.contains(&FaceKey::new("foo", "black")));
}

#[test]
fn scan_stops_on_cancellation() {
    let lib = TestLibrary::new();
    let system = lib.folder_with("system", &[("go-regular.ttf", "go-regular.ttf")]);
    let cancel = CancelToken::new();
    cancel.cancel();
    assert!(matches!(
        sysfonts::scan(&locations(vec![system]), &cancel),
        Err(ScanError::Cancelled(_))
    ));
}

#[test]
fn match_installed_compares_names() {
    let mut lib = TestLibrary::new();
    library::import_file(lib.db.conn_mut(), &fixture_path("go-regular-bold.ttc")).unwrap();
    let rows = library::list_fonts(lib.db.conn()).unwrap();
    let system = lib.folder_with("system", &[("go.ttf", "go-regular.ttf")]);
    let scan = sysfonts::scan(&locations(vec![system]), &CancelToken::new()).unwrap();
    let states = sysfonts::match_installed(&rows, &scan.installed_set());
    for row in &rows {
        assert_eq!(states[&row.font_id], row.subfamily_name == "Regular");
    }
}
