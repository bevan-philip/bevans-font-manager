//! The library window.
//!
//! The view holds the UI's copy of the library and runs every library
//! operation on a worker thread through [`AppView::run`]: one at a time, with
//! the result applied back on the UI thread.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use bfm_core::backup::{self, Overwrite, WorkFactor};
use bfm_core::install::{self, InstallEnv, InstallResult, InstallTarget};
use bfm_core::library::{self, FontRow};
use bfm_core::sysfonts;
use bfm_core::{CancelToken, FontFileId, SecretString};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonGroup, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::resizable::{h_resizable, resizable_panel};
use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::tag::Tag;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, Theme, WindowExt as _,
    h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::appearance::{self, Appearance};
use crate::model::{self, Badge, EmptyState, ImportSummary, Knowledge, SamplePreset, Scope};
use crate::passphrase::{Confirmation, PassphraseForm, Submit};
use crate::specimen::{self, LoadedFonts, Specimen};
use crate::worker::{Library, Workers};

gpui_kit::actions!(font_list, [SelectNext, SelectPrevious]);

const CONTEXT: &str = "FontList";
const ROW_HEIGHT: f32 = 52.;
const APP_GROUP: &str = "app";
const DEFAULT_SIZE: f32 = 40.;

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("down", SelectNext, Some(CONTEXT)),
        KeyBinding::new("up", SelectPrevious, Some(CONTEXT)),
    ]);
}

/// Whether a library operation is running. While one runs the action buttons
/// and the scope selector are disabled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Activity {
    Idle,
    Busy,
}

pub struct AppView {
    library: Library,
    workers: Workers,
    rows: Vec<FontRow>,
    visible: Vec<FontRow>,
    knowledge: Knowledge,
    scope: Scope,
    selected: Option<FontRow>,
    empty: EmptyState,
    specimen: Specimen,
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
            visible: Vec::new(),
            knowledge: Knowledge::default(),
            scope: Scope::All,
            selected: None,
            empty: EmptyState::Loading,
            specimen: Specimen::None,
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
            appearance,
            appearance_store,
            _subscriptions: subscriptions,
        };
        view.reload(window, cx);
        view
    }

    fn busy(&self) -> bool {
        self.activity == Activity::Busy
    }

    // Read-only views of the state, for the headless tests.

    pub fn rows(&self) -> &[FontRow] {
        &self.rows
    }

    pub fn visible(&self) -> &[FontRow] {
        &self.visible
    }

    pub fn selected(&self) -> Option<&FontRow> {
        self.selected.as_ref()
    }

    pub fn status(&self) -> &str {
        &self.status
    }

    pub fn is_busy(&self) -> bool {
        self.busy()
    }

    pub fn specimen(&self) -> &Specimen {
        &self.specimen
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
        if self.busy() || self.workers.cancel_token().is_cancelled() {
            return;
        }
        self.activity = Activity::Busy;
        self.status = message.into();
        cx.notify();
        let library = self.library.clone();
        let result = self.workers.spawn(move |cancel| work(&library, cancel));
        let cancel = self.workers.cancel_token().clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = result.await;
            if cancel.is_cancelled() {
                return;
            }
            this.update_in(cx, |view, window, cx| {
                view.activity = Activity::Idle;
                match result {
                    Ok(result) => apply(view, result, window, cx),
                    Err(_) => view.fail("the operation stopped unexpectedly", window, cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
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
        self.knowledge = Knowledge::default();
        self.scope = Scope::All;
        self.apply_filter(cx);
    }

    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
        self.visible = model::filter_rows(&self.rows, &query, self.scope, &self.knowledge);
        let previous = self.selected.as_ref().map(|row| row.font_id);
        match model::reselect(&self.visible, previous) {
            Some(ix) => self.select_index(ix, cx),
            None => {
                self.clear_selection();
                self.empty = EmptyState::for_rows(self.rows.len());
            }
        }
        cx.notify();
    }

    pub fn set_scope(&mut self, scope: Scope, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        self.scope = scope;
        self.apply_filter(cx);
        if scope != Scope::All && !self.knowledge.is_scanned() {
            self.scan(window, cx);
        }
    }

    fn clear_selection(&mut self) {
        self.selected = None;
        self.specimen = Specimen::None;
    }

    /// Selects a visible row and loads its specimen, unless it is already the
    /// selection.
    pub fn select_index(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(row) = self.visible.get(ix).cloned() else {
            return;
        };
        self.list_scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
        let unchanged = self
            .selected
            .as_ref()
            .is_some_and(|s| s.font_id == row.font_id)
            && !matches!(self.specimen, Specimen::None);
        self.selected = Some(row.clone());
        if !unchanged {
            self.load_specimen(row, cx);
        }
        cx.notify();
    }

    fn step_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.visible.is_empty() {
            return;
        }
        let current = self
            .selected
            .as_ref()
            .and_then(|s| self.visible.iter().position(|r| r.font_id == s.font_id));
        let next = match current {
            Some(ix) => (ix as isize + delta).clamp(0, self.visible.len() as isize - 1) as usize,
            None => 0,
        };
        self.select_index(next, cx);
        // Keep the cursor in the middle of the list, as the TUI did.
        self.list_scroll
            .scroll_to_item(next, ScrollStrategy::Center);
    }

    /// Reads the face off the UI thread (under the library lock), renames it
    /// there, and loads it into the text system back on the UI thread. A load
    /// that finishes after the selection changed is discarded.
    fn load_specimen(&mut self, row: FontRow, cx: &mut Context<Self>) {
        self.next_request += 1;
        let request = self.next_request;
        self.specimen = Specimen::Loading {
            font_id: row.font_id,
            request,
        };
        let library = self.library.clone();
        let prepared = self.workers.spawn(move |_| {
            library
                .with(|db| library::face_data(db.conn(), row.font_file_id, row.collection_index))
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())
                .and_then(|face| specimen::prepare(&face))
        });
        let cancel = self.workers.cancel_token().clone();
        cx.spawn(async move |this, cx| {
            let prepared = prepared.await;
            if cancel.is_cancelled() {
                return;
            }
            this.update(cx, |view, cx| {
                if !matches!(view.specimen, Specimen::Loading { request: r, .. } if r == request) {
                    return;
                }
                let loaded = prepared
                    .map_err(|_| "the preview stopped unexpectedly".to_string())
                    .and_then(|p| p)
                    .and_then(|face| view.loaded_fonts.load(face, cx));
                view.specimen = match loaded {
                    Ok(font) => Specimen::Ready(font),
                    Err(e) => Specimen::Unavailable(e),
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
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

    fn scan(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run(
            "Scanning system fonts...",
            |library, cancel| -> Result<_, String> {
                let rows = library
                    .with(|db| library::list_fonts(db.conn()))
                    .map_err(|e| e.to_string())?
                    .map_err(|e| e.to_string())?;
                let locations = sysfonts::discover_locations().map_err(|e| e.to_string())?;
                let scan = sysfonts::scan(&locations, cancel).map_err(|e| e.to_string())?;
                let states = sysfonts::match_installed(&rows, &scan.installed_set());
                Ok((states, model::file_failures(&scan.file_errors)))
            },
            |this, result, window, cx| match result {
                Ok((states, failures)) => {
                    this.status = model::scan_status(states.len(), failures.len()).into();
                    this.knowledge = Knowledge::Scanned(states);
                    this.apply_filter(cx);
                    this.show_failures(&failures, window, cx);
                }
                Err(e) => this.fail(e, window, cx),
            },
            window,
            cx,
        );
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
        let Some(file) = self.selected.as_ref().map(|r| r.font_file_id) else {
            return;
        };
        let count = model::faces_in_file(&self.rows, file);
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
        if self.visible.is_empty() {
            return;
        }
        let ids: Vec<_> = self.visible.iter().map(|row| row.font_id).collect();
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
        self.run(
            "Installing fonts...",
            move |library, cancel| -> Result<InstallResult, String> {
                library
                    .with(|db| install::install(db.conn(), &target, || InstallEnv::system(cancel)))
                    .map_err(|e| e.to_string())?
                    .map_err(|e| e.to_string())
            },
            |this, result, window, cx| match result {
                Ok(result) => {
                    this.knowledge.mark_installed(
                        result
                            .installed
                            .iter()
                            .chain(&result.already_installed)
                            .copied(),
                    );
                    let (failures, status) = model::install_report(&result);
                    this.apply_filter(cx);
                    this.status = status.into();
                    this.show_failures(&failures, window, cx);
                }
                Err(e) => this.fail(e, window, cx),
            },
            window,
            cx,
        );
    }

    // ------------------------------------------------------------------
    // Delete
    // ------------------------------------------------------------------

    fn delete_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = self.selected.as_ref().map(|r| r.font_file_id) else {
            return;
        };
        let count = model::faces_in_file(&self.rows, file);
        self.confirm(
            "Delete font file?",
            format!(
                "Remove file {file} and all {count} linked faces from the library? \
                 This cannot be undone. Installed system fonts remain installed."
            ),
            "Delete",
            move |this, window, cx| this.delete_file(file, window, cx),
            window,
            cx,
        );
    }

    pub fn delete_file(&mut self, file: FontFileId, window: &mut Window, cx: &mut Context<Self>) {
        self.run(
            "Deleting font file...",
            move |library, _| -> Result<Vec<FontRow>, String> {
                library
                    .with(|db| {
                        library::delete_files(db.conn_mut(), &[file])?;
                        library::list_fonts(db.conn())
                    })
                    .map_err(|e| e.to_string())?
                    .map_err(|e| e.to_string())
            },
            |this, rows, window, cx| match rows {
                Ok(rows) => {
                    this.rows = rows;
                    this.apply_filter(cx);
                    this.status = "Font file removed from the library.".into();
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
    // Rendering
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

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let busy = self.busy();
        let view = cx.entity().downgrade();
        let visible = self.visible.len();
        let has_rows = !self.rows.is_empty();
        let appearance_buttons = Appearance::ALL.map(|appearance| {
            let icon = match appearance {
                Appearance::System => IconName::Monitor,
                Appearance::Light => IconName::Sun,
                Appearance::Dark => IconName::Moon,
            };
            Button::new(SharedString::from(format!(
                "appearance-{}",
                appearance.label()
            )))
            .icon(icon)
            .small()
            .tooltip(appearance.label())
            .selected(self.appearance == appearance)
        });
        h_flex()
            .px_3()
            .py_2()
            .gap_3()
            .justify_between()
            .items_center()
            .border_b_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(Icon::new(IconName::Type).size_5().text_color(theme.primary))
                    .child(
                        div()
                            .font_weight(FontWeight::BOLD)
                            .child("Bevan's Font Manager"),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Button::new("import")
                            .primary()
                            .small()
                            .icon(IconName::Plus)
                            .label("Import")
                            .dropdown_caret(true)
                            .disabled(busy)
                            .dropdown_menu({
                                let view = view.clone();
                                move |menu, _, _| {
                                    menu.item(menu_item(
                                        &view,
                                        "Font files…",
                                        IconName::FilePlus,
                                        busy,
                                        Self::choose_files,
                                    ))
                                    .item(menu_item(
                                        &view,
                                        "Folder…",
                                        IconName::FolderPlus,
                                        busy,
                                        Self::choose_folder,
                                    ))
                                }
                            }),
                    )
                    .child(
                        Button::new("install")
                            .small()
                            .icon(IconName::Download)
                            .label("Install")
                            .dropdown_caret(true)
                            .disabled(busy || !has_rows)
                            .dropdown_menu({
                                let view = view.clone();
                                move |menu, _, _| {
                                    menu.item(menu_item(
                                        &view,
                                        format!("Install filtered ({visible})"),
                                        IconName::ListFilter,
                                        busy || visible == 0,
                                        Self::install_filtered,
                                    ))
                                    .item(menu_item(
                                        &view,
                                        "Install entire library",
                                        IconName::Library,
                                        busy || !has_rows,
                                        Self::install_all,
                                    ))
                                }
                            }),
                    )
                    .child(
                        Button::new("check-installed")
                            .small()
                            .icon(IconName::CheckCheck)
                            .label("Check installed")
                            .tooltip("Scan the system fonts to see which faces are installed")
                            .disabled(busy)
                            .on_click(cx.listener(|t, _, w, cx| t.scan(w, cx))),
                    )
                    .child(
                        Button::new("backup")
                            .small()
                            .icon(IconName::DatabaseBackup)
                            .label("Backup")
                            .dropdown_caret(true)
                            .disabled(busy)
                            .dropdown_menu_with_anchor(Anchor::TopRight, {
                                let view = view.clone();
                                move |menu, _, _| {
                                    menu.item(menu_item(
                                        &view,
                                        "Export backup…",
                                        IconName::Upload,
                                        busy,
                                        Self::choose_backup_destination,
                                    ))
                                    .item(menu_item(
                                        &view,
                                        "Import backup…",
                                        IconName::ArchiveRestore,
                                        busy,
                                        Self::choose_backup_source,
                                    ))
                                }
                            }),
                    )
                    .child(
                        Button::new("refresh")
                            .small()
                            .ghost()
                            .icon(IconName::RefreshCw)
                            .tooltip("Reload the library")
                            .disabled(busy)
                            .on_click(cx.listener(|t, _, w, cx| t.reload(w, cx))),
                    )
                    .child(div().w(px(1.)).h(px(20.)).bg(theme.border))
                    .child(
                        ButtonGroup::new("appearance")
                            .outline()
                            .children(appearance_buttons)
                            .on_click(cx.listener(|this, selected: &Vec<usize>, window, cx| {
                                if let Some(appearance) =
                                    selected.first().and_then(|ix| Appearance::ALL.get(*ix))
                                {
                                    this.set_appearance(*appearance, window, cx);
                                }
                            })),
                    ),
            )
    }

    fn render_list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let counts = model::scope_counts(&self.rows, &self.knowledge);
        let scanned = self.knowledge.is_scanned();
        let scope_buttons = Scope::ALL.into_iter().zip(counts).map(|(scope, count)| {
            Button::new(SharedString::from(format!("scope-{}", scope.label())))
                .label(model::scope_label(scope, count, scanned))
                .small()
                .selected(self.scope == scope)
        });
        let list: AnyElement = if self.visible.is_empty() {
            v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(self.empty.title())
                .into_any_element()
        } else {
            div()
                .size_full()
                .child(
                    uniform_list(
                        "font-list",
                        self.visible.len(),
                        cx.processor(|this, range: Range<usize>, _, cx| {
                            this.render_rows(range, cx)
                        }),
                    )
                    .track_scroll(&self.list_scroll)
                    .size_full(),
                )
                .child(Scrollbar::vertical(&self.list_scroll).mode(ScrollbarMode::Always))
                .into_any_element()
        };
        v_flex()
            .size_full()
            .gap_2()
            .pr_2()
            .child(
                Input::new(&self.search)
                    .prefix(
                        Icon::new(IconName::Search)
                            .small()
                            .text_color(theme.muted_foreground),
                    )
                    .cleanable(true),
            )
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .justify_between()
                    .items_center()
                    .child(
                        ButtonGroup::new("scope")
                            .outline()
                            .disabled(self.busy())
                            .children(scope_buttons)
                            .on_click(cx.listener(|this, selected: &Vec<usize>, window, cx| {
                                if let Some(scope) =
                                    selected.first().and_then(|ix| Scope::ALL.get(*ix))
                                {
                                    this.set_scope(*scope, window, cx);
                                }
                            })),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(model::count_label(self.visible.len(), self.rows.len())),
                    ),
            )
            .child(
                div()
                    .id("font-list-container")
                    .key_context(CONTEXT)
                    .track_focus(&self.list_focus)
                    .on_action(
                        cx.listener(|this, _: &SelectNext, _, cx| this.step_selection(1, cx)),
                    )
                    .on_action(
                        cx.listener(|this, _: &SelectPrevious, _, cx| this.step_selection(-1, cx)),
                    )
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .border_1()
                    .border_color(theme.border)
                    .rounded(theme.radius)
                    .child(list),
            )
    }

    fn render_rows(&mut self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<Stateful<Div>> {
        let theme = cx.theme().clone();
        let selected = self.selected.as_ref().map(|r| r.font_id);
        range
            .filter_map(|ix| self.visible.get(ix).map(|row| (ix, row)))
            .map(|(ix, row)| {
                let is_selected = Some(row.font_id) == selected;
                let badge = self.knowledge.state(row.font_id).badge().map(|badge| {
                    match badge {
                        Badge::Installed => Tag::success().outline(),
                        Badge::NotInstalled => Tag::secondary().outline(),
                    }
                    .small()
                    .flex_shrink_0()
                    .child(badge.label())
                });
                // The height is fixed for uniform_list, so the two lines get
                // explicit line heights and sit centred with a small gap, and
                // a rule separates each row from the next. A bar on the left
                // marks the selection; the right padding clears the scrollbar.
                h_flex()
                    .id(ix)
                    .w_full()
                    .h(px(ROW_HEIGHT))
                    .pl_3()
                    .pr_5()
                    .gap_2()
                    .items_center()
                    .overflow_hidden()
                    .relative()
                    .border_b_1()
                    .border_color(theme.border)
                    .when(is_selected, |d| {
                        d.bg(theme.list_active).text_color(theme.foreground).child(
                            div()
                                .absolute()
                                .left_0()
                                .top_0()
                                .bottom_0()
                                .w(px(3.))
                                .bg(theme.primary),
                        )
                    })
                    .when(!is_selected, |d| d.hover(|d| d.bg(theme.list_hover)))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(14.))
                                    .line_height(px(18.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .overflow_hidden()
                                    .child(row.family_name.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .line_height(px(16.))
                                    .text_color(theme.muted_foreground)
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .overflow_hidden()
                                    .child(model::row_detail(row)),
                            ),
                    )
                    .children(badge)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.list_focus.focus(window, cx);
                        this.select_index(ix, cx);
                    }))
            })
            .collect()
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

    fn render_empty(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let empty = self.empty;
        let icon = match empty {
            EmptyState::NoMatches => IconName::SearchX,
            EmptyState::Loading | EmptyState::EmptyLibrary => IconName::Type,
        };
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_2()
            .p_6()
            .child(
                div()
                    .size_12()
                    .mb_2()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(theme.muted)
                    .child(Icon::new(icon).size_6().text_color(theme.muted_foreground)),
            )
            .child(
                div()
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(empty.title()),
            )
            .child(
                div()
                    .max_w(px(360.))
                    .text_sm()
                    .text_center()
                    .text_color(theme.muted_foreground)
                    .child(empty.hint()),
            )
            .when(empty.offers_import(), |d| {
                d.child(
                    h_flex()
                        .mt_2()
                        .gap_2()
                        .child(
                            Button::new("empty-import-files")
                                .primary()
                                .icon(IconName::FilePlus)
                                .label("Import fonts…")
                                .disabled(self.busy())
                                .on_click(cx.listener(|t, _, w, cx| t.choose_files(w, cx))),
                        )
                        .child(
                            Button::new("empty-import-folder")
                                .icon(IconName::FolderPlus)
                                .label("Import folder…")
                                .disabled(self.busy())
                                .on_click(cx.listener(|t, _, w, cx| t.choose_folder(w, cx))),
                        ),
                )
            })
    }

    fn render_detail(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(row) = &self.selected else {
            return div()
                .size_full()
                .pl_3()
                .child(self.render_empty(cx))
                .into_any_element();
        };
        let theme = cx.theme();
        let busy = self.busy();
        let sample = self.sample.read(cx).value();
        let specimen: AnyElement = match &self.specimen {
            Specimen::Ready(font) => v_flex()
                .gap_1()
                .children(sample.split('\n').map(|line| {
                    div()
                        .font(font.clone())
                        .text_size(px(self.size))
                        .line_height(relative(1.25))
                        .child(if line.is_empty() {
                            " ".to_string()
                        } else {
                            line.to_string()
                        })
                }))
                .into_any_element(),
            Specimen::Unavailable(e) => h_flex()
                .gap_2()
                .items_center()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(Tag::warning().small().child("Preview unavailable"))
                .child(e.clone())
                .into_any_element(),
            Specimen::Loading { .. } => h_flex()
                .gap_2()
                .items_center()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(Spinner::new().small())
                .child("Loading preview…")
                .into_any_element(),
            Specimen::None => div().into_any_element(),
        };
        let presets = SamplePreset::ALL.map(|preset| {
            Button::new(SharedString::from(format!("preset-{}", preset.label())))
                .label(preset.label())
                .ghost()
                .xsmall()
                .on_click(cx.listener(move |t, _, w, cx| t.set_sample(preset, w, cx)))
        });
        let quick_sizes = model::QUICK_SIZES.map(|size| {
            Button::new(SharedString::from(format!("size-{size}")))
                .label(format!("{size:.0}"))
                .ghost()
                .xsmall()
                .selected((self.size - size).abs() < 0.5)
                .on_click(cx.listener(move |t, _, w, cx| t.set_size(size, w, cx)))
        });
        v_flex()
            .size_full()
            .pl_3()
            .gap_3()
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_2xl()
                            .font_weight(FontWeight::BOLD)
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .overflow_hidden()
                            .child(row.family_name.clone()),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .flex_wrap()
                            .child(
                                div()
                                    .text_color(theme.muted_foreground)
                                    .child(row.subfamily_name.clone()),
                            )
                            .children(
                                model::metadata_tags(row)
                                    .into_iter()
                                    .map(|tag| Tag::secondary().outline().small().child(tag)),
                            ),
                    ),
            )
            .child(
                div()
                    .id("specimen")
                    .flex_1()
                    .min_h_0()
                    .p_5()
                    .overflow_y_scroll()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .child(specimen),
            )
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(div().text_sm().child("Preview text"))
                    .child(h_flex().gap_1().children(presets)),
            )
            .child(Textarea::new(&self.sample))
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .child(div().text_sm().child("Size"))
                    .child(div().flex_1().child(Slider::new(&self.slider)))
                    .child(
                        div()
                            .w(px(48.))
                            .text_sm()
                            .text_right()
                            .child(format!("{:.0} px", self.size)),
                    )
                    .child(h_flex().gap_1().children(quick_sizes)),
            )
            .child(
                h_flex()
                    .justify_between()
                    .child(
                        Button::new("install-selected")
                            .primary()
                            .icon(IconName::Download)
                            .label("Install font file")
                            .disabled(busy)
                            .on_click(cx.listener(|t, _, w, cx| t.install_selected(w, cx))),
                    )
                    .child(
                        Button::new("delete-selected")
                            .danger()
                            .outline()
                            .icon(IconName::Trash)
                            .label("Delete from library")
                            .disabled(busy)
                            .on_click(cx.listener(|t, _, w, cx| t.delete_selected(w, cx))),
                    ),
            )
            .into_any_element()
    }

    fn render_footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let path: SharedString = std::path::absolute(self.library.path())
            .unwrap_or_else(|_| self.library.path().to_path_buf())
            .display()
            .to_string()
            .into();
        h_flex()
            .h(px(30.))
            .px_3()
            .gap_3()
            .items_center()
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.secondary)
            .text_xs()
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .items_center()
                    .when(self.busy(), |d| d.child(Spinner::new().xsmall()))
                    .child(
                        div()
                            .min_w_0()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .overflow_hidden()
                            .child(self.status.clone()),
                    ),
            )
            .child(
                h_flex()
                    .id("library-path")
                    .max_w(relative(0.5))
                    .gap_1()
                    .items_center()
                    .text_color(theme.muted_foreground)
                    .child(Icon::new(IconName::Database).xsmall())
                    .child(
                        div()
                            .min_w_0()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .overflow_hidden()
                            .child(path.clone()),
                    )
                    .tooltip(move |window, cx| Tooltip::new(path.clone()).build(window, cx)),
            )
    }

    /// Shown while files are dragged over the window. GPUI applies the
    /// group's drag-over style, so the view keeps no drag state.
    fn render_drop_overlay(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .absolute()
            .inset_0()
            .p_3()
            .invisible()
            .group_drag_over::<ExternalPaths>(APP_GROUP, |style| style.visible())
            .child(
                v_flex()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .rounded(theme.radius)
                    .border_2()
                    .border_dashed()
                    .border_color(theme.primary)
                    .bg(theme.background.opacity(0.9))
                    .child(
                        Icon::new(IconName::Upload)
                            .size_10()
                            .text_color(theme.primary),
                    )
                    .child(
                        div()
                            .text_xl()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Drop fonts to import"),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child("Font files (TTF, OTF, TTC, OTC) or folders"),
                    ),
            )
    }
}

impl Render for AppView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        v_flex()
            .id("app")
            .group(APP_GROUP)
            .relative()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                if this.busy() {
                    return;
                }
                let paths = paths.paths().to_vec();
                if !paths.is_empty() {
                    this.import_paths(paths, window, cx);
                }
            }))
            .child(self.render_toolbar(cx))
            .child(
                div().flex_1().min_h_0().p_3().child(
                    h_resizable("split")
                        .child(resizable_panel().size(px(400.)).child(self.render_list(cx)))
                        .child(resizable_panel().child(self.render_detail(cx))),
                ),
            )
            .child(self.render_footer(cx))
            .child(self.render_drop_overlay(cx))
    }
}

/// A dropdown item that runs `action` on the view.
fn menu_item(
    view: &WeakEntity<AppView>,
    label: impl Into<SharedString>,
    icon: IconName,
    disabled: bool,
    action: fn(&mut AppView, &mut Window, &mut Context<AppView>),
) -> PopupMenuItem {
    let view = view.clone();
    PopupMenuItem::new(label)
        .icon(icon)
        .disabled(disabled)
        .on_click(move |_, window, cx| {
            view.update(cx, |this, cx| action(this, window, cx)).ok();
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
