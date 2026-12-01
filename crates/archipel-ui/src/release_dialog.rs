//! The New release dialog (issue #142): one row per repo with its latest
//! release, unreleased commits and the version to release (suggested from
//! the commits, editable, or bumped with a chip); the selected repo's tag,
//! version bump, commit message and release notes (editable). Release
//! commits the bump, tags, pushes and creates the forge releases, then the
//! dialog lists how each repo went.

use std::collections::HashMap;
use std::sync::Arc;

use archipel_app::release::{Bump, FIRST_VERSION, Version};
use archipel_app::{
    App as Core, ReleaseCandidate, ReleaseOutcome, ReleasePlan, ReleasePreview, release_summary,
};
use archipel_model::RepoId;
use archipel_model::release::BumpRule;
use archipel_ops::PushState;
use archipel_theme::ColorToken as T;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::prelude::*;
use gpui_kit::{
    Context, Entity, EventEmitter, KeyDownEvent, SharedString, Subscription, Window, div, px,
};

use crate::markdown_view::MarkdownDoc;
use crate::theme::{color, mono_font};
use crate::widgets::{
    button, check, check_box, chip, dialog_frame, field, list_row, primary_button, section,
};

/// What the dialog reports to the workspace.
pub enum ReleaseEvent {
    /// Closed (cancelled or done).
    Closed,
}

/// One repo of the dialog.
struct Row {
    candidate: ReleaseCandidate,
    checked: bool,
    version: Entity<InputState>,
    /// The preview of the version typed: `None` while it loads.
    preview: Option<Result<ReleasePreview, String>>,
    /// Number of the latest preview asked, so an older answer is dropped.
    asked: u64,
}

impl Row {
    fn parsed(&self, cx: &gpui_kit::App) -> Option<Version> {
        Version::parse(self.version.read(cx).value().trim())
    }

    /// Why the row cannot be released as it stands.
    fn problem(&self, cx: &gpui_kit::App) -> Option<String> {
        if let Some(why) = &self.candidate.blocked {
            return Some(why.clone());
        }
        let Some(version) = self.parsed(cx) else {
            return Some("not a version (1.2.3)".into());
        };
        if let Some((tag, latest)) = &self.candidate.latest
            && version <= *latest
        {
            return Some(format!("not above {tag}"));
        }
        match &self.preview {
            None => Some("preparing…".into()),
            Some(Err(e)) => Some(e.clone()),
            Some(Ok(_)) => None,
        }
    }
}

/// The New release dialog.
pub struct ReleaseDialog {
    core: Arc<Core>,
    /// `None` while the repos are read; `Err` when they cannot be.
    rows: Option<Result<Vec<Row>, String>>,
    selected: usize,
    notes: Entity<TextareaState>,
    /// The notes rendered, while "Preview" is on.
    notes_preview: Option<MarkdownDoc>,
    push: bool,
    forge: bool,
    busy: bool,
    error: Option<String>,
    outcomes: Option<Vec<ReleaseOutcome>>,
    subs: Vec<Subscription>,
}

impl EventEmitter<ReleaseEvent> for ReleaseDialog {}

impl ReleaseDialog {
    /// The dialog for `ids` (all repos when empty).
    pub fn new(
        core: Arc<Core>,
        ids: Vec<RepoId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let notes = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(8)
                .placeholder("Release notes (Markdown)")
        });
        let notes_sub = cx.subscribe_in(&notes, window, |d: &mut Self, n, e, _, cx| {
            if let InputEvent::Change = e {
                let text = n.read(cx).value().to_string();
                if let Some(Ok(rows)) = &mut d.rows
                    && let Some(Some(Ok(p))) = rows.get_mut(d.selected).map(|r| r.preview.as_mut())
                {
                    p.notes = text;
                }
            }
        });
        let dialog = Self {
            core,
            rows: None,
            selected: 0,
            notes,
            notes_preview: None,
            push: true,
            forge: true,
            busy: false,
            error: None,
            outcomes: None,
            subs: vec![notes_sub],
        };
        dialog.load(ids, window, cx);
        dialog
    }

    fn load(&self, ids: Vec<RepoId>, window: &mut Window, cx: &mut Context<Self>) {
        let core = self.core.clone();
        let handle = self
            .core
            .scheduler()
            .runtime()
            .spawn(async move { core.release_candidates(&ids).await });
        cx.spawn_in(window, async move |this, cx| {
            let result = handle.await;
            let _ = this.update_in(cx, |d, window, cx| {
                match result {
                    Ok(Ok(candidates)) => {
                        let rows = candidates
                            .into_iter()
                            .map(|c| d.row(c, window, cx))
                            .collect::<Vec<_>>();
                        d.selected = rows.iter().position(|r| r.checked).unwrap_or(0);
                        d.rows = Some(Ok(rows));
                        for i in 0..d.rows_len() {
                            d.refresh_preview(i, window, cx);
                        }
                    }
                    Ok(Err(e)) => d.rows = Some(Err(e.to_string())),
                    Err(e) => d.rows = Some(Err(e.to_string())),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn rows_len(&self) -> usize {
        match &self.rows {
            Some(Ok(rows)) => rows.len(),
            _ => 0,
        }
    }

    fn row(
        &mut self,
        candidate: ReleaseCandidate,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Row {
        let suggested = candidate.suggested.version.to_string();
        let version = cx.new(|cx| InputState::new(window, cx).default_value(suggested));
        let repo = candidate.repo;
        self.subs.push(
            cx.subscribe_in(&version, window, move |d: &mut Self, _, e, window, cx| {
                if let InputEvent::Change = e
                    && let Some(i) = d.index_of(repo)
                {
                    d.refresh_preview(i, window, cx);
                }
            }),
        );
        let checked = candidate.blocked.is_none() && candidate.has_changes();
        Row {
            candidate,
            checked,
            version,
            preview: None,
            asked: 0,
        }
    }

    fn index_of(&self, repo: RepoId) -> Option<usize> {
        match &self.rows {
            Some(Ok(rows)) => rows.iter().position(|r| r.candidate.repo == repo),
            _ => None,
        }
    }

    /// Prepares the tag, notes and bump of row `i` at its version.
    fn refresh_preview(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Ok(rows)) = &mut self.rows else {
            return;
        };
        let Some(row) = rows.get_mut(i) else {
            return;
        };
        row.asked += 1;
        let asked = row.asked;
        let Some(version) = row.parsed(cx) else {
            row.preview = Some(Err("not a version (1.2.3)".into()));
            cx.notify();
            return;
        };
        row.preview = None;
        let (core, candidate) = (self.core.clone(), row.candidate.clone());
        let repo = candidate.repo;
        let handle = self
            .core
            .scheduler()
            .runtime()
            .spawn(async move { core.release_preview(&candidate, &version).await });
        cx.spawn_in(window, async move |this, cx| {
            let result = handle.await;
            let _ = this.update_in(cx, |d, window, cx| {
                let Some(i) = d.index_of(repo) else {
                    return;
                };
                let selected = d.selected == i;
                let Some(Ok(rows)) = &mut d.rows else {
                    return;
                };
                let row = &mut rows[i];
                if row.asked != asked {
                    return;
                }
                row.preview = Some(match result {
                    Ok(Ok(p)) => Ok(p),
                    Ok(Err(e)) => Err(e.to_string()),
                    Err(e) => Err(e.to_string()),
                });
                if selected {
                    d.notes_preview = None;
                    d.show_notes(window, cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Puts the selected row's notes in the notes box.
    fn show_notes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = match &self.rows {
            Some(Ok(rows)) => match rows.get(self.selected).and_then(|r| r.preview.as_ref()) {
                Some(Ok(p)) => p.notes.clone(),
                _ => String::new(),
            },
            _ => String::new(),
        };
        self.notes.update(cx, |n, cx| n.set_value(text, window, cx));
    }

    fn select(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.selected = i;
        self.notes_preview = None;
        self.show_notes(window, cx);
        cx.notify();
    }

    /// Sets row `i`'s version to its latest release bumped by `bump`.
    fn bump(&mut self, i: usize, bump: Bump, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Ok(rows)) = &self.rows else {
            return;
        };
        let Some(row) = rows.get(i) else {
            return;
        };
        let version = row
            .candidate
            .latest
            .as_ref()
            .map_or(FIRST_VERSION, |(_, v)| v.bump(bump));
        row.version
            .update(cx, |v, cx| v.set_value(version.to_string(), window, cx));
        // `set_value` emits no `InputEvent::Change`, so the subscription
        // that refreshes the preview on typing does not fire.
        self.refresh_preview(i, window, cx);
    }

    fn release(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(Ok(rows)) = &self.rows else {
            return;
        };
        let mut plans = Vec::new();
        let mut learned: Vec<BumpRule> = Vec::new();
        let mut message = None;
        for row in rows.iter().filter(|r| r.checked) {
            if let Some(why) = row.problem(cx) {
                self.error = Some(format!("{}: {why}", row.candidate.name));
                cx.notify();
                return;
            }
            let (Some(version), Some(Ok(preview))) = (row.parsed(cx), row.preview.clone()) else {
                continue;
            };
            if row.candidate.learned_from.is_some() {
                for rule in &row.candidate.rules {
                    if !learned.contains(rule) {
                        learned.push(rule.clone());
                    }
                }
                message.get_or_insert_with(|| row.candidate.commit_message.clone());
            }
            let push = self.push && row.candidate.has_upstream;
            plans.push(ReleasePlan {
                repo: row.candidate.repo,
                version,
                preview,
                push,
                forge: (push && self.forge)
                    .then(|| row.candidate.forge.clone().ok())
                    .flatten(),
            });
        }
        if plans.is_empty() {
            self.error = Some("Tick the repositories to release".into());
            cx.notify();
            return;
        }
        let learned = message.map(|m| (learned, m));
        self.busy = true;
        self.error = None;
        cx.notify();
        let core = self.core.clone();
        let handle = self
            .core
            .scheduler()
            .runtime()
            .spawn(async move { core.release(plans, learned).await });
        cx.spawn_in(window, async move |this, cx| {
            let result = handle.await;
            let _ = this.update(cx, |d, cx| {
                d.busy = false;
                match result {
                    Ok(Ok(outcomes)) => d.outcomes = Some(outcomes),
                    Ok(Err(e)) => d.error = Some(e.to_string()),
                    Err(e) => d.error = Some(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn render_rows(&self, rows: &[Row], cx: &mut Context<Self>) -> Vec<gpui_kit::AnyElement> {
        rows.iter()
            .enumerate()
            .map(|(i, row)| {
                let c = &row.candidate;
                let latest = c
                    .latest
                    .as_ref()
                    .map_or_else(|| "no release yet".to_owned(), |(t, _)| t.clone());
                let commits = match (c.commits.len(), c.truncated) {
                    (0, _) => "no new commit".to_owned(),
                    (1, _) => "1 commit".to_owned(),
                    (n, false) => format!("{n} commits"),
                    (n, true) => format!("{n}+ commits"),
                };
                let (status, tone) = match row.problem(cx) {
                    Some(why) if row.checked => (why, T::StatusWarning),
                    Some(why) => (why, T::FgMuted),
                    None => (commits, T::FgMuted),
                };
                let chips = [
                    (Bump::Patch, "patch"),
                    (Bump::Minor, "minor"),
                    (Bump::Major, "major"),
                ]
                .into_iter()
                .map(|(b, label)| {
                    chip(
                        SharedString::from(format!("rel-bump-{i}-{label}")),
                        label,
                        false,
                        cx,
                    )
                    .on_click(cx.listener(move |d, _, window, cx| d.bump(i, b, window, cx)))
                });
                list_row(("rel-row", i), i == self.selected, cx)
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .on_click(cx.listener(move |d, _, window, cx| d.select(i, window, cx)))
                    .child(
                        div()
                            .id(("rel-check", i))
                            .child(check_box(row.checked, cx))
                            .on_click(cx.listener(move |d, _, _, cx| {
                                cx.stop_propagation();
                                if let Some(Ok(rows)) = &mut d.rows {
                                    rows[i].checked = !rows[i].checked;
                                }
                                cx.notify();
                            })),
                    )
                    .child(div().w(px(140.0)).truncate().child(c.name.clone()))
                    .child(
                        div()
                            .w(px(110.0))
                            .truncate()
                            .text_color(color(cx, T::FgMuted))
                            .child(format!("{latest} →")),
                    )
                    .child(div().w(px(90.0)).child(Input::new(&row.version)))
                    .child(div().flex().gap_1().children(chips))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(color(cx, tone))
                            .child(status),
                    )
                    .into_any_element()
            })
            .collect()
    }

    /// Tag, checks, bump (its diff), commit message, forge and notes of
    /// the selected row.
    fn render_detail(&self, row: &Row, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let c = &row.candidate;
        let muted = color(cx, T::FgMuted);
        let warn = color(cx, T::StatusWarning);
        let out = div().flex().flex_col().gap_2();
        let p = match &row.preview {
            None => {
                return out
                    .child(div().text_color(muted).child("Preparing…"))
                    .into_any_element();
            }
            Some(Err(e)) => {
                return out
                    .child(div().text_color(color(cx, T::StatusError)).child(e.clone()))
                    .into_any_element();
            }
            Some(Ok(p)) => p,
        };
        let mut out = out.child(field("Tag", div().child(p.tag.clone()), cx));
        let mut checks: Vec<String> = c.warnings.clone();
        if !c.has_upstream {
            checks.push("The branch has no upstream: released locally, not pushed".into());
        }
        if !checks.is_empty() {
            out = out.child(field(
                "Check",
                div()
                    .flex()
                    .flex_col()
                    .text_color(warn)
                    .children(checks.into_iter().map(|w| div().child(w))),
                cx,
            ));
        }
        out = out.child(field("Bump", Self::render_bump(c, p, cx), cx));
        if !p.bump.edits.is_empty() {
            out = out.child(field("Commit", div().child(p.commit_message.clone()), cx));
        }
        let forge = match &c.forge {
            Ok(f) => format!("{} on {}", f.path, f.account.host),
            Err(e) => e.clone(),
        };
        out = out.child(field("Forge", div().text_color(muted).child(forge), cx));
        let preview_chip = chip(
            "rel-notes-preview",
            "Preview",
            self.notes_preview.is_some(),
            cx,
        )
        .on_click(cx.listener(|d, _, _, cx| d.toggle_notes_preview(cx)));
        out = out.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .text_color(muted)
                        .child("Release notes (Markdown)"),
                )
                .child(preview_chip),
        );
        match &self.notes_preview {
            Some(doc) => out
                .child(
                    div()
                        .h(px(220.0))
                        .flex()
                        .border_1()
                        .border_color(color(cx, T::Border))
                        .child(doc.render(|_, _, _| {})),
                )
                .into_any_element(),
            None => out.child(Textarea::new(&self.notes)).into_any_element(),
        }
    }

    /// The bump of the selected row: each file's changed lines, the
    /// template changes no rule covers, the old version left elsewhere.
    fn render_bump(
        c: &ReleaseCandidate,
        p: &ReleasePreview,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let muted = color(cx, T::FgMuted);
        let warn = color(cx, T::StatusWarning);
        if c.rules.is_empty() {
            return div()
                .text_color(muted)
                .child(if c.latest.is_some() {
                    "No bump rules: tag only (no past bump commit to learn from; \
                     \"Use as release template\" on a commit sets them)"
                } else {
                    "First release: tag only"
                })
                .into_any_element();
        }
        let removed = color(cx, T::DiffDelFg);
        let added = color(cx, T::DiffAddFg);
        let mono = mono_font(cx);
        let mut out = div().flex().flex_col().gap_1();
        if p.bump.edits.is_empty() {
            out = out.child(div().text_color(warn).child("No file changes"));
        }
        for (edit, lines) in p.bump.edits.iter().zip(&p.bump.lines) {
            let diff = lines.iter().flat_map(|l| {
                let old = l.old.as_ref().map(|o| {
                    div()
                        .text_color(removed)
                        .child(format!("{:>5} - {o}", l.line))
                });
                let new = div()
                    .text_color(added)
                    .child(format!("{:>5} + {}", l.line, l.new));
                old.into_iter().chain(std::iter::once(new))
            });
            out = out.child(div().child(edit.path.clone())).child(
                div()
                    .font_family(mono.clone())
                    .text_xs()
                    .flex()
                    .flex_col()
                    .children(diff),
            );
        }
        if !p.bump.unchanged.is_empty() {
            out = out.child(
                div()
                    .text_color(warn)
                    .child(format!("Unchanged: {}", p.bump.unchanged.join(", "))),
            );
        }
        if !p.bump.unreadable.is_empty() {
            out = out.child(div().text_color(muted).child(format!(
                "Not in this repo: {}",
                p.bump.unreadable.join(", ")
            )));
        }
        if !p.leftovers.is_empty() {
            out = out.child(
                div()
                    .text_color(warn)
                    .child("The old version is still written here (no rule covers these files):"),
            );
            out =
                out.child(
                    div()
                        .font_family(mono.clone())
                        .text_xs()
                        .flex()
                        .flex_col()
                        .children(p.leftovers.iter().map(|(path, l)| {
                            div().child(format!("{path}:{}  {}", l.line, l.text))
                        })),
                );
        }
        if let Some(from) = &c.learned_from {
            out = out.child(div().text_color(muted).child(format!(
                "Rules learned from {from}, saved to the project on release"
            )));
        }
        out = out.children(Self::render_unmatched(c, cx));
        out.into_any_element()
    }

    /// The template changes no rule covers, for the user to decide.
    fn render_unmatched(c: &ReleaseCandidate, cx: &mut Context<Self>) -> Option<gpui_kit::Div> {
        if c.unmatched.is_empty() {
            return None;
        }
        let muted = color(cx, T::FgMuted);
        let warn = color(cx, T::StatusWarning);
        let removed = color(cx, T::DiffDelFg);
        let added = color(cx, T::DiffAddFg);
        let mono = mono_font(cx);
        let mut out = div().flex().flex_col().gap_1();
        out = out.child(
            div()
                .text_color(warn)
                .child("Changes of the template no rule covers, left as they are:"),
        );
        for u in &c.unmatched {
            let lines = u
                .removed
                .iter()
                .map(|l| div().text_color(removed).child(format!("- {l}")))
                .chain(
                    u.added
                        .iter()
                        .map(|l| div().text_color(added).child(format!("+ {l}"))),
                );
            out = out.child(div().child(u.file.clone())).child(
                div()
                    .font_family(mono.clone())
                    .text_xs()
                    .flex()
                    .flex_col()
                    .children(lines),
            );
        }
        out = out.child(div().text_color(muted).child(
            "Add a rule for them in archipel.toml ([[settings.release_bump]]) to bump them too",
        ));
        Some(out)
    }

    /// Shows the selected row's notes rendered, or back as text to edit.
    fn toggle_notes_preview(&mut self, cx: &mut Context<Self>) {
        if self.notes_preview.take().is_none() {
            let text = self.notes.read(cx).value().to_string();
            self.notes_preview = Some(MarkdownDoc::new(text, HashMap::new(), cx));
        }
        cx.notify();
    }

    /// Takes up the releases whose push or forge release failed.
    fn retry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(outcomes) = &self.outcomes else {
            return;
        };
        let todo: Vec<(usize, ReleaseOutcome)> = outcomes
            .iter()
            .enumerate()
            .filter(|(_, o)| o.can_retry())
            .map(|(i, o)| (i, o.clone()))
            .collect();
        if todo.is_empty() {
            return;
        }
        self.busy = true;
        cx.notify();
        let core = self.core.clone();
        let handle = self.core.scheduler().runtime().spawn(async move {
            let mut done = Vec::new();
            for (i, o) in todo {
                done.push((i, core.retry_release(o).await));
            }
            done
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = handle.await;
            let _ = this.update(cx, |d, cx| {
                d.busy = false;
                match result {
                    Ok(done) => {
                        if let Some(outcomes) = &mut d.outcomes {
                            for (i, o) in done {
                                outcomes[i] = o;
                            }
                        }
                    }
                    Err(e) => d.error = Some(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// One block per repo: what was committed, tagged, pushed and
    /// published, each failed step in its tone.
    fn render_outcomes(
        outcomes: &[ReleaseOutcome],
        cx: &mut Context<Self>,
    ) -> Vec<gpui_kit::AnyElement> {
        outcomes
            .iter()
            .enumerate()
            .map(|(i, o)| {
                let line = |text: String, tone: T| {
                    div()
                        .pl_4()
                        .text_color(color(cx, tone))
                        .child(text)
                        .into_any_element()
                };
                let (head_tone, mut steps): (T, Vec<gpui_kit::AnyElement>) = match &o.result {
                    Err(e) => (
                        T::StatusError,
                        vec![
                            line(format!("Not released: {e}"), T::StatusError),
                            line(
                                "Nothing was changed: fix it, then New release… again".into(),
                                T::FgMuted,
                            ),
                        ],
                    ),
                    Ok(r) => {
                        let mut steps = vec![match r.bump {
                            Some(oid) => line(
                                format!("Version bump committed ({})", oid.short(8)),
                                T::FgDefault,
                            ),
                            None => line("No version bump (tag only)".into(), T::FgMuted),
                        }];
                        steps.push(line(format!("Tagged {}", r.tag), T::FgDefault));
                        steps.push(match &r.push {
                            PushState::Local => line("Not pushed".into(), T::FgMuted),
                            PushState::Pushed(remote) => {
                                line(format!("Pushed to {remote}"), T::FgDefault)
                            }
                            PushState::Failed(e) => {
                                line(format!("Push failed: {e}"), T::StatusWarning)
                            }
                        });
                        match (&o.forge, &o.forge_target) {
                            (Some(Ok(rel)), _) => {
                                let url = rel.url.clone();
                                let what = if rel.draft {
                                    "Draft release created on the forge"
                                } else {
                                    "Release published on the forge"
                                };
                                steps.push(
                                    div()
                                        .pl_4()
                                        .flex()
                                        .gap_2()
                                        .items_center()
                                        .child(what)
                                        .child(button(("rel-open", i), "Open", cx).on_click(
                                            cx.listener(move |_, _, _, cx| cx.open_url(&url)),
                                        ))
                                        .into_any_element(),
                                );
                            }
                            (Some(Err(e)), _) => steps
                                .push(line(format!("Forge release failed: {e}"), T::StatusWarning)),
                            (None, Some(_)) => steps.push(line(
                                "Forge release waits for the push".into(),
                                T::StatusWarning,
                            )),
                            (None, None) => {}
                        }
                        let tone = if o.is_complete() {
                            T::StatusSuccess
                        } else {
                            T::StatusWarning
                        };
                        (tone, steps)
                    }
                };
                let head = div()
                    .flex()
                    .gap_2()
                    .child(div().text_color(color(cx, head_tone)).child(o.name.clone()))
                    .child(div().text_color(color(cx, T::FgMuted)).child(o.tag.clone()))
                    .into_any_element();
                steps.insert(0, head);
                div()
                    .flex()
                    .flex_col()
                    .pb_2()
                    .children(steps)
                    .into_any_element()
            })
            .collect()
    }

    /// The repo rows and the selected repo's detail.
    fn render_body(&self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        match &self.rows {
            None => div()
                .text_color(color(cx, T::FgMuted))
                .child("Reading the repositories…")
                .into_any_element(),
            Some(Err(e)) => div()
                .text_color(color(cx, T::StatusError))
                .child(e.clone())
                .into_any_element(),
            Some(Ok(rows)) => {
                let list = self.render_rows(rows, cx);
                let detail = rows.get(self.selected).map(|r| self.render_detail(r, cx));
                let name = rows
                    .get(self.selected)
                    .map(|r| r.candidate.name.to_uppercase())
                    .unwrap_or_default();
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(section("REPOS · LATEST → VERSION", cx))
                    .child(
                        div()
                            .id("rel-rows")
                            .max_h(px(220.0))
                            .overflow_y_scrollbar()
                            .children(list),
                    )
                    .child(section(name, cx))
                    .child(
                        div()
                            .id("rel-detail")
                            .max_h(px(340.0))
                            .overflow_y_scrollbar()
                            .children(detail),
                    )
                    .into_any_element()
            }
        }
    }

    /// After the release: the summary, a block per repo, Retry and Close.
    fn render_report(
        &self,
        frame: gpui_kit::Stateful<gpui_kit::Div>,
        outcomes: &[ReleaseOutcome],
        cx: &mut Context<Self>,
    ) -> gpui_kit::Stateful<gpui_kit::Div> {
        let lines = Self::render_outcomes(outcomes, cx);
        let summary = release_summary(outcomes);
        let retry = outcomes.iter().any(ReleaseOutcome::can_retry);
        let local = outcomes
            .iter()
            .any(|o| matches!(&o.result, Ok(r) if !matches!(r.push, PushState::Pushed(_))));
        frame
            .child(div().child(summary))
            .child(
                div()
                    .id("rel-result")
                    .max_h(px(440.0))
                    .overflow_y_scrollbar()
                    .children(lines),
            )
            .children(local.then(|| {
                div()
                    .text_color(color(cx, T::FgMuted))
                    .child("A release not pushed can be undone from the operations drawer.")
            }))
            .children(
                self.error
                    .clone()
                    .map(|e| div().text_color(color(cx, T::StatusError)).child(e)),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .when(retry, |d| {
                        d.child(
                            button(
                                "rel-retry",
                                if self.busy {
                                    "Retrying…"
                                } else {
                                    "Retry failed steps"
                                },
                                cx,
                            )
                            .on_click(cx.listener(|d, _, window, cx| d.retry(window, cx))),
                        )
                    })
                    .child(
                        primary_button("rel-close", "Close", cx)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(ReleaseEvent::Closed))),
                    ),
            )
    }
}

impl Render for ReleaseDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(doc) = &mut self.notes_preview {
            doc.prepare(cx);
        }
        let frame = dialog_frame("release", "New release", cx)
            .w(px(820.0))
            .max_h(px(760.0))
            .on_key_down(cx.listener(|_, e: &KeyDownEvent, _, cx| {
                if e.keystroke.key == "escape" {
                    cx.stop_propagation();
                    cx.emit(ReleaseEvent::Closed);
                }
            }));
        if let Some(outcomes) = &self.outcomes {
            return self.render_report(frame, outcomes, cx);
        }
        let body = self.render_body(cx);
        let count = match &self.rows {
            Some(Ok(rows)) => rows.iter().filter(|r| r.checked).count(),
            _ => 0,
        };
        let repos = if count == 1 {
            "1 repo".to_owned()
        } else {
            format!("{count} repos")
        };
        // Says what cannot be undone: the push, and the forge release.
        let label = match (self.busy, self.push, self.forge) {
            (true, _, _) => "Releasing…".to_owned(),
            (false, false, _) => format!("Release {repos} (undoable)"),
            (false, true, false) => format!("Release and push {repos} (push not undoable)"),
            (false, true, true) => {
                format!("Release, push and publish {repos} (not undoable)")
            }
        };
        frame
            .child(body)
            .child(
                div()
                    .flex()
                    .gap_4()
                    .child(
                        check("rel-push", "Push branch and tag", self.push, cx).on_click(
                            cx.listener(|d, _, _, cx| {
                                d.push = !d.push;
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        check(
                            "rel-forge",
                            "Create the forge release",
                            self.forge && self.push,
                            cx,
                        )
                        .on_click(cx.listener(|d, _, _, cx| {
                            d.forge = !d.forge;
                            cx.notify();
                        })),
                    ),
            )
            .children(
                self.error
                    .clone()
                    .map(|e| div().text_color(color(cx, T::StatusError)).child(e)),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        button("rel-cancel", "Cancel", cx)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(ReleaseEvent::Closed))),
                    )
                    .child(
                        primary_button("rel-go", label, cx)
                            .on_click(cx.listener(|d, _, window, cx| d.release(window, cx))),
                    ),
            )
    }
}
