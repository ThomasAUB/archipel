//! The dashboard tab: toolbar (filters, category filter, view chips),
//! the column header and the repo rows, and the quick edit pane lying over
//! their right edge.

use std::sync::Arc;

use archipel_app::dashboard::{Cell, CellBadge, DashboardRow};
use archipel_app::{App as Core, Command, Extensions};
use archipel_model::forge::CiRun;
use archipel_model::ui_state::{SortDirection, UiState};
use archipel_model::{RepoId, Timestamp};
use archipel_theme::ColorToken as T;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, ClickEvent, Context, DragMoveEvent, Empty, Entity, KeyDownEvent, MouseButton,
    MouseDownEvent, Pixels, SharedString, StyleRefinement, WeakEntity, Window, div, px,
};

use crate::ci_tooltip::CiTooltip;
use crate::forecast_badge::pill;
use crate::quick_edit::{QuickEdit, QuickEditEvent};
use crate::theme::{color, radius, row_height, staging_surface, text_size, tone};
use crate::widgets::{
    Pane, PaneDrag, Slot as _, TextTooltip, button, check_menu_item, chip, list_row,
    primary_button, resize_pane, scroll_menu, splitter, steady_chip, unmodified,
};

use super::Workspace;
use super::menus::Menu;

/// Default relative widths of the dashboard columns, by position.
const DEFAULT_WIDTHS: [f32; 8] = [2.0, 1.4, 1.0, 1.2, 1.0, 0.8, 1.0, 0.9];

/// Narrowest a dashboard column can be dragged, in logical pixels.
const MIN_COLUMN: f32 = 40.0;

/// Default relative width of the dashboard column at `i`.
fn default_width(i: usize) -> f32 {
    DEFAULT_WIDTHS.get(i).copied().unwrap_or(1.0)
}

/// Relative widths of the dashboard columns, in order: as the user left
/// them, else their default. The header, the rows and the dependency tree
/// all lay their cells out with them.
pub(super) fn column_widths(ext: &Extensions, ui: &UiState) -> Vec<f32> {
    ext.columns
        .columns()
        .iter()
        .enumerate()
        .map(|(i, col)| {
            ui.column_widths
                .get(col.id())
                .copied()
                .filter(|w| w.is_finite() && *w > 0.0)
                .unwrap_or_else(|| default_width(i))
        })
        .collect()
}

/// Moves the border after column `i` to `x` pixels from the columns' left
/// edge, the columns being `total` pixels wide: column `i` takes room from
/// column `i + 1` or gives it back, the others stay put, and neither gets
/// narrower than [`MIN_COLUMN`].
fn drag_border(widths: &mut [f32], i: usize, x: f32, total: f32) {
    if i + 1 >= widths.len() || total <= 0.0 {
        return;
    }
    let per_px = widths.iter().sum::<f32>() / total;
    let left: f32 = widths[..i].iter().sum();
    let pair = widths[i] + widths[i + 1];
    let min = (MIN_COLUMN * per_px).min(pair / 2.0);
    let width = (x * per_px - left).clamp(min, pair - min);
    widths[i] = width;
    widths[i + 1] = pair - width;
}

/// Gives column `i` its default width back, taking the difference from
/// column `i + 1` or giving it to it (the border it was dragged by), that
/// one kept at a quarter of its default at least.
fn reset_border(widths: &mut [f32], i: usize) {
    let Some(old) = widths.get(i).copied() else {
        return;
    };
    widths[i] = default_width(i);
    if let Some(next) = widths.get_mut(i + 1) {
        *next = (*next + old - default_width(i)).max(default_width(i + 1) / 4.0);
    }
}

/// Saves `widths` as the column widths of `ui`, keeping only those that
/// differ from their default.
fn store_widths(ui: &mut UiState, ext: &Extensions, widths: &[f32]) {
    for (i, (col, w)) in ext.columns.columns().iter().zip(widths).enumerate() {
        if (w - default_width(i)).abs() < 1e-3 {
            ui.column_widths.remove(col.id());
        } else {
            ui.column_widths.insert(col.id().to_owned(), *w);
        }
    }
}

/// Drag payload of a Column Resize Handle: the index of the column whose
/// right border is dragged.
struct ColumnDrag(usize);

/// The grab area on the right edge of a header cell, dragging the border
/// with the next column; a double-click resets the column's width.
fn column_handle(i: usize, cx: &mut Context<Workspace>) -> AnyElement {
    let group = SharedString::from(format!("col-resize-{i}"));
    let accent = color(cx, T::Accent);
    div()
        .id(group.clone())
        .group(group.clone())
        .w(px(7.0))
        .h_full()
        .flex_none()
        .flex()
        .justify_center()
        .cursor_col_resize()
        .tooltip(|_, cx| TextTooltip::view(&["Drag to resize, double-click to reset".into()], cx))
        .on_drag(ColumnDrag(i), |_, _, _, cx| cx.new(|_| Empty))
        .on_click(cx.listener(move |this, e: &ClickEvent, _, cx| {
            cx.stop_propagation();
            if e.click_count() > 1 {
                let ext = this.core.extensions().clone();
                this.core.update_ui_state(|ui| {
                    let mut widths = column_widths(&ext, ui);
                    reset_border(&mut widths, i);
                    store_widths(ui, &ext, &widths);
                });
                cx.notify();
            }
        }))
        .child(
            div()
                .w(px(1.0))
                .h(px(12.0))
                .my_auto()
                .bg(color(cx, T::BorderSubtle))
                .group_hover(group, move |s| s.h_full().bg(accent)),
        )
        .into_any_element()
}

impl Workspace {
    /// Opens the quick edit pane on a repo, or closes it when it already
    /// shows that repo.
    fn toggle_quick_edit(&mut self, id: RepoId, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .quick_edit
            .as_ref()
            .is_some_and(|(p, _)| p.read(cx).repo() == id)
        {
            self.quick_edit = None;
            self.focus.focus(window, cx);
            cx.notify();
            return;
        }
        let Some(row) = self.core.row(id) else {
            return;
        };
        let core = self.core.clone();
        let pane = cx.new(|cx| QuickEdit::new(core, &row, window, cx));
        let sub = cx.subscribe_in(
            &pane,
            window,
            |this: &mut Self, _, event: &QuickEditEvent, window, cx| {
                match event {
                    QuickEditEvent::Closed => {
                        this.quick_edit = None;
                        this.focus.focus(window, cx);
                    }
                    QuickEditEvent::OpenTab(id) => {
                        this.quick_edit = None;
                        this.dispatch(Command::OpenRepoTab(*id), cx);
                    }
                }
                cx.notify();
            },
        );
        let staging = cx.subscribe_in(&pane, window, Self::on_staging);
        // Its open diff is drawn here, in place of the rows.
        let redraw = cx.observe(&pane, |_, _, cx| cx.notify());
        self.quick_edit = Some((pane, [sub, staging, redraw]));
        cx.notify();
    }

    /// ↑ / ↓ / Esc on the dashboard go to the quick edit pane (its open
    /// diff first), unless a menu or overlay is up or an input has focus.
    /// Whether the pane took the key.
    pub(super) fn quick_edit_key(
        &mut self,
        e: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.overlay.is_some() || self.menu.is_some() {
            return false;
        }
        let on_dashboard = self
            .core
            .ui_state()
            .is_some_and(|ui| ui.focus().is_dashboard());
        let Some((pane, _)) = &self.quick_edit else {
            return false;
        };
        let keys_free = self.focus.is_focused(window) || pane.read(cx).is_focused(window);
        if !on_dashboard || !keys_free {
            return false;
        }
        // Ctrl+C / Esc on the open diff's selected text first.
        if pane.update(cx, |p, cx| p.on_diff_key(e, window, cx)) {
            cx.stop_propagation();
            return true;
        }
        if !unmodified(e.keystroke.modifiers) {
            return false;
        }
        if pane.update(cx, |p, cx| p.on_key(&e.keystroke.key, cx)) {
            cx.stop_propagation();
            return true;
        }
        false
    }

    /// Typing on the dashboard filters the repos by name: a character adds
    /// to the filter, Backspace removes the last one, Esc clears it (once
    /// the quick edit pane, which hears it first, is closed). Only when the
    /// dashboard itself or the quick edit pane has focus, not an input, and
    /// no menu or overlay is up.
    pub(super) fn name_filter_key(
        &mut self,
        e: &KeyDownEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let m = e.keystroke.modifiers;
        if m.control || m.alt || m.platform {
            return;
        }
        if self.overlay.is_some() || self.menu.is_some() || self.core.project().is_none() {
            return;
        }
        let on_dashboard = self
            .core
            .ui_state()
            .is_some_and(|ui| ui.focus().is_dashboard());
        let pane_focused = self
            .quick_edit
            .as_ref()
            .is_some_and(|(p, _)| p.read(cx).is_focused(window));
        if !on_dashboard || !(self.focus.is_focused(window) || pane_focused) {
            return;
        }
        let mut filter = self.core.name_filter();
        match e.keystroke.key.as_str() {
            "backspace" if !filter.is_empty() => {
                filter.pop();
            }
            "escape" if !filter.is_empty() && self.quick_edit.is_none() => filter.clear(),
            _ => {
                let Some(typed) = e.keystroke.key_char.as_deref() else {
                    return;
                };
                // A leading space is no name.
                if typed.chars().any(char::is_control)
                    || filter.is_empty() && typed.trim().is_empty()
                {
                    return;
                }
                filter.push_str(typed);
            }
        }
        self.core.set_name_filter(&filter);
        cx.stop_propagation();
        cx.notify();
    }

    /// The name filter typed on the dashboard, with a button clearing it.
    fn render_name_filter(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let filter = self.core.name_filter();
        if filter.is_empty() {
            return None;
        }
        Some(
            div()
                .flex()
                .items_center()
                .gap_1()
                .px_2()
                .rounded(radius(cx))
                .border_1()
                .border_color(color(cx, T::Accent))
                .text_xs()
                .child(div().text_color(color(cx, T::FgMuted)).child("Name:"))
                .child(div().font_family(crate::theme::mono_font(cx)).child(filter))
                .child(
                    div()
                        .id("name-filter-clear")
                        .cursor_pointer()
                        .text_color(color(cx, T::FgMuted))
                        .hover(|s| s.text_color(color(cx, T::FgDefault)))
                        .tooltip(|_, cx| {
                            TextTooltip::view(&["Clear the name filter (Esc)".into()], cx)
                        })
                        .child("✕")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.core.set_name_filter("");
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }

    fn render_dashboard_toolbar(&mut self, ui: &UiState, cx: &mut Context<Self>) -> AnyElement {
        let active = &ui.filters;
        let ext = self.core.extensions().clone();
        let hidden = self.core.hidden_count();
        let view_chips = div()
            .flex()
            .gap_1()
            .child(
                chip("view-tree", "Tree", ui.show_dependency_tree, cx).on_click(
                    cx.listener(|this, _, _, cx| this.dispatch(Command::ToggleDependencyTree, cx)),
                ),
            )
            .child(
                chip("view-branches", "Branches…", false, cx)
                    .on_click(cx.listener(|this, _, window, cx| this.open_branches(window, cx))),
            )
            .child(
                chip("view-stats", "Statistics…", false, cx)
                    .tooltip(|_, cx| {
                        TextTooltip::view(
                            &["Statistics of the selected repos (all when none)".into()],
                            cx,
                        )
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_stats_in_focus(window, cx);
                    })),
            )
            // Its room kept while nothing is hidden, and as wide whatever
            // the count.
            .child(
                steady_chip(
                    "view-hidden",
                    format!("Hidden ({hidden})"),
                    &["Hidden (000)"],
                    ui.show_hidden,
                    cx,
                )
                .shown_if(hidden > 0 || ui.show_hidden)
                .on_click(
                    cx.listener(|this, _, _, cx| this.dispatch(Command::ToggleShowHidden, cx)),
                ),
            );
        // Stop before the count, so it stays put while the count grows.
        let scan = match self.scan {
            Some((found, true)) => Some(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_xs()
                    .text_color(color(cx, T::FgMuted))
                    .child(button("scan-stop", "Stop", cx).on_click(
                        cx.listener(|this, _, _, cx| this.dispatch(Command::CancelScan, cx)),
                    ))
                    .child(format!("Scanning the folder… {found} found")),
            ),
            _ => None,
        };
        let name_filter = self.render_name_filter(cx);
        let category_dropdown = self.render_category_filter(ui, cx);
        let set_selector = self.render_set_selector(ui, cx);
        let filters = ext.filters.filters().iter().map(|f| {
            let id = f.id().to_owned();
            let active = active.contains(&id);
            chip(
                SharedString::from(format!("filter-{id}")),
                f.label().to_owned(),
                active,
                cx,
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.dispatch(Command::ToggleFilter(id.clone()), cx);
            }))
        });
        // The fixed chips lead, those of a varying label next, and what
        // comes and goes (the typed name filter, the scan) last: each chip
        // keeps its place as the filter is typed or a scan counts.
        div()
            .flex()
            .flex_wrap()
            .justify_between()
            .items_center()
            .gap_2()
            .px_3()
            .py_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap_3()
                    .child(view_chips)
                    .child(div().flex().flex_wrap().gap_1().children(filters))
                    .child(set_selector)
                    .children(category_dropdown)
                    .children(name_filter)
                    .children(scan),
            )
            .into_any_element()
    }

    #[allow(clippy::too_many_lines)] // declarative element tree
    pub(super) fn render_dashboard(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.core.project().is_none() {
            return div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_3()
                .text_color(color(cx, T::FgMuted))
                .child("Archipel works on projects: groups of repositories.")
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            primary_button("new-project", "New project from a folder…", cx)
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.new_project_from_folder(cx)),
                                ),
                        )
                        .child(
                            button("open-project", "Open an archipel.toml…", cx)
                                .on_click(cx.listener(|this, _, _, cx| this.open_project_file(cx))),
                        ),
                )
                .into_any_element();
        }
        let ui = self.core.ui_state().unwrap_or_default();
        let ext = self.core.extensions().clone();
        let rows = self.core.visible_rows();
        let now = Timestamp::now();
        let toolbar = self.render_dashboard_toolbar(&ui, cx);
        let widths = column_widths(&ext, &ui);
        let columns = ext.columns.columns().len();
        let cells = ext.columns.columns().iter().enumerate().map(|(i, col)| {
            let id = col.id().to_owned();
            let arrow = match (
                ui.sort_column.as_deref() == Some(col.id()),
                ui.sort_direction,
            ) {
                (true, SortDirection::Ascending) => " ▲",
                (true, SortDirection::Descending) => " ▼",
                _ => "",
            };
            let title = div()
                .id(SharedString::from(format!("col-{id}")))
                .flex_1()
                .min_w_0()
                .truncate()
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.dispatch(Command::SortBy(id.clone()), cx);
                }))
                .child(format!("{}{arrow}", col.header().to_uppercase()));
            // The last column has no border to drag: the rows end there.
            let handle = (i + 1 < columns).then(|| column_handle(i, cx));
            div()
                .flex_grow(widths.get(i).copied().unwrap_or(1.0))
                .flex_basis(px(0.0))
                .min_w_0()
                .h_full()
                .flex()
                .items_center()
                .child(title)
                .children(handle)
        });
        let cells: Vec<_> = cells.collect();
        let header = div().px_3().h(row_height(cx)).flex().child(
            // Without the padding, so its bounds are the columns'.
            div()
                .flex_1()
                .flex()
                .items_center()
                .text_xs()
                .text_color(color(cx, T::FgSubtle))
                .on_drag_move(cx.listener(|this, e: &DragMoveEvent<ColumnDrag>, _, cx| {
                    let i = e.drag(cx).0;
                    let x = f32::from(e.event.position.x - e.bounds.left());
                    let total = f32::from(e.bounds.size.width);
                    let ext = this.core.extensions().clone();
                    this.core.update_ui_state(|ui| {
                        let mut widths = column_widths(&ext, ui);
                        drag_border(&mut widths, i, x, total);
                        store_widths(ui, &ext, &widths);
                    });
                    cx.notify();
                }))
                .children(cells),
        );
        let selected = ui.batch_selection();
        let body: Vec<AnyElement> = if ui.show_dependency_tree {
            let tree = self.core.dependency_tree();
            self.render_tree(&tree, &rows, &selected, &ui, &widths, cx)
        } else {
            self.dash_rows
                .retain(|id, _| rows.iter().any(|r| r.id == *id));
            let all_worktrees = ui
                .filters
                .iter()
                .any(|f| f == archipel_app::dashboard::WORKTREES_FILTER);
            let set_view = ui.active_set().is_some();
            rows.iter()
                .enumerate()
                .map(|(i, row)| {
                    let mut content = RowContent::new(&ext, row, now, &selected, &widths);
                    if !set_view {
                        content.nesting = nesting(row, rows.get(i + 1), &ui, all_worktrees);
                    }
                    let two_lines = content
                        .cells
                        .first()
                        .is_some_and(|c| c.cell.detail.is_some());
                    let height = row_box_height(two_lines, window, cx);
                    self.dash_row(content, cx)
                        .cached(StyleRefinement::default().w_full().h(height))
                        .into_any_element()
                })
                .collect()
        };
        // A repo removed or hidden since its pane opened closes the pane.
        if let Some((pane, _)) = &self.quick_edit {
            let repo = pane.read(cx).repo();
            if !rows.iter().any(|r| r.id == repo) {
                self.quick_edit = None;
            }
        }
        let pane = self.quick_edit.as_ref().map(|(p, _)| p.clone());
        // A file clicked in the pane shows its diff in place of the rows.
        let diff = pane
            .as_ref()
            .and_then(|p| p.update(cx, |q, cx| q.render_diff(window, cx)));
        let diff_shown = diff.is_some();
        let main = match diff {
            Some(diff) => diff,
            None => div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .overflow_hidden()
                .child(toolbar)
                .child(header)
                .child(
                    div()
                        .id("dash-rows")
                        .flex_1()
                        .overflow_y_scrollbar()
                        .children(body),
                )
                .into_any_element(),
        };
        let width = ui.quick_edit_width;
        // The pane lies over the rows' right edge instead of narrowing them,
        // so toggling it leaves the list in place. A diff (only shown with
        // the pane open) is kept clear of it, splitter included.
        let main = if diff_shown {
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .pr(px(width + 5.0))
                .child(main)
                .into_any_element()
        } else {
            main
        };
        div()
            .flex_1()
            .flex()
            .relative()
            .overflow_hidden()
            .on_drag_move(cx.listener(|this, e: &DragMoveEvent<PaneDrag>, _, cx| {
                // Every row listening for `PaneDrag` sees every splitter's
                // drag: only the quick edit pane is ours.
                let pane = e.drag(cx).0;
                if pane != Pane::QuickEdit {
                    return;
                }
                let (x, bounds) = (e.event.position.x, e.bounds);
                this.core
                    .update_ui_state(|ui| resize_pane(ui, pane, x, bounds));
                cx.notify();
            }))
            .child(main)
            .when_some(pane, |d, pane| {
                d.child(
                    div()
                        .id("quick-edit-overlay")
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .right_0()
                        .flex()
                        .occlude()
                        .child(splitter(Pane::QuickEdit, cx).bg(staging_surface(cx)))
                        .child(div().w(px(width)).h_full().flex().flex_col().child(pane)),
                )
            })
            .into_any_element()
    }

    /// The view of a dashboard row, notified only when what it shows
    /// changes: the others are drawn again from the last frame.
    fn dash_row(&mut self, content: RowContent, cx: &mut Context<Self>) -> Entity<DashRow> {
        if let Some(view) = self.dash_rows.get(&content.id) {
            if view.read(cx).content != content {
                view.update(cx, |r, cx| {
                    r.content = content;
                    cx.notify();
                });
            }
            return view.clone();
        }
        let id = content.id;
        let workspace = cx.weak_entity();
        let core = self.core.clone();
        let view = cx.new(|_| DashRow {
            workspace,
            core,
            content,
        });
        self.dash_rows.insert(id, view.clone());
        view
    }

    /// The clickable frame of a dashboard row (selection, dimming, menus).
    pub(super) fn row_shell(
        row: &DashboardRow,
        selected: &[RepoId],
        cx: &mut Context<Self>,
    ) -> gpui_kit::Stateful<gpui_kit::Div> {
        let id = row.id;
        row_frame(id, selected.contains(&id), row.stale, row.hidden, cx)
            .on_click(cx.listener(move |this, e: &ClickEvent, window, cx| {
                this.row_clicked(id, e, window, cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    this.open_row_menu(id, e, cx);
                }),
            )
    }

    fn row_clicked(
        &mut self,
        id: RepoId,
        e: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let command = row_click(id, e);
        let plain = command == Command::Select(Some(id));
        self.dispatch(command, cx);
        if plain {
            self.toggle_quick_edit(id, window, cx);
        }
    }

    fn open_row_menu(&mut self, id: RepoId, e: &MouseDownEvent, cx: &mut Context<Self>) {
        self.open_menu(Menu::Row(id), e.position, cx);
    }

    /// The category filter: one dropdown button whatever the number of
    /// categories, its menu a checklist (several can be selected).
    #[allow(clippy::too_many_lines)] // declarative element tree
    fn render_category_filter(
        &mut self,
        ui: &UiState,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let keys = self.core.category_filter_keys();
        if keys.is_empty() {
            return None;
        }
        let label_of = |key: &str| {
            if key.is_empty() {
                "Uncategorized".to_owned()
            } else {
                key.to_owned()
            }
        };
        let active: Vec<&String> = keys
            .iter()
            .filter(|k| ui.category_filters.contains(k))
            .collect();
        let summary = match active.as_slice() {
            [] => "Category: all".to_owned(),
            [one] => format!("Category: {}", label_of(one)),
            [first, rest @ ..] => format!("Category: {} +{}", label_of(first), rest.len()),
        };
        let button = chip(
            "category-filter",
            format!("{summary} ▾"),
            !active.is_empty(),
            cx,
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, e: &MouseDownEvent, _, cx| {
                this.toggle_menu(Menu::CategoryFilter, e, cx);
            }),
        );
        let menu = self.menu_position(&Menu::CategoryFilter).map(|position| {
            let hover = color(cx, T::BgHover);
            let items = keys.iter().map(|key| {
                let checked = ui.category_filters.contains(key);
                let k = key.clone();
                let id = SharedString::from(format!("category-filter-{key}"));
                // Stays open: several categories can be picked.
                check_menu_item(id, label_of(key), checked, cx).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.dispatch(Command::ToggleCategoryFilter(k.clone()), cx);
                    },
                ))
            });
            let clear = (!ui.category_filters.is_empty()).then(|| {
                let selected = ui.category_filters.clone();
                div()
                    .id("category-filter-clear")
                    .mt_1()
                    .pt_1()
                    .px_3()
                    .py_1()
                    .border_t_1()
                    .border_color(color(cx, T::BorderSubtle))
                    .text_color(color(cx, T::FgMuted))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        for key in &selected {
                            this.dispatch(Command::ToggleCategoryFilter(key.clone()), cx);
                        }
                    }))
                    .child("Show all categories")
            });
            let menu = scroll_menu("category-filter-menu", cx)
                .children(items)
                .children(clear);
            Self::menu_popup(position, menu, cx)
        });
        Some(div().child(button).children(menu).into_any_element())
    }
}

/// Plain click selects (and opens the quick edit pane), Ctrl+click adds to
/// the selection, double click opens.
pub(super) fn row_click(id: RepoId, e: &ClickEvent) -> Command {
    if e.click_count() > 1 {
        Command::OpenRepoTab(id)
    } else if e.modifiers().control || e.modifiers().platform {
        Command::ToggleSelect(id)
    } else {
        Command::Select(Some(id))
    }
}

/// The frame of a dashboard row: selection, dimming and hover.
fn row_frame(
    id: RepoId,
    selected: bool,
    stale: bool,
    hidden: bool,
    cx: &gpui_kit::App,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    list_row(SharedString::from(format!("dash-{id}")), selected, cx)
        .flex()
        .items_center()
        .px_3()
        .py_1()
        .min_h(row_height(cx))
        .border_b_1()
        .border_color(color(cx, T::BorderSubtle))
        .when(stale && !hidden, |d| d.opacity(0.75))
        .when(hidden, |d| d.opacity(0.45))
}

/// Where a row stands among worktrees (spec §10): a worktree row under its
/// repo, or a repo row with linked worktrees to list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Nesting {
    /// A plain row.
    None,
    /// A repo row with `count` linked worktrees, listed under it or not.
    Repo { count: u32, expanded: bool },
    /// A worktree row under its repo; `last` of the group.
    Worktree { last: bool },
}

/// The [`Nesting`] of `row`, followed by `next` in the list.
pub(super) fn nesting(
    row: &DashboardRow,
    next: Option<&DashboardRow>,
    ui: &UiState,
    all: bool,
) -> Nesting {
    if row.parent().is_some() {
        let last = next.is_none_or(|n| n.parent() != row.parent());
        return Nesting::Worktree { last };
    }
    if row.linked_worktrees > 0 && ui.set_view != archipel_model::worktree::SetView::MainOnly {
        return Nesting::Repo {
            count: row.linked_worktrees,
            expanded: all || ui.expanded_worktrees.contains(&row.id),
        };
    }
    Nesting::None
}

/// What a dashboard row shows; its view is drawn again only when this
/// changes.
#[derive(PartialEq)]
#[allow(clippy::struct_excessive_bools)] // what the row view compares
struct RowContent {
    id: RepoId,
    selected: bool,
    stale: bool,
    hidden: bool,
    /// Listed for context only (a worktree of it matches): dimmed.
    context: bool,
    nesting: Nesting,
    cells: Vec<CellContent>,
}

impl RowContent {
    fn new(
        ext: &Extensions,
        row: &DashboardRow,
        now: Timestamp,
        selected: &[RepoId],
        widths: &[f32],
    ) -> Self {
        Self {
            id: row.id,
            selected: selected.contains(&row.id),
            stale: row.stale,
            hidden: row.hidden,
            context: row.context_only,
            nesting: Nesting::None,
            cells: cell_contents(ext, row, now, 0, widths),
        }
    }
}

/// A dashboard row as its own view. A hover change redraws the view it
/// happens in and the views around it: with the rows drawn by the
/// workspace, hovering one redrew every row; as views, the other rows are
/// reused from the last frame.
pub(super) struct DashRow {
    workspace: WeakEntity<Workspace>,
    core: Arc<Core>,
    content: RowContent,
}

impl Render for DashRow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = &self.content;
        let id = c.id;
        let (on_click, on_menu) = (self.workspace.clone(), self.workspace.clone());
        let toggle = self.workspace.clone();
        let nesting = c.nesting;
        row_frame(id, c.selected, c.stale, c.hidden || c.context, cx)
            .size_full()
            .on_click(move |e, window, cx| {
                let _ = on_click.update(cx, |this, cx| this.row_clicked(id, e, window, cx));
            })
            .on_mouse_down(MouseButton::Right, move |e, _, cx| {
                let _ = on_menu.update(cx, |this, cx| this.open_row_menu(id, e, cx));
            })
            .children(c.cells.iter().map(|cell| {
                let element = cell_element(cell, id, &self.core, cx);
                if cell.column != 0 {
                    return element;
                }
                let toggle = toggle.clone();
                nested_cell(element, cell.width, nesting, id, cx, move |cx| {
                    let _ = toggle.update(cx, |this, cx| {
                        this.dispatch(Command::ToggleWorktrees(id), cx);
                    });
                })
            }))
    }
}

/// The Repo cell of a row with its place among worktrees: the tree
/// connector of a worktree row, the Worktree Count of a repo row (a click
/// lists or unlists its worktrees: `on_toggle`). `width` is the Repo
/// column's relative width.
pub(super) fn nested_cell(
    cell: AnyElement,
    width: f32,
    nesting: Nesting,
    id: RepoId,
    cx: &gpui_kit::App,
    on_toggle: impl Fn(&mut gpui_kit::App) + 'static,
) -> AnyElement {
    let subtle = color(cx, T::FgSubtle);
    match nesting {
        Nesting::None => cell,
        Nesting::Worktree { last } => div()
            .flex_grow(width)
            .flex_basis(px(0.0))
            .min_w_0()
            .flex()
            .items_start()
            .child(
                div()
                    .flex_none()
                    .pl_1()
                    .pr_1()
                    .font_family(crate::theme::mono_font(cx))
                    .text_color(subtle)
                    .child(if last { "└─" } else { "├─" }),
            )
            .child(cell)
            .into_any_element(),
        Nesting::Repo { count, expanded } => {
            let hover = color(cx, T::BgHover);
            div()
                .flex_grow(width)
                .flex_basis(px(0.0))
                .min_w_0()
                .flex()
                .items_start()
                .gap_1()
                .child(cell)
                .child(
                    div()
                        .id(SharedString::from(format!("wt-count-{id}")))
                        .flex_none()
                        .mr_2()
                        .px_1()
                        .rounded(radius(cx))
                        .text_xs()
                        .text_color(color(cx, T::FgMuted))
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover))
                        .tooltip(move |_, cx| {
                            TextTooltip::view(
                                &[format!(
                                    "{count} linked worktree(s): click to {} them",
                                    if expanded { "hide" } else { "list" }
                                )],
                                cx,
                            )
                        })
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            on_toggle(cx);
                        })
                        .child(format!(
                            "{} {count} {}",
                            archipel_app::dashboard::WORKTREE_GLYPH,
                            if expanded { "▾" } else { "▸" }
                        )),
                )
                .into_any_element()
        }
    }
}

/// Height of a dashboard row with one or two lines of text: a cached view
/// is laid out at a given size instead of being measured. A line is the
/// font size times φ, GPUI's default line height.
fn row_box_height(two_lines: bool, window: &Window, cx: &gpui_kit::App) -> Pixels {
    let line = |size: f32| (size * 1.618_034).round();
    let rem = f32::from(window.rem_size());
    let mut content = line(f32::from(text_size(cx)));
    if two_lines {
        content += line(0.75 * rem);
    }
    // `py_1` above and below, and the bottom border.
    row_height(cx).max(px(0.5 * rem + content + 1.0))
}

/// A dashboard cell: its column, what it shows and its tooltip.
#[derive(PartialEq)]
struct CellContent {
    column: usize,
    /// Relative width of its column.
    width: f32,
    cell: Cell,
    tooltip: Option<Vec<String>>,
    /// Pill after the text (the Sync column's conflict forecast).
    badge: Option<CellBadge>,
    /// The failing CI run of the "CI" cell: its tooltip shows the logs of
    /// the failed jobs and offers to rerun them.
    failing_ci: Option<CiRun>,
}

/// The dashboard cells of a row, from column `from` on, the columns
/// `widths` wide.
pub(super) fn row_cells(
    ext: &Extensions,
    core: &Arc<Core>,
    row: &DashboardRow,
    now: Timestamp,
    from: usize,
    widths: &[f32],
    cx: &gpui_kit::App,
) -> Vec<AnyElement> {
    cell_contents(ext, row, now, from, widths)
        .iter()
        .map(|cell| cell_element(cell, row.id, core, cx))
        .collect()
}

fn cell_contents(
    ext: &Extensions,
    row: &DashboardRow,
    now: Timestamp,
    from: usize,
    widths: &[f32],
) -> Vec<CellContent> {
    ext.columns
        .columns()
        .iter()
        .enumerate()
        .skip(from)
        .map(|(i, col)| {
            let mut cell = col.cell(row, now);
            if i == 0 && row.hidden {
                cell.detail = Some(
                    cell.detail
                        .map_or_else(|| "hidden".to_owned(), |d| format!("hidden · {d}")),
                );
            }
            let failing_ci = (col.id() == "ci")
                .then(|| row.ci.run())
                .flatten()
                .filter(|run| run.failed_jobs().next().is_some())
                .cloned();
            CellContent {
                column: i,
                width: widths.get(i).copied().unwrap_or_else(|| default_width(i)),
                cell,
                tooltip: col.tooltip(row),
                badge: col.badge(row),
                failing_ci,
            }
        })
        .collect()
}

fn cell_element(
    content: &CellContent,
    repo: RepoId,
    core: &Arc<Core>,
    cx: &gpui_kit::App,
) -> AnyElement {
    let i = content.column;
    let cell = &content.cell;
    div()
        .id(i)
        .flex_grow(content.width)
        .flex_basis(px(0.0))
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(
            div()
                .flex()
                .items_center()
                .gap_1()
                .min_w_0()
                .child(
                    div()
                        .truncate()
                        .text_color(tone(cx, cell.tone))
                        .child(cell.text.clone()),
                )
                .children(content.badge.as_ref().map(|b| pill(b, cx))),
        )
        .when(i == 0, |d| {
            d.children(cell.detail.clone().map(|t| {
                div()
                    .truncate()
                    .text_xs()
                    .text_color(color(cx, T::FgSubtle))
                    .child(t)
            }))
        })
        .when_some(content.tooltip.clone(), |d, lines| {
            match content.failing_ci.clone() {
                Some(run) => {
                    let core = core.clone();
                    d.hoverable_tooltip(move |_, cx| {
                        CiTooltip::view(core.clone(), repo, &lines, Some(&run), cx)
                    })
                }
                None => d.tooltip(move |_, cx| TextTooltip::view(&lines, cx)),
            }
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-4
    }

    #[test]
    fn dragging_a_border_moves_room_between_its_two_columns() {
        // 4 weights over 400 px: 100 px per weight.
        let mut widths = vec![1.0, 1.0, 1.0, 1.0];
        drag_border(&mut widths, 1, 250.0, 400.0);
        assert!(close(widths[0], 1.0));
        assert!(close(widths[1], 1.5));
        assert!(close(widths[2], 0.5));
        assert!(close(widths[3], 1.0));
    }

    #[test]
    fn a_dragged_column_keeps_its_minimum_width() {
        let mut widths = vec![1.0, 1.0, 1.0, 1.0];
        drag_border(&mut widths, 1, 0.0, 400.0);
        assert!(close(widths[1], MIN_COLUMN / 100.0));
        drag_border(&mut widths, 1, 400.0, 400.0);
        assert!(close(widths[2], MIN_COLUMN / 100.0));
        assert!(close(widths.iter().sum(), 4.0));
    }

    #[test]
    fn the_last_column_has_no_border_to_drag() {
        let mut widths = vec![1.0, 1.0];
        drag_border(&mut widths, 1, 50.0, 200.0);
        assert_eq!(widths, [1.0, 1.0]);
    }

    #[test]
    fn a_reset_gives_the_room_back_to_the_next_column() {
        let mut widths = DEFAULT_WIDTHS.to_vec();
        drag_border(&mut widths, 0, 400.0, 930.0);
        assert!(!close(widths[0], DEFAULT_WIDTHS[0]));
        reset_border(&mut widths, 0);
        for (w, d) in widths.iter().zip(DEFAULT_WIDTHS) {
            assert!(close(*w, d));
        }
    }
}
