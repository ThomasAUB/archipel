//! Interactive rebase of the current branch from the graph menu: the
//! commits from the one right-clicked to `HEAD` are read in the background,
//! then a dialog lists them, newest first as in the graph, each with what
//! to do with it (pick, reword, squash, fixup, drop) and arrows to move it.

use archipel_model::Oid;
use archipel_model::requests::{RebaseAction, RebaseStep};
use archipel_ops::OpError;
use archipel_theme::ColorToken as T;
use gpui_kit::component::input::{Textarea, TextareaState};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, Context, Entity, KeyDownEvent, SharedString, Window, div, px};

use crate::keys::fixed_label;
use crate::theme::{color, mono_font, radius};
use crate::widgets::{SHORT_OID, button, chip, modal, primary_button};

use super::RepoView;

/// What the dialog does with a commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RowAction {
    Pick,
    Reword,
    Squash,
    Fixup,
    Drop,
}

/// The actions, in the order their buttons show.
const ACTIONS: [(RowAction, &str); 5] = [
    (RowAction::Pick, "Pick"),
    (RowAction::Reword, "Reword"),
    (RowAction::Squash, "Squash"),
    (RowAction::Fixup, "Fixup"),
    (RowAction::Drop, "Drop"),
];

/// One commit of the dialog.
pub(super) struct RebaseRow {
    oid: Oid,
    /// Its message as it is.
    original: String,
    action: RowAction,
    /// The new message, while reworded.
    message: Option<Entity<TextareaState>>,
}

/// The interactive rebase dialog: the commits from `oldest` to `HEAD`,
/// oldest first (shown the other way round).
pub(super) struct RebaseDialog {
    oldest: Oid,
    /// The commits in their order before any move, oldest first.
    original: Vec<Oid>,
    rows: Vec<RebaseRow>,
}

/// The step of a commit with `action`: a reword is a pick with the new
/// message, `edited`, when it differs from the `original` one.
fn to_step(oid: Oid, action: RowAction, original: &str, edited: Option<String>) -> RebaseStep {
    let (action, message) = match action {
        RowAction::Pick => (RebaseAction::Pick, None),
        RowAction::Reword => (
            RebaseAction::Pick,
            edited.filter(|m| m.trim() != original.trim()),
        ),
        RowAction::Squash => (RebaseAction::Squash, None),
        RowAction::Fixup => (RebaseAction::Fixup, None),
        RowAction::Drop => (RebaseAction::Drop, None),
    };
    RebaseStep {
        commit: oid,
        action,
        message,
    }
}

/// Why `steps` (oldest first) cannot run, or `None`.
fn refusal(steps: &[RebaseStep]) -> Option<&'static str> {
    let first_kept = steps.iter().find(|s| s.action != RebaseAction::Drop);
    match first_kept {
        None => Some("every commit is dropped: keep at least one"),
        Some(s) if matches!(s.action, RebaseAction::Squash | RebaseAction::Fixup) => {
            Some("the oldest commit kept has nothing below it to be melded into")
        }
        Some(_) => None,
    }
}

/// Whether `steps` leave the commits `original` (oldest first) as they
/// are.
fn unchanged(steps: &[RebaseStep], original: &[Oid]) -> bool {
    steps.len() == original.len()
        && steps
            .iter()
            .zip(original)
            .all(|(s, o)| s.commit == *o && s.action == RebaseAction::Pick && s.message.is_none())
}

/// The first line of `message`.
fn summary(message: &str) -> &str {
    message.lines().next().unwrap_or_default()
}

impl RebaseDialog {
    /// The steps the dialog stands for, oldest first.
    fn steps(&self, cx: &App) -> Vec<RebaseStep> {
        self.rows
            .iter()
            .map(|r| {
                let edited = r.message.as_ref().map(|m| m.read(cx).value().to_string());
                to_step(r.oid, r.action, &r.original, edited)
            })
            .collect()
    }
}

impl RepoView {
    /// Reads the commits from `oldest` to `HEAD` in the background, then
    /// opens the dialog; commits that cannot be reworked only set the
    /// status.
    pub(super) fn start_rebase(
        &mut self,
        oldest: Oid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let actions = self.core.repo_actions().clone();
        let path = self.path.clone();
        let task = cx.background_spawn(async move { actions.rebase_commits(&path, oldest) });
        self.status = Some("Interactive rebase…".into());
        cx.spawn_in(window, async move |this, cx| {
            let result: Result<_, OpError> = task.await;
            let _ = this.update(cx, |v, cx| {
                match result {
                    Ok(commits) => {
                        v.status = None;
                        v.rebase = Some(RebaseDialog {
                            oldest,
                            original: commits.iter().map(|c| c.oid).collect(),
                            rows: commits
                                .into_iter()
                                .map(|c| RebaseRow {
                                    oid: c.oid,
                                    original: c.message,
                                    action: RowAction::Pick,
                                    message: None,
                                })
                                .collect(),
                        });
                    }
                    Err(e) => v.status = Some(format!("Cannot rebase interactively: {e}")),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn close_rebase(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.rebase = None;
        self.focus.focus(window, cx);
        cx.notify();
    }

    /// Gives row `i` (oldest first) `action`; a reword opens its message.
    fn set_rebase_action(
        &mut self,
        i: usize,
        action: RowAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(row) = self.rebase.as_mut().and_then(|d| d.rows.get_mut(i)) else {
            return;
        };
        row.action = action;
        if action == RowAction::Reword && row.message.is_none() {
            let original = row.original.trim_end().to_owned();
            let input = cx.new(|cx| {
                TextareaState::new(window, cx)
                    .rows(4)
                    .placeholder("New message")
                    .default_value(original)
            });
            input.update(cx, |i, cx| i.focus(window, cx));
            row.message = Some(input);
        } else if action != RowAction::Reword {
            row.message = None;
        }
        cx.notify();
    }

    /// Moves row `i` (oldest first) one place newer (`newer`) or older.
    fn move_rebase_row(&mut self, i: usize, newer: bool, cx: &mut Context<Self>) {
        let Some(dialog) = self.rebase.as_mut() else {
            return;
        };
        let j = if newer { i + 1 } else { i.wrapping_sub(1) };
        if j < dialog.rows.len() {
            dialog.rows.swap(i, j);
            cx.notify();
        }
    }

    fn submit_rebase(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.rebase.as_ref() else {
            return;
        };
        let steps = dialog.steps(cx);
        if let Some(why) = refusal(&steps) {
            self.status = Some(format!("Cannot rebase: {why}"));
            cx.notify();
            return;
        }
        let oldest = dialog.oldest;
        let nothing = unchanged(&steps, &dialog.original);
        self.close_rebase(window, cx);
        if nothing {
            self.status = Some("Interactive rebase: nothing to change".into());
            cx.notify();
            return;
        }
        let count = steps.len();
        self.run(
            format!("Interactive rebase ({count} commits)"),
            cx,
            move |a, p, _| a.interactive_rebase(p, oldest, &steps),
        );
    }

    /// Row `i` (oldest first) of the dialog: arrows to move it, what to do
    /// with it, the commit, and its new message while reworded.
    fn render_rebase_row(&self, i: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let dialog = self.rebase.as_ref()?;
        let row = dialog.rows.get(i)?;
        let newest = i + 1 == dialog.rows.len();
        let arrow =
            |id: String, label: &'static str, at_end: bool, newer: bool, cx: &mut Context<Self>| {
                button(SharedString::from(id), label, cx)
                    .when(at_end, |b| b.opacity(0.35))
                    .on_click(cx.listener(move |v, _, _, cx| v.move_rebase_row(i, newer, cx)))
            };
        let actions = ACTIONS.map(|(action, label)| {
            chip(
                SharedString::from(format!("rebase-{i}-{label}")),
                label,
                row.action == action,
                cx,
            )
            .on_click(cx.listener(move |v, _, window, cx| {
                v.set_rebase_action(i, action, window, cx);
            }))
        });
        let text = match row.action {
            RowAction::Drop => T::FgSubtle,
            RowAction::Squash | RowAction::Fixup => T::FgMuted,
            RowAction::Pick | RowAction::Reword => T::FgDefault,
        };
        let line = div()
            .flex()
            .items_center()
            .gap_2()
            .child(arrow(format!("rebase-up-{i}"), "↑", newest, true, cx))
            .child(arrow(format!("rebase-down-{i}"), "↓", i == 0, false, cx))
            .child(div().flex().flex_none().gap_1().children(actions))
            .child(
                div()
                    .flex_none()
                    .font_family(mono_font(cx))
                    .text_xs()
                    .text_color(color(cx, T::FgSubtle))
                    .child(row.oid.short(SHORT_OID)),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(color(cx, text))
                    .when(row.action == RowAction::Drop, Styled::line_through)
                    .child(summary(&row.original).to_owned()),
            );
        Some(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(line)
                .children(
                    row.message
                        .as_ref()
                        .map(|m| div().pl(px(64.0)).child(Textarea::new(m))),
                )
                .into_any_element(),
        )
    }

    /// The interactive rebase dialog: the commits, newest first, then
    /// Rebase / Cancel.
    pub(super) fn render_rebase(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let dialog = self.rebase.as_ref()?;
        let count = dialog.rows.len();
        let title = format!(
            "Interactive rebase: {count} commits, from {} to HEAD",
            dialog.oldest.short(SHORT_OID)
        );
        let rows: Vec<AnyElement> = (0..count)
            .rev()
            .filter_map(|i| self.render_rebase_row(i, cx))
            .collect();
        let body = div()
            .id("rebase-dialog")
            .occlude()
            .on_key_down(cx.listener(|v, e: &KeyDownEvent, window, cx| {
                let k = &e.keystroke;
                if k.key == "escape" {
                    cx.stop_propagation();
                    v.close_rebase(window, cx);
                } else if k.key == "enter" && (k.modifiers.control || k.modifiers.platform) {
                    cx.stop_propagation();
                    v.submit_rebase(window, cx);
                }
            }))
            .w(px(820.0))
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .bg(color(cx, T::BgElevated))
            .border_1()
            .border_color(color(cx, T::Border))
            .rounded(radius(cx))
            .shadow_lg()
            .child(title)
            .child(
                div()
                    .id("rebase-rows")
                    .max_h(px(440.0))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(rows),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(color(cx, T::FgMuted))
                    .child(format!(
                        "Newest on top, as in the graph; the arrows move a commit. Squash and                  Fixup meld a commit into the one below it (Squash keeps both messages,                  Fixup only the one below). Local changes are set aside and restored. On                  a conflict the rebase stops: resolve it, then Continue or Abort. Commits                  already pushed then need a force push. {} rebases.",
                        fixed_label("ctrl-enter")
                    )),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        button("rebase-cancel", "Cancel", cx)
                            .on_click(cx.listener(|v, _, window, cx| v.close_rebase(window, cx))),
                    )
                    .child(
                        primary_button("rebase-ok", "Rebase", cx)
                            .on_click(cx.listener(|v, _, window, cx| v.submit_rebase(window, cx))),
                    ),
            );
        Some(modal(body, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn oid(n: u8) -> Oid {
        Oid::from_bytes(&[n; 20]).unwrap()
    }

    #[test]
    fn a_reword_is_a_pick_with_its_new_message_when_it_changed() {
        let step = to_step(
            oid(1),
            RowAction::Reword,
            "old
",
            Some("new".into()),
        );
        assert_eq!(step.action, RebaseAction::Pick);
        assert_eq!(step.message.as_deref(), Some("new"));
        let same = to_step(
            oid(1),
            RowAction::Reword,
            "old
",
            Some("old".into()),
        );
        assert_eq!(same.message, None);
        let drop = to_step(oid(1), RowAction::Drop, "old", None);
        assert_eq!(drop.action, RebaseAction::Drop);
    }

    #[test]
    fn steps_are_refused_when_nothing_is_kept_or_nothing_is_below_a_meld() {
        let step = |n, action| to_step(oid(n), action, "m", None);
        assert!(refusal(&[step(1, RowAction::Drop), step(2, RowAction::Drop)]).is_some());
        assert!(refusal(&[step(1, RowAction::Drop), step(2, RowAction::Fixup)]).is_some());
        assert!(refusal(&[step(1, RowAction::Pick), step(2, RowAction::Squash)]).is_none());
    }

    #[test]
    fn picking_everything_in_order_changes_nothing() {
        let step = |n, action| to_step(oid(n), action, "m", None);
        let original = [oid(1), oid(2)];
        assert!(unchanged(
            &[step(1, RowAction::Pick), step(2, RowAction::Pick)],
            &original
        ));
        assert!(!unchanged(
            &[step(2, RowAction::Pick), step(1, RowAction::Pick)],
            &original
        ));
        assert!(!unchanged(
            &[step(1, RowAction::Pick), step(2, RowAction::Drop)],
            &original
        ));
    }
}
