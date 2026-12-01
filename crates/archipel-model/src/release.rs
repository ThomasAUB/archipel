//! Release data shared by the settings and the release flow (issue #142).

use serde::{Deserialize, Serialize};

/// How a [`BumpRule`] changes its file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BumpKind {
    /// Rewrites each line matching the pattern.
    #[default]
    Line,
    /// Inserts the pattern as a block after the anchor (a changelog
    /// section).
    Block,
}

/// One rule of a version bump, learned from a past bump commit (the
/// release template) and saved in `archipel.toml` as `[[repo.release_bump]]`
/// (or, as the project default, `[[settings.release_bump]]`).
///
/// The pattern holds placeholders: `{version}` (`1.2.3`), `{major}`,
/// `{minor}`, `{patch}`, `{counter}` (a number going up by one), `{date}`
/// (`YYYY-MM-DD`) and, in a block, `{notes}`. Anything else is literal.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BumpRule {
    /// Path of the file in the repo, `/`-separated.
    pub file: String,
    /// Line rewrite or inserted block.
    #[serde(default)]
    pub kind: BumpKind,
    /// The whole line (or the block) with its placeholders.
    pub pattern: String,
    /// Globs (`*` matches anything) one of which the nearest non-blank line
    /// above must match; empty: anywhere in the file.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub anchors: Vec<String>,
}
