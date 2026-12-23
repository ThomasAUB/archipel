//! The hooks window: shown over the workspace while the Git hooks of a
//! commit run, with each check and its result; it stays open on a failure.

use std::time::{Duration, Instant};

use archipel_model::hooks::{HookProgress, HookState};
use archipel_ops::{OpEvent, OpEventKind, OpId};
use archipel_theme::ColorToken as T;
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, ClipboardItem, Context, KeyDownEvent, ScrollHandle, div, px};

use super::{Workspace, is_escape};
use crate::theme::{color, mono_font, radius};
use crate::widgets::{button, dialog_frame, modal, primary_button};

/// Hooks done before that show nothing: a window would only flash.
const SHOW_DELAY: Duration = Duration::from_millis(400);
/// How often the elapsed time is drawn again.
const TICK: Duration = Duration::from_secs(1);

/// The hooks of one operation.
pub(super) struct HookWatch {
    id: OpId,
    /// The operation, e.g. "Commit".
    label: String,
    repo: String,
    progress: HookProgress,
    started: Instant,
    /// How long they took, once they failed.
    took: Option<Duration>,
    /// Sent to the background: comes back only on a failure.
    hidden: bool,
    cancelling: bool,
    scroll: ScrollHandle,
}

impl HookWatch {
    fn failed(&self) -> bool {
        self.took.is_some()
    }

    fn shown(&self) -> bool {
        self.failed() || (!self.hidden && self.started.elapsed() >= SHOW_DELAY)
    }

    /// Where the running check is in the list, headers included.
    fn running_row(&self) -> Option<usize> {
        let mut row = 0;
        let mut running = None;
        for hook in &self.progress.hooks {
            if hook.state == HookState::Running {
                running = Some(row);
            }
            for step in &hook.steps {
                row += 1;
                if step.state == HookState::Running {
                    running = Some(row);
                }
            }
            row += 1;
        }
        running
    }
}

/// `12 s`, `2 min 05 s`.
fn elapsed(time: Duration) -> String {
    let s = time.as_secs();
    if s < 60 {
        format!("{s} s")
    } else {
        format!("{} min {:02} s", s / 60, s % 60)
    }
}

impl Workspace {
    /// Follows the hooks of the operations on this window's repos.
    pub(super) fn on_hook_event(&mut self, op: &OpEvent, cx: &mut Context<Self>) {
        let known = self.hook_watches.iter().position(|w| w.id == op.id);
        match (&op.kind, known) {
            (OpEventKind::Hooks(progress), Some(i)) => {
                let watch = &mut self.hook_watches[i];
                watch.progress.clone_from(progress);
                if progress.ended && !progress.failed() {
                    // The operation may go on (a push): nothing to show.
                    self.hook_watches.remove(i);
                } else if let Some(row) = watch.running_row() {
                    watch.scroll.scroll_to_item(row);
                }
            }
            (OpEventKind::Hooks(progress), None) if !progress.ended => {
                // Every window hears every operation.
                let row = op.repo.and_then(|id| self.core.row(id));
                let Some(row) = row else { return };
                self.hook_watches.push(HookWatch {
                    id: op.id,
                    label: op.label.clone(),
                    repo: row.name.clone(),
                    progress: progress.clone(),
                    started: Instant::now(),
                    took: None,
                    hidden: false,
                    cancelling: false,
                    scroll: ScrollHandle::new(),
                });
                Self::tick_hooks(op.id, cx);
            }
            (OpEventKind::Finished(result), Some(i)) => {
                let watch = &mut self.hook_watches[i];
                if result.is_err() && watch.progress.failed() && !watch.cancelling {
                    watch.took = Some(watch.started.elapsed());
                } else {
                    self.hook_watches.remove(i);
                }
            }
            _ => {}
        }
    }

    /// Draws the window once its delay passed, then its elapsed time, while
    /// the hooks of `id` run.
    fn tick_hooks(id: OpId, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let mut wait = SHOW_DELAY;
            loop {
                cx.background_executor().timer(wait).await;
                wait = TICK;
                let running = this.update(cx, |w, cx| {
                    cx.notify();
                    w.hook_watches.iter().any(|h| h.id == id && !h.failed())
                });
                if !matches!(running, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    /// Keys go nowhere under the hooks window; Escape closes it (hooks
    /// still running go on in the background). Whether it took the key.
    pub(super) fn hooks_key(&mut self, e: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        let Some(i) = self.hook_watches.iter().position(HookWatch::shown) else {
            return false;
        };
        if is_escape(e) {
            self.dismiss_hooks(self.hook_watches[i].id, cx);
        }
        true
    }

    fn dismiss_hooks(&mut self, id: OpId, cx: &mut Context<Self>) {
        self.hook_watches.retain_mut(|w| {
            if w.id == id {
                w.hidden = true;
            }
            w.id != id || !w.failed()
        });
        cx.notify();
    }

    /// The window of the first operation with hooks to show.
    pub(super) fn render_hooks(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let watch = self.hook_watches.iter().find(|w| w.shown())?;
        let id = watch.id;
        let failed = watch.failed();
        let time = elapsed(watch.took.unwrap_or_else(|| watch.started.elapsed()));
        let title = if failed {
            format!("A hook refused the commit — {}", watch.repo)
        } else {
            format!("Running Git hooks — {}", watch.repo)
        };
        let output = &watch.progress.output;
        let body = dialog_frame("hooks", title, cx)
            .child(
                div()
                    .text_xs()
                    .text_color(color(cx, T::FgMuted))
                    .child(format!("{} · {time}", watch.label)),
            )
            .child(Self::render_hook_list(watch, cx))
            .when(!failed, |d| {
                // The last line only: enough to see it is alive (an
                // environment being installed prints there).
                let last = output.iter().rev().find(|l| !l.is_empty());
                d.child(
                    div()
                        .h(px(18.0))
                        .flex_none()
                        .text_xs()
                        .font_family(mono_font(cx))
                        .text_color(color(cx, T::FgMuted))
                        .truncate()
                        .children(last.cloned()),
                )
            })
            .when(failed && !output.is_empty(), |d| {
                d.child(
                    div()
                        .id("hooks-output")
                        .flex_1()
                        .min_h(px(80.0))
                        .overflow_y_scroll()
                        .p_2()
                        .rounded(radius(cx))
                        .bg(color(cx, T::BgApp))
                        .text_xs()
                        .font_family(mono_font(cx))
                        .children(
                            output
                                .iter()
                                .map(|l| div().min_h(px(16.0)).child(l.clone())),
                        ),
                )
            });
        let text = output.join("\n");
        let buttons = div().flex().flex_none().justify_end().gap_2();
        let buttons = if failed {
            buttons
                .when(!output.is_empty(), |d| {
                    d.child(
                        button("hooks-copy", "Copy output", cx).on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                        }),
                    )
                })
                .child(
                    primary_button("hooks-close", "Close", cx)
                        .on_click(cx.listener(move |this, _, _, cx| this.dismiss_hooks(id, cx))),
                )
        } else {
            let cancel = if watch.cancelling {
                "Cancelling…"
            } else {
                "Cancel commit"
            };
            buttons
                .child(button("hooks-cancel", cancel, cx).on_click(cx.listener(
                    move |this, _, _, cx| {
                        if let Some(w) = this.hook_watches.iter_mut().find(|w| w.id == id) {
                            w.cancelling = true;
                        }
                        this.core.scheduler().cancel(id);
                        cx.notify();
                    },
                )))
                .child(
                    button("hooks-hide", "Run in background", cx)
                        .on_click(cx.listener(move |this, _, _, cx| this.dismiss_hooks(id, cx))),
                )
        };
        Some(modal(body.child(buttons), cx))
    }

    /// Each hook, and its checks under it.
    fn render_hook_list(watch: &HookWatch, cx: &Context<Self>) -> impl IntoElement {
        let row = |name: &str, state: HookState, step: bool| {
            let (glyph, token, word) = match state {
                HookState::Running => ("●", T::AccentText, "running…"),
                HookState::Passed => ("✓", T::StatusSuccess, "passed"),
                HookState::Failed => ("✗", T::StatusError, "failed"),
                HookState::Skipped => ("–", T::FgMuted, "skipped"),
            };
            let name_color = if state == HookState::Skipped {
                T::FgMuted
            } else {
                T::FgDefault
            };
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_2()
                .when(step, Styled::pl_4)
                .child(
                    div()
                        .w(px(14.0))
                        .flex_none()
                        .text_color(color(cx, token))
                        .child(glyph),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(color(cx, name_color))
                        .child(name.to_owned()),
                )
                .child(
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(color(cx, token))
                        .child(word),
                )
        };
        let rows = watch.progress.hooks.iter().flat_map(|hook| {
            std::iter::once(row(&hook.name, hook.state, false))
                .chain(hook.steps.iter().map(|s| row(&s.name, s.state, true)))
                .collect::<Vec<_>>()
        });
        div()
            .id("hooks-list")
            .flex()
            .flex_col()
            .gap_1()
            .min_h(px(24.0))
            .max_h(px(280.0))
            .overflow_y_scroll()
            .track_scroll(&watch.scroll)
            .children(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elapsed_reads_in_seconds_then_minutes() {
        assert_eq!(elapsed(Duration::from_millis(900)), "0 s");
        assert_eq!(elapsed(Duration::from_secs(59)), "59 s");
        assert_eq!(elapsed(Duration::from_secs(125)), "2 min 05 s");
    }
}
