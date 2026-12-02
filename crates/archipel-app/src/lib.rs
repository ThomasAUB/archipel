//! # archipel-app
//!
//! The UI-agnostic application layer: everything the frontend needs, as
//! view-models and commands, with no UI toolkit dependency.
//!
//! * [`App`]: project sessions (paint from cached summaries, background
//!   refresh, file-watcher invalidations, unloading), dashboard state, the
//!   command bus ([`Command`]) and events ([`AppEvent`]).
//! * Extension points (ARCHITECTURE §5), all used by the built-ins:
//!   [`dashboard::DashboardColumn`] / [`dashboard::RepoFilter`],
//!   [`actions::Action`], [`forge::ForgeProvider`],
//!   [`message::TicketPrefixExtractor`] / [`message::MessageTemplate`],
//!   and the [`keymap::Keymap`].
//! * [`forge`]: forge integration (spec §8): the "Pull request" dashboard
//!   column, sign-in, pull requests across repos and clone from an account,
//!   through the forge ports of [`forge::ForgePorts`].
//! * [`forecast`]: the conflict forecast of each row (spec §3): would the
//!   current branch conflict with its upstream or its pull request target.
//! * [`deptree`]: the repo dependency tree view-model (spec §9), with the
//!   [`deptree::DependencySource`] extension point.
//! * [`groups`]: sidebar grouping of repos by category (spec §1).
//! * [`settings`]: loading the settings file.
//! * [`terminal`]: the integrated terminal's shell and tab names; terminals
//!   start through the terminal port of [`Services`].
//!
//! Dependencies: `archipel-model` and the feature crates (`ops`, `project`,
//! `graph`, `stats`, `theme`, `cache` LRUs). Concrete adapters are injected
//! by the composition roots through [`Services`].

// Trait impls returning string literals keep the trait's `&str` signature.
#![allow(clippy::unnecessary_literal_bound)]

pub mod actions;
mod app;
pub mod dashboard;
pub mod deptree;
pub mod forecast;
pub mod forge;
pub mod fuzzy;
pub mod groups;
pub mod keymap;
pub mod message;
pub mod release;
pub mod settings;
pub mod terminal;

pub use actions::{Action, ActionContext, ActionRegistry, Command, CustomCommand};
pub use app::{
    App, AppError, AppEvent, AutoMergeOutcome, CloneOutcome, CloneProtocol, ClosedIssue,
    CreateRepoRequest, DirectoryTarget, Extensions, INITIAL_COMMIT_MESSAGE, InsightsReport,
    IssueTarget, NewSetRequest, PUBLISH_REMOTE, ProjectIcon, ProjectIdentity, ProjectWorktree,
    PublishOutcome, PublishTarget, PullRequestOutcome, PullRequestPlan, PullRequestTarget,
    ReleaseCandidate, ReleaseOutcome, ReleasePlan, ReleasePreview, ReleaseSetup, ReleaseTemplate,
    RepoInsights, RepoIssues, RepoPullRequests, RulesScope, Services, SetMemberPlan,
    SetMemberState, SetRepoInfo, SetReport, TemplateLearned, UpdateInstall, clone_dir_name,
    file_project_id, initials, publish_name, release_summary, split_clone_urls,
};
pub use archipel_stats::{BranchRow, BranchesView, DEFAULT_STALE_BRANCH_DAYS};
/// Repository statistics (issue #93).
pub mod insights {
    pub use archipel_stats::{
        Advice, AdviceLevel, AgingHotspot, AuthorSizes, BigCommit, CommitSizes, Contributor,
        FILE_BUCKETS, HUGE_LINES, Insights, LINE_BUCKETS, MergeLead, OLD_DAYS, RECENT_DAYS,
        RepoWeight, STREAK_MIN, TINY_LINES, TagCadence, TagPoint, TinyStreak, human_bytes,
    };
    pub use archipel_stats::{FolderFilter, FolderNode, FolderState, LanguageShare, RepoLanguages};
}
