//! The split layout of a diff: the old side on the left, the new on the
//! right, side by side. The doc's rows are paired up: an unchanged line
//! shows on both sides, a run of removed lines faces the run of added
//! lines that follows it (the longer run against blanks), and the file,
//! note and hunk headers span both sides.
//!
//! Lines longer than their side scroll sideways, both sides together, the
//! gutters and headers staying in place: the list itself keeps the view's
//! width, and each line's text is drawn shifted (see
//! [`crate::side_scroll`]).

use archipel_model::diff::LineOrigin;
use gpui_kit::prelude::*;
use gpui_kit::{App, Pixels, div};

use super::{DiffDoc, DiffRow, actions_slot, line_gutter};
use crate::side_scroll::Ruler;

/// One row of a split diff: the doc's rows it shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SplitRow {
    /// A row across both sides (file, note or hunk header).
    Across(usize),
    /// A line on each side, `None` where that side has none.
    Pair(Option<usize>, Option<usize>),
}

/// Which side of a split diff a line shows on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Half {
    /// The left: the old version's line numbers.
    Old,
    /// The right: the new version's line numbers.
    New,
}

/// Where a line of a split diff is drawn.
#[derive(Clone, Copy)]
pub(crate) struct Cell {
    pub(super) half: Half,
    /// How far its text is scrolled sideways (zero or negative).
    pub(super) shift: Pixels,
}

/// What `doc`'s longest line takes on a side of a split diff whose gutters
/// have room for `actions` buttons.
pub(super) fn ruler(doc: &DiffDoc, actions: usize, cx: &App) -> Option<Ruler> {
    let line = doc.line_at(doc.widest)?;
    Some(Ruler {
        // A side, with the separator between them.
        room: div().w_1_2().border_r_1(),
        gutter: line_gutter(
            line,
            doc.lineno_width,
            false,
            (actions > 0).then(|| actions_slot(actions)),
            false,
            Some(Half::Old),
            cx,
        ),
        text: line.content.trim_end_matches('\r').to_owned().into(),
    })
}

/// A doc's rows laid out side by side.
#[derive(Debug, Default)]
pub(super) struct Split {
    pub(super) rows: Vec<SplitRow>,
    /// For each doc row, the split row showing it.
    of_row: Vec<usize>,
}

impl Split {
    /// The rows of `doc`, paired up.
    pub(super) fn of(doc: &DiffDoc) -> Self {
        let origin = |row: DiffRow| match row {
            DiffRow::Line(f, h, l) => Some(doc.files[f].hunks[h].lines[l].origin),
            DiffRow::Gap(..) => Some(LineOrigin::Context),
            _ => None,
        };
        Self::pair(doc.rows.iter().map(|&row| origin(row)))
    }

    /// Pairs up rows given by their line's origin (`None`: not a line).
    fn pair(origins: impl Iterator<Item = Option<LineOrigin>>) -> Self {
        let mut split = Self::default();
        let (mut removed, mut added): (Vec<usize>, Vec<usize>) = (Vec::new(), Vec::new());
        for (i, origin) in origins.enumerate() {
            split.of_row.push(0);
            match origin {
                Some(LineOrigin::Removed) => {
                    // A removed line after added ones starts another run.
                    if !added.is_empty() {
                        split.flush(&mut removed, &mut added);
                    }
                    removed.push(i);
                }
                Some(LineOrigin::Added) => added.push(i),
                Some(LineOrigin::Context) => {
                    split.flush(&mut removed, &mut added);
                    split.push(SplitRow::Pair(Some(i), Some(i)));
                }
                None => {
                    split.flush(&mut removed, &mut added);
                    split.push(SplitRow::Across(i));
                }
            }
        }
        split.flush(&mut removed, &mut added);
        split
    }

    /// The removed lines against the added ones, row by row.
    fn flush(&mut self, removed: &mut Vec<usize>, added: &mut Vec<usize>) {
        for k in 0..removed.len().max(added.len()) {
            self.push(SplitRow::Pair(
                removed.get(k).copied(),
                added.get(k).copied(),
            ));
        }
        removed.clear();
        added.clear();
    }

    fn push(&mut self, row: SplitRow) {
        let at = self.rows.len();
        match row {
            SplitRow::Across(i) => self.of_row[i] = at,
            SplitRow::Pair(old, new) => {
                for i in [old, new].into_iter().flatten() {
                    self.of_row[i] = at;
                }
            }
        }
        self.rows.push(row);
    }

    /// The split row showing doc row `row`.
    pub(super) fn row_of(&self, row: usize) -> usize {
        self.of_row.get(row).copied().unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removed_lines_face_the_added_ones_and_context_shows_on_both_sides() {
        use LineOrigin::{Added as A, Context as C, Removed as R};
        // Header, context, two removed for one added, context, one added,
        // a removed after an added (another run), header.
        let origins = [
            None,
            Some(C),
            Some(R),
            Some(R),
            Some(A),
            Some(C),
            Some(A),
            Some(R),
            None,
        ];
        let split = Split::pair(origins.into_iter());
        assert_eq!(
            split.rows,
            [
                SplitRow::Across(0),
                SplitRow::Pair(Some(1), Some(1)),
                SplitRow::Pair(Some(2), Some(4)),
                SplitRow::Pair(Some(3), None),
                SplitRow::Pair(Some(5), Some(5)),
                SplitRow::Pair(None, Some(6)),
                SplitRow::Pair(Some(7), None),
                SplitRow::Across(8),
            ]
        );
        let of: Vec<usize> = (0..origins.len()).map(|i| split.row_of(i)).collect();
        assert_eq!(of, [0, 1, 2, 3, 2, 4, 5, 6, 7]);
    }
}
