//! Projects: named groups of repositories (spec §1).

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::ids::{ProjectId, RepoPath};

/// One repository entry of a project definition.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoEntry {
    /// Absolute path of the repository.
    pub path: RepoPath,
    /// Optional display name overriding the folder name.
    pub alias: Option<String>,
    /// Optional category grouping repos in the sidebar (spec §1).
    #[serde(default)]
    pub category: Option<String>,
    /// Untracked or ignored files copied from the main worktree into a new
    /// worktree (`/`-relative glob patterns, e.g. `.env`), spec §10.
    #[serde(default)]
    pub copy_to_worktrees: Vec<String>,
    /// The message of this repo's version bump commit, overriding the
    /// project's [`ProjectSettings::release_commit_message`].
    #[serde(default)]
    pub release_commit_message: Option<String>,
    /// This repo's version bump rules (`[[repo.release_bump]]`), learned
    /// from its release template; when empty, the repo learns them from
    /// its last bump commit, else uses the project's
    /// [`ProjectSettings::release_bump`].
    #[serde(default)]
    pub release_bump: Vec<crate::release::BumpRule>,
}

impl RepoEntry {
    /// An entry for `path` with nothing else set.
    #[must_use]
    pub fn new(path: RepoPath) -> Self {
        Self {
            path,
            alias: None,
            category: None,
            copy_to_worktrees: Vec::new(),
            release_commit_message: None,
            release_bump: Vec::new(),
        }
    }

    /// Name shown in the UI.
    #[must_use]
    pub fn display_name(&self) -> String {
        self.alias.clone().unwrap_or_else(|| self.path.name())
    }
}

/// Per-project settings that travel with the shared file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectSettings {
    /// Refuse a multi-repo commit when repos are on different branches.
    pub require_same_branch: bool,
    /// Fixed ticket prefix, e.g. `JIRA-123`.
    pub ticket_prefix: Option<String>,
    /// Regex extracting a ticket prefix from the branch name.
    pub ticket_from_branch: Option<String>,
    /// Commit message templates.
    pub message_templates: Vec<MessageTemplateDef>,
    /// Accent color of the project's windows (`#rrggbb`; automatic when
    /// `None`), shared through the project file (spec §2).
    pub accent: Option<String>,
    /// Percentage (0–100) of the accent's hue mixed into the background of
    /// the project's windows, keeping the theme's lightness so it suits light
    /// and dark themes alike (`None`: untinted); shared through the project
    /// file (spec §2).
    pub background_tint: Option<u8>,
    /// Project icon / emoji, shared through the project file.
    pub icon: Option<String>,
    /// When the staging panel helps with Conventional Commits messages
    /// (type chips, scope suggestions, lint), spec §5.
    pub conventional_commits: ConventionalCommits,
    /// The Conventional Commits types offered (empty: the default list).
    pub conventional_types: Vec<String>,
    /// Add the emoji of the Conventional Commits type after the header
    /// when committing (`feat: ✨ …`), spec §5.
    pub conventional_emoji: bool,
    /// The tag of a release, `{version}` standing for the version
    /// (`v{version}`); detected from the repo's past tags when `None`.
    pub release_tag_format: Option<String>,
    /// Text around the generated release notes, `{notes}` standing for
    /// them (`"Header\n\n{notes}\n\nFooter"`); without `{notes}`, a header.
    pub release_notes_template: Option<String>,
    /// Create forge releases as drafts by default.
    pub release_draft: bool,
    /// The message of the version bump commit (`Bump version to {version}`)
    /// of the repos setting none ([`RepoEntry::release_commit_message`]).
    pub release_commit_message: Option<String>,
    /// The version bump rules of the repos having none of their own and
    /// none to learn ([`RepoEntry::release_bump`]), written by hand
    /// (`[[settings.release_bump]]`).
    pub release_bump: Vec<crate::release::BumpRule>,
}

/// When the Conventional Commits helper shows (`conventional_commits`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConventionalCommits {
    /// When most recent commits of the repo follow the convention.
    #[default]
    Auto,
    /// Always.
    On,
    /// Never.
    Off,
}

/// A named commit message template.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageTemplateDef {
    /// Template name.
    pub name: String,
    /// Template body; `{ticket}` and `{branch}` are substituted.
    pub body: String,
}

/// A project definition: a name and a list of repositories.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectDef {
    /// Project name.
    pub name: String,
    /// Repositories, in display order.
    pub repos: Vec<RepoEntry>,
    /// Project settings.
    pub settings: ProjectSettings,
}

/// Where a project definition is stored. A definition always lives in a
/// project file, never in the user data dir: only personal state (UI state,
/// hidden repos) is kept there.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ProjectLocation {
    /// A shareable `archipel.toml` file.
    SharedFile(PathBuf),
}

/// A repository found by a folder scan.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredRepo {
    /// Working tree path.
    pub path: RepoPath,
    /// How the repository was detected.
    pub kind: DiscoveredKind,
}

/// How a scanned repository was detected.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DiscoveredKind {
    /// A regular `.git` directory.
    GitDir,
    /// A `.git` file (linked worktree or submodule).
    GitFile,
}

/// Options for a folder scan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScanOptions {
    /// Maximum depth below the root.
    pub max_depth: usize,
    /// Directory names never descended into.
    pub skip_dirs: Vec<String>,
    /// Skip hidden directories (starting with `.`).
    pub skip_hidden: bool,
    /// Keep descending inside a found repository (to find nested repos).
    pub descend_into_repos: bool,
}

impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            max_depth: 6,
            skip_dirs: [
                "node_modules",
                "target",
                "build",
                "dist",
                "vendor",
                "__pycache__",
            ]
            .into_iter()
            .map(String::from)
            .collect(),
            skip_hidden: true,
            descend_into_repos: false,
        }
    }
}

/// An entry of the user registry of known projects.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryEntry {
    /// Registry id.
    pub id: ProjectId,
    /// Display name (cached from the definition).
    pub name: String,
    /// Where the definition lives.
    pub location: ProjectLocation,
    /// Last time the project was opened (for the recent list).
    pub last_opened: Option<crate::time::Timestamp>,
}
