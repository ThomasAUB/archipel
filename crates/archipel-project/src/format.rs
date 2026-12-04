//! The `archipel.toml` file format (schema v1).
//!
//! ```toml
//! version = 1
//! name = "My product"
//!
//! [[repo]]
//! path = "app"
//!
//! [[repo]]
//! path = "../shared/libfoo"
//! alias = "libfoo"
//! category = "libs"     # sidebar group (spec §1)
//! copy_to_worktrees = [".env"]  # copied into new worktrees (spec §10)
//! release_commit_message = "release {version}"  # overrides the project's
//!
//! # This repo's version bump rules, learned from its release template
//! # (issue #142); same fields as `[[settings.release_bump]]` below.
//! [[repo.release_bump]]
//! file = "version.txt"
//! pattern = "{version}"
//!
//! [settings]
//! require_same_branch = true
//! ticket_prefix = "JIRA-123"
//! ticket_from_branch = "([A-Z]+-[0-9]+)"
//!
//! accent = "#3b82f6"   # window color (spec §2)
//! background_tint = 15  # % of the accent tinting the window background
//! icon = "🚀"           # project icon: an emoji, or an image file
//!                       # relative to this file ("assets/logo.svg")
//! conventional_commits = "auto"  # commit helper: "auto", "on" or "off"
//! conventional_types = ["feat", "fix", "deps"]  # default: the usual ones
//! conventional_emoji = true      # commit as `feat: ✨ …` (default: false)
//!
//! release_tag_format = "v{version}"   # default: detected from past tags
//! release_notes_template = "{notes}\n\nThanks to all contributors."
//! release_draft = false               # forge releases as drafts
//! release_commit_message = "Bump version to {version}"
//!
//! [[settings.template]]
//! name = "fix"
//! body = "{ticket} fix: "
//!
//! # Version bump rules of the repos with none of their own and no release
//! # template to learn them from (issue #142).
//! [[settings.release_bump]]
//! file = "Cargo.lock"
//! pattern = 'version = "{version}"'
//! anchors = ['name = "archipel-*"']   # the line above; default: anywhere
//!
//! [[settings.release_bump]]
//! file = "CHANGELOG.md"
//! kind = "block"                      # inserted after the anchor
//! pattern = "## {version} - {date}\n\n{notes}\n"
//! anchors = ["# Changelog"]
//! ```
//!
//! Repository paths are stored relative to the file's folder with `/`
//! separators; they are resolved to absolute, lexically normalized paths on
//! load. A path with no relative form (another Windows drive) is stored
//! absolute.

use std::collections::HashSet;
use std::path::Path;

use archipel_model::error::ProjectError;
use archipel_model::ids::RepoPath;
use archipel_model::project::{
    ConventionalCommits, MessageTemplateDef, ProjectDef, ProjectSettings, RepoEntry,
};
use archipel_model::release::{BumpKind, BumpRule};
use serde::{Deserialize, Serialize};

use crate::paths;

/// Highest schema version this build reads and the version it writes.
pub const CURRENT_VERSION: u32 = 1;

/// Key holding the schema version.
const VERSION_KEY: &str = "version";

/// On-disk shape of a v1 file.
#[derive(Debug, Serialize, Deserialize)]
struct FileV1 {
    version: u32,
    name: String,
    #[serde(default, rename = "repo", skip_serializing_if = "Vec::is_empty")]
    repos: Vec<RepoV1>,
    #[serde(default, skip_serializing_if = "SettingsV1::is_default")]
    settings: SettingsV1,
}

#[derive(Debug, Serialize, Deserialize)]
struct RepoV1 {
    path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    alias: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    category: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    copy_to_worktrees: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    release_commit_message: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    release_bump: Vec<BumpRuleV1>,
}

#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct SettingsV1 {
    #[serde(default, skip_serializing_if = "is_false")]
    require_same_branch: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ticket_prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ticket_from_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    accent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    background_tint: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    icon: Option<String>,
    #[serde(default, skip_serializing_if = "is_auto")]
    conventional_commits: ConventionalCommits,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    conventional_types: Vec<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    conventional_emoji: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    release_tag_format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    release_notes_template: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    release_draft: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    release_commit_message: Option<String>,
    #[serde(default, rename = "template", skip_serializing_if = "Vec::is_empty")]
    templates: Vec<TemplateV1>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    release_bump: Vec<BumpRuleV1>,
}

impl SettingsV1 {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct TemplateV1 {
    name: String,
    body: String,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct BumpRuleV1 {
    file: String,
    #[serde(default, skip_serializing_if = "is_line")]
    kind: BumpKind,
    pattern: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    anchors: Vec<String>,
}

#[allow(clippy::trivially_copy_pass_by_ref)] // signature imposed by serde
fn is_line(value: &BumpKind) -> bool {
    *value == BumpKind::Line
}

impl From<BumpRuleV1> for BumpRule {
    fn from(r: BumpRuleV1) -> Self {
        Self {
            file: r.file.trim().replace('\\', "/"),
            kind: r.kind,
            // A pattern keeps its spaces: it is matched against whole lines.
            pattern: r.pattern,
            anchors: r
                .anchors
                .into_iter()
                .map(|a| a.trim().to_owned())
                .filter(|a| !a.is_empty())
                .collect(),
        }
    }
}

impl From<&BumpRule> for BumpRuleV1 {
    fn from(r: &BumpRule) -> Self {
        Self {
            file: r.file.clone(),
            kind: r.kind,
            pattern: r.pattern.clone(),
            anchors: r.anchors.clone(),
        }
    }
}

/// Bump rules as read: cleaned up, those missing a file or pattern dropped.
fn bump_rules(raw: Vec<BumpRuleV1>) -> Vec<BumpRule> {
    raw.into_iter()
        .map(BumpRule::from)
        .filter(|r| !r.file.is_empty() && !r.pattern.trim().is_empty())
        .collect()
}

/// A setting holding text: trimmed, `None` when empty.
fn non_empty(value: Option<String>) -> Option<String> {
    value.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

#[allow(clippy::trivially_copy_pass_by_ref)] // signature imposed by serde
fn is_false(value: &bool) -> bool {
    !*value
}

#[allow(clippy::trivially_copy_pass_by_ref)] // signature imposed by serde
fn is_auto(value: &ConventionalCommits) -> bool {
    *value == ConventionalCommits::Auto
}

/// Parses the text of a project file located at `file` (absolute).
pub(crate) fn parse(file: &Path, text: &str) -> Result<ProjectDef, ProjectError> {
    let invalid = |message: String| ProjectError::Invalid {
        path: file.to_path_buf(),
        message,
    };
    let table: toml::Table = toml::from_str(text).map_err(|e| invalid(e.to_string()))?;
    check_version(&table, &invalid)?;
    let raw: FileV1 = table
        .try_into()
        .map_err(|e: toml::de::Error| invalid(e.message().to_owned()))?;
    if raw.name.trim().is_empty() {
        return Err(invalid("`name` must not be empty".to_owned()));
    }
    let base = file.parent().unwrap_or(file);
    Ok(ProjectDef {
        name: raw.name,
        repos: resolve_repos(file, base, raw.repos),
        settings: raw.settings.into(),
    })
}

/// Renders `project` as the text of a project file located at `file` (absolute).
pub(crate) fn render(file: &Path, project: &ProjectDef) -> Result<String, ProjectError> {
    let base = file.parent().unwrap_or(file);
    let repos = project
        .repos
        .iter()
        .map(|entry| {
            let target = paths::normalize(entry.path.as_path());
            let path = paths::relative(base, &target)
                .or_else(|| target.to_str().map(str::to_owned))
                .ok_or_else(|| ProjectError::Invalid {
                    path: file.to_path_buf(),
                    message: format!("repository path is not valid UTF-8: {}", target.display()),
                })?;
            Ok(RepoV1 {
                path,
                alias: entry.alias.clone(),
                category: entry.category.clone(),
                copy_to_worktrees: entry.copy_to_worktrees.clone(),
                release_commit_message: entry.release_commit_message.clone(),
                release_bump: entry.release_bump.iter().map(BumpRuleV1::from).collect(),
            })
        })
        .collect::<Result<Vec<_>, ProjectError>>()?;
    let raw = FileV1 {
        version: CURRENT_VERSION,
        name: project.name.clone(),
        repos,
        settings: SettingsV1::from(&project.settings),
    };
    toml::to_string_pretty(&raw).map_err(|e| ProjectError::Invalid {
        path: file.to_path_buf(),
        message: e.to_string(),
    })
}

fn check_version(
    table: &toml::Table,
    invalid: &impl Fn(String) -> ProjectError,
) -> Result<(), ProjectError> {
    let value = table
        .get(VERSION_KEY)
        .ok_or_else(|| invalid("missing `version`".to_owned()))?;
    let version = value
        .as_integer()
        .and_then(|v| u32::try_from(v).ok())
        .filter(|v| *v > 0)
        .ok_or_else(|| invalid(format!("`version` must be a positive integer, got {value}")))?;
    if version > CURRENT_VERSION {
        return Err(ProjectError::UnsupportedVersion {
            found: version,
            supported: CURRENT_VERSION,
        });
    }
    Ok(())
}

fn resolve_repos(file: &Path, base: &Path, raw: Vec<RepoV1>) -> Vec<RepoEntry> {
    let mut seen = HashSet::new();
    let mut repos = Vec::with_capacity(raw.len());
    for repo in raw {
        let path = paths::resolve(base, &repo.path);
        if !seen.insert(paths::dedup_key(&path)) {
            tracing::warn!(
                file = %file.display(),
                repo = %repo.path,
                "duplicate repository in project file, ignored"
            );
            continue;
        }
        repos.push(RepoEntry {
            path: RepoPath::new(path),
            alias: repo.alias,
            category: repo
                .category
                .map(|c| c.trim().to_owned())
                .filter(|c| !c.is_empty()),
            copy_to_worktrees: repo
                .copy_to_worktrees
                .into_iter()
                .map(|p| p.trim().replace('\\', "/"))
                .filter(|p| !p.is_empty())
                .collect(),
            release_commit_message: non_empty(repo.release_commit_message),
            release_bump: bump_rules(repo.release_bump),
        });
    }
    repos
}

impl From<SettingsV1> for ProjectSettings {
    fn from(raw: SettingsV1) -> Self {
        Self {
            require_same_branch: raw.require_same_branch,
            ticket_prefix: raw.ticket_prefix,
            ticket_from_branch: raw.ticket_from_branch,
            message_templates: raw
                .templates
                .into_iter()
                .map(|t| MessageTemplateDef {
                    name: t.name,
                    body: t.body,
                })
                .collect(),
            accent: raw.accent,
            background_tint: raw.background_tint,
            icon: raw.icon,
            conventional_commits: raw.conventional_commits,
            conventional_types: raw
                .conventional_types
                .into_iter()
                .map(|t| t.trim().to_owned())
                .filter(|t| !t.is_empty())
                .collect(),
            conventional_emoji: raw.conventional_emoji,
            release_tag_format: non_empty(raw.release_tag_format),
            release_notes_template: non_empty(raw.release_notes_template),
            release_draft: raw.release_draft,
            release_commit_message: non_empty(raw.release_commit_message),
            release_bump: bump_rules(raw.release_bump),
        }
    }
}

impl From<&ProjectSettings> for SettingsV1 {
    fn from(settings: &ProjectSettings) -> Self {
        Self {
            require_same_branch: settings.require_same_branch,
            ticket_prefix: settings.ticket_prefix.clone(),
            ticket_from_branch: settings.ticket_from_branch.clone(),
            accent: settings.accent.clone(),
            background_tint: settings.background_tint,
            icon: settings.icon.clone(),
            conventional_commits: settings.conventional_commits,
            conventional_types: settings.conventional_types.clone(),
            conventional_emoji: settings.conventional_emoji,
            templates: settings
                .message_templates
                .iter()
                .map(|t| TemplateV1 {
                    name: t.name.clone(),
                    body: t.body.clone(),
                })
                .collect(),
            release_tag_format: settings.release_tag_format.clone(),
            release_notes_template: settings.release_notes_template.clone(),
            release_draft: settings.release_draft,
            release_commit_message: settings.release_commit_message.clone(),
            release_bump: settings.release_bump.iter().map(BumpRuleV1::from).collect(),
        }
    }
}
