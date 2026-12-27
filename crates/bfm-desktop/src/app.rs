//! The library window.
//!
//! The view holds the UI's copy of the library and runs every library
//! operation on a worker thread through [`AppView::run`]: one at a time, with
//! the result applied back on the UI thread.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Instant;

use bfm_core::backup::{self, Overwrite, WorkFactor};
use bfm_core::install::{
    self, InstallEnv, InstallProgress, InstallResult, InstallTarget, InstalledSource,
};
use bfm_core::library::{self, FontRow};
use bfm_core::sysfonts;
use bfm_core::{CancelToken, FontFileId, FontId, SecretString};
use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use gpui_kit::component::slider::{SliderEvent, SliderState};
use gpui_kit::component::{Theme, WindowExt as _, v_flex};
use gpui_kit::*;

use crate::appearance::{self, Appearance};
use crate::model::{
    self, EmptyState, Family, FamilyKey, ImportSummary, Knowledge, ListItem, SamplePreset,
    ScanReport, Scope, Selection, TreeMove,
};
use crate::passphrase::{Confirmation, PassphraseForm, Submit};
use crate::specimen::{self, FamilyLine, LoadedFonts, Specimen};
use crate::worker::{Library, Outcome, Step, Workers};

mod render;

gpui_kit::actions!(
    font_list,
    [SelectNext, SelectPrevious, ExpandFamily, CollapseFamily]
);

const CONTEXT: &str = "FontList";
const DEFAULT_SIZE: f32 = 40.;

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("down", SelectNext, Some(CONTEXT)),
        KeyBinding::new("up", SelectPrevious, Some(CONTEXT)),
        KeyBinding::new("right", ExpandFamily, Some(CONTEXT)),
        KeyBinding::new("left", CollapseFamily, Some(CONTEXT)),
    ]);
}

/// Whether a library operation is running. While one runs the action buttons
/// are disabled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Activity {
    Idle,
    /// `progress` is `None` until an operation that reports progress sends
    /// its first report; until then the status bar shows a spinner.
    Busy {
        progress: Option<Tracked>,
    },
}

/// The latest progress report and when the first arrived, for the estimate
/// of the time left.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Tracked {
    started: Instant,
    latest: InstallProgress,
}

/// The background scan of the system fonts. It runs beside library
/// operations, since it never touches the library. Starting a scan while one
/// runs supersedes it: only the latest request's result is taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScanJob {
    Idle,
    Running { request: u64 },
}

/// The specimen and the faces it is of, so a selection whose faces have not
/// changed keeps its specimen instead of loading it again.
struct Preview {
    faces: Vec<FontId>,
    specimen: Specimen,
}

impl Preview {
    const NONE: Preview = Preview {
        faces: Vec::new(),
        specimen: Specimen::None,
    };

    fn shows(&self, faces: &[FontId]) -> bool {
        self.faces == faces && !matches!(self.specimen, Specimen::None)
    }
}

pub struct AppView {
    library: Library,
    workers: Workers,
    rows: Vec<FontRow>,
    /// The rows the search and scope keep, grouped by family.
    families: Vec<Family>,
    expanded: HashSet<FamilyKey>,
    /// The list's rows, from `families` and `expanded`.
    items: Vec<ListItem>,
    knowledge: Knowledge,
    scan: ScanJob,
    next_scan: u64,
    scope: Scope,
    /// Always one of `items`, or `None` when the list is empty.
    selected: Option<Selection>,
    empty: EmptyState,
    preview: Preview,
    next_request: u64,
    loaded_fonts: LoadedFonts,
    activity: Activity,
    status: SharedString,
    size: f32,
    search: Entity<InputState>,
    sample: Entity<TextareaState>,
    slider: Entity<SliderState>,
    list_scroll: UniformListScrollHandle,
    list_focus: FocusHandle,
    specimen_scroll: ScrollHandle,
    appearance: Appearance,
    appearance_store: appearance::Store,
    _subscriptions: Vec<Subscription>,
}

impl AppView {
    pub fn new(
        library: Library,
        workers: Workers,
        appearance_store: appearance::Store,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let appearance = appearance_store.load();
        Theme::change(appearance.mode(window.appearance()), Some(window), cx);
        let search = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Search family, style or PostScript name")
        });
        let sample = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(3)
                .default_value(SamplePreset::Pangram.text())
        });
        let slider = cx.new(|_| {
            SliderState::new()
                .min(16.)
                .max(96.)
                .step(1.)
                .default_value(DEFAULT_SIZE)
        });
        let subscriptions = vec![
            cx.subscribe_in(&search, window, |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.apply_filter(cx);
                }
            }),
            cx.subscribe(&sample, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
            cx.subscribe(&slider, |this, _, event: &SliderEvent, cx| {
                let (SliderEvent::Change(value) | SliderEvent::Release(value)) = event;
                this.size = value.start();
                cx.notify();
            }),
            cx.observe_window_appearance(window, |this, window, cx| {
                Theme::change(this.appearance.mode(window.appearance()), Some(window), cx);
            }),
        ];
        let mut view = Self {
            library,
            workers,
            rows: Vec::new(),
            families: Vec::new(),
            expanded: HashSet::new(),
            items: Vec::new(),
            knowledge: Knowledge::Checking,
            scan: ScanJob::Idle,
            next_scan: 0,
            scope: Scope::All,
            selected: None,
            empty: EmptyState::Loading,
            preview: Preview::NONE,
            next_request: 0,
            loaded_fonts: LoadedFonts::default(),
            activity: Activity::Idle,
            status: "".into(),
            size: DEFAULT_SIZE,
            search,
            sample,
            slider,
            list_scroll: UniformListScrollHandle::new(),
            list_focus: cx.focus_handle(),
            specimen_scroll: ScrollHandle::new(),
            appearance,
            appearance_store,
            _subscriptions: subscriptions,
        };
        view.reload(window, cx);
        view
    }

    /// Whether a scan of the system fonts is running.
    pub fn is_scanning(&self) -> bool {
        matches!(self.scan, ScanJob::Running { .. })
    }

    fn busy(&self) -> bool {
        matches!(self.activity, Activity::Busy { .. })
    }

    // Read-only views of the state, for the headless tests.

    pub fn rows(&self) -> &[FontRow] {
        &self.rows
    }

    pub fn families(&self) -> &[Family] {
        &self.families
    }

    pub fn items(&self) -> &[ListItem] {
        &self.items
    }

    pub fn selection(&self) -> Option<&Selection> {
        self.selected.as_ref()
    }

    fn family(&self, key: &FamilyKey) -> Option<&Family> {
        self.families.iter().find(|f| &f.key == key)
    }

    /// The selected family, or the family of the selected face.
    pub fn selected_family(&self) -> Option<&Family> {
        self.family(self.selected.as_ref()?.family())
    }

    /// The selected face; `None` when a family or nothing is selected.
    pub fn selected_face(&self) -> Option<&FontRow> {
        match self.selected.as_ref()? {
            Selection::Face { family, font } => self
                .family(family)?
                .faces
                .iter()
                .find(|f| f.font_id == *font),
            Selection::Family(_) => None,
        }
    }

    /// The faces the selection shows: one face, or a family's listed faces.
    fn selected_faces(&self) -> Vec<FontRow> {
        match self.selected {
            Some(Selection::Face { .. }) => self.selected_face().cloned().into_iter().collect(),
            Some(Selection::Family(_)) => self
                .selected_family()
                .map(|f| f.faces.clone())
                .unwrap_or_default(),
            None => Vec::new(),
        }
    }

    pub fn status(&self) -> &str {
        &self.status
    }

    pub fn is_busy(&self) -> bool {
        self.busy()
    }

    pub fn specimen(&self) -> &Specimen {
        &self.preview.specimen
    }

    pub fn knowledge(&self) -> &Knowledge {
        &self.knowledge
    }

    /// Types into the search field.
    pub fn set_query(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |search, cx| {
            search.set_value(query.to_string(), window, cx)
        });
        self.apply_filter(cx);
    }

    // ------------------------------------------------------------------
    // Running library work
    // ------------------------------------------------------------------

    /// Runs `work` on a worker thread unless another operation is running,
    /// then `apply` on the UI thread. Work that finishes after the window
    /// closed is discarded.
    fn run<T: Send + 'static>(
        &mut self,
        message: &'static str,
        work: impl FnOnce(&Library, &CancelToken) -> T + Send + 'static,
        apply: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_reporting(
            message,
            move |library, cancel, _| work(library, cancel),
            apply,
            window,
            cx,
        );
    }

    /// [`Self::run`] for work that reports progress. Each report replaces
    /// the status line and fills the status bar's progress bar.
    fn run_reporting<T: Send + 'static>(
        &mut self,
        message: &'static str,
        work: impl FnOnce(&Library, &CancelToken, &dyn Fn(InstallProgress)) -> T + Send + 'static,
        apply: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy() {
            return;
        }
        let library = self.library.clone();
        let Ok(mut job) = self
            .workers
            .spawn_reporting(move |cancel, report| work(&library, cancel, report))
        else {
            return;
        };
        self.activity = Activity::Busy { progress: None };
        self.status = message.into();
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let outcome = loop {
                match job.next().await {
                    Step::Progress(latest, rest) => {
                        if this.update(cx, |v, cx| v.report(latest, cx)).is_err() {
                            return;
                        }
                        job = rest;
                    }
                    Step::Finished(outcome) => break outcome,
                }
            };
            let result = match outcome {
                Outcome::Done(result) => Ok(result),
                Outcome::Panicked => Err(()),
                Outcome::ShutDown => return,
            };
            this.update_in(cx, |view, window, cx| {
                view.activity = Activity::Idle;
                match result {
                    Ok(result) => apply(view, result, window, cx),
                    Err(()) => view.fail("the operation stopped unexpectedly", window, cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Takes in a progress report from the running operation.
    fn report(&mut self, latest: InstallProgress, cx: &mut Context<Self>) {
        let Activity::Busy { progress } = &mut self.activity else {
            return;
        };
        let started = progress.map_or_else(Instant::now, |tracked| tracked.started);
        *progress = Some(Tracked { started, latest });
        self.status = model::install_progress_status(latest, started.elapsed()).into();
        cx.notify();
    }

    /// "Operation failed: …" in the status line and an error dialog.
    fn fail(&mut self, error: impl std::fmt::Display, window: &mut Window, cx: &mut Context<Self>) {
        let message = error.to_string();
        self.status = format!("Operation failed: {message}").into();
        window.open_alert_dialog(cx, move |alert, _, _| {
            alert.title("Operation failed").description(message.clone())
        });
        cx.notify();
    }

    fn show_failures(&self, failures: &[String], window: &mut Window, cx: &mut Context<Self>) {
        if failures.is_empty() {
            return;
        }
        let text = model::failure_dialog_text(failures);
        window.open_alert_dialog(cx, move |alert, _, _| {
            alert
                .title("Some files could not be processed")
                .width(px(640.))
                .description(
                    v_flex()
                        .max_h(px(420.))
                        .children(text.lines().map(|line| div().child(line.to_string()))),
                )
        });
    }

    fn set_rows(&mut self, rows: Vec<FontRow>, cx: &mut Context<Self>) {
        self.rows = rows;
        self.scope = Scope::All;
        self.apply_filter(cx);
    }

    /// Reloads the library and rescans the system fonts.
    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.scan(cx);
        self.run(
            "Loading library...",
            |library, _| {
                library
                    .with(|db| library::list_fonts(db.conn()))
                    .map_err(|e| e.to_string())?
                    .map_err(|e| e.to_string())
            },
            |this, rows, window, cx| match rows {
                Ok(rows) => {
                    this.set_rows(rows, cx);
                    this.status = "Library refreshed. Select a font to preview it.".into();
                }
                Err(e) => this.fail(e, window, cx),
            },
            window,
            cx,
        );
    }

    // ------------------------------------------------------------------
    // Filtering and selection
    // ------------------------------------------------------------------

    fn apply_filter(&mut self, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value();
        let rows = model::filter_rows(&self.rows, &query, self.scope, &self.knowledge);
        self.families = model::group_families(rows);
        self.relist(cx);
    }

    /// Rebuilds the list's rows from the families and the expanded set, then
    /// keeps the selection or moves it (see [`model::reselect`]).
    fn relist(&mut self, cx: &mut Context<Self>) {
        self.items = model::list_items(&self.families, &self.expanded);
        match model::reselect(&self.families, &self.items, self.selected.as_ref()) {
            Some(ix) => self.select_index(ix, cx),
            None => {
                self.clear_selection();
                self.empty = EmptyState::for_rows(self.rows.len());
            }
        }
        cx.notify();
    }

    /// Expands a collapsed family or collapses an expanded one.
    pub fn toggle_family(&mut self, key: FamilyKey, cx: &mut Context<Self>) {
        if !self.expanded.remove(&key) {
            self.expanded.insert(key);
        }
        self.relist(cx);
    }

    fn apply_tree_move(&mut self, step: TreeMove, cx: &mut Context<Self>) {
        match step {
            TreeMove::Expand(key) | TreeMove::Collapse(key) => self.toggle_family(key, cx),
            TreeMove::Select(ix) => self.select_index(ix, cx),
            TreeMove::Nothing => {}
        }
    }

    fn current_index(&self) -> Option<usize> {
        model::position(&self.families, &self.items, self.selected.as_ref()?)
    }

    fn expand_current(&mut self, cx: &mut Context<Self>) {
        if let Some(current) = self.current_index() {
            let step = model::tree_right(&self.families, &self.items, &self.expanded, current);
            self.apply_tree_move(step, cx);
        }
    }

    fn collapse_current(&mut self, cx: &mut Context<Self>) {
        if let Some(current) = self.current_index() {
            let step = model::tree_left(&self.families, &self.items, &self.expanded, current);
            self.apply_tree_move(step, cx);
        }
    }

    /// Filters by install state. Only All is offered until states are known.
    pub fn set_scope(&mut self, scope: Scope, cx: &mut Context<Self>) {
        if scope != Scope::All && !self.knowledge.is_known() {
            return;
        }
        self.scope = scope;
        self.apply_filter(cx);
    }

    fn clear_selection(&mut self) {
        self.selected = None;
        self.preview = Preview::NONE;
    }

    /// Selects a list row and loads its specimen, unless the specimen already
    /// shows the same faces.
    pub fn select_index(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(&item) = self.items.get(ix) else {
            return;
        };
        self.list_scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
        self.selected = Some(Selection::of(&self.families, item));
        let faces = self.selected_faces();
        let ids: Vec<FontId> = faces.iter().map(|f| f.font_id).collect();
        if !self.preview.shows(&ids) {
            match item {
                ListItem::Face { .. } => self.load_face_specimen(faces, cx),
                ListItem::Family(_) => self.load_family_specimen(faces, cx),
            }
        }
        cx.notify();
    }

    fn step_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.items.is_empty() {
            return;
        }
        let next = match self.current_index() {
            Some(ix) => (ix as isize + delta).clamp(0, self.items.len() as isize - 1) as usize,
            None => 0,
        };
        self.select_index(next, cx);
        // Keep the cursor in the middle of the list, as the TUI did.
        self.list_scroll
            .scroll_to_item(next, ScrollStrategy::Center);
    }

    /// Starts a specimen load for `faces` and returns its request number. A
    /// load that finishes after another has started is discarded.
    fn begin_load(&mut self, faces: &[FontRow]) -> u64 {
        // A new specimen starts at its top, not where the last one was left.
        self.specimen_scroll.set_offset(Point::default());
        self.next_request += 1;
        self.preview = Preview {
            faces: faces.iter().map(|f| f.font_id).collect(),
            specimen: Specimen::Loading {
                request: self.next_request,
            },
        };
        self.next_request
    }

    /// Reads and renames each face off the UI thread (under the library
    /// lock), then hands the results to `finish` back on the UI thread, unless
    /// the selection moved on.
    fn load_faces(
        &mut self,
        faces: Vec<FontRow>,
        finish: impl FnOnce(
            &mut Self,
            Vec<(FontRow, Result<specimen::PreparedFace, String>)>,
            &mut Context<Self>,
        ) -> Specimen
        + 'static,
        cx: &mut Context<Self>,
    ) {
        // Once the workers have shut down the window is closing, so the
        // preview left loading is never seen.
        let request = self.begin_load(&faces);
        let library = self.library.clone();
        let Ok(prepared) = self.workers.spawn(move |_| {
            library
                .with(|db| {
                    faces
                        .into_iter()
                        .map(|row| {
                            let face = library::face_data(
                                db.conn(),
                                row.font_file_id,
                                row.collection_index,
                            )
                            .map_err(|e| e.to_string())
                            .and_then(|face| specimen::prepare(&face));
                            (row, face)
                        })
                        .collect::<Vec<_>>()
                })
                .map_err(|e| e.to_string())
        }) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let prepared = match prepared.await {
                Outcome::Done(prepared) => prepared,
                Outcome::Panicked => Err("the preview stopped unexpectedly".to_string()),
                Outcome::ShutDown => return,
            };
            this.update(cx, |view, cx| {
                let current = matches!(
                    view.preview.specimen,
                    Specimen::Loading { request: r } if r == request
                );
                if !current {
                    return;
                }
                let specimen = match prepared {
                    Ok(faces) => finish(view, faces, cx),
                    Err(e) => Specimen::Unavailable(e),
                };
                view.preview.specimen = specimen;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn load_face_specimen(&mut self, faces: Vec<FontRow>, cx: &mut Context<Self>) {
        self.load_faces(
            faces,
            |view, faces, cx| {
                let loaded = match faces.into_iter().next() {
                    Some((_, face)) => face.and_then(|face| view.loaded_fonts.load(face, cx)),
                    None => Err("the face is no longer in the library".into()),
                };
                match loaded {
                    Ok(font) => Specimen::Ready(font),
                    Err(e) => Specimen::Unavailable(e),
                }
            },
            cx,
        );
    }

    fn load_family_specimen(&mut self, faces: Vec<FontRow>, cx: &mut Context<Self>) {
        self.load_faces(
            faces,
            |view, faces, cx| {
                Specimen::Family(
                    faces
                        .into_iter()
                        .map(|(row, face)| FamilyLine {
                            font_id: row.font_id,
                            style_name: row.subfamily_name,
                            font: face.and_then(|face| view.loaded_fonts.load(face, cx)),
                        })
                        .collect(),
                )
            },
            cx,
        );
    }

    // ------------------------------------------------------------------
    // Import
    // ------------------------------------------------------------------

    fn choose_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pick_and_import(false, window, cx);
    }

    fn choose_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pick_and_import(true, window, cx);
    }

    fn pick_and_import(&mut self, directories: bool, window: &mut Window, cx: &mut Context<Self>) {
        // GPUI's open dialog has no extension filter, so unsupported files can
        // be picked; the import rejects them.
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: !directories,
            directories,
            multiple: !directories,
            prompt: Some(
                if directories {
                    "Import folder"
                } else {
                    "Import fonts (TTF, OTF, TTC, OTC)"
                }
                .into(),
            ),
        });
        cx.spawn_in(window, async move |this, cx| match picked.await {
            Ok(Ok(Some(paths))) if !paths.is_empty() => {
                this.update_in(cx, |view, window, cx| view.import_paths(paths, window, cx))
                    .ok();
            }
            Ok(Err(e)) => {
                this.update_in(cx, |view, window, cx| view.fail(e, window, cx))
                    .ok();
            }
            _ => {}
        })
        .detach();
    }

    pub fn import_paths(
        &mut self,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run(
            "Importing fonts...",
            move |library, cancel| import_all(library, &paths, cancel),
            |this, (summary, rows), window, cx| {
                if let Ok(rows) = &rows {
                    this.set_rows(rows.clone(), cx);
                }
                this.status = summary.status().into();
                this.show_failures(&summary.failures, window, cx);
                if let Err(e) = rows {
                    this.fail(e, window, cx);
                }
            },
            window,
            cx,
        );
    }

    // ------------------------------------------------------------------
    // Installed state and install
    // ------------------------------------------------------------------

    /// Scans the system fonts in the background and takes in the result,
    /// unless a later scan has started since.
    fn scan(&mut self, cx: &mut Context<Self>) {
        let Ok(result) = self.workers.spawn(scan_system) else {
            return;
        };
        self.next_scan += 1;
        let request = self.next_scan;
        self.scan = ScanJob::Running { request };
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = match result.await {
                Outcome::Done(scan) => scan,
                Outcome::Panicked => Err("the scan stopped unexpectedly".to_string()),
                Outcome::ShutDown => return,
            };
            this.update(cx, |view, cx| {
                if view.scan != (ScanJob::Running { request }) {
                    return;
                }
                view.scan = ScanJob::Idle;
                view.knowledge = std::mem::take(&mut view.knowledge).after_scan(result);
                view.apply_filter(cx);
            })
            .ok();
        })
        .detach();
    }

    /// Lists the system font files the last scan could not read.
    fn show_unreadable(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Knowledge::Known(report) = &self.knowledge {
            self.show_failures(&report.unreadable, window, cx);
        }
    }

    fn confirm(
        &mut self,
        title: &'static str,
        message: String,
        ok: &'static str,
        then: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = cx.entity().downgrade();
        let then = Rc::new(then);
        window.open_alert_dialog(cx, move |alert, _, _| {
            let view = view.clone();
            let then = then.clone();
            alert
                .title(title)
                .description(message.clone())
                .show_cancel(true)
                .ok_text(ok)
                .on_ok(move |_, window, cx| {
                    view.update(cx, |this, cx| then(this, window, cx)).ok();
                    true
                })
        });
    }

    fn install_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(family) = self
            .selected_family()
            .filter(|_| self.selected_face().is_none())
        {
            let ids = family.face_ids();
            let message = format!(
                "Install the {} listed faces of {} into the system's per-user font folder? \
                 Already installed faces will be skipped.",
                ids.len(),
                family.name
            );
            self.confirm(
                "Install font family?",
                message,
                "Install",
                move |this, window, cx| this.install(InstallTarget::Faces(ids.clone()), window, cx),
                window,
                cx,
            );
            return;
        }
        let Some(file) = self.selected_face().map(|r| r.font_file_id) else {
            return;
        };
        let count = model::faces_in_files(&self.rows, &[file]);
        self.confirm(
            "Install font file?",
            format!(
                "Install all {count} faces in file {file} into the system's per-user font folder?"
            ),
            "Install",
            move |this, window, cx| this.install(InstallTarget::Files(vec![file]), window, cx),
            window,
            cx,
        );
    }

    fn install_filtered(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ids: Vec<_> = self.families.iter().flat_map(Family::face_ids).collect();
        if ids.is_empty() {
            return;
        }
        self.confirm(
            "Install filtered fonts?",
            format!(
                "Install these {} visible font faces? Already installed faces will be skipped. \
                 Other faces in a collection will not be installed.",
                ids.len()
            ),
            "Install",
            move |this, window, cx| this.install(InstallTarget::Faces(ids.clone()), window, cx),
            window,
            cx,
        );
    }

    fn install_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.rows.is_empty() {
            return;
        }
        self.confirm(
            "Install the library?",
            "Install all library faces that are not already installed?".into(),
            "Install",
            |this, window, cx| this.install(InstallTarget::AllUninstalled, window, cx),
            window,
            cx,
        );
    }

    fn install(&mut self, target: InstallTarget, window: &mut Window, cx: &mut Context<Self>) {
        let source = self.knowledge.install_source();
        let message = match source {
            InstalledSource::Known(_) => "Installing fonts...",
            InstalledSource::Scan => "Checking installed fonts...",
        };
        self.run_reporting(
            message,
            move |library, cancel, progress| -> Result<InstallResult, String> {
                library
                    .with(|db| {
                        install::install(
                            db.conn(),
                            &target,
                            || InstallEnv::system(source, cancel),
                            progress,
                        )
                    })
                    .map_err(|e| e.to_string())?
                    .map_err(|e| e.to_string())
            },
            |this, result, window, cx| {
                match result {
                    Ok(result) => {
                        let done: HashSet<FontId> = result
                            .installed
                            .iter()
                            .chain(&result.already_installed)
                            .copied()
                            .collect();
                        this.knowledge.mark_installed(
                            this.rows.iter().filter(|row| done.contains(&row.font_id)),
                        );
                        let (failures, status) = model::install_report(&result);
                        this.apply_filter(cx);
                        this.status = status.into();
                        this.show_failures(&failures, window, cx);
                    }
                    Err(e) => this.fail(e, window, cx),
                }
                // Even a failed install may have written some files.
                this.scan(cx);
            },
            window,
            cx,
        );
    }

    // ------------------------------------------------------------------
    // Delete
    // ------------------------------------------------------------------

    fn delete_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(family) = self
            .selected_family()
            .filter(|_| self.selected_face().is_none())
        {
            let files = family.files();
            let message = model::delete_family_message(family, &self.rows);
            self.confirm(
                "Delete font family?",
                message,
                "Delete",
                move |this, window, cx| this.delete_files(files.clone(), window, cx),
                window,
                cx,
            );
            return;
        }
        let Some(file) = self.selected_face().map(|r| r.font_file_id) else {
            return;
        };
        let count = model::faces_in_files(&self.rows, &[file]);
        self.confirm(
            "Delete font file?",
            format!(
                "Remove file {file} and all {count} linked faces from the library? \
                 This cannot be undone. Installed system fonts remain installed."
            ),
            "Delete",
            move |this, window, cx| this.delete_files(vec![file], window, cx),
            window,
            cx,
        );
    }

    pub fn delete_files(
        &mut self,
        files: Vec<FontFileId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run(
            "Deleting font files...",
            move |library, _| -> Result<(usize, Vec<FontRow>), String> {
                library
                    .with(|db| -> Result<_, String> {
                        let result = library::delete_files(db.conn_mut(), &files)
                            .map_err(|e| e.to_string())?;
                        let rows = library::list_fonts(db.conn()).map_err(|e| e.to_string())?;
                        Ok((result.deleted.len(), rows))
                    })
                    .map_err(|e| e.to_string())
                    .and_then(|rows| rows)
            },
            |this, result, window, cx| match result {
                Ok((deleted, rows)) => {
                    this.rows = rows;
                    this.apply_filter(cx);
                    this.status = model::delete_status(deleted).into();
                }
                Err(e) => this.fail(e, window, cx),
            },
            window,
            cx,
        );
    }

    // ------------------------------------------------------------------
    // Backup
    // ------------------------------------------------------------------

    fn choose_backup_destination(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let now = chrono::Local::now();
        use chrono::{Datelike as _, Timelike as _};
        let name = model::default_backup_name(
            now.year(),
            now.month() as u8,
            now.day() as u8,
            now.hour() as u8,
            now.minute() as u8,
            now.second() as u8,
        );
        let dir = self
            .library
            .path()
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        // GPUI's save dialog only returns a path; it never opens or truncates
        // the file, and export refuses an existing file anyway.
        let picked = cx.prompt_for_new_path(&dir, Some(&name));
        cx.spawn_in(window, async move |this, cx| match picked.await {
            Ok(Ok(Some(path))) => {
                this.update_in(cx, |view, window, cx| {
                    view.ask_export_passphrase(path, window, cx)
                })
                .ok();
            }
            Ok(Err(e)) => {
                this.update_in(cx, |view, window, cx| view.fail(e, window, cx))
                    .ok();
            }
            _ => {}
        })
        .detach();
    }

    fn ask_export_passphrase(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if let Err(problem) = model::validate_backup_filename(&name) {
            self.fail(problem, window, cx);
            return;
        }
        let path = path.with_file_name(model::with_age_suffix(&name));
        let view = cx.entity().downgrade();
        let target = path.clone();
        let submit: Submit = Rc::new(move |secret, window, cx| {
            let target = target.clone();
            view.update(cx, |this, cx| {
                this.export_backup(target, secret, window, cx)
            })
            .ok();
        });
        let lines = vec![
            format!("Backup: {}", path.display()).into(),
            "Keep the passphrase safe. It cannot be recovered.".into(),
            "Existing files will not be overwritten.".into(),
        ];
        open_passphrase_dialog(
            "Export encrypted backup",
            Confirmation::Repeat,
            lines,
            "Export",
            submit,
            window,
            cx,
        );
    }

    pub fn export_backup(
        &mut self,
        path: PathBuf,
        secret: SecretString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run(
            "Encrypting backup...",
            move |library, _| -> Result<PathBuf, String> {
                library
                    .with(|db| {
                        backup::create(db, &path, &secret, Overwrite::Refuse, WorkFactor::Default)
                    })
                    .map_err(|e| e.to_string())?
                    .map(|result| result.dest_path)
                    .map_err(|e| e.to_string())
            },
            |this, result, window, cx| match result {
                Ok(path) => {
                    this.status = format!("Encrypted backup exported to {}", path.display()).into()
                }
                Err(e) => this.fail(e, window, cx),
            },
            window,
            cx,
        );
    }

    fn choose_backup_source(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Import encrypted backup (.age)".into()),
        });
        cx.spawn_in(window, async move |this, cx| match picked.await {
            Ok(Ok(Some(paths))) => {
                if let Some(path) = paths.into_iter().next() {
                    this.update_in(cx, |view, window, cx| {
                        view.ask_import_passphrase(path, window, cx)
                    })
                    .ok();
                }
            }
            Ok(Err(e)) => {
                this.update_in(cx, |view, window, cx| view.fail(e, window, cx))
                    .ok();
            }
            _ => {}
        })
        .detach();
    }

    fn ask_import_passphrase(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // GPUI's open dialog has no extension filter, so check here.
        let is_age = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("age"));
        if !is_age {
            self.fail(
                format!("{} is not an .age backup", path.display()),
                window,
                cx,
            );
            return;
        }
        let bak = format!("{}.bak", self.library.path().display());
        let view = cx.entity().downgrade();
        let source = path.clone();
        let submit: Submit = Rc::new(move |secret, window, cx| {
            let source = source.clone();
            view.update(cx, |this, cx| {
                this.import_backup(source, secret, window, cx)
            })
            .ok();
        });
        let lines = vec![
            format!("Backup: {}", path.display()).into(),
            "This replaces the library; it does not merge fonts.".into(),
            format!("The current database is retained as {bak}.").into(),
            "Any previous .bak is replaced. Installed system fonts are unchanged.".into(),
            "There is no passphrase recovery.".into(),
        ];
        open_passphrase_dialog(
            "Import encrypted backup",
            Confirmation::Once,
            lines,
            "Replace library",
            submit,
            window,
            cx,
        );
    }

    pub fn import_backup(
        &mut self,
        source: PathBuf,
        secret: SecretString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy() {
            return;
        }
        // Specimen loads hold the library lock, so the swap waits for them.
        self.clear_selection();
        self.run(
            "Decrypting and restoring library...",
            move |library, _| {
                let (restored, reopened) = library
                    .swap_file(|dest| backup::restore(&source, dest, &secret, Overwrite::Force));
                let rows = reopened.map_err(|e| e.to_string()).and_then(|()| {
                    library
                        .with(|db| library::list_fonts(db.conn()))
                        .map_err(|e| e.to_string())?
                        .map_err(|e| e.to_string())
                });
                (restored.map_err(|e| e.to_string()), rows)
            },
            |this, (restored, rows), window, cx| {
                this.search.update(cx, |s, cx| s.set_value("", window, cx));
                this.set_rows(rows.clone().unwrap_or_default(), cx);
                let errors: Vec<String> = [restored.as_ref().err(), rows.as_ref().err()]
                    .into_iter()
                    .flatten()
                    .cloned()
                    .collect();
                match (restored, errors.is_empty()) {
                    (Ok(result), true) => {
                        let bak = result
                            .backed_up_to
                            .map(|p| p.display().to_string())
                            .unwrap_or_else(|| "nowhere (there was no library)".into());
                        this.status =
                            format!("Backup imported. Previous library saved to {bak}").into();
                    }
                    _ => this.fail(errors.join("\n"), window, cx),
                }
            },
            window,
            cx,
        );
    }

    // ------------------------------------------------------------------
    // Appearance and sample
    // ------------------------------------------------------------------

    /// Shows `appearance` now and keeps it for later runs.
    pub fn set_appearance(
        &mut self,
        appearance: Appearance,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.appearance = appearance;
        Theme::change(appearance.mode(window.appearance()), Some(window), cx);
        if let Err(e) = self.appearance_store.save(appearance) {
            self.status = format!("Could not save the appearance setting: {e}").into();
        }
        cx.notify();
    }

    pub fn appearance(&self) -> Appearance {
        self.appearance
    }

    /// Replaces the sample with a preset. Programmatic edits emit no input
    /// event, so the view re-renders itself.
    fn set_sample(&mut self, preset: SamplePreset, window: &mut Window, cx: &mut Context<Self>) {
        self.sample.update(cx, |sample, cx| {
            sample.set_value(preset.text().to_string(), window, cx)
        });
        cx.notify();
    }

    /// Moves the slider to `size`. Programmatic moves emit no slider event, so
    /// the size is set here too.
    fn set_size(&mut self, size: f32, window: &mut Window, cx: &mut Context<Self>) {
        self.size = size;
        self.slider
            .update(cx, |slider, cx| slider.set_value(size, window, cx));
        cx.notify();
    }
}

/// Scans the system font folders. Runs on a worker thread.
fn scan_system(cancel: &CancelToken) -> Result<ScanReport, String> {
    let locations = sysfonts::discover_locations().map_err(|e| e.to_string())?;
    let scan = sysfonts::scan(&locations, cancel).map_err(|e| e.to_string())?;
    Ok(ScanReport {
        installed: scan.installed_set(),
        unreadable: model::file_failures(&scan.file_errors),
    })
}

/// Imports every path, as a folder or a file, then reloads the rows.
fn import_all(
    library: &Library,
    paths: &[PathBuf],
    cancel: &CancelToken,
) -> (ImportSummary, Result<Vec<FontRow>, String>) {
    let mut summary = ImportSummary::default();
    let outcome = library.with(|db| {
        for path in paths {
            if cancel.is_cancelled() {
                break;
            }
            match std::fs::metadata(path) {
                Err(e) => summary.failures.push(format!("{}: {e}", path.display())),
                Ok(meta) if meta.is_dir() => {
                    match library::import_folder(db.conn_mut(), path, cancel) {
                        Ok(result) => {
                            summary.imported += result.imported.len();
                            summary.skipped += result.skipped.len();
                            summary
                                .failures
                                .extend(model::file_failures(&result.file_errors));
                        }
                        Err(e) => summary.failures.push(format!("{}: {e}", path.display())),
                    }
                }
                Ok(_) => match library::import_file(db.conn_mut(), path) {
                    Ok(_) => summary.imported += 1,
                    Err(e) if e.is_duplicate() => summary.skipped += 1,
                    Err(e) => summary.failures.push(format!("{}: {e}", path.display())),
                },
            }
        }
        library::list_fonts(db.conn()).map_err(|e| e.to_string())
    });
    let rows = outcome.map_err(|e| e.to_string()).and_then(|rows| rows);
    (summary, rows)
}

fn open_passphrase_dialog(
    title: &'static str,
    confirmation: Confirmation,
    lines: Vec<SharedString>,
    confirm_label: &'static str,
    submit: Submit,
    window: &mut Window,
    cx: &mut Context<AppView>,
) {
    let form =
        cx.new(|cx| PassphraseForm::new(confirmation, lines, confirm_label, submit, window, cx));
    let first_focus = std::cell::Cell::new(true);
    window.open_dialog(cx, move |dialog, window, cx| {
        if first_focus.replace(false) {
            form.read(cx)
                .first_input()
                .focus_handle(cx)
                .focus(window, cx);
        }
        let on_close = form.clone();
        dialog
            .title(title)
            .w(px(560.))
            .child(form.clone())
            .on_close(move |_, window, cx| {
                // Blank the fields however the dialog was dismissed.
                on_close.update(cx, |form, cx| form.clear(window, cx));
            })
    });
}
