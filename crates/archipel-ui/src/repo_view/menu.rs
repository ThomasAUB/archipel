//! Right-click menus of the graph and refs panel: what they offer for each
//! target ([`menu_entries`]), and running the action picked.

use archipel_app::forge::pick_remote;
use archipel_model::refs::{RefKind, RefTip};
use archipel_model::requests::{
    CheckoutTarget, DeleteMode, LocalCounterpart, MergeMode, ResetMode, StashApplyMode,
};
use archipel_model::submodule::SubmoduleInfo;
use archipel_model::ui_state::GraphColumn;
use archipel_model::{Oid, RepoId, RepoPath};
use archipel_ops::{OpClass, OpError};
use archipel_theme::ColorToken as T;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, ClipboardItem, Context, ElementId, Pixels, Point, SharedString, Window, div, px,
};

use crate::theme::color;
use crate::widgets::{
    SHORT_OID, check_menu_item, context_menu, menu_item, menu_separator, popup_at,
};

use super::RepoView;
use super::dialogs::{Confirm, NameForm};
use super::squash::SquashRange;
use crate::staging::StagingEvent;
use crate::worktree_dialog::WorktreeStart;

/// What a right-click menu acts on.
#[derive(Clone)]
pub(super) enum MenuTarget {
    /// A commit row: its id and the refs pointing at it. `focus`: the
    /// branch or tag badge right-clicked on the row, whose own actions
    /// come first.
    Commit {
        oid: Oid,
        refs: Vec<RefTip>,
        focus: Option<RefTip>,
    },
    /// Several selected commits, newest first.
    Commits(Vec<Oid>),
    /// A branch or tag (graph badge or refs panel).
    Ref(RefTip),
    /// A stash, by commit id.
    Stash(Oid),
    /// A file of a stash: the stash's commit id, and the file's path, then
    /// its former one when renamed.
    StashFile(Oid, Vec<String>),
    /// A submodule (refs panel).
    Submodule(SubmoduleInfo),
    /// Branch `source` dropped on branch `target` (drag and drop of
    /// branch badges or refs panel rows).
    Drop { source: RefTip, target: RefTip },
    /// The commit graph header: its optional columns, the hidden ones
    /// listed.
    Columns(Vec<GraphColumn>),
    /// The REMOTE header of the refs panel.
    Remotes,
}

/// An action picked in a right-click menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum MenuAction {
    Name(NameForm),
    /// Opens the New release dialog on this repo.
    NewRelease,
    /// Learns the release's bump rules from this commit.
    UseAsTemplate(Oid),
    Checkout(CheckoutTarget),
    /// Cherry-picks these commits one by one, oldest first.
    CherryPick(Vec<Oid>),
    Revert(Oid),
    /// Opens the squash dialog once the range is checked.
    Squash(SquashRange),
    /// Opens the interactive rebase of the current branch onto this commit
    /// or branch once its commits are read.
    InteractiveRebase(String),
    Reset(Oid, ResetMode),
    /// Moves local `branch` to `target`, the tip of `remote` it diverged
    /// from (rewritten there, e.g. force-pushed), and checks it out.
    ResetToRemote {
        branch: String,
        remote: String,
        target: Oid,
    },
    Merge(String),
    Rebase(String),
    /// Checks out local branch `into`, then merges `rev` into it.
    MergeInto {
        rev: String,
        into: String,
    },
    /// Checks out local branch `branch`, then rebases it onto `onto`.
    RebaseBranch {
        branch: String,
        onto: String,
    },
    DeleteBranch(String, DeleteMode),
    /// A remote branch, `remote/branch`, deleted on the remote.
    DeleteRemoteBranch(String),
    /// Local branch `local` deleted (forced), then its upstream `remote`
    /// (`remote/branch`) on the remote: the same branch, both places.
    DeleteBranchAndRemote {
        local: String,
        remote: String,
    },
    DeleteTag(String),
    /// Mutes the branch in the graph, or shows it again.
    MuteBranch(String),
    /// Shows only the branch in the graph, or every branch again.
    SoloBranch(String),
    /// A tag deleted on the remote it is pushed to; the local one stays.
    DeleteRemoteTag(String),
    PushTag(String),
    Stash(Oid, Option<StashApplyMode>),
    /// Applies or pops the changes of these paths only.
    StashFile(Oid, Vec<String>, StashApplyMode),
    /// A submodule opened as a repo tab.
    OpenSubmodule(RepoPath),
    /// `git submodule update` of one submodule (path relative to the
    /// repo), initializing it first when `init`.
    UpdateSubmodule {
        name: String,
        init: bool,
    },
    /// Removes a submodule (path relative to the repo), staging the
    /// removal.
    RemoveSubmodule(String),
    Copy(String),
    /// Shows or hides a commit graph column.
    ToggleColumn(GraphColumn),
    /// Opens the tab of another worktree (spec §10).
    OpenWorktree(RepoId),
    /// Opens the New Worktree dialog, prefilled.
    NewWorktree(WorktreeStart),
    /// Opens the Remove Worktree confirmation.
    RemoveWorktree(RepoId),
    /// Asks for a new URL of the remote of this remote branch, or of a
    /// remote of the repo (`None`).
    ChangeRemoteUrl(Option<String>),
}

impl MenuAction {
    /// The question asked before an action that cannot be undone from the
    /// journal or loses work; `None` runs it right away.
    fn confirmation(&self) -> Option<String> {
        match self {
            Self::Reset(oid, ResetMode::Hard) => Some(format!(
                "Reset the current branch to {} and discard every uncommitted change?",
                oid.short(SHORT_OID)
            )),
            Self::ResetToRemote { branch, remote, .. } => Some(format!(
                "{branch} and {remote} have diverged ({remote} was rewritten?). Reset {branch} \
                 to {remote}? Uncommitted changes are kept; commits only {branch} has are \
                 reachable through Undo afterwards."
            )),
            Self::DeleteBranch(name, DeleteMode::Force) => Some(format!(
                "Delete {name} even though it is not merged? Its unmerged commits are only \
                 reachable through Undo afterwards."
            )),
            Self::DeleteRemoteBranch(name) => {
                Some(format!("Delete {name} on the remote? Others lose it too."))
            }
            Self::DeleteBranchAndRemote { local, remote } => Some(format!(
                "Delete {local} here and {remote} on the remote? Others lose the remote \
                 branch too; commits of {local} merged nowhere else are only reachable \
                 through Undo afterwards."
            )),
            Self::DeleteRemoteTag(name) => Some(format!(
                "Delete tag {name} on the remote? Others lose it too; the local tag is kept."
            )),
            Self::RemoveSubmodule(name) => Some(format!(
                "Remove submodule {name}? Its folder and its clone under .git/modules are                  deleted (commits never pushed from it are lost); the removal is staged."
            )),
            _ => None,
        }
    }
}

/// One line of a right-click menu.
#[derive(Debug, PartialEq, Eq)]
enum MenuEntry {
    Item {
        label: String,
        action: MenuAction,
        danger: bool,
        /// On/off entries: whether the tick is shown. `None`: a plain
        /// action.
        checked: Option<bool>,
    },
    /// Entries grouped under `label`, shown beside it on hover; `danger`
    /// (red) when they all are.
    Submenu {
        label: String,
        entries: Vec<MenuEntry>,
        danger: bool,
    },
    Separator,
}

/// The words that group the entries they start, when there are several
/// of them, into a submenu named after the word.
const GROUPS: [&str; 5] = ["New", "Squash", "Reset", "Rebase", "Delete"];

/// `entries` without the plain rebases when the commit of the menu is in
/// the current branch's history (`in_head`): rebasing onto it would do
/// nothing, only the interactive rebase makes sense there. Kept when that
/// is not known yet.
fn without_noop_rebases(entries: Vec<MenuEntry>, in_head: Option<bool>) -> Vec<MenuEntry> {
    if in_head != Some(true) {
        return entries;
    }
    entries
        .into_iter()
        .filter(|e| {
            !matches!(
                e,
                MenuEntry::Item {
                    action: MenuAction::Rebase(_),
                    ..
                }
            )
        })
        .collect()
}

/// `entries` of the menu of branch `tip` (`current` when checked out) with
/// Mute and Solo, as `filter` has them, before its last group (the copy
/// entries).
fn with_filter_entries(
    mut entries: Vec<MenuEntry>,
    tip: &RefTip,
    current: bool,
    filter: &archipel_model::refs::BranchFilter,
) -> Vec<MenuEntry> {
    use MenuAction as A;
    if !super::refs_panel::is_branch(tip) {
        return entries;
    }
    let name = &tip.name;
    let mut added = vec![MenuEntry::Separator];
    // HEAD shows the checked-out branch: it cannot be muted.
    if filter.is_muted(name) {
        added.push(item(format!("Unmute {name}"), A::MuteBranch(name.clone())));
    } else if !current {
        added.push(item(format!("Mute {name}"), A::MuteBranch(name.clone())));
    }
    added.push(if filter.is_solo(name) {
        item(format!("Unsolo {name}"), A::SoloBranch(name.clone()))
    } else {
        item(format!("Solo {name}"), A::SoloBranch(name.clone()))
    });
    let at = entries
        .iter()
        .rposition(|e| matches!(e, MenuEntry::Separator))
        .unwrap_or(entries.len());
    entries.splice(at..at, added);
    entries
}

/// `entries` with the entries starting with each word of [`GROUPS`]
/// gathered in a submenu where the first of them was, when there are
/// several; a lone one stays as it is.
fn grouped(entries: Vec<MenuEntry>) -> Vec<MenuEntry> {
    let group_of = |entry: &MenuEntry| match entry {
        MenuEntry::Item { label, .. } => GROUPS.iter().position(|w| {
            label
                .strip_prefix(w)
                .is_some_and(|rest| rest.starts_with(' '))
        }),
        _ => None,
    };
    let mut counts = [0usize; GROUPS.len()];
    for g in entries.iter().filter_map(group_of) {
        counts[g] += 1;
    }
    let mut out: Vec<MenuEntry> = Vec::with_capacity(entries.len());
    // Where each group's submenu is in `out`, once placed.
    let mut placed: [Option<usize>; GROUPS.len()] = [None; GROUPS.len()];
    for entry in entries {
        let Some(g) = group_of(&entry).filter(|&g| counts[g] > 1) else {
            out.push(entry);
            continue;
        };
        let at = *placed[g].get_or_insert_with(|| {
            out.push(MenuEntry::Submenu {
                label: GROUPS[g].to_owned(),
                entries: Vec::new(),
                danger: true,
            });
            out.len() - 1
        });
        if let MenuEntry::Submenu {
            entries, danger, ..
        } = &mut out[at]
        {
            *danger &= matches!(entry, MenuEntry::Item { danger: true, .. });
            entries.push(entry);
        }
    }
    out
}

fn item(label: impl Into<String>, action: MenuAction) -> MenuEntry {
    MenuEntry::Item {
        label: label.into(),
        action,
        danger: false,
        checked: None,
    }
}

fn danger(label: impl Into<String>, action: MenuAction) -> MenuEntry {
    MenuEntry::Item {
        label: label.into(),
        action,
        danger: true,
        checked: None,
    }
}

/// The entries of the menu on `target`. `current`: the checked-out branch;
/// `local`: the local branch of this name, if any.
fn menu_entries(
    target: &MenuTarget,
    current: Option<&str>,
    local: impl Fn(&str) -> Option<LocalCounterpart>,
) -> Vec<MenuEntry> {
    match target {
        MenuTarget::Commit {
            oid,
            refs,
            focus: None,
        } => commit_entries(*oid, refs, current),
        MenuTarget::Commit {
            oid,
            refs,
            focus: Some(tip),
        } => badge_entries(*oid, refs, tip, current, local),
        MenuTarget::Commits(oids) => commits_entries(oids),
        MenuTarget::Ref(tip) => ref_entries(tip, current, local),
        MenuTarget::Stash(oid) => stash_entries(*oid),
        MenuTarget::StashFile(oid, paths) => stash_file_entries(*oid, paths),
        MenuTarget::Drop { source, target } => drop_entries(source, target, current),
        MenuTarget::Submodule(sub) => submodule_entries(sub),
        MenuTarget::Columns(hidden) => column_entries(hidden),
        MenuTarget::Remotes => vec![item(
            "Change remote URL…",
            MenuAction::ChangeRemoteUrl(None),
        )],
    }
}

/// The menu of the graph header: each optional column, ticked when shown.
fn column_entries(hidden: &[GraphColumn]) -> Vec<MenuEntry> {
    GraphColumn::ALL
        .into_iter()
        .map(|c| MenuEntry::Item {
            label: c.label().into(),
            action: MenuAction::ToggleColumn(c),
            danger: false,
            checked: Some(!hidden.contains(&c)),
        })
        .collect()
}

/// The menu of commit `oid`, which `refs` point at.
fn commit_entries(oid: Oid, refs: &[RefTip], current: Option<&str>) -> Vec<MenuEntry> {
    use MenuAction as A;
    let onto = current.unwrap_or("HEAD");
    let mut out = vec![
        item("New branch here…", A::Name(NameForm::Branch(Some(oid)))),
        item("New tag here…", A::Name(NameForm::Tag(oid))),
    ];
    if refs.iter().any(|r| r.kind == RefKind::Head) {
        out.push(item("Release from here…", A::NewRelease));
    }
    out.push(item("Use as release template", A::UseAsTemplate(oid)));
    out.extend([
        item(
            "Checkout (detached)",
            A::Checkout(CheckoutTarget::Detached(oid)),
        ),
        MenuEntry::Separator,
        item("Cherry-pick", A::CherryPick(vec![oid])),
        item("Revert", A::Revert(oid)),
    ]);
    // Squashes rewrite the current branch: offered on any commit, refused
    // (with the reason) off its first-parent history.
    out.push(item(
        "Squash into parent…",
        A::Squash(SquashRange::IntoParent(oid)),
    ));
    if !refs.iter().any(|r| r.kind == RefKind::Head) {
        out.push(item(
            format!("Squash from here to {onto}…"),
            A::Squash(SquashRange::UpToHead(oid)),
        ));
        // The plain rebase is left out of the menu when the commit is in
        // the current branch's history, where it would do nothing
        // (`without_noop_rebases`).
        out.push(item(
            format!("Rebase {onto} onto this commit"),
            A::Rebase(oid.to_hex()),
        ));
        out.push(item(
            format!("Rebase {onto} onto this commit (interactive)…"),
            A::InteractiveRebase(oid.to_hex()),
        ));
    }
    out.extend([
        item(
            format!("Reset {onto} here (soft)"),
            A::Reset(oid, ResetMode::Soft),
        ),
        item(
            format!("Reset {onto} here (mixed)"),
            A::Reset(oid, ResetMode::Mixed),
        ),
        danger(
            format!("Reset {onto} here (hard)…"),
            A::Reset(oid, ResetMode::Hard),
        ),
    ]);
    let deletes: Vec<MenuEntry> = refs
        .iter()
        .filter_map(|r| match r.kind {
            RefKind::LocalBranch if Some(r.name.as_str()) != current => Some(danger(
                format!("Delete branch {}", r.name),
                A::DeleteBranch(r.name.clone(), DeleteMode::Safe),
            )),
            RefKind::Tag => Some(danger(
                format!("Delete tag {}", r.name),
                A::DeleteTag(r.name.clone()),
            )),
            _ => None,
        })
        .collect();
    if !deletes.is_empty() {
        out.push(MenuEntry::Separator);
        out.extend(deletes);
    }
    out.push(MenuEntry::Separator);
    out.push(item("Copy commit id", A::Copy(oid.to_hex())));
    out
}

/// The menu of badge `tip` on commit `oid`, which `refs` point at: the
/// ref's own actions, then the commit's, without repeating an action, and
/// the copy entries last.
fn badge_entries(
    oid: Oid,
    refs: &[RefTip],
    tip: &RefTip,
    current: Option<&str>,
    local: impl Fn(&str) -> Option<LocalCounterpart>,
) -> Vec<MenuEntry> {
    let is_copy = |e: &MenuEntry| {
        matches!(
            e,
            MenuEntry::Item {
                action: MenuAction::Copy(_),
                ..
            }
        )
    };
    // The badge's ref is deleted from its own section.
    let others: Vec<RefTip> = refs.iter().filter(|r| *r != tip).cloned().collect();
    // The badge's rebases onto its branch stand for the commit's.
    let rebases_onto_branch = matches!(tip.kind, RefKind::LocalBranch | RefKind::RemoteBranch);
    let commit: Vec<MenuEntry> = commit_entries(oid, &others, current)
        .into_iter()
        .filter(|e| {
            !(rebases_onto_branch
                && matches!(
                    e,
                    MenuEntry::Item {
                        action: MenuAction::Rebase(_) | MenuAction::InteractiveRebase(_),
                        ..
                    }
                ))
        })
        .collect();
    let in_commit = |e: &MenuEntry| match e {
        MenuEntry::Item { action, .. } => commit.iter().any(|c| match c {
            MenuEntry::Item { action: a, .. } => a == action,
            MenuEntry::Separator | MenuEntry::Submenu { .. } => false,
        }),
        MenuEntry::Separator | MenuEntry::Submenu { .. } => false,
    };
    let reference = ref_entries(tip, current, local);
    let (copies, reference): (Vec<_>, Vec<_>) = reference
        .into_iter()
        .filter(|e| !in_commit(e))
        .partition(is_copy);
    let (commit_copies, commit): (Vec<_>, Vec<_>) = commit.into_iter().partition(is_copy);
    let mut out = reference;
    out.push(MenuEntry::Separator);
    out.extend(commit);
    out.push(MenuEntry::Separator);
    out.extend(copies);
    out.extend(commit_copies);
    tidy_separators(out)
}

/// `entries` without leading, trailing or doubled separators.
fn tidy_separators(entries: Vec<MenuEntry>) -> Vec<MenuEntry> {
    let mut out: Vec<MenuEntry> = Vec::with_capacity(entries.len());
    for e in entries {
        let separator = e == MenuEntry::Separator;
        if separator && out.last().is_none_or(|l| *l == MenuEntry::Separator) {
            continue;
        }
        out.push(e);
    }
    if out.last() == Some(&MenuEntry::Separator) {
        out.pop();
    }
    out
}

/// The menu of several selected commits, newest first.
fn commits_entries(oids: &[Oid]) -> Vec<MenuEntry> {
    use MenuAction as A;
    let ids: Vec<String> = oids.iter().map(Oid::to_hex).collect();
    vec![
        item(
            format!("Cherry-pick {} commits", oids.len()),
            A::CherryPick(oids.iter().rev().copied().collect()),
        ),
        item(
            format!("Squash {} commits…", oids.len()),
            A::Squash(SquashRange::Selected(oids.to_vec())),
        ),
        MenuEntry::Separator,
        item("Copy commit ids", A::Copy(ids.join(" "))),
    ]
}

/// The checkouts offered for a remote branch whose local counterpart
/// tracks another branch (`fork/main` while `main` tracks `origin/main`):
/// that local branch (unless checked out), the remote one detached, or a new
/// branch tracking it. None for any other ref.
fn diverted_checkouts(
    tip: &RefTip,
    current: Option<&str>,
    local: impl Fn(&str) -> Option<LocalCounterpart>,
) -> Vec<MenuEntry> {
    use MenuAction as A;
    let Some((branch, upstream)) = CheckoutTarget::diverted(tip, local) else {
        return Vec::new();
    };
    let name = &tip.name;
    let mut out = Vec::new();
    if current != Some(branch.as_str()) {
        out.push(item(
            format!("Checkout {branch} (tracks {upstream})"),
            A::Checkout(CheckoutTarget::Branch(branch)),
        ));
    }
    out.push(item(
        format!("Checkout {name} (detached)"),
        A::Checkout(CheckoutTarget::Detached(tip.target)),
    ));
    out.push(item(
        format!("New branch tracking {name}…"),
        A::Name(NameForm::Tracking(name.clone())),
    ));
    out
}

/// The menu of a branch or tag.
fn ref_entries(
    tip: &RefTip,
    current: Option<&str>,
    local: impl Fn(&str) -> Option<LocalCounterpart>,
) -> Vec<MenuEntry> {
    use MenuAction as A;
    let mut out = Vec::new();
    let name = &tip.name;
    let is_current = tip.kind == RefKind::LocalBranch && Some(name.as_str()) == current;
    if !is_current && let Some(t) = CheckoutTarget::for_ref(tip, &local) {
        out.push(item(format!("Checkout {name}"), A::Checkout(t)));
    }
    out.extend(diverted_checkouts(tip, current, &local));
    if matches!(tip.kind, RefKind::LocalBranch | RefKind::RemoteBranch) && !is_current {
        let into = current.unwrap_or("HEAD");
        out.push(item(
            format!("Merge {name} into {into}"),
            A::Merge(name.clone()),
        ));
        out.push(item(
            format!("Rebase {into} onto {name}"),
            A::Rebase(name.clone()),
        ));
        out.push(item(
            format!("Rebase {into} onto {name} (interactive)…"),
            A::InteractiveRebase(name.clone()),
        ));
    }
    if matches!(
        tip.kind,
        RefKind::LocalBranch | RefKind::RemoteBranch | RefKind::Tag
    ) && !is_current
    {
        out.push(item(
            format!("Cherry-pick tip of {name}"),
            A::CherryPick(vec![tip.target]),
        ));
    }
    out.push(item(
        format!("New branch from {name}…"),
        A::Name(NameForm::Branch(Some(tip.target))),
    ));
    match tip.kind {
        RefKind::LocalBranch => {
            out.push(item("Rename…", A::Name(NameForm::Rename(name.clone()))));
            let upstream = local(name).and_then(|l| l.upstream);
            out.push(MenuEntry::Separator);
            out.extend(branch_deletes(
                (!is_current).then_some(name.as_str()),
                upstream.as_deref(),
            ));
        }
        RefKind::RemoteBranch => {
            out.push(item(
                "Change remote URL…",
                A::ChangeRemoteUrl(Some(name.clone())),
            ));
            // The local branch tracking it, when it is named after it.
            let short = name.split_once('/').map_or(name.as_str(), |(_, b)| b);
            let tracking = local(short)
                .is_some_and(|l| l.upstream.as_deref() == Some(name.as_str()))
                && Some(short) != current;
            out.push(MenuEntry::Separator);
            out.extend(branch_deletes(tracking.then_some(short), Some(name)));
        }
        RefKind::Tag => {
            out.push(item(format!("Push {name}"), A::PushTag(name.clone())));
            out.push(MenuEntry::Separator);
            out.push(danger(format!("Delete {name}"), A::DeleteTag(name.clone())));
            out.push(danger(
                format!("Delete {name} on the remote…"),
                A::DeleteRemoteTag(name.clone()),
            ));
        }
        RefKind::Head | RefKind::Stash | RefKind::Reflog => {}
    }
    out.push(MenuEntry::Separator);
    out.push(item("Copy name", A::Copy(name.clone())));
    out
}

/// The deletes of a branch: local branch `local` (unless checked out),
/// its upstream `remote` on the remote, and both at once; next to one
/// another, in the Delete submenu.
fn branch_deletes(local: Option<&str>, remote: Option<&str>) -> Vec<MenuEntry> {
    use MenuAction as A;
    let mut out = Vec::new();
    if let Some(l) = local {
        out.push(danger(
            format!("Delete {l}"),
            A::DeleteBranch(l.to_owned(), DeleteMode::Safe),
        ));
        out.push(danger(
            format!("Delete {l} (force)…"),
            A::DeleteBranch(l.to_owned(), DeleteMode::Force),
        ));
    }
    if let Some(r) = remote {
        out.push(danger(
            format!("Delete {r} on the remote…"),
            A::DeleteRemoteBranch(r.to_owned()),
        ));
    }
    if let (Some(l), Some(r)) = (local, remote) {
        out.push(danger(
            format!("Delete {l} and {r} on the remote…"),
            A::DeleteBranchAndRemote {
                local: l.to_owned(),
                remote: r.to_owned(),
            },
        ));
    }
    out
}

/// The menu of the stash with commit id `oid`.
fn stash_entries(oid: Oid) -> Vec<MenuEntry> {
    use MenuAction as A;
    vec![
        item("Apply", A::Stash(oid, Some(StashApplyMode::Keep))),
        item("Pop", A::Stash(oid, Some(StashApplyMode::Pop))),
        danger("Drop", A::Stash(oid, None)),
    ]
}

/// The menu of a file of the stash with commit id `oid`.
fn stash_file_entries(oid: Oid, paths: &[String]) -> Vec<MenuEntry> {
    let file = |mode| MenuAction::StashFile(oid, paths.to_vec(), mode);
    vec![
        item("Apply this file", file(StashApplyMode::Keep)),
        item("Pop this file", file(StashApplyMode::Pop)),
    ]
}

/// The menu of a submodule.
fn submodule_entries(sub: &SubmoduleInfo) -> Vec<MenuEntry> {
    use MenuAction as A;
    let mut out = Vec::new();
    let name = sub.name.clone();
    if sub.initialized {
        out.push(item("Open", A::OpenSubmodule(sub.path.clone())));
        let label = if sub.is_out_of_sync() {
            "Update to the pinned commit"
        } else {
            "Update"
        };
        out.push(item(label, A::UpdateSubmodule { name, init: false }));
    } else {
        out.push(item("Initialize", A::UpdateSubmodule { name, init: true }));
    }
    out.push(MenuEntry::Separator);
    out.push(item("Copy path", A::Copy(sub.name.clone())));
    out.push(MenuEntry::Separator);
    out.push(danger(
        "Remove submodule…",
        A::RemoveSubmodule(sub.name.clone()),
    ));
    out
}

/// The actions offered when branch `source` is dropped on branch
/// `target`: merge `source` into `target` (when `target` is local) and
/// rebase `source` onto `target` (when `source` is local). A branch other
/// than `current` is checked out first.
fn drop_entries(source: &RefTip, target: &RefTip, current: Option<&str>) -> Vec<MenuEntry> {
    use MenuAction as A;
    let mut out = Vec::new();
    if source == target {
        return out;
    }
    let (s, t) = (&source.name, &target.name);
    if target.kind == RefKind::LocalBranch {
        out.push(if Some(t.as_str()) == current {
            item(format!("Merge {s} into {t}"), A::Merge(s.clone()))
        } else {
            item(
                format!("Checkout {t} and merge {s} into it"),
                A::MergeInto {
                    rev: s.clone(),
                    into: t.clone(),
                },
            )
        });
    }
    if source.kind == RefKind::LocalBranch {
        if Some(s.as_str()) == current {
            out.push(item(format!("Rebase {s} onto {t}"), A::Rebase(t.clone())));
            out.push(item(
                format!("Rebase {s} onto {t} (interactive)…"),
                A::InteractiveRebase(t.clone()),
            ));
        } else {
            out.push(item(
                format!("Checkout {s} and rebase it onto {t}"),
                A::RebaseBranch {
                    branch: s.clone(),
                    onto: t.clone(),
                },
            ));
        }
    }
    out
}

/// `entries` adjusted for worktrees (spec §10, WORKTREES.md §7): a branch
/// checked out in another worktree opens it instead of being checked out,
/// is removed with its worktree instead of deleted, and is never checked
/// out to merge or rebase; branches and commits offer a new worktree.
fn with_worktrees(
    target: &MenuTarget,
    entries: Vec<MenuEntry>,
    elsewhere: &super::worktrees::Elsewhere,
    current: Option<&str>,
) -> Vec<MenuEntry> {
    use MenuAction as A;
    let place = |b: &str| elsewhere.get(b);
    let open_or_say = |label: String, b: &str| {
        let (id, path) = place(b)?;
        Some(match id {
            Some(id) => item(
                format!("{label} — checked out in {}: open it", path.display()),
                A::OpenWorktree(*id),
            ),
            None => item(
                format!("{label} — checked out in {}", path.display()),
                A::Copy(path.display().to_string()),
            ),
        })
    };
    let mut removed_once = false;
    let mut out: Vec<MenuEntry> = Vec::with_capacity(entries.len() + 1);
    for entry in entries {
        let MenuEntry::Item { label, action, .. } = &entry else {
            out.push(entry);
            continue;
        };
        let replaced = match action {
            A::Checkout(CheckoutTarget::Branch(b)) => place(b).map(|(id, path)| match id {
                Some(id) => item(format!("Open the worktree of {b}"), A::OpenWorktree(*id)),
                None => item(
                    format!("{b} is checked out in {}", path.display()),
                    A::Copy(path.display().to_string()),
                ),
            }),
            A::Checkout(CheckoutTarget::TrackRemote(r)) => {
                let b = r.split_once('/').map_or(r.as_str(), |(_, b)| b);
                place(b).and_then(|(id, _)| {
                    id.map(|id| item(format!("Open the worktree of {b}"), A::OpenWorktree(id)))
                })
            }
            // Removed with its worktree instead.
            A::DeleteBranchAndRemote { local: b, .. } if place(b).is_some() => continue,
            A::DeleteBranch(b, _) => match place(b) {
                Some((Some(id), _)) if !removed_once => {
                    removed_once = true;
                    Some(danger(
                        format!("Remove the worktree of {b}…"),
                        A::RemoveWorktree(*id),
                    ))
                }
                Some(_) => continue,
                None => None,
            },
            A::MergeInto { into: b, .. } | A::RebaseBranch { branch: b, .. } => {
                open_or_say(label.clone(), b)
            }
            _ => None,
        };
        out.push(replaced.unwrap_or(entry));
    }
    let new = new_worktree_entry(target, elsewhere, current);
    if let Some(new) = new {
        let at = usize::from(!out.is_empty());
        out.insert(at, new);
    }
    out
}

/// "Check out in new worktree…" on a branch (not one checked out here or
/// elsewhere), "New worktree here…" on a tag or a commit.
fn new_worktree_entry(
    target: &MenuTarget,
    elsewhere: &super::worktrees::Elsewhere,
    current: Option<&str>,
) -> Option<MenuEntry> {
    use MenuAction as A;
    let place = |b: &str| elsewhere.get(b);
    match target {
        MenuTarget::Ref(tip)
        | MenuTarget::Commit {
            focus: Some(tip), ..
        } => match tip.kind {
            RefKind::LocalBranch
                if Some(tip.name.as_str()) != current && place(&tip.name).is_none() =>
            {
                Some(item(
                    "Check out in new worktree…",
                    A::NewWorktree(WorktreeStart {
                        branch: Some(tip.name.clone()),
                        ..WorktreeStart::default()
                    }),
                ))
            }
            RefKind::RemoteBranch => Some(item(
                "Check out in new worktree…",
                A::NewWorktree(WorktreeStart {
                    branch: Some(tip.name.clone()),
                    ..WorktreeStart::default()
                }),
            )),
            RefKind::Tag => Some(item(
                "New worktree here…",
                A::NewWorktree(WorktreeStart {
                    base: Some(tip.name.clone()),
                    ..WorktreeStart::default()
                }),
            )),
            _ => None,
        },
        MenuTarget::Commit {
            oid, focus: None, ..
        } => Some(item(
            "New worktree here…",
            A::NewWorktree(WorktreeStart {
                base: Some(oid.to_hex()),
                ..WorktreeStart::default()
            }),
        )),
        _ => None,
    }
}

/// Whether `git branch -d` failed because the branch is not merged. Git's
/// message may be translated; its hint names `git branch -D` in any locale.
pub(super) fn is_not_merged(e: &OpError) -> bool {
    matches!(
        e,
        OpError::Git(archipel_model::GitError::CommandFailed { stderr, .. })
            if stderr.contains("not fully merged") || stderr.contains("branch -D")
    )
}

impl RepoView {
    /// Whether commit `oid`, the selected one, is `HEAD` or one of its
    /// ancestors, read from the graph; `None` when not known (another
    /// commit, `HEAD` not found yet, the graph still loading).
    fn in_head_history(&self, oid: Oid) -> Option<bool> {
        let (row, _) = self
            .selected
            .and_then(super::Selected::placed)
            .filter(|(_, o)| *o == oid)?;
        let head = self.head_link.as_ref()?.row;
        if row < head {
            // Newer than HEAD: never one of its ancestors.
            return Some(false);
        }
        let graph = self.graph.as_ref()?;
        let reached = super::lock(graph).reachable_rows(head, row).ok()??;
        Some(reached.last() == Some(&row))
    }

    /// Opens the right-click menu on `target` at `position`.
    pub(super) fn open_menu(
        &mut self,
        target: MenuTarget,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.menu_in_head = match &target {
            MenuTarget::Commit { oid, .. } => self.in_head_history(*oid),
            _ => None,
        };
        self.menu = Some((target, position));
        self.menu_open_group = None;
        self.menu_sub_hovered = false;
        cx.notify();
    }

    /// Runs a menu action, asking first when it is destructive.
    pub(super) fn choose(
        &mut self,
        action: MenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.menu = None;
        if let Some(question) = action.confirmation() {
            self.confirm = Some(Confirm { question, action });
            self.prompt_focus.focus(window, cx);
            cx.notify();
        } else {
            self.perform(action, window, cx);
        }
    }

    #[allow(clippy::too_many_lines)] // one arm per menu action
    pub(super) fn perform(
        &mut self,
        action: MenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            MenuAction::Name(form) => self.open_name_form(Some(form), window, cx),
            MenuAction::Checkout(target) => self.checkout(target, cx),
            MenuAction::CherryPick(oids) => self.cherry_pick(oids, cx),
            MenuAction::Revert(oid) => {
                self.run(
                    format!("Revert {}", oid.short(SHORT_OID)),
                    cx,
                    move |a, p, _| a.revert(p, oid),
                );
            }
            MenuAction::Squash(range) => self.start_squash(range, window, cx),
            MenuAction::InteractiveRebase(onto) => self.start_rebase(onto, window, cx),
            MenuAction::Reset(oid, mode) => {
                self.run(
                    format!("Reset to {}", oid.short(SHORT_OID)),
                    cx,
                    move |a, p, _| a.reset(p, &oid.to_hex(), mode),
                );
            }
            MenuAction::ResetToRemote {
                branch,
                remote,
                target,
            } => {
                if self.guard_checkout(&CheckoutTarget::Branch(branch.clone()), cx) {
                    return;
                }
                self.run_noted(
                    OpClass::Write,
                    format!("Reset {branch} to {remote}"),
                    cx,
                    Box::new(move |a, p, _| {
                        a.reset_branch_to(p, &branch, target).map(|o| o.note())
                    }),
                );
            }
            MenuAction::Merge(rev) => {
                self.run(format!("Merge {rev}"), cx, move |a, p, _| {
                    a.merge(p, &rev, MergeMode::Auto)
                });
            }
            MenuAction::Rebase(onto) => {
                let shown =
                    Oid::from_hex(&onto).map_or_else(|_| onto.clone(), |o| o.short(SHORT_OID));
                self.run(format!("Rebase onto {shown}"), cx, move |a, p, _| {
                    a.rebase(p, &onto)
                });
            }
            MenuAction::MergeInto { rev, into } => {
                self.run(format!("Merge {rev} into {into}"), cx, move |a, p, _| {
                    a.checkout(p, &CheckoutTarget::Branch(into), None)?;
                    a.merge(p, &rev, MergeMode::Auto)
                });
            }
            MenuAction::RebaseBranch { branch, onto } => {
                self.run(
                    format!("Rebase {branch} onto {onto}"),
                    cx,
                    move |a, p, _| {
                        a.checkout(p, &CheckoutTarget::Branch(branch), None)?;
                        a.rebase(p, &onto)
                    },
                );
            }
            MenuAction::DeleteBranch(name, DeleteMode::Safe) => {
                self.delete_branch_safe(name, window, cx);
            }
            MenuAction::DeleteBranch(name, mode) => {
                self.run(format!("Delete branch {name}"), cx, move |a, p, _| {
                    a.delete_branch(p, &name, mode, None)
                });
            }
            MenuAction::DeleteRemoteBranch(name) => {
                self.run_as(
                    OpClass::Network,
                    format!("Delete {name}"),
                    cx,
                    move |a, p, op| a.delete_remote_branch(p, &name, op, op.cancel()),
                );
            }
            MenuAction::DeleteBranchAndRemote { local, remote } => {
                // The local branch first: Undo brings it back; then the
                // remote one, which nothing brings back.
                self.run_as(
                    OpClass::Network,
                    format!("Delete {local} and {remote}"),
                    cx,
                    move |a, p, op| {
                        a.delete_branch(p, &local, DeleteMode::Force, None)?;
                        a.delete_remote_branch(p, &remote, op, op.cancel())
                    },
                );
            }
            MenuAction::MuteBranch(name) => self.toggle_branch_filter(&name, false, cx),
            MenuAction::SoloBranch(name) => self.toggle_branch_filter(&name, true, cx),
            MenuAction::DeleteTag(name) => {
                self.run(format!("Delete tag {name}"), cx, move |a, p, _| {
                    a.delete_tag(p, &name)
                });
            }
            MenuAction::PushTag(name) => {
                self.run_as(
                    OpClass::Network,
                    format!("Push tag {name}"),
                    cx,
                    move |a, p, op| {
                        let remotes = a.ports().remotes.remotes(p)?;
                        let remote = pick_remote(&remotes, None).ok_or_else(|| {
                            OpError::Refused("the repository has no remote".into())
                        })?;
                        a.push_tag(p, &remote.name, &name, op, op.cancel())
                    },
                );
            }
            MenuAction::DeleteRemoteTag(name) => {
                self.run_as(
                    OpClass::Network,
                    format!("Delete tag {name} on the remote"),
                    cx,
                    move |a, p, op| {
                        let remotes = a.ports().remotes.remotes(p)?;
                        let remote = pick_remote(&remotes, None).ok_or_else(|| {
                            OpError::Refused("the repository has no remote".into())
                        })?;
                        a.delete_remote_tag(p, &remote.name, &name, op, op.cancel())
                    },
                );
            }
            MenuAction::Stash(oid, mode) => self.stash_op(oid, mode, cx),
            MenuAction::StashFile(oid, paths, mode) => self.stash_file_op(oid, paths, mode, cx),
            MenuAction::OpenSubmodule(path) => {
                if let Err(e) = self
                    .core
                    .dispatch(archipel_app::Command::OpenSubmodule(path))
                {
                    self.status = Some(e.to_string());
                    cx.notify();
                }
            }
            MenuAction::UpdateSubmodule { name, init } => {
                let command = archipel_app::Command::UpdateSubmodules {
                    parent: self.path.clone(),
                    paths: vec![name],
                    init,
                    recursive: false,
                };
                if let Err(e) = self.core.dispatch(command) {
                    self.status = Some(e.to_string());
                    cx.notify();
                }
            }
            MenuAction::RemoveSubmodule(path) => {
                let command = archipel_app::Command::RemoveSubmodule {
                    parent: self.path.clone(),
                    path,
                };
                if let Err(e) = self.core.dispatch(command) {
                    self.status = Some(e.to_string());
                    cx.notify();
                }
            }
            MenuAction::Copy(text) => {
                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                self.status = Some(format!("Copied {text}"));
                cx.notify();
            }
            MenuAction::ToggleColumn(column) => {
                self.core
                    .update_ui_state(|ui| ui.toggle_graph_column(column));
                cx.notify();
            }
            MenuAction::OpenWorktree(id) => cx.emit(StagingEvent::OpenRepo(id)),
            MenuAction::NewWorktree(start) => {
                cx.emit(StagingEvent::NewWorktree(self.path.id(), start));
            }
            MenuAction::RemoveWorktree(id) => cx.emit(StagingEvent::RemoveWorktree(id)),
            MenuAction::NewRelease => cx.emit(StagingEvent::NewRelease(self.path.id())),
            MenuAction::UseAsTemplate(oid) => self.use_as_template(oid, window, cx),
            MenuAction::ChangeRemoteUrl(branch) => {
                cx.emit(StagingEvent::ChangeRemoteUrl(self.path.id(), branch));
            }
        }
    }

    /// The open right-click menu.
    pub(super) fn render_menu(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (target, position) = self.menu.as_ref()?;
        let position = *position;
        let entries = menu_entries(target, self.current_branch(), |b| self.local(b));
        let entries = without_noop_rebases(entries, self.menu_in_head);
        let entries = match target {
            MenuTarget::Ref(tip)
            | MenuTarget::Commit {
                focus: Some(tip), ..
            } => {
                let current = self.current_branch() == Some(tip.name.as_str());
                with_filter_entries(entries, tip, current, &self.branch_filter())
            }
            _ => entries,
        };
        let entries = with_worktrees(
            target,
            entries,
            &self.worktree_branches,
            self.current_branch(),
        );
        let open = self.menu_open_group;
        let rows: Vec<AnyElement> = grouped(entries)
            .into_iter()
            .enumerate()
            .map(|(i, entry)| match entry {
                MenuEntry::Submenu {
                    label,
                    entries,
                    danger,
                } => render_submenu(i, label, entries, danger, open == Some(i), cx),
                entry => render_entry(("repo-menu", i), entry, true, cx),
            })
            .collect();
        let menu = context_menu(cx)
            .on_mouse_down_out(cx.listener(|v, _, _, cx| {
                // The open submenu is beside the menu, outside its bounds.
                if v.menu_open_group.is_some() && v.menu_sub_hovered {
                    return;
                }
                v.menu = None;
                cx.notify();
            }))
            .children(rows);
        Some(popup_at(position, menu).into_any_element())
    }
}

/// An entry of the right-click menu: an action, or a rule. Hovering an
/// action of the menu itself (`top`) closes the open submenu.
fn render_entry(
    id: impl Into<ElementId>,
    entry: MenuEntry,
    top: bool,
    cx: &mut Context<RepoView>,
) -> AnyElement {
    let MenuEntry::Item {
        label,
        action,
        danger,
        checked,
    } = entry
    else {
        // A rule (submenus hold no submenu).
        return menu_separator(cx).into_any_element();
    };
    match checked {
        Some(on) => check_menu_item(id, label, on, cx),
        None => menu_item(id, label, danger, cx),
    }
    .on_click(cx.listener(move |v, _, window, cx| {
        v.choose(action.clone(), window, cx);
    }))
    .when(top, |d| {
        d.on_hover(cx.listener(|v, hovered: &bool, _, cx| {
            if *hovered && v.menu_open_group.is_some() {
                v.menu_open_group = None;
                cx.notify();
            }
        }))
    })
    .into_any_element()
}

/// Row `i` of the right-click menu holding `entries` under `label`: they
/// show beside it while it is `open`, which hovering or clicking it does.
fn render_submenu(
    i: usize,
    label: String,
    entries: Vec<MenuEntry>,
    danger: bool,
    open: bool,
    cx: &mut Context<RepoView>,
) -> AnyElement {
    let hover = color(cx, T::BgHover);
    let open_it = move |v: &mut RepoView, cx: &mut Context<RepoView>| {
        if v.menu_open_group != Some(i) {
            v.menu_open_group = Some(i);
            cx.notify();
        }
    };
    let row = div()
        .id(("repo-menu", i))
        .relative()
        .px_3()
        .py_1()
        .flex()
        .justify_between()
        .gap_4()
        .cursor_pointer()
        .when(open, |d| d.bg(hover))
        .hover(move |s| s.bg(hover))
        .on_hover(cx.listener(move |v, hovered: &bool, _, cx| {
            if *hovered {
                open_it(v, cx);
            }
        }))
        .on_click(cx.listener(move |v, _, _, cx| open_it(v, cx)))
        .when(danger, |d| d.text_color(color(cx, T::StatusError)))
        .child(label)
        .child(div().text_color(color(cx, T::FgMuted)).child("▸"));
    if !open {
        return row.into_any_element();
    }
    let items: Vec<AnyElement> = entries
        .into_iter()
        .enumerate()
        .map(|(j, e)| {
            render_entry(
                SharedString::from(format!("repo-sub-{i}-{j}")),
                e,
                false,
                cx,
            )
        })
        .collect();
    row.child(
        div().absolute().left_full().top(px(-5.0)).child(
            // On the menu frame itself: it occludes what is behind it,
            // its own parent included.
            context_menu(cx)
                .id(("repo-submenu", i))
                .on_hover(cx.listener(|v, hovered: &bool, _, cx| {
                    v.menu_sub_hovered = *hovered;
                    cx.notify();
                }))
                .children(items),
        ),
    )
    .into_any_element()
}

impl RepoView {
    /// Learns the release's bump rules from `commit` and says how it went.
    fn use_as_template(&mut self, commit: Oid, window: &mut Window, cx: &mut Context<Self>) {
        let (core, repo) = (self.core.clone(), self.path.id());
        let handle = self
            .core
            .scheduler()
            .runtime()
            .spawn(async move { core.use_release_template(repo, commit).await });
        self.status = Some(format!(
            "Learning the release template from {}…",
            commit.short(7)
        ));
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = handle.await;
            let _ = this.update(cx, |v, cx| {
                v.status = Some(match result {
                    Ok(Ok(l)) => {
                        let uncovered = if l.unmatched.is_empty() {
                            String::new()
                        } else {
                            format!(
                                "; {} file(s) changed in ways no rule covers",
                                l.unmatched.len()
                            )
                        };
                        format!(
                            "Release template: {} rules learned from {} ({} → {}){uncovered}",
                            l.rules.len(),
                            l.from,
                            l.old,
                            l.new
                        )
                    }
                    Ok(Err(e)) => e.to_string(),
                    Err(e) => e.to_string(),
                });
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unmerged_branch_refusal_is_recognized() {
        let failed = |stderr: &str| {
            OpError::Git(archipel_model::GitError::CommandFailed {
                command: "git branch -d feat".into(),
                exit_code: Some(1),
                stderr: stderr.into(),
            })
        };
        assert!(is_not_merged(&failed(
            "error: the branch 'feat' is not fully merged\nhint: If you are sure you want \
             to delete it, run 'git branch -D feat'"
        )));
        assert!(is_not_merged(&failed(
            "erreur : la branche 'feat' n'est pas totalement fusionnée\nastuce : lancez \
             'git branch -D feat'"
        )));
        assert!(!is_not_merged(&failed(
            "error: cannot delete branch 'feat' used by worktree at 'C:/w'"
        )));
    }

    fn tip(name: &str, kind: RefKind) -> RefTip {
        RefTip {
            name: name.into(),
            kind,
            target: Oid::from_bytes(&[1; 20]).unwrap(),
        }
    }

    fn actions(entries: &[MenuEntry]) -> Vec<&MenuAction> {
        entries
            .iter()
            .flat_map(|e| match e {
                MenuEntry::Item { action, .. } => vec![action],
                MenuEntry::Submenu { entries, .. } => actions(entries),
                MenuEntry::Separator => Vec::new(),
            })
            .collect()
    }

    fn labels(entries: &[MenuEntry]) -> Vec<String> {
        entries
            .iter()
            .map(|e| match e {
                MenuEntry::Item { label, .. } => label.clone(),
                MenuEntry::Submenu {
                    label,
                    entries,
                    danger,
                } => {
                    let red = if *danger { " (red)" } else { "" };
                    format!("{label}{red} ▸ [{}]", labels(entries).join(", "))
                }
                MenuEntry::Separator => "—".to_owned(),
            })
            .collect()
    }

    #[test]
    fn entries_starting_alike_share_a_submenu_where_the_first_was() {
        let entry = |label: &str| item(label, MenuAction::Copy(label.to_owned()));
        let entries = vec![
            entry("New branch here…"),
            entry("New tag here…"),
            entry("Checkout (detached)"),
            MenuEntry::Separator,
            entry("Squash into parent…"),
            entry("Rebase main onto this commit"),
            entry("Reset main here (soft)"),
            entry("Reset main here (hard)…"),
            entry("Newsletter"),
        ];
        assert_eq!(
            labels(&grouped(entries)),
            [
                "New ▸ [New branch here…, New tag here…]",
                "Checkout (detached)",
                "—",
                // Alone: left as it is.
                "Squash into parent…",
                "Rebase main onto this commit",
                "Reset ▸ [Reset main here (soft), Reset main here (hard)…]",
                // Not the word "New".
                "Newsletter",
            ]
        );
    }

    #[test]
    fn column_menu_ticks_the_shown_columns() {
        let entries = menu_entries(&MenuTarget::Columns(vec![GraphColumn::Age]), None, |_| {
            Some(LocalCounterpart::default())
        });
        let ticks: Vec<(&str, Option<bool>)> = entries
            .iter()
            .filter_map(|e| match e {
                MenuEntry::Item { label, checked, .. } => Some((label.as_str(), *checked)),
                MenuEntry::Separator | MenuEntry::Submenu { .. } => None,
            })
            .collect();
        assert_eq!(
            ticks,
            [
                ("Author", Some(true)),
                ("Age", Some(false)),
                ("Date", Some(true)),
                ("Commit", Some(true))
            ]
        );
        let toggles: Vec<MenuAction> = GraphColumn::ALL
            .into_iter()
            .map(MenuAction::ToggleColumn)
            .collect();
        assert_eq!(actions(&entries), toggles.iter().collect::<Vec<_>>());
    }

    #[test]
    fn submodule_menu_opens_or_initializes() {
        let sub = |initialized| SubmoduleInfo {
            name: "libs/foo".into(),
            path: RepoPath::new("/repo/libs/foo"),
            initialized,
            pinned: None,
            checked_out: None,
        };
        let entries = menu_entries(&MenuTarget::Submodule(sub(true)), None, |_| {
            Some(LocalCounterpart::default())
        });
        let initialized = actions(&entries);
        assert!(initialized.contains(&&MenuAction::OpenSubmodule(sub(true).path)));
        assert!(initialized.contains(&&MenuAction::UpdateSubmodule {
            name: "libs/foo".into(),
            init: false
        }));
        let entries = menu_entries(&MenuTarget::Submodule(sub(false)), None, |_| {
            Some(LocalCounterpart::default())
        });
        let uninitialized = actions(&entries);
        assert!(
            !uninitialized
                .iter()
                .any(|a| matches!(a, MenuAction::OpenSubmodule(_)))
        );
        assert!(uninitialized.contains(&&MenuAction::UpdateSubmodule {
            name: "libs/foo".into(),
            init: true
        }));
        // Both can be removed, after a confirmation.
        for sub in [sub(true), sub(false)] {
            let entries = menu_entries(&MenuTarget::Submodule(sub), None, |_| {
                Some(LocalCounterpart::default())
            });
            assert!(actions(&entries).contains(&&MenuAction::RemoveSubmodule("libs/foo".into())));
        }
        assert!(
            MenuAction::RemoveSubmodule("libs/foo".into())
                .confirmation()
                .is_some()
        );
    }

    #[test]
    fn commit_menu_offers_deleting_its_refs_but_not_the_current_branch() {
        let oid = Oid::from_bytes(&[2; 20]).unwrap();
        let refs = vec![
            tip("main", RefKind::LocalBranch),
            tip("feat", RefKind::LocalBranch),
            tip("v1", RefKind::Tag),
            tip("origin/main", RefKind::RemoteBranch),
        ];
        let entries = menu_entries(
            &MenuTarget::Commit {
                oid,
                refs,
                focus: None,
            },
            Some("main"),
            |_| Some(LocalCounterpart::default()),
        );
        let actions = actions(&entries);
        assert!(actions.contains(&&MenuAction::Name(NameForm::Branch(Some(oid)))));
        assert!(actions.contains(&&MenuAction::Name(NameForm::Tag(oid))));
        assert!(actions.contains(&&MenuAction::DeleteBranch("feat".into(), DeleteMode::Safe)));
        assert!(actions.contains(&&MenuAction::DeleteTag("v1".into())));
        assert!(!actions.iter().any(|a| matches!(
            a,
            MenuAction::DeleteBranch(n, _) if n == "main"
        )));
        assert!(
            !actions
                .iter()
                .any(|a| matches!(a, MenuAction::DeleteRemoteBranch(_)))
        );
    }

    #[test]
    fn commit_menu_offers_squashing_up_to_head_except_on_head() {
        let oid = Oid::from_bytes(&[4; 20]).unwrap();
        let squashes = |refs: Vec<RefTip>| -> Vec<MenuAction> {
            let entries = menu_entries(
                &MenuTarget::Commit {
                    oid,
                    refs,
                    focus: None,
                },
                Some("main"),
                |_| Some(LocalCounterpart::default()),
            );
            actions(&entries)
                .into_iter()
                .filter(|a| matches!(a, MenuAction::Squash(_)))
                .cloned()
                .collect()
        };
        assert_eq!(
            squashes(Vec::new()),
            [
                MenuAction::Squash(SquashRange::IntoParent(oid)),
                MenuAction::Squash(SquashRange::UpToHead(oid)),
            ]
        );
        assert_eq!(
            squashes(vec![
                tip("HEAD", RefKind::Head),
                tip("main", RefKind::LocalBranch)
            ]),
            [MenuAction::Squash(SquashRange::IntoParent(oid))]
        );
    }

    #[test]
    fn commit_menu_rebases_onto_it_plainly_only_off_the_branch_history() {
        let oid = Oid::from_bytes(&[6; 20]).unwrap();
        let rebases = |refs: Vec<RefTip>, in_head: Option<bool>| {
            let entries = menu_entries(
                &MenuTarget::Commit {
                    oid,
                    refs,
                    focus: None,
                },
                Some("main"),
                |_| Some(LocalCounterpart::default()),
            );
            let entries = without_noop_rebases(entries, in_head);
            actions(&entries)
                .into_iter()
                .filter(|a| matches!(a, MenuAction::Rebase(_) | MenuAction::InteractiveRebase(_)))
                .cloned()
                .collect::<Vec<_>>()
        };
        let both = vec![
            MenuAction::Rebase(oid.to_hex()),
            MenuAction::InteractiveRebase(oid.to_hex()),
        ];
        // Off the current branch's history (or not known yet): both.
        assert_eq!(rebases(Vec::new(), Some(false)), both);
        assert_eq!(rebases(Vec::new(), None), both);
        // In it: a plain rebase would do nothing.
        assert_eq!(
            rebases(Vec::new(), Some(true)),
            [MenuAction::InteractiveRebase(oid.to_hex())]
        );
        // On HEAD itself: none.
        assert!(
            rebases(
                vec![
                    tip("HEAD", RefKind::Head),
                    tip("main", RefKind::LocalBranch)
                ],
                Some(true)
            )
            .is_empty()
        );
    }

    #[test]
    fn several_commits_menu_cherry_picks_and_squashes_them() {
        let oids = vec![
            Oid::from_bytes(&[5; 20]).unwrap(),
            Oid::from_bytes(&[6; 20]).unwrap(),
        ];
        let entries = menu_entries(&MenuTarget::Commits(oids.clone()), Some("main"), |_| {
            Some(LocalCounterpart::default())
        });
        let actions = actions(&entries);
        // Cherry-picked oldest first.
        assert_eq!(actions[0], &MenuAction::CherryPick(vec![oids[1], oids[0]]));
        assert_eq!(actions[1], &MenuAction::Squash(SquashRange::Selected(oids)));
    }

    #[test]
    fn badge_menu_merges_branch_and_commit_actions() {
        let feat = tip("feat", RefKind::LocalBranch);
        let oid = feat.target;
        let refs = vec![feat.clone(), tip("v1", RefKind::Tag)];
        let entries = menu_entries(
            &MenuTarget::Commit {
                oid,
                refs,
                focus: Some(feat),
            },
            Some("main"),
            |_| Some(LocalCounterpart::default()),
        );
        let acts = actions(&entries);
        // Branch actions first.
        assert_eq!(
            acts[0],
            &MenuAction::Checkout(CheckoutTarget::Branch("feat".into()))
        );
        for wanted in [
            MenuAction::Merge("feat".into()),
            MenuAction::Name(NameForm::Rename("feat".into())),
            MenuAction::Name(NameForm::Tag(oid)),
            MenuAction::Squash(SquashRange::IntoParent(oid)),
            MenuAction::Reset(oid, ResetMode::Soft),
            MenuAction::DeleteTag("v1".into()),
            MenuAction::Copy("feat".into()),
            MenuAction::Copy(oid.to_hex()),
        ] {
            assert!(acts.contains(&&wanted), "{wanted:?}");
        }
        // No action twice.
        for (i, a) in acts.iter().enumerate() {
            assert!(!acts[i + 1..].contains(a), "{a:?} repeated");
        }
        // No leading, trailing or doubled separator.
        assert_ne!(entries.first(), Some(&MenuEntry::Separator));
        assert_ne!(entries.last(), Some(&MenuEntry::Separator));
        assert!(
            !entries
                .windows(2)
                .any(|w| w[0] == MenuEntry::Separator && w[1] == MenuEntry::Separator)
        );
    }

    #[test]
    fn current_branch_menu_has_no_checkout_merge_or_delete() {
        let entries = menu_entries(
            &MenuTarget::Ref(tip("main", RefKind::LocalBranch)),
            Some("main"),
            |_| Some(LocalCounterpart::default()),
        );
        for a in actions(&entries) {
            assert!(
                !matches!(
                    a,
                    MenuAction::Checkout(_)
                        | MenuAction::CherryPick(_)
                        | MenuAction::Merge(_)
                        | MenuAction::Rebase(_)
                        | MenuAction::DeleteBranch(..)
                ),
                "{a:?}"
            );
        }
    }

    #[test]
    fn other_branch_menu_checks_out_merges_and_deletes() {
        let entries = menu_entries(
            &MenuTarget::Ref(tip("feat", RefKind::LocalBranch)),
            Some("main"),
            |_| Some(LocalCounterpart::default()),
        );
        let actions = actions(&entries);
        assert!(
            actions.contains(&&MenuAction::Checkout(CheckoutTarget::Branch(
                "feat".into()
            )))
        );
        assert!(actions.contains(&&MenuAction::Merge("feat".into())));
        assert!(actions.contains(&&MenuAction::CherryPick(vec![
            tip("feat", RefKind::LocalBranch).target
        ])));
        assert!(actions.contains(&&MenuAction::Name(NameForm::Rename("feat".into()))));
        assert!(actions.contains(&&MenuAction::DeleteBranch("feat".into(), DeleteMode::Force)));
    }

    #[test]
    fn dropping_a_branch_offers_merge_and_rebase() {
        let entries = |s: RefTip, t: RefTip| {
            let entries = drop_entries(&s, &t, Some("main"));
            entries
                .into_iter()
                .filter_map(|e| match e {
                    MenuEntry::Item { action, .. } => Some(action),
                    MenuEntry::Separator | MenuEntry::Submenu { .. } => None,
                })
                .collect::<Vec<_>>()
        };
        let main = tip("main", RefKind::LocalBranch);
        let feat = tip("feat", RefKind::LocalBranch);
        let remote = tip("origin/feat", RefKind::RemoteBranch);
        // feat dropped on the current branch: merge into it, or checkout
        // feat and rebase it.
        assert_eq!(
            entries(feat.clone(), main.clone()),
            vec![
                MenuAction::Merge("feat".into()),
                MenuAction::RebaseBranch {
                    branch: "feat".into(),
                    onto: "main".into()
                },
            ]
        );
        // The current branch dropped on feat.
        assert_eq!(
            entries(main.clone(), feat.clone()),
            vec![
                MenuAction::MergeInto {
                    rev: "main".into(),
                    into: "feat".into()
                },
                MenuAction::Rebase("feat".into()),
                MenuAction::InteractiveRebase("feat".into()),
            ]
        );
        // A remote branch cannot be rebased nor merged into.
        assert_eq!(
            entries(remote.clone(), main.clone()),
            vec![MenuAction::Merge("origin/feat".into())]
        );
        assert_eq!(
            entries(main.clone(), remote.clone()),
            vec![
                MenuAction::Rebase("origin/feat".into()),
                MenuAction::InteractiveRebase("origin/feat".into()),
            ]
        );
        assert!(entries(main.clone(), main).is_empty());
    }

    #[test]
    fn a_branch_and_its_upstream_are_deleted_from_one_red_submenu() {
        let local = |b: &str| {
            (b == "feat").then(|| LocalCounterpart {
                upstream: Some("origin/feat".into()),
            })
        };
        let deletes = |tip: RefTip, current: Option<&str>| {
            labels(&grouped(menu_entries(
                &MenuTarget::Ref(tip),
                current,
                local,
            )))
            .into_iter()
            .filter(|l| l.starts_with("Delete"))
            .collect::<Vec<_>>()
        };
        let all = "Delete (red) ▸ [Delete feat, Delete feat (force)…, \
                   Delete origin/feat on the remote…, \
                   Delete feat and origin/feat on the remote…]";
        // From the local branch and from its upstream: the same four.
        assert_eq!(
            deletes(tip("feat", RefKind::LocalBranch), Some("main")),
            [all]
        );
        assert_eq!(
            deletes(tip("origin/feat", RefKind::RemoteBranch), Some("main")),
            [all]
        );
        // Checked out: only the remote one, alone.
        assert_eq!(
            deletes(tip("feat", RefKind::LocalBranch), Some("feat")),
            ["Delete origin/feat on the remote…"]
        );
        // No local branch tracking it.
        assert_eq!(
            deletes(tip("origin/other", RefKind::RemoteBranch), Some("main")),
            ["Delete origin/other on the remote…"]
        );
    }

    #[test]
    fn branch_menus_mute_and_solo_as_the_filter_has_them() {
        use archipel_model::refs::BranchFilter;
        let entries = |name: &str, kind, current, filter: &BranchFilter| {
            let tip = tip(name, kind);
            labels(&with_filter_entries(
                menu_entries(&MenuTarget::Ref(tip.clone()), Some("main"), |_| None),
                &tip,
                current,
                filter,
            ))
            .into_iter()
            .filter(|l| l.contains("ute ") || l.contains("olo "))
            .collect::<Vec<_>>()
        };
        let none = BranchFilter::default();
        assert_eq!(
            entries("feat", RefKind::LocalBranch, false, &none),
            ["Mute feat", "Solo feat"]
        );
        // The checked-out branch is solo, never muted.
        assert_eq!(
            entries("main", RefKind::LocalBranch, true, &none),
            ["Solo main"]
        );
        let mut filter = BranchFilter::default();
        filter.toggle_mute("origin/feat");
        filter.toggle_solo("feat");
        assert_eq!(
            entries("origin/feat", RefKind::RemoteBranch, false, &filter),
            ["Unmute origin/feat", "Solo origin/feat"]
        );
        assert_eq!(
            entries("feat", RefKind::LocalBranch, false, &filter),
            ["Mute feat", "Unsolo feat"]
        );
        // Not on a tag.
        assert!(entries("v1", RefKind::Tag, false, &none).is_empty());
    }

    #[test]
    fn tag_and_remote_menus() {
        let tag = menu_entries(&MenuTarget::Ref(tip("v1", RefKind::Tag)), None, |_| None);
        let tag = actions(&tag);
        assert!(tag.contains(&&MenuAction::PushTag("v1".into())));
        assert!(tag.contains(&&MenuAction::DeleteTag("v1".into())));
        assert!(tag.contains(&&MenuAction::DeleteRemoteTag("v1".into())));
        let remote = menu_entries(
            &MenuTarget::Ref(tip("origin/feat", RefKind::RemoteBranch)),
            Some("main"),
            |_| None,
        );
        let remote = actions(&remote);
        assert!(
            remote.contains(&&MenuAction::Checkout(CheckoutTarget::TrackRemote(
                "origin/feat".into()
            )))
        );
        assert!(remote.contains(&&MenuAction::DeleteRemoteBranch("origin/feat".into())));
        assert!(remote.contains(&&MenuAction::ChangeRemoteUrl(Some("origin/feat".into()))));
        let header = menu_entries(&MenuTarget::Remotes, Some("main"), |_| None);
        assert_eq!(actions(&header), [&MenuAction::ChangeRemoteUrl(None)]);
    }

    #[test]
    fn only_losing_or_remote_actions_ask_first() {
        let oid = Oid::from_bytes(&[3; 20]).unwrap();
        assert!(
            MenuAction::Reset(oid, ResetMode::Hard)
                .confirmation()
                .is_some()
        );
        assert!(
            MenuAction::Reset(oid, ResetMode::Mixed)
                .confirmation()
                .is_none()
        );
        assert!(
            MenuAction::DeleteBranch("x".into(), DeleteMode::Force)
                .confirmation()
                .is_some()
        );
        assert!(
            MenuAction::DeleteBranch("x".into(), DeleteMode::Safe)
                .confirmation()
                .is_none()
        );
        assert!(
            MenuAction::DeleteRemoteBranch("origin/x".into())
                .confirmation()
                .is_some()
        );
        assert!(MenuAction::DeleteTag("v1".into()).confirmation().is_none());
        assert!(
            MenuAction::DeleteRemoteTag("v1".into())
                .confirmation()
                .is_some()
        );
    }
    #[test]
    fn a_remote_branch_whose_local_namesake_tracks_another_offers_choices() {
        // `main` (checked out) tracks `origin/main`; `fork/main` is another
        // remote's branch of the same name.
        let local = |b: &str| {
            (b == "main").then(|| LocalCounterpart {
                upstream: Some("origin/main".into()),
            })
        };
        let fork = tip("fork/main", RefKind::RemoteBranch);
        let entries = menu_entries(&MenuTarget::Ref(fork.clone()), Some("main"), local);
        let acts = actions(&entries);
        // No checkout of `main` (already there, and not `fork/main`).
        assert!(
            !acts.contains(&&MenuAction::Checkout(CheckoutTarget::Branch(
                "main".into()
            )))
        );
        assert!(
            acts.contains(&&MenuAction::Checkout(CheckoutTarget::Detached(
                fork.target
            )))
        );
        assert!(acts.contains(&&MenuAction::Name(NameForm::Tracking("fork/main".into()))));
        // On another branch, `main` itself is offered, named as tracking
        // `origin/main`.
        let entries = menu_entries(&MenuTarget::Ref(fork), Some("dev"), local);
        assert!(entries.iter().any(|e| matches!(
            e,
            MenuEntry::Item { label, action: MenuAction::Checkout(CheckoutTarget::Branch(b)), .. }
                if b == "main" && label.contains("tracks origin/main")
        )));
        // `origin/main` still goes through `main`, with no extra choices.
        let entries = menu_entries(
            &MenuTarget::Ref(tip("origin/main", RefKind::RemoteBranch)),
            Some("dev"),
            local,
        );
        let acts = actions(&entries);
        assert!(acts.contains(&&MenuAction::Checkout(CheckoutTarget::Branch(
            "main".into()
        ))));
        assert!(
            !acts
                .iter()
                .any(|a| matches!(a, MenuAction::Name(NameForm::Tracking(_))))
        );
    }
}
