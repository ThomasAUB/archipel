//! Forge (GitHub, GitLab, …) vocabulary (spec §8): accounts, pull / merge
//! requests, CI and review state, repositories of an account.
//!
//! "Pull request" is used for both GitHub pull requests and GitLab merge
//! requests. Secrets never live in these types except [`ForgeToken`], whose
//! `Debug` output is redacted.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Id of a forge provider (`github`, `gitlab`). Open-ended so a fork can add
/// its own provider without touching this crate.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ForgeKind(pub String);

impl ForgeKind {
    /// GitHub and GitHub Enterprise Server.
    #[must_use]
    pub fn github() -> Self {
        Self("github".into())
    }

    /// GitLab (gitlab.com or self-hosted).
    #[must_use]
    pub fn gitlab() -> Self {
        Self("gitlab".into())
    }

    /// The id.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ForgeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Normalizes a host typed by the user: `https://Host.example/` →
/// `host.example` (the form remote URLs are matched against).
#[must_use]
pub fn normalize_host(host: &str) -> String {
    let host = host.trim();
    let host = host.split_once("://").map_or(host, |(_, rest)| rest);
    let host = host.split('/').next().unwrap_or(host);
    let host = host.rsplit('@').next().unwrap_or(host);
    host.to_ascii_lowercase()
}

/// A forge host the user signed in to. Only the non-secret part: the token
/// lives in the OS keychain, keyed by `host`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgeAccount {
    /// Host name as it appears in remote URLs (`github.com`, `gitlab.example.com`).
    pub host: String,
    /// Provider serving this host.
    pub kind: ForgeKind,
    /// API base URL (`https://api.github.com`, `https://gitlab.example.com/api/v4`).
    pub api_url: String,
    /// Login of the signed-in user.
    pub user: String,
}

/// A personal access token. Never printed by `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct ForgeToken(String);

impl ForgeToken {
    /// Wraps a token (surrounding whitespace removed).
    #[must_use]
    pub fn new(token: impl Into<String>) -> Self {
        Self(token.into().trim().to_owned())
    }

    /// The secret, for the HTTP adapter and the keychain only.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Whether the token is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for ForgeToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ForgeToken(***)")
    }
}

/// A repository on a signed-in forge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForgeRepo {
    /// The account (host and provider) it lives on.
    pub account: ForgeAccount,
    /// Full path on the forge, without `.git` (`owner/repo`, `group/sub/project`).
    pub path: String,
}

/// State of the CI of a pull request's head commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CiState {
    /// Queued or running.
    Pending,
    /// Every check passed.
    Success,
    /// At least one check failed.
    Failure,
}

/// State of one CI job (GitHub check run or commit status, GitLab job).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CiJobState {
    /// Waiting for a runner.
    Queued,
    /// Running.
    Running,
    /// Waiting for someone to start it (GitLab manual job).
    Manual,
    /// Passed.
    Success,
    /// Failed (or timed out).
    Failed,
    /// Canceled.
    Canceled,
    /// Skipped, or finished without a verdict (GitHub neutral).
    Skipped,
}

impl CiJobState {
    /// Whether the job still has to run or finish.
    #[must_use]
    pub fn is_pending(self) -> bool {
        matches!(self, Self::Queued | Self::Running)
    }

    /// Whether the job failed or was canceled.
    #[must_use]
    pub fn is_failure(self) -> bool {
        matches!(self, Self::Failed | Self::Canceled)
    }
}

/// One job of a CI run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiJob {
    /// Forge id of the job, when the forge serves its log and can run it
    /// again (GitHub Actions job, GitLab job); `None` for a check or status
    /// posted by another CI.
    #[serde(default)]
    pub id: Option<u64>,
    /// Job name (GitHub check run name or status context).
    pub name: String,
    /// GitLab stage, when the forge has stages.
    pub stage: Option<String>,
    /// State.
    pub state: CiJobState,
    /// Web page of the job.
    pub url: Option<String>,
}

/// The CI of a branch head on the forge: its overall state and its jobs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiRun {
    /// Forge id of the run, when the forge reruns a whole run at once
    /// (GitLab pipeline); `None` when the jobs carry what a rerun needs
    /// (GitHub: one commit has several workflow runs).
    #[serde(default)]
    pub id: Option<u64>,
    /// Overall state.
    pub state: CiState,
    /// Commit the run is for (the branch head on the forge).
    pub sha: String,
    /// Web page of the run (GitLab pipeline, GitHub commit checks).
    pub url: Option<String>,
    /// Jobs, in the forge's order.
    pub jobs: Vec<CiJob>,
}

impl CiRun {
    /// The failed or canceled jobs, in the forge's order.
    pub fn failed_jobs(&self) -> impl Iterator<Item = &CiJob> {
        self.jobs.iter().filter(|j| j.state.is_failure())
    }
}

/// The end of a CI job's log, reduced to what explains a failure.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CiJobLog {
    /// The error lines with the lines around them, groups separated by
    /// [`CiJobLog::GAP`]; the last lines of the log when no line looks like
    /// an error.
    pub excerpt: Vec<String>,
    /// Whether `excerpt` comes from the error rules (`false`: the raw end
    /// of the log).
    pub matched: bool,
    /// Web page of the full log.
    pub url: Option<String>,
}

impl CiJobLog {
    /// Line separating two groups of the excerpt.
    pub const GAP: &'static str = "…";
}

/// Overall state of a set of jobs: any failure wins, then anything still to
/// run, then success; `None` without jobs.
#[must_use]
pub fn overall_ci_state(jobs: &[CiJob]) -> Option<CiState> {
    if jobs.is_empty() {
        None
    } else if jobs.iter().any(|j| j.state.is_failure()) {
        Some(CiState::Failure)
    } else if jobs.iter().any(|j| j.state.is_pending()) {
        Some(CiState::Pending)
    } else {
        Some(CiState::Success)
    }
}

/// Review state of a pull request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReviewState {
    /// No decisive review yet.
    Pending,
    /// Approved.
    Approved,
    /// A reviewer requested changes.
    ChangesRequested,
}

/// Whether the forge would merge a pull request now.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MergeState {
    /// Not computed (yet) by the forge, or not asked.
    #[default]
    Unknown,
    /// Can be merged.
    Mergeable,
    /// Conflicts with the target branch.
    Conflicts,
    /// Refused for another reason (`draft`, `ci must pass`, `not approved`…).
    Blocked(String),
}

/// An open pull / merge request with its CI and review state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestStatus {
    /// Number (GitHub) or iid (GitLab).
    pub number: u64,
    /// Title.
    pub title: String,
    /// Web page.
    pub url: String,
    /// Draft / work in progress.
    pub draft: bool,
    /// Source branch.
    #[serde(default)]
    pub source: String,
    /// Target branch.
    pub target: String,
    /// Head commit of the source branch on the forge.
    #[serde(default)]
    pub head_sha: String,
    /// Login of the author.
    #[serde(default)]
    pub author: String,
    /// CI of the head commit, `None` when there is no CI.
    pub ci: Option<CiState>,
    /// Review state.
    pub review: ReviewState,
    /// Mergeability; only read when listing a repo's pull requests.
    #[serde(default)]
    pub merge: MergeState,
    /// The source branch is in another repository (a fork): it is not the
    /// branch of the same name in this one.
    #[serde(default)]
    pub from_fork: bool,
    /// Auto-merge is armed on the forge: it merges the pull request itself
    /// once its required checks pass.
    #[serde(default)]
    pub auto_merge: bool,
    /// Logins of the assignees.
    #[serde(default)]
    pub assignees: Vec<String>,
}

/// How a pull request is merged.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MergeMethod {
    /// A merge commit (GitLab: the project's merge method).
    #[default]
    Merge,
    /// The commits squashed into one.
    Squash,
    /// The commits rebased onto the target (GitHub only: GitLab sets this
    /// per project).
    Rebase,
}

/// How to merge a pull request.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MergeOptions {
    /// Method.
    pub method: MergeMethod,
    /// Delete the source branch on the forge once merged.
    pub delete_source_branch: bool,
    /// Merge only if the head is still this commit (what the user saw);
    /// the forge refuses when someone pushed since.
    pub expected_head: Option<String>,
}

/// What merging a pull request did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MergeReport {
    /// What failed after the merge itself succeeded (the source branch
    /// could not be deleted).
    pub warning: Option<String>,
}

/// What arming a forge's auto-merge did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AutoMergeReport {
    /// The forge merged at once, nothing being left to wait for (GitLab
    /// with its pipeline already passed).
    pub merged_now: bool,
    /// What will not be done as asked (GitHub deletes the source branch
    /// only when the repository says so).
    pub warning: Option<String>,
}

/// A pull / merge request to create.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequestDraft {
    /// Branch with the changes (must exist on the forge).
    pub source: String,
    /// Branch to merge into.
    pub target: String,
    /// Title.
    pub title: String,
    /// Description (Markdown).
    pub description: String,
    /// Open as a draft.
    pub draft: bool,
}

/// A created pull / merge request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequestRef {
    /// Number (GitHub) or iid (GitLab).
    pub number: u64,
    /// Web page.
    pub url: String,
}

/// An open issue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Issue {
    /// Number (GitHub) or iid (GitLab).
    pub number: u64,
    /// Title.
    pub title: String,
    /// Web page.
    pub url: String,
    /// Login of the author.
    pub author: String,
    /// Label names.
    pub labels: Vec<String>,
    /// Logins of the assignees.
    pub assignees: Vec<String>,
    /// When it was opened, when the forge says.
    pub created_at: Option<crate::Timestamp>,
}

/// An issue to create.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IssueDraft {
    /// Title.
    pub title: String,
    /// Description (Markdown).
    pub description: String,
    /// Label names, among the repo's own ([`IssueChoices::labels`]).
    pub labels: Vec<String>,
    /// Logins of the assignees, among [`IssueChoices::assignees`].
    pub assignees: Vec<String>,
}

/// A created issue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueRef {
    /// Number (GitHub) or iid (GitLab).
    pub number: u64,
    /// Web page.
    pub url: String,
}

/// What a new issue of a repo can carry: the repo's own labels and the
/// users it can be assigned to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IssueChoices {
    /// Label names, sorted.
    pub labels: Vec<String>,
    /// Logins, sorted.
    pub assignees: Vec<String>,
}

/// Why an issue is closed (GitHub `state_reason`; GitLab has none).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CloseReason {
    /// Done, fixed.
    #[default]
    Completed,
    /// Won't fix, duplicate, stale.
    NotPlanned,
}

/// A release to create on a forge, for a tag already pushed (issue #142).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReleaseDraft {
    /// The tag it is made for (`v1.2.0`).
    pub tag: String,
    /// Title (`v1.2.0`).
    pub name: String,
    /// Release notes (Markdown).
    pub notes: String,
    /// A draft, published by hand later (GitHub; GitLab publishes it).
    pub draft: bool,
    /// Marked as a pre-release (GitHub; ignored by GitLab).
    pub prerelease: bool,
}

/// A release created on a forge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseRef {
    /// What the forge deletes it by: GitHub's release id, GitLab's tag.
    pub id: String,
    /// Web page.
    pub url: String,
    /// Whether the forge kept it as a draft.
    pub draft: bool,
}

/// A published release of Archipel (update check).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    /// Version, without the tag's `v` prefix (`0.2.0`).
    pub version: String,
    /// Release page.
    pub url: String,
    /// The files attached to the release (one archive per platform, the
    /// checksums), for the in-app install.
    pub assets: Vec<ReleaseAsset>,
}

/// A file attached to a [`Release`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseAsset {
    /// File name (`archipel-v0.2.0-x86_64-pc-windows-msvc.zip`).
    pub name: String,
    /// Direct download URL.
    pub url: String,
    /// Size in bytes.
    pub size: u64,
}

/// Kind of an account namespace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NamespaceKind {
    /// The signed-in user.
    User,
    /// A GitHub organization.
    Organization,
    /// A GitLab group (or subgroup).
    Group,
}

/// Where repositories can be listed from: the user, an organization, a group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Namespace {
    /// Full path (`octocat`, `my-org`, `group/subgroup`).
    pub path: String,
    /// Kind.
    pub kind: NamespaceKind,
}

/// A repository listed from a namespace (clone from an account).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteRepo {
    /// Full path (`owner/repo`).
    pub path: String,
    /// Short name (folder name of a clone).
    pub name: String,
    /// Description.
    pub description: Option<String>,
    /// HTTPS clone URL.
    pub https_url: String,
    /// SSH clone URL.
    pub ssh_url: String,
    /// Default branch.
    pub default_branch: Option<String>,
    /// Archived (read-only).
    pub archived: bool,
}

/// A repository to create on a forge (publish a local repository).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NewRemoteRepo {
    /// Name, also its path in the namespace (`my-tool`).
    pub name: String,
    /// Description.
    pub description: Option<String>,
    /// Visible to its members only.
    pub private: bool,
}
