//! Fakes of the forge ports: an in-memory forge, and an in-memory keychain
//! with its account list.

use std::collections::HashMap;
use std::sync::{Condvar, Mutex};

use super::lock;
use crate::error::ForgeError;
use crate::forge::{
    AutoMergeReport, CiJob, CiJobLog, CiRun, CloseReason, ForgeAccount, ForgeKind, ForgeRepo,
    ForgeToken, Issue, IssueChoices, IssueDraft, IssueRef, MergeOptions, MergeReport, MergeState,
    Namespace, NamespaceKind, NewRemoteRepo, PullRequestDraft, PullRequestRef, PullRequestStatus,
    Release, ReleaseDraft, ReleaseRef, RemoteRepo, ReviewState,
};
use crate::ports::{
    CiReader, CiWriter, CredentialStore, ForgeAccountStore, ForgeDirectory, ForgeSignIn,
    IssueReader, IssueWriter, PullRequestReader, PullRequestWriter, ReleaseFeed, ReleaseWriter,
};

/// A pull request created through the fake.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreatedPullRequest {
    /// Repository path on the forge.
    pub repo: String,
    /// The draft it was created from.
    pub draft: PullRequestDraft,
    /// Number given.
    pub number: u64,
    /// Description, after any later edit.
    pub description: String,
}

/// A pull request merged through the fake.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergedPullRequest {
    /// Repository path on the forge.
    pub repo: String,
    /// Number.
    pub number: u64,
    /// Options it was merged with.
    pub options: MergeOptions,
}

/// An issue of the fake, open or closed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakeIssue {
    /// Repository path on the forge.
    pub repo: String,
    /// The issue.
    pub issue: Issue,
    /// Still open.
    pub open: bool,
    /// Why it was last closed.
    pub reason: Option<CloseReason>,
    /// Comments posted on it.
    pub comments: Vec<String>,
}

/// A host known to the fake: provider, accepted token, user.
type FakeHost = (ForgeKind, String, String);

#[derive(Default)]
struct ForgeState {
    /// `(repo path, branch)` → open pull request.
    open: HashMap<(String, String), PullRequestStatus>,
    /// `(repo path, branch)` → CI run of the branch head.
    ci: HashMap<(String, String), CiRun>,
    /// `(repo path, job id)` → log of the job.
    logs: HashMap<(String, u64), CiJobLog>,
    log_reads: usize,
    /// `(repo path, run sha)` of every rerun asked.
    reruns: Vec<(String, String)>,
    created: Vec<CreatedPullRequest>,
    merged: Vec<MergedPullRequest>,
    /// `(repo path, number)` → options of an armed forge auto-merge.
    auto_merges: HashMap<(String, u64), MergeOptions>,
    /// Repo paths whose forge auto-merge is refused, with the error.
    auto_merge_refused: HashMap<String, ForgeError>,
    issues: Vec<FakeIssue>,
    /// Repo path → its labels and assignees; a repo missing has issues
    /// with nothing to choose from.
    issue_choices: HashMap<String, IssueChoices>,
    /// Repo paths with issues disabled.
    no_issues: Vec<String>,
    repos: HashMap<String, Vec<RemoteRepo>>,
    /// `(repo path, draft)` of every release still on the forge.
    releases: Vec<(String, ReleaseDraft)>,
    hosts: HashMap<String, FakeHost>,
    /// Repo paths whose calls fail.
    failing: HashMap<String, ForgeError>,
    /// Repo paths whose pull request reads alone fail.
    failing_pull_requests: HashMap<String, ForgeError>,
    reads: usize,
    /// Status reads served, by repo path.
    reads_by: HashMap<String, usize>,
}

/// An in-memory forge serving every host it was told about.
#[derive(Default)]
pub struct FakeForge {
    state: Mutex<ForgeState>,
    /// Repo paths whose status reads wait, with how many are waiting.
    held: Mutex<HashMap<String, usize>>,
    released: Condvar,
}

impl FakeForge {
    /// An empty forge.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Declares a host with its provider, the token it accepts and its user.
    pub fn with_host(&self, host: &str, kind: ForgeKind, token: &str, user: &str) {
        lock(&self.state)
            .hosts
            .insert(host.into(), (kind, token.into(), user.into()));
    }

    /// Declares an open pull request for `branch` of repo `path`.
    pub fn with_open(&self, path: &str, branch: &str, pr: PullRequestStatus) {
        lock(&self.state)
            .open
            .insert((path.into(), branch.into()), pr);
    }

    /// Declares the CI run of `branch` of repo `path`.
    pub fn with_ci(&self, path: &str, branch: &str, run: CiRun) {
        lock(&self.state)
            .ci
            .insert((path.into(), branch.into()), run);
    }

    /// Declares the log of job `job` of repo `path`.
    pub fn with_ci_log(&self, path: &str, job: u64, log: CiJobLog) {
        lock(&self.state).logs.insert((path.into(), job), log);
    }

    /// Refuses to arm the forge's auto-merge on repo `path` with `error`
    /// (the repository setting is off, a token scope is missing).
    pub fn refuse_auto_merge(&self, path: &str, error: ForgeError) {
        lock(&self.state)
            .auto_merge_refused
            .insert(path.into(), error);
    }

    /// The pull requests whose forge auto-merge is armed, as
    /// `(repo path, number, options)`, sorted.
    #[must_use]
    pub fn auto_merges(&self) -> Vec<(String, u64, MergeOptions)> {
        let mut out: Vec<_> = lock(&self.state)
            .auto_merges
            .iter()
            .map(|((path, number), options)| (path.clone(), *number, options.clone()))
            .collect();
        out.sort_by(|a, b| (&a.0, a.1).cmp(&(&b.0, b.1)));
        out
    }

    /// Number of job logs served.
    #[must_use]
    pub fn log_reads(&self) -> usize {
        lock(&self.state).log_reads
    }

    /// `(repo path, run sha)` of every rerun asked so far.
    #[must_use]
    pub fn reruns(&self) -> Vec<(String, String)> {
        lock(&self.state).reruns.clone()
    }

    /// Declares the repositories of a namespace.
    pub fn with_repos(&self, namespace: &str, repos: Vec<RemoteRepo>) {
        lock(&self.state).repos.insert(namespace.into(), repos);
    }

    /// Makes every call on repo `path` fail with `error`.
    pub fn fail(&self, path: &str, error: ForgeError) {
        lock(&self.state).failing.insert(path.into(), error);
    }

    /// Makes the calls on repo `path` answer again.
    pub fn recover(&self, path: &str) {
        lock(&self.state).failing.remove(path);
    }

    /// Makes the pull request reads of repo `path` fail with `error`, or
    /// succeed again with `None`; its CI reads still answer.
    pub fn fail_pull_requests(&self, path: &str, error: Option<ForgeError>) {
        let mut s = lock(&self.state);
        match error {
            Some(e) => s.failing_pull_requests.insert(path.into(), e),
            None => s.failing_pull_requests.remove(path),
        };
    }

    /// Pull requests created so far.
    #[must_use]
    pub fn created(&self) -> Vec<CreatedPullRequest> {
        lock(&self.state).created.clone()
    }

    /// Pull requests merged so far.
    #[must_use]
    pub fn merged(&self) -> Vec<MergedPullRequest> {
        lock(&self.state).merged.clone()
    }

    /// Declares an open issue of repo `path`.
    pub fn with_issue(&self, path: &str, issue: Issue) {
        lock(&self.state).issues.push(FakeIssue {
            repo: path.into(),
            issue,
            open: true,
            reason: None,
            comments: Vec::new(),
        });
    }

    /// Declares the labels and assignees of repo `path` (the assignees
    /// are also those its pull requests can be assigned to).
    pub fn with_issue_choices(&self, path: &str, choices: IssueChoices) {
        lock(&self.state).issue_choices.insert(path.into(), choices);
    }

    /// Disables the issues of repo `path`.
    pub fn without_issues(&self, path: &str) {
        lock(&self.state).no_issues.push(path.into());
    }

    /// Every issue, open or closed, created or declared.
    #[must_use]
    pub fn issues(&self) -> Vec<FakeIssue> {
        lock(&self.state).issues.clone()
    }

    /// Fails when `repo` fails or has issues disabled.
    /// The releases on the forge, as `(repo path, draft)`.
    #[must_use]
    pub fn releases(&self) -> Vec<(String, ReleaseDraft)> {
        lock(&self.state).releases.clone()
    }

    fn check_issues(&self, repo: &ForgeRepo) -> Result<(), ForgeError> {
        self.check(repo)?;
        if lock(&self.state).no_issues.contains(&repo.path) {
            return Err(ForgeError::Unsupported(format!(
                "issues are disabled on {}",
                repo.path
            )));
        }
        Ok(())
    }

    /// Makes the status reads of repo `path` wait until [`Self::release`]
    /// (a slow forge).
    pub fn hold(&self, path: &str) {
        lock(&self.held).insert(path.into(), 0);
    }

    /// Number of status reads of repo `path` waiting on [`Self::hold`].
    #[must_use]
    pub fn waiting(&self, path: &str) -> usize {
        lock(&self.held).get(path).copied().unwrap_or(0)
    }

    /// Lets the held status reads of repo `path` go on.
    pub fn release(&self, path: &str) {
        lock(&self.held).remove(path);
        self.released.notify_all();
    }

    /// Number of status reads served.
    #[must_use]
    pub fn reads(&self) -> usize {
        lock(&self.state).reads
    }

    /// Number of status reads served for the repo at `path`, unlike
    /// [`Self::reads`] blind to the other repos' reads.
    #[must_use]
    pub fn reads_of(&self, path: &str) -> usize {
        lock(&self.state).reads_by.get(path).copied().unwrap_or(0)
    }

    fn check(&self, repo: &ForgeRepo) -> Result<(), ForgeError> {
        match lock(&self.state).failing.get(&repo.path) {
            Some(e) => Err(e.clone()),
            None => Ok(()),
        }
    }
}

impl PullRequestReader for FakeForge {
    fn pull_request_for_branch(
        &self,
        repo: &ForgeRepo,
        branch: &str,
    ) -> Result<Option<PullRequestStatus>, ForgeError> {
        self.check(repo)?;
        {
            let mut state = lock(&self.state);
            state.reads += 1;
            *state.reads_by.entry(repo.path.clone()).or_default() += 1;
        }
        let mut held = lock(&self.held);
        if let Some(n) = held.get_mut(&repo.path) {
            *n += 1;
        }
        while held.contains_key(&repo.path) {
            held = self
                .released
                .wait(held)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        drop(held);
        let s = lock(&self.state);
        if let Some(e) = s.failing_pull_requests.get(&repo.path) {
            return Err(e.clone());
        }
        Ok(s.open.get(&(repo.path.clone(), branch.to_owned())).cloned())
    }

    fn open_pull_requests(&self, repo: &ForgeRepo) -> Result<Vec<PullRequestStatus>, ForgeError> {
        self.check(repo)?;
        let mut open: Vec<PullRequestStatus> = lock(&self.state)
            .open
            .iter()
            .filter(|((path, _), _)| *path == repo.path)
            .map(|(_, pr)| pr.clone())
            .collect();
        open.sort_by_key(|pr| pr.number);
        Ok(open)
    }

    fn assignable_users(&self, repo: &ForgeRepo) -> Result<Vec<String>, ForgeError> {
        self.check(repo)?;
        Ok(lock(&self.state)
            .issue_choices
            .get(&repo.path)
            .map(|c| c.assignees.clone())
            .unwrap_or_default())
    }
}

impl CiReader for FakeForge {
    fn ci_for_branch(&self, repo: &ForgeRepo, branch: &str) -> Result<Option<CiRun>, ForgeError> {
        self.check(repo)?;
        Ok(lock(&self.state)
            .ci
            .get(&(repo.path.clone(), branch.to_owned()))
            .cloned())
    }

    fn ci_job_log(&self, repo: &ForgeRepo, job: &CiJob) -> Result<CiJobLog, ForgeError> {
        self.check(repo)?;
        let mut s = lock(&self.state);
        s.log_reads += 1;
        job.id
            .and_then(|id| s.logs.get(&(repo.path.clone(), id)).cloned())
            .ok_or_else(|| ForgeError::NotFound {
                host: repo.account.host.clone(),
                what: format!("log of job {}", job.name),
            })
    }
}

impl CiWriter for FakeForge {
    /// Refuses a run without a failed job, as the forges do.
    fn rerun_failed_ci(&self, repo: &ForgeRepo, run: &CiRun) -> Result<usize, ForgeError> {
        self.check(repo)?;
        if run.failed_jobs().next().is_none() {
            return Err(ForgeError::Unsupported("no failed job to rerun".into()));
        }
        lock(&self.state)
            .reruns
            .push((repo.path.clone(), run.sha.clone()));
        Ok(1)
    }
}

impl PullRequestWriter for FakeForge {
    fn create_pull_request(
        &self,
        repo: &ForgeRepo,
        draft: &PullRequestDraft,
    ) -> Result<PullRequestRef, ForgeError> {
        self.check(repo)?;
        let mut s = lock(&self.state);
        let number = u64::try_from(s.created.len()).unwrap_or(0) + 1;
        let url = format!("https://{}/{}/pull/{number}", repo.account.host, repo.path);
        s.created.push(CreatedPullRequest {
            repo: repo.path.clone(),
            draft: draft.clone(),
            number,
            description: draft.description.clone(),
        });
        s.open.insert(
            (repo.path.clone(), draft.source.clone()),
            PullRequestStatus {
                number,
                title: draft.title.clone(),
                url: url.clone(),
                draft: draft.draft,
                source: draft.source.clone(),
                target: draft.target.clone(),
                head_sha: String::new(),
                author: String::new(),
                ci: None,
                review: ReviewState::Pending,
                merge: MergeState::Unknown,
                from_fork: false,
                auto_merge: false,
                assignees: Vec::new(),
            },
        );
        Ok(PullRequestRef { number, url })
    }

    fn set_pull_request_description(
        &self,
        repo: &ForgeRepo,
        number: u64,
        description: &str,
    ) -> Result<(), ForgeError> {
        self.check(repo)?;
        let mut s = lock(&self.state);
        let pr = s
            .created
            .iter_mut()
            .find(|c| c.repo == repo.path && c.number == number)
            .ok_or_else(|| ForgeError::NotFound {
                host: repo.account.host.clone(),
                what: format!("pull request {number}"),
            })?;
        description.clone_into(&mut pr.description);
        Ok(())
    }

    /// Refuses a draft, or a head that moved since `expected_head`, as the
    /// forges do.
    fn merge_pull_request(
        &self,
        repo: &ForgeRepo,
        number: u64,
        options: &MergeOptions,
    ) -> Result<MergeReport, ForgeError> {
        self.check(repo)?;
        let mut s = lock(&self.state);
        let key = s
            .open
            .iter()
            .find(|((path, _), pr)| *path == repo.path && pr.number == number)
            .map(|(k, pr)| (k.clone(), pr.clone()));
        let Some((key, pr)) = key else {
            return Err(ForgeError::NotFound {
                host: repo.account.host.clone(),
                what: format!("pull request {number}"),
            });
        };
        let refuse = |message: &str| ForgeError::Http {
            host: repo.account.host.clone(),
            status: 405,
            message: message.into(),
        };
        if pr.draft {
            return Err(refuse("draft"));
        }
        if options
            .expected_head
            .as_ref()
            .is_some_and(|sha| *sha != pr.head_sha)
        {
            return Err(refuse("head branch was modified"));
        }
        s.open.remove(&key);
        s.auto_merges.remove(&(repo.path.clone(), number));
        s.merged.push(MergedPullRequest {
            repo: repo.path.clone(),
            number,
            options: options.clone(),
        });
        Ok(MergeReport::default())
    }

    /// Marks the pull request armed (read back as `auto_merge`); refused
    /// for a draft or a repo made to [`FakeForge::refuse_auto_merge`].
    fn enable_auto_merge(
        &self,
        repo: &ForgeRepo,
        number: u64,
        options: &MergeOptions,
    ) -> Result<AutoMergeReport, ForgeError> {
        self.check(repo)?;
        let mut s = lock(&self.state);
        if let Some(e) = s.auto_merge_refused.get(&repo.path) {
            return Err(e.clone());
        }
        let Some(pr) = s
            .open
            .iter_mut()
            .find(|((path, _), pr)| *path == repo.path && pr.number == number)
            .map(|(_, pr)| pr)
        else {
            return Err(ForgeError::NotFound {
                host: repo.account.host.clone(),
                what: format!("pull request {number}"),
            });
        };
        if pr.draft {
            return Err(ForgeError::Http {
                host: repo.account.host.clone(),
                status: 422,
                message: "draft".into(),
            });
        }
        pr.auto_merge = true;
        s.auto_merges
            .insert((repo.path.clone(), number), options.clone());
        Ok(AutoMergeReport::default())
    }

    fn disable_auto_merge(&self, repo: &ForgeRepo, number: u64) -> Result<(), ForgeError> {
        self.check(repo)?;
        let mut s = lock(&self.state);
        for ((path, _), pr) in &mut s.open {
            if *path == repo.path && pr.number == number {
                pr.auto_merge = false;
            }
        }
        s.auto_merges.remove(&(repo.path.clone(), number));
        Ok(())
    }

    /// Keeps the logins the repo can be assigned to and drops the others,
    /// as GitHub does.
    fn set_pull_request_assignees(
        &self,
        repo: &ForgeRepo,
        number: u64,
        assignees: &[String],
    ) -> Result<Vec<String>, ForgeError> {
        self.check(repo)?;
        let mut s = lock(&self.state);
        let assignable = s
            .issue_choices
            .get(&repo.path)
            .map(|c| c.assignees.clone())
            .unwrap_or_default();
        let kept: Vec<String> = assignees
            .iter()
            .filter(|a| assignable.contains(a))
            .cloned()
            .collect();
        let pr = s
            .open
            .iter_mut()
            .find(|((path, _), pr)| *path == repo.path && pr.number == number)
            .map(|(_, pr)| pr)
            .ok_or_else(|| ForgeError::NotFound {
                host: repo.account.host.clone(),
                what: format!("pull request {number}"),
            })?;
        pr.assignees.clone_from(&kept);
        Ok(kept)
    }
}

impl IssueReader for FakeForge {
    fn open_issues(&self, repo: &ForgeRepo) -> Result<Vec<Issue>, ForgeError> {
        self.check_issues(repo)?;
        let mut open: Vec<Issue> = lock(&self.state)
            .issues
            .iter()
            .filter(|i| i.repo == repo.path && i.open)
            .map(|i| i.issue.clone())
            .collect();
        open.sort_by_key(|i| i.number);
        Ok(open)
    }

    fn issue_choices(&self, repo: &ForgeRepo) -> Result<IssueChoices, ForgeError> {
        self.check_issues(repo)?;
        Ok(lock(&self.state)
            .issue_choices
            .get(&repo.path)
            .cloned()
            .unwrap_or_default())
    }
}

impl FakeForge {
    fn find_issue<'a>(
        s: &'a mut ForgeState,
        repo: &ForgeRepo,
        number: u64,
    ) -> Result<&'a mut FakeIssue, ForgeError> {
        s.issues
            .iter_mut()
            .find(|i| i.repo == repo.path && i.issue.number == number)
            .ok_or_else(|| ForgeError::NotFound {
                host: repo.account.host.clone(),
                what: format!("issue {number}"),
            })
    }
}

impl ReleaseWriter for FakeForge {
    fn create_release(
        &self,
        repo: &ForgeRepo,
        draft: &ReleaseDraft,
    ) -> Result<ReleaseRef, ForgeError> {
        self.check(repo)?;
        let mut s = lock(&self.state);
        if s.releases
            .iter()
            .any(|(r, d)| *r == repo.path && d.tag == draft.tag)
        {
            return Err(ForgeError::Http {
                host: repo.account.host.clone(),
                status: 422,
                message: format!("a release of {} already exists", draft.tag),
            });
        }
        s.releases.push((repo.path.clone(), draft.clone()));
        Ok(ReleaseRef {
            id: draft.tag.clone(),
            url: format!(
                "https://{}/{}/releases/tag/{}",
                repo.account.host, repo.path, draft.tag
            ),
            draft: draft.draft,
        })
    }

    fn delete_release(&self, repo: &ForgeRepo, release: &ReleaseRef) -> Result<(), ForgeError> {
        self.check(repo)?;
        lock(&self.state)
            .releases
            .retain(|(r, d)| !(*r == repo.path && d.tag == release.id));
        Ok(())
    }
}

impl IssueWriter for FakeForge {
    fn create_issue(&self, repo: &ForgeRepo, draft: &IssueDraft) -> Result<IssueRef, ForgeError> {
        self.check_issues(repo)?;
        let mut s = lock(&self.state);
        let number = s
            .issues
            .iter()
            .filter(|i| i.repo == repo.path)
            .map(|i| i.issue.number)
            .max()
            .unwrap_or(0)
            + 1;
        let url = format!(
            "https://{}/{}/issues/{number}",
            repo.account.host, repo.path
        );
        s.issues.push(FakeIssue {
            repo: repo.path.clone(),
            issue: Issue {
                number,
                title: draft.title.clone(),
                url: url.clone(),
                author: repo.account.user.clone(),
                labels: draft.labels.clone(),
                assignees: draft.assignees.clone(),
                created_at: None,
            },
            open: true,
            reason: None,
            comments: if draft.description.is_empty() {
                Vec::new()
            } else {
                vec![draft.description.clone()]
            },
        });
        Ok(IssueRef { number, url })
    }

    fn close_issue(
        &self,
        repo: &ForgeRepo,
        number: u64,
        reason: CloseReason,
        comment: Option<&str>,
    ) -> Result<(), ForgeError> {
        self.check_issues(repo)?;
        let mut s = lock(&self.state);
        let issue = Self::find_issue(&mut s, repo, number)?;
        if let Some(c) = comment {
            issue.comments.push(c.to_owned());
        }
        issue.open = false;
        issue.reason = Some(reason);
        Ok(())
    }

    fn reopen_issue(&self, repo: &ForgeRepo, number: u64) -> Result<(), ForgeError> {
        self.check_issues(repo)?;
        let mut s = lock(&self.state);
        Self::find_issue(&mut s, repo, number)?.open = true;
        Ok(())
    }
}

impl ForgeDirectory for FakeForge {
    fn namespaces(&self, account: &ForgeAccount) -> Result<Vec<Namespace>, ForgeError> {
        let s = lock(&self.state);
        let mut out = vec![Namespace {
            path: account.user.clone(),
            kind: NamespaceKind::User,
        }];
        let mut others: Vec<&String> = s.repos.keys().filter(|k| **k != account.user).collect();
        others.sort();
        out.extend(others.into_iter().map(|p| Namespace {
            path: p.clone(),
            kind: NamespaceKind::Group,
        }));
        Ok(out)
    }

    fn repositories(
        &self,
        _account: &ForgeAccount,
        namespace: &Namespace,
    ) -> Result<Vec<RemoteRepo>, ForgeError> {
        Ok(lock(&self.state)
            .repos
            .get(&namespace.path)
            .cloned()
            .unwrap_or_default())
    }

    /// Adds the repository to the namespace's list; a name taken there, or
    /// a path made to [`FakeForge::fail`], is refused.
    fn create_repository(
        &self,
        account: &ForgeAccount,
        namespace: &Namespace,
        repo: &NewRemoteRepo,
    ) -> Result<RemoteRepo, ForgeError> {
        let path = format!("{}/{}", namespace.path, repo.name);
        let mut s = lock(&self.state);
        if let Some(e) = s.failing.get(&path) {
            return Err(e.clone());
        }
        let list = s.repos.entry(namespace.path.clone()).or_default();
        if list.iter().any(|r| r.name == repo.name) {
            return Err(ForgeError::Http {
                host: account.host.clone(),
                status: 422,
                message: "name already exists on this account".into(),
            });
        }
        let created = RemoteRepo {
            path: path.clone(),
            name: repo.name.clone(),
            description: repo.description.clone(),
            https_url: format!("https://{}/{path}.git", account.host),
            ssh_url: format!("git@{}:{path}.git", account.host),
            default_branch: None,
            archived: false,
        };
        list.push(created.clone());
        Ok(created)
    }
}

impl ForgeSignIn for FakeForge {
    fn kinds(&self) -> Vec<ForgeKind> {
        vec![ForgeKind::github(), ForgeKind::gitlab()]
    }

    fn verify(
        &self,
        host: &str,
        kind: Option<&ForgeKind>,
        token: &ForgeToken,
    ) -> Result<ForgeAccount, ForgeError> {
        let s = lock(&self.state);
        let (real, valid, user) = s.hosts.get(host).ok_or_else(|| ForgeError::Network {
            host: host.into(),
            message: "unknown host".into(),
        })?;
        if kind.is_some_and(|k| k != real) {
            return Err(ForgeError::UnknownForge(host.into()));
        }
        if token.expose() != valid {
            return Err(ForgeError::Unauthorized {
                host: host.into(),
                status: 401,
            });
        }
        Ok(ForgeAccount {
            host: host.into(),
            kind: real.clone(),
            api_url: format!("https://{host}/api"),
            user: user.clone(),
        })
    }
}

/// An in-memory keychain and account list.
#[derive(Default)]
pub struct InMemoryCredentials {
    tokens: Mutex<HashMap<String, ForgeToken>>,
    accounts: Mutex<Vec<ForgeAccount>>,
}

impl InMemoryCredentials {
    /// Empty.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl CredentialStore for InMemoryCredentials {
    fn token(&self, host: &str) -> Result<Option<ForgeToken>, ForgeError> {
        Ok(lock(&self.tokens).get(host).cloned())
    }
    fn set_token(&self, host: &str, token: &ForgeToken) -> Result<(), ForgeError> {
        lock(&self.tokens).insert(host.into(), token.clone());
        Ok(())
    }
    fn delete_token(&self, host: &str) -> Result<(), ForgeError> {
        lock(&self.tokens).remove(host);
        Ok(())
    }
}

impl ForgeAccountStore for InMemoryCredentials {
    fn accounts(&self) -> Result<Vec<ForgeAccount>, ForgeError> {
        Ok(lock(&self.accounts).clone())
    }
    fn save_accounts(&self, accounts: &[ForgeAccount]) -> Result<(), ForgeError> {
        *lock(&self.accounts) = accounts.to_vec();
        Ok(())
    }
}

/// A release feed answering with whatever release is set. Installs report
/// progress at once and succeed, unless [`fail_installs`](Self::fail_installs).
#[derive(Default)]
pub struct FakeReleaseFeed {
    latest: Mutex<Option<Release>>,
    install_error: Mutex<Option<String>>,
    installed: Mutex<Vec<String>>,
}

impl FakeReleaseFeed {
    /// Publishes `release` as the latest one.
    pub fn publish(&self, release: Release) {
        *lock(&self.latest) = Some(release);
    }

    /// Makes every later install fail with `message`.
    pub fn fail_installs(&self, message: &str) {
        *lock(&self.install_error) = Some(message.to_owned());
    }

    /// The versions installed so far, in order.
    pub fn installed(&self) -> Vec<String> {
        lock(&self.installed).clone()
    }
}

impl ReleaseFeed for FakeReleaseFeed {
    fn latest_release(&self) -> Result<Option<Release>, ForgeError> {
        Ok(lock(&self.latest).clone())
    }

    fn install(
        &self,
        release: &Release,
        progress: &dyn Fn(u8),
    ) -> Result<std::path::PathBuf, ForgeError> {
        progress(50);
        if let Some(message) = lock(&self.install_error).clone() {
            return Err(ForgeError::Update(message));
        }
        progress(100);
        lock(&self.installed).push(release.version.clone());
        Ok(std::path::PathBuf::from(format!(
            "archipel-{}",
            release.version
        )))
    }
}
