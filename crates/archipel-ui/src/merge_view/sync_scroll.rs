//! Scrolling the merge view's Ours and Theirs panes up and down together,
//! conflict facing conflict: outside the conflicts both sides hold the same
//! lines, and a conflict counts as tall as its longer side, the shorter one
//! waiting at its end until the other is through.

use std::cell::Cell;
use std::rc::Rc;

use archipel_ops::conflict::Side;
use gpui_kit::component::scroll::ScrollbarHandle;
use gpui_kit::{Bounds, Pixels, Point, Size, UniformListScrollHandle, point, px};

/// How many rows below a pane's top the sides face each other: where the
/// view brings the current conflict.
pub(super) const FACING_ROW: usize = 3;

/// A conflict in both panes, in rows; `[ours, theirs]`.
struct Block {
    starts: [usize; 2],
    lens: [usize; 2],
    /// Where it starts with every conflict before it as tall as its longer
    /// side.
    aligned: usize,
}

/// Which rows of the panes face each other. A position on both sides at
/// once is "aligned": counted in rows, each conflict as tall as its longer
/// side.
struct Alignment {
    blocks: Vec<Block>,
    /// Aligned rows in all.
    total: usize,
}

#[allow(clippy::cast_precision_loss)] // row counts, far below 2^23
fn rows(n: usize) -> f32 {
    n as f32
}

impl Alignment {
    /// Of panes of `totals` rows whose conflicts are at `conflicts` (first
    /// row and count in each), in order.
    fn new(conflicts: impl IntoIterator<Item = [(usize, usize); 2]>, totals: [usize; 2]) -> Self {
        let mut blocks: Vec<Block> = Vec::new();
        // Past the last conflict, on our side and aligned.
        let (mut end, mut aligned) = (0, 0);
        for [ours, theirs] in conflicts {
            aligned += ours.0.saturating_sub(end);
            blocks.push(Block {
                starts: [ours.0, theirs.0],
                lens: [ours.1, theirs.1],
                aligned,
            });
            end = ours.0 + ours.1;
            aligned += ours.1.max(theirs.1);
        }
        Self {
            blocks,
            total: aligned + totals[0].saturating_sub(end),
        }
    }

    /// The row of pane `side` at aligned position `at`.
    fn row(&self, side: usize, at: f32) -> f32 {
        let next = self.blocks.partition_point(|b| rows(b.aligned) <= at);
        let Some(b) = next.checked_sub(1).map(|i| &self.blocks[i]) else {
            return at;
        };
        let into = at - rows(b.aligned);
        let (len, tall) = (rows(b.lens[side]), rows(b.lens[0].max(b.lens[1])));
        rows(b.starts[side]) + into.min(len) + (into - tall).max(0.0)
    }

    /// The aligned position of `row` in pane `side`.
    fn aligned(&self, side: usize, row: f32) -> f32 {
        let next = self.blocks.partition_point(|b| rows(b.starts[side]) <= row);
        let Some(b) = next.checked_sub(1).map(|i| &self.blocks[i]) else {
            return row;
        };
        let into = row - rows(b.starts[side]);
        let len = rows(b.lens[side]);
        rows(b.aligned)
            + if into < len {
                into
            } else {
                rows(b.lens[0].max(b.lens[1])) + into - len
            }
    }
}

fn index(side: Side) -> usize {
    match side {
        Side::Ours => 0,
        Side::Theirs => 1,
    }
}

/// Where both panes were last put together: the aligned position facing,
/// and each pane's offset.
type Put = (f32, [Pixels; 2]);

struct Panes {
    alignment: Alignment,
    handles: [UniformListScrollHandle; 2],
    put: Cell<Option<Put>>,
}

/// A pane as last laid out.
struct Extent {
    row: Pixels,
    view: Pixels,
    max: Pixels,
}

/// Scrolls both panes as one.
#[derive(Clone)]
pub(super) struct SyncScroll(Rc<Panes>);

impl SyncScroll {
    /// `conflicts` and `totals` as in [`Alignment::new`], `handles` those
    /// of the panes' lists; ours first.
    pub(super) fn new(
        conflicts: impl IntoIterator<Item = [(usize, usize); 2]>,
        totals: [usize; 2],
        handles: [UniformListScrollHandle; 2],
    ) -> Self {
        Self(Rc::new(Panes {
            alignment: Alignment::new(conflicts, totals),
            handles,
            put: Cell::new(None),
        }))
    }

    /// The scrollbar handle of pane `side`: with `on`, moving it moves the
    /// other pane too.
    pub(super) fn handle(&self, side: Side, on: bool) -> PaneHandle {
        PaneHandle {
            sync: self.clone(),
            side: index(side),
            on,
        }
    }

    fn offset(&self, side: usize) -> Pixels {
        self.0.handles[side].offset().y
    }

    /// `None` until the pane is laid out.
    fn extent(&self, side: usize) -> Option<Extent> {
        let state = self.0.handles[side].0.borrow();
        let laid = state.last_item_size?;
        // Its last row faces the end.
        let count = self.0.alignment.row(side, rows(self.0.alignment.total));
        let row = laid.contents.height / count.max(1.0);
        (row > px(0.0)).then(|| Extent {
            row,
            view: laid.item.height,
            max: (laid.contents.height - laid.item.height).max(px(0.0)),
        })
    }

    /// The aligned positions the panes scroll over.
    fn range(&self, pane: &Extent) -> (f32, f32) {
        let first = rows(FACING_ROW);
        let last = rows(self.0.alignment.total) - pane.view / pane.row + first;
        (first, last.max(first))
    }

    /// The aligned position pane `side` is scrolled to, and whether it is
    /// strictly between its ends (at one, the other pane may be further).
    fn position(&self, side: usize, pane: &Extent) -> (f32, bool) {
        let (first, last) = self.range(pane);
        let down = -self.offset(side);
        if down <= px(0.0) {
            (first, false)
        } else if down >= pane.max {
            (last, false)
        } else {
            let row = down / pane.row + rows(FACING_ROW);
            let at = self.0.alignment.aligned(side, row);
            (at.clamp(first, last), true)
        }
    }

    /// Puts pane `side` where it faces aligned position `at`.
    fn put(&self, side: usize, at: f32, pane: &Extent) {
        let down = pane.row * (self.0.alignment.row(side, at) - rows(FACING_ROW));
        let handle = &self.0.handles[side];
        let y = -down.max(px(0.0)).min(pane.max);
        handle.set_offset(point(handle.offset().x, y));
    }

    fn remember(&self, at: f32) {
        let offsets = [self.offset(0), self.offset(1)];
        self.0.put.set(Some((at, offsets)));
    }

    /// Scrolls both panes by `delta` (negative: down), the wheel turned
    /// over pane `side`. Whether anything could move.
    pub(super) fn scroll_by(&self, side: Side, delta: Pixels) -> bool {
        let side = index(side);
        let (Some(pane), Some(other)) = (self.extent(side), self.extent(1 - side)) else {
            return false;
        };
        let (first, last) = self.range(&pane);
        // Scrolled on its own since (to a conflict, or while not in
        // sync), a pane says where it is.
        let kept =
            self.0.put.get().filter(|(_, offsets)| {
                (0..2).all(|i| (offsets[i] - self.offset(i)).abs() < px(0.5))
            });
        let at = kept.map_or_else(
            || match self.position(side, &pane) {
                (at, true) => at,
                (end, false) => match self.position(1 - side, &other) {
                    (at, true) => at,
                    _ => end,
                },
            },
            |(at, _)| at,
        );
        let at = (at - delta / pane.row).clamp(first, last);
        self.put(side, at, &pane);
        self.put(1 - side, at, &other);
        self.remember(at);
        true
    }

    /// Brings the other pane to where pane `side` is.
    pub(super) fn follow(&self, side: Side) {
        self.follow_index(index(side));
    }

    fn follow_index(&self, side: usize) {
        let (Some(pane), Some(other)) = (self.extent(side), self.extent(1 - side)) else {
            return;
        };
        let (at, _) = self.position(side, &pane);
        self.put(1 - side, at, &other);
        self.remember(at);
    }
}

/// See [`SyncScroll::handle`].
#[derive(Clone)]
pub(super) struct PaneHandle {
    sync: SyncScroll,
    side: usize,
    on: bool,
}

impl PaneHandle {
    fn list(&self) -> &UniformListScrollHandle {
        &self.sync.0.handles[self.side]
    }
}

impl ScrollbarHandle for PaneHandle {
    fn viewport_bounds(&self) -> Bounds<Pixels> {
        self.list().viewport_bounds()
    }

    fn offset(&self) -> Point<Pixels> {
        self.list().offset()
    }

    fn set_offset(&self, offset: Point<Pixels>) {
        self.list().set_offset(offset);
        if self.on {
            self.sync.follow_index(self.side);
        }
    }

    fn content_size(&self) -> Size<Pixels> {
        self.list().content_size()
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{ItemSize, size};

    use super::*;

    /// Rows 10..12 of ours face 10..22 of theirs, then 30..33 face 40..41.
    const CONFLICTS: [[(usize, usize); 2]; 2] = [[(10, 2), (10, 12)], [(30, 3), (40, 1)]];
    const TOTALS: [usize; 2] = [133, 141];

    #[test]
    fn a_conflict_is_as_tall_as_its_longer_side() {
        let a = Alignment::new(CONFLICTS, TOTALS);
        assert_eq!(a.total, 143);
        let faces = |at: f32| (a.row(0, at), a.row(1, at));
        assert_eq!(faces(5.0), (5.0, 5.0));
        assert_eq!(faces(11.0), (11.0, 11.0));
        // Ours waits at the end of its two lines.
        assert_eq!(faces(20.0), (12.0, 20.0));
        assert_eq!(faces(23.5), (13.5, 23.5));
        assert_eq!(faces(40.0), (30.0, 40.0));
        // Then theirs, at the end of its only one.
        assert_eq!(faces(42.5), (32.5, 41.0));
        assert_eq!(faces(143.0), (133.0, 141.0));
        // Back from a row that is not waiting.
        for at in [5.0, 11.0, 23.5, 40.0, 60.0] {
            assert_eq!(a.aligned(0, a.row(0, at)), at);
        }
        for at in [5.0, 11.0, 20.0, 23.5, 40.5, 60.0] {
            assert_eq!(a.aligned(1, a.row(1, at)), at);
        }
    }

    /// Panes laid out with rows of 10 px, 20 of them in view.
    fn laid_out() -> SyncScroll {
        let sync = SyncScroll::new(
            CONFLICTS,
            TOTALS,
            [
                UniformListScrollHandle::new(),
                UniformListScrollHandle::new(),
            ],
        );
        for (handle, total) in sync.0.handles.iter().zip(TOTALS) {
            handle.0.borrow_mut().last_item_size = Some(ItemSize {
                item: size(px(100.0), px(200.0)),
                contents: size(px(100.0), px(10.0) * rows(total)),
            });
        }
        sync
    }

    fn tops(sync: &SyncScroll) -> [Pixels; 2] {
        [-sync.offset(0), -sync.offset(1)]
    }

    #[test]
    fn the_wheel_keeps_the_conflicts_facing() {
        let sync = laid_out();
        assert!(sync.scroll_by(Side::Ours, px(-70.0)));
        // Both at the first conflict, three rows down.
        assert_eq!(tops(&sync), [px(70.0), px(70.0)]);
        sync.scroll_by(Side::Ours, px(-60.0));
        assert_eq!(tops(&sync), [px(90.0), px(130.0)]);
        sync.scroll_by(Side::Theirs, px(-240.0));
        assert_eq!(tops(&sync), [px(270.0), px(370.0)]);
        sync.scroll_by(Side::Ours, px(240.0));
        assert_eq!(tops(&sync), [px(90.0), px(130.0)]);
        // Both reach their ends, and come back.
        sync.scroll_by(Side::Ours, px(-9999.0));
        assert_eq!(tops(&sync), [px(1130.0), px(1210.0)]);
        sync.scroll_by(Side::Theirs, px(9999.0));
        assert_eq!(tops(&sync), [px(0.0), px(0.0)]);
    }

    #[test]
    fn the_scrollbar_brings_the_other_pane_only_when_on() {
        let sync = laid_out();
        sync.handle(Side::Theirs, false)
            .set_offset(point(px(0.0), px(-370.0)));
        assert_eq!(tops(&sync), [px(0.0), px(370.0)]);
        sync.follow(Side::Theirs);
        assert_eq!(tops(&sync), [px(270.0), px(370.0)]);
        sync.handle(Side::Ours, true)
            .set_offset(point(px(0.0), px(-1130.0)));
        assert_eq!(tops(&sync), [px(1130.0), px(1210.0)]);
        // Scrolled apart, the pane under the wheel leads.
        sync.handle(Side::Ours, false)
            .set_offset(point(px(0.0), px(-270.0)));
        sync.scroll_by(Side::Ours, px(-50.0));
        assert_eq!(tops(&sync), [px(320.0), px(400.0)]);
    }
}
