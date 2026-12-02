//! Branches, tags, stashes and ref tips.

use serde::{Deserialize, Serialize};

use crate::ids::Oid;
use crate::summary::Upstream;
use crate::time::Timestamp;

/// A local or remote-tracking branch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchInfo {
    /// Short name (`main`, `origin/main`).
    pub name: String,
    /// Whether it is a remote-tracking branch.
    pub is_remote: bool,
    /// Commit the branch points to.
    pub target: Oid,
    /// Whether `HEAD` is on this branch.
    pub is_head: bool,
    /// Upstream info (local branches only).
    pub upstream: Option<Upstream>,
    /// Committer date of the tip commit.
    pub tip_time: Timestamp,
}

/// A tag.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagInfo {
    /// Tag name.
    pub name: String,
    /// Commit the tag ultimately points to (peeled).
    pub target: Oid,
    /// Whether it is an annotated tag object.
    pub annotated: bool,
    /// When the tag was made: the tagger date of an annotated tag, the
    /// committer date of the commit a lightweight tag points to.
    #[serde(default)]
    pub time: Timestamp,
}

/// A stash entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StashEntry {
    /// Position in the stash list (`stash@{index}`).
    pub index: u32,
    /// Stash commit id (stable across list changes, used by undo).
    pub oid: Oid,
    /// Commit the stash was made on (its first parent).
    pub base: Oid,
    /// When the stash was made.
    pub time: Timestamp,
    /// Stash message.
    pub message: String,
}

/// The branches a commit graph walks from: every ref but the muted
/// branches, or the solo branch only (over the muted ones). Branches are
/// named as the graph badges name them (`main`, `origin/main`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BranchFilter {
    /// Branches left out of the graph.
    pub muted: Vec<String>,
    /// The only branch the graph shows.
    pub solo: Option<String>,
}

impl BranchFilter {
    /// Whether every branch is shown.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.muted.is_empty() && self.solo.is_none()
    }

    /// Whether branch `name` is muted.
    #[must_use]
    pub fn is_muted(&self, name: &str) -> bool {
        self.muted.iter().any(|m| m == name)
    }

    /// Whether branch `name` is the solo one.
    #[must_use]
    pub fn is_solo(&self, name: &str) -> bool {
        self.solo.as_deref() == Some(name)
    }

    /// Mutes branch `name`, or shows it again.
    pub fn toggle_mute(&mut self, name: &str) {
        if self.is_muted(name) {
            self.muted.retain(|m| m != name);
        } else {
            self.muted.push(name.to_owned());
        }
    }

    /// Shows branch `name` only, or every branch again.
    pub fn toggle_solo(&mut self, name: &str) {
        self.solo = (!self.is_solo(name)).then(|| name.to_owned());
    }

    /// The refs of `tips` a graph walks from: the solo branch only, or
    /// every one but the muted branches (`HEAD`, tags and the reflog's
    /// commits stay). All of `tips` when that leaves none (the solo branch
    /// deleted, say).
    #[must_use]
    pub fn walked(&self, tips: &[RefTip]) -> Vec<RefTip> {
        let branch = |t: &RefTip| matches!(t.kind, RefKind::LocalBranch | RefKind::RemoteBranch);
        let kept: Vec<RefTip> = match &self.solo {
            Some(solo) => tips
                .iter()
                .filter(|t| branch(t) && t.name == *solo)
                .cloned()
                .collect(),
            None => tips
                .iter()
                .filter(|t| !(branch(t) && self.is_muted(&t.name)))
                .cloned()
                .collect(),
        };
        if kept.iter().any(|t| t.kind != RefKind::Stash) {
            kept
        } else {
            tips.to_vec()
        }
    }
}

/// Kind of a ref pointing into the history, for graph badges.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RefKind {
    /// `HEAD` itself (detached or not).
    Head,
    /// Local branch.
    LocalBranch,
    /// Remote-tracking branch.
    RemoteBranch,
    /// Tag.
    Tag,
    /// Stash.
    Stash,
    /// A commit only `HEAD`'s reflog still reaches (`HEAD@{n}`, the most
    /// recent entry on it): shown when the graph shows the reflog.
    Reflog,
}

/// A named ref and the commit it points to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefTip {
    /// Short name.
    pub name: String,
    /// Kind of ref.
    pub kind: RefKind,
    /// Commit it points to (tags are peeled).
    pub target: Oid,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tip(name: &str, kind: RefKind, n: u8) -> RefTip {
        RefTip {
            name: name.to_owned(),
            kind,
            target: Oid::from_bytes(&[n; 20]).unwrap(),
        }
    }

    fn names(tips: &[RefTip]) -> Vec<&str> {
        tips.iter().map(|t| t.name.as_str()).collect()
    }

    #[test]
    fn muted_branches_are_not_walked_and_solo_is_the_only_one() {
        let tips = [
            tip("HEAD", RefKind::Head, 1),
            tip("main", RefKind::LocalBranch, 1),
            tip("feat", RefKind::LocalBranch, 2),
            tip("origin/feat", RefKind::RemoteBranch, 3),
            tip("v1", RefKind::Tag, 4),
        ];
        let mut filter = BranchFilter::default();
        assert!(filter.is_empty());
        assert_eq!(filter.walked(&tips), tips);

        filter.toggle_mute("feat");
        filter.toggle_mute("origin/feat");
        assert_eq!(names(&filter.walked(&tips)), ["HEAD", "main", "v1"]);
        filter.toggle_mute("origin/feat");
        assert_eq!(
            names(&filter.walked(&tips)),
            ["HEAD", "main", "origin/feat", "v1"]
        );

        // Solo wins over mute; a second toggle shows everything again.
        filter.toggle_solo("feat");
        assert_eq!(names(&filter.walked(&tips)), ["feat"]);
        filter.toggle_solo("feat");
        assert_eq!(filter.solo, None);

        // A solo branch that is gone shows everything.
        filter.toggle_solo("gone");
        assert_eq!(filter.walked(&tips), tips);
    }
}
