//! Git writes started from the tab (checkout, stash, branch deletion),
//! run on a background thread before the tab reloads.

use archipel_model::refs::{RefKind, RefTip};
use archipel_model::requests::{CheckoutTarget, DeleteMode, StashApplyMode};
use archipel_model::{Oid, RepoPath};
use archipel_ops::{BranchSync, OpClass, OpContext, OpError, RepoActions};
use gpui_kit::prelude::*;
use gpui_kit::{Context, Window};

use crate::staging;
use crate::widgets::SHORT_OID;

use super::menu::{MenuAction, is_not_merged};
use super::{RepoView, lock};

impl RepoView {
    /// Applies, pops (`Some`) or drops (`None`) the stash with commit id
    /// `oid`. Its index is looked up when the job runs: another stash may
    /// have been pushed since the list was read.
    pub(super) fn stash_op(
        &mut self,
        oid: Oid,
        mode: Option<StashApplyMode>,
        cx: &mut Context<Self>,
    ) {
        let label = match mode {
            Some(StashApplyMode::Pop) => "Pop stash",
            Some(_) => "Apply stash",
            None => "Drop stash",
        };
        self.run(label, cx, move |a, p, _| {
            let index = a
                .ports()
                .stashes
                .stashes(p)?
                .into_iter()
                .find(|s| s.oid == oid)
                .map(|s| s.index)
                .ok_or_else(|| OpError::Refused("the stash is gone".into()))?;
            match mode {
                Some(mode) => a.stash_apply(p, index, mode),
                None => a.stash_drop(p, index),
            }
        });
    }

    /// Applies the changes stash `oid` holds for `paths` only, or pops them
    /// out of it.
    pub(super) fn stash_file_op(
        &mut self,
        oid: Oid,
        paths: Vec<String>,
        mode: StashApplyMode,
        cx: &mut Context<Self>,
    ) {
        let verb = if mode == StashApplyMode::Pop {
            self.stash_popped_from = self
                .stash_at(oid)
                .map(|k| self.placed()[k].entry.message.clone());
            "Pop"
        } else {
            "Apply"
        };
        let file = paths.first().map_or("", String::as_str);
        self.run(format!("{verb} {file} from stash"), cx, move |a, p, _| {
            a.stash_apply_paths(p, oid, &paths, mode)
        });
    }

    /// Checks out a ref (double click on a badge or in the refs panel).
    /// A remote branch with a local counterpart checks out that local
    /// branch, fast-forwarded to the remote tip when behind; when that local
    /// branch tracks another branch, nothing is checked out and the status
    /// points to the ref's menu, which offers the choices. When the local
    /// branch diverged from the remote one (rewritten there), resetting it
    /// to the remote tip is offered.
    pub(super) fn checkout_ref(
        &mut self,
        tip: &RefTip,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((branch, upstream)) = CheckoutTarget::diverted(tip, |b| self.local(b)) {
            self.status = Some(format!(
                "{branch} tracks {upstream}, not {}: right-click {} to check it out detached \
                 or as a new branch",
                tip.name, tip.name
            ));
            cx.notify();
            return;
        }
        match CheckoutTarget::for_ref(tip, |b| self.local(b)) {
            Some(CheckoutTarget::Branch(branch)) if tip.kind == RefKind::RemoteBranch => {
                self.checkout_or_reset(branch, tip.name.clone(), tip.target, window, cx);
            }
            Some(target) => self.checkout(target, cx),
            None => {}
        }
    }

    /// Checks out local `branch` updated to `target`, the tip of `remote`;
    /// when they diverged, asks whether to reset `branch` to it instead.
    fn checkout_or_reset(
        &mut self,
        branch: String,
        remote: String,
        target: Oid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let actions = self.core.repo_actions().clone();
        let path = self.path.clone();
        let check = branch.clone();
        let task = cx.background_spawn(async move { actions.branch_sync(&path, &check, target) });
        cx.spawn_in(window, async move |this, cx| {
            let sync = task.await;
            let _ = this.update_in(cx, |v, window, cx| match sync {
                Ok(BranchSync::Diverged) => v.choose(
                    MenuAction::ResetToRemote {
                        branch,
                        remote,
                        target,
                    },
                    window,
                    cx,
                ),
                // An error shows when the checkout runs into it too.
                _ => v.checkout_updated(branch, target, cx),
            });
        })
        .detach();
    }

    /// Checks out local `branch`, fast-forwarded to `target` when behind.
    fn checkout_updated(&mut self, branch: String, target: Oid, cx: &mut Context<Self>) {
        if self.guard_checkout(&CheckoutTarget::Branch(branch.clone()), cx) {
            return;
        }
        self.run_noted(
            OpClass::Write,
            format!("Checkout {branch}"),
            cx,
            Box::new(move |a, p, _| {
                let (outcome, sync) = a.checkout_updated(p, &branch, target)?;
                let notes: Vec<String> = [sync.note(&branch), outcome.note()]
                    .into_iter()
                    .flatten()
                    .collect();
                Ok((!notes.is_empty()).then(|| notes.join("; ")))
            }),
        );
    }

    /// Checks out commit `oid`, shown at graph row `row`: through a branch
    /// pointing at it when there is one, detached otherwise. Does nothing
    /// when the row now holds another commit (the graph was reloaded).
    pub(super) fn checkout_row(
        &mut self,
        row: u32,
        oid: Oid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(graph_row) = self
            .graph
            .as_ref()
            .and_then(|g| lock(g).rows(row..row + 1).ok())
            .and_then(|mut r| r.pop())
            .filter(|r| r.oid == oid)
        else {
            return;
        };
        // Through a remote branch, when the row has no local one: its
        // local counterpart is brought up to date as well.
        let refs = &graph_row.refs;
        if !refs.iter().any(|t| t.kind == RefKind::LocalBranch)
            && let Some(remote) = refs.iter().find(|t| t.kind == RefKind::RemoteBranch)
        {
            let remote = remote.clone();
            self.checkout_ref(&remote, window, cx);
            return;
        }
        let target = CheckoutTarget::for_commit(graph_row.oid, &graph_row.refs, |b| self.local(b));
        self.checkout(target, cx);
    }

    pub(super) fn checkout(&mut self, target: CheckoutTarget, cx: &mut Context<Self>) {
        if self.guard_checkout(&target, cx) {
            return;
        }
        let label = match &target {
            CheckoutTarget::Branch(b) => format!("Checkout {b}"),
            CheckoutTarget::TrackRemote(r) => format!("Checkout {r}"),
            CheckoutTarget::Detached(oid) => {
                format!("Checkout {} (detached)", oid.short(SHORT_OID))
            }
        };
        self.run_noted(
            OpClass::Write,
            label,
            cx,
            Box::new(move |a, p, _| a.checkout_autostash(p, &target).map(|o| o.note())),
        );
    }

    /// Cherry-picks `oids` one by one, oldest first. With several commits,
    /// merges among them are skipped: Git cannot pick a merge without
    /// choosing a mainline, and the changes it brings come from the
    /// commits of the merged branch, picked on their own when selected.
    pub(super) fn cherry_pick(&mut self, oids: Vec<Oid>, cx: &mut Context<Self>) {
        let (picked, merges) = if oids.len() > 1 {
            self.without_merges(oids)
        } else {
            (oids, 0)
        };
        let label = match picked.as_slice() {
            [] => {
                self.status = Some("Nothing to cherry-pick: only merge commits selected".into());
                cx.notify();
                return;
            }
            [oid] => format!("Cherry-pick {}", oid.short(SHORT_OID)),
            many => format!("Cherry-pick {} commits", many.len()),
        };
        let label = match merges {
            0 => label,
            1 => format!("{label} (1 merge skipped)"),
            n => format!("{label} ({n} merges skipped)"),
        };
        self.run(label, cx, move |a, p, _| a.cherry_pick(p, &picked));
    }

    /// `oids` without the merge commits, and how many were taken out.
    /// Commits whose row is not known, or while the graph is still being
    /// built, are kept.
    fn without_merges(&self, oids: Vec<Oid>) -> (Vec<Oid>, usize) {
        let Some(graph) = &self.graph else {
            return (oids, 0);
        };
        let graph = lock(graph);
        let total = oids.len();
        let kept: Vec<Oid> = oids
            .into_iter()
            .filter(|oid| {
                let row = self.multi.iter().find(|(_, o)| *o == oid).map(|(r, _)| *r);
                row.and_then(|r| graph.is_merge(r).ok().flatten()) != Some(true)
            })
            .collect();
        let merges = total - kept.len();
        (kept, merges)
    }

    /// Runs a write on a background thread, then reloads.
    pub(super) fn run(
        &mut self,
        label: impl Into<String>,
        cx: &mut Context<Self>,
        job: impl FnOnce(&RepoActions, &RepoPath, &OpContext) -> Result<(), OpError> + Send + 'static,
    ) {
        self.run_as(OpClass::Write, label, cx, job);
    }

    pub(super) fn run_as(
        &mut self,
        class: OpClass,
        label: impl Into<String>,
        cx: &mut Context<Self>,
        job: impl FnOnce(&RepoActions, &RepoPath, &OpContext) -> Result<(), OpError> + Send + 'static,
    ) {
        self.run_noted(class, label, cx, staging::noted(Box::new(job)));
    }

    /// Like [`Self::run_as`], for a job whose note replaces "done".
    pub(super) fn run_noted(
        &mut self,
        class: OpClass,
        label: impl Into<String>,
        cx: &mut Context<Self>,
        job: staging::NotedJob,
    ) {
        let label = label.into();
        self.status = Some(format!("{label}…"));
        staging::submit_job(
            &self.core,
            &self.path,
            class,
            label,
            job,
            cx,
            |v, status, cx| {
                v.status = Some(status);
                v.reload(cx);
                cx.notify();
            },
        );
        cx.notify();
    }

    /// Deletes local branch `name` with `git branch -d`. Git refuses a
    /// branch that is not merged (typical once its PR was squash-merged or
    /// its remote branch deleted): the force delete is then offered instead
    /// of leaving only a status line.
    pub(super) fn delete_branch_safe(
        &mut self,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let label = format!("Delete branch {name}");
        let actions = self.core.repo_actions().clone();
        let path = self.path.clone();
        let branch = name.clone();
        let task = cx.background_spawn(async move {
            actions.delete_branch(&path, &branch, DeleteMode::Safe, None)
        });
        self.status = Some(format!("{label}…"));
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |v, window, cx| {
                match result {
                    Ok(()) => v.status = Some(format!("{label}: done")),
                    Err(e) if is_not_merged(&e) => {
                        v.status = None;
                        v.choose(
                            MenuAction::DeleteBranch(name, DeleteMode::Force),
                            window,
                            cx,
                        );
                    }
                    Err(e) => v.status = Some(format!("{label} failed: {e}")),
                }
                v.reload(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}
