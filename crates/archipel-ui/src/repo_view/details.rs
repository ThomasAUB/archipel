//! The details pane: the staging panel for the uncommitted changes, else
//! the selected commit or stash and its changed files.

use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use archipel_model::changes::ChangeKind;
use archipel_model::diff::FileDiff;
use archipel_model::requests::StashApplyMode;
use archipel_model::{Oid, Timestamp};
use archipel_theme::ColorToken as T;
use gpui_kit::assets::IconName;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::prelude::*;
use gpui_kit::{
    Anchor, AnyElement, ClickEvent, ClipboardItem, Context, MouseButton, MouseDownEvent,
    SharedString, anchored, deferred, div, px, uniform_list,
};

use crate::diff_view::DiffDoc;
use crate::staging::{self};
use crate::theme::{color, mono_font, radius, row_height};
use crate::widgets::{SHORT_OID, button, icon_text_button, list_row, scroll_list, section};

use super::dialogs::NameForm;
use super::menu::MenuTarget;
use super::{OpenDiff, RepoView};

/// Height of the commit message body in the details pane before it scrolls.
const MESSAGE_BODY_HEIGHT: f32 = 160.0;

/// How long "Copied" shows over a SHA clicked in the details pane.
const COPIED_TIME: Duration = Duration::from_millis(1200);

impl RepoView {
    /// The details pane: the staging panel for the uncommitted changes,
    /// else the selected commit or stash. The repo actions are in the
    /// toolbar.
    pub(super) fn render_details(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if self.browser.is_some() {
            return self.render_browser(cx);
        }
        if self.wip_selected {
            return staging::render_body(self, cx);
        }
        let selection = self.render_selection(cx);
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(selection)
            .into_any_element()
    }

    /// The Repo Actions Bar of the toolbar, led by the Branch button.
    pub(super) fn render_repo_actions(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let branch = staging::small(icon_text_button(
            "r-branch",
            IconName::GitBranchPlus,
            "Branch",
            cx,
        ))
        .on_click(cx.listener(|v, _, window, cx| {
            let form = match v.name_form {
                Some(_) => None,
                None => Some(NameForm::Branch(None)),
            };
            v.open_name_form(form, window, cx);
        }))
        .into_any_element();
        staging::render_actions(self, Some(branch), cx)
    }

    /// Details of the selected commit or stash, or the comparison of the
    /// two selected commits.
    fn render_selection(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if let Some(pair) = self.compared() {
            return self.render_compare(pair, cx);
        }
        let Some((oid, doc)) = &self.details else {
            return div()
                .p_3()
                .text_color(color(cx, T::FgMuted))
                .child("Select a commit")
                .into_any_element();
        };
        let (oid, doc) = (*oid, doc.clone());
        if self.stash_selected == Some(oid)
            && let Some(k) = self.stash_at(oid)
        {
            return self.render_stash_details(k, doc, cx);
        }
        let meta = self
            .selected
            .and_then(|s| s.row)
            .and_then(|r| self.meta.get(&r).cloned());
        let message = self
            .message
            .as_ref()
            .filter(|(o, _)| *o == oid)
            .map(|(_, m)| m.clone());
        let mut el = div().p_2().flex().flex_col().gap_1();
        let editing = self.reword.as_ref().is_some_and(|r| r.oid() == oid);
        if editing && let Some(editor) = self.render_reword(cx) {
            el = el.child(editor);
        }
        if let Some(m) = meta {
            let (title, body) = match &message {
                Some(msg) => match msg.split_once('\n') {
                    Some((t, b)) => (SharedString::from(t.to_owned()), b.trim()),
                    None => (msg.clone(), ""),
                },
                None => (m.summary.clone().into(), ""),
            };
            if !editing {
                // A double-click on the message edits it.
                let mut text = div()
                    .id("details-message-text")
                    .flex()
                    .flex_col()
                    .gap_1()
                    .on_click(cx.listener(move |v, e: &ClickEvent, window, cx| {
                        if e.click_count() > 1 {
                            v.start_reword(oid, window, cx);
                        }
                    }))
                    .child(
                        div()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child(self.highlighted(title, cx)),
                    );
                if !body.is_empty() {
                    text = text.child(
                        div()
                            .id("details-message")
                            .max_h(px(MESSAGE_BODY_HEIGHT))
                            .overflow_y_scrollbar()
                            .text_sm()
                            .text_color(color(cx, T::FgMuted))
                            .child(self.highlighted(body.to_owned(), cx)),
                    );
                }
                el = el.child(text);
            }
            el = el.child(
                div()
                    .text_xs()
                    .text_color(color(cx, T::FgMuted))
                    .child(format!("{} <{}>", m.author_name, m.author_email)),
            );
        }
        el = el.child(div().flex().child(copy_sha(
            "details-sha",
            oid,
            oid.to_hex(),
            self.sha_copied_is("details-sha"),
            cx,
        )));
        Self::render_diff_details(el, &oid.to_hex(), doc, cx)
    }

    /// The diff of a multi-selection: the changes of its commits from the
    /// oldest to the newest, both included.
    fn render_compare(
        &mut self,
        (start, newer): (archipel_model::ports::RangeStart, Oid),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let older = start.commit();
        let summary = |oid: Oid| {
            self.multi
                .iter()
                .find(|(_, o)| **o == oid)
                .and_then(|(row, _)| self.meta.get(row))
                .map(|m| m.summary.clone())
                .unwrap_or_default()
        };
        let line = |label: &'static str, oid: Oid, summary: String, cx: &mut Context<Self>| {
            let id = SharedString::from(format!("compare-sha-{label}"));
            let copied = self.sha_copied_is(&id);
            div()
                .flex()
                .gap_2()
                .text_xs()
                .overflow_hidden()
                .child(
                    div()
                        .flex_none()
                        .text_color(color(cx, T::FgMuted))
                        .child(label),
                )
                .child(copy_sha(id, oid, oid.short(SHORT_OID), copied, cx))
                .child(div().truncate().child(summary))
        };
        let (old_summary, new_summary) = (summary(older), summary(newer));
        let header = div()
            .p_2()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .child(match start {
                        // Ctrl+click on two: what changed after the oldest.
                        archipel_model::ports::RangeStart::At(_) => {
                            "Changes between 2 commits".to_owned()
                        }
                        archipel_model::ports::RangeStart::ParentOf(_) => {
                            format!("Changes of {} commits", self.multi.len())
                        }
                    }),
            )
            .child(line("From", older, old_summary, cx))
            .child(line("To", newer, new_summary, cx))
            .children(self.compare_legend(cx));
        let key = format!("compare-{start:?}-{newer}");
        match self.listed_doc().cloned() {
            Some(doc) => Self::render_diff_details(header, &key, doc, cx),
            None => div()
                .flex_1()
                .flex()
                .flex_col()
                .child(header)
                .child(
                    div()
                        .px_2()
                        .text_color(color(cx, T::FgMuted))
                        .child("Loading…"),
                )
                .into_any_element(),
        }
    }

    /// Under the ends of a multi-selection: how many commits its diff
    /// applies and takes back, with the marks the graph shows them with.
    fn compare_legend(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let commits = self
            .compare_commits
            .as_ref()
            .filter(|c| Some(c.pair) == self.compared())?;
        let entry = |applied: bool, count: usize, label: &str, cx: &mut Context<Self>| {
            div()
                .flex()
                .items_center()
                .gap_1()
                .child(
                    super::graph_paint::compare_mark(applied, cx)
                        .relative()
                        .h(px(12.0)),
                )
                .child(format!("{count} {label}"))
        };
        let plural = |n: usize| if n == 1 { "commit" } else { "commits" };
        let (applied, undone) = (commits.applied.len(), commits.undone.len());
        Some(
            div()
                .flex()
                .gap_3()
                .text_xs()
                .text_color(color(cx, T::FgMuted))
                .child(entry(
                    true,
                    applied,
                    &format!("{} applied", plural(applied)),
                    cx,
                ))
                .when(undone > 0, |d| {
                    d.child(entry(
                        false,
                        undone,
                        &format!("{} taken back", plural(undone)),
                        cx,
                    ))
                })
                .into_any_element(),
        )
    }

    /// Details of a stash: its message, the commit it was made on, and
    /// Apply / Pop / Drop.
    fn render_stash_details(
        &mut self,
        k: usize,
        doc: Arc<DiffDoc>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let entry = self.placed()[k].entry.clone();
        let oid = entry.oid;
        let op = |id: &'static str, label: &'static str, mode, cx: &mut Context<Self>| {
            button(id, label, cx)
                .on_click(cx.listener(move |v, _, _, cx| v.stash_op(oid, mode, cx)))
        };
        let header = div()
            .p_2()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .child(format!("stash@{{{}}}: {}", entry.index, entry.title())),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(color(cx, T::FgMuted))
                    .child(format!(
                        "Made on {}, {}",
                        entry.base.short(SHORT_OID),
                        archipel_app::dashboard::relative_time(entry.time, Timestamp::now())
                    )),
            )
            .child(
                div()
                    .flex()
                    .gap_1()
                    .child(op("s-apply", "Apply", Some(StashApplyMode::Keep), cx))
                    .child(op("s-pop", "Pop", Some(StashApplyMode::Pop), cx))
                    .child(op("s-drop", "Drop", None, cx)),
            );
        Self::render_diff_details(header, &format!("stash-{oid}"), doc, cx)
    }

    /// Whether "Copied" shows over the SHA of element `id`.
    fn sha_copied_is(&self, id: &str) -> bool {
        self.sha_copied.0.as_deref() == Some(id)
    }

    /// A details header and the changed-files list below it.
    fn render_diff_details(
        header: gpui_kit::Div,
        key: &str,
        doc: Arc<DiffDoc>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let count = doc.files.len();
        // "All files" heads the list.
        let list = uniform_list(
            SharedString::from(format!("details-files-{key}")),
            count + 1,
            cx.processor(move |this: &mut Self, range: Range<usize>, _window, cx| {
                let open = match &this.open_diff {
                    Some(OpenDiff::Commit(file, _)) => Some(*file),
                    _ => None,
                };
                let stash = this.stash_selected;
                range
                    .filter(|&i| i <= doc.files.len())
                    .map(|i| {
                        let file = i.checked_sub(1);
                        render_changed_file(&doc, file, open == Some(file), stash, cx)
                    })
                    .collect()
            }),
        );
        let list = scroll_list(SharedString::from(format!("details-scroll-{key}")), list);
        div()
            .flex_1()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(header)
            .child(
                section(format!("FILES ({count})"), cx)
                    .pt_1()
                    .border_t_1()
                    .border_color(color(cx, T::BorderSubtle)),
            )
            .map(|d| {
                if count == 0 {
                    d.child(
                        div()
                            .px_2()
                            .text_color(color(cx, T::FgMuted))
                            .child("No changes"),
                    )
                } else {
                    d.child(list)
                }
            })
            .into_any_element()
    }
}

/// `text`, a commit's SHA shown in the details pane: a click copies the
/// full SHA of `oid` to the clipboard, and "Copied" shows over it for
/// [`COPIED_TIME`]; `copied` while it does.
fn copy_sha(
    id: impl Into<SharedString>,
    oid: Oid,
    text: String,
    copied: bool,
    cx: &mut Context<RepoView>,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let id: SharedString = id.into();
    let hover = color(cx, T::FgDefault);
    let bubble = copied.then(|| {
        div().absolute().top_0().left_0().child(
            deferred(
                anchored()
                    .anchor(Anchor::BottomLeft)
                    .snap_to_window()
                    .child(
                        div()
                            .mb_1()
                            .px_2()
                            .py_0p5()
                            .text_xs()
                            .text_color(color(cx, T::FgDefault))
                            .bg(color(cx, T::BgElevated))
                            .border_1()
                            .border_color(color(cx, T::Border))
                            .rounded(radius(cx))
                            .shadow_md()
                            .child("Copied"),
                    ),
            )
            .with_priority(1),
        )
    });
    div()
        .id(id.clone())
        .relative()
        .flex_none()
        .text_xs()
        .font_family(mono_font(cx))
        .text_color(color(cx, T::FgSubtle))
        .cursor_pointer()
        .hover(move |s| s.text_color(hover).underline())
        .on_click(cx.listener(move |v, _, _, cx| {
            let sha = oid.to_hex();
            cx.write_to_clipboard(ClipboardItem::new_string(sha.clone()));
            v.status = Some(format!("Copied {sha}"));
            let count = v.sha_copied.1 + 1;
            v.sha_copied = (Some(id.clone()), count);
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(COPIED_TIME).await;
                let _ = this.update(cx, |v, cx| {
                    if v.sha_copied.1 == count {
                        v.sha_copied.0 = None;
                        cx.notify();
                    }
                });
            })
            .detach();
            cx.notify();
        }))
        .child(text)
        .children(bubble)
}

/// A file's path, both of them when it was renamed.
pub(super) fn file_title(file: &FileDiff) -> String {
    match (&file.old_path, &file.new_path) {
        (Some(old), Some(new)) if old != new => format!("{old} → {new}"),
        _ => file.display_path().to_owned(),
    }
}

/// The paths `file` changes: its own, and its former one when renamed.
fn changed_paths(file: &FileDiff) -> Vec<String> {
    let from = file
        .old_path
        .clone()
        .filter(|old| file.kind == ChangeKind::Renamed && old != file.display_path());
    std::iter::once(file.display_path().to_owned())
        .chain(from)
        .collect()
}

/// One row of the changed-files list: change kind, path, line counts;
/// `file` `None` is the "All files" row. A click opens it in place of the
/// graph, or, when `open` (shown), brings the graph back. A right-click on
/// a file of the stash `stash` offers to apply or pop it alone.
fn render_changed_file(
    doc: &Arc<DiffDoc>,
    file: Option<usize>,
    open: bool,
    stash: Option<Oid>,
    cx: &mut Context<RepoView>,
) -> AnyElement {
    let menu = stash
        .zip(file)
        .map(|(oid, i)| MenuTarget::StashFile(oid, changed_paths(&doc.files[i])));
    let (label, token, path, stats) = match file {
        None => {
            let (added, removed) = doc
                .files
                .iter()
                .map(FileDiff::line_stats)
                .fold((0, 0), |(a, r), (x, y)| (a + x, r + y));
            (
                "∗",
                T::FgMuted,
                "All files".to_owned(),
                format!("+{added} −{removed}"),
            )
        }
        Some(i) => {
            let file = &doc.files[i];
            let (label, token) = match file.kind {
                ChangeKind::Added | ChangeKind::Copied => ("+", T::DiffAddFg),
                ChangeKind::Deleted => ("−", T::DiffDelFg),
                ChangeKind::Renamed
                | ChangeKind::TypeChanged
                | ChangeKind::Modified
                | ChangeKind::Unmodified => ("✎", T::StatusDirty),
            };
            let stats = if file.binary {
                "binary".to_owned()
            } else {
                let (added, removed) = file.line_stats();
                format!("+{added} −{removed}")
            };
            (label, token, file_title(file), stats)
        }
    };
    list_row(
        SharedString::from(format!(
            "cf-{}",
            file.map_or_else(|| "all".to_owned(), |i| i.to_string())
        )),
        open,
        cx,
    )
    .w_full()
    .h(row_height(cx))
    .flex()
    .items_center()
    .gap_2()
    .px_2()
    .on_click(cx.listener(move |v, _, window, cx| {
        if open {
            v.close_diff(window, cx);
        } else {
            v.focus.focus(window, cx);
            v.open_commit_file(file, cx);
        }
    }))
    .when_some(menu, |row, menu| {
        row.on_mouse_down(
            MouseButton::Right,
            cx.listener(move |v, e: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                v.open_menu(menu.clone(), e.position, cx);
            }),
        )
    })
    .child(
        div()
            .w(px(14.0))
            .flex_none()
            .text_color(color(cx, token))
            .child(label),
    )
    .child(div().flex_1().min_w_0().truncate().child(path))
    .child(
        div()
            .flex_none()
            .text_xs()
            .text_color(color(cx, T::FgMuted))
            .child(stats),
    )
    .into_any_element()
}
