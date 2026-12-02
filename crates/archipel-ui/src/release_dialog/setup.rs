//! Set up the version bump (issue #142): in place of the bump of a repo
//! without rules (or on Edit rules…), the rules learned from its past bump
//! commits and the lines of its files holding the version, pre-ticked for
//! the user to confirm, a changelog section, the commit message and where
//! to save them. The release only uses rules saved here (or by hand).

use archipel_app::release::Version;
use archipel_app::release::setup::{SetupLine, rules_from_lines};
use archipel_app::{ReleaseSetup, RulesScope};
use archipel_model::release::{BumpKind, BumpRule};
use archipel_theme::ColorToken as T;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::prelude::*;
use gpui_kit::{Context, Entity, SharedString, Window, div};

use super::{ReleaseDialog, Row};
use crate::theme::{color, mono_font};
use crate::widgets::{button, check_box, chip, primary_button};

/// The setup of a row.
pub(super) enum Setup {
    /// Not shown.
    Closed,
    /// Reading the past bumps and the files.
    Loading,
    /// It could not be read.
    Failed(String),
    /// Shown.
    Open(Box<SetupForm>),
}

/// The setup as the user ticks it.
pub(super) struct SetupForm {
    setup: ReleaseSetup,
    rules_on: Vec<bool>,
    lines: Vec<SetupLine>,
    lines_on: Vec<bool>,
    changelog_on: bool,
    /// The version searched in the files.
    version: Entity<InputState>,
    /// Add file…
    file: Entity<InputState>,
    message: Entity<InputState>,
    scope: RulesScope,
    busy: bool,
    error: Option<String>,
}

impl SetupForm {
    /// The rules ticked.
    fn rules(&self) -> Vec<BumpRule> {
        let mut out: Vec<BumpRule> = self
            .setup
            .rules
            .iter()
            .zip(&self.rules_on)
            .filter(|(_, on)| **on)
            .map(|((r, _), _)| r.clone())
            .collect();
        out.extend(rules_from_lines(
            self.lines
                .iter()
                .zip(&self.lines_on)
                .filter(|(_, on)| **on)
                .map(|(l, _)| l),
        ));
        if self.changelog_on
            && let Some((rule, _)) = &self.setup.changelog
        {
            out.push(rule.clone());
        }
        out
    }
}

impl ReleaseDialog {
    fn row_mut(&mut self, i: usize) -> Option<&mut Row> {
        match &mut self.rows {
            Some(Ok(rows)) => rows.get_mut(i),
            _ => None,
        }
    }

    fn form_mut(&mut self, i: usize) -> Option<&mut SetupForm> {
        match &mut self.row_mut(i)?.setup {
            Setup::Open(form) => Some(form),
            _ => None,
        }
    }

    /// Opens row `i`'s setup when it has no rules and its bump wasn't
    /// skipped.
    pub(super) fn ensure_setup(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.row_mut(i) else {
            return;
        };
        if row.candidate.rules.is_empty() && !row.tag_only && matches!(row.setup, Setup::Closed) {
            self.open_setup(i, window, cx);
        }
    }

    /// Reads row `i`'s setup and shows it.
    pub(super) fn open_setup(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let core = self.core.clone();
        let Some(row) = self.row_mut(i) else {
            return;
        };
        row.setup = Setup::Loading;
        let candidate = row.candidate.clone();
        let repo = candidate.repo;
        let handle = self
            .core
            .scheduler()
            .runtime()
            .spawn(async move { core.release_setup(&candidate, None).await });
        cx.spawn_in(window, async move |this, cx| {
            let result = handle.await;
            let _ = this.update_in(cx, |d, window, cx| {
                let Some(i) = d.index_of(repo) else {
                    return;
                };
                let setup = match result {
                    Ok(Ok(setup)) => Setup::Open(Box::new(Self::form(setup, window, cx))),
                    Ok(Err(e)) => Setup::Failed(e.to_string()),
                    Err(e) => Setup::Failed(e.to_string()),
                };
                if let Some(row) = d.row_mut(i)
                    && matches!(row.setup, Setup::Loading)
                {
                    row.setup = setup;
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn form(setup: ReleaseSetup, window: &mut Window, cx: &mut Context<Self>) -> SetupForm {
        let searched = setup
            .version
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_default();
        let version = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("1.2.3")
                .default_value(searched)
        });
        let file = cx.new(|cx| InputState::new(window, cx).placeholder("path/in/the/repo"));
        let message_text = setup.message.clone();
        let message = cx.new(|cx| InputState::new(window, cx).default_value(message_text));
        SetupForm {
            rules_on: setup.rules.iter().map(|(_, on)| *on).collect(),
            lines_on: setup.lines.iter().map(|l| l.suggested).collect(),
            lines: setup.lines.clone(),
            changelog_on: setup.changelog.as_ref().is_some_and(|(_, on)| *on),
            scope: setup.scope,
            setup,
            version,
            file,
            message,
            busy: false,
            error: None,
        }
    }

    /// Searches the files again for the version typed, keeping the ticks of
    /// the rules.
    fn search(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.row_mut(i) else {
            return;
        };
        let candidate = row.candidate.clone();
        let Setup::Open(form) = &mut row.setup else {
            return;
        };
        let Some(version) = Version::parse(form.version.read(cx).value().trim()) else {
            form.error = Some("not a version (1.2.3)".into());
            cx.notify();
            return;
        };
        form.busy = true;
        form.error = None;
        let core = self.core.clone();
        let repo = candidate.repo;
        let handle = self
            .core
            .scheduler()
            .runtime()
            .spawn(async move { core.release_setup(&candidate, Some(version)).await });
        cx.spawn_in(window, async move |this, cx| {
            let result = handle.await;
            let _ = this.update_in(cx, |d, _, cx| {
                let Some(form) = d.index_of(repo).and_then(|i| d.form_mut(i)) else {
                    return;
                };
                form.busy = false;
                match result {
                    Ok(Ok(setup)) => {
                        form.lines_on = setup.lines.iter().map(|l| l.suggested).collect();
                        form.lines = setup.lines;
                        form.setup.truncated = setup.truncated;
                        form.setup.version = setup.version;
                    }
                    Ok(Err(e)) => form.error = Some(e.to_string()),
                    Err(e) => form.error = Some(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Add file…: lists the lines of the file typed holding the version in
    /// any of its forms, unticked.
    fn add_file(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.row_mut(i) else {
            return;
        };
        let candidate = row.candidate.clone();
        let Setup::Open(form) = &mut row.setup else {
            return;
        };
        let file = form.file.read(cx).value().trim().to_owned();
        let version = Version::parse(form.version.read(cx).value().trim());
        let (false, Some(version)) = (file.is_empty(), version) else {
            form.error = Some("Type a file of the repo and the version written in it".into());
            cx.notify();
            return;
        };
        form.busy = true;
        form.error = None;
        let core = self.core.clone();
        let repo = candidate.repo;
        let handle = self.core.scheduler().runtime().spawn(async move {
            core.release_setup_file(&candidate, &file, &version)
                .await
                .map(|lines| (file, lines))
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = handle.await;
            let _ = this.update_in(cx, |d, window, cx| {
                let Some(form) = d.index_of(repo).and_then(|i| d.form_mut(i)) else {
                    return;
                };
                form.busy = false;
                match result {
                    Ok(Ok((file, lines))) => {
                        if lines.is_empty() {
                            form.error = Some(format!("{file} holds no form of that version"));
                        }
                        for l in lines {
                            if !form
                                .lines
                                .iter()
                                .any(|x| x.file == l.file && x.line == l.line)
                            {
                                form.lines.push(l);
                                form.lines_on.push(false);
                            }
                        }
                        form.file
                            .update(cx, |f, cx| f.set_value(String::new(), window, cx));
                    }
                    Ok(Err(e)) => form.error = Some(e.to_string()),
                    Err(e) => form.error = Some(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Saves the rules ticked where chosen, then reads the repos again.
    fn save_setup(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.row_mut(i) else {
            return;
        };
        let repo = row.candidate.repo;
        let Setup::Open(form) = &mut row.setup else {
            return;
        };
        if form.busy {
            return;
        }
        let rules = form.rules();
        let message = form.message.read(cx).value().trim().to_owned();
        if !message.contains("{version}") {
            form.error = Some("The commit message needs {version}".into());
            cx.notify();
            return;
        }
        let scope = form.scope;
        form.busy = true;
        form.error = None;
        let core = self.core.clone();
        let handle = self
            .core
            .scheduler()
            .runtime()
            .spawn(async move { core.save_release_rules(repo, rules, message, scope) });
        cx.spawn_in(window, async move |this, cx| {
            let result = handle.await;
            let _ = this.update_in(cx, |d, window, cx| {
                let error = match result {
                    Ok(Ok(())) => None,
                    Ok(Err(e)) => Some(e.to_string()),
                    Err(e) => Some(e.to_string()),
                };
                match error {
                    None => d.reload(window, cx),
                    Some(e) => {
                        if let Some(form) = d.index_of(repo).and_then(|i| d.form_mut(i)) {
                            form.busy = false;
                            form.error = Some(e);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Add rule on a copy of the old version the bump left.
    pub(super) fn add_rule(
        &mut self,
        i: usize,
        file: String,
        line: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let core = self.core.clone();
        let Some(row) = self.row_mut(i) else {
            return;
        };
        let candidate = row.candidate.clone();
        let handle = self
            .core
            .scheduler()
            .runtime()
            .spawn(async move { core.add_release_rule(&candidate, &file, line).await });
        cx.spawn_in(window, async move |this, cx| {
            let result = handle.await;
            let _ = this.update_in(cx, |d, window, cx| {
                match result {
                    Ok(Ok(())) => d.reload(window, cx),
                    Ok(Err(e)) => d.error = Some(e.to_string()),
                    Err(e) => d.error = Some(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Reads the repos' release again (their rules changed), keeping the
    /// versions typed and the ticks.
    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Ok(rows)) = &self.rows else {
            return;
        };
        let ids: Vec<_> = rows.iter().map(|r| r.candidate.repo).collect();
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
                        for c in candidates {
                            let Some(i) = d.index_of(c.repo) else {
                                continue;
                            };
                            if let Some(row) = d.row_mut(i) {
                                row.candidate = c;
                                row.setup = Setup::Closed;
                            }
                            d.refresh_preview(i, window, cx);
                        }
                    }
                    Ok(Err(e)) => d.error = Some(e.to_string()),
                    Err(e) => d.error = Some(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The bump of a row without rules, or whose setup is open.
    pub(super) fn render_setup_state(
        i: usize,
        row: &Row,
        cx: &mut Context<Self>,
    ) -> Option<gpui_kit::AnyElement> {
        let muted = color(cx, T::FgMuted);
        let set_up = |label: &'static str, cx: &mut Context<Self>| {
            button(("rel-setup-open", i), label, cx)
                .on_click(cx.listener(move |d, _, window, cx| d.open_setup(i, window, cx)))
        };
        match &row.setup {
            Setup::Open(form) => Some(Self::render_form(i, row, form, cx)),
            Setup::Loading => Some(
                div()
                    .text_color(muted)
                    .child("Reading the past version bumps and the files…")
                    .into_any_element(),
            ),
            Setup::Failed(e) => Some(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_color(color(cx, T::StatusError)).child(e.clone()))
                    .child(div().flex().child(set_up("Try again", cx)))
                    .into_any_element(),
            ),
            Setup::Closed if row.candidate.rules.is_empty() => Some(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().text_color(muted).child("No bump rules: tag only"))
                    .child(set_up("Set up version bump…", cx))
                    .into_any_element(),
            ),
            Setup::Closed => None,
        }
    }

    #[allow(clippy::too_many_lines)]
    fn render_form(
        i: usize,
        row: &Row,
        form: &SetupForm,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let muted = color(cx, T::FgMuted);
        let warn = color(cx, T::StatusWarning);
        let mono = mono_font(cx);
        let mut out = div().flex().flex_col().gap_1();
        out = out.child(
            div()
                .text_color(muted)
                .child("Tick what each release writes; nothing is bumped until saved."),
        );

        // The saved and learned rules.
        if let Some(t) = &form.setup.template {
            out = out.child(div().text_color(muted).child(format!(
                "Learned from {}: {}",
                if t.from.len() == 1 {
                    "the past bump commit".to_owned()
                } else {
                    format!("{} past bump commits", t.from.len())
                },
                t.from.join(" · ")
            )));
        }
        for (k, ((rule, _), on)) in form.setup.rules.iter().zip(&form.rules_on).enumerate() {
            let text = match rule.kind {
                BumpKind::Line => rule.pattern.clone(),
                BumpKind::Block => format!(
                    "section {}",
                    rule.pattern.lines().next().unwrap_or_default()
                ),
            };
            let anchors = if rule.anchors.is_empty() {
                String::new()
            } else {
                format!("  under {}", rule.anchors.join(" | "))
            };
            out = out.child(
                div()
                    .id(SharedString::from(format!("rel-setup-rule-{i}-{k}")))
                    .flex()
                    .gap_2()
                    .cursor_pointer()
                    .child(check_box(*on, cx))
                    .child(div().flex_none().child(rule.file.clone()))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(mono.clone())
                            .text_xs()
                            .child(text),
                    )
                    .child(div().min_w_0().truncate().text_color(muted).child(anchors))
                    .on_click(cx.listener(move |d, _, _, cx| {
                        if let Some(f) = d.form_mut(i) {
                            f.rules_on[k] = !f.rules_on[k];
                        }
                        cx.notify();
                    })),
            );
        }
        if let Some(t) = &form.setup.template
            && !t.unmatched.is_empty()
        {
            let files: Vec<&str> = t.unmatched.iter().map(|u| u.file.as_str()).collect();
            out = out.child(div().text_color(warn).child(format!(
                "Also changed by those commits, no rule fits (left out): {}",
                files.join(", ")
            )));
        }

        // The lines holding the version.
        out = out.child(
            div()
                .pt_1()
                .flex()
                .items_center()
                .gap_2()
                .child(div().text_color(muted).child("Lines holding the version"))
                .child(div().w(gpui_kit::px(90.0)).child(Input::new(&form.version)))
                .child(
                    button(("rel-setup-search", i), "Search", cx)
                        .on_click(cx.listener(move |d, _, window, cx| d.search(i, window, cx))),
                ),
        );
        if form.lines.is_empty() {
            out = out.child(
                div()
                    .text_color(muted)
                    .child(if form.setup.version.is_some() {
                        "No other line of the tracked files holds it"
                    } else {
                        "Type the version written in the files now"
                    }),
            );
        }
        for (k, (l, on)) in form.lines.iter().zip(&form.lines_on).enumerate() {
            out = out.child(
                div()
                    .id(SharedString::from(format!("rel-setup-line-{i}-{k}")))
                    .flex()
                    .gap_2()
                    .cursor_pointer()
                    .child(check_box(*on, cx))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(mono.clone())
                            .text_xs()
                            .child(format!("{}:{}  {}", l.file, l.line, l.text.trim())),
                    )
                    .on_click(cx.listener(move |d, _, _, cx| {
                        if let Some(f) = d.form_mut(i) {
                            f.lines_on[k] = !f.lines_on[k];
                        }
                        cx.notify();
                    })),
            );
        }
        if form.setup.truncated {
            out = out.child(
                div()
                    .text_color(muted)
                    .child("More lines than read: use Add file… for one not listed"),
            );
        }
        out = out.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().text_color(muted).child("Add file…"))
                .child(div().flex_1().child(Input::new(&form.file)))
                .child(
                    button(("rel-setup-add", i), "Add", cx)
                        .on_click(cx.listener(move |d, _, window, cx| d.add_file(i, window, cx))),
                ),
        );

        // The changelog.
        if let Some((rule, _)) = &form.setup.changelog {
            let heading = rule.pattern.lines().next().unwrap_or_default().to_owned();
            out = out.child(
                div()
                    .id(("rel-setup-changelog", i))
                    .pt_1()
                    .flex()
                    .gap_2()
                    .cursor_pointer()
                    .child(check_box(form.changelog_on, cx))
                    .child(format!("Insert each release's notes in {}", rule.file))
                    .child(
                        div()
                            .font_family(mono.clone())
                            .text_xs()
                            .text_color(muted)
                            .child(heading),
                    )
                    .on_click(cx.listener(move |d, _, _, cx| {
                        if let Some(f) = d.form_mut(i) {
                            f.changelog_on = !f.changelog_on;
                        }
                        cx.notify();
                    })),
            );
        }

        // Commit message, where to save, the buttons.
        out = out.child(
            div()
                .pt_1()
                .flex()
                .items_center()
                .gap_2()
                .child(div().text_color(muted).child("Commit"))
                .child(div().flex_1().child(Input::new(&form.message))),
        );
        let scope_chip = |scope: RulesScope, label: &'static str, cx: &mut Context<Self>| {
            chip(
                SharedString::from(format!("rel-setup-scope-{i}-{label}")),
                label,
                form.scope == scope,
                cx,
            )
            .on_click(cx.listener(move |d, _, _, cx| {
                if let Some(f) = d.form_mut(i) {
                    f.scope = scope;
                }
                cx.notify();
            }))
        };
        let count = form.rules().len();
        let editing = !row.candidate.rules.is_empty();
        out = out.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().text_color(muted).child("Save to"))
                .child(scope_chip(RulesScope::Repo, "this repo", cx))
                .child(scope_chip(RulesScope::Project, "the project default", cx))
                .child(div().flex_1())
                .child(
                    button(
                        ("rel-setup-skip", i),
                        if editing { "Cancel" } else { "Tag only" },
                        cx,
                    )
                    .on_click(cx.listener(move |d, _, _, cx| {
                        if let Some(row) = d.row_mut(i) {
                            row.setup = Setup::Closed;
                            row.tag_only = true;
                        }
                        cx.notify();
                    })),
                )
                .child(
                    primary_button(
                        ("rel-setup-save", i),
                        if form.busy {
                            "Saving…".to_owned()
                        } else {
                            format!("Save {count} rules")
                        },
                        cx,
                    )
                    .on_click(cx.listener(move |d, _, window, cx| d.save_setup(i, window, cx))),
                ),
        );
        if form.scope == RulesScope::Project {
            out = out.child(div().text_color(muted).child(
                "The project default bumps every repo without rules of its own; this repo's own rules are cleared",
            ));
        }
        if let Some(e) = &form.error {
            out = out.child(div().text_color(color(cx, T::StatusError)).child(e.clone()));
        }
        out.into_any_element()
    }
}
