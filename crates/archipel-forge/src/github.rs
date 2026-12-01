//! GitHub and GitHub Enterprise Server (REST API v3).

use archipel_model::ForgeError;
use archipel_model::forge::{
    AutoMergeReport, CiJob, CiJobState, CiRun, CloseReason, ForgeKind, Issue, IssueChoices,
    IssueDraft, IssueRef, MergeMethod, MergeOptions, MergeReport, MergeState, Namespace,
    NamespaceKind, NewRemoteRepo, PullRequestDraft, PullRequestRef, PullRequestStatus,
    ReleaseDraft, ReleaseRef, RemoteRepo, ReviewState, overall_ci_state,
};
use serde::Deserialize;
use serde_json::json;

use crate::http::{
    Api, Auth, Method, already_released, encode, encode_path, optional, parse_time, permission,
    scoped,
};
use crate::provider::{
    CiApi, DirectoryApi, Endpoint, ForgeApi, IssueApi, PullRequestApi, ReleaseApi,
};

/// The GitHub provider.
pub struct GitHub;

const HEADERS: &[(&str, &str)] = &[
    ("Accept", "application/vnd.github+json"),
    ("X-GitHub-Api-Version", "2022-11-28"),
];

fn api<'a>(at: &'a Endpoint<'a>) -> Api<'a> {
    Api {
        http: at.http,
        host: at.host,
        base: at.api_url,
        token: at.token,
        auth: Auth::Bearer,
        extra_headers: HEADERS,
    }
}

#[derive(Deserialize)]
struct User {
    login: String,
}

#[derive(Deserialize)]
struct Ref {
    #[serde(rename = "ref")]
    name: String,
    sha: String,
    /// `None` when the fork was deleted.
    #[serde(default)]
    repo: Option<RefRepo>,
}

#[derive(Deserialize)]
struct RefRepo {
    full_name: String,
}

#[derive(Deserialize)]
struct Pull {
    number: u64,
    title: String,
    html_url: String,
    #[serde(default)]
    draft: bool,
    base: Ref,
    head: Ref,
    #[serde(default)]
    user: Option<User>,
    /// Only on the single pull request endpoint.
    #[serde(default)]
    mergeable_state: Option<String>,
    /// GraphQL id (auto-merge mutations).
    #[serde(default)]
    node_id: String,
    /// The armed auto-merge request, if any.
    #[serde(default)]
    auto_merge: Option<serde_json::Value>,
    #[serde(default)]
    assignees: Vec<User>,
}

/// The assignees of an issue or pull request, as the forge kept them.
#[derive(Deserialize)]
struct Assigned {
    #[serde(default)]
    assignees: Vec<User>,
}

/// The repository settings the auto-merge needs.
#[derive(Deserialize)]
struct RepoSettings {
    /// Only shown to users with push access.
    #[serde(default)]
    delete_branch_on_merge: Option<bool>,
}

/// A GraphQL answer: errors come with status 200.
#[derive(Deserialize)]
struct GraphQlAnswer {
    #[serde(default)]
    errors: Vec<GraphQlError>,
}

#[derive(Deserialize)]
struct GraphQlError {
    message: String,
}

#[derive(Deserialize)]
struct CheckRun {
    /// The job id, for a GitHub Actions check run.
    #[serde(default)]
    id: u64,
    /// The app that posted it (`github-actions`).
    #[serde(default)]
    app: Option<CheckApp>,
    #[serde(default)]
    name: String,
    status: String,
    conclusion: Option<String>,
    #[serde(default)]
    html_url: Option<String>,
}

#[derive(Deserialize)]
struct CheckApp {
    #[serde(default)]
    slug: String,
}

/// A GitHub Actions job (only its run is read).
#[derive(Deserialize)]
struct ActionsJob {
    run_id: u64,
}

#[derive(Deserialize)]
struct CheckRuns {
    check_runs: Vec<CheckRun>,
}

#[derive(Deserialize)]
struct CombinedStatus {
    #[serde(default)]
    statuses: Vec<CommitStatus>,
}

#[derive(Deserialize)]
struct CommitStatus {
    context: String,
    state: String,
    target_url: Option<String>,
}

#[derive(Deserialize)]
struct Branch {
    commit: BranchCommit,
}

#[derive(Deserialize)]
struct BranchCommit {
    sha: String,
}

#[derive(Deserialize)]
struct Review {
    state: String,
    user: Option<User>,
}

#[derive(Deserialize)]
struct Created {
    number: u64,
    html_url: String,
}

#[derive(Deserialize)]
struct Repo {
    full_name: String,
    name: String,
    description: Option<String>,
    clone_url: String,
    ssh_url: String,
    default_branch: Option<String>,
    #[serde(default)]
    archived: bool,
}

impl From<Repo> for RemoteRepo {
    fn from(r: Repo) -> Self {
        Self {
            path: r.full_name,
            name: r.name,
            description: r.description.filter(|d| !d.is_empty()),
            https_url: r.clone_url,
            ssh_url: r.ssh_url,
            default_branch: r.default_branch,
            archived: r.archived,
        }
    }
}

/// An issue, or a pull request: the issues endpoints list both.
#[derive(Deserialize)]
struct IssueItem {
    number: u64,
    title: String,
    html_url: String,
    #[serde(default)]
    user: Option<User>,
    #[serde(default)]
    labels: Vec<Label>,
    #[serde(default)]
    assignees: Vec<User>,
    #[serde(default)]
    created_at: Option<String>,
    /// Present on pull requests only.
    #[serde(default)]
    pull_request: Option<serde_json::Value>,
}

impl From<IssueItem> for Issue {
    fn from(i: IssueItem) -> Self {
        Self {
            number: i.number,
            title: i.title,
            url: i.html_url,
            author: i.user.map(|u| u.login).unwrap_or_default(),
            labels: i.labels.into_iter().map(|l| l.name).collect(),
            assignees: i.assignees.into_iter().map(|u| u.login).collect(),
            created_at: i.created_at.as_deref().and_then(parse_time),
        }
    }
}

#[derive(Deserialize)]
struct Label {
    name: String,
}

/// Whether a repository has issues.
#[derive(Deserialize)]
struct RepoFeatures {
    #[serde(default = "yes")]
    has_issues: bool,
}

const fn yes() -> bool {
    true
}

/// What a token needs to create, comment on and close issues.
const ISSUE_SCOPE: &str = "the token needs the repo scope (public_repo for a public \
                           repository) on a classic token, or Issues: read and write on a \
                           fine-grained token";

/// What a token needs to assign a pull request.
const ASSIGN_SCOPE: &str = "the token needs the repo scope (public_repo for a public                             repository) on a classic token, or Pull requests: read and write on                             a fine-grained token, and push access to the repository";

/// GitHub answers 410 Gone on the issues of a repository that disabled them.
fn issues_disabled<T>(result: Result<T, ForgeError>, repo: &str) -> Result<T, ForgeError> {
    match result {
        Err(ForgeError::Http { status: 410, .. }) => Err(ForgeError::Unsupported(format!(
            "issues are disabled on {repo}"
        ))),
        other => other,
    }
}

/// What a token needs to create or delete a release.
const RELEASE_SCOPE: &str = "the token needs the repo scope (public_repo for a public \
                             repository) on a classic token, or Contents: read and write on a \
                             fine-grained token";

#[derive(Deserialize)]
struct CreatedRelease {
    id: u64,
    html_url: String,
    #[serde(default)]
    draft: bool,
}

/// What a token needs to create a repository.
const CREATE_SCOPE: &str = "the token needs the repo scope (classic token) or Administration: \
                            read and write (fine-grained token), and in an organization the \
                            right to create repositories there";

/// The app slug of GitHub Actions check runs.
const ACTIONS_APP: &str = "github-actions";

/// What a token needs to read Actions logs.
const LOG_SCOPE: &str = "the token needs Actions: read (fine-grained token) or the repo scope \
                         (classic token)";

/// What a token needs to rerun Actions jobs.
const RERUN_SCOPE: &str = "the token needs Actions: read and write (fine-grained token) or the \
                           repo scope (classic token)";

/// State of one check run.
fn check_run_state(run: &CheckRun) -> CiJobState {
    match (run.status.as_str(), run.conclusion.as_deref()) {
        ("completed", Some("success")) => CiJobState::Success,
        ("completed", Some("neutral" | "skipped" | "stale")) => CiJobState::Skipped,
        ("completed", Some("cancelled")) => CiJobState::Canceled,
        ("completed", Some("action_required")) => CiJobState::Manual,
        ("completed", _) => CiJobState::Failed,
        ("in_progress", _) => CiJobState::Running,
        _ => CiJobState::Queued,
    }
}

/// State of one legacy commit status.
fn commit_status_state(state: &str) -> CiJobState {
    match state {
        "success" => CiJobState::Success,
        "pending" => CiJobState::Running,
        _ => CiJobState::Failed,
    }
}

/// The jobs of a commit: its check runs, then its commit statuses.
fn ci_jobs(runs: Vec<CheckRun>, combined: Option<CombinedStatus>) -> Vec<CiJob> {
    let mut jobs: Vec<CiJob> = runs
        .into_iter()
        .map(|r| CiJob {
            // Only GitHub Actions serves the log of a check run and reruns
            // it; other apps' checks are theirs.
            id: r
                .app
                .as_ref()
                .is_some_and(|a| a.slug == ACTIONS_APP)
                .then_some(r.id)
                .filter(|id| *id != 0),
            state: check_run_state(&r),
            name: r.name,
            stage: None,
            url: r.html_url,
        })
        .collect();
    jobs.extend(
        combined
            .into_iter()
            .flat_map(|c| c.statuses)
            .map(|s| CiJob {
                id: None,
                state: commit_status_state(&s.state),
                name: s.context,
                stage: None,
                url: s.target_url,
            }),
    );
    jobs
}

/// The check runs and legacy statuses of a commit, as jobs. Either may be
/// out of the token's scopes: it then contributes no job.
fn commit_ci(api: &Api<'_>, base: &str, sha: &str) -> Result<Vec<CiJob>, ForgeError> {
    let sha = encode(sha);
    let runs = optional(api.get::<CheckRuns>(
        &format!("{base}/commits/{sha}/check-runs?per_page=100"),
        "check runs",
    ))?
    .map(|r| r.check_runs)
    .unwrap_or_default();
    let combined = optional(
        api.get::<CombinedStatus>(&format!("{base}/commits/{sha}/status"), "commit status"),
    )?;
    Ok(ci_jobs(runs, combined))
}

/// Review state from the reviews (chronological): each reviewer's latest
/// decisive review counts; comments do not, a dismissal clears.
fn review_state(reviews: &[Review]) -> ReviewState {
    let mut latest: Vec<(String, &str)> = Vec::new();
    for r in reviews {
        let who = r.user.as_ref().map_or("", |u| u.login.as_str()).to_owned();
        let state = r.state.as_str();
        if !matches!(state, "APPROVED" | "CHANGES_REQUESTED" | "DISMISSED") {
            continue;
        }
        latest.retain(|(w, _)| *w != who);
        latest.push((who, state));
    }
    if latest.iter().any(|(_, s)| *s == "CHANGES_REQUESTED") {
        ReviewState::ChangesRequested
    } else if latest.iter().any(|(_, s)| *s == "APPROVED") {
        ReviewState::Approved
    } else {
        ReviewState::Pending
    }
}

/// Mergeability from `mergeable_state` (computed lazily by GitHub:
/// `unknown` until then).
fn merge_state(state: Option<&str>) -> MergeState {
    match state {
        None | Some("unknown") => MergeState::Unknown,
        // `unstable`: failing non-required checks; `has_hooks`: Enterprise
        // pre-receive hooks. Both merge.
        Some("clean" | "unstable" | "has_hooks") => MergeState::Mergeable,
        Some("dirty") => MergeState::Conflicts,
        Some("blocked") => MergeState::Blocked("blocked by branch protection".into()),
        Some("behind") => MergeState::Blocked("behind the target branch".into()),
        Some(other) => MergeState::Blocked(other.into()),
    }
}

/// A pull request with the CI of its head and its review state. CI and
/// reviews need extra scopes some tokens lack: a pull request without them
/// still shows, with no CI state.
fn status(api: &Api<'_>, base: &str, pull: Pull) -> Result<PullRequestStatus, ForgeError> {
    let jobs = commit_ci(api, base, &pull.head.sha)?;
    // A deleted fork has no head repository.
    let from_fork = match (&pull.head.repo, &pull.base.repo) {
        (Some(head), Some(base)) => !head.full_name.eq_ignore_ascii_case(&base.full_name),
        (None, Some(_)) => true,
        _ => false,
    };
    let reviews: Vec<Review> = optional(api.get(
        &format!("{base}/pulls/{}/reviews?per_page=100", pull.number),
        "reviews",
    ))?
    .unwrap_or_default();
    Ok(PullRequestStatus {
        number: pull.number,
        title: pull.title,
        url: pull.html_url,
        draft: pull.draft,
        source: pull.head.name,
        target: pull.base.name,
        head_sha: pull.head.sha,
        author: pull.user.map(|u| u.login).unwrap_or_default(),
        ci: overall_ci_state(&jobs),
        review: review_state(&reviews),
        merge: merge_state(pull.mergeable_state.as_deref()),
        from_fork,
        auto_merge: pull.auto_merge.is_some(),
        assignees: pull.assignees.into_iter().map(|u| u.login).collect(),
    })
}

/// The logins issues and pull requests of `base` can be assigned to,
/// sorted. Only users with push access may list (and set) them: empty
/// otherwise.
fn assignable(api: &Api<'_>, base: &str) -> Result<Vec<String>, ForgeError> {
    let users: Vec<User> =
        optional(api.get_pages(&format!("{base}/assignees?per_page=100"), "assignees"))?
            .unwrap_or_default();
    let mut logins: Vec<String> = users.into_iter().map(|u| u.login).collect();
    logins.sort_by_key(|l| l.to_lowercase());
    Ok(logins)
}

/// The GraphQL endpoint next to a REST API base (`https://api.github.com`,
/// `https://host/api/v3`).
fn graphql_url(api_url: &str) -> String {
    match api_url.strip_suffix("/v3") {
        Some(enterprise) => format!("{enterprise}/graphql"),
        None => format!("{api_url}/graphql"),
    }
}

/// Runs a GraphQL mutation. Its errors (auto-merge not allowed on the
/// repository, nothing left to wait for, a token without the right) come
/// back as [`ForgeError::Unsupported`] with GitHub's message.
fn mutation(
    at: &Endpoint,
    query: &str,
    variables: &serde_json::Value,
    what: &str,
) -> Result<(), ForgeError> {
    let api = api(at);
    let response = permission(
        api.send(
            Method::Post,
            graphql_url(at.api_url),
            Some(json!({ "query": query, "variables": variables })),
            what,
        ),
        &format!("change the auto-merge of {what}"),
    )?;
    let answer: GraphQlAnswer = api.decode(&response)?;
    if answer.errors.is_empty() {
        Ok(())
    } else {
        let messages: Vec<String> = answer.errors.into_iter().map(|e| e.message).collect();
        Err(ForgeError::Unsupported(messages.join("; ")))
    }
}

const ENABLE_AUTO_MERGE: &str = "mutation($id: ID!, $method: PullRequestMergeMethod!, \
     $head: GitObjectID) { enablePullRequestAutoMerge(input: {pullRequestId: $id, \
     mergeMethod: $method, expectedHeadOid: $head}) { clientMutationId } }";

const DISABLE_AUTO_MERGE: &str = "mutation($id: ID!) { disablePullRequestAutoMerge(input: \
     {pullRequestId: $id}) { clientMutationId } }";

impl ForgeApi for GitHub {
    fn kind(&self) -> ForgeKind {
        ForgeKind::github()
    }

    fn label(&self) -> &str {
        "GitHub"
    }

    fn recognizes(&self, host: &str) -> bool {
        host.split('.').any(|part| part == "github")
    }

    fn api_url(&self, host: &str) -> String {
        if host == "github.com" {
            "https://api.github.com".into()
        } else {
            format!("https://{host}/api/v3")
        }
    }

    fn current_user(&self, at: &Endpoint) -> Result<String, ForgeError> {
        Ok(api(at).get::<User>("/user", "user")?.login)
    }
}

impl PullRequestApi for GitHub {
    fn for_branch(
        &self,
        at: &Endpoint,
        repo: &str,
        branch: &str,
    ) -> Result<Option<PullRequestStatus>, ForgeError> {
        let api = api(at);
        let owner = repo.split('/').next().unwrap_or_default();
        let base = format!("/repos/{}", encode_path(repo));
        let pulls: Vec<Pull> = api.get(
            &format!(
                "{base}/pulls?state=open&per_page=1&head={}",
                encode(&format!("{owner}:{branch}"))
            ),
            &format!("repository {repo}"),
        )?;
        let Some(pull) = pulls.into_iter().next() else {
            return Ok(None);
        };
        status(&api, &base, pull).map(Some)
    }

    fn list_open(&self, at: &Endpoint, repo: &str) -> Result<Vec<PullRequestStatus>, ForgeError> {
        let api = api(at);
        let base = format!("/repos/{}", encode_path(repo));
        let pulls: Vec<Pull> = api.get_pages(
            &format!("{base}/pulls?state=open&per_page=100"),
            &format!("repository {repo}"),
        )?;
        pulls
            .into_iter()
            .map(|listed| {
                // Only the single pull request carries its mergeability.
                let pull = optional(
                    api.get::<Pull>(&format!("{base}/pulls/{}", listed.number), "pull request"),
                )?
                .unwrap_or(listed);
                status(&api, &base, pull)
            })
            .collect()
    }

    fn create(
        &self,
        at: &Endpoint,
        repo: &str,
        draft: &PullRequestDraft,
    ) -> Result<PullRequestRef, ForgeError> {
        let created: Created = api(at).write(
            Method::Post,
            &format!("/repos/{}/pulls", encode_path(repo)),
            json!({
                "title": draft.title,
                "head": draft.source,
                "base": draft.target,
                "body": draft.description,
                "draft": draft.draft,
            }),
            &format!("repository {repo}"),
        )?;
        Ok(PullRequestRef {
            number: created.number,
            url: created.html_url,
        })
    }

    fn set_description(
        &self,
        at: &Endpoint,
        repo: &str,
        number: u64,
        description: &str,
    ) -> Result<(), ForgeError> {
        api(at)
            .write::<serde_json::Value>(
                Method::Patch,
                &format!("/repos/{}/pulls/{number}", encode_path(repo)),
                json!({ "body": description }),
                &format!("pull request #{number}"),
            )
            .map(drop)
    }

    fn merge(
        &self,
        at: &Endpoint,
        repo: &str,
        number: u64,
        options: &MergeOptions,
    ) -> Result<MergeReport, ForgeError> {
        let api = api(at);
        let base = format!("/repos/{}", encode_path(repo));
        let what = format!("pull request #{number}");
        // The source branch, for the deletion: the merge answer lacks it.
        let pull: Pull = api.get(&format!("{base}/pulls/{number}"), &what)?;
        let method = match options.method {
            MergeMethod::Merge => "merge",
            MergeMethod::Squash => "squash",
            MergeMethod::Rebase => "rebase",
        };
        let mut body = json!({ "merge_method": method });
        if let Some(sha) = &options.expected_head {
            body["sha"] = json!(sha);
        }
        permission(
            api.write::<serde_json::Value>(
                Method::Put,
                &format!("{base}/pulls/{number}/merge"),
                body,
                &what,
            ),
            &format!("merge {what}"),
        )?;
        let mut report = MergeReport::default();
        // A branch of a fork is not ours to delete.
        let same_repo = pull
            .head
            .repo
            .as_ref()
            .is_some_and(|r| r.full_name.eq_ignore_ascii_case(repo));
        if options.delete_source_branch && same_repo {
            let branch = pull.head.name;
            if let Err(e) = api.delete(
                &format!("{base}/git/refs/heads/{}", encode_path(&branch)),
                &format!("branch {branch}"),
            ) {
                report.warning = Some(format!("branch {branch} not deleted: {e}"));
            }
        }
        Ok(report)
    }

    fn enable_auto_merge(
        &self,
        at: &Endpoint,
        repo: &str,
        number: u64,
        options: &MergeOptions,
    ) -> Result<AutoMergeReport, ForgeError> {
        let api = api(at);
        let base = format!("/repos/{}", encode_path(repo));
        let what = format!("pull request #{number}");
        let pull: Pull = api.get(&format!("{base}/pulls/{number}"), &what)?;
        let method = match options.method {
            MergeMethod::Merge => "MERGE",
            MergeMethod::Squash => "SQUASH",
            MergeMethod::Rebase => "REBASE",
        };
        mutation(
            at,
            ENABLE_AUTO_MERGE,
            &json!({ "id": pull.node_id, "method": method, "head": options.expected_head }),
            &what,
        )?;
        // GitHub's auto-merge has no per-pull-request branch deletion: the
        // repository setting decides.
        let same_repo = pull
            .head
            .repo
            .as_ref()
            .is_some_and(|r| r.full_name.eq_ignore_ascii_case(repo));
        let warning = if options.delete_source_branch && same_repo {
            let deletes = optional(api.get::<RepoSettings>(&base, &format!("repository {repo}")))?
                .and_then(|r| r.delete_branch_on_merge);
            (deletes != Some(true)).then(|| {
                format!(
                    "branch {} stays: GitHub deletes it after an auto-merge only when the \
                     repository's \"Automatically delete head branches\" setting is on",
                    pull.head.name
                )
            })
        } else {
            None
        };
        Ok(AutoMergeReport {
            merged_now: false,
            warning,
        })
    }

    fn disable_auto_merge(&self, at: &Endpoint, repo: &str, number: u64) -> Result<(), ForgeError> {
        let what = format!("pull request #{number}");
        let pull: Pull = api(at).get(
            &format!("/repos/{}/pulls/{number}", encode_path(repo)),
            &what,
        )?;
        mutation(
            at,
            DISABLE_AUTO_MERGE,
            &json!({ "id": pull.node_id }),
            &what,
        )
    }

    fn assignable_users(&self, at: &Endpoint, repo: &str) -> Result<Vec<String>, ForgeError> {
        assignable(&api(at), &format!("/repos/{}", encode_path(repo)))
    }

    fn set_assignees(
        &self,
        at: &Endpoint,
        repo: &str,
        number: u64,
        assignees: &[String],
    ) -> Result<Vec<String>, ForgeError> {
        // A pull request is an issue: its assignees are set there.
        let kept: Assigned = scoped(
            api(at).write(
                Method::Patch,
                &format!("/repos/{}/issues/{number}", encode_path(repo)),
                json!({ "assignees": assignees }),
                &format!("pull request #{number}"),
            ),
            "assign the pull request",
            ASSIGN_SCOPE,
        )?;
        Ok(kept.assignees.into_iter().map(|u| u.login).collect())
    }
}

impl CiApi for GitHub {
    fn branch_ci(
        &self,
        at: &Endpoint,
        repo: &str,
        branch: &str,
    ) -> Result<Option<CiRun>, ForgeError> {
        let api = api(at);
        let base = format!("/repos/{}", encode_path(repo));
        let head = match api.get::<Branch>(
            &format!("{base}/branches/{}", encode(branch)),
            &format!("branch {branch}"),
        ) {
            Ok(b) => b.commit.sha,
            // Not pushed yet.
            Err(ForgeError::NotFound { .. }) => return Ok(None),
            Err(e) => return Err(e),
        };
        let jobs = commit_ci(&api, &base, &head)?;
        let Some(state) = overall_ci_state(&jobs) else {
            return Ok(None);
        };
        Ok(Some(CiRun {
            id: None,
            state,
            url: Some(format!("https://{}/{repo}/commit/{head}", at.host)),
            sha: head,
            jobs,
        }))
    }

    fn job_log(&self, at: &Endpoint, repo: &str, job: u64) -> Result<String, ForgeError> {
        // Answered by a redirect to the log file, which the transport
        // follows (without the token).
        scoped(
            api(at).get_text(
                &format!("/repos/{}/actions/jobs/{job}/logs", encode_path(repo)),
                &format!("log of job {job}"),
            ),
            "read the CI log",
            LOG_SCOPE,
        )
    }

    fn rerun_failed(&self, at: &Endpoint, repo: &str, run: &CiRun) -> Result<usize, ForgeError> {
        let api = api(at);
        let base = format!("/repos/{}", encode_path(repo));
        let jobs: Vec<u64> = run.failed_jobs().filter_map(|j| j.id).collect();
        if jobs.is_empty() {
            return Err(ForgeError::Unsupported(
                "none of the failed checks is a GitHub Actions job: rerun them on the CI that \
                 posted them"
                    .into(),
            ));
        }
        // A commit has one workflow run per workflow: rerun each one with a
        // failed job, once.
        let mut runs: Vec<u64> = Vec::new();
        for job in jobs {
            let found: ActionsJob = scoped(
                api.get(&format!("{base}/actions/jobs/{job}"), &format!("job {job}")),
                "read the CI",
                LOG_SCOPE,
            )?;
            if !runs.contains(&found.run_id) {
                runs.push(found.run_id);
            }
        }
        for id in &runs {
            scoped(
                api.write_unit(
                    Method::Post,
                    &format!("{base}/actions/runs/{id}/rerun-failed-jobs"),
                    json!({}),
                    &format!("workflow run {id}"),
                ),
                "rerun the CI",
                RERUN_SCOPE,
            )?;
        }
        Ok(runs.len())
    }
}

impl IssueApi for GitHub {
    fn open_issues(&self, at: &Endpoint, repo: &str) -> Result<Vec<Issue>, ForgeError> {
        let items: Vec<IssueItem> = issues_disabled(
            api(at).get_pages(
                &format!(
                    "/repos/{}/issues?state=open&sort=created&direction=asc&per_page=100",
                    encode_path(repo)
                ),
                &format!("repository {repo}"),
            ),
            repo,
        )?;
        Ok(items
            .into_iter()
            .filter(|i| i.pull_request.is_none())
            .map(Issue::from)
            .collect())
    }

    fn issue_choices(&self, at: &Endpoint, repo: &str) -> Result<IssueChoices, ForgeError> {
        let api = api(at);
        let base = format!("/repos/{}", encode_path(repo));
        let features: RepoFeatures = api.get(&base, &format!("repository {repo}"))?;
        if !features.has_issues {
            return Err(ForgeError::Unsupported(format!(
                "issues are disabled on {repo}"
            )));
        }
        let labels: Vec<Label> =
            optional(api.get_pages(&format!("{base}/labels?per_page=100"), "labels"))?
                .unwrap_or_default();
        let mut choices = IssueChoices {
            labels: labels.into_iter().map(|l| l.name).collect(),
            assignees: assignable(&api, &base)?,
        };
        choices.labels.sort_by_key(|l| l.to_lowercase());
        Ok(choices)
    }

    fn create_issue(
        &self,
        at: &Endpoint,
        repo: &str,
        draft: &IssueDraft,
    ) -> Result<IssueRef, ForgeError> {
        let mut body = json!({ "title": draft.title, "body": draft.description });
        if !draft.labels.is_empty() {
            body["labels"] = json!(draft.labels);
        }
        if !draft.assignees.is_empty() {
            body["assignees"] = json!(draft.assignees);
        }
        let created: Created = scoped(
            issues_disabled(
                api(at).write(
                    Method::Post,
                    &format!("/repos/{}/issues", encode_path(repo)),
                    body,
                    &format!("repository {repo}"),
                ),
                repo,
            ),
            "create an issue",
            ISSUE_SCOPE,
        )?;
        Ok(IssueRef {
            number: created.number,
            url: created.html_url,
        })
    }

    fn close_issue(
        &self,
        at: &Endpoint,
        repo: &str,
        number: u64,
        reason: CloseReason,
        comment: Option<&str>,
    ) -> Result<(), ForgeError> {
        let api = api(at);
        let path = format!("/repos/{}/issues/{number}", encode_path(repo));
        let what = format!("issue #{number}");
        if let Some(comment) = comment.filter(|c| !c.trim().is_empty()) {
            scoped(
                api.write_unit(
                    Method::Post,
                    &format!("{path}/comments"),
                    json!({ "body": comment }),
                    &what,
                ),
                "comment on the issue",
                ISSUE_SCOPE,
            )?;
        }
        let reason = match reason {
            CloseReason::Completed => "completed",
            CloseReason::NotPlanned => "not_planned",
        };
        scoped(
            api.write_unit(
                Method::Patch,
                &path,
                json!({ "state": "closed", "state_reason": reason }),
                &what,
            ),
            "close the issue",
            ISSUE_SCOPE,
        )
    }

    fn reopen_issue(&self, at: &Endpoint, repo: &str, number: u64) -> Result<(), ForgeError> {
        scoped(
            api(at).write_unit(
                Method::Patch,
                &format!("/repos/{}/issues/{number}", encode_path(repo)),
                json!({ "state": "open", "state_reason": "reopened" }),
                &format!("issue #{number}"),
            ),
            "reopen the issue",
            ISSUE_SCOPE,
        )
    }
}

impl ReleaseApi for GitHub {
    /// GitHub would make a missing tag itself, on the default branch: the
    /// release flow pushes the tag first.
    fn create_release(
        &self,
        at: &Endpoint,
        repo: &str,
        draft: &ReleaseDraft,
    ) -> Result<ReleaseRef, ForgeError> {
        let body = json!({
            "tag_name": draft.tag,
            "name": draft.name,
            "body": draft.notes,
            "draft": draft.draft,
            "prerelease": draft.prerelease,
        });
        let created: CreatedRelease = scoped(
            api(at).write(
                Method::Post,
                &format!("/repos/{}/releases", encode_path(repo)),
                body,
                &format!("repository {repo}"),
            ),
            "create a release",
            RELEASE_SCOPE,
        )
        .map_err(|e| already_released(e, 422, repo, &draft.tag))?;
        Ok(ReleaseRef {
            id: created.id.to_string(),
            url: created.html_url,
            draft: created.draft,
        })
    }

    fn delete_release(
        &self,
        at: &Endpoint,
        repo: &str,
        release: &ReleaseRef,
    ) -> Result<(), ForgeError> {
        scoped(
            api(at).delete(
                &format!(
                    "/repos/{}/releases/{}",
                    encode_path(repo),
                    encode(&release.id)
                ),
                &format!("release {} of {repo}", release.id),
            ),
            "delete a release",
            RELEASE_SCOPE,
        )
    }
}

impl DirectoryApi for GitHub {
    fn namespaces(&self, at: &Endpoint, user: &str) -> Result<Vec<Namespace>, ForgeError> {
        let orgs: Vec<User> = api(at).get_pages("/user/orgs?per_page=100", "organizations")?;
        let mut out = vec![Namespace {
            path: user.to_owned(),
            kind: NamespaceKind::User,
        }];
        out.extend(orgs.into_iter().map(|o| Namespace {
            path: o.login,
            kind: NamespaceKind::Organization,
        }));
        Ok(out)
    }

    fn repositories(
        &self,
        at: &Endpoint,
        namespace: &Namespace,
    ) -> Result<Vec<RemoteRepo>, ForgeError> {
        let path = match namespace.kind {
            NamespaceKind::User => "/user/repos?affiliation=owner&per_page=100".to_owned(),
            NamespaceKind::Organization | NamespaceKind::Group => {
                format!("/orgs/{}/repos?per_page=100", encode(&namespace.path))
            }
        };
        let repos: Vec<Repo> = api(at).get_pages(&path, &namespace.path)?;
        Ok(repos.into_iter().map(RemoteRepo::from).collect())
    }

    fn create_repository(
        &self,
        at: &Endpoint,
        namespace: &Namespace,
        repo: &NewRemoteRepo,
    ) -> Result<RemoteRepo, ForgeError> {
        let path = match namespace.kind {
            NamespaceKind::User => "/user/repos".to_owned(),
            NamespaceKind::Organization | NamespaceKind::Group => {
                format!("/orgs/{}/repos", encode(&namespace.path))
            }
        };
        let mut body = json!({
            "name": repo.name,
            "private": repo.private,
            "auto_init": false,
        });
        if let Some(description) = repo.description.as_deref().filter(|d| !d.is_empty()) {
            body["description"] = json!(description);
        }
        let created: Repo = scoped(
            api(at).write(Method::Post, &path, body, &namespace.path),
            "create a repository",
            CREATE_SCOPE,
        )?;
        Ok(created.into())
    }
}
