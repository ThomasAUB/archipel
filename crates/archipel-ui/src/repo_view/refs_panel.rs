//! The refs panel: branches, tags and submodules, virtualized, and the
//! drag and drop of branches onto each other. Branches are grouped by the
//! folders their names make (`feature/login` in `feature`, a remote's in
//! the remote's folder), each folder collapsing like a section.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use archipel_app::forge::{BranchCiMark, branch_ci_mark};
use archipel_model::refs::{BranchFilter, RefKind, RefTip};
use archipel_model::requests::LocalCounterpart;
use archipel_model::submodule::SubmoduleInfo;
use archipel_model::ui_state::UiState;
use archipel_model::{Oid, RepoId};
use archipel_theme::ColorToken as T;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, ClickEvent, Context, Entity, KeyDownEvent, MouseButton, MouseDownEvent,
    ScrollStrategy, SharedString, Subscription, Window, div, px, uniform_list,
};

use crate::theme::{color, radius, repo_surface, row_height, tone};
use crate::widgets::{SHORT_OID, TextTooltip, scroll_list};

use super::RepoView;
use super::menu::{MenuAction, MenuTarget};
use crate::staging::StagingEvent;

/// One fixed-height row of the refs panel.
pub(super) enum RefRow {
    /// Section title and entry count.
    Header(&'static str, usize),
    /// A branch or tag; `current` when `HEAD` is on it. `depth` folders
    /// hold it, and its name shows from byte `label_at` (past them).
    Tip {
        tip: RefTip,
        current: bool,
        depth: usize,
        label_at: usize,
    },
    /// A folder of branches: `name`, under `depth` folders, holding `count`
    /// branches (`current` among them); `key` names it in the collapsed
    /// sections (`LOCAL/feature`).
    Folder {
        key: String,
        name: String,
        depth: usize,
        count: usize,
        current: bool,
    },
    /// A worktree of the repo (spec §10).
    Worktree(super::worktrees::WorktreeEntry),
}

/// Branches and tags of the refs panel, flattened into rows (a repo may
/// have thousands of tags, so the panel is virtualized too).
#[derive(Default)]
pub(super) struct RefList {
    pub(super) rows: Vec<RefRow>,
    /// Local branches and their upstreams, to check out a remote branch
    /// through its local counterpart when it exists.
    pub(super) locals: HashMap<String, Option<String>>,
}

/// Drag payload of a branch badge or a refs panel branch row.
struct BranchDrag(RefTip);

/// Whether `tip` can be dragged, and dropped on (local or remote branch).
pub(super) fn is_branch(tip: &RefTip) -> bool {
    matches!(tip.kind, RefKind::LocalBranch | RefKind::RemoteBranch)
}

/// The badge following the pointer while a branch is dragged.
struct BranchGhost(SharedString);

impl Render for BranchGhost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_1()
            .rounded(radius(cx))
            .text_xs()
            .whitespace_nowrap()
            .bg(color(cx, T::Accent))
            .text_color(color(cx, T::AccentFg))
            .shadow_md()
            .child(self.0.clone())
    }
}

impl RepoView {
    /// The local branch named `branch`, if any.
    pub(super) fn local(&self, branch: &str) -> Option<LocalCounterpart> {
        self.refs
            .locals
            .get(branch)
            .map(|upstream| LocalCounterpart {
                upstream: upstream.clone(),
            })
    }

    /// The checked-out branch, from the refs panel.
    pub(super) fn current_branch(&self) -> Option<&str> {
        self.refs.rows.iter().find_map(|r| match r {
            RefRow::Tip {
                tip, current: true, ..
            } if tip.kind == RefKind::LocalBranch => Some(tip.name.as_str()),
            _ => None,
        })
    }

    /// The refs panel's search input: typing narrows the rows.
    pub(super) fn new_ref_filter(
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<InputState>, Subscription) {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Search branches…"));
        let sub = cx.subscribe_in(
            &filter,
            window,
            |v: &mut Self, _, event: &InputEvent, _, cx| {
                if let InputEvent::Change = event {
                    v.refs_scroll.scroll_to_item(0, ScrollStrategy::Top);
                    cx.notify();
                }
            },
        );
        (filter, sub)
    }

    /// Esc in the refs panel's search clears it and gives the keyboard
    /// back to the repo view.
    fn ref_filter_key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if e.keystroke.key != "escape" {
            return;
        }
        self.ref_filter
            .update(cx, |f, cx| f.set_value("", window, cx));
        self.focus.focus(window, cx);
        cx.stop_propagation();
        cx.notify();
    }

    /// The refs pane at its width with its collapse button, or the thin
    /// strip expanding it back when collapsed.
    pub(super) fn render_refs_pane(&mut self, ui: &UiState, cx: &mut Context<Self>) -> AnyElement {
        if ui.refs_collapsed {
            return render_refs_strip(cx);
        }
        div()
            .w(px(ui.refs_width))
            .flex_none()
            .bg(repo_surface(cx))
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(self.render_refs_top(cx))
            .child(
                // Held to the pane's height, as the graph's list is, so the
                // list's viewport is the visible part and not its rows.
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .flex()
                    .flex_col()
                    .child(self.render_refs(cx)),
            )
            .into_any_element()
    }

    /// Branches and tags: click jumps to the commit, double click checks
    /// out. Then the submodules (the header always, with its add button):
    /// double click opens one. A click on a section header collapses or
    /// expands it.
    fn render_refs(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let refs = Arc::clone(&self.refs);
        let subs = Arc::clone(&self.submodules);
        let collapsed = self
            .core
            .ui_state()
            .unwrap_or_default()
            .collapsed_ref_sections;
        let search = self.ref_filter.read(cx).value().trim().to_lowercase();
        // While searching, every match shows, collapsed or not.
        let searching = !search.is_empty();
        let is_collapsed = move |title: &str| !searching && collapsed.iter().any(|c| c == title);
        let filter = self.branch_filter();
        let shown = if searching {
            let names: Vec<&str> = subs.iter().map(|s| s.name.as_str()).collect();
            found_rows(&refs.rows, &names, &search)
        } else {
            shown_rows(&refs.rows, subs.len(), &is_collapsed)
        };
        let list = uniform_list(
            "refs",
            shown.len(),
            cx.processor(move |this: &mut Self, range: Range<usize>, _window, cx| {
                range
                    .filter_map(|r| {
                        let i = shown[r];
                        match i.checked_sub(refs.rows.len()) {
                            None => {
                                let row = &refs.rows[i];
                                let folded = match row {
                                    RefRow::Header(t, _) => is_collapsed(t),
                                    RefRow::Folder { key, .. } => is_collapsed(key),
                                    _ => false,
                                };
                                if let RefRow::Worktree(entry) = row {
                                    return Some(super::worktrees::render_worktree_row(
                                        i, entry, cx,
                                    ));
                                }
                                let elsewhere = match row {
                                    RefRow::Tip { tip, .. } if tip.kind == RefKind::LocalBranch => {
                                        this.worktree_branches
                                            .get(&tip.name)
                                            .map(|(_, p)| p.clone())
                                    }
                                    _ => None,
                                };
                                let repo = this.path.id();
                                let ci = match row {
                                    RefRow::Tip { tip, current, .. } if is_branch(tip) => {
                                        branch_ci_mark(
                                            &tip.name,
                                            tip.kind == RefKind::RemoteBranch,
                                            *current,
                                            &this.ci,
                                            &this.pull_requests,
                                        )
                                    }
                                    _ => None,
                                };
                                let shown_as = FilterMark::of_row(&filter, row);
                                Some(render_ref_row(
                                    i, row, folded, ci, elsewhere, shown_as, repo, cx,
                                ))
                            }
                            Some(0) => Some(render_ref_row(
                                i,
                                &RefRow::Header("SUBMODULES", subs.len()),
                                is_collapsed("SUBMODULES"),
                                None,
                                None,
                                None,
                                this.path.id(),
                                cx,
                            )),
                            Some(s) => subs.get(s - 1).map(|sub| render_submodule_row(i, sub, cx)),
                        }
                    })
                    .collect()
            }),
        );
        scroll_list("refs-scroll", list)
            .handle(&self.refs_scroll)
            .into_any_element()
    }

    /// Mutes branch `name`, or makes it the only one (`solo`), in this
    /// repo's graph; again shows it, or every branch. Reloads the graph.
    pub(super) fn toggle_branch_filter(&mut self, name: &str, solo: bool, cx: &mut Context<Self>) {
        let repo = self.path.id();
        self.core.update_ui_state(|ui| {
            ui.update_branch_filter(repo, |f| {
                if solo {
                    f.toggle_solo(name);
                } else {
                    f.toggle_mute(name);
                }
            });
        });
        self.load_graph(cx);
        cx.notify();
    }

    /// The branches muted or solo in this repo's graph.
    pub(super) fn branch_filter(&self) -> BranchFilter {
        self.core
            .ui_state()
            .map(|ui| ui.branch_filter(self.path.id()))
            .unwrap_or_default()
    }

    /// Shows every branch of this repo's graph again.
    pub(super) fn clear_branch_filter(&mut self, cx: &mut Context<Self>) {
        let repo = self.path.id();
        self.core
            .update_ui_state(|ui| ui.update_branch_filter(repo, |f| *f = BranchFilter::default()));
        self.load_graph(cx);
        cx.notify();
    }

    /// Collapses the whole refs pane to a thin strip, or expands it back.
    fn toggle_refs_pane(&mut self, cx: &mut Context<Self>) {
        self.core
            .update_ui_state(|ui| ui.refs_collapsed = !ui.refs_collapsed);
        cx.notify();
    }

    /// Collapses or expands the refs pane section or branch folder `key`
    /// (a section's title, a folder's [`RefRow::Folder`] key).
    fn toggle_ref_section(&mut self, key: &str, cx: &mut Context<Self>) {
        self.core.update_ui_state(|ui| {
            let sections = &mut ui.collapsed_ref_sections;
            if let Some(i) = sections.iter().position(|c| c == key) {
                sections.remove(i);
            } else {
                sections.push(key.to_owned());
            }
        });
        cx.notify();
    }
}

/// Makes `element`, showing branch `tip`, draggable onto other branches
/// and a drop target for them: dropping opens the merge / rebase menu.
pub(super) fn branch_drag_and_drop<E: StatefulInteractiveElement>(
    element: E,
    tip: &RefTip,
    cx: &Context<RepoView>,
) -> E {
    let target = tip.clone();
    let name = SharedString::from(tip.name.clone());
    element
        .on_drag(BranchDrag(tip.clone()), move |_, _, _, cx| {
            cx.new(|_| BranchGhost(name.clone()))
        })
        .drag_over::<BranchDrag>(|s, _, _, cx| {
            s.bg(color(cx, T::Accent))
                .text_color(color(cx, T::AccentFg))
        })
        .on_drop(cx.listener(move |v, d: &BranchDrag, window, cx| {
            cx.stop_propagation();
            if d.0 != target {
                let position = window.mouse_position();
                v.open_menu(
                    MenuTarget::Drop {
                        source: d.0.clone(),
                        target: target.clone(),
                    },
                    position,
                    cx,
                );
            }
        }))
}

impl RepoView {
    /// The top row of the expanded refs pane: the search, then a button
    /// collapsing the pane.
    fn render_refs_top(&mut self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap_1()
            .pl_2()
            .py_1()
            .child(
                div()
                    .id("refs-search")
                    .flex_1()
                    .min_w_0()
                    .on_key_down(cx.listener(|v, e: &KeyDownEvent, window, cx| {
                        v.ref_filter_key(e, window, cx);
                    }))
                    .child(Input::new(&self.ref_filter).small().cleanable(true)),
            )
            .child(render_refs_hide(cx))
            .into_any_element()
    }
}

/// The button collapsing the refs pane.
fn render_refs_hide(cx: &mut Context<RepoView>) -> AnyElement {
    let hover = color(cx, T::BgHover);
    div()
        .flex_none()
        .flex()
        .items_center()
        .px_1()
        .child(
            div()
                .id("refs-hide")
                .px_1p5()
                .rounded(radius(cx))
                .border_1()
                .border_color(color(cx, T::Border))
                .bg(color(cx, T::BgElevated))
                .cursor_pointer()
                .text_sm()
                .line_height(px(14.0))
                .text_color(color(cx, T::FgDefault))
                .hover(move |s| s.bg(hover))
                .child("◂")
                .tooltip(|_, cx| TextTooltip::view(&["Collapse the refs pane".into()], cx))
                .on_click(cx.listener(|v, _, _, cx| v.toggle_refs_pane(cx))),
        )
        .into_any_element()
}

/// The collapsed refs pane: a thin strip, a click expands it.
fn render_refs_strip(cx: &mut Context<RepoView>) -> AnyElement {
    let hover = color(cx, T::BgHover);
    div()
        .id("refs-strip")
        .w(px(22.0))
        .flex_none()
        .flex()
        .flex_col()
        .items_center()
        .bg(repo_surface(cx))
        .border_r_1()
        .border_color(color(cx, T::BorderSubtle))
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .text_sm()
        .text_color(color(cx, T::FgDefault))
        .child(div().h(row_height(cx)).flex().items_center().child("▸"))
        .tooltip(|_, cx| TextTooltip::view(&["Show branches, tags and submodules".into()], cx))
        .on_click(cx.listener(|v, _, _, cx| v.toggle_refs_pane(cx)))
        .into_any_element()
}

/// Left padding of a branch or folder row under `depth` folders.
/// Indices of the shown rows of `rows`, collapsed sections and folders
/// left out, then the submodules header and its `subs` rows.
fn shown_rows(rows: &[RefRow], subs: usize, is_collapsed: &dyn Fn(&str) -> bool) -> Vec<usize> {
    let mut shown = Vec::with_capacity(rows.len());
    let mut open = true;
    // The depth of the collapsed folder whose rows are being skipped.
    let mut folded_at: Option<usize> = None;
    for (i, row) in rows.iter().enumerate() {
        let depth = match row {
            RefRow::Header(title, _) => {
                open = !is_collapsed(title);
                folded_at = None;
                shown.push(i);
                continue;
            }
            RefRow::Tip { depth, .. } | RefRow::Folder { depth, .. } => *depth,
            RefRow::Worktree(_) => 0,
        };
        if folded_at.is_some_and(|d| depth > d) {
            continue;
        }
        folded_at = match row {
            RefRow::Folder { key, depth, .. } if is_collapsed(key) => Some(*depth),
            _ => None,
        };
        if open {
            shown.push(i);
        }
    }
    let base = rows.len();
    shown.push(base);
    if !is_collapsed("SUBMODULES") {
        shown.extend(base + 1..=base + subs);
    }
    shown
}

/// Indices of the rows of `rows` whose name holds `search` (lowercase),
/// each with the section header and the folders above it, then, when some
/// of the submodules `subs` match, the submodules header and those
/// (indices past `rows`, as in [`shown_rows`]).
fn found_rows(rows: &[RefRow], subs: &[&str], search: &str) -> Vec<usize> {
    let holds = |name: &str| name.to_lowercase().contains(search);
    let mut found = Vec::new();
    // The header and the open folders above the current row, each with
    // whether it is already listed.
    let mut header: Option<(usize, bool)> = None;
    let mut folders: Vec<(usize, bool)> = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        let hit = match row {
            RefRow::Header(..) => {
                header = Some((i, false));
                folders.clear();
                continue;
            }
            RefRow::Folder { depth, .. } => {
                folders.truncate(*depth);
                folders.push((i, false));
                continue;
            }
            RefRow::Tip { tip, depth, .. } => {
                folders.truncate(*depth);
                holds(&tip.name)
            }
            RefRow::Worktree(entry) => holds(&entry.label) || holds(&entry.path.to_string_lossy()),
        };
        if !hit {
            continue;
        }
        for (at, listed) in header.iter_mut().chain(folders.iter_mut()) {
            if !*listed {
                found.push(*at);
                *listed = true;
            }
        }
        found.push(i);
    }
    let base = rows.len();
    let subs: Vec<usize> = (0..subs.len()).filter(|&s| holds(subs[s])).collect();
    if !subs.is_empty() {
        found.push(base);
        found.extend(subs.into_iter().map(|s| base + 1 + s));
    }
    found
}

fn indent(depth: usize) -> gpui_kit::Pixels {
    #[allow(clippy::cast_precision_loss)] // a few folders deep
    let depth = depth as f32;
    px(16.0 + 12.0 * depth)
}

/// The rows of the branches `tips` (each with whether it is checked out)
/// in section `section`, grouped by the folders their names make, sorted
/// by name: a folder row, then what it holds, a level deeper.
pub(super) fn folder_rows(section: &str, mut tips: Vec<(RefTip, bool)>) -> Vec<RefRow> {
    // By folder, then name: `feature/x` stays with `feature/` ahead of
    // `feature-y`.
    tips.sort_by(|a, b| a.0.name.split('/').cmp(b.0.name.split('/')));
    let mut rows = Vec::with_capacity(tips.len());
    // The open folders: name and row index.
    let mut open: Vec<(String, usize)> = Vec::new();
    for (tip, current) in tips {
        let parts: Vec<&str> = tip.name.split('/').collect();
        let folders = &parts[..parts.len() - 1];
        let kept = open
            .iter()
            .zip(folders)
            .take_while(|((name, _), f)| name == *f)
            .count();
        open.truncate(kept);
        for folder in &folders[kept..] {
            let mut key = section.to_owned();
            for (name, _) in &open {
                key.push('/');
                key.push_str(name);
            }
            key.push('/');
            key.push_str(folder);
            open.push(((*folder).to_owned(), rows.len()));
            rows.push(RefRow::Folder {
                key,
                name: (*folder).to_owned(),
                depth: open.len() - 1,
                count: 0,
                current: false,
            });
        }
        for &(_, at) in &open {
            if let RefRow::Folder {
                count, current: c, ..
            } = &mut rows[at]
            {
                *count += 1;
                *c |= current;
            }
        }
        let label_at = tip.name.len() - parts[parts.len() - 1].len();
        rows.push(RefRow::Tip {
            tip,
            current,
            depth: open.len(),
            label_at,
        });
    }
    rows
}

/// A branch folder's row (`base`, the row's frame): its name, how many
/// branches it holds, a dot when the checked-out one is in it; a click
/// collapses or expands it.
fn render_folder_row(
    i: usize,
    base: gpui_kit::Div,
    row: &RefRow,
    collapsed: bool,
    shown_as: Option<FilterMark>,
    cx: &mut Context<RepoView>,
) -> AnyElement {
    let RefRow::Folder {
        key,
        name,
        depth,
        count,
        current,
    } = row
    else {
        return base.into_any_element();
    };
    let hover = color(cx, T::BgHover);
    let group = SharedString::from(format!("ref-row-{i}"));
    let toggles = shown_as
        .zip(folder_name(key))
        .map(|(mark, folder)| render_filter_toggles(i, &folder, mark, group.clone(), cx));
    let hidden = shown_as.is_some_and(|m| m.hidden);
    let key = key.clone();
    base.id(SharedString::from(format!("ref-{i}")))
        .group(group)
        .pl(indent(*depth))
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .text_color(color(cx, if hidden { T::FgDisabled } else { T::FgMuted }))
        .on_click(cx.listener(move |v, _, _, cx| v.toggle_ref_section(&key, cx)))
        .child(
            div()
                .w(px(12.0))
                .flex_none()
                .text_xs()
                .child(if collapsed { "▸" } else { "▾" }),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(format!("{name}/")),
        )
        .child(
            div()
                .flex_none()
                .ml_1()
                .text_xs()
                .text_color(color(cx, T::FgSubtle))
                .child(count.to_string()),
        )
        // The checked-out branch is in there, folded or not.
        .when(*current, |d| {
            d.child(
                div()
                    .flex_none()
                    .ml_1()
                    .text_xs()
                    .text_color(color(cx, T::AccentText))
                    .child("●"),
            )
        })
        .children(toggles)
        .into_any_element()
}

/// The branch-filter name of folder row `key` (`LOCAL/feature`,
/// `REMOTE/origin`): the folder's path in the branches' names, ending
/// with `/` (`feature/`, `origin/`).
fn folder_name(key: &str) -> Option<String> {
    let (_, path) = key.split_once('/')?;
    Some(format!("{path}/"))
}

/// How a branch or folder row shows the branch filter: its Mute and Solo
/// toggles, and whether the graph leaves the branch (all the folder's
/// branches) out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // independent marks
pub(super) struct FilterMark {
    muted: bool,
    solo: bool,
    /// Left out of the graph (muted, or another branch is solo).
    hidden: bool,
    /// The checked-out branch: `HEAD` shows it, so it cannot be muted.
    current: bool,
}

impl FilterMark {
    /// The mark of `row`, a branch or a branch folder.
    fn of_row(filter: &BranchFilter, row: &RefRow) -> Option<Self> {
        match row {
            RefRow::Tip { tip, current, .. } if is_branch(tip) => {
                Some(Self::of(filter, &tip.name, *current))
            }
            RefRow::Folder { key, .. } => {
                let folder = folder_name(key)?;
                Some(Self {
                    muted: filter.is_muted(&folder),
                    solo: filter.is_solo(&folder),
                    hidden: filter.hides_folder(&folder),
                    // The checked-out branch in it still shows (HEAD).
                    current: false,
                })
            }
            _ => None,
        }
    }

    fn of(filter: &BranchFilter, name: &str, current: bool) -> Self {
        Self {
            muted: filter.is_muted(name),
            solo: filter.is_solo(name),
            // HEAD shows the checked-out branch, unless another is solo.
            hidden: !filter.shows(name) && (filter.solo.is_some() || !current),
            current,
        }
    }
}

/// The Mute and Solo toggles of branch `name` (row `i`): shown on hover,
/// or while on.
fn render_filter_toggles(
    i: usize,
    name: &str,
    mark: FilterMark,
    group: SharedString,
    cx: &mut Context<RepoView>,
) -> AnyElement {
    let toggle = |id: &str,
                  letter: &'static str,
                  on: bool,
                  token: T,
                  tip: String,
                  solo: bool,
                  cx: &mut Context<RepoView>| {
        let tint = color(cx, token);
        let name = name.to_owned();
        div()
            .id(SharedString::from(format!("ref-{id}-{i}")))
            .w(px(16.0))
            .h(px(16.0))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(px(3.0))
            .text_xs()
            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
            .cursor_pointer()
            .when(on, |d| d.bg(tint).text_color(color(cx, T::AccentFg)))
            .when(!on, |d| {
                d.text_color(color(cx, T::FgSubtle))
                    .hover(move |s| s.text_color(tint))
            })
            .tooltip(move |_, cx| crate::widgets::TextTooltip::view(std::slice::from_ref(&tip), cx))
            .on_click(cx.listener(move |v, _, _, cx| {
                cx.stop_propagation();
                v.toggle_branch_filter(&name, solo, cx);
            }))
            .child(letter)
    };
    let on = mark.muted || mark.solo;
    div()
        .flex()
        .flex_none()
        .gap(px(2.0))
        .ml_1()
        .when(!on, |d| {
            d.opacity(0.0).group_hover(group, |s| s.opacity(1.0))
        })
        .when(!mark.current || mark.muted, |d| {
            d.child(toggle(
                "mute",
                "M",
                mark.muted,
                T::StatusWarning,
                if mark.muted {
                    format!("Show {name} in the graph again")
                } else {
                    format!("Mute {name}: leave it out of the graph")
                },
                false,
                cx,
            ))
        })
        .child(toggle(
            "solo",
            "S",
            mark.solo,
            T::Accent,
            if mark.solo {
                "Show every branch again".to_owned()
            } else {
                format!("Solo {name}: show only it in the graph")
            },
            true,
            cx,
        ))
        .into_any_element()
}

/// One row of the refs panel; `collapsed` for a header whose section is
/// collapsed, or a folder that is.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)] // a row and its marks
fn render_ref_row(
    i: usize,
    row: &RefRow,
    collapsed: bool,
    ci: Option<BranchCiMark>,
    elsewhere: Option<std::path::PathBuf>,
    shown_as: Option<FilterMark>,
    repo: archipel_model::RepoId,
    cx: &mut Context<RepoView>,
) -> AnyElement {
    let base = div()
        .h(row_height(cx))
        .flex()
        .items_center()
        .px_2()
        .whitespace_nowrap()
        .overflow_hidden();
    match row {
        RefRow::Header(title, count) => {
            let hover = color(cx, T::BgHover);
            let title = *title;
            base.id(SharedString::from(format!("ref-{i}")))
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .text_xs()
                .text_color(color(cx, T::FgSubtle))
                .on_click(cx.listener(move |v, _, _, cx| v.toggle_ref_section(title, cx)))
                .when(title == "REMOTE", |d| {
                    d.on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |v, e: &MouseDownEvent, _, cx| {
                            v.open_menu(MenuTarget::Remotes, e.position, cx);
                        }),
                    )
                })
                .child(
                    div()
                        .w(px(12.0))
                        .flex_none()
                        .child(if collapsed { "▸" } else { "▾" }),
                )
                .child(format!("{title} ({count})"))
                .when(title == "WORKTREES", |d| {
                    d.child(super::worktrees::new_worktree_button(repo, cx))
                })
                .when(title == "SUBMODULES", |d| {
                    d.child(add_submodule_button(repo, cx))
                })
                .into_any_element()
        }
        RefRow::Worktree(entry) => super::worktrees::render_worktree_row(i, entry, cx),
        RefRow::Folder { .. } => render_folder_row(i, base, row, collapsed, shown_as, cx),
        RefRow::Tip {
            tip,
            current,
            depth,
            label_at,
        } => {
            let hover = color(cx, T::BgHover);
            let name = tip.name.get(*label_at..).unwrap_or(&tip.name).to_owned();
            let tip = tip.clone();
            let menu_tip = tip.clone();
            let drag_tip = tip.clone();
            let group = SharedString::from(format!("ref-row-{i}"));
            let toggles =
                shown_as.map(|mark| render_filter_toggles(i, &tip.name, mark, group.clone(), cx));
            let hidden = shown_as.is_some_and(|m| m.hidden);
            base.id(SharedString::from(format!("ref-{i}")))
                .group(group)
                .pl(indent(*depth))
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .when(*current, |d| {
                    d.text_color(color(cx, T::AccentText))
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                })
                .on_click(cx.listener(move |v, e: &ClickEvent, window, cx| {
                    if e.click_count() > 1 {
                        v.checkout_ref(&tip, window, cx);
                    } else {
                        v.focus.focus(window, cx);
                        v.jump_to(tip.target, cx);
                    }
                }))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |v, e: &MouseDownEvent, _, cx| {
                        v.open_menu(MenuTarget::Ref(menu_tip.clone()), e.position, cx);
                    }),
                )
                .when(is_branch(&drag_tip), |d| {
                    branch_drag_and_drop(d, &drag_tip, cx)
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .when(hidden, |d| d.text_color(color(cx, T::FgDisabled)))
                        .child(if *current {
                            format!("● {name}")
                        } else {
                            name
                        }),
                )
                .when_some(ci, |d, ci| d.child(render_ci_mark(i, ci, cx)))
                .when_some(elsewhere, |d, path| d.child(worktree_mark(i, &path, cx)))
                .children(toggles)
                .into_any_element()
        }
    }
}

/// The mark after a branch checked out in another worktree (spec §10),
/// at `path`.
fn worktree_mark(i: usize, path: &std::path::Path, cx: &mut Context<RepoView>) -> AnyElement {
    let where_ = format!("Checked out in the worktree at {}", path.display());
    div()
        .id(SharedString::from(format!("ref-wt-{i}")))
        .flex_none()
        .ml_1()
        .text_xs()
        .text_color(color(cx, T::FgSubtle))
        .tooltip(move |_, cx| TextTooltip::view(std::slice::from_ref(&where_), cx))
        .child(archipel_app::dashboard::WORKTREE_GLYPH)
        .into_any_element()
}

/// The CI mark after a branch name: its run or pull request on hover,
/// opened on click.
fn render_ci_mark(i: usize, ci: BranchCiMark, cx: &mut Context<RepoView>) -> AnyElement {
    let lines = ci.tooltip;
    div()
        .id(SharedString::from(format!("ref-ci-{i}")))
        .flex_none()
        .ml_1()
        .text_xs()
        .text_color(tone(cx, ci.tone))
        .child(ci.mark)
        .tooltip(move |_, cx| TextTooltip::view(&lines, cx))
        .when_some(ci.url, |d, url| {
            d.cursor_pointer().on_click(move |_, _, cx| {
                cx.stop_propagation();
                cx.open_url(&url);
            })
        })
        .into_any_element()
}

/// The `+` of the SUBMODULES header: asks for a submodule to add.
fn add_submodule_button(repo: RepoId, cx: &mut Context<RepoView>) -> AnyElement {
    let hover = color(cx, T::BgHover);
    div()
        .id("submodules-add")
        .ml_auto()
        .px_1()
        .rounded(radius(cx))
        .text_color(color(cx, T::FgMuted))
        .hover(move |s| s.bg(hover))
        .cursor_pointer()
        .tooltip(|_, cx| TextTooltip::view(&["Add submodule…".into()], cx))
        .on_click(cx.listener(move |_, _, _, cx| {
            cx.stop_propagation();
            cx.emit(StagingEvent::AddSubmodule(repo));
        }))
        .child("+")
        .into_any_element()
}

/// One submodule of the refs panel: dimmed when not initialized, in the
/// warning color when checked out at another commit than the pinned one.
fn render_submodule_row(i: usize, sub: &SubmoduleInfo, cx: &mut Context<RepoView>) -> AnyElement {
    let hover = color(cx, T::BgHover);
    let (fg, state) = if !sub.initialized {
        (T::FgSubtle, "Not initialized")
    } else if sub.is_out_of_sync() {
        (
            T::StatusWarning,
            "Checked out at another commit than the pinned one",
        )
    } else {
        (T::FgDefault, "At the pinned commit")
    };
    let short = |oid: Option<Oid>| oid.map_or_else(|| "—".to_owned(), |o| o.short(SHORT_OID));
    let tooltip = vec![
        sub.name.clone(),
        state.to_owned(),
        format!("Pinned: {}", short(sub.pinned)),
        format!("Checked out: {}", short(sub.checked_out)),
    ];
    let path = sub.path.clone();
    let initialized = sub.initialized;
    let menu_sub = sub.clone();
    div()
        .id(SharedString::from(format!("ref-{i}")))
        .h(row_height(cx))
        .flex()
        .items_center()
        .px_2()
        .pl_4()
        .whitespace_nowrap()
        .overflow_hidden()
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .text_color(color(cx, fg))
        .tooltip(move |_, cx| TextTooltip::view(&tooltip, cx))
        .on_click(cx.listener(move |v, e: &ClickEvent, window, cx| {
            if e.click_count() > 1 && initialized {
                v.choose(MenuAction::OpenSubmodule(path.clone()), window, cx);
            }
        }))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |v, e: &MouseDownEvent, _, cx| {
                v.open_menu(MenuTarget::Submodule(menu_sub.clone()), e.position, cx);
            }),
        )
        .child(div().truncate().child(sub.name.clone()))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rows of `names` in section `LOCAL` (`current` checked out), as
    /// text: a folder as `key/ (count)`, a branch as its label, indented
    /// two spaces a level.
    fn shown(names: &[&str], current: &str) -> Vec<String> {
        let tips = names
            .iter()
            .map(|n| {
                let tip = RefTip {
                    name: (*n).into(),
                    kind: RefKind::LocalBranch,
                    target: Oid::from_hex(&"0".repeat(40)).unwrap(),
                };
                (tip, *n == current)
            })
            .collect();
        folder_rows("LOCAL", tips)
            .iter()
            .map(|row| match row {
                RefRow::Folder {
                    key,
                    depth,
                    count,
                    current,
                    ..
                } => format!(
                    "{}{key}/ ({count}){}",
                    "  ".repeat(*depth),
                    if *current { " ●" } else { "" }
                ),
                RefRow::Tip {
                    tip,
                    depth,
                    label_at,
                    ..
                } => format!("{}{}", "  ".repeat(*depth), &tip.name[*label_at..]),
                _ => String::new(),
            })
            .collect()
    }

    /// LOCAL and REMOTE sections of `local` and `remote` branches.
    fn sections(local: &[&str], remote: &[&str]) -> Vec<RefRow> {
        let tips = |names: &[&str], kind: RefKind| -> Vec<(RefTip, bool)> {
            names
                .iter()
                .map(|n| {
                    let tip = RefTip {
                        name: (*n).into(),
                        kind,
                        target: Oid::from_hex(&"0".repeat(40)).unwrap(),
                    };
                    (tip, false)
                })
                .collect()
        };
        let mut rows = vec![RefRow::Header("LOCAL", local.len())];
        rows.extend(folder_rows("LOCAL", tips(local, RefKind::LocalBranch)));
        rows.push(RefRow::Header("REMOTE", remote.len()));
        rows.extend(folder_rows("REMOTE", tips(remote, RefKind::RemoteBranch)));
        rows
    }

    /// The rows found for `search` as text: a header by its title, a
    /// folder as `name/`, a branch by its full name, a submodule as `sub:`.
    fn found(rows: &[RefRow], subs: &[&str], search: &str) -> Vec<String> {
        found_rows(rows, subs, search)
            .into_iter()
            .map(|i| match rows.get(i) {
                Some(RefRow::Header(t, _)) => (*t).to_owned(),
                Some(RefRow::Folder { name, .. }) => format!("{name}/"),
                Some(RefRow::Tip { tip, .. }) => tip.name.clone(),
                Some(RefRow::Worktree(_)) => "worktree".to_owned(),
                None if i == rows.len() => "SUBMODULES".to_owned(),
                None => format!("sub:{}", subs[i - rows.len() - 1]),
            })
            .collect()
    }

    #[test]
    fn the_search_lists_matches_with_their_header_and_folders() {
        let rows = sections(
            &["develop", "feat/cpp20", "feature/the_bump"],
            &[
                "origin/ALV-805",
                "origin/bugfix/sign_test",
                "origin/feature/bump",
            ],
        );
        let subs = ["libs/bumper", "glm"];
        assert_eq!(
            found(&rows, &subs, "bump"),
            [
                "LOCAL",
                "feature/",
                "feature/the_bump",
                "REMOTE",
                "origin/",
                "feature/",
                "origin/feature/bump",
                "SUBMODULES",
                "sub:libs/bumper",
            ]
        );
        assert_eq!(
            found(&rows, &subs, "alv"),
            ["REMOTE", "origin/", "origin/ALV-805"]
        );
        assert!(found(&rows, &subs, "nothing").is_empty());
    }

    #[test]
    fn folder_rows_mute_and_solo_the_branches_under_them() {
        assert_eq!(
            folder_name("LOCAL/feature/deep").as_deref(),
            Some("feature/deep/")
        );
        assert_eq!(folder_name("REMOTE/origin").as_deref(), Some("origin/"));
        let mut filter = BranchFilter::default();
        filter.toggle_mute("feature/");
        let folder = |key: &str| RefRow::Folder {
            key: key.to_owned(),
            name: String::new(),
            depth: 0,
            count: 1,
            current: false,
        };
        let mark = FilterMark::of_row(&filter, &folder("LOCAL/feature")).unwrap();
        assert!(mark.muted && mark.hidden);
        let mark = FilterMark::of_row(&filter, &folder("LOCAL/feature/deep")).unwrap();
        assert!(!mark.muted && mark.hidden);
        // The checked-out branch under a muted folder still shows (HEAD).
        assert!(!FilterMark::of(&filter, "feature/x", true).hidden);
        assert!(FilterMark::of(&filter, "feature/y", false).hidden);
    }

    #[test]
    fn branches_group_by_the_folders_of_their_names() {
        assert_eq!(
            shown(
                &[
                    "main",
                    "feature/ui/menu",
                    "fix/crash",
                    "feature/login",
                    "feature-x",
                    "feature/ui/bar"
                ],
                "feature/ui/bar",
            ),
            [
                "LOCAL/feature/ (3) ●",
                "  login",
                "  LOCAL/feature/ui/ (2) ●",
                "    bar",
                "    menu",
                "feature-x",
                "LOCAL/fix/ (1)",
                "  crash",
                "main",
            ]
        );
    }
}
