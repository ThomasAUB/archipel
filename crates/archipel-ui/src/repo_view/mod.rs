//! A repository tab (spec §5): refs, the virtualized commit graph and a
//! details pane following the selection: a commit's or stash's files, or,
//! for the uncommitted-changes row, the staging lists and the commit box.
//! A file clicked there opens its diff in place of the graph.
//!
//! Every Git call runs on a background thread; the graph rows come from the
//! on-disk topology cache and commit metadata from its bounded LRU.
//!
//! The view is split by concern: [`loading`] (background reads and the
//! selection), [`graph_paint`] (the graph list), [`refs_panel`],
//! [`details`], [`navigation`] (keys and the open diff), [`operations`]
//! (Git writes), [`menu`] (right-click menus), [`search`] (find in the
//! graph) and [`dialogs`].

mod details;
mod dialogs;
mod file_history;
mod files;
mod graph_paint;
mod loading;
mod menu;
mod navigation;
mod operations;
mod rebase;
mod refs_panel;
mod reword;
mod search;
mod squash;
mod worktrees;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::sync::{Arc, Mutex, PoisonError};

use archipel_app::App as Core;
use archipel_app::forge::{BranchCi, ForgeLimit, ForgeStatus, ci_cell, ci_tooltip};
use archipel_graph::HistoryView;
use archipel_model::changes::FileChange;
use archipel_model::forge::PullRequestStatus;
use archipel_model::history::CommitMeta;
use archipel_model::ports::{DiffSide, RangeStart};
use archipel_model::refs::StashEntry;
use archipel_model::submodule::SubmoduleInfo;
use archipel_model::{Oid, RepoPath};
use archipel_ops::OpClass;
use archipel_theme::ColorToken as T;
use gpui_kit::assets::IconName;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, ClipboardItem, Context, DragMoveEvent, Entity, EventEmitter, FocusHandle,
    KeyDownEvent, Pixels, Point, SharedString, Subscription, UniformListScrollHandle, Window, div,
    px,
};

use crate::ci_tooltip::CiTooltip;
use crate::diff_view::DiffDoc;
use crate::latest::Latest;
use crate::staging::{self, Staging, StagingEvent};
use crate::theme::{color, radius, staging_surface, tone};
use crate::widgets::{
    Pane, PaneDrag, TextTooltip, button, condense_status, icon_text_button, reflow_status,
    resize_pane, splitter, unmodified,
};
use crate::working_copy::{self, WorkingCopy, WorktreeDiff};

use dialogs::{Confirm, NameForm};
use loading::RefsState;
use menu::MenuTarget;
use refs_panel::RefList;

/// Lanes shown before the graph column stops growing (wide graphs clip).
const MAX_LANES_SHOWN: u32 = 24;

/// A diff open in the centre pane, in place of the graph.
enum OpenDiff {
    /// The selected commit's or stash's diff: one file (index into the
    /// details diff), or all of them (`None`).
    Commit(Option<usize>, Arc<DiffDoc>),
    /// A working-copy file on one side, its hunks staged or unstaged from
    /// the diff.
    Worktree(WorktreeDiff),
    /// A file of the file browser, read-only.
    File(files::OpenFile),
}

/// The commits whose changes the diff of a multi-selection holds
/// (`DiffReader::range_commits`), marked in the graph.
struct CompareCommits {
    /// The diff they are for: its start, its newest commit.
    pair: (RangeStart, Oid),
    /// Commits the diff applies.
    applied: HashSet<Oid>,
    /// Commits the diff takes back (on the oldest's line, not the newest's).
    undone: HashSet<Oid>,
}

/// What a double-click in a commit's diff left to edit the working-copy
/// file: restored once the editor closes (saved or cancelled).
struct DiffReturn {
    selected: Option<Selected>,
    multi: BTreeMap<u32, Oid>,
    stash_selected: Option<Oid>,
    details: Option<(Oid, Arc<DiffDoc>)>,
    compare: Option<(RangeStart, Oid, Arc<DiffDoc>)>,
    message: Option<(Oid, SharedString)>,
    /// The file browser's mode and open file, while **Files** is on.
    browser: Option<(file_history::FileMode, Option<String>)>,
    open_diff: OpenDiff,
}

/// A stash drawn in the graph, in a row of its own just above the commit
/// it was made on.
/// The selected commit. Its row is known only for the graph it was found
/// in: a reload clears it until the commit is found again, so nothing acts
/// on the commit that took its old row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Selected {
    oid: Oid,
    row: Option<u32>,
}

impl Selected {
    fn at(row: u32, oid: Oid) -> Self {
        Self {
            oid,
            row: Some(row),
        }
    }

    /// Whether it is the commit shown at graph row `row`.
    fn is_row(self, row: u32) -> bool {
        self.row == Some(row)
    }

    /// Its row and commit, once placed in the current graph.
    fn placed(self) -> Option<(u32, Oid)> {
        self.row.map(|r| (r, self.oid))
    }
}

/// The loads of a [`RepoView`] that can run several times at once.
#[derive(Debug, Default)]
struct Loads {
    graph: Latest,
    refs: Latest,
    changes: Latest,
    submodules: Latest,
    /// Finding the selected commit again in a reloaded graph.
    placing: Latest,
}

struct PlacedStash {
    entry: StashEntry,
    /// Graph row of `entry.base`.
    row: u32,
    /// Lane of the stash nodes: see [`graph_paint::stash_lane`].
    lane: u32,
}

/// Where the uncommitted-changes row joins the graph: the HEAD commit,
/// reached by a lane of its own drawn down from the top of the graph.
struct HeadLink {
    /// Graph row of the HEAD commit.
    row: u32,
    /// Column of its node.
    column: u32,
    /// Columns holding a node or a lane above the HEAD commit, lanes
    /// entering its row included: the uncommitted lane must avoid them.
    taken: HashSet<u32>,
}

/// What one item of the graph list shows.
#[derive(Clone, Copy)]
enum Item {
    /// The uncommitted-changes row.
    Wip,
    /// A stash: index in `RepoView::stashes`.
    Stash(usize),
    /// A commit: graph row.
    Commit(u32),
}

type SharedView = Arc<Mutex<HistoryView>>;

fn lock(v: &SharedView) -> std::sync::MutexGuard<'_, HistoryView> {
    v.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The repository tab.
pub struct RepoView {
    core: Arc<Core>,
    path: RepoPath,
    name: String,
    graph: Option<SharedView>,
    row_count: u32,
    lanes: u32,
    graph_error: Option<String>,
    meta: HashMap<u32, Arc<CommitMeta>>,
    pending: Option<Range<u32>>,
    selected: Option<Selected>,
    /// Commits selected together (Ctrl+click, Shift+click), by graph row,
    /// `selected` among them; empty when only `selected` is.
    multi: BTreeMap<u32, Oid>,
    /// `multi` was selected with Shift+click (a range), not Ctrl+click.
    multi_span: bool,
    /// The uncommitted-changes row at the top of the graph is selected.
    wip_selected: bool,
    /// The HEAD commit the uncommitted-changes row is linked to, once found.
    head_link: Option<HeadLink>,
    /// Stashes placed in the graph, by row then stash index (newest first
    /// among the stashes of one commit).
    stashes: Vec<PlacedStash>,
    /// Commit id of the selected stash.
    stash_selected: Option<Oid>,
    /// The message of the selected stash once a file is being popped out of
    /// it: the stash replacing it is selected in turn.
    stash_popped_from: Option<String>,
    /// Diff of the selected commit or stash, listed in the details pane.
    details: Option<(Oid, Arc<DiffDoc>)>,
    /// Diff of a multi-selection: oldest, newest, and the changes of the
    /// commits from the oldest to the newest, both included.
    compare: Option<(RangeStart, Oid, Arc<DiffDoc>)>,
    /// The commits `compare` covers.
    compare_commits: Option<Arc<CompareCommits>>,
    /// Full message of the selected commit, shown above its files.
    message: Option<(Oid, SharedString)>,
    changes: Vec<FileChange>,
    /// Runs of the loads that can overlap (an operation's reload and a
    /// file watcher event): only the latest one's result lands.
    loads: Loads,
    /// Diff shown in place of the graph.
    open_diff: Option<OpenDiff>,
    /// The commit's diff to go back to when the editor a double-click in
    /// it opened closes.
    diff_return: Option<DiffReturn>,
    /// The file browser, while **Files** is on.
    browser: Option<files::FileBrowser>,
    /// The staging panel shown for the uncommitted-changes row.
    staging: staging::Panel,
    /// Name typed in the name form, shown while `name_form` is set.
    name_input: Entity<InputState>,
    name_form: Option<NameForm>,
    _name_sub: Subscription,
    /// The refs panel's search: only the branches, tags, worktrees and
    /// submodules whose name holds it are listed.
    ref_filter: Entity<InputState>,
    _ref_filter_sub: Subscription,
    /// Open right-click menu and where it was opened.
    menu: Option<(MenuTarget, Point<Pixels>)>,
    /// The submenu of the right-click menu shown, by row.
    menu_open_group: Option<usize>,
    /// Whether the mouse is over the open submenu, which is outside the
    /// menu's bounds: a click there must not close the menu.
    menu_sub_hovered: bool,
    /// Whether the commit of the open right-click menu is in the current
    /// branch's history, when known.
    menu_in_head: Option<bool>,
    /// Shown while a destructive menu action waits for confirmation.
    confirm: Option<Confirm>,
    /// The squash dialog, once the range is checked.
    squash: Option<squash::SquashDialog>,
    /// The interactive rebase, shown in place of the graph once its
    /// commits are read.
    rebase: Option<rebase::RebaseDialog>,
    /// The message of the selected commit, while edited in the details pane.
    reword: Option<reword::RewordEdit>,
    /// The find bar above the graph (`Ctrl+F`).
    search: Option<search::GraphSearch>,
    prompt_focus: FocusHandle,
    status: Option<String>,
    /// The SHA of the details pane just copied, by element id, and the
    /// count of copies, so that only the last one's timer hides it.
    sha_copied: (Option<SharedString>, u64),
    /// The status shown whole (**Show all**): the one it was asked for.
    status_whole: Option<String>,
    refs: Arc<RefList>,
    /// Submodules, listed under the tags in the refs panel.
    submodules: Arc<Vec<SubmoduleInfo>>,
    /// Refs state of the last summary seen; `None` until the next summary,
    /// which is then taken as is (the graph was just loaded).
    refs_state: Option<RefsState>,
    /// CI of the current branch and forge status, as in the dashboard row.
    ci: BranchCi,
    forge: ForgeStatus,
    forge_limit: Option<ForgeLimit>,
    /// Whether the branch would conflict with its upstream or its target,
    /// as in the dashboard row.
    forecast: archipel_app::forecast::ConflictForecast,
    /// Open pull requests of the repo: the CI marks of their branches in
    /// the refs panel.
    pull_requests: Arc<Vec<PullRequestStatus>>,
    /// Branches checked out in another worktree of the repo (spec §10).
    worktree_branches: worktrees::Elsewhere,
    /// Commits other worktrees are on, marked in the graph.
    worktree_heads: worktrees::WorktreeHeads,
    /// Shown instead of checking out a branch checked out elsewhere.
    worktree_prompt: Option<worktrees::WorktreePrompt>,
    scroll: UniformListScrollHandle,
    /// The refs pane's list, kept across renders as the graph's is.
    refs_scroll: UniformListScrollHandle,
    focus: FocusHandle,
}

impl RepoView {
    /// Creates the tab and starts loading the graph and the working copy.
    pub fn new(
        core: Arc<Core>,
        path: RepoPath,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let row = core.row(path.id());
        let summary = row.as_ref().and_then(|r| r.summary().cloned());
        let (ci, forge, forge_limit, forecast) = row
            .map(|r| (r.ci, r.forge, r.forge_limit, r.forecast))
            .unwrap_or_default();
        let staging = staging::Panel::new(summary, window, cx);
        let name_input = cx.new(|cx| InputState::new(window, cx).placeholder("Name"));
        let name_sub = cx.subscribe_in(
            &name_input,
            window,
            |v: &mut Self, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    v.submit_name(window, cx);
                }
            },
        );
        let (ref_filter, ref_filter_sub) = Self::new_ref_filter(window, cx);
        let mut view = Self {
            core,
            path,
            name,
            graph: None,
            row_count: 0,
            lanes: 1,
            graph_error: None,
            meta: HashMap::new(),
            pending: None,
            selected: None,
            multi: BTreeMap::new(),
            multi_span: false,
            wip_selected: false,
            head_link: None,
            stashes: Vec::new(),
            stash_selected: None,
            stash_popped_from: None,
            details: None,
            compare: None,
            message: None,
            changes: Vec::new(),
            loads: Loads::default(),
            open_diff: None,
            diff_return: None,
            compare_commits: None,
            browser: None,
            staging,
            name_input,
            name_form: None,
            _name_sub: name_sub,
            ref_filter,
            _ref_filter_sub: ref_filter_sub,
            menu: None,
            menu_open_group: None,
            menu_sub_hovered: false,
            menu_in_head: None,
            confirm: None,
            squash: None,
            rebase: None,
            reword: None,
            search: None,
            prompt_focus: cx.focus_handle(),
            status: None,
            sha_copied: (None, 0),
            status_whole: None,
            refs: Arc::default(),
            submodules: Arc::default(),
            refs_state: None,
            ci,
            forge,
            forge_limit,
            forecast,
            pull_requests: Arc::default(),
            worktree_branches: worktrees::Elsewhere::new(),
            worktree_heads: worktrees::WorktreeHeads::new(),
            worktree_prompt: None,
            scroll: UniformListScrollHandle::new(),
            refs_scroll: UniformListScrollHandle::new(),
            focus: cx.focus_handle(),
        };
        view.load_graph(cx);
        view.load_refs(cx);
        working_copy::load_changes(&mut view, cx);
        view.load_submodules(cx);
        view.load_pull_requests(cx);
        crate::conventional::refresh(&mut view, cx);
        view
    }

    /// Lane of the line from the uncommitted-changes row down to the HEAD
    /// commit: HEAD's own column when nothing is drawn there above it, else
    /// the next free one. `None` while the working copy is clean or HEAD is
    /// not found.
    fn wip_lane(&self) -> Option<u32> {
        if self.changes.is_empty() {
            return None;
        }
        let link = self.head_link.as_ref()?;
        let stashes: Vec<u32> = self
            .placed()
            .iter()
            .take_while(|s| s.row <= link.row)
            .map(|s| s.lane)
            .collect();
        // n taken columns leave a free one among n + 1.
        let n = u32::try_from(link.taken.len() + stashes.len()).unwrap_or(u32::MAX);
        (link.column..=link.column.saturating_add(n))
            .find(|c| !link.taken.contains(c) && !stashes.contains(c))
    }

    /// The uncommitted lane where it crosses graph row `row` (or a stash row
    /// above it): rows down to the HEAD commit's.
    fn wip_lane_at(&self, row: u32) -> Option<u32> {
        self.wip_lane()
            .filter(|_| self.head_link.as_ref().is_some_and(|l| row <= l.row))
    }

    /// Stashes whose row is loaded (all of them once the build is complete).
    fn placed(&self) -> &[PlacedStash] {
        let n = self.stashes.partition_point(|s| s.row < self.row_count);
        &self.stashes[..n]
    }

    /// Index in `stashes` of the stash with commit id `oid`.
    fn stash_at(&self, oid: Oid) -> Option<usize> {
        self.placed().iter().position(|s| s.entry.oid == oid)
    }

    /// Items of the graph list: the uncommitted-changes row, commits and stashes.
    fn item_count(&self) -> u32 {
        self.wip_rows() + self.row_count + u32::try_from(self.placed().len()).unwrap_or(0)
    }

    /// What list item `item` shows. Stash `k` sits right above its base
    /// commit, at position `row + k` once the uncommitted-changes row is
    /// skipped.
    fn item_at(&self, item: u32) -> Item {
        let wip = self.wip_rows();
        if item < wip {
            return Item::Wip;
        }
        let i = item - wip;
        let mut before = 0;
        for (k, s) in self.placed().iter().enumerate() {
            let at = s.row + u32::try_from(k).unwrap_or(u32::MAX);
            match at.cmp(&i) {
                std::cmp::Ordering::Less => before += 1,
                std::cmp::Ordering::Equal => return Item::Stash(k),
                std::cmp::Ordering::Greater => break,
            }
        }
        Item::Commit(i - before)
    }

    /// List item of graph row `row`.
    fn item_of_row(&self, row: u32) -> u32 {
        let stashes = self.placed().iter().take_while(|s| s.row <= row).count();
        self.wip_rows() + row + u32::try_from(stashes).unwrap_or(0)
    }

    /// List item of stash `k`.
    fn item_of_stash(&self, k: usize) -> u32 {
        self.wip_rows() + self.placed()[k].row + u32::try_from(k).unwrap_or(0)
    }

    /// Lanes drawn in the graph column: one more for the stash lane, and up
    /// to the uncommitted lane.
    fn lane_count(&self) -> u32 {
        let stash = self.lanes + u32::from(!self.placed().is_empty());
        let wip = self.wip_lane().map_or(0, |l| l + 1);
        stash.max(wip).min(MAX_LANES_SHOWN)
    }

    /// Rows before the first commit in the graph list: the uncommitted
    /// changes row, shown while the working copy is dirty.
    fn wip_rows(&self) -> u32 {
        u32::from(!self.changes.is_empty())
    }

    /// The top of the details pane: the Files button, beside the file tree
    /// it shows there in place of the details.
    fn render_details_top(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex_none()
            .flex()
            .justify_end()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(color(cx, T::BorderSubtle))
            .child(
                staging::small(icon_text_button(
                    "r-files",
                    IconName::FolderTree,
                    "Files",
                    cx,
                ))
                // On, it stands out (accent border, tinted, accent text):
                // the details pane then lists every file, not the changes.
                .when(self.browser.is_some(), |b| {
                    let accent = color(cx, T::Accent);
                    b.border_color(accent)
                        .bg(accent.opacity(0.18))
                        .text_color(accent)
                })
                .tooltip(|_, cx| TextTooltip::view(&["Browse the repository's files".into()], cx))
                .on_click(cx.listener(|v, _, window, cx| v.toggle_browser(window, cx))),
            )
    }

    /// The repo actions, then the repo name, the CI of the current branch
    /// and the badges, above the panes so they stay put whatever is
    /// selected. The actions lead from the left edge and the name and
    /// badges (of any width, some only sometimes) come after them, so each
    /// button is at the same place in every repo tab.
    fn render_toolbar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let actions = self.render_repo_actions(cx);
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_3()
            .px_3()
            .py_1()
            .border_b_1()
            .border_color(color(cx, T::BorderSubtle))
            .child(actions)
            .child(
                staging::small(icon_text_button("r-release", IconName::Tag, "Release", cx))
                    .tooltip(|_, cx| {
                        TextTooltip::view(
                            &["New release: version, notes, tag, forge release".into()],
                            cx,
                        )
                    })
                    .on_click(cx.listener(|v, _, _, cx| {
                        cx.emit(StagingEvent::NewRelease(v.path.id()));
                    })),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap_3()
                    .children(self.render_worktree_chip(cx))
                    .children(self.render_ci(cx))
                    .children(crate::forecast_badge::forecast_badge(
                        "repo-forecast",
                        &self.forecast,
                        self.staging.summary(),
                        cx,
                    ))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child(self.name.clone()),
                    ),
            )
    }

    /// The CI badge, as the dashboard "CI" cell: jobs on hover, click opens
    /// the run.
    fn render_ci(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let now = archipel_model::Timestamp::now();
        let cell = ci_cell(&self.ci, &self.forge, self.forge_limit, now);
        if cell.text.is_empty() {
            return None;
        }
        let tooltip = ci_tooltip(&self.ci, &self.forge, self.forge_limit, now);
        let url = self.ci.run().and_then(|run| run.url.clone());
        let failing = self
            .ci
            .run()
            .filter(|run| run.failed_jobs().next().is_some())
            .cloned();
        let (core, repo) = (self.core.clone(), self.path.id());
        let hover = color(cx, T::BgHover);
        Some(
            div()
                .id("repo-ci")
                .flex()
                .gap_1()
                .px_1()
                .rounded(radius(cx))
                .text_sm()
                .child(div().text_color(color(cx, T::FgSubtle)).child("CI"))
                .child(div().text_color(tone(cx, cell.tone)).child(cell.text))
                .when_some(url, |d, url| {
                    d.cursor_pointer()
                        .hover(move |s| s.bg(hover))
                        .on_click(move |_, _, cx| cx.open_url(&url))
                })
                .when_some(tooltip, |d, lines| match failing {
                    // The logs of the failed jobs, and a rerun.
                    Some(run) => d.hoverable_tooltip(move |_, cx| {
                        CiTooltip::view(core.clone(), repo, &lines, Some(&run), cx)
                    }),
                    None => d.tooltip(move |_, cx| TextTooltip::view(&lines, cx)),
                })
                .into_any_element(),
        )
    }

    /// Resizes a pane while its splitter is dragged.
    fn on_pane_drag(
        &mut self,
        e: &DragMoveEvent<PaneDrag>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Every row listening for `PaneDrag` sees every splitter's drag,
        // the workspace sidebar's and the quick edit pane's included.
        let pane = e.drag(cx).0;
        if !matches!(pane, Pane::Refs | Pane::Details) {
            return;
        }
        let (x, bounds) = (e.event.position.x, e.bounds);
        self.core
            .update_ui_state(|ui| resize_pane(ui, pane, x, bounds));
        cx.notify();
    }
}

impl EventEmitter<StagingEvent> for RepoView {}

impl Staging for RepoView {
    fn core(&self) -> &Arc<Core> {
        &self.core
    }

    fn repo_path(&self) -> &RepoPath {
        &self.path
    }

    fn changes(&self) -> &[FileChange] {
        &self.changes
    }

    fn panel(&mut self) -> &mut staging::Panel {
        &mut self.staging
    }

    fn run_noted_job(
        &mut self,
        class: OpClass,
        label: String,
        cx: &mut Context<Self>,
        job: staging::NotedJob,
    ) {
        self.run_noted(class, label, cx, job);
    }

    fn report(&mut self, text: String, cx: &mut Context<Self>) {
        self.status = Some(text);
        cx.notify();
    }

    fn open_file(&self) -> Option<(&str, DiffSide)> {
        match &self.open_diff {
            Some(OpenDiff::Worktree(d)) => Some((&d.file, d.side)),
            _ => None,
        }
    }

    fn keys_focus(&self) -> &FocusHandle {
        &self.focus
    }

    fn click_file(
        &mut self,
        file: String,
        side: DiffSide,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.open_file() == Some((&file, side)) {
            self.close_diff(window, cx);
        } else {
            self.focus.focus(window, cx);
            working_copy::open_worktree_file(self, file, side, cx);
        }
    }

    fn edit_from_commit(
        &mut self,
        file: String,
        line: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.edit_working_file(file, line, window, cx);
    }
}

impl WorkingCopy for RepoView {
    fn change_reads(&mut self) -> &mut Latest {
        &mut self.loads.changes
    }

    fn set_changes(&mut self, changes: Vec<FileChange>) {
        self.changes = changes;
        // Nothing left to show in the uncommitted-changes row.
        if self.wip_selected && self.changes.is_empty() {
            self.wip_selected = false;
        }
    }

    fn worktree_diff(&mut self) -> Option<&mut WorktreeDiff> {
        match &mut self.open_diff {
            Some(OpenDiff::Worktree(d)) => Some(d),
            _ => None,
        }
    }

    fn show_worktree_diff(&mut self, diff: Option<WorktreeDiff>) {
        match diff {
            Some(d) => self.open_diff = Some(OpenDiff::Worktree(d)),
            None if matches!(self.open_diff, Some(OpenDiff::Worktree(_))) => self.open_diff = None,
            None => {}
        }
    }

    /// Only while the uncommitted-changes row is selected: the diff belongs
    /// to its file list.
    fn follows_working_copy(&self) -> bool {
        self.wip_selected
    }
}

impl RepoView {
    /// The status line under the view: `status` with git's wrapped lines
    /// joined back across the width, a long one shortened to a few lines
    /// with **Show all** / **Less**, and **Copy** for the whole message. A
    /// click on the text dismisses it.
    fn render_status(&self, status: String, cx: &mut Context<Self>) -> impl IntoElement {
        let text = reflow_status(&status);
        let short = condense_status(&text);
        let shortened = short != text;
        let whole = shortened && self.status_whole.as_deref() == Some(status.as_str());
        let shown = if shortened && !whole { short } else { text };
        let toggle = shortened.then(|| {
            let asked = status.clone();
            staging::small(button(
                "status-whole",
                if whole { "Less" } else { "Show all" },
                cx,
            ))
            .on_click(cx.listener(move |v, _, _, cx| {
                cx.stop_propagation();
                v.status_whole = (!whole).then(|| asked.clone());
                cx.notify();
            }))
        });
        let copy = staging::small(button("status-copy", "Copy", cx)).on_click(cx.listener(
            move |_, _, _, cx| {
                cx.stop_propagation();
                cx.write_to_clipboard(ClipboardItem::new_string(status.clone()));
            },
        ));
        div()
            .flex_none()
            .flex()
            .items_start()
            .gap_2()
            .px_3()
            .py_1()
            .text_xs()
            .text_color(color(cx, T::FgMuted))
            .child(
                div()
                    .id("status")
                    .flex_1()
                    .min_w_0()
                    .max_h(px(if whole { 320.0 } else { 120.0 }))
                    .overflow_y_scroll()
                    .cursor_pointer()
                    .tooltip(|_, cx| TextTooltip::view(&["Click to dismiss".into()], cx))
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.status = None;
                        cx.notify();
                    }))
                    .child(shown),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .gap_1()
                    .children(toggle)
                    .child(copy),
            )
    }
}

impl Render for RepoView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ui = self.core.ui_state().unwrap_or_default();
        let refs = self.render_refs_pane(&ui, cx);
        let centre = if let Some(rebase) = self.render_rebase(cx) {
            rebase
        } else if matches!(self.open_diff, Some(OpenDiff::File(_))) {
            self.render_open_file(window, cx)
        } else if self.open_diff.is_some() {
            self.render_open_diff(window, cx)
        } else {
            self.render_graph(cx)
        };
        let details = self.render_details(cx);
        let body = div()
            .flex_1()
            .flex()
            .overflow_hidden()
            .on_drag_move(cx.listener(Self::on_pane_drag))
            .child(refs)
            .when(!ui.refs_collapsed, |d| d.child(splitter(Pane::Refs, cx)))
            .child(
                div()
                    .id("graph-pane")
                    .flex_1()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .track_focus(&self.focus)
                    .on_key_down(cx.listener(|v, e: &KeyDownEvent, window, cx| {
                        v.on_key(e, window, cx);
                    }))
                    .child(centre),
            )
            .child(splitter(Pane::Details, cx))
            .child(
                div()
                    .w(px(ui.details_width))
                    .flex_none()
                    .bg(staging_surface(cx))
                    .flex()
                    .flex_col()
                    .child(self.render_details_top(cx))
                    .child(details),
            );
        let confirm = self.render_confirm(cx);
        let worktree_prompt = self.render_worktree_prompt(cx);
        let squash = self.render_squash(cx);
        let menu = self.render_menu(cx);
        let name_form = self.render_name_form(cx);
        let ignore = crate::ignore::render(self, cx);
        div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            // Escape closes the right-click menu wherever the focus is,
            // before the focused pane hears the key.
            .capture_key_down(cx.listener(|v, e: &KeyDownEvent, _, cx| {
                if v.menu.is_some()
                    && e.keystroke.key == "escape"
                    && unmodified(e.keystroke.modifiers)
                {
                    v.menu = None;
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .on_key_down(cx.listener(|v, e: &KeyDownEvent, window, cx| {
                v.on_find_key(e, window, cx);
            }))
            .child(self.render_toolbar(cx))
            .children(name_form)
            .child(body)
            .children(self.status.clone().map(|s| self.render_status(s, cx)))
            .children(confirm)
            .children(worktree_prompt)
            .children(squash)
            .children(ignore)
            .children(menu)
    }
}
