//! Single-repository actions (PLAN Phase 4 step 6), each journaled so it can
//! be undone. These are blocking calls meant to run inside scheduler jobs.

use std::sync::Arc;

use archipel_model::changes::{ConflictSides, FileState};
use archipel_model::journal::{BatchId, OperationKind, StashRecord};
use archipel_model::ports::{
    BranchWriter, CommitWriter, ConflictResolver, FileHistoryReader, HistoryReader,
    HistoryRewriter, IndexWriter, LocalFilesCopier, MergeForecaster, MergeToolLauncher, RefReader,
    RefWriter, RemoteOps, RemoteReader, RemoteUrlScope, RemoteWriter, RepoCreator, StashReader,
    StashWriter, StatusReader, SubmoduleReader, SubmoduleWriter, TagWriter, TreeReader,
    WorktreeFiles, WorktreeReader, WorktreeSnapshots, WorktreeWriter,
};
use archipel_model::requests::{
    CheckoutTarget, CommitMode, CommitRequest, DeleteMode, FetchRequest, MergeMode, PatchDirection,
    PullMode, PushRequest, ResetMode, SequenceAction, StashApplyMode, StashRequest, TagRequest,
    UntrackedMode,
};
use archipel_model::{CancelToken, GitError, NoProgress, Oid, ProgressSink, RepoPath};

use crate::error::OpError;
use crate::journal::{Journal, Recording};

/// The Git ports used by actions, each a narrow trait object.
///
/// One adapter usually implements all of them; [`GitPorts::from_backend`]
/// wires such an adapter in one line.
#[derive(Clone)]
pub struct GitPorts {
    /// Status reads.
    pub status: Arc<dyn StatusReader>,
    /// Ref reads.
    pub refs: Arc<dyn RefReader>,
    /// History reads.
    pub history: Arc<dyn HistoryReader>,
    /// Stash list.
    pub stashes: Arc<dyn StashReader>,
    /// Commits.
    pub commits: Arc<dyn CommitWriter>,
    /// Index and worktree.
    pub index: Arc<dyn IndexWriter>,
    /// Branches.
    pub branches: Arc<dyn BranchWriter>,
    /// Tags.
    pub tags: Arc<dyn TagWriter>,
    /// Raw ref moves.
    pub ref_writer: Arc<dyn RefWriter>,
    /// Stash writes.
    pub stash_writer: Arc<dyn StashWriter>,
    /// Worktree snapshots (undo of destructive operations).
    pub snapshots: Arc<dyn WorktreeSnapshots>,
    /// Network.
    pub remote: Arc<dyn RemoteOps>,
    /// New repositories (`git init`).
    pub repo_init: Arc<dyn RepoCreator>,
    /// Merge, rebase, cherry-pick, revert.
    pub rewriter: Arc<dyn HistoryRewriter>,
    /// External merge tool.
    pub merge_tool: Arc<dyn MergeToolLauncher>,
    /// Conflicted files: their versions, resolving them (the merge view).
    pub conflicts: Arc<dyn ConflictResolver>,
    /// Submodule list (dependency tree).
    pub submodules: Arc<dyn SubmoduleReader>,
    /// Submodule init / update.
    pub submodule_writer: Arc<dyn SubmoduleWriter>,
    /// Remote configuration (forge detection from the remote URL).
    pub remotes: Arc<dyn RemoteReader>,
    /// Remote configuration writes (the remote URL).
    pub remote_writer: Arc<dyn RemoteWriter>,
    /// Worktree file contents (the diff view's file editor).
    pub files: Arc<dyn WorktreeFiles>,
    /// Files of a commit or of the working copy (the file browser).
    pub tree: Arc<dyn TreeReader>,
    /// A file's commits and blame (the file browser's History and Blame).
    pub file_history: Arc<dyn FileHistoryReader>,
    /// In-memory merges (the conflict forecast).
    pub forecaster: Arc<dyn MergeForecaster>,
    /// Worktree list (spec §10).
    pub worktrees: Arc<dyn WorktreeReader>,
    /// Worktree creation, removal, locks.
    pub worktree_writer: Arc<dyn WorktreeWriter>,
    /// Copies local files into new worktrees.
    pub local_files: Arc<dyn LocalFilesCopier>,
}

impl GitPorts {
    /// Uses one backend for every port.
    pub fn from_backend<B>(backend: Arc<B>) -> Self
    where
        B: StatusReader
            + RefReader
            + HistoryReader
            + StashReader
            + CommitWriter
            + IndexWriter
            + BranchWriter
            + TagWriter
            + RefWriter
            + StashWriter
            + WorktreeSnapshots
            + RemoteOps
            + RepoCreator
            + HistoryRewriter
            + MergeToolLauncher
            + ConflictResolver
            + SubmoduleReader
            + SubmoduleWriter
            + RemoteReader
            + RemoteWriter
            + WorktreeFiles
            + TreeReader
            + FileHistoryReader
            + MergeForecaster
            + WorktreeReader
            + WorktreeWriter
            + LocalFilesCopier
            + 'static,
    {
        Self {
            status: backend.clone(),
            refs: backend.clone(),
            history: backend.clone(),
            stashes: backend.clone(),
            commits: backend.clone(),
            index: backend.clone(),
            branches: backend.clone(),
            tags: backend.clone(),
            ref_writer: backend.clone(),
            stash_writer: backend.clone(),
            snapshots: backend.clone(),
            remote: backend.clone(),
            repo_init: backend.clone(),
            rewriter: backend.clone(),
            merge_tool: backend.clone(),
            conflicts: backend.clone(),
            submodules: backend.clone(),
            submodule_writer: backend.clone(),
            remotes: backend.clone(),
            remote_writer: backend.clone(),
            files: backend.clone(),
            tree: backend.clone(),
            file_history: backend.clone(),
            forecaster: backend.clone(),
            worktrees: backend.clone(),
            worktree_writer: backend.clone(),
            local_files: backend,
        }
    }
}

/// Refuses a remote name or URL git would misread: empty, an option
/// (`-…`), or with whitespace or control characters.
fn check_remote_url(name: &str, url: &str) -> Result<(), OpError> {
    let bad = |v: &str| {
        v.is_empty() || v.starts_with('-') || v.chars().any(|c| c.is_whitespace() || c.is_control())
    };
    if bad(name) {
        return Err(OpError::Refused(format!("“{name}” is not a remote name")));
    }
    if bad(url) {
        return Err(OpError::Refused(format!("“{url}” is not a remote URL")));
    }
    Ok(())
}

/// The ref holding the newest stash.
pub(crate) const STASH_REF: &str = "refs/stash";

/// `paths` named by the first (a renamed file's new path).
fn named(paths: &[String]) -> &str {
    paths.first().map_or("", String::as_str)
}

fn branch_ref(name: &str) -> String {
    format!("refs/heads/{name}")
}

/// The branch a refspec pushes to: `+src:refs/heads/dst` → `dst`.
fn push_destination(refspec: &str) -> &str {
    let spec = refspec.trim_start_matches('+');
    let dst = spec.rsplit(':').next().unwrap_or(spec);
    dst.trim_start_matches("refs/heads/")
}

/// Splits `origin/feature/x` into the remote and branch, matching the
/// longest known remote name (remote names may contain `/`).
#[must_use]
pub fn split_remote_ref<'a>(short: &'a str, remotes: &[&str]) -> (&'a str, &'a str) {
    remotes
        .iter()
        .filter(|r| {
            short.len() > r.len() && short.starts_with(**r) && short.as_bytes()[r.len()] == b'/'
        })
        .max_by_key(|r| r.len())
        .map_or_else(
            || short.split_once('/').unwrap_or(("origin", short)),
            |r| (&short[..r.len()], &short[r.len() + 1..]),
        )
}

/// `existing` (a `.gitignore`) with `pattern` added as its last line, in
/// the file's line ending; `None` when the pattern is already a line.
fn with_ignore_line(existing: &[u8], pattern: &str) -> Option<Vec<u8>> {
    let text = String::from_utf8_lossy(existing);
    if text.lines().any(|l| l.trim_end_matches('\r') == pattern) {
        return None;
    }
    let ending: &[u8] = if text.contains("\r\n") {
        b"\r\n"
    } else {
        b"\n"
    };
    let mut out = existing.to_vec();
    if !out.is_empty() && !out.ends_with(b"\n") {
        out.extend_from_slice(ending);
    }
    out.extend_from_slice(pattern.as_bytes());
    out.extend_from_slice(ending);
    Some(out)
}

pub(crate) fn tag_ref(name: &str) -> String {
    format!("refs/tags/{name}")
}

/// Start of the message of the stash entry carrying changes across a
/// checkout.
const AUTOSTASH: &str = "archipel: autostash";

/// The journal recording of a checkout of `target`.
fn checkout_recording(target: &CheckoutTarget) -> Recording {
    let (label, refs) = match target {
        CheckoutTarget::Branch(b) => (format!("Checkout {b}"), vec![branch_ref(b)]),
        CheckoutTarget::TrackRemote(r) => {
            let local = r.split_once('/').map_or(r.as_str(), |(_, b)| b);
            (
                format!("Checkout {local} tracking {r}"),
                vec![branch_ref(local)],
            )
        }
        CheckoutTarget::Detached(oid) => (format!("Checkout {}", oid.short(8)), Vec::new()),
    };
    Recording::new(OperationKind::Checkout, label).with_refs(refs)
}

/// How [`RepoActions::checkout_autostash`] ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckoutOutcome {
    /// Git checked out the target, carrying any uncommitted changes itself.
    Switched,
    /// The uncommitted changes were stashed, then re-applied on the target.
    Reapplied,
    /// The uncommitted changes conflict with the target: they stay in this
    /// stash entry.
    Stashed(StashRecord),
}

impl CheckoutOutcome {
    /// What to tell the user beyond "done", if anything.
    #[must_use]
    pub fn note(&self) -> Option<String> {
        match self {
            Self::Switched => None,
            Self::Reapplied => Some("uncommitted changes stashed and re-applied".into()),
            Self::Stashed(record) => Some(format!(
                "your uncommitted changes conflict with it and were kept in the stash “{}” (undo goes back and restores them)",
                record.message
            )),
        }
    }
}

/// Where a local branch stood against the remote tip
/// [`RepoActions::checkout_updated`] brought it to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BranchSync {
    /// Already at the remote tip, or ahead of it.
    UpToDate,
    /// Behind: fast-forwarded to the remote tip.
    FastForwarded,
    /// Diverged: left where it was.
    Diverged,
}

impl BranchSync {
    /// What to tell the user beyond "done", if anything.
    #[must_use]
    pub fn note(self, branch: &str) -> Option<String> {
        match self {
            Self::UpToDate => None,
            Self::FastForwarded => Some(format!("{branch} fast-forwarded")),
            Self::Diverged => Some(format!(
                "{branch} diverged from the remote branch and was not updated"
            )),
        }
    }
}

/// Single-repository actions with journaling.
#[derive(Clone)]
pub struct RepoActions {
    git: GitPorts,
    journal: Journal,
}

impl RepoActions {
    /// Creates the actions.
    #[must_use]
    pub fn new(git: GitPorts, journal: Journal) -> Self {
        Self { git, journal }
    }

    /// The ports.
    #[must_use]
    pub fn ports(&self) -> &GitPorts {
        &self.git
    }

    /// The journal.
    #[must_use]
    pub fn journal(&self) -> &Journal {
        &self.journal
    }

    /// Commits the index or amends `HEAD`.
    pub fn commit(
        &self,
        repo: &RepoPath,
        request: &CommitRequest,
        batch: Option<BatchId>,
    ) -> Result<Oid, OpError> {
        self.commit_watched(repo, request, batch, &NoProgress, &CancelToken::new())
    }

    /// [`Self::commit`], reporting the hooks to `progress`; cancelling
    /// stops it before the commit is created.
    pub fn commit_watched(
        &self,
        repo: &RepoPath,
        request: &CommitRequest,
        batch: Option<BatchId>,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
    ) -> Result<Oid, OpError> {
        let kind = if request.mode == CommitMode::Amend {
            OperationKind::Amend
        } else {
            OperationKind::Commit
        };
        let summary = request.message.lines().next().unwrap_or_default();
        let rec = Recording::new(kind, format!("Commit “{summary}”")).in_batch(batch);
        self.journal.record(repo, rec, || {
            self.git
                .commits
                .commit_watched(repo, request, progress, cancel)
        })
    }

    /// Stages whole files.
    pub fn stage(&self, repo: &RepoPath, paths: &[String]) -> Result<(), OpError> {
        Ok(self.git.index.stage(repo, paths)?)
    }

    /// Unstages whole files.
    pub fn unstage(&self, repo: &RepoPath, paths: &[String]) -> Result<(), OpError> {
        Ok(self.git.index.unstage(repo, paths)?)
    }

    /// Stages or unstages part of a file (hunk / lines), see [`crate::patch`].
    pub fn apply_patch(
        &self,
        repo: &RepoPath,
        patch: &str,
        direction: PatchDirection,
    ) -> Result<(), OpError> {
        Ok(self.git.index.apply_patch(repo, patch, direction)?)
    }

    /// Discards part of the worktree changes of `file` (a hunk / line
    /// patch of its unstaged diff, see [`crate::patch`]) after snapshotting
    /// the file (undoable).
    pub fn discard_patch(&self, repo: &RepoPath, file: &str, patch: &str) -> Result<(), OpError> {
        let paths = [file.to_owned()];
        let rec = Recording::new(OperationKind::Discard, format!("Discard lines of {file}"))
            .snapshot_paths(&paths);
        self.journal
            .record(repo, rec, || self.git.index.discard_patch(repo, patch))
    }

    /// The bytes of a worktree file (`path` relative to the repo root).
    pub fn read_file(&self, repo: &RepoPath, path: &str) -> Result<Vec<u8>, OpError> {
        Ok(self.git.files.read_file(repo, path)?)
    }

    /// The bytes of `path` in the tree of `commit`, or in the working copy
    /// when `None` (the file browser).
    pub fn read_file_at(
        &self,
        repo: &RepoPath,
        commit: Option<Oid>,
        path: &str,
    ) -> Result<Vec<u8>, OpError> {
        Ok(match commit {
            Some(c) => self.git.tree.read_blob(repo, c, path)?,
            None => self.git.files.read_file(repo, path)?,
        })
    }

    /// The bytes of `path` as staged in the index (image diffs).
    pub fn read_index_file(&self, repo: &RepoPath, path: &str) -> Result<Vec<u8>, OpError> {
        Ok(self.git.tree.read_index_blob(repo, path)?)
    }

    /// The bytes of `path` at revision `rev` (`HEAD`, `<oid>^`, …), for
    /// image diffs; `None` when `rev` names no commit (the parent of a
    /// root commit, `HEAD` on an unborn branch).
    pub fn read_file_at_rev(
        &self,
        repo: &RepoPath,
        rev: &str,
        path: &str,
    ) -> Result<Option<Vec<u8>>, OpError> {
        match self.git.refs.resolve(repo, rev)? {
            Some(commit) => Ok(Some(self.git.tree.read_blob(repo, commit, path)?)),
            None => Ok(None),
        }
    }

    /// Saves an edit of a worktree file: writes `contents` over `path`,
    /// unless the file no longer holds `expected` (what the editor was
    /// opened on), so a change made meanwhile elsewhere is never lost.
    pub fn save_file(
        &self,
        repo: &RepoPath,
        path: &str,
        expected: &[u8],
        contents: &[u8],
    ) -> Result<(), OpError> {
        if self.git.files.read_file(repo, path)? != expected {
            return Err(OpError::Refused(format!(
                "{path} changed on disk since it was opened: reopen it to edit"
            )));
        }
        Ok(self.git.files.write_file(repo, path, contents)?)
    }

    /// Adds `pattern` as a line of the `.gitignore` at the repo root,
    /// creating the file when there is none. Returns `false` when the
    /// pattern was already one of its lines (nothing written).
    pub fn add_ignore_pattern(&self, repo: &RepoPath, pattern: &str) -> Result<bool, OpError> {
        const FILE: &str = ".gitignore";
        let pattern = pattern.trim_end_matches(['\r', '\n']);
        if pattern.trim().is_empty() || pattern.contains(['\r', '\n']) {
            return Err(OpError::Refused(
                "an ignore pattern is a single non-empty line".into(),
            ));
        }
        match self.git.files.read_file(repo, FILE) {
            Ok(existing) => match with_ignore_line(&existing, pattern) {
                Some(contents) => {
                    self.save_file(repo, FILE, &existing, &contents)?;
                    Ok(true)
                }
                None => Ok(false),
            },
            // No .gitignore yet (or unreadable: the creation then fails
            // and the read error says why).
            Err(read) => {
                let contents = format!("{pattern}\n");
                self.git
                    .files
                    .create_file(repo, FILE, contents.as_bytes())
                    .map_err(|_| read)?;
                Ok(true)
            }
        }
    }

    /// Discards worktree changes after snapshotting them (undoable).
    pub fn discard(&self, repo: &RepoPath, paths: &[String]) -> Result<(), OpError> {
        let rec = Recording::new(
            OperationKind::Discard,
            format!("Discard {} file(s)", paths.len()),
        )
        .snapshot_paths(paths);
        self.journal
            .record(repo, rec, || self.git.index.discard(repo, paths))
    }

    /// Checks out a branch or commit.
    pub fn checkout(
        &self,
        repo: &RepoPath,
        target: &CheckoutTarget,
        batch: Option<BatchId>,
    ) -> Result<(), OpError> {
        let rec = checkout_recording(target).in_batch(batch);
        self.journal
            .record(repo, rec, || self.git.branches.checkout(repo, target))
    }

    /// Checks out a branch or commit, carrying uncommitted changes over
    /// even when Git refuses because they touch files that differ on the
    /// target: they are then stashed, the checkout runs, and they are
    /// re-applied on the target. When they conflict with it, the target is
    /// left clean and the changes stay in the stash entry, recorded so that
    /// undoing the checkout switches back and pops them.
    pub fn checkout_autostash(
        &self,
        repo: &RepoPath,
        target: &CheckoutTarget,
    ) -> Result<CheckoutOutcome, OpError> {
        let rec = checkout_recording(target);
        let message = format!("{AUTOSTASH} before “{}”", rec.label);
        self.journal.record_stash(repo, rec, || {
            let outcome = self.switch_autostash(repo, target, message)?;
            let stash = match &outcome {
                CheckoutOutcome::Stashed(record) => Some(record.clone()),
                _ => None,
            };
            Ok((outcome, stash))
        })
    }

    /// Checks out local `branch` after fast-forwarding it to `target` (the
    /// tip of its remote counterpart) when it is behind — a pull without
    /// fetching. A branch ahead of `target`, or diverged from it, is
    /// checked out as it is.
    pub fn checkout_updated(
        &self,
        repo: &RepoPath,
        branch: &str,
        target: Oid,
    ) -> Result<(CheckoutOutcome, BranchSync), OpError> {
        let sync = self.branch_sync(repo, branch, target)?;
        if sync == BranchSync::FastForwarded {
            // Moved before the switch: a mere ref update while the branch
            // is not checked out, and the checkout then carries the
            // uncommitted changes as usual.
            self.fast_forward(repo, branch, target)?;
        }
        let outcome = self.checkout_autostash(repo, &CheckoutTarget::Branch(branch.to_owned()))?;
        Ok((outcome, sync))
    }

    /// Where local `branch` stands against `target` (the tip of its remote
    /// counterpart), without changing anything: `FastForwarded` means it is
    /// behind and could be.
    pub fn branch_sync(
        &self,
        repo: &RepoPath,
        branch: &str,
        target: Oid,
    ) -> Result<BranchSync, OpError> {
        let current = self
            .git
            .refs
            .resolve(repo, &branch_ref(branch))?
            .ok_or_else(|| OpError::Refused(format!("no branch {branch}")))?;
        let history = &self.git.history;
        Ok(
            if current == target || history.is_ancestor(repo, target, current)? {
                BranchSync::UpToDate
            } else if history.is_ancestor(repo, current, target)? {
                BranchSync::FastForwarded
            } else {
                BranchSync::Diverged
            },
        )
    }

    /// Moves local `branch` to `target` whatever their histories (the
    /// remote branch was rewritten, e.g. force-pushed after a rebase), then
    /// checks it out. Uncommitted changes are kept: the checked-out branch
    /// is reset with `--keep` (refused when they would be lost), another
    /// one is moved before the switch, which carries them as usual. The
    /// commits only `branch` had stay reachable through Undo.
    pub fn reset_branch_to(
        &self,
        repo: &RepoPath,
        branch: &str,
        target: Oid,
    ) -> Result<CheckoutOutcome, OpError> {
        if self.git.status.summary(repo)?.head.branch() == Some(branch) {
            self.reset(repo, &target.to_hex(), ResetMode::Keep)?;
            return Ok(CheckoutOutcome::Switched);
        }
        let name = branch_ref(branch);
        let current = self
            .git
            .refs
            .resolve(repo, &name)?
            .ok_or_else(|| OpError::Refused(format!("no branch {branch}")))?;
        let rec = Recording::new(
            OperationKind::Reset,
            format!("Reset {branch} to {}", target.short(8)),
        )
        .with_refs([name.clone()]);
        self.journal.record(repo, rec, || {
            self.git
                .ref_writer
                .update_ref(repo, &name, Some(target), Some(current))
        })?;
        self.checkout_autostash(repo, &CheckoutTarget::Branch(branch.to_owned()))
    }

    fn switch_autostash(
        &self,
        repo: &RepoPath,
        target: &CheckoutTarget,
        message: String,
    ) -> Result<CheckoutOutcome, OpError> {
        let refused = match self.git.branches.checkout(repo, target) {
            Ok(()) => return Ok(CheckoutOutcome::Switched),
            Err(e) if e.would_overwrite_local_changes() => e,
            Err(e) => return Err(e.into()),
        };
        if self.git.status.summary(repo)?.in_progress.is_some() {
            return Err(refused.into());
        }
        let request = StashRequest {
            message: Some(message),
            untracked: UntrackedMode::Include,
        };
        if !self.git.stash_writer.stash_push(repo, &request)? {
            return Err(refused.into());
        }
        let stash = self.stash_at(repo, 0)?;
        if let Err(e) = self.git.branches.checkout(repo, target) {
            // Put the changes back where they were.
            let restored = self.stash_index_of(repo, stash.oid).and_then(|index| {
                Ok(self
                    .git
                    .stash_writer
                    .stash_apply(repo, index, StashApplyMode::Pop)?)
            });
            return Err(match restored {
                Ok(()) => e.into(),
                Err(r) => OpError::Refused(format!(
                    "{e}; restoring your changes also failed ({r}): they are in the stash “{}”",
                    stash.message
                )),
            });
        }
        if self.reapply(repo, stash.oid)? {
            let index = self.stash_index_of(repo, stash.oid)?;
            self.git.stash_writer.drop_stash(repo, index)?;
            Ok(CheckoutOutcome::Reapplied)
        } else {
            Ok(CheckoutOutcome::Stashed(stash))
        }
    }

    /// Applies the stash `oid` on the clean worktree a checkout left,
    /// restoring what was staged when possible. On conflicts, cleans the
    /// worktree back (the stash still holds every change) and returns
    /// `false`.
    fn reapply(&self, repo: &RepoPath, oid: Oid) -> Result<bool, OpError> {
        // Cleaning up after a failed apply must only drop what it wrote.
        if !self.git.status.changes(repo)?.is_empty() {
            return Ok(false);
        }
        for keep_index in [true, false] {
            let index = self.stash_index_of(repo, oid)?;
            let applied = if keep_index {
                self.git.stash_writer.stash_apply_index(repo, index)
            } else {
                self.git
                    .stash_writer
                    .stash_apply(repo, index, StashApplyMode::Keep)
            };
            match applied {
                Ok(()) => return Ok(true),
                Err(e) => {
                    tracing::debug!(error = %e, keep_index, "autostash does not apply");
                    self.clean_worktree(repo)?;
                }
            }
        }
        Ok(false)
    }

    /// Discards every change of the worktree, untracked files included.
    fn clean_worktree(&self, repo: &RepoPath) -> Result<(), OpError> {
        self.git.ref_writer.reset(repo, "HEAD", ResetMode::Hard)?;
        let untracked: Vec<String> = self
            .git
            .status
            .changes(repo)?
            .into_iter()
            .filter(|c| c.state == FileState::Untracked)
            .map(|c| c.path)
            .collect();
        if !untracked.is_empty() {
            self.git.index.discard(repo, &untracked)?;
        }
        Ok(())
    }

    /// Creates a branch.
    pub fn create_branch(
        &self,
        repo: &RepoPath,
        name: &str,
        start: Option<&str>,
        batch: Option<BatchId>,
    ) -> Result<(), OpError> {
        let rec = Recording::new(OperationKind::BranchCreate, format!("Create branch {name}"))
            .with_refs([branch_ref(name)])
            .in_batch(batch);
        self.journal.record(repo, rec, || {
            self.git.branches.create_branch(repo, name, start)
        })
    }

    /// Renames a branch.
    pub fn rename_branch(&self, repo: &RepoPath, old: &str, new: &str) -> Result<(), OpError> {
        let rec = Recording::new(OperationKind::BranchRename, format!("Rename {old} → {new}"))
            .with_refs([branch_ref(old), branch_ref(new)]);
        self.journal.record(repo, rec, || {
            self.git.branches.rename_branch(repo, old, new)
        })
    }

    /// Deletes a branch.
    pub fn delete_branch(
        &self,
        repo: &RepoPath,
        name: &str,
        mode: DeleteMode,
        batch: Option<BatchId>,
    ) -> Result<(), OpError> {
        let rec = Recording::new(OperationKind::BranchDelete, format!("Delete branch {name}"))
            .with_refs([branch_ref(name)])
            .in_batch(batch);
        self.journal.record(repo, rec, || {
            self.git.branches.delete_branch(repo, name, mode)
        })
    }

    /// Sets or unsets a branch upstream (configuration only, not journaled).
    pub fn set_upstream(
        &self,
        repo: &RepoPath,
        branch: &str,
        upstream: Option<&str>,
    ) -> Result<(), OpError> {
        Ok(self.git.branches.set_upstream(repo, branch, upstream)?)
    }

    /// Points the `scope` URL(s) of remote `name` at `url`, adding the
    /// remote when missing (configuration only, not journaled).
    pub fn set_remote_url(
        &self,
        repo: &RepoPath,
        name: &str,
        url: &str,
        scope: RemoteUrlScope,
    ) -> Result<(), OpError> {
        check_remote_url(name, url)?;
        Ok(self
            .git
            .remote_writer
            .set_remote_url(repo, name, url, scope)?)
    }

    /// Creates a tag.
    pub fn create_tag(
        &self,
        repo: &RepoPath,
        request: &TagRequest,
        batch: Option<BatchId>,
    ) -> Result<(), OpError> {
        let rec = Recording::new(
            OperationKind::TagCreate,
            format!("Create tag {}", request.name),
        )
        .with_refs([tag_ref(&request.name)])
        .in_batch(batch);
        self.journal
            .record(repo, rec, || self.git.tags.create_tag(repo, request))
    }

    /// Deletes a tag.
    pub fn delete_tag(&self, repo: &RepoPath, name: &str) -> Result<(), OpError> {
        let rec = Recording::new(OperationKind::TagDelete, format!("Delete tag {name}"))
            .with_refs([tag_ref(name)]);
        self.journal
            .record(repo, rec, || self.git.tags.delete_tag(repo, name))
    }

    /// Pushes a single tag to a remote.
    pub fn push_tag(
        &self,
        repo: &RepoPath,
        remote: &str,
        name: &str,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
    ) -> Result<(), OpError> {
        let request = PushRequest {
            remote: Some(remote.into()),
            refspec: Some(tag_ref(name)),
            ..PushRequest::default()
        };
        Ok(self.git.remote.push(repo, &request, progress, cancel)?)
    }

    /// Deletes a tag on a remote; the local tag is kept.
    pub fn delete_remote_tag(
        &self,
        repo: &RepoPath,
        remote: &str,
        name: &str,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
    ) -> Result<(), OpError> {
        let request = PushRequest {
            remote: Some(remote.into()),
            refspec: Some(format!(":{}", tag_ref(name))),
            ..PushRequest::default()
        };
        Ok(self.git.remote.push(repo, &request, progress, cancel)?)
    }

    /// Deletes a branch on its remote; `short` is the remote-tracking name
    /// (`origin/feat`, or `team/fork/feat` for a remote named `team/fork`).
    pub fn delete_remote_branch(
        &self,
        repo: &RepoPath,
        short: &str,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
    ) -> Result<(), OpError> {
        let remotes = self.git.remotes.remotes(repo)?;
        let names: Vec<&str> = remotes.iter().map(|r| r.name.as_str()).collect();
        let (remote, branch) = split_remote_ref(short, &names);
        if !names.contains(&remote) {
            return Err(OpError::Refused(format!("no remote holds {short}")));
        }
        let request = PushRequest {
            remote: Some(remote.to_owned()),
            refspec: Some(format!(":refs/heads/{branch}")),
            ..PushRequest::default()
        };
        self.push(repo, &request, progress, cancel, None)
    }

    /// Pushes a stash entry; returns `false` when there was nothing to stash.
    pub fn stash_push(&self, repo: &RepoPath, request: &StashRequest) -> Result<bool, OpError> {
        let pushed = self.git.stash_writer.stash_push(repo, request)?;
        if pushed {
            // Journal after the fact: a push only adds a stash entry.
            let top = self.git.stashes.stashes(repo)?.into_iter().next();
            let record = top.map(|s| StashRecord {
                oid: s.oid,
                message: s.message,
            });
            let rec = Recording::new(OperationKind::StashPush, "Stash changes").with_stash(record);
            self.journal.record(repo, rec, || Ok(()))?;
        }
        Ok(pushed)
    }

    /// Stashes the changes of `paths` only (a file, both paths of a renamed
    /// one), staged and not, titled after the first: the rest of the
    /// working copy, index included, is left alone.
    pub fn stash_paths(&self, repo: &RepoPath, paths: &[String]) -> Result<(), OpError> {
        let message = self.path_stash_message(repo, paths)?;
        let writer = &self.git.stash_writer;
        let oid = writer.stash_create_paths(repo, paths, None, &message)?;
        let rec = Recording::new(OperationKind::StashPush, format!("Stash {}", named(paths)))
            .with_stash(Some(StashRecord {
                oid,
                message: message.clone(),
            }));
        self.journal.record(repo, rec, || {
            // Stored first: the changes are never only in the working copy
            // being cleared.
            writer.stash_store(repo, oid, &message)?;
            writer.stash_clear_paths(repo, paths)
        })
    }

    /// Moves the changes of `paths` into the stash `stash`, made on `HEAD`.
    /// Stashes cannot be edited: a new one with the same message takes its
    /// place, at the top of the list.
    pub fn stash_add_paths(
        &self,
        repo: &RepoPath,
        stash: Oid,
        paths: &[String],
    ) -> Result<(), OpError> {
        let index = self.stash_index_of(repo, stash)?;
        let record = self.stash_at(repo, index)?;
        let message = record.message.clone();
        let writer = &self.git.stash_writer;
        let oid = writer.stash_create_paths(repo, paths, Some(stash), &message)?;
        // What an undo puts back in the working copy.
        let alone = self.path_stash_message(repo, paths)?;
        let files = writer.stash_create_paths(repo, paths, None, &alone)?;
        let rec = Recording::new(
            OperationKind::StashAdd,
            format!("Add {} to “{message}”", named(paths)),
        )
        .with_refs([STASH_REF.to_owned()])
        .with_snapshot(files)
        .with_stash(Some(record));
        self.journal.record_stash(repo, rec, || {
            writer.stash_store(repo, oid, &message)?;
            writer.stash_clear_paths(repo, paths)?;
            // Last: until here the former stash is still listed.
            writer.drop_stash(repo, self.stash_index_of(repo, stash)?)?;
            Ok(((), None))
        })
    }

    /// Applies the changes the stash `stash` holds for `paths` only (a file,
    /// both paths of a renamed one). A pop also takes them out of it: a new
    /// stash of the others, with the same message, takes its place at the
    /// top of the list, or none when it held nothing else.
    pub fn stash_apply_paths(
        &self,
        repo: &RepoPath,
        stash: Oid,
        paths: &[String],
        mode: StashApplyMode,
    ) -> Result<(), OpError> {
        let index = self.stash_index_of(repo, stash)?;
        let record = self.stash_at(repo, index)?;
        let message = record.message.clone();
        let writer = &self.git.stash_writer;
        let split = writer.stash_split_paths(repo, stash, paths, &message)?;
        if mode == StashApplyMode::Keep {
            return Ok(writer.stash_apply_commit(repo, split.taken)?);
        }
        let kind = match split.left {
            Some(_) => OperationKind::StashTake,
            None => OperationKind::StashPop,
        };
        let rec = Recording::new(kind, format!("Pop {} from “{message}”", named(paths)))
            .with_refs([STASH_REF.to_owned()])
            .with_stash(Some(record));
        self.journal.record_stash(repo, rec, || {
            // A conflict stops here, the stash untouched, as `git stash pop`.
            writer.stash_apply_commit(repo, split.taken)?;
            if let Some(left) = split.left {
                writer.stash_store(repo, left, &message)?;
            }
            writer.drop_stash(repo, self.stash_index_of(repo, stash)?)?;
            Ok(((), None))
        })
    }

    /// The message of a stash of `paths`, as Git words those given a title.
    fn path_stash_message(&self, repo: &RepoPath, paths: &[String]) -> Result<String, OpError> {
        let head = self.git.status.summary(repo)?.head;
        let on = head.branch().unwrap_or("(no branch)").to_owned();
        Ok(format!("On {on}: {}", named(paths)))
    }

    fn stash_index_of(&self, repo: &RepoPath, oid: Oid) -> Result<u32, OpError> {
        self.git
            .stashes
            .stashes(repo)?
            .into_iter()
            .find(|s| s.oid == oid)
            .map(|s| s.index)
            .ok_or_else(|| OpError::Refused("the stash entry no longer exists".into()))
    }

    fn stash_at(&self, repo: &RepoPath, index: u32) -> Result<StashRecord, OpError> {
        self.git
            .stashes
            .stashes(repo)?
            .into_iter()
            .find(|s| s.index == index)
            .map(|s| StashRecord {
                oid: s.oid,
                message: s.message,
            })
            .ok_or_else(|| OpError::Refused(format!("no stash at index {index}")))
    }

    /// Applies or pops a stash.
    pub fn stash_apply(
        &self,
        repo: &RepoPath,
        index: u32,
        mode: StashApplyMode,
    ) -> Result<(), OpError> {
        if mode == StashApplyMode::Keep {
            return Ok(self.git.stash_writer.stash_apply(repo, index, mode)?);
        }
        let record = self.stash_at(repo, index)?;
        let rec = Recording::new(OperationKind::StashPop, format!("Pop “{}”", record.message))
            .with_stash(Some(record));
        self.journal.record(repo, rec, || {
            self.git.stash_writer.stash_apply(repo, index, mode)
        })
    }

    /// Drops a stash (undoable: the stash commit is recorded).
    pub fn stash_drop(&self, repo: &RepoPath, index: u32) -> Result<(), OpError> {
        let record = self.stash_at(repo, index)?;
        let rec = Recording::new(
            OperationKind::StashDrop,
            format!("Drop “{}”", record.message),
        )
        .with_stash(Some(record));
        self.journal
            .record(repo, rec, || self.git.stash_writer.drop_stash(repo, index))
    }

    /// Fetches (nothing to undo, not journaled).
    pub fn fetch(
        &self,
        repo: &RepoPath,
        request: &FetchRequest,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
    ) -> Result<(), OpError> {
        Ok(self.git.remote.fetch(repo, request, progress, cancel)?)
    }

    /// Fetches every remote unattended; returns whether any ref moved.
    pub fn fetch_background(&self, repo: &RepoPath, cancel: &CancelToken) -> Result<bool, OpError> {
        Ok(self.git.remote.fetch_background(repo, cancel)?)
    }

    /// Pulls the current branch (the local part is undoable).
    pub fn pull(
        &self,
        repo: &RepoPath,
        mode: PullMode,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
        batch: Option<BatchId>,
    ) -> Result<(), OpError> {
        let rec = Recording::new(OperationKind::Pull, "Pull").in_batch(batch);
        self.journal.record(repo, rec, || {
            self.git.remote.pull(repo, mode, progress, cancel)
        })
    }

    /// Pushes; the remote-tracking ref is recorded for compensating actions.
    pub fn push(
        &self,
        repo: &RepoPath,
        request: &PushRequest,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
        batch: Option<BatchId>,
    ) -> Result<(), OpError> {
        let renamed = self.same_name_push(repo, request)?;
        let request = renamed.as_ref().unwrap_or(request);
        let (remote, branch) = self.push_target(repo, request)?;
        let rec = Recording::new(OperationKind::Push, format!("Push {branch} to {remote}"))
            .with_refs([format!("refs/remotes/{remote}/{branch}")])
            .in_batch(batch);
        self.journal.record(repo, rec, || {
            self.git.remote.push(repo, request, progress, cancel)
        })
    }

    /// A plain push (no remote, no refspec) of a branch whose upstream has
    /// another name, typically a branch made from `origin/develop` that
    /// tracks it: Git refuses it (`push.default=simple`), and pushing to
    /// the upstream would put the branch's commits on `develop`. It goes to
    /// the branch of the same name on the upstream's remote instead, which
    /// becomes the upstream. `None` for any other push.
    fn same_name_push(
        &self,
        repo: &RepoPath,
        request: &PushRequest,
    ) -> Result<Option<PushRequest>, OpError> {
        if request.remote.is_some() || request.refspec.is_some() {
            return Ok(None);
        }
        let summary = self.git.status.summary(repo)?;
        let (Some(current), Some(upstream)) = (summary.head.branch(), &summary.upstream) else {
            return Ok(None);
        };
        let remotes = self.git.remotes.remotes(repo)?;
        let names: Vec<&str> = remotes.iter().map(|r| r.name.as_str()).collect();
        let (remote, branch) = split_remote_ref(&upstream.name, &names);
        if branch == current || !names.contains(&remote) {
            return Ok(None);
        }
        Ok(Some(PushRequest {
            remote: Some(remote.to_owned()),
            refspec: Some(current.to_owned()),
            set_upstream: true,
            ..request.clone()
        }))
    }

    /// Where a push goes: the remote and the remote branch, whose tracking
    /// ref is recorded for compensating actions. A push without remote nor
    /// refspec follows the branch's upstream, as `git push` does.
    fn push_target(
        &self,
        repo: &RepoPath,
        request: &PushRequest,
    ) -> Result<(String, String), OpError> {
        let summary = self.git.status.summary(repo)?;
        let current = summary.head.branch().map(str::to_owned);
        if request.remote.is_none()
            && request.refspec.is_none()
            && let Some(upstream) = &summary.upstream
        {
            let remotes = self.git.remotes.remotes(repo)?;
            let names: Vec<&str> = remotes.iter().map(|r| r.name.as_str()).collect();
            let (remote, branch) = split_remote_ref(&upstream.name, &names);
            return Ok((remote.to_owned(), branch.to_owned()));
        }
        let remote = request.remote.clone().unwrap_or_else(|| "origin".into());
        let branch = match request.refspec.as_deref().map(push_destination) {
            Some(dst) if dst != "HEAD" => dst.to_owned(),
            _ => current.ok_or_else(|| {
                OpError::Refused("cannot push a detached HEAD without a refspec".into())
            })?,
        };
        Ok((remote, branch))
    }

    /// Resets `HEAD` (hard resets snapshot the worktree first).
    pub fn reset(&self, repo: &RepoPath, target: &str, mode: ResetMode) -> Result<(), OpError> {
        let mut rec = Recording::new(
            OperationKind::Reset,
            format!("Reset ({mode:?}) to {target}"),
        );
        if mode == ResetMode::Hard {
            rec = rec.snapshot_worktree();
        }
        self.journal
            .record(repo, rec, || self.git.ref_writer.reset(repo, target, mode))
    }

    /// Reverts a commit.
    pub fn revert(&self, repo: &RepoPath, commit: Oid) -> Result<(), OpError> {
        let rec = Recording::new(OperationKind::Revert, format!("Revert {}", commit.short(8)));
        self.journal
            .record(repo, rec, || self.git.rewriter.revert(repo, commit))
    }

    /// The commits a squash from `oldest` to `newest` takes and the
    /// message it proposes; fails, with the reason, when they cannot be
    /// squashed.
    pub fn squash_preview(
        &self,
        repo: &RepoPath,
        oldest: Oid,
        newest: Oid,
    ) -> Result<archipel_model::history::SquashPreview, OpError> {
        Ok(self.git.rewriter.squash_preview(repo, oldest, newest)?)
    }

    /// Squashes the commits from `oldest` to `newest` of the current
    /// branch into one commit with `message`.
    pub fn squash(
        &self,
        repo: &RepoPath,
        oldest: Oid,
        newest: Oid,
        message: &str,
    ) -> Result<(), OpError> {
        let rec = Recording::new(
            OperationKind::Squash,
            format!("Squash {}..{}", oldest.short(8), newest.short(8)),
        );
        self.journal.record(repo, rec, || {
            self.git
                .rewriter
                .squash(repo, oldest, newest, message)
                .map(drop)
        })
    }

    /// Gives `commit` of the current branch `message`; the commits after
    /// it are rewritten on top, unchanged.
    pub fn reword(&self, repo: &RepoPath, commit: Oid, message: &str) -> Result<(), OpError> {
        let rec = Recording::new(OperationKind::Reword, format!("Reword {}", commit.short(8)));
        self.journal.record(repo, rec, || {
            self.git.rewriter.reword(repo, commit, message).map(drop)
        })
    }

    /// Merges `rev` into the current branch.
    pub fn merge(&self, repo: &RepoPath, rev: &str, mode: MergeMode) -> Result<(), OpError> {
        let rec = Recording::new(OperationKind::Merge, format!("Merge {rev}"));
        self.journal
            .record(repo, rec, || self.git.rewriter.merge(repo, rev, mode))
    }

    /// The commits an interactive rebase of the current branch onto `onto`
    /// works on, oldest first, with their messages; fails, with the
    /// reason, when it cannot rework them (a merge among them, none).
    pub fn rebase_commits(
        &self,
        repo: &RepoPath,
        onto: &str,
    ) -> Result<Vec<archipel_model::history::RebaseCommit>, OpError> {
        Ok(self.git.rewriter.rebase_commits(repo, onto)?)
    }

    /// Rebases the current branch onto `onto` with `steps` (an interactive
    /// rebase); stops on a conflict as a rebase does.
    pub fn interactive_rebase(
        &self,
        repo: &RepoPath,
        onto: &str,
        steps: &[archipel_model::requests::RebaseStep],
    ) -> Result<(), OpError> {
        let rec = Recording::new(
            OperationKind::Rebase,
            format!("Interactive rebase onto {onto}"),
        );
        self.journal.record(repo, rec, || {
            self.git.rewriter.interactive_rebase(repo, onto, steps)
        })
    }

    /// Rebases the current branch onto `onto`.
    pub fn rebase(&self, repo: &RepoPath, onto: &str) -> Result<(), OpError> {
        let rec = Recording::new(OperationKind::Rebase, format!("Rebase onto {onto}"));
        self.journal
            .record(repo, rec, || self.git.rewriter.rebase(repo, onto))
    }

    /// Cherry-picks commits onto the current branch.
    pub fn cherry_pick(&self, repo: &RepoPath, commits: &[Oid]) -> Result<(), OpError> {
        let rec = Recording::new(
            OperationKind::CherryPick,
            format!("Cherry-pick {} commit(s)", commits.len()),
        );
        self.journal
            .record(repo, rec, || self.git.rewriter.cherry_pick(repo, commits))
    }

    /// Fast-forwards a branch that is not checked out to `target`.
    pub fn fast_forward(&self, repo: &RepoPath, branch: &str, target: Oid) -> Result<(), OpError> {
        let name = branch_ref(branch);
        let current = self
            .git
            .refs
            .resolve(repo, &name)?
            .ok_or_else(|| OpError::Refused(format!("no branch {branch}")))?;
        if !self.git.history.is_ancestor(repo, current, target)? {
            return Err(OpError::Refused(format!(
                "{branch} cannot be fast-forwarded: histories diverged"
            )));
        }
        if self.git.status.summary(repo)?.head.branch() == Some(branch) {
            return self.merge(repo, &target.to_hex(), MergeMode::FastForwardOnly);
        }
        let rec = Recording::new(OperationKind::FastForward, format!("Fast-forward {branch}"))
            .with_refs([name.clone()]);
        self.journal.record(repo, rec, || {
            self.git
                .ref_writer
                .update_ref(repo, &name, Some(target), Some(current))
        })
    }

    /// Continues, aborts or skips the operation in progress.
    pub fn sequence(&self, repo: &RepoPath, action: SequenceAction) -> Result<(), OpError> {
        Ok(self.git.rewriter.sequence(repo, action)?)
    }

    /// The base, ours and theirs versions of conflicted `path`.
    pub fn conflict_sides(&self, repo: &RepoPath, path: &str) -> Result<ConflictSides, OpError> {
        Ok(self.git.conflicts.conflict_sides(repo, path)?)
    }

    /// Marks conflicted `path` resolved with `contents` (written and
    /// staged), or deleted when `None`. With `expected`, refused when the
    /// file no longer holds those bytes (it changed since the merge view
    /// read it). Undoable: the undo brings the conflict back, with the file
    /// as it was.
    pub fn resolve_conflict(
        &self,
        repo: &RepoPath,
        path: &str,
        expected: Option<&[u8]>,
        contents: Option<&[u8]>,
    ) -> Result<(), OpError> {
        if let Some(expected) = expected
            && self.git.files.read_file(repo, path).ok().as_deref() != Some(expected)
        {
            return Err(OpError::Refused(format!(
                "{path} changed on disk since it was opened: reopen it to resolve"
            )));
        }
        let paths = [path.to_owned()];
        let label = match contents {
            Some(_) => format!("Resolve {path}"),
            None => format!("Resolve {path} (deleted)"),
        };
        let rec = Recording::new(OperationKind::Resolve, label).snapshot_paths(&paths);
        self.journal.record(repo, rec, || {
            self.git.conflicts.resolve_conflict(repo, path, contents)
        })
    }

    /// Opens the external merge tool.
    pub fn merge_tool(
        &self,
        repo: &RepoPath,
        path: Option<&str>,
        tool: Option<&str>,
    ) -> Result<(), OpError> {
        self.git
            .merge_tool
            .launch(repo, path, tool)
            .map_err(|e| match e {
                GitError::CommandFailed { .. } => OpError::Git(e),
                other => other.into(),
            })
    }

    /// The merge tool Git's configuration names (`merge.tool`), if any.
    pub fn configured_merge_tool(&self, repo: &RepoPath) -> Result<Option<String>, OpError> {
        Ok(self.git.merge_tool.configured_tool(repo)?)
    }

    /// The merge tools Git knows, the installed ones first.
    pub fn merge_tools(
        &self,
        repo: &RepoPath,
    ) -> Result<Vec<archipel_model::ports::MergeToolInfo>, OpError> {
        Ok(self.git.merge_tool.tools(repo)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_urls_git_would_misread_are_refused() {
        assert!(check_remote_url("origin", "https://example.com/a.git").is_ok());
        assert!(check_remote_url("origin", "git@example.com:a.git").is_ok());
        assert!(check_remote_url("origin", "../shared/a.git").is_ok());
        for (name, url) in [
            ("origin", ""),
            ("origin", "--upload-pack=evil"),
            ("origin", "https://example.com/a b.git"),
            ("origin", "https://example.com/a.git\u{7}"),
            ("", "https://example.com/a.git"),
            ("-f", "https://example.com/a.git"),
            ("my origin", "https://example.com/a.git"),
        ] {
            assert!(
                matches!(check_remote_url(name, url), Err(OpError::Refused(_))),
                "{name} {url}"
            );
        }
    }

    #[test]
    fn remote_names_with_slashes_are_matched_whole() {
        let remotes = ["origin", "team/fork"];
        assert_eq!(
            split_remote_ref("origin/feat/x", &remotes),
            ("origin", "feat/x")
        );
        assert_eq!(
            split_remote_ref("team/fork/main", &remotes),
            ("team/fork", "main")
        );
        assert_eq!(split_remote_ref("other/main", &remotes), ("other", "main"));
    }

    #[test]
    fn push_destination_of_refspecs() {
        assert_eq!(push_destination("feat"), "feat");
        assert_eq!(push_destination("+feat:refs/heads/main"), "main");
        assert_eq!(push_destination("HEAD"), "HEAD");
    }

    #[test]
    fn ignore_lines_are_appended_once_in_the_file_line_ending() {
        assert_eq!(with_ignore_line(b"", "*.log").unwrap(), b"*.log\n");
        assert_eq!(with_ignore_line(b"a\n", "*.log").unwrap(), b"a\n*.log\n");
        // No final newline: one is added before the pattern.
        assert_eq!(with_ignore_line(b"a", "*.log").unwrap(), b"a\n*.log\n");
        assert_eq!(
            with_ignore_line(b"a\r\nb", "*.log").unwrap(),
            b"a\r\nb\r\n*.log\r\n"
        );
        assert!(with_ignore_line(b"a\r\n*.log\r\n", "*.log").is_none());
        assert!(with_ignore_line(b"*.log", "*.log").is_none());
    }
}
