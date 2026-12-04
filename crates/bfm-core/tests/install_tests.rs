use std::cell::RefCell;
use std::path::{Path, PathBuf};

use bfm_core::install::{self, InstallEnv, InstallTarget};
use bfm_core::library::{self, FontRow};
use bfm_core::sysfonts::{InstalledSet, Locations};
use bfm_core::{FontFileId, FontId};

use crate::common::{TestLibrary, fixture_path};

struct Fake {
    install_dir: PathBuf,
    registered: RefCell<Vec<(PathBuf, String)>>,
}

impl Fake {
    fn new(lib: &TestLibrary) -> Self {
        Self {
            install_dir: lib.dir.path().join("user-fonts"),
            registered: RefCell::default(),
        }
    }

    fn register(&self, path: &Path, name: &str) -> Result<(), String> {
        self.registered
            .borrow_mut()
            .push((path.to_path_buf(), name.to_string()));
        Ok(())
    }

    fn files(&self) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(&self.install_dir)
            .map(|dir| {
                dir.map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }
}

fn env<'a>(
    fake: &'a Fake,
    installed: InstalledSet,
    register: &'a dyn Fn(&Path, &str) -> Result<(), String>,
) -> impl FnOnce() -> Result<InstallEnv<'a>, install::InstallError> {
    move || {
        Ok(InstallEnv {
            locations: Locations {
                scan_dirs: vec![fake.install_dir.clone()],
                install_dir: fake.install_dir.clone(),
            },
            installed,
            register,
            announce: &|_| {},
        })
    }
}

/// Progress callback for tests that do not check progress.
fn ignore(_: install::InstallProgress) {}

fn rows(lib: &TestLibrary) -> Vec<FontRow> {
    library::list_fonts(lib.db.conn()).unwrap()
}

#[test]
fn installs_every_face_of_a_collection() {
    let mut lib = TestLibrary::new();
    let imported =
        library::import_file(lib.db.conn_mut(), &fixture_path("go-regular-bold.ttc")).unwrap();
    let fake = Fake::new(&lib);
    let register = |p: &Path, n: &str| fake.register(p, n);
    let result = install::install(
        lib.db.conn(),
        &InstallTarget::Files(vec![imported.font_file_id, FontFileId(77)]),
        env(&fake, InstalledSet::default(), &register),
        &ignore,
    )
    .unwrap();
    assert_eq!(result.installed.len(), 2);
    assert_eq!(result.not_found, [FontFileId(77)]);
    let files = fake.files();
    assert_eq!(files.len(), 2);
    assert!(files.iter().all(|f| f.ends_with(".ttf")), "{files:?}");
    for file in &files {
        let bytes = std::fs::read(fake.install_dir.join(file)).unwrap();
        assert_eq!(bfm_core::fontparse::parse(&bytes).unwrap().faces.len(), 1);
    }
    let names: Vec<_> = fake
        .registered
        .borrow()
        .iter()
        .map(|(_, n)| n.clone())
        .collect();
    assert!(names.contains(&"Go Bold".to_string()), "{names:?}");
}

#[test]
fn already_installed_faces_are_skipped() {
    let mut lib = TestLibrary::new();
    library::import_file(lib.db.conn_mut(), &fixture_path("go-regular-bold.ttc")).unwrap();
    let all = rows(&lib);
    let regular = all.iter().find(|r| r.subfamily_name == "Regular").unwrap();
    let fake = Fake::new(&lib);
    let register = |p: &Path, n: &str| fake.register(p, n);
    let installed = InstalledSet([regular.key()].into_iter().collect());
    let result = install::install(
        lib.db.conn(),
        &InstallTarget::AllUninstalled,
        env(&fake, installed, &register),
        &ignore,
    )
    .unwrap();
    assert_eq!(result.already_installed, [regular.font_id]);
    assert_eq!(result.installed.len(), 1);
    assert_eq!(fake.files().len(), 1);
}

#[test]
fn reinstalling_overwrites_instead_of_duplicating() {
    let mut lib = TestLibrary::new();
    library::import_file(lib.db.conn_mut(), &fixture_path("go-regular.ttf")).unwrap();
    let fake = Fake::new(&lib);
    let register = |p: &Path, n: &str| fake.register(p, n);
    for _ in 0..2 {
        install::install(
            lib.db.conn(),
            &InstallTarget::AllUninstalled,
            env(&fake, InstalledSet::default(), &register),
            &ignore,
        )
        .unwrap();
    }
    assert_eq!(fake.files().len(), 1);
}

#[test]
fn a_filtered_collection_face_installs_on_its_own() {
    let mut lib = TestLibrary::new();
    library::import_file(lib.db.conn_mut(), &fixture_path("go-regular-bold.ttc")).unwrap();
    let bold = rows(&lib)
        .into_iter()
        .find(|r| r.subfamily_name == "Bold")
        .unwrap();
    let fake = Fake::new(&lib);
    let register = |p: &Path, n: &str| fake.register(p, n);
    let result = install::install(
        lib.db.conn(),
        &InstallTarget::Faces(vec![bold.font_id, FontId(404)]),
        env(&fake, InstalledSet::default(), &register),
        &ignore,
    )
    .unwrap();
    assert_eq!(result.installed, [bold.font_id]);
    assert_eq!(result.failed[0].font_id, FontId(404));
    let files = fake.files();
    assert_eq!(files.len(), 1);
    let bytes = std::fs::read(fake.install_dir.join(&files[0])).unwrap();
    let parsed = bfm_core::fontparse::parse(&bytes).unwrap();
    assert_eq!(parsed.faces[0].names.subfamily, "Bold");
}

#[test]
fn registration_failures_are_recorded() {
    let mut lib = TestLibrary::new();
    library::import_file(lib.db.conn_mut(), &fixture_path("go-regular.ttf")).unwrap();
    let fake = Fake::new(&lib);
    let failing = |_: &Path, _: &str| Err("registry is read-only".to_string());
    let result = install::install(
        lib.db.conn(),
        &InstallTarget::AllUninstalled,
        env(&fake, InstalledSet::default(), &failing),
        &ignore,
    )
    .unwrap();
    assert!(result.installed.is_empty());
    assert_eq!(result.failed[0].message, "registry is read-only");
}

#[test]
fn nothing_to_install_does_not_build_the_environment() {
    let lib = TestLibrary::new();
    let result = install::install(
        lib.db.conn(),
        &InstallTarget::Faces(vec![]),
        || panic!("the environment must not be built"),
        &|_| panic!("nothing is written, so there is no progress"),
    )
    .unwrap();
    assert_eq!(result, Default::default());
}

#[test]
fn a_missing_file_is_recorded_per_face() {
    let mut lib = TestLibrary::new();
    library::import_file(lib.db.conn_mut(), &fixture_path("go-regular.ttf")).unwrap();
    let fake = Fake::new(&lib);
    let register = |p: &Path, n: &str| fake.register(p, n);
    let result = install::install(
        lib.db.conn(),
        &InstallTarget::Files(vec![FontFileId(5)]),
        env(&fake, InstalledSet::default(), &register),
        &ignore,
    )
    .unwrap();
    assert_eq!(result.not_found, [FontFileId(5)]);
    assert!(
        !fake.install_dir.exists(),
        "the install directory is created lazily"
    );
}

#[test]
fn running_apps_are_told_once_and_progress_counts_each_written_face() {
    let mut lib = TestLibrary::new();
    library::import_file(lib.db.conn_mut(), &fixture_path("go-regular-bold.ttc")).unwrap();
    library::import_file(
        lib.db.conn_mut(),
        &fixture_path("typographic-family-precedence.ttf"),
    )
    .unwrap();
    let all = rows(&lib);
    let skipped = all.iter().find(|r| r.subfamily_name == "Bold").unwrap();
    let fake = Fake::new(&lib);
    let register = |p: &Path, n: &str| fake.register(p, n);
    let announced = RefCell::new(Vec::new());
    let announce = |dir: &Path| announced.borrow_mut().push(dir.to_path_buf());
    let reports = RefCell::new(Vec::new());
    let result = install::install(
        lib.db.conn(),
        &InstallTarget::AllUninstalled,
        || {
            Ok(InstallEnv {
                locations: Locations {
                    scan_dirs: vec![],
                    install_dir: fake.install_dir.clone(),
                },
                installed: InstalledSet([skipped.key()].into_iter().collect()),
                register: &register,
                announce: &announce,
            })
        },
        &|p| reports.borrow_mut().push((p.done, p.total)),
    )
    .unwrap();
    let written = all.len() - 1;
    assert_eq!(result.installed.len(), written);
    assert_eq!(*announced.borrow(), std::slice::from_ref(&fake.install_dir));
    let expected: Vec<_> = (0..=written).map(|done| (done, written)).collect();
    assert_eq!(*reports.borrow(), expected);
}

#[test]
fn nothing_is_announced_when_no_face_was_installed() {
    let mut lib = TestLibrary::new();
    library::import_file(lib.db.conn_mut(), &fixture_path("go-regular.ttf")).unwrap();
    let fake = Fake::new(&lib);
    let failing = |_: &Path, _: &str| Err("registry is read-only".to_string());
    let announce = |_: &Path| panic!("a failed install must not be announced");
    let result = install::install(
        lib.db.conn(),
        &InstallTarget::AllUninstalled,
        || {
            Ok(InstallEnv {
                locations: Locations {
                    scan_dirs: vec![],
                    install_dir: fake.install_dir.clone(),
                },
                installed: InstalledSet::default(),
                register: &failing,
                announce: &announce,
            })
        },
        &ignore,
    )
    .unwrap();
    assert_eq!(result.failed.len(), 1);
}
