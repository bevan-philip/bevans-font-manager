//! Drawing the library window: the toolbar, the font list, the detail pane,
//! the status bar and the drop overlay. Each part reads the view's state and
//! wires its events back to the view's operations.

use std::ops::Range;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonGroup, ButtonVariants as _};
use gpui_kit::component::input::{Input, Textarea};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::progress::Progress;
use gpui_kit::component::resizable::{h_resizable, resizable_panel};
use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};
use gpui_kit::component::slider::Slider;
use gpui_kit::component::tag::Tag;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::appearance::Appearance;
use crate::model::{self, Badge, EmptyState, ListItem, SamplePreset, ScanNote, Scope, Selection};
use crate::specimen::Specimen;
use crate::spinner::spinner;

use super::{Activity, AppView, CONTEXT, CollapseFamily, ExpandFamily, SelectNext, SelectPrevious};

const ROW_HEIGHT: f32 = 52.;
const APP_GROUP: &str = "app";

impl AppView {
    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let busy = self.busy();
        let view = cx.entity().downgrade();
        let visible: usize = self.families.iter().map(|f| f.faces.len()).sum();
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
                            .tooltip("Reload the library and recheck installed fonts")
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
        let known = self.knowledge.is_known();
        let scope_buttons = Scope::ALL
            .into_iter()
            .zip(self.scope_counts)
            .map(|(scope, count)| {
                Button::new(SharedString::from(format!("scope-{}", scope.label())))
                    .label(model::scope_label(scope, count, known))
                    .small()
                    .selected(self.scope == scope)
                    .disabled(scope != Scope::All && !known)
            });
        let list: AnyElement = if self.items.is_empty() {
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
                        self.items.len(),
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
                            .children(scope_buttons)
                            .on_click(cx.listener(|this, selected: &Vec<usize>, _, cx| {
                                if let Some(scope) =
                                    selected.first().and_then(|ix| Scope::ALL.get(*ix))
                                {
                                    this.set_scope(*scope, cx);
                                }
                            })),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(model::count_label(&self.families, self.rows.len())),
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
                    .on_action(cx.listener(|this, _: &ExpandFamily, _, cx| this.expand_current(cx)))
                    .on_action(
                        cx.listener(|this, _: &CollapseFamily, _, cx| this.collapse_current(cx)),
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
        range
            .filter_map(|ix| self.items.get(ix).map(|&item| (ix, item)))
            .map(|(ix, item)| {
                let is_selected =
                    self.selected.as_ref() == Some(&Selection::of(&self.families, item));
                let (title, detail, badge, lead): (String, String, Option<Badge>, AnyElement) =
                    match item {
                        ListItem::Family(family_ix) => {
                            let family = &self.families[family_ix];
                            let key = family.key.clone();
                            let icon = if self.expanded.contains(&family.key) {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            };
                            let toggle = div()
                                .id(SharedString::from(format!("toggle-{ix}")))
                                .flex_shrink_0()
                                .p_1()
                                .rounded(theme.radius)
                                .hover(|d| d.bg(theme.muted))
                                .child(Icon::new(icon).small().text_color(theme.muted_foreground))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.list_focus.focus(window, cx);
                                    this.toggle_family(key.clone(), cx);
                                }));
                            (
                                family.name.clone(),
                                model::family_detail(family),
                                model::family_badge(&family.faces, &self.knowledge),
                                toggle.into_any_element(),
                            )
                        }
                        ListItem::Face { family, face } => {
                            let row = &self.families[family].faces[face];
                            (
                                row.subfamily_name.clone(),
                                model::face_detail(row),
                                self.knowledge.state(row).badge(),
                                // Lines the face up under its family's name.
                                div().w(px(24.)).flex_shrink_0().into_any_element(),
                            )
                        }
                    };
                let is_family = matches!(item, ListItem::Family(_));
                let badge = badge.map(|badge| {
                    match badge {
                        Badge::Installed => Tag::success().outline(),
                        Badge::NotInstalled => Tag::secondary().outline(),
                        Badge::Partial { .. } => Tag::info().outline(),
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
                    .pl_2()
                    .pr_5()
                    .gap_1()
                    .items_center()
                    .overflow_hidden()
                    .relative()
                    .border_b_1()
                    .border_color(theme.border)
                    .when(!is_family, |d| d.bg(theme.secondary.opacity(0.5)))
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
                    .child(lead)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(14.))
                                    .line_height(px(18.))
                                    .when(is_family, |d| d.font_weight(FontWeight::SEMIBOLD))
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .overflow_hidden()
                                    .child(title),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .line_height(px(16.))
                                    .text_color(theme.muted_foreground)
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .overflow_hidden()
                                    .child(detail),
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
        let header = match (self.selected_face(), self.selected_family()) {
            (Some(row), _) => DetailHeader {
                title: row.family_name.clone(),
                subtitle: Some(row.subfamily_name.clone()),
                tags: model::metadata_tags(row),
                install: "Install font file",
                delete: "Delete from library",
            },
            (None, Some(family)) => DetailHeader {
                title: family.name.clone(),
                subtitle: None,
                tags: model::family_tags(family),
                install: "Install family",
                delete: "Delete family",
            },
            (None, None) => {
                return div()
                    .size_full()
                    .pl_3()
                    .child(self.render_empty(cx))
                    .into_any_element();
            }
        };
        let theme = cx.theme();
        let busy = self.busy();
        let sample = self.sample.read(cx).value();
        let size = px(self.size);
        let unavailable = |e: &str| {
            h_flex()
                .gap_2()
                .items_center()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(Tag::warning().small().child("Preview unavailable"))
                .child(e.to_string())
        };
        let specimen: AnyElement = match &self.preview.specimen {
            Specimen::Ready(font) => v_flex()
                .gap_1()
                .children(sample.split('\n').map(|line| {
                    div()
                        .font(font.clone())
                        .text_size(size)
                        .line_height(relative(1.25))
                        .child(if line.is_empty() {
                            " ".to_string()
                        } else {
                            line.to_string()
                        })
                }))
                .into_any_element(),
            Specimen::Family(lines) => {
                // One line of the sample in each face, as a waterfall.
                let text = sample
                    .lines()
                    .find(|line| !line.trim().is_empty())
                    .unwrap_or(" ")
                    .to_string();
                v_flex()
                    .gap_4()
                    .children(lines.iter().map(|line| {
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(line.style_name.clone()),
                            )
                            .child(match &line.font {
                                Ok(font) => div()
                                    .font(font.clone())
                                    .text_size(size)
                                    .line_height(relative(1.25))
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .child(text.clone())
                                    .into_any_element(),
                                Err(e) => unavailable(e).into_any_element(),
                            })
                    }))
                    .into_any_element()
            }
            Specimen::Unavailable(e) => unavailable(e).into_any_element(),
            Specimen::Loading { .. } => h_flex()
                .gap_2()
                .items_center()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(spinner(px(14.), theme.muted_foreground))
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
                            .child(header.title),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .flex_wrap()
                            .children(header.subtitle.map(|subtitle| {
                                div().text_color(theme.muted_foreground).child(subtitle)
                            }))
                            .children(
                                header
                                    .tags
                                    .into_iter()
                                    .map(|tag| Tag::secondary().outline().small().child(tag)),
                            ),
                    ),
            )
            .child(
                // The frame clips; the padding is inside the scrolled content,
                // so text never slides under the frame's edge and the last
                // line keeps its bottom margin.
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .child(
                        div()
                            .id("specimen")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.specimen_scroll)
                            .child(div().p_5().pr_6().child(specimen)),
                    )
                    .child(Scrollbar::vertical(&self.specimen_scroll)),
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
                            .label(header.install)
                            .disabled(busy)
                            .on_click(cx.listener(|t, _, w, cx| t.install_selected(w, cx))),
                    )
                    .child(
                        Button::new("delete-selected")
                            .danger()
                            .outline()
                            .icon(IconName::Trash)
                            .label(header.delete)
                            .disabled(busy)
                            .on_click(cx.listener(|t, _, w, cx| t.delete_selected(w, cx))),
                    ),
            )
            .into_any_element()
    }

    fn render_footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let scan_note = self.render_scan_note(cx);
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
                    .children(self.render_activity(cx))
                    .child(
                        div()
                            .min_w_0()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .overflow_hidden()
                            .child(self.status.clone()),
                    ),
            )
            .children(scan_note)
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

    /// Before the status line: a progress bar once the running operation has
    /// reported progress, a spinner before then, nothing when idle.
    fn render_activity(&self, cx: &Context<Self>) -> Option<AnyElement> {
        match self.activity {
            Activity::Idle => None,
            Activity::Busy { progress: None } => {
                Some(spinner(px(12.), cx.theme().foreground).into_any_element())
            }
            Activity::Busy {
                progress: Some(tracked),
            } => Some(
                Progress::new("operation-progress")
                    .xsmall()
                    .w(px(120.))
                    .flex_shrink_0()
                    .value(model::install_percent(tracked.latest))
                    .accessibility_label("Install progress")
                    .into_any_element(),
            ),
        }
    }

    /// The scan's progress or trouble, beside the library path.
    fn render_scan_note(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let note = ScanNote::of(&self.knowledge, self.is_scanning())?;
        let theme = cx.theme();
        let lead = match note {
            ScanNote::Checking => spinner(px(12.), theme.muted_foreground).into_any_element(),
            ScanNote::Unreadable(_) | ScanNote::Failed(_) => Icon::new(IconName::TriangleAlert)
                .xsmall()
                .text_color(theme.warning)
                .into_any_element(),
        };
        let tooltip: SharedString = note.tooltip().into();
        Some(
            h_flex()
                .id("scan-note")
                .flex_shrink_0()
                .gap_1()
                .items_center()
                .text_color(theme.muted_foreground)
                .child(lead)
                .child(note.label())
                .when(matches!(note, ScanNote::Unreadable(_)), |d| {
                    d.cursor_pointer()
                        .hover(|d| d.text_color(theme.foreground))
                        .on_click(cx.listener(|t, _, w, cx| t.show_unreadable(w, cx)))
                })
                .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
                .into_any_element(),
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

/// What the detail pane says about the selection: a face or a family.
struct DetailHeader {
    title: String,
    subtitle: Option<String>,
    tags: Vec<String>,
    install: &'static str,
    delete: &'static str,
}

/// A dropdown item that runs `action` on `view`.
fn menu_item<V: 'static>(
    view: &WeakEntity<V>,
    label: impl Into<SharedString>,
    icon: IconName,
    disabled: bool,
    action: fn(&mut V, &mut Window, &mut Context<V>),
) -> PopupMenuItem {
    let view = view.clone();
    PopupMenuItem::new(label)
        .icon(icon)
        .disabled(disabled)
        .on_click(move |_, window, cx| {
            view.update(cx, |this, cx| action(this, window, cx)).ok();
        })
}
