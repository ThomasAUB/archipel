//! Releasing a repository (issue #142): the version bump commit, the
//! annotated tag and the push of both, each step journaled in the
//! release's batch so the local part can be undone as one unit.
//!
//! The file edits are prepared by the caller (from the project's bump
//! rules); this module only checks nothing moved since, and applies them.

use archipel_model::journal::{BatchId, OperationKind};
use archipel_model::requests::{CommitMode, CommitRequest, PushRequest, TagRequest};
use archipel_model::{CancelToken, GitError, HeadState, Oid, ProgressSink, RepoPath};

use crate::actions::{RepoActions, split_remote_ref, tag_ref};
use crate::error::OpError;
use crate::journal::Recording;

/// A file the version bump rewrites.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileEdit {
    /// Path in the repo, `/`-separated.
    pub path: String,
    /// The bytes the edit was prepared from: the release is refused when
    /// the file no longer holds them.
    pub expected: Vec<u8>,
    /// The bumped bytes.
    pub contents: Vec<u8>,
}

/// What releasing one repository does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseRequest {
    /// The version bump; no bump commit when empty (tag only).
    pub edits: Vec<FileEdit>,
    /// Message of the bump commit.
    pub commit_message: String,
    /// Name of the annotated tag.
    pub tag: String,
    /// Message of the tag (the release notes).
    pub tag_message: String,
    /// Push the branch and the tag to the branch's upstream remote.
    pub push: bool,
}

/// Whether the release was pushed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PushState {
    /// Not asked for.
    Local,
    /// Branch and tag pushed to this remote.
    Pushed(String),
    /// The push failed: the commit and tag stay local, push them again.
    Failed(OpError),
}

/// A released repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Released {
    /// The bump commit, when there was something to bump.
    pub bump: Option<Oid>,
    /// The tag created.
    pub tag: String,
    /// Whether it reached the remote.
    pub push: PushState,
}

impl RepoActions {
    /// Releases `repo`: writes the bump edits and commits them, creates the
    /// annotated tag on `HEAD`, then pushes the branch and the tag when
    /// asked. Everything is checked first (branch, upstream, tag free,
    /// nothing staged, files as prepared): a refused release changes
    /// nothing. A failed push keeps the local commit and tag
    /// ([`PushState::Failed`]).
    pub fn release(
        &self,
        repo: &RepoPath,
        request: &ReleaseRequest,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
        batch: Option<BatchId>,
    ) -> Result<Released, OpError> {
        let remote = self.check_release(repo, request)?;
        if cancel.is_cancelled() {
            return Err(OpError::Cancelled);
        }
        let bump = if request.edits.is_empty() {
            None
        } else {
            Some(self.bump_commit(repo, request, batch, progress, cancel)?)
        };
        let message = if request.tag_message.trim().is_empty() {
            request.tag.clone()
        } else {
            request.tag_message.clone()
        };
        self.create_tag(
            repo,
            &TagRequest {
                name: request.tag.clone(),
                target: None,
                message: Some(message),
            },
            batch,
        )?;
        let push = match remote {
            None => PushState::Local,
            Some(remote) => {
                match self.push_to(repo, &remote, &request.tag, progress, cancel, batch) {
                    Ok(()) => PushState::Pushed(remote),
                    Err(e) => PushState::Failed(e),
                }
            }
        };
        Ok(Released {
            bump,
            tag: request.tag.clone(),
            push,
        })
    }

    /// Pushes the branch of a release made locally, then its `tag`, to the
    /// branch's upstream remote (retrying a failed push). Returns the remote.
    pub fn push_release(
        &self,
        repo: &RepoPath,
        tag: &str,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
    ) -> Result<String, OpError> {
        let git = self.ports();
        if git.refs.resolve(repo, &tag_ref(tag))?.is_none() {
            return Err(OpError::Refused(format!("tag {tag} no longer exists")));
        }
        let summary = git.status.summary(repo)?;
        let Some(upstream) = &summary.upstream else {
            return Err(OpError::Refused(
                "the branch has no upstream: publish it first".into(),
            ));
        };
        let remotes = git.remotes.remotes(repo)?;
        let names: Vec<&str> = remotes.iter().map(|r| r.name.as_str()).collect();
        let remote = split_remote_ref(&upstream.name, &names).0.to_owned();
        self.push_to(repo, &remote, tag, progress, cancel, None)?;
        Ok(remote)
    }

    /// Pushes the branch to its upstream (journaled), then `tag` to `remote`.
    fn push_to(
        &self,
        repo: &RepoPath,
        remote: &str,
        tag: &str,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
        batch: Option<BatchId>,
    ) -> Result<(), OpError> {
        self.push(repo, &PushRequest::default(), progress, cancel, batch)?;
        self.push_tag(repo, remote, tag, progress, cancel)
    }

    /// Why `repo` cannot be released as `request` asks, else the remote to
    /// push to (when pushing).
    fn check_release(
        &self,
        repo: &RepoPath,
        request: &ReleaseRequest,
    ) -> Result<Option<String>, OpError> {
        let git = self.ports();
        let summary = git.status.summary(repo)?;
        let branch = match &summary.head {
            HeadState::Branch(branch) => branch.clone(),
            HeadState::Detached(_) => {
                return Err(OpError::Refused(
                    "HEAD is detached: check out the branch to release".into(),
                ));
            }
            HeadState::Unborn(branch) => {
                return Err(OpError::Refused(format!(
                    "{branch} has no commit yet: nothing to release"
                )));
            }
        };
        if summary.in_progress.is_some() || summary.changes.conflicted > 0 {
            return Err(OpError::Refused(
                "an operation is in progress: finish or abort it first".into(),
            ));
        }
        if git.refs.resolve(repo, &tag_ref(&request.tag))?.is_some() {
            return Err(OpError::Refused(format!(
                "tag {} already exists",
                request.tag
            )));
        }
        let remote = if request.push {
            let Some(upstream) = &summary.upstream else {
                return Err(OpError::Refused(format!(
                    "{branch} has no upstream: publish it, or release without pushing"
                )));
            };
            let remotes = git.remotes.remotes(repo)?;
            let names: Vec<&str> = remotes.iter().map(|r| r.name.as_str()).collect();
            Some(split_remote_ref(&upstream.name, &names).0.to_owned())
        } else {
            None
        };
        if !request.edits.is_empty() {
            if summary.changes.staged > 0 {
                return Err(OpError::Refused(
                    "staged changes would go into the version bump commit: commit or unstage them first"
                        .into(),
                ));
            }
            for edit in &request.edits {
                if git.files.read_file(repo, &edit.path)? != edit.expected {
                    return Err(OpError::Refused(format!(
                        "{} changed since the release was prepared: prepare it again",
                        edit.path
                    )));
                }
            }
        }
        Ok(remote)
    }

    /// Writes the edits, stages and commits them (journaled as a
    /// [`OperationKind::VersionBump`]). On failure (a hook refusing the
    /// commit…) the files and the index are put back.
    fn bump_commit(
        &self,
        repo: &RepoPath,
        request: &ReleaseRequest,
        batch: Option<BatchId>,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
    ) -> Result<Oid, OpError> {
        let git = self.ports();
        let paths: Vec<String> = request.edits.iter().map(|e| e.path.clone()).collect();
        let summary = request.commit_message.lines().next().unwrap_or_default();
        let rec = Recording::new(OperationKind::VersionBump, format!("Commit “{summary}”"))
            .in_batch(batch);
        self.journal().record(repo, rec, || {
            let mut written = 0;
            let result = (|| -> Result<Oid, GitError> {
                for edit in &request.edits {
                    git.files.write_file(repo, &edit.path, &edit.contents)?;
                    written += 1;
                }
                git.index.stage(repo, &paths)?;
                git.commits.commit_watched(
                    repo,
                    &CommitRequest {
                        message: request.commit_message.clone(),
                        mode: CommitMode::New,
                    },
                    progress,
                    cancel,
                )
            })();
            if result.is_err() {
                // Best effort: the error reported is the one that stopped
                // the bump, not a failure to put things back.
                let _ = git.index.unstage(repo, &paths);
                for edit in &request.edits[..written] {
                    let _ = git.files.write_file(repo, &edit.path, &edit.expected);
                }
            }
            result
        })
    }
}
