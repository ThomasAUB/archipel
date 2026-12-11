//! Forge use cases (spec §8): per-repo status (pull request, CI, review),
//! sign-in, pull requests across repos (open, list, merge), listing what an
//! account can clone (the clone itself is in `clone`).
//!
//! Every network call runs on the scheduler's network pool; the async
//! methods only await operation handles, so frontends run them on the app
//! runtime and never block their UI thread.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use archipel_model::forge::{
    CiJob, CiJobLog, CiState, ForgeAccount, ForgeKind, ForgeRepo, ForgeToken, MergeMethod,
    MergeOptions, MergeReport, Namespace, PullRequestDraft, PullRequestRef, PullRequestStatus,
    RemoteRepo, normalize_host,
};
use archipel_model::ports::RemoteInfo;
use archipel_model::requests::PushRequest;
use archipel_model::{ForgeError, Oid, RepoId, RepoPath, RepoSummary, Timestamp, Upstream};
use archipel_ops::{GitPorts, OpClass, OpError, OpSpec};

use super::{App, AppError, AppEvent, lock, session::Session};
use crate::dashboard::DashboardRow;
use crate::forge::{
    BranchCi, ForgeLimit, ForgePorts, ForgeRegistry, ForgeStatus, Located, StaleCause,
    linked_description, locate, pick_remote,
};

/// One repository of a pull request plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequestTarget {
    /// Repository.
    pub repo: RepoId,
    /// Display name.
    pub name: String,
    /// Local path.
    pub path: RepoPath,
    /// Source branch (the current branch).
    pub branch: Option<String>,
    /// Suggested target branch (the remote's `main` or `master`).
    pub target: String,
    /// Remote the branch is pushed to.
    pub remote: String,
    /// Forge repository, when found.
    pub forge: Option<ForgeRepo>,
    /// The branch must be pushed first (no upstream, or commits ahead).
    pub needs_push: bool,
    /// Why no pull request can be opened from this repo.
    pub problem: Option<String>,
    /// Included in the run.
    pub selected: bool,
}

/// What [`App::prepare_pull_requests`] found: one target per repo and a
/// prefilled title.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PullRequestPlan {
    /// Targets, in project order.
    pub targets: Vec<PullRequestTarget>,
    /// Title suggestion (subject of the last commit of the first target).
    pub title: String,
}

impl PullRequestPlan {
    /// Selects or deselects a repo (repos with a problem stay out).
    pub fn select(&mut self, repo: RepoId, selected: bool) {
        for t in &mut self.targets {
            if t.repo == repo && t.problem.is_none() {
                t.selected = selected;
            }
        }
    }

    /// Selected targets.
    pub fn selected(&self) -> impl Iterator<Item = &PullRequestTarget> {
        self.targets
            .iter()
            .filter(|t| t.selected && t.problem.is_none())
    }

    /// The target branch shared by every selected repo, if they agree.
    #[must_use]
    pub fn common_target(&self) -> Option<String> {
        let mut targets = self.selected().map(|t| t.target.as_str());
        let first = targets.next()?;
        targets.all(|t| t == first).then(|| first.to_owned())
    }

    /// Whether the selected repos are on different branches.
    #[must_use]
    pub fn branch_mismatch(&self) -> bool {
        let mut branches = self.selected().map(|t| t.branch.as_deref());
        let first = branches.next();
        branches.any(|b| Some(b) != first)
    }
}

/// Result of opening the pull request of one repo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequestOutcome {
    /// Repository.
    pub repo: RepoId,
    /// Display name.
    pub name: String,
    /// The pull request, or the error.
    pub result: Result<PullRequestRef, String>,
    /// Linking it to the other pull requests failed.
    pub link_error: Option<String>,
    /// Assigning it failed, or the forge did not keep everyone asked.
    pub assign_error: Option<String>,
}

/// The open pull requests of one repo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoPullRequests {
    /// Repository.
    pub repo: RepoId,
    /// Display name.
    pub name: String,
    /// Forge repository, when found.
    pub forge: Option<ForgeRepo>,
    /// The open pull requests (oldest first), or why they cannot be listed.
    pub result: Result<Vec<PullRequestStatus>, String>,
}

/// What [`App::per_forge_repo`] read from one repo.
pub(super) struct PerForgeRepo<T> {
    /// Repository.
    pub repo: RepoId,
    /// Display name.
    pub name: String,
    /// Forge repository, when found.
    pub forge: Option<ForgeRepo>,
    /// What was read, or why it could not be.
    pub result: Result<T, String>,
}

/// What a forge read is for: a repo's branch.
struct ForgeTarget {
    path: RepoPath,
    branch: String,
    /// Remote of the branch's upstream, tried first.
    preferred: Option<String>,
    /// The branch's upstream (`origin/feat`), when it exists: the CI run
    /// read should be for its tip.
    upstream: Option<String>,
}

/// What a forge read describes: the branch, and where it and its upstream
/// were. A read for another key is out of date: when the branch head or its
/// upstream moves (a commit, a push, a fetch), the forge is read again,
/// however recent the last read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ForgeKey {
    pub(super) branch: String,
    head: Option<Oid>,
    upstream: Option<Upstream>,
}

impl ForgeKey {
    /// The key of `summary`'s current branch, if one is checked out.
    fn of(summary: &RepoSummary) -> Option<Self> {
        Some(Self {
            branch: summary.head.branch()?.to_owned(),
            head: summary.head_oid,
            upstream: summary.upstream.clone(),
        })
    }
}

/// What one forge read found for a repo.
struct ForgeRead {
    status: ForgeStatus,
    ci: BranchCi,
    /// The status read failed in passing: the last known status stays.
    status_stale: Option<StaleCause>,
    /// The CI read failed in passing: the last known CI stays.
    ci_stale: Option<StaleCause>,
    /// The rate limit met: host, and when it accepts calls again.
    limit: Option<(String, Option<Timestamp>)>,
    /// A real failure, for the drawer.
    error: Option<ForgeError>,
}

/// How long a rate-limited host is left alone when it did not say.
const DEFAULT_BACKOFF_SECS: i64 = 60;

/// How soon a repo whose last forge read failed in passing is read again
/// (instead of `forge_refresh_secs`).
const RETRY_FAILED_SECS: u64 = 30;

/// How long the CI of a repo is followed closely after a pull request was
/// opened from it, though it shows nothing yet or only finished runs: the
/// forge takes a moment to register the runs the push and the pull request
/// trigger.
const CI_WATCH_SECS: u64 = 180;

/// Most job logs kept per window; the cache is emptied when full.
const MAX_CACHED_LOGS: usize = 256;

/// The forge repository of a repo (blocking), or why there is none.
pub(super) fn forge_repo(
    git: &GitPorts,
    forge: &ForgePorts,
    links: &ForgeRegistry,
    path: &RepoPath,
    preferred: Option<&str>,
) -> Result<ForgeRepo, OpError> {
    let remotes = git.remotes.remotes(path)?;
    let accounts = forge.accounts.accounts()?;
    match locate(&remotes, preferred, &accounts, links) {
        Located::Repo { repo, .. } => Ok(repo),
        Located::SignedOut { host } => Err(OpError::Forge(ForgeError::NotSignedIn { host })),
        Located::NotOnForge => Err(OpError::Forge(ForgeError::UnknownForge(
            "no remote on a known forge".into(),
        ))),
    }
}

/// The host and retry time of a rate limit error.
fn rate_limit(error: &ForgeError) -> Option<(String, Option<Timestamp>)> {
    match error {
        ForgeError::RateLimited { host, retry_at } => Some((host.clone(), *retry_at)),
        _ => None,
    }
}

/// Whether `error` is a passing failure, worth keeping the last known
/// status over: a rate limit, an unreachable host, a forge-side error.
fn stale_cause(error: &ForgeError) -> Option<StaleCause> {
    match error {
        ForgeError::RateLimited { .. } => Some(StaleCause::RateLimited),
        ForgeError::Network { .. } => Some(StaleCause::Unreachable),
        ForgeError::Http { status, .. } if *status >= 500 => Some(StaleCause::Unreachable),
        _ => None,
    }
}

/// Reads the forge status and branch CI of one repo (blocking; on a
/// scheduler worker). A host in `backoff` (rate limited until then) is not
/// called.
fn read_forge(
    git: &GitPorts,
    forge: &ForgePorts,
    links: &ForgeRegistry,
    target: &ForgeTarget,
    backoff: &HashMap<String, Timestamp>,
) -> ForgeRead {
    let (path, branch) = (&target.path, target.branch.as_str());
    let remotes = match git.remotes.remotes(path) {
        Ok(r) => r,
        Err(e) => {
            return ForgeRead {
                status: ForgeStatus::Error(e.to_string()),
                ci: BranchCi::Unknown,
                status_stale: None,
                ci_stale: None,
                limit: None,
                error: None,
            };
        }
    };
    let accounts = forge.accounts.accounts().unwrap_or_else(|e| {
        tracing::warn!(error = %e, "cannot read forge accounts");
        Vec::new()
    });
    let located = locate(&remotes, target.preferred.as_deref(), &accounts, links);
    if let Located::Repo { repo, .. } = &located {
        let host = &repo.account.host;
        if let Some(&until) = backoff.get(host).filter(|t| **t > Timestamp::now()) {
            let message = ForgeError::RateLimited {
                host: host.clone(),
                retry_at: Some(until),
            }
            .to_string();
            return ForgeRead {
                status: ForgeStatus::Error(message.clone()),
                ci: BranchCi::Error(message),
                status_stale: Some(StaleCause::RateLimited),
                ci_stale: Some(StaleCause::RateLimited),
                limit: Some((host.clone(), Some(until))),
                error: None,
            };
        }
    }
    let mut ci_limit = None;
    let mut ci_stale = None;
    let ci = match &located {
        Located::Repo { repo, .. } => match forge.ci.ci_for_branch(repo, branch) {
            Ok(Some(run)) => match upstream_tip(git, target) {
                Some((upstream, tip)) if !same_commit(&run.sha, &tip) => {
                    BranchCi::Outdated { run, upstream, tip }
                }
                _ => BranchCi::Run(run),
            },
            Ok(None) => BranchCi::None,
            Err(ForgeError::NotSignedIn { .. }) => BranchCi::Unknown,
            // Reported once, by the pull request read below; logged, as
            // that read may well succeed.
            Err(e) => {
                tracing::warn!(branch, error = %e, "cannot read the CI");
                ci_limit = rate_limit(&e);
                ci_stale = stale_cause(&e);
                BranchCi::Error(e.to_string())
            }
        },
        _ => BranchCi::Unknown,
    };
    let (status, error) = pull_request_status(forge, located, branch);
    let status_limit = error.as_ref().and_then(rate_limit);
    ForgeRead {
        status,
        ci,
        status_stale: error.as_ref().and_then(stale_cause),
        ci_stale,
        limit: status_limit.or(ci_limit),
        error,
    }
}

/// The upstream of the read branch and its tip, when it is the branch of
/// the same name on a remote (the CI read is for that branch on the forge).
fn upstream_tip(git: &GitPorts, target: &ForgeTarget) -> Option<(String, String)> {
    let upstream = target.upstream.as_deref()?;
    let (_, name) = upstream.split_once('/')?;
    if name != target.branch {
        return None;
    }
    let tip = git
        .refs
        .resolve(&target.path, &format!("refs/remotes/{upstream}"))
        .ok()??;
    Some((upstream.to_owned(), tip.to_hex()))
}

/// Whether two commit ids, full or abbreviated, name the same commit.
fn same_commit(a: &str, b: &str) -> bool {
    let (a, b) = (a.trim(), b.trim());
    let n = a.len().min(b.len());
    n >= 7 && a.as_bytes()[..n].eq_ignore_ascii_case(&b.as_bytes()[..n])
}

/// The pull request status of a located repo, and the error for the drawer.
fn pull_request_status(
    forge: &ForgePorts,
    located: Located,
    branch: &str,
) -> (ForgeStatus, Option<ForgeError>) {
    match located {
        Located::NotOnForge => (ForgeStatus::NotOnForge, None),
        Located::SignedOut { host } => (ForgeStatus::SignedOut { host }, None),
        Located::Repo { repo, .. } => {
            match forge.pull_requests.pull_request_for_branch(&repo, branch) {
                Ok(Some(pr)) => (ForgeStatus::Open(pr), None),
                Ok(None) => (
                    ForgeStatus::NoPullRequest {
                        branch: branch.to_owned(),
                    },
                    None,
                ),
                Err(ForgeError::NotSignedIn { host }) => (ForgeStatus::SignedOut { host }, None),
                Err(e) => (ForgeStatus::Error(e.to_string()), Some(e)),
            }
        }
    }
}

/// The remote's default branch: the one `<remote>/HEAD` points to, else
/// `main`, else `master`, else `main`.
pub(super) fn default_target(git: &GitPorts, path: &RepoPath, remote: &str) -> String {
    const USUAL: [&str; 2] = ["main", "master"];
    /// Short name of a branch of the remote (`main` for `origin/main`).
    fn short<'a>(b: &'a archipel_model::refs::BranchInfo, prefix: &str) -> Option<&'a str> {
        b.is_remote
            .then(|| b.name.strip_prefix(prefix))
            .flatten()
            .filter(|n| *n != "HEAD")
    }
    let branches = git.refs.branches(path).unwrap_or_default();
    let prefix = format!("{remote}/");
    let remote_branch = |b| short(b, &prefix);
    // `<remote>/HEAD` only resolves to a commit: pick the remote branch at
    // that commit, preferring the usual names.
    if let Ok(Some(head)) = git
        .refs
        .resolve(path, &format!("refs/remotes/{remote}/HEAD"))
    {
        let mut candidates: Vec<&str> = branches
            .iter()
            .filter(|b| b.target == head)
            .filter_map(remote_branch)
            .collect();
        candidates.sort_by_key(|n| (USUAL.iter().position(|u| u == n).unwrap_or(USUAL.len()), *n));
        if let Some(name) = candidates.first() {
            return (*name).to_owned();
        }
    }
    USUAL
        .into_iter()
        .find(|u| branches.iter().filter_map(remote_branch).any(|n| n == *u))
        .unwrap_or("main")
        .to_owned()
}

/// Remote name of an upstream like `origin/main`.
pub(super) fn upstream_remote(row: &DashboardRow) -> Option<String> {
    let upstream = row.summary()?.upstream.as_ref()?;
    upstream.name.split_once('/').map(|(r, _)| r.to_owned())
}

fn plan_target(
    git: &GitPorts,
    accounts: &[ForgeAccount],
    links: &ForgeRegistry,
    row: &DashboardRow,
) -> PullRequestTarget {
    let summary = row.summary();
    let branch = summary.and_then(|s| s.head.branch()).map(str::to_owned);
    let preferred = upstream_remote(row);
    let remotes: Vec<RemoteInfo> = git.remotes.remotes(&row.path).unwrap_or_default();
    let remote = pick_remote(&remotes, preferred.as_deref())
        .map_or_else(|| "origin".to_owned(), |r| r.name.clone());
    let (forge, mut problem) = match locate(&remotes, preferred.as_deref(), accounts, links) {
        Located::Repo { repo, .. } => (Some(repo), None),
        Located::SignedOut { host } => (None, Some(format!("not signed in to {host}"))),
        Located::NotOnForge => (None, Some("no remote on a known forge".to_owned())),
    };
    let target = default_target(git, &row.path, &remote);
    if problem.is_none() {
        problem = match (&branch, &row.forge) {
            (None, _) => Some("no branch checked out".into()),
            (Some(b), _) if *b == target => Some(format!("already on {target}")),
            (_, ForgeStatus::Open(pr)) => Some(format!("pull request #{} already open", pr.number)),
            _ => None,
        };
    }
    let needs_push = summary
        .and_then(|s| s.upstream.as_ref())
        .is_none_or(|u| u.gone || u.ahead > 0);
    PullRequestTarget {
        repo: row.id,
        name: row.name.clone(),
        path: row.path.clone(),
        branch,
        target,
        remote,
        forge,
        needs_push,
        selected: problem.is_none(),
        problem,
    }
}

/// Assigns the just opened pull request `number` of `repo` to `assignees`
/// (none: nothing to do). Returns what went wrong: the error, or the
/// logins the forge did not keep.
fn assign_created(
    forge: &ForgePorts,
    repo: &ForgeRepo,
    number: u64,
    assignees: &[String],
) -> Option<String> {
    if assignees.is_empty() {
        return None;
    }
    match forge
        .pull_request_writer
        .set_pull_request_assignees(repo, number, assignees)
    {
        Ok(kept) => {
            let dropped: Vec<&str> = assignees
                .iter()
                .filter(|a| !kept.contains(a))
                .map(String::as_str)
                .collect();
            (!dropped.is_empty()).then(|| format!("{} not kept by the forge", dropped.join(", ")))
        }
        Err(e) => Some(e.to_string()),
    }
}

impl App {
    // ----- accounts -------------------------------------------------------

    /// Signed-in forge hosts (small local read).
    #[must_use]
    pub fn forge_accounts(&self) -> Vec<ForgeAccount> {
        self.services.forge.accounts.accounts().unwrap_or_else(|e| {
            tracing::warn!(error = %e, "cannot read forge accounts");
            Vec::new()
        })
    }

    /// Forge providers available for sign-in.
    #[must_use]
    pub fn forge_kinds(&self) -> Vec<ForgeKind> {
        self.services.forge.sign_in.kinds()
    }

    /// Verifies a personal access token for `host` (provider detected when
    /// `kind` is `None`), stores it in the keychain and remembers the
    /// account, then re-reads every forge status.
    pub async fn sign_in(
        &self,
        host: &str,
        kind: Option<ForgeKind>,
        token: &str,
    ) -> Result<ForgeAccount, AppError> {
        let token = ForgeToken::new(token);
        let host = normalize_host(host);
        if host.is_empty() {
            return Err(AppError::InvalidInput("type the forge host".into()));
        }
        if token.is_empty() {
            return Err(AppError::InvalidInput(
                "paste a personal access token".into(),
            ));
        }
        let forge = self.services.forge.clone();
        let spec = super::forge_op(None, format!("Sign in to {host}"));
        let account = self
            .scheduler
            .submit(spec, move |_| {
                let account = forge.sign_in.verify(&host, kind.as_ref(), &token)?;
                forge.credentials.set_token(&account.host, &token)?;
                let mut accounts = forge.accounts.accounts()?;
                accounts.retain(|a| a.host != account.host);
                accounts.push(account.clone());
                forge.accounts.save_accounts(&accounts)?;
                Ok(account)
            })
            .wait()
            .await?;
        self.emit(AppEvent::ForgeAccountsChanged);
        self.refresh_forge_all();
        Ok(account)
    }

    /// Forgets the token and account of a host.
    pub async fn sign_out(&self, host: &str) -> Result<(), AppError> {
        let forge = self.services.forge.clone();
        let host = host.to_owned();
        let spec = OpSpec::new(None, OpClass::Write, format!("Sign out of {host}"));
        self.scheduler
            .submit(spec, move |_| {
                forge.credentials.delete_token(&host)?;
                let mut accounts = forge.accounts.accounts()?;
                accounts.retain(|a| a.host != host);
                forge.accounts.save_accounts(&accounts)?;
                Ok(())
            })
            .wait()
            .await?;
        self.emit(AppEvent::ForgeAccountsChanged);
        self.refresh_forge_all();
        Ok(())
    }

    // ----- status ---------------------------------------------------------

    /// Re-reads the forge status of every shown repo.
    pub fn refresh_forge_all(&self) {
        for id in self.shown_ids() {
            self.load_forge(id, true);
        }
    }

    /// Re-reads forge statuses older than `forge_refresh_secs`.
    pub(super) fn refresh_forge_stale(&self) {
        for id in self.shown_ids() {
            self.load_forge(id, false);
        }
    }

    fn shown_ids(&self) -> Vec<RepoId> {
        lock(&self.session)
            .as_ref()
            .map(|s| s.rows.iter().filter(|r| !r.hidden).map(|r| r.id).collect())
            .unwrap_or_default()
    }

    /// Reads the forge status of one repo in the background, unless it was
    /// read less than `forge_refresh_secs` ago with the branch, its head and
    /// its upstream where they are now (or `even_if_fresh`). Coalesced: at
    /// most one pending read per repo; one asked meanwhile for another
    /// branch or commit (a checkout, a push, a fetch) runs once it lands.
    ///
    /// On a branch change the status of the previous branch is cleared at
    /// once, rather than shown until the read of the new branch lands.
    pub(super) fn load_forge(&self, repo: RepoId, even_if_fresh: bool) {
        let fresh = Duration::from_secs(self.settings.forge_refresh_secs);
        let mut cleared = false;
        let job = {
            let mut guard = lock(&self.session);
            let Some(s) = guard.as_mut() else { return };
            let Some(row) = s.rows.iter_mut().find(|r| r.id == repo && !r.hidden) else {
                return;
            };
            let Some(summary) = row.summary() else { return };
            let Some(key) = ForgeKey::of(summary) else {
                // Detached or no commit: nothing to show on the forge.
                let changed = row.forge != ForgeStatus::NotOnForge || row.ci != BranchCi::Unknown;
                row.forge = ForgeStatus::NotOnForge;
                row.ci = BranchCi::Unknown;
                row.forge_limit = None;
                drop(guard);
                if changed {
                    self.emit(AppEvent::RowsChanged(vec![repo]));
                }
                return;
            };
            let preferred = upstream_remote(row);
            let upstream = summary
                .upstream
                .as_ref()
                .filter(|u| !u.gone)
                .map(|u| u.name.clone());
            // What was read for another branch does not describe this one.
            let moved = s
                .forge_checked
                .get(&repo)
                .is_some_and(|(k, _)| k.branch != key.branch);
            if moved {
                // Nor did its reads fail: see `apply_forge`.
                s.forge_failed.remove(&repo);
            }
            if moved
                && (row.forge != ForgeStatus::Unknown
                    || row.ci != BranchCi::Unknown
                    || row.forge_limit.is_some())
            {
                row.forge = ForgeStatus::Unknown;
                row.ci = BranchCi::Unknown;
                row.forge_limit = None;
                cleared = true;
            }
            // A failed read is retried sooner, so a passing failure does not
            // stick for a whole refresh period.
            let fresh = if s.forge_failed.contains_key(&repo) {
                fresh.min(Duration::from_secs(RETRY_FAILED_SECS))
            } else {
                fresh
            };
            let recent = s
                .forge_checked
                .get(&repo)
                .is_some_and(|(k, at)| *k == key && at.elapsed() < fresh);
            if recent && !even_if_fresh {
                None
            } else if let Some(pending) = s.forge_pending.get(&repo) {
                // The pending read is for another branch or commit, or may
                // predate what this one was asked for: read again once it
                // lands.
                if even_if_fresh || *pending != key {
                    s.forge_reread.insert(repo);
                }
                None
            } else {
                s.forge_pending.insert(repo, key.clone());
                let target = ForgeTarget {
                    path: row.path.clone(),
                    branch: key.branch.clone(),
                    preferred,
                    upstream,
                };
                Some((target, key, row.name.clone(), s.forge_backoff.clone()))
            }
        };
        if cleared {
            self.emit(AppEvent::RowsChanged(vec![repo]));
        }
        let Some((target, key, name, backoff)) = job else {
            return;
        };
        let git = self.services.git.clone();
        let forge = self.services.forge.clone();
        let links = self.ext.forges.clone();
        let me = self.me.clone();
        let spec = super::forge_op(Some(repo), format!("Forge status {name}"));
        let _handle = self.scheduler.submit(spec, move |_| {
            let mut read = read_forge(&git, &forge, &links, &target, &backoff);
            let error = read.error.take();
            if let Some(app) = me.upgrade() {
                app.apply_forge(repo, key, read);
            }
            error.map_or(Ok(()), |e| Err(OpError::Forge(e)))
        });
    }

    #[allow(clippy::too_many_lines)] // one locked update of the row and its bookkeeping
    fn apply_forge(&self, repo: RepoId, key: ForgeKey, read: ForgeRead) {
        let branch = key.branch.as_str();
        let (changed, reread, poll) = {
            let mut guard = lock(&self.session);
            let Some(s) = guard.as_mut() else { return };
            // A read this session did not ask for (one of the project before
            // it was opened again) is dropped: recorded, its key would make
            // the next read look like the branch moved (`watch_outdated_ci`).
            if s.forge_pending.get(&repo) != Some(&key) {
                return;
            }
            s.forge_pending.remove(&repo);
            let reread = s.forge_reread.remove(&repo);
            let row = s.rows.iter_mut().find(|r| r.id == repo);
            // A status read for a branch the repo has left is dropped.
            let current = row
                .as_ref()
                .and_then(|r| r.summary())
                .and_then(|s| s.head.branch())
                == Some(branch);
            let now = Timestamp::now();
            let retry_at = read.limit.map(|(host, retry_at)| {
                let until = retry_at.unwrap_or(Timestamp(now.0 + DEFAULT_BACKOFF_SECS));
                s.forge_backoff.insert(host, until);
                until
            });
            // When the last read of this branch succeeded.
            let read_at = s
                .forge_checked
                .get(&repo)
                .filter(|(k, _)| k.branch == branch)
                .map(|(_, at)| {
                    Timestamp(now.0 - i64::try_from(at.elapsed().as_secs()).unwrap_or(0))
                });
            let failed = read.status_stale.is_some() || read.ci_stale.is_some();
            // Failures lasting past a retry show as errors. A read asked
            // again at once (a refresh during a checkout) is no retry.
            let failed_before = s
                .forge_failed
                .get(&repo)
                .is_some_and(|since| since.elapsed() >= self.retry_failed() / 2);
            let mut ci_pending = false;
            let mut outdated = false;
            let changed = match row {
                Some(row) if current => {
                    // Rate limited, or a passing failure: what an earlier
                    // read of this branch found stays shown, marked as maybe
                    // out of date, rather than an error.
                    let as_of = row.forge_limit.map(|l| l.as_of).or(read_at);
                    let keep_status = read.status_stale.is_some()
                        && as_of.is_some()
                        && matches!(
                            row.forge,
                            ForgeStatus::Open(_) | ForgeStatus::NoPullRequest { .. }
                        );
                    let keep_ci = read.ci_stale.is_some()
                        && as_of.is_some()
                        && !matches!(row.ci, BranchCi::Unknown | BranchCi::Error(_));
                    // With nothing earlier to keep (just checked out, just
                    // started), a first passing failure shows nothing yet
                    // rather than an error: it is read again shortly, and
                    // shows as an error if it lasts.
                    let status = if keep_status {
                        row.forge.clone()
                    } else if read.status_stale.is_some() && !failed_before {
                        ForgeStatus::Unknown
                    } else {
                        read.status
                    };
                    let ci = if keep_ci {
                        row.ci.clone()
                    } else if read.ci_stale.is_some() && !failed_before {
                        BranchCi::Unknown
                    } else {
                        read.ci
                    };
                    let cause = read.status_stale.or(read.ci_stale).unwrap_or_default();
                    let limit = as_of
                        .filter(|_| keep_status || keep_ci)
                        .map(|as_of| ForgeLimit {
                            as_of,
                            retry_at,
                            cause,
                        });
                    let changed = row.forge != status || row.ci != ci || row.forge_limit != limit;
                    ci_pending = matches!(&ci, BranchCi::Run(run) if run.state == CiState::Pending);
                    outdated = matches!(ci, BranchCi::Outdated { .. });
                    row.forge = status;
                    row.ci = ci;
                    row.forge_limit = limit;
                    changed
                }
                _ => false,
            };
            // The pull request read may be another one than the watched one.
            let changed = (current && super::auto_merge::sync_auto_merge_row(s, repo)) || changed;
            if current {
                if failed {
                    s.forge_failed.entry(repo).or_insert_with(Instant::now);
                } else {
                    s.forge_failed.remove(&repo);
                }
                self.watch_outdated_ci(s, repo, &key, outdated);
                s.forge_checked.insert(repo, (key, Instant::now()));
            }
            let poll = current
                .then(|| self.follow_up(s, repo, ci_pending, failed))
                .flatten();
            (changed, reread, poll)
        };
        if changed {
            self.emit(AppEvent::RowsChanged(vec![repo]));
        }
        if reread {
            self.load_forge(repo, true);
        }
        if let Some(delay) = poll {
            self.schedule_ci_poll(repo, delay);
        }
        // The pull request's target may have changed.
        self.load_forecast(repo);
    }

    /// The first read after the branch or its upstream moved (`key` not
    /// the last one read) finds the run of an earlier commit (just pushed:
    /// the forge takes a moment to register the new runs): followed closely
    /// for a while, as after opening a pull request.
    ///
    /// Not on the first read of the repo since the project opened: nothing
    /// moved, the branch's last commit just has no run of its own (CI
    /// skipped, or not set up for it). Followed, every such repo would be
    /// read every `ci_poll_secs` for [`CI_WATCH_SECS`] at each start.
    fn watch_outdated_ci(&self, s: &mut Session, repo: RepoId, key: &ForgeKey, outdated: bool) {
        let moved = s.forge_checked.get(&repo).is_some_and(|(k, _)| k != key);
        if outdated && moved && self.settings.ci_poll_secs != 0 {
            let until = Instant::now() + Duration::from_secs(CI_WATCH_SECS);
            s.ci_watch.insert(repo, until);
        }
    }

    /// How soon a read that failed in passing is retried: never later than
    /// the regular refresh.
    fn retry_failed(&self) -> Duration {
        Duration::from_secs(
            RETRY_FAILED_SECS
                .min(self.settings.forge_refresh_secs)
                .max(1),
        )
    }

    /// When to read the current branch of `repo` again, unless a read is
    /// already scheduled. Unsettled CI is read again soon, so a run that
    /// starts or ends shows without waiting for the next refresh. So is a
    /// passing failure: nothing else may read the repo before the window is
    /// focused again or a file in it changes.
    fn follow_up(
        &self,
        s: &mut Session,
        repo: RepoId,
        ci_pending: bool,
        failed: bool,
    ) -> Option<Duration> {
        let watching = s
            .ci_watch
            .get(&repo)
            .is_some_and(|until| *until > Instant::now());
        if !watching {
            s.ci_watch.remove(&repo);
        }
        let every = Duration::from_secs(self.settings.ci_poll_secs);
        let unsettled = (ci_pending || watching) && !every.is_zero();
        // At most one follow-up read scheduled per repo.
        ((unsettled || failed) && s.ci_poll.insert(repo)).then(|| match (unsettled, failed) {
            (true, false) => every,
            (true, true) => every.max(self.retry_failed()),
            (false, _) => self.retry_failed(),
        })
    }

    /// Re-reads the forge status of `repo` after `delay`.
    fn schedule_ci_poll(&self, repo: RepoId, delay: Duration) {
        let me = self.me.clone();
        self.scheduler.runtime().spawn(async move {
            tokio::time::sleep(delay).await;
            if let Some(app) = me.upgrade() {
                if let Some(s) = lock(&app.session).as_mut() {
                    s.ci_poll.remove(&repo);
                }
                app.load_forge(repo, true);
            }
        });
    }

    // ----- pull requests --------------------------------------------------

    /// Prepares pull requests for `ids` (all when empty, see
    /// [`App::resolve_targets`]): the forge repo, source and target branches
    /// of each, and a title.
    pub async fn prepare_pull_requests(&self, ids: &[RepoId]) -> Result<PullRequestPlan, AppError> {
        let rows: Vec<DashboardRow> = self
            .target_rows(ids)
            .into_iter()
            .filter(|r| r.summary().is_some())
            .collect();
        if rows.is_empty() {
            return Err(AppError::InvalidInput(
                "no repository to open a pull request from".into(),
            ));
        }
        let git = self.services.git.clone();
        let forge = self.services.forge.clone();
        let links = self.ext.forges.clone();
        let spec = OpSpec::new(None, OpClass::Read, "Prepare pull requests");
        let plan = self
            .scheduler
            .submit(spec, move |_| {
                let accounts = forge.accounts.accounts().unwrap_or_default();
                let targets: Vec<PullRequestTarget> = rows
                    .iter()
                    .map(|row| plan_target(&git, &accounts, &links, row))
                    .collect();
                let title = targets
                    .iter()
                    .find(|t| t.selected)
                    .and_then(|t| {
                        let head = git.refs.resolve(&t.path, "HEAD").ok()??;
                        git.history.commit_meta(&t.path, &[head]).ok()?.pop()
                    })
                    .map(|m| m.summary)
                    .unwrap_or_default();
                Ok(PullRequestPlan { targets, title })
            })
            .wait()
            .await?;
        Ok(plan)
    }

    /// Opens one pull request per selected repo of `plan` (pushing the
    /// branch first when needed), into `target` or each repo's suggested
    /// target. With several, each description links to all of them. Each
    /// opened pull request is then assigned to `assignees` (none: left
    /// unassigned); a failed assignment does not fail the pull request.
    pub async fn create_pull_requests(
        &self,
        plan: &PullRequestPlan,
        title: &str,
        description: &str,
        target: Option<&str>,
        draft: bool,
        assignees: &[String],
    ) -> Result<Vec<PullRequestOutcome>, AppError> {
        let title = title.trim();
        if title.is_empty() {
            return Err(AppError::InvalidInput("the title is empty".into()));
        }
        let chosen: Vec<PullRequestTarget> = plan.selected().cloned().collect();
        if chosen.is_empty() {
            return Err(AppError::InvalidInput("no repository selected".into()));
        }
        let target = target.map(str::trim).filter(|t| !t.is_empty());
        let mut jobs = Vec::new();
        for t in &chosen {
            let (Some(repo), Some(branch)) = (t.forge.clone(), t.branch.clone()) else {
                continue;
            };
            let draft = PullRequestDraft {
                source: branch.clone(),
                target: target.map_or_else(|| t.target.clone(), str::to_owned),
                title: title.to_owned(),
                description: description.to_owned(),
                draft,
            };
            let git = self.services.git.clone();
            let forge = self.services.forge.clone();
            let (path, remote, needs_push) = (t.path.clone(), t.remote.clone(), t.needs_push);
            let assignees = assignees.to_vec();
            let spec = OpSpec::new(
                Some(t.repo),
                OpClass::Network,
                format!("Open pull request for {}", t.name),
            );
            let handle = self.scheduler.submit(spec, move |ctx| {
                if needs_push {
                    let push = PushRequest {
                        remote: Some(remote),
                        refspec: Some(branch),
                        set_upstream: true,
                        ..PushRequest::default()
                    };
                    git.remote.push(&path, &push, ctx, ctx.cancel())?;
                }
                let created = forge
                    .pull_request_writer
                    .create_pull_request(&repo, &draft)?;
                let assign_error = assign_created(&forge, &repo, created.number, &assignees);
                Ok((repo, created, assign_error))
            });
            jobs.push((t.repo, t.name.clone(), handle));
        }
        let mut outcomes = Vec::new();
        let mut created: Vec<(RepoId, ForgeRepo, PullRequestRef)> = Vec::new();
        for (repo, name, handle) in jobs {
            let (result, assign_error) = match handle.wait().await {
                Ok((forge_repo, pr, assign_error)) => {
                    created.push((repo, forge_repo, pr.clone()));
                    (Ok(pr), assign_error)
                }
                Err(e) => (Err(e.to_string()), None),
            };
            outcomes.push(PullRequestOutcome {
                repo,
                name,
                result,
                link_error: None,
                assign_error,
            });
        }
        if created.len() > 1 {
            let link_errors = self.link_pull_requests(&created, description).await;
            for o in &mut outcomes {
                o.link_error = link_errors.get(&o.repo).cloned();
            }
        }
        if let Some(s) = lock(&self.session).as_mut() {
            let until = Instant::now() + Duration::from_secs(CI_WATCH_SECS);
            for o in outcomes.iter().filter(|o| o.result.is_ok()) {
                s.ci_watch.insert(o.repo, until);
            }
        }
        for o in &outcomes {
            self.refresh_repo(o.repo);
            self.load_forge(o.repo, true);
        }
        let ok = outcomes.iter().filter(|o| o.result.is_ok()).count();
        self.emit(AppEvent::Notice(format!(
            "Pull requests: {ok} opened, {} failed",
            outcomes.len() - ok
        )));
        Ok(outcomes)
    }

    /// Rewrites the description of each created pull request with links to
    /// all of them. Returns the failures per repo.
    async fn link_pull_requests(
        &self,
        created: &[(RepoId, ForgeRepo, PullRequestRef)],
        description: &str,
    ) -> HashMap<RepoId, String> {
        let all: Vec<(String, PullRequestRef)> = created
            .iter()
            .map(|(_, repo, pr)| (repo.path.clone(), pr.clone()))
            .collect();
        let body = linked_description(description, &all);
        let mut handles = Vec::new();
        for (id, repo, pr) in created {
            let forge = self.services.forge.clone();
            let (repo, number, body) = (repo.clone(), pr.number, body.clone());
            let spec = super::forge_op(
                Some(*id),
                format!("Link pull request {} #{number}", repo.path),
            );
            handles.push((
                *id,
                self.scheduler.submit(spec, move |_| {
                    forge
                        .pull_request_writer
                        .set_pull_request_description(&repo, number, &body)
                        .map_err(OpError::from)
                }),
            ));
        }
        let mut errors = HashMap::new();
        for (id, handle) in handles {
            if let Err(e) = handle.wait().await {
                errors.insert(id, e.to_string());
            }
        }
        errors
    }

    /// The open pull requests of `ids` (all when empty, see
    /// [`App::resolve_targets`]), one network read per repo, in parallel; in
    /// project order.
    pub async fn open_pull_requests(
        &self,
        ids: &[RepoId],
    ) -> Result<Vec<RepoPullRequests>, AppError> {
        Ok(self
            .per_forge_repo(ids, "List pull requests", |forge, repo| {
                forge.pull_requests.open_pull_requests(repo)
            })
            .await?
            .into_iter()
            .map(|r| RepoPullRequests {
                repo: r.repo,
                name: r.name,
                forge: r.forge,
                result: r.result,
            })
            .collect())
    }

    /// Runs `read` on the forge repository of each of `ids` (all when
    /// empty, see [`App::resolve_targets`]): the repo of the remote its
    /// forge status uses. One network job per repo, in parallel; in
    /// project order. `what` names the jobs in the drawer.
    pub(super) async fn per_forge_repo<T: Send + 'static>(
        &self,
        ids: &[RepoId],
        what: &str,
        read: fn(&ForgePorts, &ForgeRepo) -> Result<T, ForgeError>,
    ) -> Result<Vec<PerForgeRepo<T>>, AppError> {
        let rows = self.target_rows(ids);
        if rows.is_empty() {
            return Err(AppError::InvalidInput("no repository to list".into()));
        }
        let mut jobs = Vec::new();
        for row in rows {
            let git = self.services.git.clone();
            let forge = self.services.forge.clone();
            let links = self.ext.forges.clone();
            let (path, preferred) = (row.path.clone(), upstream_remote(&row));
            let spec = super::forge_op(Some(row.id), format!("{what} of {}", row.name));
            let handle = self.scheduler.submit(spec, move |_| {
                let remotes = git.remotes.remotes(&path)?;
                let accounts = forge.accounts.accounts()?;
                Ok(
                    match locate(&remotes, preferred.as_deref(), &accounts, &links) {
                        Located::Repo { repo, .. } => {
                            let result = read(&forge, &repo);
                            (Some(repo), result.map_err(|e| e.to_string()))
                        }
                        Located::SignedOut { host } => {
                            (None, Err(format!("not signed in to {host}")))
                        }
                        Located::NotOnForge => (None, Err("no remote on a known forge".to_owned())),
                    },
                )
            });
            jobs.push((row.id, row.name, handle));
        }
        let mut out = Vec::new();
        for (repo, name, handle) in jobs {
            let (forge, result) = handle
                .wait()
                .await
                .unwrap_or_else(|e| (None, Err(e.to_string())));
            out.push(PerForgeRepo {
                repo,
                name,
                forge,
                result,
            });
        }
        Ok(out)
    }

    /// Merges `pr` on the forge, only if its head is still the commit it was
    /// listed with; then fetches the repo and re-reads its forge status.
    pub async fn merge_pull_request(
        &self,
        repo: RepoId,
        forge_repo: &ForgeRepo,
        pr: &PullRequestStatus,
        method: MergeMethod,
        delete_source_branch: bool,
    ) -> Result<MergeReport, AppError> {
        if pr.draft {
            return Err(AppError::InvalidInput(format!(
                "#{} is a draft: mark it ready on the forge first",
                pr.number
            )));
        }
        let options = MergeOptions {
            method,
            delete_source_branch,
            expected_head: (!pr.head_sha.is_empty()).then(|| pr.head_sha.clone()),
        };
        let forge = self.services.forge.clone();
        let (target, number) = (forge_repo.clone(), pr.number);
        let spec = super::forge_op(
            Some(repo),
            format!("Merge pull request {} #{number}", forge_repo.path),
        );
        let report = self
            .scheduler
            .submit(spec, move |_| {
                Ok(forge
                    .pull_request_writer
                    .merge_pull_request(&target, number, &options)?)
            })
            .wait()
            .await?;
        // The target branch moved on the forge: show it locally, and drop
        // the remote-tracking branch of a source branch deleted there.
        self.fetch(&[repo]);
        self.load_forge(repo, true);
        self.emit(AppEvent::Notice(match &report.warning {
            Some(w) => format!("Merged {} #{number} ({w})", forge_repo.path),
            None => format!("Merged {} #{number}", forge_repo.path),
        }));
        Ok(report)
    }

    /// The logins a pull request of `forge_repo` (the forge repository of
    /// `repo`) can be assigned to, sorted; empty when the token may not
    /// list them.
    pub async fn assignable_users(
        &self,
        repo: RepoId,
        forge_repo: &ForgeRepo,
    ) -> Result<Vec<String>, AppError> {
        let forge = self.services.forge.clone();
        let target = forge_repo.clone();
        let spec = super::forge_op(
            Some(repo),
            format!("Read the assignable users of {}", forge_repo.path),
        );
        Ok(self
            .scheduler
            .submit(spec, move |_| {
                Ok(forge.pull_requests.assignable_users(&target)?)
            })
            .wait()
            .await?)
    }

    /// Replaces the assignees of pull request `number` of `forge_repo`
    /// (empty: unassigns all). Returns them as the forge kept them, which
    /// may be fewer than asked (GitHub drops a login it cannot assign,
    /// GitLab Free keeps one assignee).
    pub async fn set_pull_request_assignees(
        &self,
        repo: RepoId,
        forge_repo: &ForgeRepo,
        number: u64,
        assignees: Vec<String>,
    ) -> Result<Vec<String>, AppError> {
        let forge = self.services.forge.clone();
        let target = forge_repo.clone();
        let spec = super::forge_op(
            Some(repo),
            format!("Assign pull request {} #{number}", forge_repo.path),
        );
        Ok(self
            .scheduler
            .submit(spec, move |_| {
                Ok(forge
                    .pull_request_writer
                    .set_pull_request_assignees(&target, number, &assignees)?)
            })
            .wait()
            .await?)
    }

    // ----- CI logs and reruns -------------------------------------------------

    /// The error excerpt of a job's log, if it was already read.
    #[must_use]
    pub fn cached_ci_log(&self, repo: RepoId, job: u64) -> Option<CiJobLog> {
        lock(&self.session)
            .as_ref()
            .and_then(|s| s.ci_logs.get(&(repo, job)).cloned())
    }

    /// The error excerpt of the log of `job` (a failed job of the current
    /// branch's CI of `repo`), read once then kept.
    pub async fn ci_job_log(&self, repo: RepoId, job: &CiJob) -> Result<CiJobLog, AppError> {
        let Some(id) = job.id else {
            return Err(AppError::InvalidInput(format!(
                "{}: its log is on the CI that posted it",
                job.name
            )));
        };
        if let Some(log) = self.cached_ci_log(repo, id) {
            return Ok(log);
        }
        let row = self
            .rows()
            .into_iter()
            .find(|r| r.id == repo)
            .ok_or_else(|| AppError::InvalidInput("unknown repository".into()))?;
        let git = self.services.git.clone();
        let forge = self.services.forge.clone();
        let links = self.ext.forges.clone();
        let (path, preferred, job) = (row.path.clone(), upstream_remote(&row), job.clone());
        let spec = super::forge_op(Some(repo), format!("CI log of {} ({})", row.name, job.name));
        let log = self
            .scheduler
            .submit(spec, move |_| {
                let target = forge_repo(&git, &forge, &links, &path, preferred.as_deref())?;
                Ok(forge.ci.ci_job_log(&target, &job)?)
            })
            .wait()
            .await?;
        if let Some(s) = lock(&self.session).as_mut() {
            if s.ci_logs.len() >= MAX_CACHED_LOGS {
                s.ci_logs.clear();
            }
            s.ci_logs.insert((repo, id), log.clone());
        }
        Ok(log)
    }

    /// Reruns the failed CI jobs of the current branch of `ids` (every
    /// shown repo when empty), in the background; repos whose CI does not
    /// fail are skipped. Reported like the other batches, failures in the
    /// drawer; the CI of each rerun repo is then followed closely.
    pub(super) fn rerun_failed_ci(&self, ids: &[RepoId]) {
        let rows = self.target_rows(ids);
        let mut skipped = 0;
        let mut jobs = Vec::new();
        for row in rows {
            let Some(run) = row
                .ci
                .run()
                .filter(|run| run.failed_jobs().next().is_some())
                .cloned()
            else {
                skipped += 1;
                continue;
            };
            let git = self.services.git.clone();
            let forge = self.services.forge.clone();
            let links = self.ext.forges.clone();
            let (path, preferred) = (row.path.clone(), upstream_remote(&row));
            let spec = super::forge_op(Some(row.id), format!("Rerun failed CI of {}", row.name));
            let handle = self.scheduler.submit(spec, move |_| {
                let target = forge_repo(&git, &forge, &links, &path, preferred.as_deref())?;
                Ok(forge.ci_writer.rerun_failed_ci(&target, &run)?)
            });
            jobs.push((row.id, handle));
        }
        let me = self.me.clone();
        self.scheduler.runtime().spawn(async move {
            let mut done = Vec::new();
            let mut failed = 0;
            for (repo, handle) in jobs {
                match handle.wait().await {
                    Ok(_) => done.push(repo),
                    Err(_) => failed += 1,
                }
            }
            let Some(app) = me.upgrade() else { return };
            if let Some(s) = lock(&app.session).as_mut() {
                // The new runs take a moment to show on the forge.
                let until = Instant::now() + Duration::from_secs(CI_WATCH_SECS);
                for repo in &done {
                    s.ci_watch.insert(*repo, until);
                }
            }
            for repo in &done {
                app.load_forge(*repo, true);
            }
            app.emit(AppEvent::BatchFinished(
                "Rerun failed CI".into(),
                done.len(),
                failed,
                skipped,
            ));
        });
    }

    // ----- browse an account to clone from ---------------------------------

    /// The user's namespace, organizations and groups on an account.
    pub async fn forge_namespaces(
        &self,
        account: &ForgeAccount,
    ) -> Result<Vec<Namespace>, AppError> {
        let forge = self.services.forge.clone();
        let account = account.clone();
        let spec = super::forge_op(None, format!("List namespaces on {}", account.host));
        Ok(self
            .scheduler
            .submit(spec, move |_| Ok(forge.directory.namespaces(&account)?))
            .wait()
            .await?)
    }

    /// Repositories of a namespace.
    pub async fn forge_repositories(
        &self,
        account: &ForgeAccount,
        namespace: &Namespace,
    ) -> Result<Vec<RemoteRepo>, AppError> {
        let forge = self.services.forge.clone();
        let (account, namespace) = (account.clone(), namespace.clone());
        let spec = super::forge_op(None, format!("List repositories of {}", namespace.path));
        Ok(self
            .scheduler
            .submit(spec, move |_| {
                Ok(forge.directory.repositories(&account, &namespace)?)
            })
            .wait()
            .await?)
    }
}
