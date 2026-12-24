//! Git access, split by role (ARCHITECTURE §3.1).
//!
//! Contract shared by every trait in this module:
//! * implementations are `Send + Sync` and may be called concurrently for
//!   **different** repositories; writes to the same repository must be
//!   serialized by the caller (the `archipel-ops` scheduler does it);
//! * calls are blocking: callers run them off the UI thread;
//! * long calls take a [`CancelToken`] and return [`GitError::Cancelled`] when
//!   it fires; errors carry the exact command and stderr when a CLI is involved.

use std::ops::ControlFlow;
use std::path::Path;

use crate::cancel::{CancelToken, NoProgress, ProgressSink};
use crate::changes::{ConflictSides, FileChange};
use crate::diff::{FileDiff, NumStat};
use crate::error::GitError;
use crate::file_history::{Blame, BlameOptions, FileRevision};
use crate::forecast::{MergeForecast, MergeStrategy};
use crate::history::{CommitMeta, CommitText, SquashPreview, TopologyNode, WalkOrder};
use crate::ids::{Oid, RepoPath};
use crate::journal::RefSnapshot;
use crate::refs::{BranchInfo, RefTip, StashEntry, TagInfo};
use crate::requests::{
    CheckoutTarget, CommitRequest, DeleteMode, FetchRequest, MergeMode, PatchDirection, PullMode,
    PushRequest, ResetMode, SequenceAction, StashApplyMode, StashRequest, SubmoduleAdd,
    SubmoduleUpdate, TagRequest,
};
use crate::stats::{CommitRecord, RepoStorage, TreeFile};
use crate::submodule::SubmoduleInfo;
use crate::summary::RepoSummary;
use crate::time::Timestamp;
use crate::tree::TreeEntry;
use crate::worktree::{WorktreeAddRequest, WorktreeInfo};

/// Reads the dashboard summary and the working copy changes.
pub trait StatusReader: Send + Sync {
    /// Computes the full dashboard row of a repository.
    fn summary(&self, repo: &RepoPath) -> Result<RepoSummary, GitError>;
    /// Lists changed paths of the working copy (staged, unstaged, untracked, conflicted).
    fn changes(&self, repo: &RepoPath) -> Result<Vec<FileChange>, GitError>;
}

/// Reads branches, tags and ref positions.
pub trait RefReader: Send + Sync {
    /// Local and remote-tracking branches.
    fn branches(&self, repo: &RepoPath) -> Result<Vec<BranchInfo>, GitError>;
    /// Tags, peeled to commits.
    fn tags(&self, repo: &RepoPath) -> Result<Vec<TagInfo>, GitError>;
    /// Every ref pointing into the history (graph badges), including `HEAD`.
    fn ref_tips(&self, repo: &RepoPath) -> Result<Vec<RefTip>, GitError>;
    /// The commits `HEAD`'s reflog reaches and none of `tips` does, as
    /// [`RefKind::Reflog`](crate::refs::RefKind::Reflog) tips: the latest
    /// of each lost line of history (the others are its ancestors), named
    /// after its most recent reflog entry (`HEAD@{3}`), newest first.
    /// None without a reflog.
    fn reflog_tips(&self, repo: &RepoPath, tips: &[RefTip]) -> Result<Vec<RefTip>, GitError> {
        let _ = (repo, tips);
        Ok(Vec::new())
    }
    /// Resolves a revision (`HEAD`, a branch, a short id…) to a commit.
    fn resolve(&self, repo: &RepoPath, rev: &str) -> Result<Option<Oid>, GitError>;
    /// Records `HEAD` and the given full ref names (for the undo journal).
    fn snapshot(&self, repo: &RepoPath, refs: &[String]) -> Result<RefSnapshot, GitError>;
}

/// A configured remote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteInfo {
    /// Remote name (`origin`).
    pub name: String,
    /// Fetch URL (`remote.<name>.url`), also the push URL unless
    /// [`Self::push_url`] is set.
    pub url: String,
    /// Separate push URL (`remote.<name>.pushurl`), if any.
    pub push_url: Option<String>,
}

impl RemoteInfo {
    /// Where pushes go: the separate push URL, else the fetch URL.
    #[must_use]
    pub fn effective_push_url(&self) -> &str {
        self.push_url.as_deref().unwrap_or(&self.url)
    }
}

/// Which URL of a remote a change sets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum RemoteUrlScope {
    /// Fetch and push: the fetch URL, any separate push URL dropped.
    #[default]
    Both,
    /// Fetch only: pushes keep going where they went.
    Fetch,
    /// Push only (`remote.<name>.pushurl`): fetches keep their URL.
    Push,
}

/// Reads remote configuration.
pub trait RemoteReader: Send + Sync {
    /// Configured remotes.
    fn remotes(&self, repo: &RepoPath) -> Result<Vec<RemoteInfo>, GitError>;
}

/// Writes remote configuration (no network).
pub trait RemoteWriter: Send + Sync {
    /// Points the `scope` URL(s) of remote `name` at `url`, adding the
    /// remote (fetch and push URL) when it does not exist. A push URL
    /// equal to the fetch URL is dropped: pushes then follow the fetch URL.
    fn set_remote_url(
        &self,
        repo: &RepoPath,
        name: &str,
        url: &str,
        scope: RemoteUrlScope,
    ) -> Result<(), GitError>;
}

/// Reads the commit history in a streamed, bounded-memory way.
pub trait HistoryReader: Send + Sync {
    /// Streams the topology reachable from every ref and `HEAD`, children
    /// before parents. The sink returns `Break` to stop early.
    fn walk_topology(
        &self,
        repo: &RepoPath,
        order: WalkOrder,
        sink: &mut dyn FnMut(TopologyNode) -> ControlFlow<()>,
        cancel: &CancelToken,
    ) -> Result<(), GitError>;
    /// [`walk_topology`](Self::walk_topology), also from the commits
    /// `extra` (the reflog's lost commits). The default ignores them.
    fn walk_topology_with(
        &self,
        repo: &RepoPath,
        order: WalkOrder,
        extra: &[Oid],
        sink: &mut dyn FnMut(TopologyNode) -> ControlFlow<()>,
        cancel: &CancelToken,
    ) -> Result<(), GitError> {
        let _ = extra;
        self.walk_topology(repo, order, sink, cancel)
    }
    /// The topology reachable from `starts` only (a graph whose branches
    /// are muted or solo), children before parents. The default walks from
    /// every ref as well.
    fn walk_topology_from(
        &self,
        repo: &RepoPath,
        order: WalkOrder,
        starts: &[Oid],
        sink: &mut dyn FnMut(TopologyNode) -> ControlFlow<()>,
        cancel: &CancelToken,
    ) -> Result<(), GitError> {
        self.walk_topology_with(repo, order, starts, sink, cancel)
    }
    /// Loads display metadata for the given commits (in the same order).
    fn commit_meta(&self, repo: &RepoPath, oids: &[Oid]) -> Result<Vec<CommitMeta>, GitError>;
    /// Full message of a commit, trailing newlines trimmed.
    fn commit_message(&self, repo: &RepoPath, commit: Oid) -> Result<String, GitError>;
    /// Metadata and full message of the given commits (in the same order),
    /// for history search: one read per commit.
    fn commit_texts(&self, repo: &RepoPath, oids: &[Oid]) -> Result<Vec<CommitText>, GitError>;
    /// Whether `ancestor` is reachable from `descendant`.
    fn is_ancestor(
        &self,
        repo: &RepoPath,
        ancestor: Oid,
        descendant: Oid,
    ) -> Result<bool, GitError>;

    /// The commits reachable from `tip` and not from `since` (`since..tip`,
    /// all of `tip`'s history when `None`), newest first, at most `limit`:
    /// the unreleased commits of a release. The default walks the whole
    /// topology; a backend answers it with one `git log`.
    fn commits_between(
        &self,
        repo: &RepoPath,
        since: Option<Oid>,
        tip: Oid,
        limit: usize,
        cancel: &CancelToken,
    ) -> Result<Vec<CommitText>, GitError> {
        let mut order = Vec::new();
        let mut parents = std::collections::HashMap::new();
        self.walk_topology(
            repo,
            WalkOrder::Topological,
            &mut |node| {
                order.push(node.oid);
                parents.insert(node.oid, node.parents);
                ControlFlow::Continue(())
            },
            cancel,
        )?;
        let reach = |start: Oid| {
            let mut seen = std::collections::HashSet::new();
            let mut stack = vec![start];
            while let Some(oid) = stack.pop() {
                if seen.insert(oid) {
                    stack.extend(parents.get(&oid).into_iter().flatten().copied());
                }
            }
            seen
        };
        let wanted = reach(tip);
        let excluded = since.map(reach).unwrap_or_default();
        let oids: Vec<Oid> = order
            .into_iter()
            .filter(|o| wanted.contains(o) && !excluded.contains(o))
            .take(limit)
            .collect();
        self.commit_texts(repo, &oids)
    }
}

/// Per-commit line statistics, for churn statistics.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitChurn {
    /// Commit id.
    pub oid: Oid,
    /// Author email.
    pub author_email: String,
    /// Author date.
    pub author_time: Timestamp,
    /// Lines changed per path (empty for merges).
    pub files: Vec<NumStat>,
}

/// Streams per-commit churn (`git log --numstat`).
pub trait ChurnReader: Send + Sync {
    /// Streams commits reachable from `HEAD` and not from `since`, newest first.
    fn walk_churn(
        &self,
        repo: &RepoPath,
        since: Option<Oid>,
        sink: &mut dyn FnMut(CommitChurn) -> ControlFlow<()>,
        cancel: &CancelToken,
    ) -> Result<(), GitError>;

    /// Streams the commits reachable from `rev`, newest first, with their
    /// parents, author and line changes (repository statistics). The default
    /// streams nothing.
    fn walk_records(
        &self,
        repo: &RepoPath,
        rev: &str,
        sink: &mut dyn FnMut(CommitRecord) -> ControlFlow<()>,
        cancel: &CancelToken,
    ) -> Result<(), GitError> {
        let _ = (repo, rev, sink, cancel);
        Ok(())
    }

    /// Number of commits reachable from `rev` and not from `exclude`
    /// (`git rev-list --count rev ^exclude`). The default does not know.
    fn count_commits(
        &self,
        repo: &RepoPath,
        rev: &str,
        exclude: Oid,
    ) -> Result<Option<u64>, GitError> {
        let _ = (repo, rev, exclude);
        Ok(None)
    }

    /// What the repository weighs on disk, with its `largest` biggest blobs.
    /// The default reports nothing.
    fn storage(
        &self,
        repo: &RepoPath,
        largest: usize,
        cancel: &CancelToken,
    ) -> Result<RepoStorage, GitError> {
        let _ = (repo, largest, cancel);
        Ok(RepoStorage::default())
    }

    /// The text files of the tree at `rev` with their line counts (binary
    /// files left out) and their `linguist-*` attributes. The default
    /// lists nothing.
    fn tree_files(
        &self,
        repo: &RepoPath,
        rev: &str,
        cancel: &CancelToken,
    ) -> Result<Vec<TreeFile>, GitError> {
        let _ = (repo, rev, cancel);
        Ok(Vec::new())
    }
}

/// Where a range diff starts, below its newest commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RangeStart {
    /// From the first parent of this commit (the empty tree for a root
    /// commit): the diff holds this commit's changes.
    ParentOf(Oid),
    /// From this commit: the diff holds only what came after it.
    At(Oid),
}

impl RangeStart {
    /// The commit the range starts from or after.
    #[must_use]
    pub fn commit(self) -> Oid {
        match self {
            Self::ParentOf(oid) | Self::At(oid) => oid,
        }
    }
}

/// Which side of the working copy to diff.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffSide {
    /// `HEAD` ↔ index (`git diff --cached`).
    Staged,
    /// Index ↔ worktree (`git diff`).
    Unstaged,
}

/// Reads diffs.
pub trait DiffReader: Send + Sync {
    /// Diff of a commit against its first parent (or the empty tree).
    fn commit_diff(&self, repo: &RepoPath, commit: Oid) -> Result<Vec<FileDiff>, GitError>;
    /// Changes from `start` to `newest`: of the commits from the oldest
    /// one to `newest`, both included ([`RangeStart::ParentOf`]), or
    /// between the two ([`RangeStart::At`]).
    fn range_diff(
        &self,
        repo: &RepoPath,
        start: RangeStart,
        newest: Oid,
    ) -> Result<Vec<FileDiff>, GitError>;
    /// The commits whose changes [`range_diff`](Self::range_diff) of
    /// `start` and `newest` holds: `(applied, undone)`, the commits
    /// `newest` reaches and the start does not, then the other way round
    /// (when they are on different lines, the diff takes those back). The
    /// default finds none.
    fn range_commits(
        &self,
        repo: &RepoPath,
        start: RangeStart,
        newest: Oid,
    ) -> Result<(Vec<Oid>, Vec<Oid>), GitError> {
        let _ = (repo, start, newest);
        Ok((Vec::new(), Vec::new()))
    }
    /// Working copy diff, optionally limited to one path.
    fn worktree_diff(
        &self,
        repo: &RepoPath,
        side: DiffSide,
        path: Option<&str>,
    ) -> Result<Vec<FileDiff>, GitError>;
    /// Lines added and removed in each staged file (`git diff --cached
    /// --numstat`), without the diff itself. The default finds none.
    fn staged_numstat(&self, repo: &RepoPath) -> Result<Vec<NumStat>, GitError> {
        let _ = repo;
        Ok(Vec::new())
    }
}

/// Reads the stash list.
pub trait StashReader: Send + Sync {
    /// Stash entries, newest first.
    fn stashes(&self, repo: &RepoPath) -> Result<Vec<StashEntry>, GitError>;
}

/// Creates commits. Hooks and signing run as in the user's terminal.
pub trait CommitWriter: Send + Sync {
    /// Commits the index (or amends `HEAD`) and returns the new commit id.
    /// The hooks it runs are reported to `progress`. Cancelling stops Git
    /// before it commits; a hook already running may end on its own.
    fn commit_watched(
        &self,
        repo: &RepoPath,
        request: &CommitRequest,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
    ) -> Result<Oid, GitError>;

    /// [`Self::commit_watched`] with nobody watching.
    fn commit(&self, repo: &RepoPath, request: &CommitRequest) -> Result<Oid, GitError> {
        self.commit_watched(repo, request, &NoProgress, &CancelToken::new())
    }
}

/// Reads and writes files of the worktree as raw bytes (the diff view's
/// file editor). `path` is relative to the repository root, `/`-separated,
/// as in [`FileChange::path`]; a path leaving the worktree is refused.
pub trait WorktreeFiles: Send + Sync {
    /// The bytes of `path`.
    fn read_file(&self, repo: &RepoPath, path: &str) -> Result<Vec<u8>, GitError>;
    /// Replaces the bytes of `path` (an existing file).
    fn write_file(&self, repo: &RepoPath, path: &str, contents: &[u8]) -> Result<(), GitError>;
    /// Creates `path` with `contents`; refused when it already exists.
    fn create_file(&self, repo: &RepoPath, path: &str, contents: &[u8]) -> Result<(), GitError>;
}

/// Lists and reads the files of a repository at a commit or in the
/// working copy (the repo view's file browser). Paths are relative to the
/// repository root and `/`-separated.
pub trait TreeReader: Send + Sync {
    /// Every file of the tree of `commit`, or, when `None`, of the working
    /// copy (tracked files and untracked ones not ignored), sorted by path.
    /// Submodules are listed as entries, not walked into.
    fn list_files(&self, repo: &RepoPath, commit: Option<Oid>) -> Result<Vec<TreeEntry>, GitError>;
    /// The lines of the tracked text files of the working copy holding
    /// `text` (taken literally), as `(path, line number, line)`, at most
    /// `limit`: the copies of an old version left after a release's bump.
    /// None by default.
    fn search_text(
        &self,
        repo: &RepoPath,
        text: &str,
        limit: usize,
    ) -> Result<Vec<(String, usize, String)>, GitError> {
        let _ = (repo, text, limit);
        Ok(Vec::new())
    }
    /// The bytes of `path` in the tree of `commit`.
    fn read_blob(&self, repo: &RepoPath, commit: Oid, path: &str) -> Result<Vec<u8>, GitError>;
    /// The bytes of `path` as staged in the index (stage 0).
    fn read_index_blob(&self, repo: &RepoPath, path: &str) -> Result<Vec<u8>, GitError>;
}

/// Reads the history of one file (the file browser's History and Blame).
/// Paths are relative to the repository root and `/`-separated. Both calls
/// can be long on big histories: they return [`GitError::Cancelled`] once
/// `cancel` fires.
pub trait FileHistoryReader: Send + Sync {
    /// The commits that touched `path`, newest first, following renames,
    /// walking back from `from` (`HEAD` when `None`): `limit` of them after
    /// skipping the first `skip`, for paging.
    fn file_log(
        &self,
        repo: &RepoPath,
        path: &str,
        from: Option<Oid>,
        skip: usize,
        limit: usize,
        cancel: &CancelToken,
    ) -> Result<Vec<FileRevision>, GitError>;
    /// Who last changed each line of `path` as it is at commit `at`, or,
    /// when `None`, in the working copy (uncommitted lines included).
    fn blame(
        &self,
        repo: &RepoPath,
        path: &str,
        at: Option<Oid>,
        options: BlameOptions,
        cancel: &CancelToken,
    ) -> Result<Blame, GitError>;
}

/// Modifies the index and the worktree.
pub trait IndexWriter: Send + Sync {
    /// Stages whole paths (`git add`).
    fn stage(&self, repo: &RepoPath, paths: &[String]) -> Result<(), GitError>;
    /// Unstages whole paths (`git restore --staged`).
    fn unstage(&self, repo: &RepoPath, paths: &[String]) -> Result<(), GitError>;
    /// Applies a unified-diff patch to the index (hunk / line staging).
    fn apply_patch(
        &self,
        repo: &RepoPath,
        patch: &str,
        direction: PatchDirection,
    ) -> Result<(), GitError>;
    /// Discards part of the worktree changes: applies a patch of the
    /// unstaged diff in reverse to the worktree (hunk / line discard).
    fn discard_patch(&self, repo: &RepoPath, patch: &str) -> Result<(), GitError>;
    /// Discards worktree changes of paths (tracked: restore; untracked: delete).
    fn discard(&self, repo: &RepoPath, paths: &[String]) -> Result<(), GitError>;
}

/// Branch operations.
pub trait BranchWriter: Send + Sync {
    /// Checks out a branch or commit.
    fn checkout(&self, repo: &RepoPath, target: &CheckoutTarget) -> Result<(), GitError>;
    /// Creates a branch at `start` (`HEAD` when `None`).
    fn create_branch(
        &self,
        repo: &RepoPath,
        name: &str,
        start: Option<&str>,
    ) -> Result<(), GitError>;
    /// Renames a branch.
    fn rename_branch(&self, repo: &RepoPath, old: &str, new: &str) -> Result<(), GitError>;
    /// Deletes a branch.
    fn delete_branch(&self, repo: &RepoPath, name: &str, mode: DeleteMode) -> Result<(), GitError>;
    /// Sets (or unsets with `None`) the upstream of a branch.
    fn set_upstream(
        &self,
        repo: &RepoPath,
        branch: &str,
        upstream: Option<&str>,
    ) -> Result<(), GitError>;
}

/// Tag operations.
pub trait TagWriter: Send + Sync {
    /// Creates a lightweight or annotated tag.
    fn create_tag(&self, repo: &RepoPath, request: &TagRequest) -> Result<(), GitError>;
    /// Deletes a tag.
    fn delete_tag(&self, repo: &RepoPath, name: &str) -> Result<(), GitError>;
}

/// Low-level ref moves, used by reset and undo.
pub trait RefWriter: Send + Sync {
    /// Sets (or deletes with `None`) a full ref, optionally checking its old value.
    fn update_ref(
        &self,
        repo: &RepoPath,
        name: &str,
        new: Option<Oid>,
        expected_old: Option<Oid>,
    ) -> Result<(), GitError>;
    /// Points `HEAD` symbolically at a full branch ref without touching the worktree.
    fn set_symbolic_head(&self, repo: &RepoPath, branch_ref: &str) -> Result<(), GitError>;
    /// `git reset` to a commit-ish.
    fn reset(&self, repo: &RepoPath, target: &str, mode: ResetMode) -> Result<(), GitError>;
}

/// A stash cut in two ([`StashWriter::stash_split_paths`]), each half a
/// stash commit made on the same commit, neither of them listed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StashSplit {
    /// The changes of the files asked for.
    pub taken: Oid,
    /// The other ones; `None` when there are none.
    pub left: Option<Oid>,
}

/// Stash operations.
pub trait StashWriter: Send + Sync {
    /// Pushes a new stash; returns `false` when there was nothing to stash.
    fn stash_push(&self, repo: &RepoPath, request: &StashRequest) -> Result<bool, GitError>;
    /// Applies (or pops) the stash at `index`.
    fn stash_apply(
        &self,
        repo: &RepoPath,
        index: u32,
        mode: StashApplyMode,
    ) -> Result<(), GitError>;
    /// Applies the stash at `index` and keeps it, restoring which changes
    /// were staged (`git stash apply --index`).
    fn stash_apply_index(&self, repo: &RepoPath, index: u32) -> Result<(), GitError>;
    /// Drops the stash at `index`.
    fn drop_stash(&self, repo: &RepoPath, index: u32) -> Result<(), GitError>;
    /// Stores a stash commit back into the stash list (undo of drop).
    fn stash_store(&self, repo: &RepoPath, oid: Oid, message: &str) -> Result<(), GitError>;
    /// Makes a stash commit of the changes of `paths` only, staged and not
    /// (untracked files and folders included), on top of what the stash
    /// `onto` holds, if given. It is neither stored in the stash list nor
    /// are the files changed. Refused when `onto` was not made on `HEAD` or
    /// already holds one of the files, when a path is conflicted or a
    /// submodule, and when nothing changed.
    fn stash_create_paths(
        &self,
        repo: &RepoPath,
        paths: &[String],
        onto: Option<Oid>,
        message: &str,
    ) -> Result<Oid, GitError>;
    /// Takes the changes of `paths` out of the index and the worktree, once
    /// stashed: back to `HEAD`, or removed when it does not have them.
    fn stash_clear_paths(&self, repo: &RepoPath, paths: &[String]) -> Result<(), GitError>;
    /// Cuts the stash `stash` in two: the changes of the files `paths`, and
    /// the others. The stash list and the worktree are left alone. Refused
    /// when it does not hold one of the files.
    fn stash_split_paths(
        &self,
        repo: &RepoPath,
        stash: Oid,
        paths: &[String],
        message: &str,
    ) -> Result<StashSplit, GitError>;
    /// Applies a stash commit, listed or not.
    fn stash_apply_commit(&self, repo: &RepoPath, oid: Oid) -> Result<(), GitError>;
}

/// Worktree snapshots taken before destructive operations, so undo can
/// bring the files back. Snapshots are dangling commits: they never show in
/// the stash list or any ref.
pub trait WorktreeSnapshots: Send + Sync {
    /// Snapshots the worktree into a dangling stash commit without touching
    /// the stash list (`git stash create`); `None` when there is nothing to save.
    fn snapshot_worktree(&self, repo: &RepoPath) -> Result<Option<Oid>, GitError>;
    /// Snapshots the worktree content of `paths` (untracked files included,
    /// missing files recorded as deleted) into a dangling commit whose
    /// parent holds `HEAD`'s version: the diff between the two names the
    /// snapshotted paths. `None` when `paths` is empty.
    fn snapshot_paths(&self, repo: &RepoPath, paths: &[String]) -> Result<Option<Oid>, GitError>;
    /// Writes the paths of a [`Self::snapshot_paths`] snapshot back into the
    /// worktree, leaving the index and every other file alone. Refused when
    /// one of them has unstaged changes (it would overwrite newer work).
    fn restore_paths(&self, repo: &RepoPath, snapshot: Oid) -> Result<(), GitError>;
}

/// Creates repositories (issue #68).
pub trait RepoCreator: Send + Sync {
    /// Makes `dir` (created when missing) a new, empty repository, its
    /// first branch named `initial_branch` (Git's `init.defaultBranch` when
    /// `None`).
    fn init_repo(&self, dir: &Path, initial_branch: Option<&str>) -> Result<RepoPath, GitError>;
}

/// Network operations.
pub trait RemoteOps: Send + Sync {
    /// Fetches.
    fn fetch(
        &self,
        repo: &RepoPath,
        request: &FetchRequest,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
    ) -> Result<(), GitError>;
    /// Fetches every remote unattended (periodic background fetch): no
    /// progress, no automatic maintenance, remote-tracking branches deleted
    /// on their remote pruned. Returns whether any ref was updated (or
    /// pruned), so callers can skip work when nothing changed.
    fn fetch_background(&self, repo: &RepoPath, cancel: &CancelToken) -> Result<bool, GitError> {
        let request = FetchRequest {
            remote: None,
            prune: true,
        };
        self.fetch(repo, &request, &NoProgress, cancel)
            .map(|()| true)
    }
    /// Pulls the current branch.
    fn pull(
        &self,
        repo: &RepoPath,
        mode: PullMode,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
    ) -> Result<(), GitError>;
    /// Pushes.
    fn push(
        &self,
        repo: &RepoPath,
        request: &PushRequest,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
    ) -> Result<(), GitError>;
    /// Clones `url` into `dest`.
    fn clone_repo(
        &self,
        url: &str,
        dest: &Path,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
    ) -> Result<RepoPath, GitError>;
}

/// Merge, rebase, cherry-pick, revert, squash, reword and their continuation.
pub trait HistoryRewriter: Send + Sync {
    /// Merges `rev` into the current branch.
    fn merge(&self, repo: &RepoPath, rev: &str, mode: MergeMode) -> Result<(), GitError>;
    /// Rebases the current branch onto `onto`.
    fn rebase(&self, repo: &RepoPath, onto: &str) -> Result<(), GitError>;
    /// Cherry-picks commits in order.
    fn cherry_pick(&self, repo: &RepoPath, commits: &[Oid]) -> Result<(), GitError>;
    /// Reverts a commit.
    fn revert(&self, repo: &RepoPath, commit: Oid) -> Result<(), GitError>;
    /// The commits [`Self::squash`] would take from `oldest` to `newest`,
    /// and the message it proposes. Fails as the squash would.
    fn squash_preview(
        &self,
        repo: &RepoPath,
        oldest: Oid,
        newest: Oid,
    ) -> Result<SquashPreview, GitError>;
    /// Squashes the commits from `oldest` to `newest` (consecutive commits
    /// of the first-parent history of `HEAD`, no merge among them) into one
    /// commit with `message`, authored as `oldest`. The commits after
    /// `newest` are recreated on top with the same content. Every tree is
    /// kept, so the index and the worktree are not touched. Returns the
    /// new `HEAD`.
    fn squash(
        &self,
        repo: &RepoPath,
        oldest: Oid,
        newest: Oid,
        message: &str,
    ) -> Result<Oid, GitError>;
    /// Gives `commit` (of the first-parent history of `HEAD`) `message`.
    /// The commits after it are recreated on top with the same content;
    /// the index and the worktree are not touched. Returns the new `HEAD`.
    fn reword(&self, repo: &RepoPath, commit: Oid, message: &str) -> Result<Oid, GitError>;
    /// Continues, aborts or skips the operation in progress.
    fn sequence(&self, repo: &RepoPath, action: SequenceAction) -> Result<(), GitError>;
    /// The commits an interactive rebase of the current branch onto `onto`
    /// (a commit or a branch) works on: those of `HEAD` that `onto` lacks,
    /// oldest first, as `git rebase -i` lists them (commits whose changes
    /// `onto` already has left out). Refused when a merge is among them, or
    /// there are none.
    fn rebase_commits(
        &self,
        repo: &RepoPath,
        onto: &str,
    ) -> Result<Vec<crate::history::RebaseCommit>, GitError> {
        let _ = (repo, onto);
        Err(GitError::Unsupported("interactive rebase"))
    }
    /// Rebases the current branch onto `onto` with `steps`: each commit of
    /// [`rebase_commits`](Self::rebase_commits) exactly once, in the new
    /// order. Local changes are stashed and restored. Stops on a conflict
    /// as a rebase does: the operation is then in progress
    /// ([`sequence`](Self::sequence) continues or aborts it).
    fn interactive_rebase(
        &self,
        repo: &RepoPath,
        onto: &str,
        steps: &[crate::requests::RebaseStep],
    ) -> Result<(), GitError> {
        let _ = (repo, onto, steps);
        Err(GitError::Unsupported("interactive rebase"))
    }
}

/// Forecasts whether bringing a commit into another would conflict, in
/// memory (`git merge-tree`): the worktree, the index and the refs are never
/// touched (objects may be written, as dangling ones).
pub trait MergeForecaster: Send + Sync {
    /// The strategy `git pull` uses on `branch`: `branch.<name>.rebase`,
    /// else `pull.rebase`; a merge when neither is set.
    fn pull_strategy(&self, repo: &RepoPath, branch: &str) -> Result<MergeStrategy, GitError>;
    /// What bringing `theirs` into `ours` with `strategy` would conflict on
    /// (for a rebase: `ours`' own commits replayed onto `theirs`). Fails on
    /// unrelated histories.
    fn forecast(
        &self,
        repo: &RepoPath,
        ours: Oid,
        theirs: Oid,
        strategy: MergeStrategy,
        cancel: &CancelToken,
    ) -> Result<MergeForecast, GitError>;
    /// The paths changed on `theirs` since it forked from `ours` (what a
    /// pull would bring), sorted.
    fn incoming_paths(
        &self,
        repo: &RepoPath,
        ours: Oid,
        theirs: Oid,
    ) -> Result<Vec<String>, GitError>;
}

/// A merge tool `git mergetool --tool` accepts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeToolInfo {
    /// Its name (`meld`, `kdiff3`, `vscode`…).
    pub name: String,
    /// Git's description of it, if any.
    pub detail: String,
    /// Whether Git found it installed.
    pub available: bool,
}

/// Launches the user's external merge tool.
pub trait MergeToolLauncher: Send + Sync {
    /// Runs `git mergetool` for one path (all conflicts when `None`).
    fn launch(
        &self,
        repo: &RepoPath,
        path: Option<&str>,
        tool: Option<&str>,
    ) -> Result<(), GitError>;

    /// The merge tool Git's configuration names for `repo` (`merge.tool`),
    /// `None` when unset.
    fn configured_tool(&self, repo: &RepoPath) -> Result<Option<String>, GitError>;

    /// The merge tools Git knows (`git mergetool --tool-help`), the
    /// installed ones first.
    fn tools(&self, repo: &RepoPath) -> Result<Vec<MergeToolInfo>, GitError>;
}

/// Reads and resolves the conflicted paths of the index (the merge view).
/// `path` is relative to the repository root and `/`-separated.
pub trait ConflictResolver: Send + Sync {
    /// The three versions of conflicted `path` held by the index: base
    /// (stage 1), ours (stage 2) and theirs (stage 3). A side where the
    /// file does not exist (added on one side, deleted on the other) is
    /// `None`. Refused when `path` is not conflicted.
    fn conflict_sides(&self, repo: &RepoPath, path: &str) -> Result<ConflictSides, GitError>;
    /// Marks conflicted `path` resolved: `contents` is written to the
    /// worktree and staged, or, when `None`, the file is deleted from the
    /// worktree and the index. Git keeps the conflict in the index's
    /// resolve-undo record, which [`Self::unresolve_conflicts`] uses.
    fn resolve_conflict(
        &self,
        repo: &RepoPath,
        path: &str,
        contents: Option<&[u8]>,
    ) -> Result<(), GitError>;
    /// Undo of [`Self::resolve_conflict`]: brings back the conflict of
    /// `paths` in the index, and their worktree content from `snapshot` (a
    /// [`WorktreeSnapshots::snapshot_paths`] of them taken before
    /// resolving). Refused when one of them changed since it was resolved.
    fn unresolve_conflicts(
        &self,
        repo: &RepoPath,
        paths: &[String],
        snapshot: Oid,
    ) -> Result<(), GitError>;
}

/// Lists the submodules of a repository (spec §9).
pub trait SubmoduleReader: Send + Sync {
    /// Submodules declared by `repo` (one level), in path order. A repository
    /// without submodules returns an empty list, not an error.
    fn submodules(&self, repo: &RepoPath) -> Result<Vec<SubmoduleInfo>, GitError>;
}

/// Initializes and updates submodules (may clone: a network operation).
pub trait SubmoduleWriter: Send + Sync {
    /// `git submodule update` with the options of `request`.
    fn update_submodules(
        &self,
        repo: &RepoPath,
        request: &SubmoduleUpdate,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
    ) -> Result<(), GitError>;

    /// `git submodule add`: clones `request.url` at `request.path` and
    /// stages the new submodule (and `.gitmodules`) for the next commit.
    fn add_submodule(
        &self,
        repo: &RepoPath,
        request: &SubmoduleAdd,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
    ) -> Result<(), GitError>;

    /// Removes the submodule at `path` (relative, `/`-separated):
    /// `git submodule deinit` (refused when its working tree has local
    /// changes), `git rm` (staging the removal of the gitlink and of its
    /// `.gitmodules` section), then deletes its repository under
    /// `$GIT_DIR/modules`, so the path can be added again.
    fn remove_submodule(
        &self,
        repo: &RepoPath,
        path: &str,
        cancel: &CancelToken,
    ) -> Result<(), GitError>;
}

/// Lists the worktrees of a repository (WORKTREES.md §3).
pub trait WorktreeReader: Send + Sync {
    /// Every worktree of the repository `repo` belongs to (`repo` may be
    /// any of them): the main one first, then the linked ones in Git's
    /// order. A repository without linked worktrees returns its main one.
    fn worktrees(&self, repo: &RepoPath) -> Result<Vec<WorktreeInfo>, GitError>;
}

/// Creates, removes, locks and prunes worktrees (`git worktree …`). `repo`
/// is any worktree of the repository; worktree paths are absolute.
pub trait WorktreeWriter: Send + Sync {
    /// `git worktree add`: creates the worktree of `request`.
    fn add_worktree(&self, repo: &RepoPath, request: &WorktreeAddRequest) -> Result<(), GitError>;
    /// `git worktree remove` (`--force` with `force`: dirty or locked
    /// worktrees too; the caller has said what would be lost).
    fn remove_worktree(&self, repo: &RepoPath, path: &Path, force: bool) -> Result<(), GitError>;
    /// Locks (`Some(reason)`) or unlocks (`None`) a worktree.
    fn lock_worktree(
        &self,
        repo: &RepoPath,
        path: &Path,
        reason: Option<&str>,
    ) -> Result<(), GitError>;
    /// `git worktree prune`: forgets the worktrees whose folder is gone
    /// (locked ones are kept).
    fn prune_worktrees(&self, repo: &RepoPath) -> Result<(), GitError>;
    /// `git worktree move`.
    fn move_worktree(&self, repo: &RepoPath, from: &Path, to: &Path) -> Result<(), GitError>;
}

/// Copies a repository's local files (untracked or ignored: `.env`,
/// local configs) into another worktree of it (spec §10).
pub trait LocalFilesCopier: Send + Sync {
    /// Copies the files of worktree `from` matching `patterns` (`/`-relative
    /// globs: `*`, `?` within a component, `**` for any depth) to the same
    /// relative paths in worktree `to`, never overwriting an existing file
    /// and never following a link. Missing files are ignored. Returns the
    /// relative paths copied, sorted.
    fn copy_local_files(
        &self,
        from: &RepoPath,
        to: &RepoPath,
        patterns: &[String],
    ) -> Result<Vec<String>, GitError>;
}
