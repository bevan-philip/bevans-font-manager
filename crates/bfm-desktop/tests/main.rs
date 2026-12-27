//! Headless tests of the library window: a real database in a temporary
//! folder, a test window, and the view's public operations. Install is not
//! exercised here because it registers fonts with the real OS; the library
//! layer's tests cover it with an injected registration step.

use std::path::{Path, PathBuf};

use bfm_core::SecretString;
use bfm_core::db;
use bfm_desktop::app::{self, AppView};
use bfm_desktop::appearance::{self, Appearance};
use bfm_desktop::model::{self, InstallState, Scope, Selection};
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
/// test scheduler does not drive, so between UI runs this waits for them to
/// finish; work they hand back to the UI may start more.
fn settle(
    cx: &mut VisualTestContext,
    workers: &Workers,
    mut done: impl FnMut(&mut VisualTestContext) -> bool,
) {
    loop {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        assert!(
            workers.wait_idle(),
            "nothing is left to run, and still not done"
        );
    }
}

fn idle(cx: &mut VisualTestContext, workers: &Workers, view: &Entity<AppView>) {
    settle(cx, workers, |cx| view.read_with(cx, |v, _| !v.is_busy()));
}

/// Waits for library work and the background system font scan.
fn idle_and_scanned(cx: &mut VisualTestContext, workers: &Workers, view: &Entity<AppView>) {
    settle(cx, workers, |cx| {
        view.read_with(cx, |v, _| !v.is_busy() && !v.is_scanning())
    });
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
    idle_and_scanned(cx, &workers, &view);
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

/// The faces the search and scope keep, across all families.
fn visible_faces(view: &AppView) -> usize {
    view.families().iter().map(|f| f.faces.len()).sum()
}

/// The stored counts are the ones the current rows and knowledge give.
fn assert_counts_current(view: &AppView) {
    let current = model::scope_counts(view.rows(), view.knowledge());
    assert_eq!(view.scope_counts(), current);
}

fn specimen_settled(cx: &mut VisualTestContext, workers: &Workers, view: &Entity<AppView>) {
    settle(cx, workers, |cx| {
        view.read_with(cx, |v, _| !matches!(v.specimen(), Specimen::Loading { .. }))
    });
}

fn import(
    cx: &mut VisualTestContext,
    workers: &Workers,
    view: &Entity<AppView>,
    paths: &[PathBuf],
) {
    let paths = paths.to_vec();
    view.update_in(cx, |v, window, cx| v.import_paths(paths, window, cx));
    idle(cx, workers, view);
}

#[gpui_kit::test]
fn an_empty_library_then_imports_select_and_search(cx: &mut TestAppContext) {
    let (harness, view, cx) = open(cx);
    view.read_with(cx, |v, _| {
        assert!(v.rows().is_empty());
        assert!(v.selection().is_none());
        assert_eq!(
            v.status(),
            "Library refreshed. Select a font to preview it."
        );
    });

    import(
        cx,
        &harness.workers,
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
        assert_counts_current(v);
        // Two families, collapsed; the first is selected.
        let names: Vec<_> = v.families().iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["Foo", "Go"]);
        assert_eq!(v.items().len(), 2);
        assert_eq!(v.selected_family().map(|f| f.name.as_str()), Some("Foo"));
        assert!(v.selected_face().is_none());
        assert!(!matches!(v.specimen(), Specimen::None));
    });

    // Selecting something else stops the load of what was selected before.
    view.update(cx, |v, cx| {
        v.select_index(1, cx);
        let Specimen::Loading { superseded, .. } = v.specimen().clone() else {
            panic!("Go has not been shown before, so it has to load");
        };
        assert!(!superseded.is_cancelled());
        v.select_index(0, cx);
        assert!(superseded.is_cancelled());
        v.select_index(1, cx);
    });

    // A family's specimen has a line for each face, regular before bold.
    specimen_settled(cx, &harness.workers, &view);
    view.read_with(cx, |v, _| {
        let Specimen::Family(lines) = v.specimen() else {
            panic!("expected a family specimen");
        };
        let styles: Vec<_> = lines.iter().map(|l| l.style_name.as_str()).collect();
        assert_eq!(styles, ["Regular", "Bold"]);
        assert!(lines.iter().all(|l| l.font.is_ok()));
    });

    // Expanding Go lists its faces; selecting a collection face loads it.
    let go = view.read_with(cx, |v, _| v.families()[1].key.clone());
    view.update(cx, |v, cx| v.toggle_family(go.clone(), cx));
    view.read_with(cx, |v, _| assert_eq!(v.items().len(), 4));
    view.update(cx, |v, cx| v.select_index(3, cx));
    specimen_settled(cx, &harness.workers, &view);
    view.read_with(cx, |v, _| {
        let selected = v.selected_face().unwrap();
        assert_eq!(
            (selected.subfamily_name.as_str(), selected.collection_index),
            ("Bold", 1)
        );
        match v.specimen() {
            Specimen::Ready(_) => {}
            Specimen::Unavailable(e) => panic!("unavailable: {e}"),
            _ => panic!("not ready"),
        }
    });

    // Going back to faces already shown needs no worker: the specimen is
    // there at once.
    view.update(cx, |v, cx| v.select_index(1, cx));
    view.read_with(cx, |v, _| {
        assert!(matches!(v.specimen(), Specimen::Family(lines) if lines.len() == 2))
    });
    view.update(cx, |v, cx| v.select_index(3, cx));
    view.read_with(cx, |v, _| {
        assert!(matches!(v.specimen(), Specimen::Ready(_)))
    });

    // The typographic fixture keeps Go Regular's full name, so it matches too.
    view.update_in(cx, |v, window, cx| v.set_query("  GO reg ", window, cx));
    view.read_with(cx, |v, _| {
        assert_eq!(visible_faces(v), 2);
        // Go Bold is no longer listed, so its family is selected.
        assert_eq!(v.selection(), Some(&Selection::Family(go.clone())));
    });
    view.update_in(cx, |v, window, cx| v.set_query("go bold", window, cx));
    view.read_with(cx, |v, _| {
        assert_eq!(visible_faces(v), 1);
        assert_eq!(v.selected_family().unwrap().faces[0].subfamily_name, "Bold");
    });
    view.update_in(cx, |v, window, cx| v.set_query("ttc", window, cx));
    view.read_with(cx, |v, _| assert_eq!(visible_faces(v), 2));

    // Collapsing the family of a selected face selects the family.
    view.update(cx, |v, cx| v.select_index(2, cx));
    view.read_with(cx, |v, _| assert!(v.selected_face().is_some()));
    view.update(cx, |v, cx| v.toggle_family(go.clone(), cx));
    view.read_with(cx, |v, _| {
        assert_eq!(v.items().len(), 1);
        assert_eq!(v.selection(), Some(&Selection::Family(go.clone())));
    });

    view.update_in(cx, |v, window, cx| {
        v.set_query("nothing like this", window, cx)
    });
    view.read_with(cx, |v, _| {
        assert!(v.families().is_empty());
        assert!(v.selection().is_none());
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
    import(cx, &harness.workers, &view, &[fixture("go-regular.ttf")]);
    import(
        cx,
        &harness.workers,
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
        &harness.workers,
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
    view.update_in(cx, |v, window, cx| v.delete_files(vec![file], window, cx));
    idle(cx, &harness.workers, &view);
    view.read_with(cx, |v, _| {
        assert_eq!(v.rows().len(), 1);
        assert_eq!(v.status(), "Font file removed from the library.");
        assert_counts_current(v);
    });
    harness.workers.shutdown();
}

#[gpui_kit::test]
fn backup_round_trip_wrong_passphrase_and_overwrite_protection(cx: &mut TestAppContext) {
    let (harness, view, cx) = open(cx);
    import(
        cx,
        &harness.workers,
        &view,
        &[fixture("go-regular-bold.ttc")],
    );
    let archive = harness.db_path.with_file_name("backup.db.age");
    let secret = || SecretString::from("correct horse".to_string());

    let target = archive.clone();
    view.update_in(cx, |v, window, cx| {
        v.export_backup(target, secret(), window, cx)
    });
    idle(cx, &harness.workers, &view);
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
    idle(cx, &harness.workers, &view);
    view.read_with(cx, |v, _| {
        assert!(
            v.status().starts_with("Operation failed:"),
            "{}",
            v.status()
        )
    });

    // Change the library, then a wrong passphrase leaves it usable and unchanged.
    import(
        cx,
        &harness.workers,
        &view,
        &[fixture("typographic-family-precedence.ttf")],
    );
    let source = archive.clone();
    view.update_in(cx, |v, window, cx| {
        v.import_backup(source, SecretString::from("wrong".to_string()), window, cx)
    });
    idle(cx, &harness.workers, &view);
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
    idle(cx, &harness.workers, &view);
    view.read_with(cx, |v, _| {
        assert!(
            v.status()
                .starts_with("Backup imported. Previous library saved to"),
            "{}",
            v.status()
        );
        assert_eq!(v.rows().len(), 2);
        // Install states are matched by name, so a restore needs no rescan.
        assert!(v.knowledge().is_known());
        assert!(!v.is_scanning());
        assert_counts_current(v);
    });
    assert!(harness.db_path.with_file_name("fonts.db.bak").exists());
    harness.workers.shutdown();
}

#[gpui_kit::test]
fn the_system_fonts_are_scanned_on_open_and_on_refresh(cx: &mut TestAppContext) {
    let (harness, view, cx) = open(cx);
    // The scan reads the real system font folders, so only its outcome, not
    // what it found, is checked.
    view.read_with(cx, |v, _| {
        assert!(v.knowledge().is_known(), "{:?}", v.knowledge());
        // The scan never writes the status line.
        assert_eq!(
            v.status(),
            "Library refreshed. Select a font to preview it."
        );
    });

    import(
        cx,
        &harness.workers,
        &view,
        &[fixture("go-regular-bold.ttc")],
    );
    view.read_with(cx, |v, _| {
        // Imported after the scan, yet every face has a known state.
        assert!(
            v.rows()
                .iter()
                .all(|r| v.knowledge().state(r) != InstallState::Unknown)
        );
    });
    // Known states unlock the install-state filter.
    view.update(cx, |v, cx| v.set_scope(Scope::NotInstalled, cx));
    view.read_with(cx, |v, _| {
        assert!(
            v.families()
                .iter()
                .flat_map(|f| &f.faces)
                .all(|r| { v.knowledge().state(r) == InstallState::NotInstalled })
        );
    });

    view.update_in(cx, |v, window, cx| v.reload(window, cx));
    view.read_with(cx, |v, _| assert!(v.is_scanning()));
    idle_and_scanned(cx, &harness.workers, &view);
    view.read_with(cx, |v, _| {
        assert!(v.knowledge().is_known());
        assert_counts_current(v);
    });
    harness.workers.shutdown();
}
