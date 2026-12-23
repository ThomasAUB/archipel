//! Progress of the Git hooks a command runs (`pre-commit`, `commit-msg`…).

/// Where a hook, or a step of it, stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookState {
    /// Running now.
    Running,
    /// Ended well.
    Passed,
    /// Refused the operation.
    Failed,
    /// Had nothing to do.
    Skipped,
}

/// A check run by a hook, when the hook names them (the pre-commit
/// framework does).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HookStep {
    /// Its name, e.g. "trim trailing whitespace".
    pub name: String,
    /// Where it stands.
    pub state: HookState,
}

/// A hook started by Git.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HookRun {
    /// Its Git name, e.g. "pre-commit".
    pub name: String,
    /// Where it stands.
    pub state: HookState,
    /// Its checks, in the order they ran.
    pub steps: Vec<HookStep>,
}

/// The hooks a Git command has run so far.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HookProgress {
    /// The hooks started, in order.
    pub hooks: Vec<HookRun>,
    /// What they printed besides their steps, the last lines only.
    pub output: Vec<String>,
    /// The Git command has ended: no other hook will start.
    pub ended: bool,
}

impl HookProgress {
    /// Whether a hook failed.
    #[must_use]
    pub fn failed(&self) -> bool {
        self.hooks.iter().any(|h| h.state == HookState::Failed)
    }

    /// Whether a hook is running.
    #[must_use]
    pub fn running(&self) -> bool {
        self.hooks.iter().any(|h| h.state == HookState::Running)
    }
}
