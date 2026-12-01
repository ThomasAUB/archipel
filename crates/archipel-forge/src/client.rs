//! [`ForgeClient`]: serves the forge ports of `archipel-model` by
//! dispatching to the registered provider of each account's kind, with the
//! token of the account's host from the [`CredentialStore`].

use std::sync::Arc;

use archipel_model::ForgeError;
use archipel_model::forge::{
    AutoMergeReport, CiJob, CiJobLog, CiRun, CloseReason, ForgeAccount, ForgeKind, ForgeRepo,
    ForgeToken, Issue, IssueChoices, IssueDraft, IssueRef, MergeOptions, MergeReport, Namespace,
    NewRemoteRepo, PullRequestDraft, PullRequestRef, PullRequestStatus, ReleaseDraft, ReleaseRef,
    RemoteRepo, normalize_host,
};
use archipel_model::ports::{
    CiReader, CiWriter, CredentialStore, ForgeDirectory, ForgeSignIn, IssueReader, IssueWriter,
    PullRequestReader, PullRequestWriter, ReleaseWriter,
};

use crate::github::GitHub;
use crate::gitlab::GitLab;
use crate::http::HttpTransport;
use crate::provider::{Endpoint, Provider};

/// Forge client over a set of providers.
pub struct ForgeClient {
    http: Arc<dyn HttpTransport>,
    credentials: Arc<dyn CredentialStore>,
    providers: Vec<Arc<dyn Provider>>,
}

impl ForgeClient {
    /// A client without providers.
    #[must_use]
    pub fn new(http: Arc<dyn HttpTransport>, credentials: Arc<dyn CredentialStore>) -> Self {
        Self {
            http,
            credentials,
            providers: Vec::new(),
        }
    }

    /// A client with the GitHub and GitLab providers.
    #[must_use]
    pub fn with_builtins(
        http: Arc<dyn HttpTransport>,
        credentials: Arc<dyn CredentialStore>,
    ) -> Self {
        let mut client = Self::new(http, credentials);
        client.register(Arc::new(GitHub));
        client.register(Arc::new(GitLab));
        client
    }

    /// Adds a provider, or replaces the one of the same kind.
    pub fn register(&mut self, provider: Arc<dyn Provider>) {
        let kind = provider.kind();
        match self.providers.iter().position(|p| p.kind() == kind) {
            Some(i) => self.providers[i] = provider,
            None => self.providers.push(provider),
        }
    }

    fn provider(&self, kind: &ForgeKind) -> Result<&Arc<dyn Provider>, ForgeError> {
        self.providers
            .iter()
            .find(|p| p.kind() == *kind)
            .ok_or_else(|| ForgeError::UnknownForge(kind.to_string()))
    }

    fn token(&self, host: &str) -> Result<ForgeToken, ForgeError> {
        self.credentials
            .token(host)?
            .filter(|t| !t.is_empty())
            .ok_or_else(|| ForgeError::NotSignedIn { host: host.into() })
    }

    /// Runs `f` with the provider and endpoint of an account.
    fn with<T>(
        &self,
        account: &ForgeAccount,
        f: impl FnOnce(&dyn Provider, &Endpoint) -> Result<T, ForgeError>,
    ) -> Result<T, ForgeError> {
        let provider = self.provider(&account.kind)?;
        let token = self.token(&account.host)?;
        let at = Endpoint {
            http: self.http.as_ref(),
            host: &account.host,
            api_url: account.api_url.trim_end_matches('/'),
            token: &token,
        };
        f(provider.as_ref(), &at)
    }
}

impl PullRequestReader for ForgeClient {
    fn pull_request_for_branch(
        &self,
        repo: &ForgeRepo,
        branch: &str,
    ) -> Result<Option<PullRequestStatus>, ForgeError> {
        self.with(&repo.account, |p, at| p.for_branch(at, &repo.path, branch))
    }

    fn open_pull_requests(&self, repo: &ForgeRepo) -> Result<Vec<PullRequestStatus>, ForgeError> {
        self.with(&repo.account, |p, at| p.list_open(at, &repo.path))
    }

    fn assignable_users(&self, repo: &ForgeRepo) -> Result<Vec<String>, ForgeError> {
        self.with(&repo.account, |p, at| p.assignable_users(at, &repo.path))
    }
}

impl CiReader for ForgeClient {
    fn ci_for_branch(&self, repo: &ForgeRepo, branch: &str) -> Result<Option<CiRun>, ForgeError> {
        self.with(&repo.account, |p, at| p.branch_ci(at, &repo.path, branch))
    }

    fn ci_job_log(&self, repo: &ForgeRepo, job: &CiJob) -> Result<CiJobLog, ForgeError> {
        let Some(id) = job.id else {
            return Err(ForgeError::Unsupported(format!(
                "{}: its log is on the CI that posted it",
                job.name
            )));
        };
        self.with(&repo.account, |p, at| {
            let raw = p.job_log(at, &repo.path, id)?;
            let mut log = p.log_excerpt(crate::ci_log::tail(&raw, crate::ci_log::TAIL_BYTES));
            log.url.clone_from(&job.url);
            Ok(log)
        })
    }
}

impl CiWriter for ForgeClient {
    fn rerun_failed_ci(&self, repo: &ForgeRepo, run: &CiRun) -> Result<usize, ForgeError> {
        self.with(&repo.account, |p, at| p.rerun_failed(at, &repo.path, run))
    }
}

impl PullRequestWriter for ForgeClient {
    fn create_pull_request(
        &self,
        repo: &ForgeRepo,
        draft: &PullRequestDraft,
    ) -> Result<PullRequestRef, ForgeError> {
        self.with(&repo.account, |p, at| p.create(at, &repo.path, draft))
    }

    fn set_pull_request_description(
        &self,
        repo: &ForgeRepo,
        number: u64,
        description: &str,
    ) -> Result<(), ForgeError> {
        self.with(&repo.account, |p, at| {
            p.set_description(at, &repo.path, number, description)
        })
    }

    fn merge_pull_request(
        &self,
        repo: &ForgeRepo,
        number: u64,
        options: &MergeOptions,
    ) -> Result<MergeReport, ForgeError> {
        self.with(&repo.account, |p, at| {
            p.merge(at, &repo.path, number, options)
        })
    }

    fn enable_auto_merge(
        &self,
        repo: &ForgeRepo,
        number: u64,
        options: &MergeOptions,
    ) -> Result<AutoMergeReport, ForgeError> {
        self.with(&repo.account, |p, at| {
            p.enable_auto_merge(at, &repo.path, number, options)
        })
    }

    fn disable_auto_merge(&self, repo: &ForgeRepo, number: u64) -> Result<(), ForgeError> {
        self.with(&repo.account, |p, at| {
            p.disable_auto_merge(at, &repo.path, number)
        })
    }

    fn set_pull_request_assignees(
        &self,
        repo: &ForgeRepo,
        number: u64,
        assignees: &[String],
    ) -> Result<Vec<String>, ForgeError> {
        self.with(&repo.account, |p, at| {
            p.set_assignees(at, &repo.path, number, assignees)
        })
    }
}

impl IssueReader for ForgeClient {
    fn open_issues(&self, repo: &ForgeRepo) -> Result<Vec<Issue>, ForgeError> {
        self.with(&repo.account, |p, at| p.open_issues(at, &repo.path))
    }

    fn issue_choices(&self, repo: &ForgeRepo) -> Result<IssueChoices, ForgeError> {
        self.with(&repo.account, |p, at| p.issue_choices(at, &repo.path))
    }
}

impl ReleaseWriter for ForgeClient {
    fn create_release(
        &self,
        repo: &ForgeRepo,
        draft: &ReleaseDraft,
    ) -> Result<ReleaseRef, ForgeError> {
        self.with(&repo.account, |p, at| {
            p.create_release(at, &repo.path, draft)
        })
    }

    fn delete_release(&self, repo: &ForgeRepo, release: &ReleaseRef) -> Result<(), ForgeError> {
        self.with(&repo.account, |p, at| {
            p.delete_release(at, &repo.path, release)
        })
    }
}

impl IssueWriter for ForgeClient {
    fn create_issue(&self, repo: &ForgeRepo, draft: &IssueDraft) -> Result<IssueRef, ForgeError> {
        self.with(&repo.account, |p, at| p.create_issue(at, &repo.path, draft))
    }

    fn close_issue(
        &self,
        repo: &ForgeRepo,
        number: u64,
        reason: CloseReason,
        comment: Option<&str>,
    ) -> Result<(), ForgeError> {
        self.with(&repo.account, |p, at| {
            p.close_issue(at, &repo.path, number, reason, comment)
        })
    }

    fn reopen_issue(&self, repo: &ForgeRepo, number: u64) -> Result<(), ForgeError> {
        self.with(&repo.account, |p, at| {
            p.reopen_issue(at, &repo.path, number)
        })
    }
}

impl ForgeDirectory for ForgeClient {
    fn namespaces(&self, account: &ForgeAccount) -> Result<Vec<Namespace>, ForgeError> {
        self.with(account, |p, at| p.namespaces(at, &account.user))
    }

    fn repositories(
        &self,
        account: &ForgeAccount,
        namespace: &Namespace,
    ) -> Result<Vec<RemoteRepo>, ForgeError> {
        self.with(account, |p, at| p.repositories(at, namespace))
    }

    fn create_repository(
        &self,
        account: &ForgeAccount,
        namespace: &Namespace,
        repo: &NewRemoteRepo,
    ) -> Result<RemoteRepo, ForgeError> {
        self.with(account, |p, at| p.create_repository(at, namespace, repo))
    }
}

impl ForgeSignIn for ForgeClient {
    fn kinds(&self) -> Vec<ForgeKind> {
        self.providers.iter().map(|p| p.kind()).collect()
    }

    fn verify(
        &self,
        host: &str,
        kind: Option<&ForgeKind>,
        token: &ForgeToken,
    ) -> Result<ForgeAccount, ForgeError> {
        let host = normalize_host(host);
        if host.is_empty() {
            return Err(ForgeError::UnknownForge("an empty host".into()));
        }
        // An explicit kind, else providers recognizing the host name first,
        // then every other one (self-hosted forge on a neutral host name).
        let mut candidates: Vec<&Arc<dyn Provider>> = match kind {
            Some(k) => vec![self.provider(k)?],
            None => self
                .providers
                .iter()
                .filter(|p| p.recognizes(&host))
                .collect(),
        };
        if kind.is_none() {
            candidates.extend(self.providers.iter().filter(|p| !p.recognizes(&host)));
        }
        let mut last = ForgeError::UnknownForge(host.clone());
        for provider in candidates {
            let api_url = provider.api_url(&host);
            let at = Endpoint {
                http: self.http.as_ref(),
                host: &host,
                api_url: &api_url,
                token,
            };
            match provider.current_user(&at) {
                Ok(user) => {
                    return Ok(ForgeAccount {
                        host: host.clone(),
                        kind: provider.kind(),
                        api_url,
                        user,
                    });
                }
                // The forge answered and refused the token, or is down:
                // asking another API at the same host will not help.
                Err(e @ (ForgeError::Unauthorized { .. } | ForgeError::Network { .. })) => {
                    return Err(e);
                }
                Err(e) => last = e,
            }
        }
        Err(match last {
            ForgeError::NotFound { .. } | ForgeError::Decode { .. } => {
                ForgeError::UnknownForge(host)
            }
            other => other,
        })
    }
}
