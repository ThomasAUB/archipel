//! Background reads of the repository tab: the graph and the stashes and
//! HEAD placed in it, refs, submodules, the working copy, commit metadata,
//! and the diff of what gets selected.

use std::collections::HashSet;
use std::ops::Range;
use std::sync::{Arc, Mutex};

use archipel_app::dashboard::DashboardRow;
use archipel_app::forge::ForgeStatus;
use archipel_graph::GraphError;
use archipel_model::refs::{RefKind, RefTip};
use archipel_model::{CancelToken, HeadState, NoProgress, Oid, RepoSummary, Upstream};
use gpui_kit::Context;
use gpui_kit::prelude::*;

use crate::diff_view::{DiffDoc, Revs};
use crate::staging;
use crate::working_copy;

use super::graph_paint::{lanes_above, stash_lane};
use super::refs_panel::{RefList, RefRow, folder_rows};
use super::{HeadLink, MAX_LANES_SHOWN, PlacedStash, RepoView, Selected, SharedView, lock};

/// Graph rows laid out at a time while looking for the HEAD commit.
const HEAD_SCAN_ROWS: u32 = 512;
/// Metadata entries kept by the view (rows around the visible window).
const META_KEEP: usize = 4000;

/// The parts of a repo summary the graph and refs panel depend on, and the
/// ref tips: when they move, the graph is reloaded; a working-copy edit
/// alone does not. Nor does a fetch that moved no ref: the last fetch time
/// is left out, else every background fetch of an open tab reloaded (and
/// flashed) its graph and refs panel; a fetch that moves refs moves `tips`.
#[derive(PartialEq, Eq)]
pub(super) struct RefsState {
    head: HeadState,
    head_oid: Option<Oid>,
    upstream: Option<Upstream>,
    describe: Option<String>,
    stash_count: u32,
    /// Every branch and tag: one created or deleted elsewhere (terminal,
    /// another tool) moves none of the fields above.
    tips: Option<Vec<RefTip>>,
}

impl RefsState {
    fn of(s: &RepoSummary) -> Self {
        Self {
            head: s.head.clone(),
            head_oid: s.head_oid,
            upstream: s.upstream.clone(),
            describe: s.describe.clone(),
            stash_count: s.stash_count,
            tips: None,
        }
    }
}

impl RepoView {
    /// (Re)opens the commit graph, with the reflog when the UI state says so.
    pub(crate) fn load_graph(&mut self, cx: &mut Context<Self>) {
        let mut graph = self.core.repo_history_view(self.path.id());
        let path = self.path.clone();
        let run = self.loads.graph.begin();
        let task = cx.background_spawn(async move {
            let report = graph
                .open(&path, &NoProgress, &CancelToken::new())
                .map_err(|e| e.to_string())?;
            let lanes = graph.max_width();
            let completion = graph.completion().filter(|c| !c.is_complete());
            Ok::<_, String>((graph, report.rows, lanes, completion))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let mut pending = None;
            let _ = this.update(cx, |v, cx| {
                if !v.loads.graph.is_current(run) {
                    return; // reloaded meanwhile: a newer history is coming
                }
                match result {
                    Ok((graph, rows, lanes, completion)) => {
                        let graph = Arc::new(Mutex::new(graph));
                        pending = completion.map(|c| (c, Arc::clone(&graph)));
                        v.graph = Some(graph);
                        v.graph_error = None;
                        v.row_count = rows;
                        v.lanes = lanes.clamp(1, MAX_LANES_SHOWN);
                        v.meta.clear();
                        // Rows move with the new history.
                        v.multi.clear();
                        v.stashes.clear();
                        v.head_link = None;
                        v.load_stashes(cx);
                        v.load_head_link(cx);
                        v.place_selection(cx);
                        v.refresh_search(cx);
                    }
                    Err(e) => v.graph_error = Some(e),
                }
                cx.notify();
            });
            // The first rows are shown; the rest of the topology is still
            // being built. Wait for it without holding the view's lock.
            let Some((completion, graph)) = pending else {
                return;
            };
            let size = cx
                .background_executor()
                .spawn(async move { completion.wait(&NoProgress) })
                .await;
            let _ = this.update(cx, |v, cx| {
                if !v.graph.as_ref().is_some_and(|g| Arc::ptr_eq(g, &graph)) {
                    return; // reloaded meanwhile
                }
                match size {
                    Ok(size) => {
                        v.row_count = size.rows;
                        v.lanes = size.max_width.clamp(1, MAX_LANES_SHOWN);
                    }
                    Err(e) if e.is_cancelled() => {}
                    Err(e) => v.graph_error = Some(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Reads the stash list and places each stash above the commit it was
    /// made on. Finding those rows needs the whole topology, so this waits
    /// for the build. Stashes made on commits outside the history are left out.
    fn load_stashes(&mut self, cx: &mut Context<Self>) {
        let Some(graph) = self.graph.clone() else {
            return;
        };
        let reader = self.core.repo_actions().ports().stashes.clone();
        let path = self.path.clone();
        let task = {
            let graph = Arc::clone(&graph);
            cx.background_spawn(async move {
                let entries = reader.stashes(&path).map_err(|e| e.to_string())?;
                if entries.is_empty() {
                    return Ok(Vec::new());
                }
                let completion = lock(&graph).completion();
                if let Some(c) = completion {
                    c.wait(&NoProgress).map_err(|e| e.to_string())?;
                }
                let searcher = lock(&graph).searcher().map_err(|e| e.to_string())?;
                let bases: Vec<Oid> = entries.iter().map(|s| s.base).collect();
                let rows = searcher
                    .rows_of(&bases, &CancelToken::new())
                    .map_err(|e| e.to_string())?;
                let view = lock(&graph);
                let mut placed: Vec<PlacedStash> = entries
                    .into_iter()
                    .filter_map(|entry| {
                        let row = *rows.get(&entry.base)?;
                        let base = view.rows(row..row + 1).ok()?.pop()?;
                        Some(PlacedStash {
                            entry,
                            row,
                            lane: stash_lane(&base),
                        })
                    })
                    .collect();
                drop(view);
                placed.sort_by_key(|s| (s.row, s.entry.index));
                Ok::<_, String>(placed)
            })
        };
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |v, cx| {
                if !v.graph.as_ref().is_some_and(|g| Arc::ptr_eq(g, &graph)) {
                    return; // reloaded meanwhile
                }
                match result {
                    Ok(placed) => v.stashes = placed,
                    Err(e) => v.status = Some(e),
                }
                if v.stash_selected.is_some_and(|o| v.stash_at(o).is_none()) {
                    v.stash_selected = None;
                    v.details = None;
                    // A file popped out of it: the stash of the others, now
                    // the newest, took its place.
                    if let Some(message) = v.stash_popped_from.take()
                        && let Some(k) = v
                            .placed()
                            .iter()
                            .position(|s| s.entry.index == 0 && s.entry.message == message)
                    {
                        v.select_stash(k, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Finds the HEAD commit's row and the columns taken above it, for the
    /// lane linking the uncommitted-changes row to it.
    fn load_head_link(&mut self, cx: &mut Context<Self>) {
        let Some(graph) = self.graph.clone() else {
            return;
        };
        let task = {
            let graph = Arc::clone(&graph);
            cx.background_spawn(async move { find_head(&graph) })
        };
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |v, cx| {
                if !v.graph.as_ref().is_some_and(|g| Arc::ptr_eq(g, &graph)) {
                    return; // reloaded meanwhile
                }
                match result {
                    Ok(link) => v.head_link = link,
                    Err(e) if e.is_cancelled() => {}
                    Err(e) => v.status = Some(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Selects the uncommitted-changes row: the details pane shows the
    /// staging lists.
    pub(super) fn select_wip(&mut self, cx: &mut Context<Self>) {
        self.selected = None;
        self.multi.clear();
        self.stash_selected = None;
        self.wip_selected = true;
        self.details = None;
        self.open_diff = None;
        self.sync_browser(cx);
        cx.notify();
    }

    /// Selects the uncommitted-changes row with `file`, a conflicted file,
    /// open: the merge view shows it once the changes are read again.
    pub(crate) fn open_conflict(
        &mut self,
        file: String,
        window: &mut gpui_kit::Window,
        cx: &mut Context<Self>,
    ) {
        self.select_wip(cx);
        self.focus.focus(window, cx);
        // In place of the stopped operation's "failed: git … exit 1".
        self.status = Some(format!(
            "Stopped on conflicts: resolve {file} below, then the other conflicted files"
        ));
        working_copy::load_changes(self, cx);
        working_copy::open_worktree_file(self, file, archipel_model::ports::DiffSide::Unstaged, cx);
    }

    pub(super) fn load_refs(&mut self, cx: &mut Context<Self>) {
        let refs = self.core.repo_actions().ports().refs.clone();
        let path = self.path.clone();
        let (worktrees, _) = self.worktree_entries();
        self.refresh_worktrees(cx);
        let run = self.loads.refs.begin();
        let task = cx.background_spawn(async move {
            let branches = refs.branches(&path)?;
            let mut tags = refs.tags(&path)?;
            // Newest first, by when each tag was made (issue #71).
            tags.sort_by(|a, b| b.time.cmp(&a.time).then_with(|| a.name.cmp(&b.name)));
            let (remote, local): (Vec<_>, Vec<_>) = branches.into_iter().partition(|b| b.is_remote);
            let mut list = RefList {
                locals: local
                    .iter()
                    .map(|b| (b.name.clone(), b.upstream.as_ref().map(|u| u.name.clone())))
                    .collect(),
                ..RefList::default()
            };
            for (title, kind, branches) in [
                ("LOCAL", RefKind::LocalBranch, local),
                ("REMOTE", RefKind::RemoteBranch, remote),
            ] {
                list.rows.push(RefRow::Header(title, branches.len()));
                let tips = branches.into_iter().map(|b| {
                    let tip = RefTip {
                        name: b.name,
                        kind,
                        target: b.target,
                    };
                    (tip, b.is_head)
                });
                list.rows.extend(folder_rows(title, tips.collect()));
                // After LOCAL, the worktrees of the repo (spec §10).
                if kind == RefKind::LocalBranch {
                    list.rows.push(RefRow::Header("WORKTREES", worktrees.len()));
                    list.rows
                        .extend(worktrees.iter().cloned().map(RefRow::Worktree));
                }
            }
            list.rows.push(RefRow::Header("TAGS", tags.len()));
            list.rows.extend(tags.into_iter().map(|t| RefRow::Tip {
                current: false,
                depth: 0,
                label_at: 0,
                tip: RefTip {
                    name: t.name,
                    kind: RefKind::Tag,
                    target: t.target,
                },
            }));
            Ok::<_, archipel_model::GitError>(list)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |v, cx| {
                if !v.loads.refs.is_current(run) {
                    return; // reloaded meanwhile
                }
                match result {
                    Ok(list) => v.refs = Arc::new(list),
                    Err(e) => v.status = Some(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Reloads graph, refs and changes (after an operation).
    pub(super) fn reload(&mut self, cx: &mut Context<Self>) {
        self.refs_state = None;
        self.core.refresh_repo(self.path.id());
        self.load_graph(cx);
        self.load_refs(cx);
        working_copy::load_changes(self, cx);
        self.load_submodules(cx);
    }

    /// The repo was refreshed (file watcher, focus, F5): reloads the
    /// working copy, and the graph and refs when `HEAD` or refs moved.
    pub fn on_summary(&mut self, summary: Option<&RepoSummary>, cx: &mut Context<Self>) {
        if let Some(summary) = summary {
            self.check_refs(summary, cx);
        }
        staging::on_summary(self, summary, cx);
        working_copy::load_changes(self, cx);
        self.refresh_browser(cx);
        // A checkout or an update inside a submodule only shows in the
        // working copy, not in the refs.
        self.load_submodules(cx);
    }

    /// Reads the ref tips, then reloads the graph and refs panel when they or
    /// the refs-related parts of `summary` moved since the last check.
    fn check_refs(&mut self, summary: &RepoSummary, cx: &mut Context<Self>) {
        let refs = self.core.repo_actions().ports().refs.clone();
        let path = self.path.clone();
        let mut state = RefsState::of(summary);
        let task = cx.background_spawn(async move { refs.ref_tips(&path).ok() });
        cx.spawn(async move |this, cx| {
            state.tips = task.await;
            let _ = this.update(cx, |v, cx| {
                if v.refs_state.as_ref().is_some_and(|s| *s != state) {
                    v.load_graph(cx);
                    v.load_refs(cx);
                }
                v.refs_state = Some(state);
            });
        })
        .detach();
    }

    /// The forge status or the conflict forecast of the repo was read again
    /// (or its branch changed).
    pub fn on_forge(&mut self, row: &DashboardRow, cx: &mut Context<Self>) {
        if self.forecast != row.forecast {
            self.forecast = row.forecast.clone();
            cx.notify();
        }
        if self.ci != row.ci || self.forge != row.forge || self.forge_limit != row.forge_limit {
            self.ci = row.ci.clone();
            self.forge = row.forge.clone();
            self.forge_limit = row.forge_limit;
            self.load_pull_requests(cx);
            cx.notify();
        }
    }

    /// Reads the open pull requests, for the CI marks of their branches in
    /// the refs panel; only when the repo is on a forge the user is signed
    /// in to. Errors leave the marks as they were (the dashboard shows them).
    pub(super) fn load_pull_requests(&mut self, cx: &mut Context<Self>) {
        if !matches!(
            self.forge,
            ForgeStatus::NoPullRequest { .. } | ForgeStatus::Open(_)
        ) {
            return;
        }
        let core = self.core.clone();
        let id = self.path.id();
        let handle = self
            .core
            .scheduler()
            .runtime()
            .spawn(async move { core.open_pull_requests(&[id]).await });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(repos)) = handle.await else {
                return;
            };
            let Some(Ok(open)) = repos.into_iter().next().map(|r| r.result) else {
                return;
            };
            let _ = this.update(cx, |v, cx| {
                if *v.pull_requests != open {
                    v.pull_requests = Arc::new(open);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn load_submodules(&mut self, cx: &mut Context<Self>) {
        let reader = self.core.repo_actions().ports().submodules.clone();
        let path = self.path.clone();
        let run = self.loads.submodules.begin();
        let task = cx.background_spawn(async move { reader.submodules(&path) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |v, cx| {
                if !v.loads.submodules.is_current(run) {
                    return; // reloaded meanwhile
                }
                match result {
                    Ok(list) if *v.submodules != list => v.submodules = Arc::new(list),
                    Ok(_) => return,
                    Err(e) => v.status = Some(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn fetch_meta(&mut self, range: Range<u32>, cx: &mut Context<Self>) {
        let Some(graph) = self.graph.clone() else {
            return;
        };
        if self.pending.is_some() {
            return;
        }
        self.pending = Some(range.clone());
        let source = Arc::clone(&graph);
        let task = cx
            .background_spawn(async move { lock(&graph).meta(range.clone()).map(|m| (range, m)) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |v, cx| {
                v.pending = None;
                // Rows of a graph reloaded meanwhile no longer match.
                let current = v.graph.as_ref().is_some_and(|g| Arc::ptr_eq(g, &source));
                if let (true, Ok((range, metas))) = (current, result) {
                    if v.meta.len() > META_KEEP {
                        v.meta.clear();
                    }
                    for (row, m) in range.zip(metas) {
                        v.meta.insert(row, m);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn select_commit(&mut self, row: u32, oid: Oid, cx: &mut Context<Self>) {
        self.selected = Some(Selected::at(row, oid));
        self.multi.clear();
        self.diff_return = None;
        self.reword = None;
        self.wip_selected = false;
        self.stash_selected = None;
        self.open_diff = None;
        self.sync_browser(cx);
        let diffs = self.core.diff_reader();
        let history = self.core.history_reader();
        let path = self.path.clone();
        let task = cx.background_spawn(async move {
            let message = history.commit_message(&path, oid).ok();
            diffs.commit_diff(&path, oid).map(|d| {
                let doc = DiffDoc::new(d).with_revs(Some(Revs::span(oid, oid)));
                (Arc::new(doc), message)
            })
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |v, cx| {
                if v.selected.is_none_or(|s| s.oid != oid) {
                    return; // another row was selected meanwhile
                }
                match result {
                    Ok((d, message)) => {
                        v.details = Some((oid, d));
                        v.message = message.map(|m| (oid, m.into()));
                    }
                    Err(e) => v.status = Some(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Selects stash `k`: its diff against the commit it was made on
    /// and, after it, the untracked files it holds.
    pub(super) fn select_stash(&mut self, k: usize, cx: &mut Context<Self>) {
        let Some(oid) = self.placed().get(k).map(|s| s.entry.oid) else {
            return;
        };
        self.selected = None;
        self.multi.clear();
        self.diff_return = None;
        self.wip_selected = false;
        self.stash_selected = Some(oid);
        self.stash_popped_from = None;
        self.open_diff = None;
        self.sync_browser(cx);
        let diffs = self.core.diff_reader();
        let refs = self.core.repo_actions().ports().refs.clone();
        let path = self.path.clone();
        let task = cx.background_spawn(async move {
            let mut files = diffs.commit_diff(&path, oid)?;
            let compared = Some(Revs::span(oid, oid));
            // Its third parent holds the untracked files, if any.
            let Some(untracked) = refs.resolve(&path, &format!("{}^3", oid.to_hex()))? else {
                return Ok::<_, archipel_model::GitError>(Arc::new(
                    DiffDoc::new(files).with_revs(compared),
                ));
            };
            let tracked = files.len();
            files.extend(diffs.commit_diff(&path, untracked)?);
            let doc = DiffDoc::new(files)
                .with_revs(compared)
                .with_tail(tracked, Revs::span(untracked, untracked));
            Ok(Arc::new(doc))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |v, cx| {
                if v.stash_selected != Some(oid) {
                    return; // another row was selected meanwhile
                }
                match result {
                    Ok(d) => v.details = Some((oid, d)),
                    Err(e) => v.status = Some(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

/// Scans the graph from the top for the HEAD commit, collecting the
/// columns taken above it (see [`HeadLink`]). Waits for the topology
/// build when HEAD is past the streamed rows; `None` when HEAD is not in
/// the history (unborn branch).
fn find_head(graph: &SharedView) -> Result<Option<HeadLink>, GraphError> {
    let mut taken = HashSet::new();
    let mut start = 0;
    loop {
        let rows = lock(graph).rows(start..start + HEAD_SCAN_ROWS)?;
        if rows.is_empty() {
            let completion = lock(graph).completion().filter(|c| !c.is_complete());
            match completion {
                Some(c) => {
                    c.wait(&NoProgress)?;
                    continue;
                }
                None => return Ok(None),
            }
        }
        for row in &rows {
            if row.refs.iter().any(|t| t.kind == RefKind::Head) {
                taken.extend(lanes_above(row).map(|e| e.from));
                return Ok(Some(HeadLink {
                    row: row.row,
                    column: row.column,
                    taken,
                }));
            }
            taken.insert(row.column);
            taken.extend(row.edges.iter().flat_map(|e| [e.from, e.to]));
        }
        start += u32::try_from(rows.len()).unwrap_or(u32::MAX);
    }
}
