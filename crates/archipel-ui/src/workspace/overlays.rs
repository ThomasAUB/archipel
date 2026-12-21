//! Overlays over the whole window: palettes (project switcher, actions,
//! prompts), the commit, forge, branches and statistics panels.

use std::collections::HashSet;

use archipel_app::Command;
use archipel_app::forge::pick_remote;
use archipel_model::ports::{MergeToolInfo, RemoteInfo, RemoteUrlScope};
use archipel_model::project::{ConventionalCommits, ProjectLocation};
use archipel_model::settings::MergeToolChoice;
use archipel_model::{ProjectId, RepoId};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Context, Entity, MouseDownEvent, SharedString, Subscription, Window, div,
};

use crate::branches_panel::{BranchesPanel, BranchesPanelEvent};
use crate::commit_panel::{CommitPanel, CommitPanelEvent};
use crate::forge_panel::{ForgePanel, ForgePanelEvent, ForgeTab};
use crate::palette::{Palette, PaletteEvent, PaletteItem};
use crate::stats_panel::{StatsPanel, StatsPanelEvent};

use super::Workspace;

/// What a palette overlay is for, with what it acts on: the palette holds
/// it, so nothing is left behind when it is dismissed.
#[derive(Clone, PartialEq, Eq)]
pub(super) enum PaletteKind {
    Projects,
    Actions,
    Checkout,
    Branch,
    Tag,
    Color,
    BackgroundTint,
    Icon,
    /// When the Conventional Commits helper shows (spec §5).
    ConventionalCommits,
    /// The Conventional Commits types offered.
    ConventionalTypes,
    /// The category of these repos.
    Category(Vec<RepoId>),
    /// A new name for this category.
    RenameCategory(String),
    /// The Worktree Switcher (spec §10): every worktree of the project, or
    /// only those of the repository of this row (main or linked worktree).
    Worktrees(Option<RepoId>),
    /// The reason this worktree is locked.
    LockReason(RepoId),
    /// A new name for the active Worktree Set.
    RenameSet,
    /// Which remote of this repo gets a new URL (its remotes).
    PickRemote(RepoId, Vec<RemoteInfo>),
    /// The merge tool (the tools Git knows, installed first).
    MergeTool(Vec<MergeToolInfo>),
    /// Which URL (fetch, push or both) of this remote of this repo changes.
    RemoteUrlScope(RepoId, RemoteInfo),
    /// The new URL of a remote of this repo.
    RemoteUrl {
        repo: RepoId,
        remote: String,
        /// The remote now (`None`: it does not exist yet).
        current: Option<RemoteInfo>,
        /// Which of its URLs changes.
        scope: RemoteUrlScope,
    },
    /// The URL of a submodule to add to this repo.
    SubmoduleUrl(RepoId),
    /// Where the submodule at `url` goes in this repo.
    SubmodulePath {
        repo: RepoId,
        url: String,
    },
    /// A command to run in a terminal of its own on each of these repos
    /// (the selected ones, all when empty).
    RunCommand(Vec<RepoId>),
}

/// The overlay shown over the window, its view kept while it is open.
pub(super) enum Overlay {
    Palette(Entity<Palette>),
    Commit(Entity<CommitPanel>),
    Forge(Entity<ForgePanel>),
    Branches(Entity<BranchesPanel>),
    Stats(Entity<StatsPanel>),
    NewRepo(Entity<crate::new_repo_dialog::NewRepoDialog>),
    Publish(Entity<crate::publish_dialog::PublishDialog>),
    Release(Entity<crate::release_dialog::ReleaseDialog>),
    NewWorktree(Entity<crate::worktree_dialog::NewWorktreeDialog>),
    RemoveWorktree(Entity<crate::worktree_dialog::RemoveWorktreeDialog>),
    NewSet(Entity<crate::worktree_set_dialog::NewSetDialog>),
    FinishSet(Entity<crate::worktree_set_dialog::FinishSetDialog>),
    About(Entity<crate::about::About>),
}

/// A dialog centered over the window.
fn centered(view: AnyElement) -> AnyElement {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .child(view)
        .into_any_element()
}

impl Workspace {
    /// The open overlay over a backdrop catching clicks outside it. The
    /// Commit Panel has none: a side panel, it leaves the dashboard usable
    /// (its filters and sorting, which the panel follows).
    pub(super) fn render_overlay(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if let Some((Overlay::Commit(c), _)) = &self.overlay {
            return Some(c.clone().into_any_element());
        }
        self.overlay.as_ref().map(|(o, _)| {
            let view = match o {
                Overlay::Palette(p) => p.clone().into_any_element(),
                Overlay::Commit(c) => c.clone().into_any_element(),
                Overlay::Forge(f) => f.clone().into_any_element(),
                Overlay::Branches(b) => b.clone().into_any_element(),
                Overlay::Stats(s) => centered(s.clone().into_any_element()),
                Overlay::NewRepo(d) => centered(d.clone().into_any_element()),
                Overlay::Publish(d) => centered(d.clone().into_any_element()),
                Overlay::Release(d) => centered(d.clone().into_any_element()),
                Overlay::NewWorktree(d) => centered(d.clone().into_any_element()),
                Overlay::RemoveWorktree(d) => centered(d.clone().into_any_element()),
                Overlay::NewSet(d) => centered(d.clone().into_any_element()),
                Overlay::FinishSet(d) => centered(d.clone().into_any_element()),
                Overlay::About(d) => centered(d.clone().into_any_element()),
            };
            // A click outside the overlay (which occludes its own area)
            // dismisses it, without reaching what lies underneath.
            div()
                .id("overlay-backdrop")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .occlude()
                .on_any_mouse_down(cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    this.close_overlay(window, cx);
                }))
                .child(view)
                .into_any_element()
        })
    }

    /// Items of the project switcher: the projects of the other windows
    /// (most recently active first, so Enter goes back to the previous one),
    /// new and open, then every other project, this window's last. Also
    /// the projects that can be removed from the list: those open in no
    /// window.
    fn project_items(&self, window: &Window, cx: &App) -> (Vec<PaletteItem>, HashSet<String>) {
        let actions = vec![
            PaletteItem {
                accent: None,
                id: "+folder".into(),
                label: "New project from a folder…".into(),
                detail: "scan for repositories".into(),
            },
            PaletteItem {
                accent: None,
                id: "+file".into(),
                label: "Open an archipel.toml…".into(),
                detail: "shared project file".into(),
            },
        ];
        let current = self.core.project().map(|(id, _)| id);
        let in_windows = crate::windows::open_projects_by_recency(cx, window.window_handle());
        let mut windows = Vec::new();
        let mut others = Vec::new();
        let mut this = Vec::new();
        let mut removable = HashSet::new();
        for p in self.core.projects().unwrap_or_default() {
            let ProjectLocation::SharedFile(file) = &p.location;
            let mut detail = file.display().to_string();
            if current.as_ref() == Some(&p.id) {
                detail = format!("this window · {detail}");
            } else if crate::windows::is_open(window, cx, &p.id) {
                detail = format!("open in another window · {detail}");
            } else {
                removable.insert(p.id.0.clone());
            }
            let label = match self
                .core
                .project_icon(&p.id)
                .as_ref()
                .and_then(|i| i.text())
            {
                Some(icon) => format!("{icon}  {}", p.name),
                None => p.name,
            };
            let rank = in_windows.iter().position(|id| id == &p.id);
            let is_current = current.as_ref() == Some(&p.id);
            let item = PaletteItem {
                accent: Some(crate::theme::to_hsla(self.core.project_accent(&p.id))),
                id: p.id.0,
                label,
                detail,
            };
            match rank {
                Some(r) => windows.push((r, item)),
                None if is_current => this.push(item),
                None => others.push(item),
            }
        }
        windows.sort_by_key(|(r, _)| *r);
        let items = windows
            .into_iter()
            .map(|(_, item)| item)
            .chain(actions)
            .chain(others)
            .chain(this)
            .collect();
        (items, removable)
    }

    /// Items of the action palette: the actions available, with their keys.
    fn action_items(&self) -> Vec<PaletteItem> {
        let ctx = self.core.action_context();
        let ext = self.core.extensions();
        ext.actions
            .available(&ctx)
            .into_iter()
            .map(|a| PaletteItem {
                accent: None,
                id: a.id().to_owned(),
                label: a.label().to_owned(),
                detail: ext
                    .keymap
                    .keys_for(a.id())
                    .first()
                    .map(|k| crate::keys::label(k))
                    .unwrap_or_default(),
            })
            .collect()
    }

    /// Opens the palette of `kind`.
    #[allow(clippy::too_many_lines)] // one arm per palette
    pub(super) fn open_palette(
        &mut self,
        kind: PaletteKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (title, items, prompt) = match &kind {
            PaletteKind::Projects => {
                let (items, removable) = self.project_items(window, cx);
                self.show_palette(kind, "Switch project", items, false, window, cx);
                if let Some((Overlay::Palette(palette), _)) = &self.overlay {
                    palette.update(cx, |p, cx| p.set_removable(removable, cx));
                }
                return;
            }
            PaletteKind::Actions => ("Actions", self.action_items(), false),
            PaletteKind::Checkout => (
                "Check out branch on selected repos (all when none)",
                Vec::new(),
                true,
            ),
            PaletteKind::Branch => (
                "Create branch on selected repos (all when none)",
                Vec::new(),
                true,
            ),
            PaletteKind::Tag => (
                "Create tag on selected repos (all when none)",
                Vec::new(),
                true,
            ),
            PaletteKind::Color => (
                "Project color: #rrggbb (empty: automatic, from the project path)",
                Vec::new(),
                true,
            ),
            PaletteKind::BackgroundTint => (
                "Project background tint: % of the project color, 0–100 (empty: none)",
                Vec::new(),
                true,
            ),
            PaletteKind::Icon => (
                "Project icon: emoji or image file (empty: none)",
                Vec::new(),
                true,
            ),
            PaletteKind::ConventionalCommits => {
                let current = self
                    .core
                    .project()
                    .map(|(_, def)| def.settings.conventional_commits)
                    .unwrap_or_default();
                let items = [
                    (
                        ConventionalCommits::Auto,
                        "auto",
                        "Auto",
                        "in repos whose recent commits follow the convention",
                    ),
                    (ConventionalCommits::On, "on", "On", "in every repo"),
                    (ConventionalCommits::Off, "off", "Off", "never"),
                ]
                .into_iter()
                .map(|(mode, id, label, detail)| PaletteItem {
                    accent: None,
                    id: id.to_owned(),
                    label: label.to_owned(),
                    detail: format!(
                        "{}{detail}",
                        if mode == current { "current · " } else { "" }
                    ),
                })
                .collect();
                return self.show_palette(
                    kind,
                    "Conventional Commits helper (type chips, scopes, lint) in the commit box",
                    items,
                    false,
                    window,
                    cx,
                );
            }
            PaletteKind::ConventionalTypes => {
                let current = self
                    .core
                    .project()
                    .map(|(_, def)| def.settings.conventional_types.join(", "))
                    .unwrap_or_default();
                let defaults = archipel_app::message::DEFAULT_TYPES.join(", ");
                let title = format!("Conventional Commits types (empty: {defaults})");
                self.show_palette(kind, title, Vec::new(), true, window, cx);
                if let Some((Overlay::Palette(palette), _)) = &self.overlay {
                    palette.update(cx, |p, cx| p.set_query(current, window, cx));
                }
                return;
            }
            PaletteKind::Worktrees(of) => (
                "Switch worktree (repo · branch · folder)",
                self.worktree_items(*of),
                false,
            ),
            PaletteKind::LockReason(_) => (
                "Lock the worktree: why? (e.g. on a removable drive)",
                Vec::new(),
                true,
            ),
            PaletteKind::RunCommand(ids) => {
                let n = self.core.resolve_targets(ids).len();
                return self.show_palette(
                    kind,
                    format!("Run in {n} repo(s), one terminal each: command"),
                    Vec::new(),
                    true,
                    window,
                    cx,
                );
            }
            PaletteKind::RenameSet => {
                let old = self.core.active_set().map(|s| s.name).unwrap_or_default();
                return self.show_palette(
                    kind,
                    format!("Rename worktree set “{old}”"),
                    Vec::new(),
                    true,
                    window,
                    cx,
                );
            }
            PaletteKind::PickRemote(_, remotes) => {
                let items = remotes
                    .iter()
                    .map(|r| PaletteItem {
                        accent: None,
                        id: r.name.clone(),
                        label: r.name.clone(),
                        detail: match &r.push_url {
                            Some(push) => format!("{} · pushes to {push}", r.url),
                            None => r.url.clone(),
                        },
                    })
                    .collect();
                return self.show_palette(
                    kind,
                    "Change the URL of which remote?",
                    items,
                    false,
                    window,
                    cx,
                );
            }
            PaletteKind::MergeTool(tools) => {
                let current = self.core.merge_tool_choice();
                let title = "What opens on conflicts: pick one, or type a merge tool's name";
                let mark = |c: &MergeToolChoice| if *c == current { "current · " } else { "" };
                let fixed = [
                    (
                        MergeToolChoice::BuiltIn,
                        "Built-in merge view",
                        "ours, theirs and the result, in the repo tab",
                    ),
                    (
                        MergeToolChoice::GitConfig,
                        "Git's merge tool",
                        "the external tool of Git's merge.tool",
                    ),
                ];
                let items = fixed
                    .into_iter()
                    .map(|(c, label, detail)| PaletteItem {
                        accent: None,
                        id: c.setting().unwrap_or(MergeToolChoice::BUILT_IN).to_owned(),
                        label: label.into(),
                        detail: format!("{}{detail}", mark(&c)),
                    })
                    .chain(tools.iter().map(|t| PaletteItem {
                        accent: None,
                        id: t.name.clone(),
                        label: t.name.clone(),
                        detail: format!(
                            "{}{}{}",
                            mark(&MergeToolChoice::External(t.name.clone())),
                            if t.available { "" } else { "not installed · " },
                            t.detail
                        ),
                    }))
                    .collect();
                return self.show_palette(kind, title, items, true, window, cx);
            }
            PaletteKind::RemoteUrlScope(_, r) => {
                let push = r.effective_push_url();
                let item = |id: &str, label: &str, detail: String| PaletteItem {
                    accent: None,
                    id: id.to_owned(),
                    label: label.to_owned(),
                    detail,
                };
                let both = match &r.push_url {
                    Some(push) => format!("one URL for both (now {} · pushes to {push})", r.url),
                    None => format!("now {}", r.url),
                };
                let items = vec![
                    item("both", "Fetch and push URL", both),
                    item(
                        "fetch",
                        "Fetch URL only",
                        format!("now {} · pushes keep going to {push}", r.url),
                    ),
                    item(
                        "push",
                        "Push URL only",
                        format!("now {push} · fetches keep {}", r.url),
                    ),
                ];
                let title = format!("Change which URL of “{}”?", r.name);
                return self.show_palette(kind, title, items, false, window, cx);
            }
            PaletteKind::RemoteUrl {
                remote,
                current,
                scope,
                ..
            } => {
                let was = current.as_ref().map(|r| remote_url_of(r, *scope));
                let title = match (was, scope) {
                    (None, _) => format!("URL of the new remote “{remote}”"),
                    (Some(was), RemoteUrlScope::Both) => {
                        format!("New fetch and push URL of “{remote}” (was {was})")
                    }
                    (Some(was), RemoteUrlScope::Fetch) => {
                        format!("New fetch URL of “{remote}” (was {was})")
                    }
                    (Some(was), RemoteUrlScope::Push) => {
                        format!("New push URL of “{remote}” (was {was})")
                    }
                };
                let current = was.unwrap_or_default().to_owned();
                self.show_palette(kind, title, Vec::new(), true, window, cx);
                if let Some((Overlay::Palette(palette), _)) = &self.overlay {
                    palette.update(cx, |p, cx| p.set_query(current, window, cx));
                }
                return;
            }
            PaletteKind::SubmoduleUrl(repo) => {
                let name = self.core.row(*repo).map(|r| r.name).unwrap_or_default();
                let title = format!("Add a submodule to {name}: URL of the repository to clone");
                return self.show_palette(kind, title, Vec::new(), true, window, cx);
            }
            PaletteKind::SubmodulePath { url, .. } => {
                let path = archipel_model::submodule::default_submodule_path(url);
                let title = format!("Path of the submodule {url} (relative to the repo)");
                self.show_palette(kind, title, Vec::new(), true, window, cx);
                if let Some((Overlay::Palette(palette), _)) = &self.overlay {
                    palette.update(cx, |p, cx| p.set_query(path, window, cx));
                }
                return;
            }
            PaletteKind::RenameCategory(old) => {
                // A plain prompt: an empty Enter must not pick (merge into)
                // another category. Typing an existing name merges into it.
                let old = old.clone();
                return self.show_palette(
                    kind,
                    format!("Rename category “{old}” (an existing name merges into it)"),
                    Vec::new(),
                    true,
                    window,
                    cx,
                );
            }
            PaletteKind::Category(targets) => {
                let n = targets.len();
                let title = if n > 1 {
                    format!("Category of {n} repos: pick one or type a new name")
                } else {
                    "Category: pick one or type a new name".to_owned()
                };
                let groups = self.core.sidebar_groups();
                let count = |c: &str| {
                    groups
                        .iter()
                        .find(|g| g.category.as_deref() == Some(c))
                        .map_or(0, |g| g.rows.len())
                };
                let mut items: Vec<PaletteItem> = self
                    .core
                    .categories()
                    .into_iter()
                    .map(|c| PaletteItem {
                        accent: None,
                        detail: match count(&c) {
                            1 => "1 repo".to_owned(),
                            k => format!("{k} repos"),
                        },
                        id: c.clone(),
                        label: c,
                    })
                    .collect();
                items.push(PaletteItem {
                    accent: None,
                    id: String::new(),
                    label: "No category".into(),
                    detail: "listed under Uncategorized".into(),
                });
                return self.show_palette(kind, title, items, true, window, cx);
            }
        };
        self.show_palette(kind, title, items, prompt, window, cx);
    }

    fn show_palette(
        &mut self,
        kind: PaletteKind,
        title: impl Into<SharedString>,
        items: Vec<PaletteItem>,
        prompt: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let palette = cx.new(|cx| Palette::new(title, items, prompt, window, cx));
        let sub = cx.subscribe_in(
            &palette,
            window,
            move |this: &mut Self, _, event: &PaletteEvent, window, cx| match event {
                // The palette stays open.
                PaletteEvent::Removed(id) => this.on_palette_remove(&kind, id, cx),
                PaletteEvent::Confirmed(value) => {
                    this.close_overlay(window, cx);
                    this.on_palette(kind.clone(), value.clone(), window, cx);
                }
                PaletteEvent::Dismissed => this.close_overlay(window, cx),
            },
        );
        self.show_overlay(Overlay::Palette(palette), sub, cx);
    }

    /// Shows `overlay` (its events heard through `sub`) in place of any
    /// other overlay or menu. Every overlay opens through here.
    pub(super) fn show_overlay(
        &mut self,
        overlay: Overlay,
        sub: Subscription,
        cx: &mut Context<Self>,
    ) {
        self.menu = None;
        self.overlay = Some((overlay, sub));
        cx.notify();
    }

    /// Dismisses the open overlay (as Escape / Close would) and gives the
    /// keyboard back to the window. Every overlay closes through here.
    pub(super) fn close_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.overlay = None;
        self.focus.focus(window, cx);
        cx.notify();
    }

    /// An item removed from the palette of `kind`: a project taken off the
    /// switcher (its files stay).
    fn on_palette_remove(&mut self, kind: &PaletteKind, id: &str, cx: &mut Context<Self>) {
        if *kind == PaletteKind::Projects
            && let Err(e) = self.core.remove_project(&ProjectId(id.to_owned()))
        {
            self.notice = Some(format!("cannot remove the project: {e}"));
            cx.notify();
        }
    }

    #[allow(clippy::too_many_lines)] // one arm per palette
    fn on_palette(
        &mut self,
        kind: PaletteKind,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let targets = self.targets();
        match kind {
            PaletteKind::Projects => match value.as_str() {
                "+folder" => self.new_project_from_folder(cx),
                "+file" => self.open_project_file(cx),
                id => {
                    let id = ProjectId(id.to_owned());
                    // Already shown by another window: focus it, no duplicate.
                    if !crate::windows::focus_project(cx, &id, Some(window.window_handle()))
                        && let Err(e) = self.core.open_project(&id)
                    {
                        self.notice = Some(e.to_string());
                    }
                }
            },
            PaletteKind::Actions => self.run_action(&value, window, cx),
            PaletteKind::Checkout => self.dispatch(Command::CheckoutAll(value, targets), cx),
            PaletteKind::Branch => self.dispatch(Command::CreateBranchAll(value, targets), cx),
            PaletteKind::Tag => self.dispatch(Command::CreateTagAll(value, targets), cx),
            PaletteKind::Color => self.dispatch(Command::SetAccent(Some(value)), cx),
            PaletteKind::BackgroundTint => {
                self.dispatch(Command::SetBackgroundTint(Some(value)), cx);
            }
            PaletteKind::Icon => self.dispatch(Command::SetIcon(Some(value)), cx),
            PaletteKind::ConventionalCommits => {
                let mode = match value.as_str() {
                    "on" => ConventionalCommits::On,
                    "off" => ConventionalCommits::Off,
                    _ => ConventionalCommits::Auto,
                };
                self.dispatch(Command::SetConventionalCommits(mode), cx);
            }
            PaletteKind::ConventionalTypes => {
                self.dispatch(Command::SetConventionalTypes(Some(value)), cx);
            }
            PaletteKind::Category(ids) => {
                let category = Some(value).filter(|v| !v.is_empty());
                self.dispatch(Command::SetCategory(ids, category), cx);
            }
            PaletteKind::RenameCategory(old) => {
                self.dispatch(Command::RenameCategory(old, Some(value)), cx);
            }
            PaletteKind::Worktrees(_) => {
                if let Ok(raw) = value.parse::<u64>() {
                    self.dispatch(Command::OpenRepoTab(RepoId(raw)), cx);
                }
            }
            PaletteKind::LockReason(id) => {
                self.dispatch(Command::LockWorktree(id, Some(value.trim().to_owned())), cx);
            }
            PaletteKind::RunCommand(ids) => self.run_in_repos(&value, &ids, window, cx),
            PaletteKind::RenameSet => {
                if let Some(set) = self.core.active_set() {
                    self.dispatch(Command::RenameWorktreeSet(set.name, value), cx);
                }
            }
            PaletteKind::PickRemote(repo, remotes) => {
                if let Some(r) = remotes.into_iter().find(|r| r.name == value) {
                    self.open_palette(PaletteKind::RemoteUrlScope(repo, r), window, cx);
                }
            }
            PaletteKind::RemoteUrlScope(repo, r) => {
                let scope = match value.as_str() {
                    "fetch" => RemoteUrlScope::Fetch,
                    "push" => RemoteUrlScope::Push,
                    _ => RemoteUrlScope::Both,
                };
                let kind = PaletteKind::RemoteUrl {
                    repo,
                    remote: r.name.clone(),
                    current: Some(r),
                    scope,
                };
                self.open_palette(kind, window, cx);
            }
            PaletteKind::MergeTool(_) => {
                self.set_merge_tool(MergeToolChoice::from_setting(Some(&value)), cx);
            }
            PaletteKind::SubmoduleUrl(repo) => {
                let url = value.trim().to_owned();
                if !url.is_empty() {
                    self.open_palette(PaletteKind::SubmodulePath { repo, url }, window, cx);
                }
            }
            PaletteKind::SubmodulePath { repo, url } => {
                self.dispatch(
                    Command::AddSubmodule {
                        repo,
                        url,
                        path: value,
                    },
                    cx,
                );
            }
            PaletteKind::RemoteUrl {
                repo,
                remote,
                current,
                scope,
            } => {
                let url = value.trim().to_owned();
                if url_changes(current.as_ref(), &url, scope) {
                    let command = Command::SetRemoteUrl {
                        repo,
                        remote,
                        url,
                        scope,
                    };
                    self.dispatch(command, cx);
                }
            }
        }
    }

    /// Makes the open commit boxes take the project's Conventional Commits
    /// settings again (they otherwise do when their repo refreshes), after
    /// a change from a palette, a commit box or another window.
    pub(super) fn refresh_conventional(&mut self, cx: &mut Context<Self>) {
        for view in self.repo_views.values() {
            view.update(cx, crate::conventional::refresh);
        }
        if let Some((pane, _)) = &self.quick_edit {
            pane.update(cx, crate::conventional::refresh);
        }
    }

    /// Asks what opens on conflicts: the built-in merge view, Git's merge
    /// tool, or a tool Git knows (installed first, read off the UI thread);
    /// any name can be typed (a `mergetool.<name>.cmd` of the user's).
    pub(super) fn choose_merge_tool(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let core = self.core.clone();
        let repo = core.action_context().target_repo();
        let task = cx.background_spawn(async move { core.merge_tool_choices(repo) });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |w, window, cx| {
                let tools = result.unwrap_or_else(|e| {
                    w.notice = Some(format!("cannot list the merge tools: {e}"));
                    Vec::new()
                });
                w.open_palette(PaletteKind::MergeTool(tools), window, cx);
            });
        })
        .detach();
    }

    /// Uses `choice` in every window and saves it in the settings file.
    fn set_merge_tool(&mut self, choice: MergeToolChoice, cx: &mut Context<Self>) {
        let saved = match cx.try_global::<crate::SettingsFile>() {
            Some(file) => archipel_app::settings::save_merge_tool(&file.0, choice.setting()),
            None => Ok(()),
        };
        let now = match &choice {
            MergeToolChoice::BuiltIn => "the built-in merge view".to_owned(),
            MergeToolChoice::GitConfig => "Git's merge tool (merge.tool)".to_owned(),
            MergeToolChoice::External(t) => format!("“{t}”"),
        };
        self.core.set_merge_tool_choice(choice);
        self.notice = Some(match saved {
            Ok(()) => format!("Conflicts now open {now}"),
            Err(e) => format!("Conflicts now open {now}, for this session only: {e}"),
        });
        cx.notify();
    }

    /// Asks which URL (fetch, push or both) of a remote of the repo of row
    /// `repo` changes, then the new URL: of the remote of remote branch
    /// `branch` (`origin/main`) when given, else of its only remote, of the
    /// one picked when it has several, or of a new `origin` when it has
    /// none (its only URL). The remotes are read off the UI thread.
    pub(super) fn change_remote_url(
        &mut self,
        repo: RepoId,
        branch: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let core = self.core.clone();
        let task = cx.background_spawn(async move { core.remotes(repo) });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |w, window, cx| match result {
                Err(e) => {
                    w.notice = Some(e.to_string());
                    cx.notify();
                }
                Ok(mut remotes) => {
                    // The remote of the branch: the longest name prefix, as
                    // remote names may hold a slash.
                    let owner = branch.as_deref().and_then(|b| {
                        remotes
                            .iter()
                            .filter(|r| b.starts_with(&format!("{}/", r.name)))
                            .max_by_key(|r| r.name.len())
                            .cloned()
                    });
                    let kind = match owner {
                        Some(r) => PaletteKind::RemoteUrlScope(repo, r),
                        None => match remotes.len() {
                            0 => PaletteKind::RemoteUrl {
                                repo,
                                remote: "origin".into(),
                                current: None,
                                scope: RemoteUrlScope::Both,
                            },
                            1 => PaletteKind::RemoteUrlScope(repo, remotes.remove(0)),
                            _ => {
                                // The usual one (origin) first.
                                if let Some(first) =
                                    pick_remote(&remotes, None).map(|r| r.name.clone())
                                    && let Some(i) = remotes.iter().position(|r| r.name == first)
                                {
                                    let r = remotes.remove(i);
                                    remotes.insert(0, r);
                                }
                                PaletteKind::PickRemote(repo, remotes)
                            }
                        },
                    };
                    w.open_palette(kind, window, cx);
                }
            });
        })
        .detach();
    }

    /// Opens the category palette for `targets`.
    pub(super) fn set_category(
        &mut self,
        targets: Vec<RepoId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if targets.is_empty() {
            return;
        }
        self.open_palette(PaletteKind::Category(targets), window, cx);
    }

    /// Opens the multi-repo commit panel; `only`: the repos to select
    /// (a dashboard selection), else every repo with staged changes.
    pub(super) fn open_commit(
        &mut self,
        only: Option<Vec<RepoId>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.core.project().is_none() {
            return;
        }
        let core = self.core.clone();
        let panel = cx.new(|cx| CommitPanel::new(core, only, window, cx));
        let sub = cx.subscribe_in(
            &panel,
            window,
            |this: &mut Self, _, event: &CommitPanelEvent, window, cx| {
                match event {
                    CommitPanelEvent::Closed => this.close_overlay(window, cx),
                    CommitPanelEvent::Finished(summary) => this.notice = Some(summary.clone()),
                }
                cx.notify();
            },
        );
        self.show_overlay(Overlay::Commit(panel), sub, cx);
    }

    /// Opens the forge panel on `tab` (reusing it when already open).
    pub(super) fn open_forge(
        &mut self,
        tab: ForgeTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((Overlay::Forge(panel), _)) = &self.overlay {
            panel.update(cx, |p, cx| p.show(tab, window, cx));
            return;
        }
        let core = self.core.clone();
        let panel = cx.new(|cx| ForgePanel::new(core, tab, window, cx));
        let sub = cx.subscribe_in(
            &panel,
            window,
            |this: &mut Self, _, event: &ForgePanelEvent, window, cx| {
                match event {
                    ForgePanelEvent::Closed => this.close_overlay(window, cx),
                    ForgePanelEvent::Notice(text) => this.notice = Some(text.clone()),
                    ForgePanelEvent::NoticeLink(text, url) => {
                        this.notice = Some(text.clone());
                        this.notice_link = Some((text.clone(), url.clone()));
                    }
                }
                cx.notify();
            },
        );
        self.show_overlay(Overlay::Forge(panel), sub, cx);
    }

    /// Opens the branches panel on the selected repos (all when none).
    pub(super) fn open_branches(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.core.project().is_none() {
            return;
        }
        let (core, scope) = (self.core.clone(), self.targets());
        let panel = cx.new(|cx| BranchesPanel::new(core, scope, cx));
        let sub = cx.subscribe_in(
            &panel,
            window,
            |this: &mut Self, _, event: &BranchesPanelEvent, window, cx| {
                match event {
                    BranchesPanelEvent::Closed => this.close_overlay(window, cx),
                    BranchesPanelEvent::Finished(summary) => this.notice = Some(summary.clone()),
                }
                cx.notify();
            },
        );
        self.show_overlay(Overlay::Branches(panel), sub, cx);
    }

    /// Opens the statistics panel (issue #93) on `scope` (every shown repo
    /// when empty), showing `focus` first.
    pub(super) fn open_stats(
        &mut self,
        scope: Vec<RepoId>,
        focus: Option<RepoId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.core.project().is_none() {
            return;
        }
        let core = self.core.clone();
        let panel = cx.new(|cx| StatsPanel::new(core, scope, focus, cx));
        let sub = cx.subscribe_in(
            &panel,
            window,
            |this: &mut Self, _, event: &StatsPanelEvent, window, cx| {
                match event {
                    StatsPanelEvent::Closed => this.close_overlay(window, cx),
                }
                cx.notify();
            },
        );
        self.show_overlay(Overlay::Stats(panel), sub, cx);
    }
}

/// The URL of `remote` a change of `scope` replaces: its push URL for a
/// push-only change, else its fetch URL.
fn remote_url_of(remote: &RemoteInfo, scope: RemoteUrlScope) -> &str {
    match scope {
        RemoteUrlScope::Push => remote.effective_push_url(),
        RemoteUrlScope::Both | RemoteUrlScope::Fetch => &remote.url,
    }
}

/// Whether setting the `scope` URL(s) of `remote` (`None`: a new one) to
/// `url` changes anything: another URL, or for both, a separate push URL
/// to drop.
fn url_changes(remote: Option<&RemoteInfo>, url: &str, scope: RemoteUrlScope) -> bool {
    remote.is_none_or(|r| {
        url != remote_url_of(r, scope) || (scope == RemoteUrlScope::Both && r.push_url.is_some())
    })
}
