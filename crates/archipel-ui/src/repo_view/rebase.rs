//! Interactive rebase of the current branch onto a commit or a branch, in
//! place of the graph (as `GitKraken` does): the commits of `HEAD` the
//! target lacks are read in the background, then listed newest first as in
//! the graph, above the commit they go onto. Each one gets what to do with
//! it (pick, reword, squash, fixup, drop) from its action buttons or a key,
//! and moves by drag and drop or Alt+↑↓; **Start rebase** runs it.

use archipel_model::Oid;
use archipel_model::history::RebaseCommit;
use archipel_model::requests::{RebaseAction, RebaseStep};
use archipel_ops::OpError;
use archipel_theme::ColorToken as T;
use gpui_kit::component::input::{Textarea, TextareaState};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Context, Entity, FocusHandle, KeyDownEvent, SharedString, Window, div, px,
};

use crate::keys::fixed_label;
use crate::theme::{color, mono_font, radius};
use crate::widgets::{SHORT_OID, button, primary_button};

use super::RepoView;

/// What the view does with a commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RowAction {
    Pick,
    Reword,
    Squash,
    Fixup,
    Drop,
}

/// The actions, in the order their buttons show: name, key, color.
const ACTIONS: [(RowAction, &str, &str, T); 5] = [
    (RowAction::Pick, "Pick", "p", T::StatusSuccess),
    (RowAction::Reword, "Reword", "r", T::Accent),
    (RowAction::Squash, "Squash", "s", T::StatusWarning),
    (RowAction::Fixup, "Fixup", "f", T::StatusBehind),
    (RowAction::Drop, "Drop", "d", T::StatusError),
];

/// Width of an action button.
const ACTION_WIDTH: f32 = 22.0;

/// One commit of the view.
pub(super) struct RebaseRow {
    oid: Oid,
    author: String,
    /// Its message as it is.
    original: String,
    action: RowAction,
    /// The new message, while reworded.
    message: Option<Entity<TextareaState>>,
}

/// The interactive rebase of the current branch onto `onto`: its commits,
/// oldest first (shown the other way round).
pub(super) struct RebaseDialog {
    /// The commit or branch rebased onto, as given to git.
    onto: String,
    /// `onto` as shown: the branch, or the commit's short id.
    onto_label: String,
    /// The branch rebased.
    branch: String,
    /// The commits as read, oldest first.
    original: Vec<RebaseCommit>,
    rows: Vec<RebaseRow>,
    /// The selected row (oldest first).
    selected: usize,
    focus: FocusHandle,
}

/// A row dragged to another place: its index, oldest first.
#[derive(Clone, Copy)]
struct RowDrag(usize);

/// What follows the mouse while a row is dragged.
struct RowGhost(SharedString);

impl Render for RowGhost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded(radius(cx))
            .whitespace_nowrap()
            .bg(color(cx, T::Accent))
            .text_color(color(cx, T::AccentFg))
            .shadow_md()
            .child(self.0.clone())
    }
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

/// `items` with the one at `from` moved to `to`, the others shifted.
fn moved<X>(mut items: Vec<X>, from: usize, to: usize) -> Vec<X> {
    if from < items.len() && to < items.len() {
        let item = items.remove(from);
        items.insert(to, item);
    }
    items
}

/// The first line of `message`.
fn summary(message: &str) -> &str {
    message.lines().next().unwrap_or_default()
}

/// The action key `key` stands for.
fn action_of_key(key: &str) -> Option<RowAction> {
    ACTIONS
        .iter()
        .find(|(_, _, k, _)| *k == key)
        .map(|(a, ..)| *a)
}

fn rows_of(commits: &[RebaseCommit]) -> Vec<RebaseRow> {
    commits
        .iter()
        .map(|c| RebaseRow {
            oid: c.oid,
            author: c.author.clone(),
            original: c.message.clone(),
            action: RowAction::Pick,
            message: None,
        })
        .collect()
}

impl RebaseDialog {
    /// The steps the view stands for, oldest first.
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
    /// Reads the commits of `HEAD` that `onto` (a commit or a branch)
    /// lacks in the background, then shows the interactive rebase in place
    /// of the graph; when they cannot be reworked, only sets the status.
    pub(super) fn start_rebase(
        &mut self,
        onto: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let actions = self.core.repo_actions().clone();
        let path = self.path.clone();
        let branch = self.current_branch().unwrap_or("HEAD").to_owned();
        let onto_label = Oid::from_hex(&onto).map_or_else(|_| onto.clone(), |o| o.short(SHORT_OID));
        let asked = onto.clone();
        let task = cx.background_spawn(async move { actions.rebase_commits(&path, &asked) });
        self.status = Some("Interactive rebase…".into());
        cx.spawn_in(window, async move |this, cx| {
            let result: Result<_, OpError> = task.await;
            let _ = this.update_in(cx, |v, window, cx| {
                match result {
                    Ok(commits) => {
                        v.status = None;
                        let focus = cx.focus_handle();
                        focus.focus(window, cx);
                        v.rebase = Some(RebaseDialog {
                            onto,
                            onto_label,
                            branch,
                            rows: rows_of(&commits),
                            selected: commits.len().saturating_sub(1),
                            original: commits,
                            focus,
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

    /// Puts every commit back as it was read.
    fn reset_rebase(&mut self, cx: &mut Context<Self>) {
        if let Some(d) = self.rebase.as_mut() {
            d.rows = rows_of(&d.original);
            d.selected = d.rows.len().saturating_sub(1);
            cx.notify();
        }
    }

    /// Selects row `i` (oldest first) and shows its commit in the details
    /// pane.
    fn select_rebase_row(&mut self, i: usize, cx: &mut Context<Self>) {
        let Some(d) = self.rebase.as_mut() else {
            return;
        };
        let Some(row) = d.rows.get(i) else {
            return;
        };
        d.selected = i;
        let oid = row.oid;
        self.jump_to(oid, cx);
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

    /// Moves row `from` (oldest first) to `to`, the selection following it.
    fn move_rebase_row(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        let Some(d) = self.rebase.as_mut() else {
            return;
        };
        if from == to || to >= d.rows.len() {
            return;
        }
        d.rows = moved(std::mem::take(&mut d.rows), from, to);
        d.selected = to;
        cx.notify();
    }

    fn submit_rebase(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = self.rebase.as_ref() else {
            return;
        };
        let steps = d.steps(cx);
        if let Some(why) = refusal(&steps) {
            self.status = Some(format!("Cannot rebase: {why}"));
            cx.notify();
            return;
        }
        let onto = d.onto.clone();
        let original: Vec<Oid> = d.original.iter().map(|c| c.oid).collect();
        // Onto a branch, picking everything in order still moves them.
        let nothing = unchanged(&steps, &original) && Oid::from_hex(&onto).is_ok();
        self.close_rebase(window, cx);
        if nothing {
            self.status = Some("Interactive rebase: nothing to change".into());
            cx.notify();
            return;
        }
        let label = format!("Interactive rebase onto {}", d_label(&onto));
        self.run(label, cx, move |a, p, _| {
            a.interactive_rebase(p, &onto, &steps)
        });
    }

    /// Keys of the view: ↑↓ select, Alt+↑↓ move, P R S F D set the action,
    /// Ctrl+Enter starts, Esc leaves a message being edited, then cancels.
    fn on_rebase_key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = self.rebase.as_ref() else {
            return;
        };
        let k = &e.keystroke;
        let (selected, count, focus) = (d.selected, d.rows.len(), d.focus.clone());
        let in_view = focus.is_focused(window);
        let m = k.modifiers;
        let handled = match k.key.as_str() {
            "escape" if in_view => {
                self.close_rebase(window, cx);
                true
            }
            "escape" => {
                focus.focus(window, cx);
                true
            }
            "enter" if m.control || m.platform => {
                self.submit_rebase(window, cx);
                true
            }
            // Newer is up, as in the graph.
            "up" | "down" if in_view => {
                let newer = k.key == "up";
                let to = if newer {
                    (selected + 1).min(count.saturating_sub(1))
                } else {
                    selected.saturating_sub(1)
                };
                if m.alt {
                    self.move_rebase_row(selected, to, cx);
                } else {
                    self.select_rebase_row(to, cx);
                }
                true
            }
            key if in_view && !m.control && !m.alt && !m.platform => match action_of_key(key) {
                Some(action) => {
                    self.set_rebase_action(selected, action, window, cx);
                    true
                }
                None => false,
            },
            _ => false,
        };
        if handled {
            cx.stop_propagation();
        }
    }

    /// The action buttons of row `i`, the one it has filled with its color.
    fn render_rebase_actions(
        i: usize,
        current: RowAction,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let buttons = ACTIONS.map(|(action, name, key, token)| {
            let tint = color(cx, token);
            let on = current == action;
            div()
                .id(SharedString::from(format!("rebase-{i}-{name}")))
                .w(px(ACTION_WIDTH))
                .h(px(ACTION_WIDTH))
                .flex()
                .items_center()
                .justify_center()
                .rounded(radius(cx))
                .text_xs()
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .cursor_pointer()
                .border_1()
                .border_color(tint.opacity(if on { 1.0 } else { 0.35 }))
                .when(on, |d| d.bg(tint.opacity(0.25)))
                .text_color(if on { tint } else { tint.opacity(0.6) })
                .hover(move |s| s.bg(tint.opacity(0.15)))
                .tooltip(move |_, cx| {
                    crate::widgets::TextTooltip::view(
                        &[format!("{name} ({})", key.to_uppercase())],
                        cx,
                    )
                })
                .on_click(cx.listener(move |v, _, window, cx| {
                    cx.stop_propagation();
                    v.select_rebase_row(i, cx);
                    v.set_rebase_action(i, action, window, cx);
                }))
                .child(key.to_uppercase())
        });
        div().flex().flex_none().gap_1().children(buttons)
    }

    /// Row `i` (oldest first): drag handle, actions, commit, author, and
    /// its new message while reworded.
    fn render_rebase_row(&self, i: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let d = self.rebase.as_ref()?;
        let row = d.rows.get(i)?;
        let selected = d.selected == i;
        let title: SharedString = summary(&row.original).to_owned().into();
        let melded = matches!(row.action, RowAction::Squash | RowAction::Fixup);
        let text = match row.action {
            RowAction::Drop => T::FgSubtle,
            RowAction::Squash | RowAction::Fixup => T::FgMuted,
            RowAction::Pick | RowAction::Reword => T::FgDefault,
        };
        let accent = color(cx, T::Accent);
        let ghost = title.clone();
        let line = div()
            .id(SharedString::from(format!("rebase-row-{i}")))
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .py_1()
            .rounded(radius(cx))
            .cursor_pointer()
            .when(selected, |d| d.bg(color(cx, T::BgSelected)))
            .when(!selected, |d| d.hover(|s| s.bg(color(cx, T::BgHover))))
            .on_click(cx.listener(move |v, _, window, cx| {
                if let Some(d) = v.rebase.as_ref() {
                    d.focus.clone().focus(window, cx);
                }
                v.select_rebase_row(i, cx);
            }))
            .on_drag(RowDrag(i), move |_, _, _, cx| {
                cx.new(|_| RowGhost(ghost.clone()))
            })
            .drag_over::<RowDrag>(move |s, d, _, _| {
                // Dropped here, it takes this row's place: above it when it
                // comes from below.
                if d.0 < i {
                    s.border_t_2().border_color(accent)
                } else {
                    s.border_b_2().border_color(accent)
                }
            })
            .on_drop(cx.listener(move |v, d: &RowDrag, _, cx| {
                v.move_rebase_row(d.0, i, cx);
            }))
            .child(
                div()
                    .flex_none()
                    .text_color(color(cx, T::FgSubtle))
                    .child("⠿"),
            )
            .child(Self::render_rebase_actions(i, row.action, cx))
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
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(color(cx, text))
                    .when(melded, Styled::pl_4)
                    .when(row.action == RowAction::Drop, Styled::line_through)
                    .child(if melded {
                        format!("↳ {title}")
                    } else {
                        title.to_string()
                    }),
            )
            .child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(color(cx, T::FgMuted))
                    .child(row.author.clone()),
            );
        Some(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(line)
                .children(row.message.as_ref().map(|m| {
                    div()
                        .pl(px(ACTION_WIDTH * 5.0 + 64.0))
                        .pr_3()
                        .pb_1()
                        .child(Textarea::new(m))
                }))
                .into_any_element(),
        )
    }

    /// The commit rebased onto, under the rows.
    fn render_rebase_base(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let d = self.rebase.as_ref()?;
        Some(
            div()
                .flex()
                .items_center()
                .gap_3()
                .px_3()
                .py_1()
                .text_color(color(cx, T::FgMuted))
                .child(div().flex_none().child("●"))
                .child(format!("onto {}", d.onto_label))
                .into_any_element(),
        )
    }

    /// The interactive rebase, in place of the graph: a header, the
    /// commits newest first above the one they go onto, and Reset /
    /// Cancel / Start rebase.
    pub(super) fn render_rebase(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let d = self.rebase.as_ref()?;
        let count = d.rows.len();
        let focus = d.focus.clone();
        let header = div()
            .flex()
            .flex_col()
            .gap_1()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(color(cx, T::BorderSubtle))
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .gap_2()
                    .child(
                        div()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child("Interactive rebase"),
                    )
                    .child(div().text_color(color(cx, T::FgMuted)).child(format!(
                        "{} onto {} · {count} commits",
                        d.branch, d.onto_label
                    ))),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(color(cx, T::FgMuted))
                    .child(format!(
                        "Newest on top, as in the graph. P R S F D: pick, reword, squash or \
                         fixup into the commit below, drop. Drag a row, or Alt+↑↓, to move it. \
                         Local changes are set aside and restored; a conflict stops the rebase \
                         (resolve it, then Continue or Abort). Commits already pushed then \
                         need a force push. {} starts.",
                        fixed_label("ctrl-enter")
                    )),
            );
        let mut rows: Vec<AnyElement> = (0..count)
            .rev()
            .filter_map(|i| self.render_rebase_row(i, cx))
            .collect();
        rows.extend(self.render_rebase_base(cx));
        let footer = div()
            .flex()
            .justify_end()
            .gap_2()
            .px_3()
            .py_2()
            .border_t_1()
            .border_color(color(cx, T::BorderSubtle))
            .child(
                button("rebase-reset", "Reset", cx)
                    .on_click(cx.listener(|v, _, _, cx| v.reset_rebase(cx))),
            )
            .child(
                button("rebase-cancel", "Cancel", cx)
                    .on_click(cx.listener(|v, _, window, cx| v.close_rebase(window, cx))),
            )
            .child(
                primary_button("rebase-ok", "Start rebase", cx)
                    .on_click(cx.listener(|v, _, window, cx| v.submit_rebase(window, cx))),
            );
        Some(
            div()
                .id("rebase-view")
                .track_focus(&focus)
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .bg(color(cx, T::BgPanel))
                .on_key_down(cx.listener(|v, e: &KeyDownEvent, window, cx| {
                    v.on_rebase_key(e, window, cx);
                }))
                .child(header)
                .child(
                    div()
                        .id("rebase-rows")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .p_2()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .children(rows),
                )
                .child(footer)
                .into_any_element(),
        )
    }
}

/// `onto` as named in the status line: a commit by its short id.
fn d_label(onto: &str) -> String {
    Oid::from_hex(onto).map_or_else(|_| onto.to_owned(), |o| o.short(SHORT_OID))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn oid(n: u8) -> Oid {
        Oid::from_bytes(&[n; 20]).unwrap()
    }

    #[test]
    fn a_reword_is_a_pick_with_its_new_message_when_it_changed() {
        let step = to_step(oid(1), RowAction::Reword, "old\n", Some("new".into()));
        assert_eq!(step.action, RebaseAction::Pick);
        assert_eq!(step.message.as_deref(), Some("new"));
        let same = to_step(oid(1), RowAction::Reword, "old\n", Some("old".into()));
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

    #[test]
    fn a_dropped_row_takes_the_place_of_the_one_it_lands_on() {
        assert_eq!(moved(vec!['a', 'b', 'c'], 2, 0), ['c', 'a', 'b']);
        assert_eq!(moved(vec!['a', 'b', 'c'], 0, 2), ['b', 'c', 'a']);
        assert_eq!(moved(vec!['a', 'b', 'c'], 1, 1), ['a', 'b', 'c']);
        assert_eq!(moved(vec!['a', 'b', 'c'], 0, 9), ['a', 'b', 'c']);
    }

    #[test]
    fn letters_pick_the_actions() {
        assert_eq!(action_of_key("p"), Some(RowAction::Pick));
        assert_eq!(action_of_key("r"), Some(RowAction::Reword));
        assert_eq!(action_of_key("s"), Some(RowAction::Squash));
        assert_eq!(action_of_key("f"), Some(RowAction::Fixup));
        assert_eq!(action_of_key("d"), Some(RowAction::Drop));
        assert_eq!(action_of_key("x"), None);
    }
}
