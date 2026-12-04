//! The Conventional Commits helper of the staging panel's commit box
//! (spec §5): type chips setting the `type(scope)!: ` header, scope
//! suggestions, and a lint line under the box that only warns. A toggle
//! beside them (shown even while the helper is hidden) shows or hides it
//! in this repo: it starts as the project's `conventional_commits` says,
//! and a click is a personal choice kept in the UI state, never written
//! to the project file.
//!
//! The repo's recent commits tell whether it follows the convention
//! (`conventional_commits = "auto"`), which scopes it uses and with which
//! files; they are read off the UI thread when `HEAD` moves and cached per
//! repo.

use std::collections::HashMap;
use std::ops::ControlFlow;
use std::sync::{Arc, LazyLock, Mutex};

use archipel_app::Command;
use archipel_app::message::{
    self, Lint, ScopeHistory, clear_type, conventional_enabled, conventional_types,
    follows_convention, parse_header, set_emoji, set_scope, set_type, suggest_scopes,
    toggle_breaking, type_emoji,
};
use archipel_model::changes::FileChange;
use archipel_model::diff::NumStat;
use archipel_model::ports::ChurnReader;
use archipel_model::project::ConventionalCommits;
use archipel_model::{CancelToken, Oid, RepoPath};
use archipel_theme::ColorToken as T;
use gpui_kit::component::input::Position;
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, Context, SharedString, Window, div};

use crate::staging::Staging;
use crate::theme::color;
use crate::widgets::{TextTooltip, chip};

/// Recent commits read to detect the convention and the scopes in use.
const RECENT: usize = 100;

/// Scope chips offered at most.
const MAX_SCOPES: usize = 6;

/// A recent commit: its subject and the files it changed.
type Commit = (String, Vec<String>);

/// Recent commits of each repo (newest first), with the `HEAD` they were
/// read at.
type Recent = (Head, Arc<Vec<Commit>>);
static CACHE: LazyLock<Mutex<HashMap<RepoPath, Recent>>> = LazyLock::new(Mutex::default);

/// The commit `HEAD` resolves to (`None` when unborn).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Head(Option<Oid>);

/// The helper's state, held by the staging [`Panel`](crate::staging::Panel).
#[derive(Default)]
pub struct Conventional {
    /// The project's `conventional_commits`.
    mode: ConventionalCommits,
    /// The project's types.
    types: Vec<String>,
    /// The project's `conventional_emoji`: the chips show the emoji of
    /// their type and put it in the message.
    emoji: bool,
    /// The user's choice to show or hide the helper in this repo (`None`:
    /// as the project says).
    overridden: Option<bool>,
    /// Folder name of the repo (its main worktree's for a linked one).
    repo_name: String,
    /// The `HEAD` the history is being or was read at (`None`: not yet).
    reading: Option<Head>,
    /// Most recent commits follow the convention.
    detected: bool,
    /// Scopes used in the recent commits and the files they went with.
    scopes: ScopeHistory,
    /// The staged file with the most changed lines, read with the changes.
    most_changed: Option<String>,
}

impl Conventional {
    /// Whether the chips and the lint show.
    pub fn enabled(&self) -> bool {
        self.overridden.unwrap_or_else(|| self.default_enabled())
    }

    /// Whether they show as the project says (the toggle's default).
    fn default_enabled(&self) -> bool {
        conventional_enabled(self.mode, self.detected)
    }

    /// Keeps the staged file with the most changed lines (see
    /// [`most_changed`]).
    pub fn set_most_changed(&mut self, path: Option<String>) {
        self.most_changed = path;
    }

    fn learn(&mut self, commits: &[Commit]) {
        let subjects: Vec<&str> = commits.iter().map(|(s, _)| s.as_str()).collect();
        self.detected = follows_convention(&subjects, &self.types);
        self.scopes = ScopeHistory::new(commits);
    }
}

/// Takes the project settings again and reads the repo's recent history
/// when `HEAD` moved since it was read (the summary was refreshed).
pub fn refresh<V: Staging>(v: &mut V, cx: &mut Context<V>) {
    let core = v.core().clone();
    let path = v.repo_path().clone();
    let settings = core
        .project()
        .map(|(_, def)| def.settings)
        .unwrap_or_default();
    let repo_name = core
        .row(path.id())
        .and_then(|r| r.worktree.map(|w| w.main_name))
        .unwrap_or_else(|| path.name());
    let head = Head(v.panel().summary().and_then(|s| s.head_oid));
    let c = &mut v.panel().conventional;
    let types = conventional_types(&settings);
    if c.mode != settings.conventional_commits || c.types != types {
        c.mode = settings.conventional_commits;
        c.types = types;
        c.reading = None; // the detection depends on the types
        cx.notify();
    }
    if c.emoji != settings.conventional_emoji {
        c.emoji = settings.conventional_emoji;
        cx.notify();
    }
    c.repo_name = repo_name;
    let overridden = core.conventional_override(path.id());
    if c.overridden != overridden {
        c.overridden = overridden;
        cx.notify();
    }
    // Off and not shown anyway: the history is not needed. Shown, it gives
    // the scopes to suggest.
    let unused = c.mode == ConventionalCommits::Off && overridden != Some(true);
    if unused || c.reading == Some(head) {
        return;
    }
    c.reading = Some(head);
    let cached = CACHE
        .lock()
        .ok()
        .and_then(|m| m.get(&path).cloned())
        .filter(|(at, _)| *at == head);
    if let Some((_, commits)) = cached {
        c.learn(&commits);
        cx.notify();
        return;
    }
    let history = core.churn_reader();
    let task = cx.background_spawn(async move {
        let commits = recent_commits(history.as_ref(), &path);
        if let Ok(mut m) = CACHE.lock() {
            m.insert(path, (head, commits.clone()));
        }
        commits
    });
    cx.spawn(async move |this, cx| {
        let commits = task.await;
        let _ = this.update(cx, |v: &mut V, cx| {
            let c = &mut v.panel().conventional;
            // HEAD moved again meanwhile: a newer read is on its way.
            if c.reading == Some(head) {
                c.learn(&commits);
                cx.notify();
            }
        });
    })
    .detach();
}

/// The [`RECENT`] newest commits of `HEAD`'s history, newest first, with
/// the files they changed (none when it cannot be read): one `git log`.
fn recent_commits(history: &dyn ChurnReader, path: &RepoPath) -> Arc<Vec<Commit>> {
    let mut commits = Vec::with_capacity(RECENT);
    let walked = history.walk_records(
        path,
        "HEAD",
        &mut |record| {
            let files = record.files.into_iter().map(|f| f.path).collect();
            commits.push((record.subject, files));
            if commits.len() < RECENT {
                ControlFlow::Continue(())
            } else {
                ControlFlow::Break(())
            }
        },
        &CancelToken::new(),
    );
    if let Err(e) = walked {
        tracing::debug!(error = %e, "recent commits not read");
        commits.clear();
    }
    Arc::new(commits)
}

/// The file of `files` with the most lines added and removed, the first
/// of them on a tie; `None` when none has a changed line (binary files
/// count none).
pub fn most_changed(files: Vec<NumStat>) -> Option<String> {
    let mut best: Option<(u64, String)> = None;
    for f in files {
        let lines = u64::from(f.added.unwrap_or(0)) + u64::from(f.removed.unwrap_or(0));
        if lines > 0 && best.as_ref().is_none_or(|(n, _)| lines > *n) {
            best = Some((lines, f.path));
        }
    }
    best.map(|(_, p)| p)
}

/// Replaces the subject line of the commit message with `edit` of it
/// (undoable), the caret at its end, so the description can be typed next.
fn edit_message<V: Staging>(
    v: &mut V,
    window: &mut Window,
    cx: &mut Context<V>,
    edit: impl FnOnce(&str) -> String,
) {
    let subject = v.panel().subject().clone();
    let edited = edit(&subject.read(cx).value());
    let text = edited.lines().next().unwrap_or_default().to_owned();
    let column = text.chars().count();
    subject.update(cx, |m, cx| {
        m.replace_all(text, window, cx);
        #[allow(clippy::cast_possible_truncation)] // a subject line
        m.set_cursor_position(Position::new(0, column as u32), window, cx);
    });
    cx.notify();
}

/// The toggle showing or hiding the helper in this repo. It starts as the
/// project's `conventional_commits` says; a click is the user's own choice,
/// dropped when it comes back to what the project says.
fn toggle_chip<V: Staging>(v: &mut V, cx: &mut Context<V>) -> AnyElement {
    let c = &v.panel().conventional;
    let shown = c.enabled();
    let default = c.default_enabled();
    let project = match c.mode {
        ConventionalCommits::Auto if c.detected => {
            "Project default (auto): shown, recent commits follow the convention"
        }
        ConventionalCommits::Auto => {
            "Project default (auto): hidden, recent commits do not follow the convention"
        }
        ConventionalCommits::On => "Project default: shown",
        ConventionalCommits::Off => "Project default: hidden",
    };
    let mut tip = vec![
        "Conventional Commits helper (type chips, scopes, lint)".to_owned(),
        project.to_owned(),
    ];
    if c.overridden.is_some() {
        tip.push(format!(
            "{} here by your choice",
            if shown { "Shown" } else { "Hidden" }
        ));
    }
    let repo = v.repo_path().id();
    chip("cc-toggle", "Conventional Commits", shown, cx)
        .tooltip(move |_, cx| TextTooltip::view(&tip, cx))
        .on_click(cx.listener(move |v: &mut V, _, _, cx| {
            let shown = !shown;
            let choice = (shown != default).then_some(shown);
            let command = Command::SetConventionalOverride(repo, choice);
            if let Err(e) = v.core().dispatch(command) {
                v.report(e.to_string(), cx);
            }
            refresh(v, cx);
            cx.notify();
        }))
        .into_any_element()
}

/// The chip of type `kind` (`active`: the subject's), labelled with the
/// type's emoji when `emoji`: a click sets the type (and its emoji), or
/// removes it from the active one.
fn type_chip<V: Staging>(kind: &str, active: bool, emoji: bool, cx: &mut Context<V>) -> AnyElement {
    let label = match type_emoji(kind).filter(|_| emoji) {
        Some(e) => format!("{e} {kind}"),
        None => kind.to_owned(),
    };
    let ty = kind.to_owned();
    chip(
        SharedString::from(format!("cc-type-{kind}")),
        label,
        active,
        cx,
    )
    .on_click(cx.listener(move |v: &mut V, _, window, cx| {
        edit_message(v, window, cx, |m| {
            if active {
                clear_type(&set_emoji(m, false))
            } else if emoji {
                set_emoji(&set_type(m, &ty), true)
            } else {
                set_type(m, &ty)
            }
        });
    }))
    .into_any_element()
}

/// The chip row above the commit message: the types, `!` and the scopes
/// suggested once a type is set, the toggle at the end. Only the toggle
/// while the helper is hidden.
pub fn render_chips<V: Staging>(v: &mut V, cx: &mut Context<V>) -> AnyElement {
    let mode = toggle_chip(v, cx);
    if !v.panel().conventional.enabled() {
        return div().flex().justify_end().child(mode).into_any_element();
    }
    let text = v.panel().subject().read(cx).value().to_string();
    // The staged files, else every change: the scopes of the commit to be.
    let changes = v.changes();
    let any_staged = changes.iter().any(FileChange::is_staged);
    let commit_paths: Vec<String> = changes
        .iter()
        .filter(|c| !any_staged || c.is_staged())
        .map(|c| c.path.clone())
        .collect();
    let c = &v.panel().conventional;
    let header = parse_header(&text);
    let kind = header.map(|h| h.kind);
    let mut types: Vec<AnyElement> = c
        .types
        .iter()
        .map(|t| type_chip(t, kind == Some(t.as_str()), c.emoji, cx))
        .collect();
    let mut scopes = Vec::new();
    if let Some(h) = header {
        types.push(
            chip("cc-breaking", "!", h.breaking, cx)
                .on_click(cx.listener(|v: &mut V, _, window, cx| {
                    edit_message(v, window, cx, toggle_breaking);
                }))
                .into_any_element(),
        );
        // Read with the changes: only while some are staged.
        let most_changed = c
            .most_changed
            .as_deref()
            .filter(|p| any_staged && commit_paths.iter().any(|c| c == p));
        let mut offered = suggest_scopes(
            &commit_paths,
            most_changed,
            h.kind,
            &c.repo_name,
            &c.scopes,
            MAX_SCOPES,
        );
        let typed_scope = h.scope.map(str::trim).filter(|s| !s.is_empty());
        if let Some(s) = typed_scope {
            // The typed scope, in its own case, in place of the suggestion.
            match offered.iter().position(|o| o.eq_ignore_ascii_case(s)) {
                Some(at) => s.clone_into(&mut offered[at]),
                None => offered.insert(0, s.to_owned()),
            }
        }
        scopes = offered
            .into_iter()
            .map(|s| {
                let active = typed_scope == Some(s.as_str());
                let label = format!("({s})");
                chip(
                    SharedString::from(format!("cc-scope-{s}")),
                    label,
                    active,
                    cx,
                )
                .on_click(cx.listener(move |v: &mut V, _, window, cx| {
                    let scope = (!active).then(|| s.clone());
                    edit_message(v, window, cx, |m| set_scope(m, scope.as_deref()));
                }))
                .into_any_element()
            })
            .collect();
    }
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .flex()
                .items_start()
                .justify_between()
                .gap_1()
                .child(div().flex().flex_wrap().gap_1().children(types))
                .child(mode),
        )
        .when(!scopes.is_empty(), |d| {
            d.child(div().flex().flex_wrap().gap_1().children(scopes))
        })
        .into_any_element()
}

/// The muted line under the commit message listing the rules it breaks;
/// `None` while the helper is hidden or the message is fine.
pub fn render_lint<V: Staging>(v: &mut V, cx: &mut Context<V>) -> Option<AnyElement> {
    if !v.panel().conventional.enabled() {
        return None;
    }
    let text = v.panel().message(cx);
    let warnings = message::lint(&text, &v.panel().conventional.types);
    if warnings.is_empty() {
        return None;
    }
    let line = warnings
        .iter()
        .map(Lint::to_string)
        .collect::<Vec<_>>()
        .join(" · ");
    Some(
        div()
            .text_xs()
            .text_color(color(cx, T::FgMuted))
            .child(format!("⚠ {line}"))
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stat(path: &str, added: Option<u32>, removed: Option<u32>) -> NumStat {
        NumStat {
            path: path.to_owned(),
            added,
            removed,
        }
    }

    #[test]
    fn the_most_changed_file_counts_added_and_removed_lines() {
        let files = vec![
            stat("a.rs", Some(3), Some(1)),
            stat("logo.png", None, None),
            stat("b.rs", Some(1), Some(3)),
            stat("c.rs", Some(0), Some(5)),
        ];
        assert_eq!(most_changed(files).as_deref(), Some("c.rs"));
        // The first on a tie; none without a changed line.
        let tie = vec![stat("a.rs", Some(2), None), stat("b.rs", Some(2), None)];
        assert_eq!(most_changed(tie).as_deref(), Some("a.rs"));
        assert_eq!(most_changed(vec![stat("logo.png", None, None)]), None);
    }
}
