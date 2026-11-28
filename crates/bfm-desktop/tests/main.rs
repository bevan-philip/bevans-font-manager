//! Headless tests of the library window: a real database in a temporary
//! folder, a test window, and the view's public operations. Install is not
//! exercised here because it registers fonts with the real OS; the library
//! layer's tests cover it with an injected registration step.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use bfm_core::SecretString;
use bfm_core::db;
use bfm_desktop::app::{self, AppView};
use bfm_desktop::appearance::{self, Appearance};
use bfm_desktop::specimen::Specimen;
use bfm_desktop::worker::{Library, Workers};
use gpui_kit::component::{ActiveTheme as _, Root};
use gpui_kit::{AppContext as _, Entity, TestAppContext, VisualTestContext};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/fonts")
        .join(name)
}

/// Runs the UI until `done` holds. Library work runs on worker threads the
/// test scheduler does not drive, so this polls.
fn settle(cx: &mut VisualTestContext, mut done: impl FnMut(&mut VisualTestContext) -> bool) {
    let start = Instant::now();
    loop {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        assert!(start.elapsed() < Duration::from_secs(60), "timed out");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn idle(cx: &mut VisualTestContext, view: &Entity<AppView>) {
    settle(cx, |cx| view.read_with(cx, |v, _| !v.is_busy()));
}

struct Harness {
    _dir: tempfile::TempDir,
    db_path: PathBuf,
    appearance_path: PathBuf,
    workers: Workers,
}

/// Opens a window over a fresh library at `<tmp>/fonts.db`.
fn open(cx: &mut TestAppContext) -> (Harness, Entity<AppView>, &mut VisualTestContext) {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("fonts.db");
    let library = Library::new(db::open(&db_path).unwrap().database);
    let workers = Workers::default();
    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_kit::init(cx);
        app::init(cx);
    });
    let view_workers = workers.clone();
    let appearance_path = dir.path().join("settings").join("appearance");
    let store = appearance::Store::at(appearance_path.clone());
    let (root, cx) = cx.add_window_view(move |window, cx| {
        let view = cx.new(|cx| AppView::new(library, view_workers, store, window, cx));
        Root::new(view, window, cx)
    });
    let view = root.read_with(cx, |root, _| {
        root.view().clone().downcast::<AppView>().unwrap()
    });
    idle(cx, &view);
    (
        Harness {
            _dir: dir,
            db_path,
            appearance_path,
            workers,
        },
        view,
        cx,
    )
}

fn import(cx: &mut VisualTestContext, view: &Entity<AppView>, paths: &[PathBuf]) {
    let paths = paths.to_vec();
    view.update_in(cx, |v, window, cx| v.import_paths(paths, window, cx));
    idle(cx, view);
}

#[gpui_kit::test]
fn an_empty_library_then_imports_select_and_search(cx: &mut TestAppContext) {
    let (harness, view, cx) = open(cx);
    view.read_with(cx, |v, _| {
        assert!(v.rows().is_empty());
        assert!(v.selected().is_none());
        assert_eq!(
            v.status(),
            "Library refreshed. Select a font to preview it."
        );
    });

    import(
        cx,
        &view,
        &[
            fixture("go-regular-bold.ttc"),
            fixture("typographic-family-precedence.ttf"),
        ],
    );
    view.read_with(cx, |v, _| {
        assert_eq!(
            v.status(),
            "Imported 2 files; skipped 0 duplicates; 0 errors."
        );
        assert_eq!(v.rows().len(), 3);
        // The first visible row is selected and its specimen starts loading.
        assert_eq!(v.selected().map(|r| r.family_name.as_str()), Some("Foo"));
        assert!(!matches!(v.specimen(), Specimen::None));
    });

    // Selecting a collection face loads that face.
    view.update(cx, |v, cx| v.select_index(1, cx));
    settle(cx, |cx| {
        view.read_with(cx, |v, _| !matches!(v.specimen(), Specimen::Loading { .. }))
    });
    view.read_with(cx, |v, _| {
        let selected = v.selected().unwrap();
        assert_eq!(
            (selected.subfamily_name.as_str(), selected.collection_index),
            ("Bold", 1)
        );
    });

    // The typographic fixture keeps Go Regular's full name, so it matches too.
    view.update_in(cx, |v, window, cx| v.set_query("  GO reg ", window, cx));
    view.read_with(cx, |v, _| {
        assert_eq!(v.visible().len(), 2);
        // The selection (Go Bold) is no longer visible: the first row is.
        assert_eq!(v.selected().unwrap().family_name, "Foo");
    });
    view.update_in(cx, |v, window, cx| v.set_query("go bold", window, cx));
    view.read_with(cx, |v, _| {
        assert_eq!(v.visible().len(), 1);
        assert_eq!(v.selected().unwrap().subfamily_name, "Bold");
    });
    view.update_in(cx, |v, window, cx| v.set_query("ttc", window, cx));
    view.read_with(cx, |v, _| assert_eq!(v.visible().len(), 2));
    view.update_in(cx, |v, window, cx| {
        v.set_query("nothing like this", window, cx)
    });
    view.read_with(cx, |v, _| {
        assert!(v.visible().is_empty());
        assert!(v.selected().is_none());
    });
    harness.workers.shutdown();
}

#[gpui_kit::test]
fn appearance_switches_the_theme_and_is_saved(cx: &mut TestAppContext) {
    let (harness, view, cx) = open(cx);
    view.read_with(cx, |v, _| assert_eq!(v.appearance(), Appearance::System));
    assert!(!harness.appearance_path.exists());

    view.update_in(cx, |v, window, cx| {
        v.set_appearance(Appearance::Dark, window, cx)
    });
    cx.run_until_parked();
    assert!(cx.update(|_, cx| cx.theme().is_dark()));
    let store = appearance::Store::at(harness.appearance_path.clone());
    assert_eq!(store.load(), Appearance::Dark);

    view.update_in(cx, |v, window, cx| {
        v.set_appearance(Appearance::Light, window, cx)
    });
    cx.run_until_parked();
    assert!(!cx.update(|_, cx| cx.theme().is_dark()));
    assert_eq!(store.load(), Appearance::Light);
    harness.workers.shutdown();
}

#[gpui_kit::test]
fn duplicate_imports_are_skipped(cx: &mut TestAppContext) {
    let (harness, view, cx) = open(cx);
    import(cx, &view, &[fixture("go-regular.ttf")]);
    import(
        cx,
        &view,
        &[
            fixture("go-regular.ttf"),
            fixture("go-regular-bold.ttc"),
            fixture("missing-family.ttf"),
        ],
    );
    view.read_with(cx, |v, _| {
        assert_eq!(
            v.status(),
            "Imported 0 files; skipped 2 duplicates; 1 errors."
        );
        assert_eq!(v.rows().len(), 1);
    });
    harness.workers.shutdown();
}

#[gpui_kit::test]
fn delete_removes_the_file(cx: &mut TestAppContext) {
    let (harness, view, cx) = open(cx);
    import(
        cx,
        &view,
        &[
            fixture("go-regular-bold.ttc"),
            fixture("typographic-family-precedence.ttf"),
        ],
    );
    let file = view.read_with(cx, |v, _| {
        v.rows()
            .iter()
            .find(|r| r.family_name == "Go")
            .unwrap()
            .font_file_id
    });
    view.update_in(cx, |v, window, cx| v.delete_file(file, window, cx));
    idle(cx, &view);
    view.read_with(cx, |v, _| {
        assert_eq!(v.rows().len(), 1);
        assert_eq!(v.status(), "Font file removed from the library.");
    });
    harness.workers.shutdown();
}

#[gpui_kit::test]
fn backup_round_trip_wrong_passphrase_and_overwrite_protection(cx: &mut TestAppContext) {
    let (harness, view, cx) = open(cx);
    import(cx, &view, &[fixture("go-regular-bold.ttc")]);
    let archive = harness.db_path.with_file_name("backup.db.age");
    let secret = || SecretString::from("correct horse".to_string());

    let target = archive.clone();
    view.update_in(cx, |v, window, cx| {
        v.export_backup(target, secret(), window, cx)
    });
    idle(cx, &view);
    view.read_with(cx, |v, _| {
        assert!(
            v.status().starts_with("Encrypted backup exported to"),
            "{}",
            v.status()
        )
    });

    // Export never overwrites.
    let target = archive.clone();
    view.update_in(cx, |v, window, cx| {
        v.export_backup(target, secret(), window, cx)
    });
    idle(cx, &view);
    view.read_with(cx, |v, _| {
        assert!(
            v.status().starts_with("Operation failed:"),
            "{}",
            v.status()
        )
    });

    // Change the library, then a wrong passphrase leaves it usable and unchanged.
    import(cx, &view, &[fixture("typographic-family-precedence.ttf")]);
    let source = archive.clone();
    view.update_in(cx, |v, window, cx| {
        v.import_backup(source, SecretString::from("wrong".to_string()), window, cx)
    });
    idle(cx, &view);
    view.read_with(cx, |v, _| {
        assert!(
            v.status()
                .contains("incorrect passphrase or corrupted backup"),
            "{}",
            v.status()
        );
        assert_eq!(v.rows().len(), 3);
    });

    // The right passphrase restores the backup and keeps the old library.
    let source = archive.clone();
    view.update_in(cx, |v, window, cx| {
        v.import_backup(source, secret(), window, cx)
    });
    idle(cx, &view);
    view.read_with(cx, |v, _| {
        assert!(
            v.status()
                .starts_with("Backup imported. Previous library saved to"),
            "{}",
            v.status()
        );
        assert_eq!(v.rows().len(), 2);
        assert!(!v.knowledge().is_scanned());
    });
    assert!(harness.db_path.with_file_name("fonts.db.bak").exists());
    harness.workers.shutdown();
}
