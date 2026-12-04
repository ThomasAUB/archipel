//! New release… (issue #142): for each repo, what a release would be (the
//! latest release, the unreleased commits, the suggested version, the bump
//! rules), its preview (tag, notes, file edits), then the release itself:
//! the bump commit, annotated tag and push of every repo as one undoable
//! batch, then the forge release of each repo that was pushed.
//!
//! A release only uses saved bump rules, read again from the project file
//! (it may have been edited by hand since the project was opened): the
//! repo's own (`[[repo.release_bump]]`), else the project's
//! (`[[settings.release_bump]]`), keeping the rules naming a file of the
//! repo. A repo without rules is set up first ([`App::release_setup`]): the rules
//! learned from its past bump commits (the release template) and the lines
//! of its files holding the version, for the user to tick and save
//! ([`App::save_release_rules`]).

use std::collections::HashMap;

use archipel_model::diff::FileDiff;
use archipel_model::forge::{CiState, ForgeKind, ForgeRepo, ReleaseDraft, ReleaseRef};
use archipel_model::ports::DiffReader;
use archipel_model::project::{ConventionalCommits, ProjectSettings, RepoEntry};
use archipel_model::release::{BumpKind, BumpRule};
use archipel_model::{CancelToken, Oid, RepoId, RepoPath, RepoSummary, Timestamp};
use archipel_ops::batch::BatchTarget;
use archipel_ops::{
    GitPorts, OpClass, OpError, OpHandle, OpSpec, PushState, Released, RepoActions,
};

use super::forge_flow::{forge_repo, upstream_remote};
use super::{App, AppError, AppEvent, Session, lock};
use crate::forge::BranchCi;
use crate::message::{conventional_types, follows_convention};
use crate::release::bump::{
    BumpContext, BumpEdits, Leftover, Unmatched, bump_edits, learn_bump_rules, learn_from_commits,
    leftover_hits, message_template, template_versions,
};
use crate::release::setup::{SetupLine, changelog_rule, rules_from_lines, setup_lines};
use crate::release::{
    LinkStyle, NextVersion, NotesOptions, RepoLinks, Version, forge_release_draft, iso_date,
    latest_release, notes_frame, release_notes, split_tag, suggest_version, tag_format,
};

/// Most unreleased commits read per repo (the notes list them all).
const MAX_COMMITS: usize = 1000;

/// Recent commits telling whether a repo follows Conventional Commits.
const CONVENTION_SAMPLE: usize = 50;

/// Most commits searched for the release template, below the latest
/// release.
const MAX_TEMPLATE_COMMITS: usize = 100;

/// Most lines holding the version read by the setup, and most files.
const MAX_SETUP_HITS: usize = 2000;
const MAX_SETUP_FILES: usize = 80;

/// The changelogs the setup looks for, at the repo's root.
const CHANGELOGS: &[&str] = &["CHANGELOG.md", "CHANGES.md", "HISTORY.md", "CHANGELOG"];

/// Where a repo's bump rules are saved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RulesScope {
    /// The repo's entry (`[[repo.release_bump]]`).
    Repo,
    /// The project's default (`[[settings.release_bump]]`).
    Project,
}

/// The rules learned from a repo's past bump commits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseTemplate {
    /// The rules, merged across the commits.
    pub rules: Vec<BumpRule>,
    /// Their changes no rule covers.
    pub unmatched: Vec<Unmatched>,
    /// The bump commit message pattern, from the newest of them.
    pub message: String,
    /// The commits learned from (short id and summary), newest first.
    pub from: Vec<String>,
}

/// What [`App::release_setup`] offers for a repo's version bump.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseSetup {
    /// The rules to tick: the saved ones, then those learned not saved yet;
    /// `true` when ticked at first.
    pub rules: Vec<(BumpRule, bool)>,
    /// What they were learned from, if anything was.
    pub template: Option<ReleaseTemplate>,
    /// The version searched in the files.
    pub version: Option<Version>,
    /// The lines holding it no rule above writes.
    pub lines: Vec<SetupLine>,
    /// More lines than the search reads.
    pub truncated: bool,
    /// The changelog section offered, and whether ticked at first.
    pub changelog: Option<(BumpRule, bool)>,
    /// The bump commit message.
    pub message: String,
    /// Where to save, at first: where the rules come from.
    pub scope: RulesScope,
}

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
    /// The bump rules applied, those naming a file of the repo (none: set
    /// them up first, or tag only).
    pub rules: Vec<BumpRule>,
    /// Where `rules` come from; `None` when there are none.
    pub rules_from: Option<RulesScope>,
    /// What deserves a look before releasing, without blocking it: commits
    /// not pushed yet, uncommitted changes, CI not green.
    pub warnings: Vec<String>,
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
    /// Copies of the old version left after the bump, in files no rule
    /// covers: `(path, line)`.
    pub leftovers: Vec<(String, Leftover)>,
}

/// What [`App::use_release_template`] learned from a commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TemplateLearned {
    /// The commit (short id and summary).
    pub from: String,
    /// The release it made.
    pub old: Version,
    /// The version it released.
    pub new: Version,
    /// The rules saved to the repo.
    pub rules: Vec<BumpRule>,
    /// Its changes no rule covers.
    pub unmatched: Vec<Unmatched>,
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
    /// The forge release asked for: where, and what.
    pub forge_target: Option<(ForgeRepo, ReleaseDraft)>,
}

impl ReleaseOutcome {
    /// Whether a step failed after the release was made locally (the push,
    /// the forge release): [`App::retry_release`] takes it up again.
    #[must_use]
    pub fn can_retry(&self) -> bool {
        match &self.result {
            Ok(r) => {
                matches!(r.push, PushState::Failed(_))
                    || matches!(self.forge, Some(Err(_)))
                    || (self.forge.is_none()
                        && self.forge_target.is_some()
                        && matches!(r.push, PushState::Pushed(_)))
            }
            Err(_) => false,
        }
    }

    /// Whether every step asked for went through.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.result.is_ok() && !self.can_retry()
    }
}

/// One line telling how a release went: the repos released (with their
/// tag), then how many need a retry and how many failed.
#[must_use]
pub fn release_summary(outcomes: &[ReleaseOutcome]) -> String {
    let released: Vec<String> = outcomes
        .iter()
        .filter(|o| o.result.is_ok())
        .map(|o| format!("{} {}", o.name, o.tag))
        .collect();
    let mut parts = Vec::new();
    if !released.is_empty() {
        parts.push(format!("Released {}", released.join(", ")));
    }
    let retry = outcomes.iter().filter(|o| o.can_retry()).count();
    if retry > 0 {
        parts.push(format!("{retry} to retry"));
    }
    let failed = outcomes.iter().filter(|o| o.result.is_err()).count();
    if failed > 0 {
        parts.push(format!("{failed} failed"));
    }
    if parts.is_empty() {
        "Nothing released".to_owned()
    } else {
        parts.join(" · ")
    }
}

/// A repo row as the release reads it.
struct Target {
    repo: RepoId,
    name: String,
    forge: Result<ForgeRepo, String>,
    ci: BranchCi,
    /// The repo's own bump rules and commit message.
    own: OwnRelease,
}

/// What a repo's entry sets for its releases.
#[derive(Clone, Default)]
struct OwnRelease {
    rules: Vec<BumpRule>,
    message: Option<String>,
}

/// The entry of the open project holding `repo`'s release settings: its
/// own, or its main worktree's for a linked worktree (they share files).
fn release_entry(s: &mut Session, repo: RepoId) -> Option<&mut RepoEntry> {
    let row = s.rows.iter().find(|r| r.id == repo)?;
    let owner = row.parent().unwrap_or(repo);
    let path = s.rows.iter().find(|r| r.id == owner)?.path.clone();
    s.def.repos.iter_mut().find(|e| e.path == path)
}

/// Most copies of the old version reported per repo.
const MAX_LEFTOVERS: usize = 20;

/// The warnings of releasing a repo in this state (see
/// [`ReleaseCandidate::warnings`]).
fn target_warnings(summary: &RepoSummary, ci: &BranchCi) -> Vec<String> {
    let mut out = Vec::new();
    match summary.ahead() {
        0 => {}
        1 => out.push("1 commit not pushed yet: the release pushes it".to_owned()),
        n => out.push(format!(
            "{n} commits not pushed yet: the release pushes them"
        )),
    }
    if summary.changes.is_dirty() {
        out.push("Uncommitted changes: they stay out of the release".to_owned());
    }
    if let Some(run) = ci.current_run() {
        match run.state {
            CiState::Failure => out.push("CI failed on the branch".to_owned()),
            CiState::Pending => out.push("CI is still running on the branch".to_owned()),
            CiState::Success => {}
        }
    }
    out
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

/// Learns the bump rules of the `latest` release from the commits between
/// the release before it and its tag (merged: a bump split over several
/// commits is covered).
fn learn(
    git: &GitPorts,
    diffs: &dyn DiffReader,
    path: &RepoPath,
    tags: &[(String, Oid)],
    format: &str,
    latest: &(String, Version),
    cancel: &CancelToken,
) -> Result<Option<ReleaseTemplate>, OpError> {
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
    let mut candidates: Vec<Vec<FileDiff>> = Vec::new();
    for commit in &commits {
        if cancel.is_cancelled() {
            return Err(OpError::Cancelled);
        }
        candidates.push(diffs.commit_diff(path, commit.meta.oid)?);
    }
    let (learned, used) = learn_from_commits(candidates.iter().map(Vec::as_slice), &old, &latest.1);
    let Some(&newest) = used.first() else {
        return Ok(None);
    };
    Ok(Some(ReleaseTemplate {
        rules: learned.rules,
        unmatched: learned.unmatched,
        message: message_template(&commits[newest].message, &latest.1),
        from: used
            .iter()
            .map(|&i| {
                let c = &commits[i];
                format!("{} {}", c.meta.oid.short(7), c.meta.summary)
            })
            .collect(),
    }))
}

/// Reads what releasing the repo at `path` would be (blocking).
fn read_candidate(
    git: &GitPorts,
    settings: &ProjectSettings,
    target: Target,
    path: &RepoPath,
    cancel: &CancelToken,
) -> Result<ReleaseCandidate, OpError> {
    let Target {
        repo,
        name,
        forge,
        ci,
        own,
    } = target;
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
    let conventional = match settings.conventional_commits {
        ConventionalCommits::On => true,
        ConventionalCommits::Off => false,
        ConventionalCommits::Auto => match summary.head_oid {
            Some(head) => {
                let recent: Vec<String> = git
                    .history
                    .commits_between(path, None, head, CONVENTION_SAMPLE, cancel)?
                    .into_iter()
                    .map(|c| c.meta.summary)
                    .collect();
                follows_convention(&recent, &conventional_types(settings))
            }
            None => false,
        },
    };
    let suggested = suggest_version(latest.as_ref().map(|(_, v)| v), &commits, conventional);
    // The repo's rules, else the project's: never guessed here. Only those
    // naming a file of this repo count: a project default written for other
    // repos (`version.txt`) bumps nothing here, and the release must not
    // turn into a tag alone without the user choosing it in the setup.
    let in_repo = |rules: &[BumpRule]| -> Vec<BumpRule> {
        rules
            .iter()
            .filter(|r| git.files.read_file(path, &r.file).is_ok())
            .cloned()
            .collect()
    };
    let own_rules = in_repo(&own.rules);
    let project_rules = in_repo(&settings.release_bump);
    let (rules, rules_from) = if !own_rules.is_empty() {
        (own_rules, Some(RulesScope::Repo))
    } else if !project_rules.is_empty() {
        (project_rules, Some(RulesScope::Project))
    } else {
        (Vec::new(), None)
    };
    let commit_message = own
        .message
        .or_else(|| settings.release_commit_message.clone())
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
        rules_from,
        warnings: target_warnings(&summary, &ci),
        commit_message,
        forge,
        blocked,
    })
}

/// Reads what [`App::release_setup`] offers (blocking).
fn read_setup(
    a: &RepoActions,
    p: &RepoPath,
    cancel: &CancelToken,
    diffs: &dyn DiffReader,
    c: &ReleaseCandidate,
    version: Option<Version>,
) -> Result<ReleaseSetup, OpError> {
    let git = a.ports();
    let template = match &c.latest {
        Some(latest) => {
            let tags: Vec<(String, Oid)> = git
                .refs
                .tags(p)?
                .into_iter()
                .map(|t| (t.name, t.target))
                .collect();
            learn(git, diffs, p, &tags, &c.tag_format, latest, cancel)?
        }
        None => None,
    };
    let mut rules: Vec<(BumpRule, bool)> = c.rules.iter().map(|r| (r.clone(), true)).collect();
    let fresh = c.rules.is_empty();
    for r in template.iter().flat_map(|t| &t.rules) {
        if !c.rules.contains(r) {
            rules.push((r.clone(), fresh));
        }
    }
    let (mut lines, mut truncated) = (Vec::new(), false);
    if let Some(v) = &version {
        let hits = git.tree.search_text(p, &v.to_string(), MAX_SETUP_HITS)?;
        truncated = hits.len() >= MAX_SETUP_HITS;
        let mut files: Vec<&str> = Vec::new();
        for (file, _, _) in &hits {
            if !files.contains(&file.as_str()) {
                files.push(file);
            }
        }
        truncated |= files.len() > MAX_SETUP_FILES;
        for file in files.into_iter().take(MAX_SETUP_FILES) {
            let Ok(bytes) = a.read_file(p, file) else {
                continue;
            };
            let Ok(text) = std::str::from_utf8(&bytes) else {
                continue;
            };
            lines.extend(setup_lines(file, text, v, false).into_iter().filter(|l| {
                !rules.iter().any(|(r, _)| {
                    r.file == l.file && (r.pattern == l.pattern || r.kind == BumpKind::Block)
                })
            }));
        }
    }
    // A file with a rule ticked: its other lines stay unticked
    // (a dependency at the same version, most likely).
    for l in &mut lines {
        if rules.iter().any(|(r, on)| *on && r.file == l.file) {
            l.suggested = false;
        }
    }
    let has_block = rules.iter().any(|(r, _)| r.kind == BumpKind::Block);
    let changelog = if has_block {
        None
    } else {
        CHANGELOGS.iter().find_map(|f| {
            let bytes = a.read_file(p, f).ok()?;
            let text = String::from_utf8(bytes).ok()?;
            let old = c.latest.as_ref().map(|(_, v)| v);
            Some((changelog_rule(f, Some(&text), old), fresh))
        })
    };
    let message = match &template {
        Some(t) if fresh => t.message.clone(),
        _ => c.commit_message.clone(),
    };
    Ok(ReleaseSetup {
        rules,
        template,
        version,
        lines,
        truncated,
        changelog,
        message,
        scope: c.rules_from.unwrap_or(RulesScope::Repo),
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

    /// Takes up the release settings of the project file as it is now (the
    /// repos' bump rules and commit messages, the project's release and
    /// Conventional Commits settings): it may have been edited by hand since
    /// the project was opened, and a release must not use rules it no longer
    /// holds. The rest waits for Refresh. Kept as they are when the file
    /// cannot be read.
    fn reread_release_settings(&self) {
        let Some(location) = self.project_location() else {
            return;
        };
        let fresh = match self.services.projects.load(&location) {
            Ok(def) => def,
            Err(e) => {
                tracing::warn!(error = %e, "cannot read the project file again for the release");
                return;
            }
        };
        let mut guard = lock(&self.session);
        let Some(s) = guard.as_mut().filter(|s| s.location == location) else {
            return;
        };
        let (to, from) = (&mut s.def.settings, fresh.settings);
        to.conventional_commits = from.conventional_commits;
        to.conventional_types = from.conventional_types;
        to.conventional_emoji = from.conventional_emoji;
        to.release_tag_format = from.release_tag_format;
        to.release_notes_template = from.release_notes_template;
        to.release_draft = from.release_draft;
        to.release_commit_message = from.release_commit_message;
        to.release_bump = from.release_bump;
        for entry in &mut s.def.repos {
            if let Some(f) = fresh.repos.iter().find(|f| f.path == entry.path) {
                entry
                    .release_commit_message
                    .clone_from(&f.release_commit_message);
                entry.release_bump.clone_from(&f.release_bump);
            }
        }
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
        self.reread_release_settings();
        let settings = self.project_settings();
        let mut owns: HashMap<RepoId, OwnRelease> = HashMap::new();
        if let Some(s) = lock(&self.session).as_mut() {
            for row in &rows {
                if let Some(e) = release_entry(s, row.id) {
                    owns.insert(
                        row.id,
                        OwnRelease {
                            rules: e.release_bump.clone(),
                            message: e.release_commit_message.clone(),
                        },
                    );
                }
            }
        }
        let mut jobs = Vec::new();
        for row in rows {
            let git = self.services.git.clone();
            let forge = self.services.forge.clone();
            let links = self.ext.forges.clone();
            let settings = settings.clone();
            let preferred = upstream_remote(&row);
            let (repo, name, path) = (row.id, row.name.clone(), row.path.clone());
            let ci = row.ci.clone();
            let own = owns.remove(&repo).unwrap_or_default();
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
                    &settings,
                    Target {
                        repo,
                        name,
                        forge,
                        ci,
                        own,
                    },
                    &path,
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
                    let leftovers = match &c.latest {
                        Some((_, old)) if !c.rules.is_empty() => leftover_hits(
                            &a.ports()
                                .tree
                                .search_text(p, &old.to_string(), MAX_LEFTOVERS * 20)?,
                            &c.rules,
                            old,
                            MAX_LEFTOVERS,
                        ),
                        _ => Vec::new(),
                    };
                    let commit_message = c
                        .commit_message
                        .replace(crate::release::VERSION_PLACEHOLDER, &version.to_string());
                    Ok(ReleasePreview {
                        tag,
                        notes,
                        bump,
                        commit_message,
                        leftovers,
                    })
                },
            )
            .wait()
            .await?)
    }

    /// Uses `commit` of `repo` as the release template: learns the bump
    /// rules from the release it made (the version its diff takes from old
    /// to new) and saves them, with its message as the bump commit
    /// message, to the repo's entry, replacing the rules it had.
    pub async fn use_release_template(
        &self,
        repo: RepoId,
        commit: Oid,
    ) -> Result<TemplateLearned, AppError> {
        let path = self
            .path_of(repo)
            .ok_or_else(|| AppError::NotFound(repo.to_string()))?;
        let diffs = self.services.diffs.clone();
        let read = self
            .submit_repo_job(
                &path,
                OpClass::Read,
                format!("Read the release template {}", commit.short(7)),
                move |a, p, _| {
                    let message = a.ports().history.commit_message(p, commit)?;
                    let diff = diffs.commit_diff(p, commit)?;
                    Ok((message, diff))
                },
            )
            .wait()
            .await?;
        let (message, diff) = read;
        let summary = message.lines().next().unwrap_or_default().to_owned();
        let Some((old, new)) = template_versions(&diff, &message) else {
            return Err(AppError::InvalidInput(format!(
                "{} changes no version: pick the commit of a version bump",
                commit.short(7)
            )));
        };
        let learned = learn_bump_rules(&diff, &old, &new);
        if learned.rules.is_empty() {
            return Err(AppError::InvalidInput(format!(
                "no rule could be learned from {}",
                commit.short(7)
            )));
        }
        let rules = learned.rules.clone();
        let pattern = message_template(&summary, &new);
        self.edit_definition(|s| {
            let entry = release_entry(s, repo)?;
            entry.release_bump = rules;
            entry.release_commit_message = Some(pattern);
            Some(())
        })?
        .ok_or_else(|| AppError::NotFound(format!("{} in the project file", path.name())))?;
        let from = format!("{} {summary}", commit.short(7));
        self.emit(AppEvent::Notice(format!(
            "Release template: {} rules learned from {from}",
            learned.rules.len()
        )));
        Ok(TemplateLearned {
            from,
            old,
            new,
            rules: learned.rules,
            unmatched: learned.unmatched,
        })
    }

    /// Releases every repo of `plans` as one batch (undoable while local),
    /// then creates the forge release of each repo pushed.
    pub async fn release(&self, plans: Vec<ReleasePlan>) -> Result<Vec<ReleaseOutcome>, AppError> {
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
            let forge_target = plan.forge.clone().filter(|_| plan.push).map(|f| {
                let draft = forge_release_draft(
                    &settings,
                    &plan.version,
                    plan.preview.tag.trim(),
                    &plan.preview.notes,
                );
                (f, draft)
            });
            let pushed = matches!(&result, Ok(r) if matches!(r.push, PushState::Pushed(_)));
            if pushed && let Some(target) = &forge_target {
                forge_jobs.push((outcomes.len(), self.start_forge_release(repo, target)));
            }
            outcomes.push(ReleaseOutcome {
                repo,
                name,
                tag: plan.preview.tag.trim().to_owned(),
                result,
                forge: None,
                forge_target,
            });
        }
        for (i, handle) in forge_jobs {
            outcomes[i].forge = Some(handle.wait().await.map_err(|e| e.to_string()));
        }

        for o in &outcomes {
            self.refresh_repo(o.repo);
        }
        self.emit(AppEvent::Notice(release_summary(&outcomes)));
        Ok(outcomes)
    }

    /// Takes up a release whose push or forge release failed: pushes the
    /// branch and tag again when the push failed, then creates the forge
    /// release when one was asked for and is missing. Returns the outcome
    /// updated.
    pub async fn retry_release(&self, mut outcome: ReleaseOutcome) -> ReleaseOutcome {
        let Ok(released) = &mut outcome.result else {
            return outcome;
        };
        if let PushState::Failed(_) = released.push {
            let path = self.path_of(outcome.repo);
            released.push = match path {
                None => PushState::Failed(OpError::Refused(
                    "the repository is not in the project anymore".into(),
                )),
                Some(path) => {
                    let tag = outcome.tag.clone();
                    let pushed = self
                        .submit_repo_job(
                            &path,
                            OpClass::Network,
                            format!("Push {tag}"),
                            move |a, p, op| a.push_release(p, &tag, op, op.cancel()),
                        )
                        .wait()
                        .await;
                    match pushed {
                        Ok(remote) => PushState::Pushed(remote),
                        Err(e) => PushState::Failed(e),
                    }
                }
            };
        }
        let pushed = matches!(released.push, PushState::Pushed(_));
        if pushed
            && !matches!(outcome.forge, Some(Ok(_)))
            && let Some(target) = &outcome.forge_target
        {
            let created = self.start_forge_release(outcome.repo, target).wait().await;
            outcome.forge = Some(created.map_err(|e| e.to_string()));
        }
        self.refresh_repo(outcome.repo);
        self.emit(AppEvent::Notice(release_summary(std::slice::from_ref(
            &outcome,
        ))));
        outcome
    }

    /// Creates the forge release `target` of `repo` (once pushed).
    fn start_forge_release(
        &self,
        repo: RepoId,
        (forge_repo, draft): &(ForgeRepo, ReleaseDraft),
    ) -> OpHandle<ReleaseRef> {
        let forge = self.services.forge.clone();
        let (forge_repo, draft) = (forge_repo.clone(), draft.clone());
        let spec = OpSpec::new(
            Some(repo),
            OpClass::Network,
            format!("Create the release {} on {}", draft.tag, forge_repo.path),
        );
        self.scheduler.submit(spec, move |_| {
            Ok(forge.releases.create_release(&forge_repo, &draft)?)
        })
    }

    /// What to offer for setting up the version bump of `candidate`: its
    /// rules and those learned from its past bump commits, the lines of its
    /// files holding `version` (its latest release's when `None`), and its
    /// changelog section. Nothing is saved.
    pub async fn release_setup(
        &self,
        candidate: &ReleaseCandidate,
        version: Option<Version>,
    ) -> Result<ReleaseSetup, AppError> {
        let c = candidate.clone();
        let diffs = self.services.diffs.clone();
        let version = version.or_else(|| c.latest.as_ref().map(|(_, v)| v.clone()));
        Ok(self
            .submit_repo_job(
                &candidate.path,
                OpClass::Read,
                format!("Read the release setup of {}", candidate.name),
                move |a, p, op| read_setup(a, p, op.cancel(), diffs.as_ref(), &c, version),
            )
            .wait()
            .await?)
    }

    /// The lines of `file` in `candidate`'s repo holding `version` in any
    /// of its forms (`1.2.3`, `1_2_3`, `1.2`): Add file… of the setup.
    pub async fn release_setup_file(
        &self,
        candidate: &ReleaseCandidate,
        file: &str,
        version: &Version,
    ) -> Result<Vec<SetupLine>, AppError> {
        let file = file.trim().replace('\\', "/");
        let version = version.clone();
        Ok(self
            .submit_repo_job(
                &candidate.path,
                OpClass::Read,
                format!("Read {file}"),
                move |a, p, _| {
                    let bytes = a.read_file(p, &file)?;
                    let text = std::str::from_utf8(&bytes)
                        .map_err(|_| OpError::Refused(format!("{file} is not text")))?;
                    Ok(setup_lines(&file, text, &version, true))
                },
            )
            .wait()
            .await?)
    }

    /// Saves the bump `rules` and commit `message` of `repo` to `scope`:
    /// its entry, or the project's default (the repo's own rules then
    /// cleared, so the default applies to it).
    pub fn save_release_rules(
        &self,
        repo: RepoId,
        rules: Vec<BumpRule>,
        message: String,
        scope: RulesScope,
    ) -> Result<(), AppError> {
        let count = rules.len();
        self.edit_definition(|s| {
            match scope {
                RulesScope::Repo => {
                    let entry = release_entry(s, repo)?;
                    entry.release_bump = rules;
                    entry.release_commit_message = Some(message);
                }
                RulesScope::Project => {
                    if let Some(entry) = release_entry(s, repo) {
                        entry.release_bump.clear();
                        entry.release_commit_message = None;
                    }
                    s.def.settings.release_bump = rules;
                    s.def.settings.release_commit_message = Some(message);
                }
            }
            Some(())
        })?
        .ok_or_else(|| AppError::NotFound("the repository in the project file".into()))?;
        let to = match scope {
            RulesScope::Repo => "this repo",
            RulesScope::Project => "the project default",
        };
        self.emit(AppEvent::Notice(format!(
            "Version bump: {count} rules saved to {to}"
        )));
        Ok(())
    }

    /// Adds a rule bumping line `line` of `file` (a copy of the old version
    /// the bump left) to `candidate`'s rules, where they are saved (its
    /// entry when it has none).
    pub async fn add_release_rule(
        &self,
        candidate: &ReleaseCandidate,
        file: &str,
        line: usize,
    ) -> Result<(), AppError> {
        let Some((_, old)) = candidate.latest.clone() else {
            return Err(AppError::InvalidInput("no release yet".into()));
        };
        let path = file.to_owned();
        let found = self
            .submit_repo_job(
                &candidate.path,
                OpClass::Read,
                format!("Read {file}"),
                move |a, p, _| {
                    let bytes = a.read_file(p, &path)?;
                    let text = String::from_utf8_lossy(&bytes).into_owned();
                    Ok(setup_lines(&path, &text, &old, false)
                        .into_iter()
                        .find(|l| l.line == line))
                },
            )
            .wait()
            .await?;
        let Some(found) = found else {
            return Err(AppError::InvalidInput(format!(
                "{file}:{line} no longer holds the version"
            )));
        };
        let mut rules = candidate.rules.clone();
        rules.extend(rules_from_lines([&found]));
        self.save_release_rules(
            candidate.repo,
            rules,
            candidate.commit_message.clone(),
            candidate.rules_from.unwrap_or(RulesScope::Repo),
        )
    }
}
