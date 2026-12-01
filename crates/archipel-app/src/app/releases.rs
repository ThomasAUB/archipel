//! New release… (issue #142): for each repo, what a release would be (the
//! latest release, the unreleased commits, the suggested version, the bump
//! rules), its preview (tag, notes, file edits), then the release itself:
//! the bump commit, annotated tag and push of every repo as one undoable
//! batch, then the forge release of each repo that was pushed.
//!
//! The project's bump rules are used when it has some; otherwise each repo
//! learns them from its last bump commit (the release template), and the
//! rules learned are saved to the project once a release used them.

use std::collections::HashMap;

use archipel_model::diff::FileDiff;
use archipel_model::forge::{ForgeKind, ForgeRepo, ReleaseRef};
use archipel_model::ports::DiffReader;
use archipel_model::project::ProjectSettings;
use archipel_model::release::BumpRule;
use archipel_model::{CancelToken, Oid, RepoId, RepoPath, Timestamp};
use archipel_ops::batch::BatchTarget;
use archipel_ops::{GitPorts, OpClass, OpError, OpHandle, OpSpec, PushState, Released};

use super::forge_flow::{forge_repo, upstream_remote};
use super::{App, AppError, AppEvent, lock};
use crate::message::conventional_types;
use crate::release::bump::{
    BumpContext, BumpEdits, bump_edits, find_template, learn_bump_rules, message_template,
};
use crate::release::{
    LinkStyle, NextVersion, NotesOptions, RepoLinks, Version, forge_release_draft, iso_date,
    latest_release, next_version, notes_frame, release_notes, split_tag, tag_format,
};

/// Most unreleased commits read per repo (the notes list them all).
const MAX_COMMITS: usize = 1000;

/// Most commits searched for the release template, below the latest
/// release.
const MAX_TEMPLATE_COMMITS: usize = 20;

/// What releasing one repo would be.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseCandidate {
    /// Repository.
    pub repo: RepoId,
    /// Display name.
    pub name: String,
    /// Path.
    pub path: RepoPath,
    /// The branch released (`None`: detached or unborn, see `blocked`).
    pub branch: Option<String>,
    /// Whether the branch has an upstream to push to.
    pub has_upstream: bool,
    /// Tag format (`v{version}`).
    pub tag_format: String,
    /// The latest release: its tag and version.
    pub latest: Option<(String, Version)>,
    /// Messages of the unreleased commits, newest first.
    pub commits: Vec<String>,
    /// More unreleased commits than `commits` holds.
    pub truncated: bool,
    /// The version suggested from the commits.
    pub suggested: NextVersion,
    /// The bump rules applied.
    pub rules: Vec<BumpRule>,
    /// Set when `rules` were learned now from this commit (short id and
    /// summary), the project having none.
    pub learned_from: Option<String>,
    /// The bump commit message pattern (`Bump version to {version}`).
    pub commit_message: String,
    /// The forge repository, or why there is none (no forge release then).
    pub forge: Result<ForgeRepo, String>,
    /// Why the repo cannot be released, if it cannot.
    pub blocked: Option<String>,
}

impl ReleaseCandidate {
    /// Whether there is anything to release: unreleased commits, or no
    /// release yet.
    #[must_use]
    pub fn has_changes(&self) -> bool {
        !self.commits.is_empty()
    }
}

/// What releasing a repo at a version will write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleasePreview {
    /// The tag.
    pub tag: String,
    /// The release notes (Markdown): the tag message and forge release.
    pub notes: String,
    /// The version bump.
    pub bump: BumpEdits,
    /// The bump commit message.
    pub commit_message: String,
}

/// One repo to release, as the dialog leaves it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleasePlan {
    /// Repository.
    pub repo: RepoId,
    /// Version released.
    pub version: Version,
    /// Tag, notes and bump, possibly edited.
    pub preview: ReleasePreview,
    /// Push the branch and tag.
    pub push: bool,
    /// Create the forge release here, once pushed.
    pub forge: Option<ForgeRepo>,
}

/// How releasing one repo went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseOutcome {
    /// Repository.
    pub repo: RepoId,
    /// Display name.
    pub name: String,
    /// The tag asked for.
    pub tag: String,
    /// The local release (commit, tag, push), or why it failed.
    pub result: Result<Released, String>,
    /// The forge release, when one was asked for and the push went through.
    pub forge: Option<Result<ReleaseRef, String>>,
}

/// What a repo learned from its release template.
struct Learned {
    rules: Vec<BumpRule>,
    message: Option<String>,
    from: String,
}

/// The forge's web page of a repo and its link style, for the notes.
fn repo_links(forge: &ForgeRepo) -> (String, LinkStyle) {
    let style = if forge.account.kind == ForgeKind::gitlab() {
        LinkStyle::GitLab
    } else {
        LinkStyle::GitHub
    };
    (
        format!("https://{}/{}", forge.account.host, forge.path),
        style,
    )
}

/// The release before `latest` among `tags` in `format`.
fn previous_release<'a>(tags: &'a [String], format: &str, latest: &Version) -> Option<&'a str> {
    let below: Vec<&String> = tags
        .iter()
        .filter(|t| split_tag(t).is_some_and(|(_, v)| v < *latest))
        .collect();
    let tag = latest_release(&below, format).map(|(t, _)| t.to_owned())?;
    tags.iter().map(String::as_str).find(|t| *t == tag)
}

/// Learns the bump rules from the bump commit of the `latest` release:
/// among the commits between the release before it and its tag, the one
/// writing the version the most.
fn learn(
    git: &GitPorts,
    diffs: &dyn DiffReader,
    path: &RepoPath,
    tags: &[(String, Oid)],
    format: &str,
    latest: &(String, Version),
    cancel: &CancelToken,
) -> Result<Option<Learned>, OpError> {
    let names: Vec<String> = tags.iter().map(|(n, _)| n.clone()).collect();
    let oid_of = |name: &str| tags.iter().find(|(n, _)| n == name).map(|(_, o)| *o);
    let Some(latest_oid) = oid_of(&latest.0) else {
        return Ok(None);
    };
    let Some(previous) = previous_release(&names, format, &latest.1) else {
        return Ok(None);
    };
    let Some((_, old)) = split_tag(previous) else {
        return Ok(None);
    };
    let commits = git.history.commits_between(
        path,
        oid_of(previous),
        latest_oid,
        MAX_TEMPLATE_COMMITS,
        cancel,
    )?;
    let mut candidates: Vec<(usize, Vec<FileDiff>)> = Vec::new();
    for (i, commit) in commits.iter().enumerate() {
        candidates.push((i, diffs.commit_diff(path, commit.meta.oid)?));
    }
    let found = find_template(
        candidates.iter().map(|(i, d)| (*i, d.as_slice())),
        &old,
        &latest.1,
    );
    Ok(found.map(|i| {
        let commit = &commits[i];
        let rules = learn_bump_rules(&candidates[i].1, &old, &latest.1).rules;
        Learned {
            rules,
            message: Some(message_template(&commit.message, &latest.1)),
            from: format!("{} {}", commit.meta.oid.short(7), commit.meta.summary),
        }
    }))
}

/// Reads what releasing the repo at `path` would be (blocking).
#[allow(clippy::too_many_arguments)]
fn read_candidate(
    git: &GitPorts,
    diffs: &dyn DiffReader,
    settings: &ProjectSettings,
    repo: RepoId,
    name: String,
    path: &RepoPath,
    forge: Result<ForgeRepo, String>,
    cancel: &CancelToken,
) -> Result<ReleaseCandidate, OpError> {
    let summary = git.status.summary(path)?;
    let tags: Vec<(String, Oid)> = git
        .refs
        .tags(path)?
        .into_iter()
        .map(|t| (t.name, t.target))
        .collect();
    let names: Vec<String> = tags.iter().map(|(n, _)| n.clone()).collect();
    let format = tag_format(settings, &names);
    let latest = latest_release(&names, &format).map(|(t, v)| (t.to_owned(), v));
    let latest_oid = latest
        .as_ref()
        .and_then(|(t, _)| tags.iter().find(|(n, _)| n == t).map(|(_, o)| *o));
    let branch = summary.head.branch().map(str::to_owned);
    let blocked = match (&summary.head, summary.head_oid) {
        (archipel_model::HeadState::Detached(_), _) => {
            Some("HEAD is detached: check out the branch to release".to_owned())
        }
        (_, None) => Some("no commit yet".to_owned()),
        _ if summary.in_progress.is_some() => Some("an operation is in progress".to_owned()),
        _ => None,
    };
    let mut commits = match summary.head_oid {
        Some(head) => git
            .history
            .commits_between(path, latest_oid, head, MAX_COMMITS + 1, cancel)?
            .into_iter()
            .map(|c| c.message)
            .collect(),
        None => Vec::new(),
    };
    let truncated = commits.len() > MAX_COMMITS;
    commits.truncate(MAX_COMMITS);
    let suggested = next_version(
        latest.as_ref().map(|(_, v)| v),
        &commits,
        &conventional_types(settings),
    );
    let (rules, learned_from, learned_message) = if settings.release_bump.is_empty() {
        match &latest {
            Some(latest) => match learn(git, diffs, path, &tags, &format, latest, cancel)? {
                Some(l) => (l.rules, Some(l.from), l.message),
                None => (Vec::new(), None, None),
            },
            None => (Vec::new(), None, None),
        }
    } else {
        (settings.release_bump.clone(), None, None)
    };
    let commit_message = settings
        .release_commit_message
        .clone()
        .or(learned_message)
        .unwrap_or_else(|| crate::release::DEFAULT_COMMIT_MESSAGE.to_owned());
    Ok(ReleaseCandidate {
        repo,
        name,
        path: path.clone(),
        branch,
        has_upstream: summary.upstream.is_some(),
        tag_format: format,
        latest,
        commits,
        truncated,
        suggested,
        rules,
        learned_from,
        commit_message,
        forge,
        blocked,
    })
}

impl App {
    /// The project settings of the open project (defaults without one).
    #[must_use]
    pub fn project_settings(&self) -> ProjectSettings {
        lock(&self.session)
            .as_ref()
            .map(|s| s.def.settings.clone())
            .unwrap_or_default()
    }

    /// What releasing each repo of `ids` (all when empty) would be, read
    /// in parallel; in project order.
    pub async fn release_candidates(
        &self,
        ids: &[RepoId],
    ) -> Result<Vec<ReleaseCandidate>, AppError> {
        let rows = self.target_rows(ids);
        if rows.is_empty() {
            return Err(AppError::InvalidInput("no repository to release".into()));
        }
        let settings = self.project_settings();
        let mut jobs = Vec::new();
        for row in rows {
            let git = self.services.git.clone();
            let forge = self.services.forge.clone();
            let diffs = self.services.diffs.clone();
            let links = self.ext.forges.clone();
            let settings = settings.clone();
            let preferred = upstream_remote(&row);
            let (repo, name, path) = (row.id, row.name.clone(), row.path.clone());
            let spec = OpSpec::new(
                Some(repo),
                OpClass::Read,
                format!("Read the release of {name}"),
            );
            let handle = self.scheduler.submit(spec, move |ctx| {
                let forge = forge_repo(&git, &forge, &links, &path, preferred.as_deref())
                    .map_err(|e| e.to_string());
                read_candidate(
                    &git,
                    diffs.as_ref(),
                    &settings,
                    repo,
                    name,
                    &path,
                    forge,
                    ctx.cancel(),
                )
            });
            jobs.push(handle);
        }
        let mut out = Vec::new();
        for handle in jobs {
            out.push(handle.wait().await?);
        }
        Ok(out)
    }

    /// The tag, notes and bump of releasing `candidate` at `version`.
    pub async fn release_preview(
        &self,
        candidate: &ReleaseCandidate,
        version: &Version,
    ) -> Result<ReleasePreview, AppError> {
        let settings = self.project_settings();
        let c = candidate.clone();
        let version = version.clone();
        let date = iso_date(Timestamp::now());
        Ok(self
            .submit_repo_job(
                &candidate.path,
                OpClass::Read,
                format!("Prepare the release of {}", candidate.name),
                move |a, p, _| {
                    let tag = crate::release::tag_name(&version, &c.tag_format);
                    let links = c.forge.as_ref().ok().map(repo_links);
                    let (header, footer) = notes_frame(&settings);
                    let notes = release_notes(
                        &c.commits,
                        &NotesOptions {
                            conventional: c.suggested.conventional,
                            links: links
                                .as_ref()
                                .map(|(url, style)| RepoLinks { url, style: *style }),
                            previous_tag: c.latest.as_ref().map(|(t, _)| t.as_str()),
                            tag: &tag,
                            header,
                            footer,
                        },
                    );
                    let bump = match &c.latest {
                        Some((_, old)) => bump_edits(
                            &c.rules,
                            &BumpContext {
                                old,
                                new: &version,
                                date: &date,
                                notes: &notes,
                            },
                            |file| a.read_file(p, file).ok(),
                        ),
                        None => BumpEdits::default(),
                    };
                    let commit_message = c
                        .commit_message
                        .replace(crate::release::VERSION_PLACEHOLDER, &version.to_string());
                    Ok(ReleasePreview {
                        tag,
                        notes,
                        bump,
                        commit_message,
                    })
                },
            )
            .wait()
            .await?)
    }

    /// Releases every repo of `plans` as one batch (undoable while local),
    /// then creates the forge release of each repo pushed. `learned`: the
    /// bump rules (and commit message) learned from a template, saved to
    /// the project when it has none yet.
    pub async fn release(
        &self,
        plans: Vec<ReleasePlan>,
        learned: Option<(Vec<BumpRule>, String)>,
    ) -> Result<Vec<ReleaseOutcome>, AppError> {
        if plans.is_empty() {
            return Err(AppError::InvalidInput("no repository to release".into()));
        }
        let settings = self.project_settings();
        let mut targets = Vec::new();
        let mut requests = HashMap::new();
        let mut names = HashMap::new();
        for plan in &plans {
            let path = self
                .path_of(plan.repo)
                .ok_or_else(|| AppError::NotFound(plan.repo.to_string()))?;
            let target = BatchTarget::new(path.clone());
            names.insert(target.id, (plan.repo, path.name()));
            requests.insert(
                target.id,
                archipel_ops::ReleaseRequest {
                    edits: plan.preview.bump.edits.clone(),
                    commit_message: plan.preview.commit_message.clone(),
                    tag: plan.preview.tag.trim().to_owned(),
                    tag_message: plan.preview.notes.clone(),
                    push: plan.push,
                },
            );
            targets.push(target);
        }
        let report = self.batches.release_all(&targets, requests).await;

        let mut outcomes = Vec::new();
        let mut forge_jobs = Vec::new();
        for (plan, target) in plans.iter().zip(&targets) {
            let (repo, name) = names
                .get(&target.id)
                .cloned()
                .unwrap_or((plan.repo, String::new()));
            let result = match report.outcome(target.id) {
                Some(archipel_ops::Outcome::Done(r)) => Ok(r.clone()),
                Some(archipel_ops::Outcome::Failed(e)) => Err(e.to_string()),
                Some(archipel_ops::Outcome::Skipped(why)) => Err(why.clone()),
                None => Err("not released".to_owned()),
            };
            let pushed = matches!(&result, Ok(r) if matches!(r.push, PushState::Pushed(_)));
            if pushed && let Some(job) = self.start_forge_release(&settings, plan) {
                forge_jobs.push((outcomes.len(), job));
            }
            outcomes.push(ReleaseOutcome {
                repo,
                name,
                tag: plan.preview.tag.trim().to_owned(),
                result,
                forge: None,
            });
        }
        for (i, handle) in forge_jobs {
            outcomes[i].forge = Some(handle.wait().await.map_err(|e| e.to_string()));
        }

        if let Some(learned) = learned
            && outcomes.iter().any(|o| o.result.is_ok())
        {
            self.save_learned_rules(learned)?;
        }
        for o in &outcomes {
            self.refresh_repo(o.repo);
        }
        let done = outcomes.iter().filter(|o| o.result.is_ok()).count();
        let failed = outcomes.len() - done;
        self.emit(AppEvent::BatchFinished(
            "Release".to_owned(),
            done,
            failed,
            0,
        ));
        Ok(outcomes)
    }

    /// Creates the forge release of `plan` (once pushed), when it asks
    /// for one.
    fn start_forge_release(
        &self,
        settings: &ProjectSettings,
        plan: &ReleasePlan,
    ) -> Option<OpHandle<ReleaseRef>> {
        let forge_repo = plan.forge.clone()?;
        let draft = forge_release_draft(
            settings,
            &plan.version,
            plan.preview.tag.trim(),
            &plan.preview.notes,
        );
        let forge = self.services.forge.clone();
        let spec = OpSpec::new(
            Some(plan.repo),
            OpClass::Network,
            format!("Create the release {} on {}", draft.tag, forge_repo.path),
        );
        Some(self.scheduler.submit(spec, move |_| {
            Ok(forge.releases.create_release(&forge_repo, &draft)?)
        }))
    }

    /// Saves the bump `rules` and commit `message` learned from a release
    /// template, unless the project has rules by now.
    fn save_learned_rules(
        &self,
        (rules, message): (Vec<BumpRule>, String),
    ) -> Result<(), AppError> {
        self.edit_definition(|s| {
            if !s.def.settings.release_bump.is_empty() {
                return None;
            }
            s.def.settings.release_bump = rules;
            if s.def.settings.release_commit_message.is_none() {
                s.def.settings.release_commit_message = Some(message);
            }
            Some(())
        })?;
        Ok(())
    }
}
