//! Find in an open diff (`Ctrl+F`): a bar above the diff's lines, the
//! query matched case-insensitively in the text of every line shown
//! (the unchanged lines of a whole file too). Matches are highlighted in
//! their lines, the current one stronger, and scrolled to; Enter or F3
//! goes to the next one, Shift+Enter or Shift+F3 to the previous one,
//! wrapping, and Esc closes the bar.

use std::ops::Range;
use std::sync::{Arc, MutexGuard, PoisonError};

use archipel_theme::ColorToken as T;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, Context, KeyDownEvent, Window, div, px};

use super::{DiffDoc, DiffRow};
use crate::keys::fixed_label;
use crate::staging::{self, Staging};
use crate::text_find::find_ci;
use crate::theme::color;
use crate::widgets::{TextTooltip, button};

/// Rows kept above a match scrolled to.
const SCROLL_MARGIN: usize = 5;

/// The matches of the find bar's query in a doc.
#[derive(Default)]
pub(super) struct Found {
    query: String,
    /// Row and byte range in the row's text, in order.
    hits: Vec<(usize, Range<usize>)>,
    /// Index in `hits` of the current match.
    current: Option<usize>,
}

impl DiffDoc {
    fn found(&self) -> MutexGuard<'_, Found> {
        self.found.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Finds `query` in the lines of the doc, unless that is what was
    /// found: the first match becomes the current one and is scrolled to.
    pub(crate) fn find(&self, query: &str) {
        let mut found = self.found();
        if found.query == query {
            return;
        }
        let lower = query.to_lowercase();
        let hits: Vec<(usize, Range<usize>)> = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| matches!(row, DiffRow::Line(..) | DiffRow::Gap(..)))
            .flat_map(|(i, _)| {
                find_ci(self.row_text(i), &lower)
                    .into_iter()
                    .map(move |r| (i, r))
            })
            .collect();
        found.current = (!hits.is_empty()).then_some(0);
        if let Some((row, _)) = hits.first() {
            self.scroll_near(*row);
        }
        query.clone_into(&mut found.query);
        found.hits = hits;
    }

    /// Goes to the next match (`forward`) or the previous one, wrapping.
    pub(crate) fn step_find(&self, forward: bool) {
        let mut found = self.found();
        let n = found.hits.len();
        if n == 0 {
            return;
        }
        let next = match found.current {
            None => 0,
            Some(c) if forward => (c + 1) % n,
            Some(c) => (c + n - 1) % n,
        };
        found.current = Some(next);
        let row = found.hits[next].0;
        drop(found);
        self.scroll_near(row);
    }

    /// The current match (counted from 1) and how many there are.
    pub(crate) fn find_count(&self) -> (Option<usize>, usize) {
        let found = self.found();
        (found.current.map(|c| c + 1), found.hits.len())
    }

    /// The matches in row `row`, each with whether it is the current one.
    pub(crate) fn find_marks(&self, row: usize) -> Vec<(Range<usize>, bool)> {
        let found = self.found();
        let from = found.hits.partition_point(|(r, _)| *r < row);
        found.hits[from..]
            .iter()
            .enumerate()
            .take_while(|(_, (r, _))| *r == row)
            .map(|(k, (_, range))| (range.clone(), found.current == Some(from + k)))
            .collect()
    }

    /// Forgets the query: no match is highlighted any more.
    pub(crate) fn clear_find(&self) {
        *self.found() = Found::default();
    }

    fn scroll_near(&self, row: usize) {
        *self
            .scroll_to
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(row.saturating_sub(SCROLL_MARGIN));
    }
}

/// A highlight run of a line: its range, syntax color, whether its text is
/// selected, and whether it is in a find match (the current one: `true`).
pub(super) type MarkedRun<C> = (Range<usize>, Option<C>, bool, Option<bool>);

/// The highlight runs of a line, `runs` (syntax colors, selected text)
/// with the find matches `marks` laid over them: each run carries
/// whether it is in a match, and in the current one.
pub(super) fn with_marks<C: Copy>(
    runs: Vec<(Range<usize>, Option<C>, bool)>,
    marks: &[(Range<usize>, bool)],
) -> Vec<MarkedRun<C>> {
    if marks.is_empty() {
        return runs.into_iter().map(|(r, c, s)| (r, c, s, None)).collect();
    }
    let mut cuts: Vec<usize> = runs
        .iter()
        .flat_map(|(r, ..)| [r.start, r.end])
        .chain(marks.iter().flat_map(|(r, _)| [r.start, r.end]))
        .collect();
    cuts.sort_unstable();
    cuts.dedup();
    cuts.windows(2)
        .filter_map(|w| {
            let (from, to) = (w[0], w[1]);
            let run = runs.iter().find(|(r, ..)| r.start <= from && to <= r.end);
            let (color, selected) = run.map_or((None, false), |(_, c, s)| (*c, *s));
            let mark = marks
                .iter()
                .find(|(r, _)| r.start <= from && to <= r.end)
                .map(|(_, current)| *current);
            (color.is_some() || selected || mark.is_some()).then_some((
                from..to,
                color,
                selected,
                mark,
            ))
        })
        .collect()
}

/// Opens the find bar of the view's diffs, or gives it the keyboard with
/// its text selected when open.
pub(crate) fn open<V: Staging>(v: &mut V, window: &mut Window, cx: &mut Context<V>) {
    let input = v
        .panel()
        .find
        .get_or_insert_with(|| {
            cx.new(|cx| InputState::new(window, cx).placeholder("Find in the diff…"))
        })
        .clone();
    input.update(cx, |i, cx| {
        i.focus(window, cx);
        i.select_all(window, cx);
    });
    cx.notify();
}

/// Closes the find bar; the keyboard goes back to the view.
pub(crate) fn close<V: Staging>(
    v: &mut V,
    doc: &Arc<DiffDoc>,
    window: &mut Window,
    cx: &mut Context<V>,
) {
    v.panel().find = None;
    doc.clear_find();
    v.keys_focus().clone().focus(window, cx);
    cx.notify();
}

/// The find bar above the lines of `doc`, while open: the query, the
/// match count and the previous / next / close buttons. Finds the query
/// in `doc` as it is typed.
pub(super) fn render_bar<V: Staging>(
    v: &mut V,
    doc: &Arc<DiffDoc>,
    cx: &mut Context<V>,
) -> Option<AnyElement> {
    let input = v.panel().find.clone()?;
    let query = input.read(cx).value().to_string();
    doc.find(&query);
    let count = match doc.find_count() {
        _ if query.is_empty() => String::new(),
        (_, 0) => "No match".to_owned(),
        (Some(c), n) => format!("{c} of {n}"),
        (None, n) => format!("{n} matches"),
    };
    let tip = |text: String| {
        move |_: &mut Window, cx: &mut gpui_kit::App| {
            TextTooltip::view(std::slice::from_ref(&text), cx)
        }
    };
    let step = |forward: bool, doc: &Arc<DiffDoc>| {
        let doc = doc.clone();
        move |_: &mut V, _: &gpui_kit::ClickEvent, _: &mut Window, cx: &mut Context<V>| {
            doc.step_find(forward);
            cx.notify();
        }
    };
    let keys_doc = doc.clone();
    let close_doc = doc.clone();
    Some(
        div()
            .id("diff-find")
            .flex_none()
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(color(cx, T::BorderSubtle))
            .on_key_down(cx.listener(move |v: &mut V, e: &KeyDownEvent, window, cx| {
                let k = &e.keystroke;
                let m = k.modifiers;
                if m.control || m.platform || m.alt {
                    return;
                }
                match k.key.as_str() {
                    "escape" => close(v, &keys_doc, window, cx),
                    "enter" | "f3" => {
                        keys_doc.step_find(!m.shift);
                        cx.notify();
                    }
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .child(div().flex_1().min_w(px(0.0)).child(Input::new(&input)))
            .child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(color(cx, T::FgMuted))
                    .child(count),
            )
            .child(
                staging::small(button("diff-find-prev", "↑", cx))
                    .tooltip(tip(format!(
                        "Previous match ({})",
                        fixed_label("shift-enter")
                    )))
                    .on_click(cx.listener(step(false, doc))),
            )
            .child(
                staging::small(button("diff-find-next", "↓", cx))
                    .tooltip(tip(format!("Next match ({})", fixed_label("enter"))))
                    .on_click(cx.listener(step(true, doc))),
            )
            .child(
                staging::small(button("diff-find-close", "×", cx))
                    .tooltip(tip(format!("Close ({})", fixed_label("escape"))))
                    .on_click(cx.listener(move |v: &mut V, _, window, cx| {
                        close(v, &close_doc, window, cx);
                    })),
            )
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use archipel_model::changes::ChangeKind;
    use archipel_model::diff::{DiffLine, FileDiff, Hunk, LineOrigin};

    use super::*;

    fn doc(lines: &[&str]) -> DiffDoc {
        let lines: Vec<DiffLine> = lines
            .iter()
            .enumerate()
            .map(|(i, text)| DiffLine {
                origin: LineOrigin::Added,
                content: (*text).to_owned(),
                old_lineno: None,
                new_lineno: Some(u32::try_from(i + 1).unwrap()),
                no_newline_at_eof: false,
            })
            .collect();
        DiffDoc::new(vec![FileDiff {
            old_path: None,
            new_path: Some("a.rs".into()),
            kind: ChangeKind::Added,
            binary: false,
            hunks: vec![Hunk {
                old_start: 0,
                old_lines: 0,
                new_start: 1,
                new_lines: 3,
                header: String::new(),
                lines,
            }],
            truncated: false,
        }])
    }

    #[test]
    fn matches_are_found_in_every_line_and_stepped_through_wrapping() {
        let doc = doc(&["let Foo = 1;", "nothing", "foo(foo)"]);
        doc.find("foo");
        assert_eq!(doc.find_count(), (Some(1), 3));
        // Rows: the file header, the hunk header, then the lines.
        let first = doc
            .rows
            .iter()
            .position(|r| matches!(r, DiffRow::Line(..)))
            .unwrap();
        assert_eq!(doc.find_marks(first), [(4..7, true)]);
        assert_eq!(doc.find_marks(first + 2), [(0..3, false), (4..7, false)]);
        doc.step_find(true);
        assert_eq!(doc.find_marks(first + 2), [(0..3, true), (4..7, false)]);
        doc.step_find(true);
        doc.step_find(true);
        assert_eq!(doc.find_count(), (Some(1), 3));
        doc.step_find(false);
        assert_eq!(doc.find_count(), (Some(3), 3));
        doc.find("absent");
        assert_eq!(doc.find_count(), (None, 0));
        doc.clear_find();
        assert!(doc.find_marks(first).is_empty());
    }

    #[test]
    fn marks_are_laid_over_the_colored_and_selected_runs() {
        let runs = vec![(0..4, Some('k'), false), (4..8, Some('s'), true)];
        assert_eq!(
            with_marks(runs, &[(2..6, true)]),
            [
                (0..2, Some('k'), false, None),
                (2..4, Some('k'), false, Some(true)),
                (4..6, Some('s'), true, Some(true)),
                (6..8, Some('s'), true, None),
            ]
        );
        // A match where nothing is colored still shows.
        assert_eq!(
            with_marks(
                Vec::<(Range<usize>, Option<char>, bool)>::new(),
                &[(1..3, false)]
            ),
            [(1..3, None, false, Some(false))]
        );
    }
}
