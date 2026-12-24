//! The staging panel shared by the repo tab and the dashboard's quick edit
//! pane: the repo actions (fetch, pull, push, stash, undo, …), the branch
//! section, unstaged files, staged files (the "ready to commit" half, in
//! the accent color), then the commit box. The pull request button asks
//! the workspace for the forge panel ([`StagingEvent`]). Its state ([`Panel`]) and
//! behavior live here, so both places show and do exactly the same.

use std::sync::Arc;

use archipel_app::forge::{ForgeStatus, pick_remote};
use archipel_app::message::with_emoji;
use archipel_app::{App as Core, Command};
use archipel_model::changes::{ChangeKind, FileChange, FileState};
use archipel_model::ports::{DiffSide, RemoteInfo};
use archipel_model::requests::{
    CheckoutTarget, CommitMode, CommitRequest, FetchRequest, ForceMode, PullMode, PushRequest,
    SequenceAction, StashApplyMode, StashRequest,
};
use archipel_model::{HeadState, Oid, RepoOp, RepoPath, RepoSummary, Upstream};
use archipel_ops::actions::split_remote_ref;
use archipel_ops::{OpClass, OpContext, OpError, RepoActions};
use archipel_theme::ColorToken as T;
use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, ClickEvent, Context, Div, Entity, EventEmitter, FocusHandle, MouseButton,
    MouseDownEvent, Pixels, Point, SharedString, Stateful, Subscription, Window, div, px,
};

use crate::armed::Armed;
use crate::conventional::{self, Conventional};
use crate::diff_view::DiffDoc;
use crate::file_edit::FileEdit;
use crate::file_menu::{self, FileMenu};
use crate::forge_panel::ForgeTab;
use crate::ignore::{self, IgnoreDialog};
use crate::image_view::compare::ImageDiff;
use crate::keys::fixed_label;
use crate::merge_view::MergeEdit;
use crate::theme::{color, row_height};
use crate::widgets::{
    ClickIf as _, Slot as _, TextTooltip, button, check, check_menu_item, context_menu,
    icon_button, icon_text_button, list_row, popup_at, primary_button, section, steady_button,
    steady_icon_button, subject_input,
};
use crate::workspace::RunAction;

/// Height of the branch switcher list before it scrolls.
const BRANCH_LIST_HEIGHT: f32 = 160.0;

/// The armed-discard key of the "Discard all" button (no file is named so).
const ALL_FILES: &str = "\0all";

/// A job on the repo, run by the scheduler; the context reports progress
/// and carries the cancellation token.
pub type Job = Box<dyn FnOnce(&RepoActions, &RepoPath, &OpContext) -> Result<(), OpError> + Send>;

/// A [`Job`] whose success may carry a note for the status line.
pub type NotedJob =
    Box<dyn FnOnce(&RepoActions, &RepoPath, &OpContext) -> Result<Option<String>, OpError> + Send>;

/// `job` as a [`NotedJob`] without note.
pub fn noted(job: Job) -> NotedJob {
    Box::new(move |a, p, op| job(a, p, op).map(|()| None))
}

/// Submits `job` through the core's scheduler (operations drawer, per-repo
/// serialization) and hands its status line to `done` on the view.
pub(crate) fn submit_job<V: 'static>(
    core: &Arc<Core>,
    path: &RepoPath,
    class: OpClass,
    label: String,
    job: NotedJob,
    cx: &mut Context<V>,
    done: impl FnOnce(&mut V, String, &mut Context<V>) + 'static,
) {
    let handle = core.submit_repo_job(path, class, label.clone(), job);
    cx.spawn(async move |this, cx| {
        let status = match handle.wait().await {
            Ok(None) => format!("{label}: done"),
            Ok(Some(note)) => format!("{label}: {note}"),
            Err(e) => format!("{label} failed: {e}"),
        };
        // The view may have been closed meanwhile.
        let _ = this.update(cx, |v, cx| done(v, status, cx));
    })
    .detach();
}

/// The panel's own state, held by each view showing it.
#[allow(clippy::struct_excessive_bools)] // independent toggles of the panel and its diff
pub struct Panel {
    /// The subject line of the commit message; Enter commits, Shift+Enter
    /// goes to the body.
    subject: Entity<InputState>,
    /// The body of the commit message, under the subject (the blank line
    /// between them is added on commit); Ctrl+Enter commits.
    body: Entity<TextareaState>,
    /// Whether the next commit amends.
    amend: bool,
    /// The message of the commit to amend, pre-filled when Amend was
    /// checked: unchecking Amend clears it again if left untouched.
    amend_prefill: Option<String>,
    /// The Discard button clicked once ([`ALL_FILES`] for "Discard all").
    armed: Armed<String>,
    /// The last summary of the repo (head, upstream, stashes, …).
    summary: Option<RepoSummary>,
    /// The new branch name; Enter creates it.
    branch_input: Entity<InputState>,
    /// Local branches other than the current one, while the switcher is
    /// open (`None`: closed).
    branches: Option<Vec<String>>,
    /// The working-copy file being edited in place of its diff.
    pub(crate) edit: Option<FileEdit>,
    /// The conflicted file being merged in place of its diff.
    pub(crate) merge: Option<MergeEdit>,
    /// The image diff shown in place of a binary image's diff.
    pub(crate) image: Option<Entity<ImageDiff>>,
    /// SVG diffs show the images, not the text.
    pub(crate) svg_images: bool,
    /// Diffs show the whole file: the unchanged lines around the hunks.
    pub(crate) full_file: bool,
    /// Diffs show the old side left of the new one (see
    /// [`crate::diff_view`]).
    pub(crate) split: bool,
    /// Diffs wrap long lines at the view's width instead of scrolling
    /// sideways.
    pub(crate) wrap: bool,
    /// The merge view's Ours and Theirs scroll up and down together.
    pub(crate) sync_scroll: bool,
    /// The find bar of the open diff (`Ctrl+F`), while open: its query.
    pub(crate) find: Option<Entity<InputState>>,
    /// The whole-file version of the open diff: the diff it is read for,
    /// and it once read.
    pub(crate) full: Option<(Arc<DiffDoc>, Option<Arc<DiffDoc>>)>,
    /// The dialog adding a file to the `.gitignore`, while open.
    pub(crate) ignore: Option<IgnoreDialog>,
    /// The force push armed by Push on a branch behind its upstream
    /// (diverged, or reset to an older commit): the button turns
    /// red, and a second click before [`ARM_TIME`](crate::armed::ARM_TIME)
    /// force pushes.
    force_push: Armed<ForcePush>,
    /// Push on a branch without upstream in a repo with several remotes:
    /// the remote to push it to, picked in the action row.
    push_choice: Option<PushChoice>,
    /// Right-click on Push: the remotes to push the current branch to,
    /// picked in a menu.
    push_menu: Option<PushMenu>,
    /// The right-click menu of a file, while open.
    pub(crate) file_menu: Option<FileMenu>,
    /// The Conventional Commits helper of the commit box.
    pub(crate) conventional: Conventional,
    _subscriptions: [Subscription; 3],
}

impl Panel {
    pub fn new<V: Staging>(
        summary: Option<RepoSummary>,
        window: &mut Window,
        cx: &mut Context<V>,
    ) -> Self {
        let subject = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(format!("Summary ({} to commit)", fixed_label("enter")))
        });
        let body = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 12)
                .placeholder(format!(
                    "Description, optional ({} to commit)",
                    fixed_label("ctrl-enter")
                ))
        });
        let branch_input = cx.new(|cx| InputState::new(window, cx).placeholder("New branch name"));
        let subscriptions = [
            cx.subscribe_in(
                &subject,
                window,
                |v: &mut V, _, event: &InputEvent, window, cx| match event {
                    InputEvent::PressEnter { shift: true, .. } => {
                        v.panel().body.update(cx, |b, cx| b.focus(window, cx));
                    }
                    InputEvent::PressEnter { .. } => commit(v, false, window, cx),
                    // The characters left, the chips and the lint line follow
                    // the message.
                    InputEvent::Change => cx.notify(),
                    _ => {}
                },
            ),
            cx.subscribe_in(&body, window, |v: &mut V, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) && v.panel().conventional.enabled() {
                    cx.notify();
                }
            }),
            cx.subscribe_in(
                &branch_input,
                window,
                |v: &mut V, _, event: &InputEvent, window, cx| {
                    if let InputEvent::PressEnter { .. } = event {
                        create_branch(v, window, cx);
                    }
                },
            ),
        ];
        Self {
            subject,
            body,
            amend: false,
            amend_prefill: None,
            armed: Armed::default(),
            summary,
            branch_input,
            branches: None,
            edit: None,
            merge: None,
            image: None,
            svg_images: false,
            full_file: false,
            split: false,
            wrap: false,
            sync_scroll: true,
            find: None,
            full: None,
            ignore: None,
            force_push: Armed::default(),
            push_choice: None,
            push_menu: None,
            file_menu: None,
            conventional: Conventional::default(),
            _subscriptions: subscriptions,
        }
    }

    /// The Discard button clicked once, waiting for its second click.
    pub fn armed(&self) -> Option<&str> {
        self.armed.get().map(String::as_str)
    }

    /// The last summary of the repo.
    pub fn summary(&self) -> Option<&RepoSummary> {
        self.summary.as_ref()
    }

    /// The subject line box of the commit message.
    pub(crate) fn subject(&self) -> &Entity<InputState> {
        &self.subject
    }

    /// The commit message typed: the subject, then the body after a blank
    /// line.
    pub(crate) fn message(&self, cx: &App) -> String {
        join_message(&self.subject.read(cx).value(), &self.body.read(cx).value())
    }

    /// Puts `message` in the boxes: its first line in the subject's, the
    /// rest (past the blank line) in the body's.
    fn set_message(&self, message: &str, window: &mut Window, cx: &mut App) {
        let (subject, body) = split_message(message);
        self.subject
            .update(cx, |s, cx| s.set_value(subject, window, cx));
        self.body.update(cx, |b, cx| b.set_value(body, window, cx));
    }
}

/// A commit message of `subject` and `body`: the body after a blank line,
/// none when it is empty.
pub(crate) fn join_message(subject: &str, body: &str) -> String {
    let subject = subject.trim();
    let body = body.trim_end().trim_start_matches(['\n', '\r']);
    if body.trim().is_empty() {
        subject.to_owned()
    } else {
        format!("{subject}\n\n{body}")
    }
}

/// A commit message split into its subject (the first line) and its body
/// (the lines after it, without the blank ones it starts with).
pub(crate) fn split_message(message: &str) -> (String, String) {
    let (subject, rest) = message.split_once('\n').unwrap_or((message, ""));
    (
        subject.trim_end().to_owned(),
        rest.trim_start_matches(['\n', '\r']).trim_end().to_owned(),
    )
}

/// The repo was refreshed: keeps its summary, reloads the open switcher.
/// A pending push choice goes once its branch is no longer checked out or
/// got an upstream.
pub fn on_summary<V: Staging>(v: &mut V, summary: Option<&RepoSummary>, cx: &mut Context<V>) {
    if let Some(s) = summary {
        v.panel().summary = Some(s.clone());
        let panel = v.panel();
        if panel
            .push_choice
            .as_ref()
            .is_some_and(|c| s.upstream.is_some() || s.head.branch() != Some(&c.branch))
        {
            panel.push_choice = None;
        }
        if panel
            .push_menu
            .as_ref()
            .is_some_and(|m| s.head.branch() != Some(&m.choice.branch))
        {
            panel.push_menu = None;
        }
    }
    if v.panel().branches.is_some() {
        load_branches(v, cx);
    }
    conventional::refresh(v, cx);
}

/// A view showing the staging panel.
/// What the panel asks of the workspace.
pub enum StagingEvent {
    /// Open the forge panel on this tab.
    OpenForge(ForgeTab),
    /// Open the tab of this repo or worktree.
    OpenRepo(archipel_model::RepoId),
    /// Open the New Worktree dialog for this repo, prefilled.
    NewWorktree(
        archipel_model::RepoId,
        crate::worktree_dialog::WorktreeStart,
    ),
    /// Open the Remove Worktree confirmation of this worktree.
    RemoveWorktree(archipel_model::RepoId),
    /// Open the New release dialog on this repo.
    NewRelease(archipel_model::RepoId),
    /// Open the Worktree Switcher on the worktrees of this repo's repository.
    SwitchWorktree(archipel_model::RepoId),
    /// Open the Worktree Menu of this worktree at this position.
    WorktreeMenu(archipel_model::RepoId, gpui_kit::Point<gpui_kit::Pixels>),
    /// Ask for a new URL of a remote of this repo: of the remote of this
    /// remote branch (`origin/main`) when given, else as the dashboard does.
    ChangeRemoteUrl(archipel_model::RepoId, Option<String>),
    /// Ask for the URL and path of a submodule to add to this repo.
    AddSubmodule(archipel_model::RepoId),
    /// Open the Publish dialog for this branch of this repo, which has no
    /// remote yet.
    Publish(archipel_model::RepoId, std::path::PathBuf, String),
    /// Stop showing the reflog in the commit graphs (the reflog banner's
    /// Exit).
    ExitReflog,
}

pub trait Staging: Sized + EventEmitter<StagingEvent> + 'static {
    /// The app (undo / redo journal, ports).
    fn core(&self) -> &Arc<Core>;
    /// The repo shown.
    fn repo_path(&self) -> &RepoPath;
    /// The working copy changes.
    fn changes(&self) -> &[FileChange];
    /// The panel's state.
    fn panel(&mut self) -> &mut Panel;
    /// Runs a job of `class` on the repo, then reloads; its note, if
    /// any, replaces "done" on the status line.
    fn run_noted_job(
        &mut self,
        class: OpClass,
        label: String,
        cx: &mut Context<Self>,
        job: NotedJob,
    );
    /// Runs a job of `class` on the repo, then reloads.
    fn run_job_as(&mut self, class: OpClass, label: String, cx: &mut Context<Self>, job: Job) {
        self.run_noted_job(class, label, cx, noted(job));
    }
    /// Runs a local write on the repo, then reloads.
    fn run_job(&mut self, label: String, cx: &mut Context<Self>, job: Job) {
        self.run_job_as(OpClass::Write, label, cx, job);
    }
    /// Reports a refusal (nothing written).
    fn report(&mut self, text: String, cx: &mut Context<Self>);
    /// The file whose diff is open, highlighted.
    fn open_file(&self) -> Option<(&str, DiffSide)>;
    /// The focus whose keys the view hears: a press in its diff moves the
    /// focus there, so Ctrl+C copies the text selected in it.
    fn keys_focus(&self) -> &FocusHandle;
    /// A click on a file: opens its diff, or closes it when open.
    fn click_file(
        &mut self,
        file: String,
        side: DiffSide,
        window: &mut Window,
        cx: &mut Context<Self>,
    );
    /// A double-click on a line of a commit's diff: edits `file` as it is
    /// in the working copy, at `line` (1-based). A view showing no commits
    /// ignores it.
    fn edit_from_commit(
        &mut self,
        _file: String,
        _line: u32,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }
}

/// A file's Discard button: the first click arms it, a second one before
/// [`ARM_TIME`](crate::armed::ARM_TIME) discards.
fn click_discard<V: Staging>(v: &mut V, file: String, cx: &mut Context<V>) {
    let files = vec![file.clone()];
    arm_discard(v, file, cx, move |a, p, _| a.discard(p, &files));
}

/// A Discard button: the first click arms `key`, a second one on the same
/// key before [`ARM_TIME`](crate::armed::ARM_TIME) runs `job`.
pub(crate) fn arm_discard<V: Staging>(
    v: &mut V,
    key: String,
    cx: &mut Context<V>,
    job: impl FnOnce(&RepoActions, &RepoPath, &OpContext) -> Result<(), OpError> + Send + 'static,
) {
    if v.panel().armed.click(key, cx, |v| &mut v.panel().armed) {
        v.run_job("Discard".into(), cx, Box::new(job));
    }
}

/// Commits the staged files (or amends), then pushes when `push`. The
/// message comes back when no commit was created (a hook refused it, it was
/// cancelled).
pub fn commit<V: Staging>(v: &mut V, push: bool, window: &mut Window, cx: &mut Context<V>) {
    let message = v.panel().message(cx);
    if message.is_empty() {
        v.report("Write a commit message first".into(), cx);
        return;
    }
    if message.starts_with('\n') {
        v.report("Write a summary line first".into(), cx);
        return;
    }
    let staged = v.changes().iter().any(FileChange::is_staged);
    if !v.panel().amend && !staged {
        v.report("Stage files first".into(), cx);
        return;
    }
    let typed = message.clone();
    let emoji = v
        .core()
        .project()
        .is_some_and(|(_, def)| def.settings.conventional_emoji);
    let message = if emoji { with_emoji(&message) } else { message };
    let amend = std::mem::take(&mut v.panel().amend);
    v.panel().amend_prefill = None;
    let mode = if amend {
        CommitMode::Amend
    } else {
        CommitMode::New
    };
    v.panel().set_message("", window, cx);
    let (committed, outcome) = tokio::sync::oneshot::channel();
    let (label, class) = if push {
        ("Commit and push", OpClass::Network)
    } else {
        ("Commit", OpClass::Write)
    };
    v.run_job_as(
        class,
        label.into(),
        cx,
        Box::new(move |a, p, op| {
            let request = CommitRequest { message, mode };
            a.commit_watched(p, &request, None, op, op.cancel())?;
            // The view may have been closed meanwhile.
            let _ = committed.send(());
            if push { push_current(a, p, op) } else { Ok(()) }
        }),
    );
    cx.spawn_in(window, async move |this, cx| {
        // Dropped unsent when the commit failed.
        if outcome.await.is_ok() {
            return;
        }
        let _ = this.update_in(cx, |v: &mut V, window, cx| {
            let panel = v.panel();
            // Another message was started meanwhile.
            if !panel.message(cx).is_empty() {
                return;
            }
            panel.amend = amend;
            panel.set_message(&typed, window, cx);
            cx.notify();
        });
    })
    .detach();
}

/// Checks or unchecks Amend. Checking it with an empty message box fills
/// it with the message of `HEAD`, the commit to amend; unchecking it clears
/// that message again unless it was edited.
fn toggle_amend<V: Staging>(v: &mut V, window: &mut Window, cx: &mut Context<V>) {
    let panel = v.panel();
    panel.amend = !panel.amend;
    let current = panel.message(cx);
    if !panel.amend {
        if panel.amend_prefill.take().is_some_and(|m| m == current) {
            panel.set_message("", window, cx);
        }
        cx.notify();
        return;
    }
    cx.notify();
    if !current.trim().is_empty() {
        return; // keeps what the user wrote
    }
    let refs = v.core().repo_actions().ports().refs.clone();
    let history = v.core().history_reader();
    let path = v.repo_path().clone();
    let task = cx.background_spawn(async move {
        let head = refs
            .resolve(&path, "HEAD")
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "there is no commit to amend".to_owned())?;
        history
            .commit_message(&path, head)
            .map_err(|e| e.to_string())
    });
    cx.spawn_in(window, async move |this, cx| {
        let result = task.await;
        let _ = this.update_in(cx, |v: &mut V, window, cx| match result {
            Ok(text) => {
                let panel = v.panel();
                // Amend unchecked, or the user typed, meanwhile.
                if !panel.amend || !panel.message(cx).is_empty() {
                    return;
                }
                panel.set_message(&text, window, cx);
                // As read back from the boxes, to tell whether it is edited.
                panel.amend_prefill = Some(panel.message(cx));
                panel.subject.update(cx, |s, cx| s.focus(window, cx));
                cx.notify();
            }
            Err(e) => v.report(format!("Amend: {e}"), cx),
        });
    })
    .detach();
}

/// Pushes the current branch; a branch without upstream is pushed to the
/// default remote (`origin` first) and tracks it from then on.
pub fn push_current(a: &RepoActions, p: &RepoPath, op: &OpContext) -> Result<(), OpError> {
    let summary = a.ports().status.summary(p)?;
    let request = match (summary.head.branch(), &summary.upstream) {
        (Some(branch), None) => {
            let remotes = a.ports().remotes.remotes(p)?;
            let remote = pick_remote(&remotes, None)
                .ok_or_else(|| OpError::Refused("the repository has no remote".into()))?;
            PushRequest {
                remote: Some(remote.name.clone()),
                refspec: Some(branch.to_owned()),
                set_upstream: true,
                ..PushRequest::default()
            }
        }
        _ => PushRequest::default(),
    };
    a.push(p, &request, op, op.cancel(), None)
}

/// A branch without upstream to push in a repo with several remotes: the
/// remote is asked for, as pushing to `origin` may not be allowed (a fork
/// added as another remote).
#[derive(Clone, Debug, PartialEq, Eq)]
struct PushChoice {
    branch: String,
    /// The remotes offered, `origin` first.
    remotes: Vec<RemoteInfo>,
}

impl PushChoice {
    /// The choice for `branch` among `remotes`; `None` with fewer than two
    /// remotes, where there is nothing to choose.
    fn new(branch: String, remotes: Vec<RemoteInfo>) -> Option<Self> {
        (remotes.len() >= 2).then(|| Self::offered(branch, remotes))
    }

    /// `branch` offered to every remote, `origin` first.
    fn offered(branch: String, mut remotes: Vec<RemoteInfo>) -> Self {
        if let Some(i) = remotes.iter().position(|r| r.name == "origin") {
            let origin = remotes.remove(i);
            remotes.insert(0, origin);
        }
        Self { branch, remotes }
    }

    /// Pushes the branch to `remote` and tracks it from then on.
    fn request(&self, remote: &str) -> PushRequest {
        PushRequest {
            remote: Some(remote.to_owned()),
            refspec: Some(self.branch.clone()),
            set_upstream: true,
            ..PushRequest::default()
        }
    }
}

/// The menu of Push opened by a right-click: the current branch can go to
/// any remote, not only its upstream's (a branch pushed to `origin` by
/// mistake, to push to a fork instead).
#[derive(Clone, Debug, PartialEq, Eq)]
struct PushMenu {
    choice: PushChoice,
    /// The remote of the branch's upstream, ticked: picking it is a plain
    /// Push.
    upstream: Option<String>,
    position: Point<Pixels>,
}

impl PushMenu {
    /// The menu for the branch of `summary` among `remotes`; `None` on a
    /// detached or unborn `HEAD`, or without remote.
    fn new(
        summary: &RepoSummary,
        remotes: Vec<RemoteInfo>,
        position: Point<Pixels>,
    ) -> Option<Self> {
        let branch = match &summary.head {
            HeadState::Branch(b) => b.clone(),
            _ => return None,
        };
        if remotes.is_empty() {
            return None;
        }
        let upstream = summary.upstream.as_ref().map(|u| {
            let names: Vec<&str> = remotes.iter().map(|r| r.name.as_str()).collect();
            split_remote_ref(&u.name, &names).0.to_owned()
        });
        Some(Self {
            choice: PushChoice::offered(branch, remotes),
            upstream,
            position,
        })
    }

    /// Whether pushing to `remote` is the plain push, to the upstream.
    fn is_upstream(&self, remote: &str) -> bool {
        self.upstream.as_deref() == Some(remote)
    }
}

/// A force push waiting for confirmation: the upstream has commits the
/// branch lacks (rebased, amended, reset), so a regular push would be
/// rejected.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ForcePush {
    branch: String,
    remote: String,
    remote_branch: String,
    /// The upstream tip when the dialog opened: the push is refused if the
    /// remote moved since (`--force-with-lease=<branch>:<oid>`), even when
    /// a background fetch updated the tracking ref meanwhile.
    expected: Oid,
    ahead: u32,
    behind: u32,
}

impl ForcePush {
    /// The explanation shown over the armed Force push button.
    fn explanation(&self) -> Vec<String> {
        let commits = |n: u32| {
            if n == 1 {
                "1 commit".to_owned()
            } else {
                format!("{n} commits")
            }
        };
        let upstream = format!("{}/{}", self.remote, self.remote_branch);
        if self.ahead == 0 {
            // Reset to an older commit, or simply not pulled yet: say both,
            // since the force push drops the upstream's commits.
            return vec![
                format!(
                    "{} is {} behind {upstream} with nothing to push: a regular push would be \
                     rejected.",
                    self.branch,
                    commits(self.behind),
                ),
                format!(
                    "Click again to force push: the {} only on {upstream} will be removed. Pull \
                     instead to keep them.",
                    commits(self.behind)
                ),
                format!("The push is refused if {upstream} moved since the last fetch."),
            ];
        }
        vec![
            format!(
                "{} has diverged from {upstream} ({} ahead, {} behind): a regular push would be \
                 rejected.",
                self.branch,
                commits(self.ahead),
                commits(self.behind),
            ),
            format!(
                "Click again to force push: the {} only on {upstream} will be replaced.",
                commits(self.behind)
            ),
            format!("The push is refused if {upstream} moved since the last fetch."),
        ]
    }

    fn request(&self) -> PushRequest {
        PushRequest {
            remote: Some(self.remote.clone()),
            refspec: Some(format!("{}:{}", self.branch, self.remote_branch)),
            force: ForceMode::WithLease(Some(self.expected)),
            ..PushRequest::default()
        }
    }
}

/// The current branch and its upstream when the upstream has commits the
/// branch lacks (diverged, or reset to an older commit): a regular push
/// would be rejected as non fast-forward.
fn needs_force(summary: &RepoSummary) -> Option<(&str, &Upstream)> {
    let upstream = summary.upstream.as_ref()?;
    let rejected = upstream.behind > 0 && !upstream.gone;
    rejected.then_some((summary.head.branch()?, upstream))
}

/// Push: a regular push, on a branch without upstream the choice of the
/// remote when there are several, or on a diverged branch a Force push
/// button waiting for its confirming second click.
fn push<V: Staging>(v: &mut V, window: &mut Window, cx: &mut Context<V>) {
    if let Some(force) = v.panel().force_push.take() {
        force_push(v, &force, cx);
        return;
    }
    if v.panel().push_choice.take().is_some() {
        // Push clicked again while the remotes are offered: closes them.
        cx.notify();
        return;
    }
    let untracked = v
        .panel()
        .summary
        .as_ref()
        .filter(|s| s.upstream.is_none())
        .and_then(|s| s.head.branch())
        .map(str::to_owned);
    if let Some(branch) = untracked {
        ask_push_remote(v, branch, window, cx);
        return;
    }
    let Some((branch, upstream)) = v
        .panel()
        .summary
        .as_ref()
        .and_then(needs_force)
        .map(|(b, u)| (b.to_owned(), u.clone()))
    else {
        v.run_job_as(OpClass::Network, "Push".into(), cx, Box::new(push_current));
        return;
    };
    let ports = v.core().repo_actions().ports();
    let (refs, remotes) = (ports.refs.clone(), ports.remotes.clone());
    let path = v.repo_path().clone();
    let task = cx.background_spawn(async move {
        let names = remotes.remotes(&path).map_err(|e| e.to_string())?;
        let names: Vec<&str> = names.iter().map(|r| r.name.as_str()).collect();
        let (remote, remote_branch) = split_remote_ref(&upstream.name, &names);
        let expected = refs
            .resolve(&path, &format!("refs/remotes/{}", upstream.name))
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("{} not found", upstream.name))?;
        Ok::<_, String>(ForcePush {
            branch,
            remote: remote.to_owned(),
            remote_branch: remote_branch.to_owned(),
            expected,
            ahead: upstream.ahead,
            behind: upstream.behind,
        })
    });
    cx.spawn_in(window, async move |this, cx| {
        let result = task.await;
        let _ = this.update(cx, |v: &mut V, cx| match result {
            Ok(force) => arm_force_push(v, force, cx),
            Err(e) => v.report(format!("Push failed: {e}"), cx),
        });
    })
    .detach();
}

/// Pushes `branch`, which has no upstream: to the only remote, or once
/// picked among several (read off the UI thread). Without remote, the
/// repository is published: the workspace asks where.
fn ask_push_remote<V: Staging>(
    v: &mut V,
    branch: String,
    window: &mut Window,
    cx: &mut Context<V>,
) {
    let remotes = v.core().repo_actions().ports().remotes.clone();
    let path = v.repo_path().clone();
    let task = cx.background_spawn(async move { remotes.remotes(&path) });
    cx.spawn_in(window, async move |this, cx| {
        let result = task.await;
        let _ = this.update(cx, |v: &mut V, cx| match result {
            Ok(remotes) if remotes.is_empty() => publish(v, branch, cx),
            Ok(remotes) => match PushChoice::new(branch, remotes) {
                Some(choice) => {
                    v.panel().push_choice = Some(choice);
                    cx.notify();
                }
                None => {
                    v.run_job_as(OpClass::Network, "Push".into(), cx, Box::new(push_current));
                }
            },
            Err(e) => v.report(format!("Push failed: {e}"), cx),
        });
    })
    .detach();
}

/// Asks the workspace to publish `branch` of a repo without remote; a
/// branch without commit has nothing to push yet.
fn publish<V: Staging>(v: &mut V, branch: String, cx: &mut Context<V>) {
    let unborn = v
        .panel()
        .summary
        .as_ref()
        .is_some_and(|s| matches!(s.head, HeadState::Unborn(_)));
    if unborn {
        v.report(
            format!("Push: {branch} has no commit yet, commit before publishing"),
            cx,
        );
        return;
    }
    let path = v.repo_path().clone();
    cx.emit(StagingEvent::Publish(
        path.id(),
        path.as_path().to_path_buf(),
        branch,
    ));
}

/// Right-click on Push: reads the remotes off the UI thread, then opens
/// the menu of the remotes to push the current branch to. Without remote,
/// the repository is published, as by Push.
fn open_push_menu<V: Staging>(
    v: &mut V,
    position: Point<Pixels>,
    window: &mut Window,
    cx: &mut Context<V>,
) {
    let Some(summary) = v.panel().summary.clone() else {
        return;
    };
    let Some(branch) = summary.head.branch().map(str::to_owned) else {
        v.report("Push: no branch is checked out".to_owned(), cx);
        return;
    };
    let remotes = v.core().repo_actions().ports().remotes.clone();
    let path = v.repo_path().clone();
    let task = cx.background_spawn(async move { remotes.remotes(&path) });
    cx.spawn_in(window, async move |this, cx| {
        let result = task.await;
        let _ = this.update(cx, |v: &mut V, cx| match result {
            Ok(remotes) if remotes.is_empty() => publish(v, branch, cx),
            Ok(remotes) => {
                v.panel().push_menu = PushMenu::new(&summary, remotes, position);
                cx.notify();
            }
            Err(e) => v.report(format!("Push failed: {e}"), cx),
        });
    })
    .detach();
}

/// Pushes the branch of the open push menu to `remote`: a plain Push to
/// its upstream's remote, else pushed there and tracked from then on.
fn push_menu_to<V: Staging>(v: &mut V, remote: &str, window: &mut Window, cx: &mut Context<V>) {
    let Some(menu) = v.panel().push_menu.take() else {
        return;
    };
    if menu.is_upstream(remote) {
        push(v, window, cx);
        return;
    }
    v.panel().push_choice = Some(menu.choice);
    push_to(v, remote, cx);
}

/// The open push menu: the remotes, `origin` first, the upstream's one
/// ticked, each with its URL as tooltip.
fn render_push_menu<V: Staging>(v: &mut V, cx: &mut Context<V>) -> Option<AnyElement> {
    let menu = v.panel().push_menu.clone()?;
    let mut list = context_menu(cx)
        .on_mouse_down_out(cx.listener(|v: &mut V, _, _, cx| {
            v.panel().push_menu = None;
            cx.notify();
        }))
        .child(
            div()
                .px_3()
                .py_1()
                .text_color(color(cx, T::FgMuted))
                .child(format!("Push {} to", menu.choice.branch)),
        );
    for (i, remote) in menu.choice.remotes.iter().enumerate() {
        let name = remote.name.clone();
        let url = [remote.effective_push_url().to_owned()];
        list = list.child(
            check_menu_item(
                ("st-push-menu", i),
                name.clone(),
                menu.is_upstream(&name),
                cx,
            )
            .tooltip(move |_, cx| TextTooltip::view(&url, cx))
            .on_click(cx.listener(move |v: &mut V, _, window, cx| {
                push_menu_to(v, &name, window, cx);
            })),
        );
    }
    Some(popup_at(menu.position, list).into_any_element())
}

/// Pushes the branch of the pending choice to `remote`.
fn push_to<V: Staging>(v: &mut V, remote: &str, cx: &mut Context<V>) {
    let Some(choice) = v.panel().push_choice.take() else {
        return;
    };
    let request = choice.request(remote);
    v.run_job_as(
        OpClass::Network,
        format!("Push {} to {remote}", choice.branch),
        cx,
        Box::new(move |a, p, op| a.push(p, &request, op, op.cancel(), None)),
    );
    cx.notify();
}

/// The remotes offered for the pending push choice, `origin` first, each
/// with its URL as tooltip, then Cancel.
fn render_push_choice<V: Staging>(v: &mut V, cx: &mut Context<V>) -> Option<AnyElement> {
    let choice = v.panel().push_choice.clone()?;
    let mut remotes = div().flex().gap_1();
    for (i, remote) in choice.remotes.iter().enumerate() {
        let name = remote.name.clone();
        let url = [remote.url.clone()];
        remotes = remotes.child(
            small(button(("st-push-to", i), name.clone(), cx))
                .tooltip(move |_, cx| TextTooltip::view(&url, cx))
                .on_click(cx.listener(move |v: &mut V, _, _, cx| push_to(v, &name, cx))),
        );
    }
    let cancel = small(button("st-push-cancel", "Cancel", cx)).on_click(cx.listener(
        |v: &mut V, _, _, cx| {
            v.panel().push_choice = None;
            cx.notify();
        },
    ));
    Some(
        div()
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .border_1()
            .border_color(color(cx, T::Accent))
            .child(format!("Push {} to", choice.branch))
            .child(remotes.child(cancel))
            .into_any_element(),
    )
}

/// Turns Push into a red Force push button until a second click or
/// [`ARM_TIME`](crate::armed::ARM_TIME).
fn arm_force_push<V: Staging>(v: &mut V, force: ForcePush, cx: &mut Context<V>) {
    v.panel()
        .force_push
        .arm(force, cx, |v| &mut v.panel().force_push);
}

/// Runs the armed force push, leased on the upstream tip.
fn force_push<V: Staging>(v: &mut V, force: &ForcePush, cx: &mut Context<V>) {
    let request = force.request();
    v.run_job_as(
        OpClass::Network,
        format!("Force push {}", force.branch),
        cx,
        Box::new(move |a, p, op| a.push(p, &request, op, op.cancel(), None)),
    );
    cx.notify();
}

/// Reads the local branches into the switcher (opening it).
fn load_branches<V: Staging>(v: &mut V, cx: &mut Context<V>) {
    let refs = v.core().repo_actions().ports().refs.clone();
    let path = v.repo_path().clone();
    let task = cx.background_spawn(async move {
        let branches = refs.branches(&path).map_err(|e| e.to_string())?;
        Ok::<_, String>(
            branches
                .into_iter()
                .filter(|b| !b.is_remote && !b.is_head)
                .map(|b| b.name)
                .collect::<Vec<_>>(),
        )
    });
    cx.spawn(async move |this, cx| {
        let result = task.await;
        let _ = this.update(cx, |v, cx| match result {
            Ok(b) => {
                v.panel().branches = Some(b);
                cx.notify();
            }
            Err(e) => v.report(e, cx),
        });
    })
    .detach();
}

fn toggle_switcher<V: Staging>(v: &mut V, cx: &mut Context<V>) {
    if v.panel().branches.take().is_none() {
        load_branches(v, cx);
    }
    cx.notify();
}

/// Creates the branch of the name field on `HEAD` and checks it out.
fn create_branch<V: Staging>(v: &mut V, window: &mut Window, cx: &mut Context<V>) {
    let input = v.panel().branch_input.clone();
    let name = input.read(cx).value().trim().to_owned();
    if name.is_empty() {
        v.report("Write a branch name first".into(), cx);
        return;
    }
    input.update(cx, |b, cx| b.set_value("", window, cx));
    v.run_job(
        format!("Create branch {name}"),
        cx,
        Box::new(move |a, p, _| {
            a.create_branch(p, &name, None, None)?;
            a.checkout(p, &CheckoutTarget::Branch(name), None)
        }),
    );
}

fn switch_to<V: Staging>(v: &mut V, branch: String, cx: &mut Context<V>) {
    v.panel().branches = None;
    v.run_noted_job(
        OpClass::Write,
        format!("Checkout {branch}"),
        cx,
        Box::new(move |a, p, _| {
            a.checkout_autostash(p, &CheckoutTarget::Branch(branch))
                .map(|o| o.note())
        }),
    );
}

/// Undo or redo through the app (it owns the journal), reporting a
/// refusal.
fn history<V: Staging>(v: &mut V, command: Command, cx: &mut Context<V>) {
    let id = v.repo_path().id();
    match v.core().dispatch(command) {
        Ok(()) => v.core().refresh_repo(id),
        Err(e) => v.report(e.to_string(), cx),
    }
}

/// A compact button for the action rows.
pub fn small(b: Stateful<Div>) -> Stateful<Div> {
    b.py_0().text_xs()
}

const PUSH: &str = "Push";
const FORCE_PUSH: &str = "Force push?";
const PUSH_ICON: IconName = IconName::ArrowUpFromLine;

/// Push, or once armed on a branch behind its upstream a red "Force push?" like the
/// armed Discard buttons, explained by its tooltip. As wide either way, so
/// arming it moves nothing.
fn push_button<V: Staging>(v: &mut V, cx: &mut Context<V>) -> Stateful<Div> {
    let label = if let Some(force) = v.panel().force_push.get() {
        let danger = color(cx, T::StatusError);
        let explanation = force.explanation();
        steady_icon_button("st-push", PUSH_ICON, danger, FORCE_PUSH, &[PUSH], cx)
            .text_color(danger)
            .border_color(danger)
            .tooltip(move |_, cx| TextTooltip::view(&explanation, cx))
    } else {
        let muted = color(cx, T::FgMuted);
        steady_icon_button("st-push", PUSH_ICON, muted, PUSH, &[FORCE_PUSH], cx)
    };
    small(label)
        .on_click(cx.listener(|v: &mut V, _, window, cx| push(v, window, cx)))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(|v: &mut V, e: &MouseDownEvent, window, cx| {
                open_push_menu(v, e.position, window, cx);
            }),
        )
}

/// The pull request button: the open one of the branch (to review or
/// merge it), else "Create PR…", disabled when the repo is not on a
/// forge. Always there and as wide, so Stash, Undo and Redo after it stay
/// put from repo to repo.
fn pull_request_button<V: Staging>(v: &V, cx: &mut Context<V>) -> Stateful<Div> {
    const CREATE: &str = "Create PR…";
    let id = v.repo_path().id();
    let forge = v.core().row(id).map(|row| row.forge);
    let (label, tab) = match &forge {
        None | Some(ForgeStatus::NotOnForge) => (CREATE.to_owned(), None),
        Some(ForgeStatus::Open(pr)) => {
            (format!("PR #{}", pr.number), Some(ForgeTab::Open(vec![id])))
        }
        Some(_) => (CREATE.to_owned(), Some(ForgeTab::Create(vec![id]))),
    };
    let icon = match &tab {
        Some(ForgeTab::Open(_)) => IconName::GitPullRequest,
        _ => IconName::GitPullRequestCreate,
    };
    let tooltip = if tab.is_some() {
        "Review the pull request of the branch, or open one"
    } else {
        "No forge known for this repository"
    };
    let muted = color(cx, T::FgMuted);
    small(steady_icon_button(
        "st-pr",
        icon,
        muted,
        label,
        &[CREATE, "PR #00000"],
        cx,
    ))
    .tooltip(move |_, cx| TextTooltip::view(&[tooltip.into()], cx))
    .on_click_if(
        tab.is_some(),
        cx.listener(move |_: &mut V, _, _, cx| {
            if let Some(tab) = &tab {
                cx.emit(StagingEvent::OpenForge(tab.clone()));
            }
        }),
    )
}

/// Fetch, pull, push, pull request, stash, pop, undo, redo, after `lead`
/// (a button of the view's own), then the operation in progress if any:
/// shown whatever is selected, so a stopped rebase can always be aborted.
pub fn render_actions<V: Staging>(
    v: &mut V,
    lead: Option<AnyElement>,
    cx: &mut Context<V>,
) -> AnyElement {
    let id = v.repo_path().id();
    let stashes = v.panel().summary.as_ref().map_or(0, |s| s.stash_count);
    let job = |eid: &'static str,
               icon: IconName,
               label: &'static str,
               class: OpClass,
               cx: &mut Context<V>,
               job: fn(&RepoActions, &RepoPath, &OpContext) -> Result<(), OpError>| {
        small(icon_text_button(eid, icon, label, cx)).on_click(cx.listener(
            move |v: &mut V, _, _, cx| {
                v.run_job_as(class, label.into(), cx, Box::new(job));
            },
        ))
    };
    let (write, network) = (OpClass::Write, OpClass::Network);
    div()
        .flex()
        .flex_wrap()
        .gap_1()
        .children(lead)
        .child(job(
            "st-fetch",
            IconName::CloudDownload,
            "Fetch",
            network,
            cx,
            |a, p, op| {
                let request = FetchRequest {
                    remote: None,
                    prune: true,
                };
                a.fetch(p, &request, op, op.cancel())
            },
        ))
        .child(job(
            "st-pull",
            IconName::ArrowDownToLine,
            "Pull",
            network,
            cx,
            |a, p, op| a.pull(p, PullMode::FastForwardOnly, op, op.cancel(), None),
        ))
        .child(push_button(v, cx))
        .child(pull_request_button(v, cx))
        .child(job(
            "st-stash",
            IconName::Archive,
            "Stash",
            write,
            cx,
            |a, p, _| a.stash_push(p, &StashRequest::default()).map(drop),
        ))
        .child(pop_button(stashes > 0, cx))
        .child(
            small(icon_text_button("st-undo", IconName::Undo2, "Undo", cx)).on_click(
                cx.listener(move |v: &mut V, _, _, cx| history(v, Command::Undo(id), cx)),
            ),
        )
        .child(
            small(icon_text_button("st-redo", IconName::Redo2, "Redo", cx)).on_click(
                cx.listener(move |v: &mut V, _, _, cx| history(v, Command::Redo(id), cx)),
            ),
        )
        // Last, so coming and going they move no button: the operation in
        // progress, then the remotes to push to.
        .children(render_in_progress(v, cx))
        .children(render_push_choice(v, cx))
        .children(render_push_menu(v, cx))
        .into_any_element()
}

/// Pop of the last stash, disabled (not removed) without one.
fn pop_button<V: Staging>(enabled: bool, cx: &mut Context<V>) -> Stateful<Div> {
    small(icon_text_button(
        "st-pop",
        IconName::ArchiveRestore,
        "Pop",
        cx,
    ))
    .on_click_if(
        enabled,
        cx.listener(|v: &mut V, _, _, cx| {
            v.run_job_as(
                OpClass::Write,
                "Pop".into(),
                cx,
                Box::new(|a, p, _| a.stash_apply(p, 0, StashApplyMode::Pop)),
            );
        }),
    )
}

/// The merge / rebase / … in progress, with Continue, Skip (but for a
/// merge) and Abort.
fn render_in_progress<V: Staging>(v: &mut V, cx: &mut Context<V>) -> Option<AnyElement> {
    let op = v.panel().summary.as_ref()?.in_progress?;
    let what = match op {
        RepoOp::Merge => "Merge",
        RepoOp::Rebase => "Rebase",
        RepoOp::CherryPick => "Cherry-pick",
        RepoOp::Revert => "Revert",
        // Not continued from here: a terminal.
        RepoOp::Bisect | RepoOp::ApplyMailbox => return None,
    };
    let sequence = |eid: &'static str, label: &'static str, action, cx: &mut Context<V>| {
        small(button(eid, label, cx)).on_click(cx.listener(move |v: &mut V, _, _, cx| {
            v.run_job(
                format!("{label} {}", what.to_lowercase()),
                cx,
                Box::new(move |a, p, _| a.sequence(p, action)),
            );
        }))
    };
    Some(
        div()
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .border_1()
            .border_color(color(cx, T::StatusConflict))
            .text_color(color(cx, T::StatusConflict))
            .child(format!("{what} in progress"))
            .child(
                div()
                    .flex()
                    .gap_1()
                    .child(sequence(
                        "st-continue",
                        "Continue",
                        SequenceAction::Continue,
                        cx,
                    ))
                    // Kept for a merge, unclickable, so Abort stays put.
                    .child(
                        sequence("st-skip", "Skip", SequenceAction::Skip, cx)
                            .shown_if(op != RepoOp::Merge),
                    )
                    .child(sequence("st-abort", "Abort", SequenceAction::Abort, cx)),
            )
            .into_any_element(),
    )
}

/// The new branch field with Create, and the branch switcher.
fn render_branch<V: Staging>(v: &mut V, cx: &mut Context<V>) -> AnyElement {
    let hover = color(cx, T::BgHover);
    let open = v.panel().branches.is_some();
    let list = v.panel().branches.clone().map(|branches| {
        let rows: Vec<AnyElement> = if branches.is_empty() {
            vec![
                div()
                    .px_2()
                    .text_xs()
                    .text_color(color(cx, T::FgSubtle))
                    .child("No other local branch")
                    .into_any_element(),
            ]
        } else {
            branches
                .into_iter()
                .map(|b| {
                    let name = b.clone();
                    div()
                        .id(SharedString::from(format!("st-br-{b}")))
                        .px_2()
                        .h(row_height(cx))
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover))
                        .on_click(cx.listener(move |v: &mut V, _, _, cx| {
                            switch_to(v, name.clone(), cx);
                        }))
                        .child(div().truncate().child(b))
                        .into_any_element()
                })
                .collect()
        };
        div()
            .id("st-branches")
            .max_h(px(BRANCH_LIST_HEIGHT))
            .overflow_y_scrollbar()
            .border_1()
            .border_color(color(cx, T::BorderSubtle))
            .children(rows)
    });
    let input = v.panel().branch_input.clone();
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .flex()
                .gap_2()
                .items_center()
                .child(div().flex_1().child(Input::new(&input)))
                .child(
                    button("st-branch", "Create", cx)
                        .on_click(cx.listener(|v: &mut V, _, w, cx| create_branch(v, w, cx))),
                )
                .child(
                    button("st-switch", if open { "Switch ▴" } else { "Switch ▾" }, cx)
                        .on_click(cx.listener(|v: &mut V, _, _, cx| toggle_switcher(v, cx))),
                ),
        )
        .children(list)
        .into_any_element()
}

/// The panel: actions, branch, unstaged files, staged files, commit box
/// (the quick edit pane).
pub fn render<V: Staging>(v: &mut V, cx: &mut Context<V>) -> AnyElement {
    let actions = render_actions(v, None, cx);
    render_panel(v, Some(actions), cx)
}

/// The panel without its Repo Actions Bar, which the repo tab shows in its
/// toolbar ([`render_actions`]).
pub fn render_body<V: Staging>(v: &mut V, cx: &mut Context<V>) -> AnyElement {
    render_panel(v, None, cx)
}

/// `actions` (if any), the operation banner, branch, files, commit box.
fn render_panel<V: Staging>(
    v: &mut V,
    actions: Option<AnyElement>,
    cx: &mut Context<V>,
) -> AnyElement {
    let top = div()
        .flex()
        .flex_col()
        .gap_2()
        .p_2()
        .children(actions)
        .child(section("BRANCH", cx))
        .child(render_branch(v, cx));
    div()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(top)
        .child(render_files(v, cx))
        .children(file_menu::render(v, cx))
        .into_any_element()
}

/// Unstaged files, staged files, commit box.
#[allow(clippy::too_many_lines)] // declarative element tree
fn render_files<V: Staging>(v: &mut V, cx: &mut Context<V>) -> AnyElement {
    let mut staged = Vec::new();
    let mut unstaged = Vec::new();
    for c in v.changes() {
        if c.is_staged() {
            staged.push(c.clone());
        }
        if c.is_unstaged() {
            unstaged.push(c.clone());
        }
    }
    let open = v.open_file().map(|(f, s)| (f.to_owned(), s));
    let (amend, armed) = (v.panel().amend, v.panel().armed().map(str::to_owned));
    let staged_rows: Vec<_> = staged
        .iter()
        .map(|c| file_row(c, DiffSide::Staged, open.as_ref(), armed.as_deref(), cx))
        .collect();
    let unstaged_rows: Vec<_> = unstaged
        .iter()
        .map(|c| file_row(c, DiffSide::Unstaged, open.as_ref(), armed.as_deref(), cx))
        .collect();
    let unstaged_paths: Vec<String> = unstaged.iter().map(|c| c.path.clone()).collect();
    let staged_paths: Vec<String> = staged.iter().map(|c| c.path.clone()).collect();
    let discard_paths = unstaged_paths.clone();
    let danger = color(cx, T::StatusError);
    let unstaged_header = div()
        .flex()
        .items_center()
        .justify_between()
        .pr_2()
        .child(section(format!("UNSTAGED ({})", unstaged.len()), cx))
        .when(!unstaged_paths.is_empty(), |d| {
            let discard = if armed.as_deref() == Some(ALL_FILES) {
                steady_button("discard-all", "Discard all?", &["Discard all"], cx)
                    .text_color(danger)
                    .border_color(danger)
            } else {
                steady_button("discard-all", "Discard all", &["Discard all?"], cx)
            };
            d.child(
                div()
                    .flex()
                    .gap_1()
                    .pt_2()
                    .child(discard.on_click(cx.listener(move |v: &mut V, _, _, cx| {
                        let files = discard_paths.clone();
                        arm_discard(v, ALL_FILES.to_owned(), cx, move |a, p, _| {
                            a.discard(p, &files)
                        });
                    })))
                    .child(button("stage-all", "Stage all", cx).on_click(cx.listener(
                        move |v: &mut V, _, _, cx| {
                            let files = unstaged_paths.clone();
                            v.run_job(
                                "Stage all".into(),
                                cx,
                                Box::new(move |a, p, _| a.stage(p, &files)),
                            );
                        },
                    ))),
            )
        });
    // The staged half reads as "ready to commit": a hard line above it,
    // an accent-tinted header and an accent stripe along its files.
    let staged_header = div()
        .flex()
        .items_center()
        .justify_between()
        .pr_2()
        .pb_1()
        .border_t_1()
        .border_color(color(cx, T::Border))
        .bg(color(cx, T::AccentSubtle))
        .child(
            section(format!("STAGED ({})", staged.len()), cx).text_color(color(cx, T::AccentText)),
        )
        .when(!staged_paths.is_empty(), |d| {
            d.child(
                div().pt_2().child(
                    button("unstage-all", "Unstage all", cx).on_click(cx.listener(
                        move |v: &mut V, _, _, cx| {
                            let files = staged_paths.clone();
                            v.run_job(
                                "Unstage all".into(),
                                cx,
                                Box::new(move |a, p, _| a.unstage(p, &files)),
                            );
                        },
                    )),
                ),
            )
        });
    div()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(unstaged_header)
        .child(
            div()
                .id("unstaged")
                .flex_1()
                .overflow_y_scrollbar()
                .children(unstaged_rows),
        )
        .child(staged_header)
        .child(
            div()
                .id("staged")
                .flex_1()
                .overflow_y_scrollbar()
                .border_l_2()
                .border_color(color(cx, T::Accent))
                .children(staged_rows),
        )
        .child(commit_box(v, amend, cx))
        .into_any_element()
}

#[allow(clippy::too_many_lines)] // declarative element tree
fn file_row<V: Staging>(
    c: &FileChange,
    side: DiffSide,
    open: Option<&(String, DiffSide)>,
    armed: Option<&str>,
    cx: &mut Context<V>,
) -> AnyElement {
    let path = c.path.clone();
    // The marker follows the change on the side shown: a file deleted in
    // the worktree reads as deleted, not edited.
    let kind = match c.state {
        FileState::Tracked { staged, .. } if side == DiffSide::Staged => Some(staged),
        FileState::Tracked { unstaged, .. } => Some(unstaged),
        FileState::Untracked | FileState::Conflicted => None,
    };
    let deleted = kind == Some(ChangeKind::Deleted);
    let (label, token) = match (c.state, kind) {
        (FileState::Untracked, _) => ("+", T::StatusAhead),
        (FileState::Conflicted, _) => ("!", T::StatusConflict),
        (_, Some(ChangeKind::Deleted)) => ("−", T::DiffDelFg),
        (_, Some(ChangeKind::Added | ChangeKind::Copied)) => ("+", T::DiffAddFg),
        _ => ("✎", T::StatusDirty),
    };
    let (p1, p2, p3, p4) = (path.clone(), path.clone(), path.clone(), path.clone());
    let tracked = matches!(c.state, FileState::Tracked { .. });
    let change = c.clone();
    let conflicted = c.state == FileState::Conflicted;
    let is_open = open.is_some_and(|(f, s)| *f == path && *s == side);
    let (action, icon) = if side == DiffSide::Staged {
        ("Unstage", IconName::Minus)
    } else {
        ("Stage", IconName::Plus)
    };
    let danger = color(cx, T::StatusError);
    list_row(
        SharedString::from(format!("f-{side:?}-{path}")),
        is_open,
        cx,
    )
    .flex()
    .items_center()
    .gap_2()
    .px_2()
    .h(row_height(cx))
    .on_click(cx.listener(move |v: &mut V, e: &ClickEvent, window, cx| {
        // Every second click of a quick series: once a file is staged or
        // unstaged, the next one is under the mouse. Not a conflicted file:
        // staging it marks it resolved.
        if !conflicted && e.click_count().is_multiple_of(2) {
            let files = vec![p1.clone()];
            let job: Job = if side == DiffSide::Staged {
                Box::new(move |a, p, _| a.unstage(p, &files))
            } else {
                Box::new(move |a, p, _| a.stage(p, &files))
            };
            v.run_job(action.into(), cx, job);
        } else {
            v.click_file(p1.clone(), side, window, cx);
        }
    }))
    .on_mouse_down(
        MouseButton::Right,
        cx.listener(move |v: &mut V, e: &MouseDownEvent, _, cx| {
            cx.stop_propagation();
            file_menu::open(v, &change, e.position, cx);
        }),
    )
    .child(
        div()
            .w(px(14.0))
            .flex_none()
            .text_color(color(cx, token))
            .child(label),
    )
    .child(
        div()
            .flex_1()
            .min_w_0()
            .truncate()
            .when(deleted, |d| {
                d.line_through().text_color(color(cx, T::FgMuted))
            })
            .child(path),
    )
    // Discard before the ignore button: armed, its wider "Discard?" grows
    // into the path, not into the buttons after it; and the ignore button
    // keeps it apart from Stage so a slip does not hit it.
    .when(side == DiffSide::Unstaged, |d| {
        let id = SharedString::from(format!("discard-{p3}"));
        let discard = if armed == Some(p3.as_str()) {
            button(id, "Discard?", cx)
                .py_0()
                .text_color(danger)
                .border_color(danger)
        } else {
            icon_button(id, IconName::Undo2, "Discard (click twice)", cx)
        };
        d.child(discard.on_click(cx.listener(move |v: &mut V, _, _, cx| {
            cx.stop_propagation();
            click_discard(v, p3.clone(), cx);
        })))
    })
    .when(side == DiffSide::Unstaged, |d| {
        d.child(
            icon_button(
                SharedString::from(format!("ignore-{p4}")),
                IconName::EyeOff,
                "Add to .gitignore…",
                cx,
            )
            .mr_3()
            .on_click(cx.listener(move |v: &mut V, _, window, cx| {
                cx.stop_propagation();
                ignore::open(v, p4.clone(), tracked, window, cx);
            })),
        )
    })
    .child(
        icon_button(
            SharedString::from(format!("stage-{side:?}-{p2}")),
            icon,
            action,
            cx,
        )
        .on_click(cx.listener(move |v: &mut V, _, _, cx| {
            cx.stop_propagation();
            let files = vec![p2.clone()];
            let job: Job = if side == DiffSide::Staged {
                Box::new(move |a, p, _| a.unstage(p, &files))
            } else {
                Box::new(move |a, p, _| a.stage(p, &files))
            };
            v.run_job(action.into(), cx, job);
        })),
    )
    .into_any_element()
}

/// The commit message (with the Conventional Commits chips above it and
/// its lint line under it, when shown; their toggle always), Amend and the commit buttons.
fn commit_box<V: Staging>(v: &mut V, amend: bool, cx: &mut Context<V>) -> AnyElement {
    let subject = v.panel().subject.clone();
    let body = v.panel().body.clone();
    let chips = conventional::render_chips(v, cx);
    let lint = conventional::render_lint(v, cx);
    div()
        .p_2()
        .flex()
        .flex_col()
        .gap_2()
        .border_t_1()
        .border_color(color(cx, T::BorderSubtle))
        // Ctrl+Enter in the boxes commits here rather than opening the
        // commit panel.
        .on_action(cx.listener(|v: &mut V, a: &RunAction, window, cx| {
            if a.0 == "commit.submit" {
                commit(v, false, window, cx);
            } else {
                cx.propagate();
            }
        }))
        .child(chips)
        .child(subject_input(&subject, cx))
        .child(Textarea::new(&body))
        .children(lint)
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    check("amend", "Amend last commit", amend, cx)
                        .text_color(color(cx, if amend { T::Accent } else { T::FgMuted }))
                        .on_click(cx.listener(|v: &mut V, _, window, cx| {
                            toggle_amend(v, window, cx);
                        })),
                )
                .child(
                    div()
                        .flex()
                        .gap_1()
                        .child(
                            button("commit-push", "Commit & push", cx).on_click(
                                cx.listener(|v: &mut V, _, w, cx| commit(v, true, w, cx)),
                            ),
                        )
                        .child(
                            primary_button("commit", "Commit", cx).on_click(
                                cx.listener(|v: &mut V, _, w, cx| commit(v, false, w, cx)),
                            ),
                        ),
                ),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use archipel_model::{ChangeCounts, ChangedFiles, HeadState, Timestamp};

    use super::*;

    #[test]
    fn the_message_is_the_subject_then_the_body_after_a_blank_line() {
        assert_eq!(join_message(" fix: typo ", ""), "fix: typo");
        assert_eq!(join_message("fix: typo", "\n  \n"), "fix: typo");
        assert_eq!(
            join_message("feat: x", "\nWhy.\n\n- a\n- b\n"),
            "feat: x\n\nWhy.\n\n- a\n- b"
        );
        assert_eq!(join_message("", "body only"), "\n\nbody only");
        assert_eq!(join_message("", ""), "");
    }

    #[test]
    fn a_message_splits_back_into_subject_and_body() {
        let split = split_message;
        assert_eq!(split("fix: typo\n"), ("fix: typo".into(), String::new()));
        assert_eq!(
            split("feat: x\r\n\r\nWhy.\n\n- a\n"),
            ("feat: x".into(), "Why.\n\n- a".into())
        );
        let message = "feat: x\n\nWhy.\n\n- a";
        let (s, b) = split_message(message);
        assert_eq!(join_message(&s, &b), message);
    }

    #[test]
    fn push_choice_offers_origin_first_and_only_among_several_remotes() {
        let remote = |name: &str| RemoteInfo {
            name: name.into(),
            url: format!("https://example.com/{name}.git"),
            push_url: None,
        };
        assert_eq!(PushChoice::new("feat".into(), vec![remote("origin")]), None);
        assert_eq!(PushChoice::new("feat".into(), Vec::new()), None);
        let choice = PushChoice::new(
            "feat".into(),
            vec![remote("fork"), remote("origin"), remote("mirror")],
        )
        .unwrap();
        let names: Vec<&str> = choice.remotes.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["origin", "fork", "mirror"]);
        let request = choice.request("fork");
        assert_eq!(request.remote.as_deref(), Some("fork"));
        assert_eq!(request.refspec.as_deref(), Some("feat"));
        assert!(request.set_upstream);
    }

    fn summary(head: HeadState, ahead: u32, behind: u32, gone: bool) -> RepoSummary {
        RepoSummary {
            head,
            head_oid: None,
            upstream: Some(Upstream {
                name: "origin/feat".into(),
                ahead,
                behind,
                gone,
            }),
            changes: ChangeCounts::default(),
            changed_files: ChangedFiles::default(),
            containing_branches: Vec::new(),
            stash_count: 0,
            describe: None,
            last_fetch: None,
            in_progress: None,
            has_submodules: false,
            computed_at: Timestamp(0),
        }
    }

    #[test]
    fn the_push_menu_offers_every_remote_and_ticks_the_upstream_one() {
        let remote = |name: &str| RemoteInfo {
            name: name.into(),
            url: format!("https://example.com/{name}.git"),
            push_url: None,
        };
        let remotes = || vec![remote("fork"), remote("origin")];
        let at = Point::default();
        let tracked = summary(HeadState::Branch("feat".into()), 1, 0, false);
        let menu = PushMenu::new(&tracked, remotes(), at).unwrap();
        let names: Vec<&str> = menu
            .choice
            .remotes
            .iter()
            .map(|r| r.name.as_str())
            .collect();
        assert_eq!(names, ["origin", "fork"]);
        assert!(menu.is_upstream("origin"));
        assert!(!menu.is_upstream("fork"));
        // Another remote is pushed to and tracked from then on.
        let request = menu.choice.request("fork");
        assert_eq!(request.remote.as_deref(), Some("fork"));
        assert_eq!(request.refspec.as_deref(), Some("feat"));
        assert!(request.set_upstream);
        // A single remote is offered too, unlike the push choice.
        assert!(PushMenu::new(&tracked, vec![remote("origin")], at).is_some());
        let mut untracked = tracked.clone();
        untracked.upstream = None;
        let menu = PushMenu::new(&untracked, remotes(), at).unwrap();
        assert!(!menu.is_upstream("origin") && !menu.is_upstream("fork"));
        assert_eq!(PushMenu::new(&tracked, Vec::new(), at), None);
        let detached = summary(
            HeadState::Detached(Oid::from_hex(&"a".repeat(40)).unwrap()),
            0,
            0,
            false,
        );
        assert_eq!(PushMenu::new(&detached, remotes(), at), None);
    }

    #[test]
    fn a_branch_behind_its_upstream_offers_a_force_push() {
        let branch = || HeadState::Branch("feat".into());
        let rebased = summary(branch(), 4, 1, false);
        assert_eq!(needs_force(&rebased).map(|(b, _)| b), Some("feat"));
        // Reset to an older commit: behind only.
        let reset = summary(branch(), 0, 2, false);
        assert_eq!(needs_force(&reset).map(|(b, _)| b), Some("feat"));
        // Ahead only (fast-forward), up to date, upstream gone, detached.
        assert!(needs_force(&summary(branch(), 4, 0, false)).is_none());
        assert!(needs_force(&summary(branch(), 0, 0, false)).is_none());
        assert!(needs_force(&summary(branch(), 4, 1, true)).is_none());
        let detached = HeadState::Detached(Oid::from_hex(&"a".repeat(40)).unwrap());
        assert!(needs_force(&summary(detached, 4, 1, false)).is_none());
    }

    #[test]
    fn a_reset_branch_explains_the_commits_it_removes() {
        let force = ForcePush {
            branch: "feat".into(),
            remote: "origin".into(),
            remote_branch: "feat".into(),
            expected: Oid::from_hex(&"b".repeat(40)).unwrap(),
            ahead: 0,
            behind: 2,
        };
        let explanation = force.explanation().join("\n");
        assert!(
            explanation.contains("feat is 2 commits behind origin/feat"),
            "{explanation}"
        );
        assert!(explanation.contains("will be removed"), "{explanation}");
        assert!(explanation.contains("Pull instead"), "{explanation}");
    }

    #[test]
    fn the_force_push_leases_the_upstream_tip() {
        let expected = Oid::from_hex(&"5d000c8".repeat(6)[..40]).unwrap();
        let force = ForcePush {
            branch: "feat".into(),
            remote: "origin".into(),
            remote_branch: "feat/remote".into(),
            expected,
            ahead: 4,
            behind: 1,
        };
        let request = force.request();
        assert_eq!(request.remote.as_deref(), Some("origin"));
        assert_eq!(request.refspec.as_deref(), Some("feat:feat/remote"));
        assert_eq!(request.force, ForceMode::WithLease(Some(expected)));
        let explanation = force.explanation().join("\n");
        assert!(
            explanation.contains("4 commits ahead, 1 commit behind"),
            "{explanation}"
        );
        assert!(explanation.contains("origin/feat/remote"), "{explanation}");
    }
}
