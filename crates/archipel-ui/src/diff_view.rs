//! Diffs, shared by the repo tab and the dashboard's quick edit pane: a
//! diff flattened into fixed-height rows and rendered virtualized. On a
//! working-copy diff, hunks have stage / unstage / discard buttons, and
//! changed lines can be selected (click, Ctrl+click, Shift+click) to stage,
//! unstage or discard just them, or staged, unstaged or discarded one at
//! a time with the buttons the mouse over a line shows at the start of its
//! gutter, and the file can be edited in place
//! (Edit, or a double-click on a line; see [`crate::file_edit`]). An
//! unstaged diff names the file's line ending, with a button converting
//! it to the other (LF ↔ CRLF). Lines are syntax highlighted after the
//! file's extension (see [`crate::syntax`]). A one-file diff of an image
//! shows the images instead (see [`crate::image_view::compare`]). The
//! header's chips lay the lines out: **Hunk**, the changes only;
//! **Inline**, the whole file, the unchanged lines around the hunks too
//! (see [`full`]); **Split**, the old side left of the new (see [`split`]).
//!
//! Text is selected with the mouse (drag, double-click a word, triple-click
//! a line, Shift+click extends) and copied with Ctrl+C or the right-click
//! menu, which also copies as a patch, a line or a hunk (see [`select`]).
//! On a working-copy diff a click still picks lines and a double-click
//! still edits: only a drag selects text there.
//!
//! Long lines scroll sideways, or, with **Wrap**, wrap at the view's width
//! (rows then take the height of their lines).

use std::collections::{BTreeSet, HashMap};
use std::ops::Range;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use archipel_model::Oid;
use archipel_model::changes::{ChangeKind, FileChange};
use archipel_model::diff::{DiffLine, FileDiff, LineOrigin};
use archipel_model::ports::DiffSide;
use archipel_model::requests::PatchDirection;
use archipel_ops::patch::selection_patch;
use archipel_theme::ColorToken as T;
use gpui_kit::assets::IconName;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Bounds, ClickEvent, ClipboardItem, Context, DispatchPhase, Div, Entity,
    EntityId, HighlightStyle, ImageFormat, KeyDownEvent, ListAlignment,
    ListHorizontalSizingBehavior, ListOffset, ListState, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, ScrollStrategy, SharedString, Stateful,
    StyledText, TextLayout, UnderlineStyle, UniformList, UniformListScrollHandle, Window, canvas,
    div, list, point, px, uniform_list,
};

use crate::file_edit::{self, LineEnding};
use crate::image_view::compare::{self, ImageDiff, is_image};
use crate::image_view::image_format;
use crate::merge_view;
use crate::side_scroll::{SideScroll, shifted, side_scroll};
use crate::staging::{Staging, arm_discard};
use crate::syntax::{self, LineHighlighter, Spans};
use crate::theme::{code_row_height, color, mono_font};
use crate::widgets::{
    TextTooltip, button, chip, context_menu, icon_button, menu_item, popup_at, scroll_list,
    steady_button, steady_label, unmodified,
};

mod find;
mod full;
mod select;
mod split;

use select::{Caret, TextSelection};
use split::{Cell, Half, Split, SplitRow};

/// Rows kept above the line double-clicked to edit, when its diff shows
/// again.
const RETURN_MARGIN: usize = 8;

/// One fixed-height row of a flattened diff.
#[derive(Clone, Copy)]
pub(crate) enum DiffRow {
    /// File header: file index.
    File(usize),
    /// A note in place of the hunks (binary, too large).
    Note(&'static str),
    /// Hunk header: file, hunk.
    Hunk(usize, usize),
    /// Diff line: file, hunk, line.
    Line(usize, usize, usize),
    /// An unchanged line outside the hunks, shown with the whole file:
    /// gap, line (see [`full`]).
    Gap(usize, usize),
}

/// A run of unchanged lines of one file, outside its hunks.
struct Gap {
    file: usize,
    lines: Vec<DiffLine>,
}

/// A run of lines highlighted in one go: a hunk (file, hunk) or a gap.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Block {
    Hunk(usize, usize),
    Gap(usize),
}

/// The commits a commit diff compares, to read its files' versions:
/// `old` names the tree before (the oldest commit's first parent), `new`
/// the commit after.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Revs {
    pub(crate) old: String,
    pub(crate) new: Oid,
}

impl Revs {
    /// From the first parent of `oldest` to `newest` (one commit: both).
    pub(crate) fn span(oldest: Oid, newest: Oid) -> Self {
        Self {
            old: format!("{}^", oldest.to_hex()),
            new: newest,
        }
    }

    /// From `start` (a commit's first parent, or the commit itself) to
    /// `newest`.
    pub(crate) fn from_start(start: archipel_model::ports::RangeStart, newest: Oid) -> Self {
        match start {
            archipel_model::ports::RangeStart::ParentOf(oldest) => Self::span(oldest, newest),
            archipel_model::ports::RangeStart::At(base) => Self {
                old: base.to_hex(),
                new: newest,
            },
        }
    }
}

/// A diff flattened into rows once, so the view renders only the visible
/// ones (a diff may hold tens of thousands of lines).
pub(crate) struct DiffDoc {
    pub(crate) files: Vec<FileDiff>,
    /// For a commit diff, the commits it compares.
    pub(crate) revs: Option<Revs>,
    /// The files from this index on are of other commits (the untracked
    /// files of a stash).
    tail: Option<(usize, Revs)>,
    rows: Vec<DiffRow>,
    /// The unchanged lines around the hunks, when the doc shows whole
    /// files.
    gaps: Vec<Gap>,
    /// The row to scroll to when first shown (a whole file: its first
    /// change), taken once.
    scroll_to: Mutex<Option<usize>>,
    /// Digits of the largest line number, so the gutter has one width.
    lineno_width: usize,
    /// The row with the longest line: the list measures it for the width
    /// it scrolls horizontally over.
    widest: usize,
    /// Per file, the line ending of its new side (from its added and
    /// context lines), with whether the change is only line endings.
    endings: Vec<Option<Endings>>,
    /// Selected changed lines. A reloaded diff is a new doc, so the
    /// selection never outlives the lines it names.
    selection: Mutex<LineSelection>,
    /// Selected text, kept like the line selection.
    text: Mutex<TextSelection>,
    /// The right-click menu: where it opened, on which row.
    menu: Mutex<Option<(Point<Pixels>, usize)>>,
    /// Syntax colors, per hunk or gap, computed as its lines are first
    /// shown; `None` for a file shown as plain text.
    colors: Mutex<HashMap<Block, Option<HunkColors>>>,
    /// The matches of the find bar's query (see [`find`]).
    found: Mutex<find::Found>,
    /// The rows side by side, once shown split (see [`split`]).
    split: OnceLock<Split>,
}

/// The syntax colors of one hunk, as far as its lines were highlighted.
struct HunkColors {
    /// The old side: context and removed lines.
    old: LineHighlighter,
    /// The new side: context and added lines.
    new: LineHighlighter,
    /// Spans of the hunk's first lines.
    lines: Vec<Spans>,
}

/// The line endings a file's diff shows.
#[derive(Clone, Copy)]
struct Endings {
    /// The ending most of the new side's lines have.
    new: LineEnding,
    /// Every removed line comes back added with only its ending changed.
    only: bool,
}

impl Endings {
    fn of(file: &FileDiff) -> Option<Self> {
        let (mut crlf, mut lf) = (0usize, 0usize);
        let (mut removed, mut added) = (Vec::new(), Vec::new());
        for line in file.hunks.iter().flat_map(|h| &h.lines) {
            if line.origin != LineOrigin::Removed {
                if line.content.ends_with('\r') {
                    crlf += 1;
                } else {
                    lf += 1;
                }
            }
            let text = line.content.trim_end_matches('\r');
            match line.origin {
                LineOrigin::Removed => removed.push((text, line.content.len())),
                LineOrigin::Added => added.push((text, line.content.len())),
                LineOrigin::Context => {}
            }
        }
        if crlf + lf == 0 {
            return None;
        }
        let only = !removed.is_empty()
            && removed.len() == added.len()
            && removed.iter().zip(&added).all(|(r, a)| r.0 == a.0)
            && removed.iter().zip(&added).any(|(r, a)| r.1 != a.1);
        Some(Self {
            new: if crlf > lf {
                LineEnding::Crlf
            } else {
                LineEnding::Lf
            },
            only,
        })
    }
}

/// Selected line indices, grouped by hunk index.
type Picks = Vec<(usize, Vec<usize>)>;

/// Changed lines selected in one file of a diff.
#[derive(Default)]
struct LineSelection {
    /// The file the lines belong to.
    file: usize,
    /// `(hunk, line)` pairs.
    lines: BTreeSet<(usize, usize)>,
    /// Row of the last plain or Ctrl click, where Shift+click extends from.
    anchor: Option<usize>,
}

/// A partial change of the working copy, on a hunk or the selected lines.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PartAction {
    Stage,
    Unstage,
    Discard,
}

impl PartAction {
    /// The actions offered on a working-copy side, in display order.
    fn for_side(side: DiffSide) -> &'static [Self] {
        match side {
            DiffSide::Unstaged => &[Self::Discard, Self::Stage],
            DiffSide::Staged => &[Self::Unstage],
        }
    }

    fn verb(self) -> &'static str {
        match self {
            Self::Stage => "Stage",
            Self::Unstage => "Unstage",
            Self::Discard => "Discard",
        }
    }

    /// Staging matches the index (old side); unstaging and discarding
    /// match the new side and apply in reverse.
    fn direction(self) -> PatchDirection {
        match self {
            Self::Stage => PatchDirection::Forward,
            Self::Unstage | Self::Discard => PatchDirection::Reverse,
        }
    }
}

impl DiffDoc {
    pub(crate) fn new(files: Vec<FileDiff>) -> Self {
        Self::with_gaps(files, Vec::new())
    }

    /// The diff of `files` showing whole files: per file, the unchanged
    /// lines around its hunks (`None`, or missing: the changes only).
    fn with_gaps(files: Vec<FileDiff>, gaps: Vec<Option<full::Gaps>>) -> Self {
        let mut rows = Vec::new();
        let mut runs = Vec::new();
        let mut max_lineno = 0;
        let mut first_change = None;
        let mut gaps = gaps.into_iter();
        for (f, file) in files.iter().enumerate() {
            let mut file_gaps = gaps
                .next()
                .flatten()
                .unwrap_or_default()
                .into_iter()
                .peekable();
            let mut push_gaps = |before: usize, rows: &mut Vec<DiffRow>, runs: &mut Vec<Gap>| {
                while let Some((_, lines)) = file_gaps.next_if(|(at, _)| *at <= before) {
                    let g = runs.len();
                    rows.extend((0..lines.len()).map(|l| DiffRow::Gap(g, l)));
                    runs.push(Gap { file: f, lines });
                }
            };
            rows.push(DiffRow::File(f));
            if file.binary {
                rows.push(DiffRow::Note(if is_image(file.display_path()) {
                    "Binary image · open the file to compare the images"
                } else {
                    "Binary file"
                }));
                continue;
            }
            if file.truncated {
                rows.push(DiffRow::Note("Diff too large to display"));
                continue;
            }
            for (h, hunk) in file.hunks.iter().enumerate() {
                push_gaps(h, &mut rows, &mut runs);
                if first_change.is_none() {
                    first_change = Some(rows.len());
                }
                rows.push(DiffRow::Hunk(f, h));
                rows.extend((0..hunk.lines.len()).map(|l| DiffRow::Line(f, h, l)));
                max_lineno = hunk
                    .lines
                    .iter()
                    .flat_map(|l| [l.old_lineno, l.new_lineno])
                    .flatten()
                    .fold(max_lineno, u32::max);
            }
            push_gaps(usize::MAX, &mut rows, &mut runs);
        }
        max_lineno = runs
            .iter()
            .filter_map(|g| g.lines.last())
            .flat_map(|l| [l.old_lineno, l.new_lineno])
            .flatten()
            .fold(max_lineno, u32::max);
        let scroll_to = first_change
            .filter(|_| !runs.is_empty())
            .map(|r| r.saturating_sub(3));
        let endings = files
            .iter()
            .map(|f| {
                (!f.binary && !f.truncated)
                    .then(|| Endings::of(f))
                    .flatten()
            })
            .collect();
        let mut doc = Self {
            files,
            revs: None,
            rows,
            gaps: runs,
            // A few lines before the first change stay in sight.
            tail: None,
            scroll_to: Mutex::new(scroll_to),
            lineno_width: max_lineno.to_string().len(),
            widest: 0,
            endings,
            selection: Mutex::default(),
            text: Mutex::default(),
            menu: Mutex::default(),
            colors: Mutex::default(),
            found: Mutex::default(),
            split: OnceLock::new(),
        };
        doc.widest = (0..doc.rows.len())
            .max_by_key(|&row| text_columns(doc.row_text(row)))
            .unwrap_or(0);
        doc
    }

    /// The rows side by side, paired once.
    fn split(&self) -> &Split {
        self.split.get_or_init(|| Split::of(self))
    }

    /// This diff, of the commits `revs`.
    pub(crate) fn with_revs(mut self, revs: Option<Revs>) -> Self {
        self.revs = revs;
        self
    }

    /// The files from index `first` on are of the commits `revs`.
    pub(crate) fn with_tail(mut self, first: usize, revs: Revs) -> Self {
        self.tail = Some((first, revs));
        self
    }

    /// The commits compared for file `file`.
    pub(crate) fn revs_of(&self, file: usize) -> Option<Revs> {
        match &self.tail {
            Some((first, revs)) if file >= *first => Some(revs.clone()),
            _ => self.revs.clone(),
        }
    }

    /// The lines of `block`, with the file they belong to.
    fn block_lines(&self, block: Block) -> (usize, &[DiffLine]) {
        match block {
            Block::Hunk(f, h) => (f, &self.files[f].hunks[h].lines),
            Block::Gap(g) => (self.gaps[g].file, &self.gaps[g].lines),
        }
    }

    /// The syntax colors of line `l` of `block`. A block is highlighted
    /// from its first line up to the one asked, once.
    fn spans(&self, block: Block, l: usize) -> Spans {
        let (f, lines) = self.block_lines(block);
        let mut colors = self.colors.lock().unwrap_or_else(PoisonError::into_inner);
        let entry = colors.entry(block).or_insert_with(|| {
            syntax::find(self.files[f].display_path()).map(|s| HunkColors {
                old: LineHighlighter::new(s),
                new: LineHighlighter::new(s),
                lines: Vec::new(),
            })
        });
        let Some(hunk) = entry else {
            return Spans::new();
        };
        while hunk.lines.len() <= l {
            let Some(line) = lines.get(hunk.lines.len()) else {
                return Spans::new();
            };
            let text = line.content.trim_end_matches('\r');
            let spans = match line.origin {
                LineOrigin::Context => {
                    hunk.old.line(text);
                    hunk.new.line(text)
                }
                LineOrigin::Removed => hunk.old.line(text),
                LineOrigin::Added => hunk.new.line(text),
            };
            hunk.lines.push(spans);
        }
        hunk.lines[l].clone()
    }

    /// Brings row `row` back into view, a few rows down, when the doc is
    /// shown again (after the editor a double-click on it opened).
    fn return_to(&self, row: usize) {
        *self
            .scroll_to
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(row.saturating_sub(RETURN_MARGIN));
    }

    /// The row to scroll to as the doc is first shown, once.
    fn take_scroll_to(&self) -> Option<usize> {
        self.scroll_to
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    fn selection(&self) -> std::sync::MutexGuard<'_, LineSelection> {
        self.selection
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The changed line shown on `row`, if any.
    fn changed_line(&self, row: usize) -> Option<(usize, usize, usize)> {
        match *self.rows.get(row)? {
            DiffRow::Line(f, h, l)
                if self.files[f].hunks[h].lines[l].origin != LineOrigin::Context =>
            {
                Some((f, h, l))
            }
            _ => None,
        }
    }

    fn is_selected(&self, f: usize, h: usize, l: usize) -> bool {
        let s = self.selection();
        s.file == f && s.lines.contains(&(h, l))
    }

    /// A click on `row`: plain selects that line alone (or clears it when
    /// it was the only one), `toggle` adds or removes it, `extend` selects
    /// the changed lines from the anchor to it.
    fn click_line(&self, row: usize, toggle: bool, extend: bool) {
        let Some((f, h, l)) = self.changed_line(row) else {
            return;
        };
        let mut s = self.selection();
        if s.file != f {
            *s = LineSelection {
                file: f,
                ..LineSelection::default()
            };
        }
        match s.anchor {
            Some(anchor) if extend => {
                let (from, to) = (anchor.min(row), anchor.max(row));
                for r in from..=to {
                    if let Some((rf, rh, rl)) = self.changed_line(r)
                        && rf == f
                    {
                        s.lines.insert((rh, rl));
                    }
                }
            }
            _ if toggle || extend => {
                if !s.lines.remove(&(h, l)) {
                    s.lines.insert((h, l));
                }
                s.anchor = Some(row);
            }
            _ => {
                let only = s.lines.len() == 1 && s.lines.contains(&(h, l));
                s.lines.clear();
                if !only {
                    s.lines.insert((h, l));
                }
                s.anchor = Some(row);
            }
        }
    }

    /// The selected lines grouped by hunk, with their file; `None` when
    /// nothing is selected.
    fn selected(&self) -> Option<(usize, Picks)> {
        let s = self.selection();
        let mut picks: Picks = Vec::new();
        for &(h, l) in &s.lines {
            match picks.last_mut() {
                Some((last, lines)) if *last == h => lines.push(l),
                _ => picks.push((h, vec![l])),
            }
        }
        (!picks.is_empty()).then_some((s.file, picks))
    }

    fn clear_selection(&self) {
        *self.selection() = LineSelection::default();
    }

    /// The working-copy line (1-based) shown at line `l` of hunk `h` of
    /// file `f`; a removed line maps to the line now in its place.
    fn new_line_at(&self, f: usize, h: usize, l: usize) -> u32 {
        let hunk = &self.files[f].hunks[h];
        let line = &hunk.lines[l];
        line.new_lineno.unwrap_or_else(|| {
            hunk.lines[..l]
                .iter()
                .rev()
                .find_map(|p| p.new_lineno)
                .map_or(hunk.new_start.max(1), |n| n + 1)
        })
    }

    /// Where the editor opens on file `f`: its first changed line.
    fn first_change(&self, f: usize) -> u32 {
        let hunks = &self.files[f].hunks;
        hunks
            .iter()
            .enumerate()
            .find_map(|(h, hunk)| {
                let l = hunk
                    .lines
                    .iter()
                    .position(|l| l.origin != LineOrigin::Context)?;
                Some(self.new_line_at(f, h, l))
            })
            .unwrap_or(1)
    }

    /// Whether file `f` can be edited: a text file still in the worktree.
    fn editable(&self, f: usize) -> bool {
        let file = &self.files[f];
        !file.binary && file.new_path.is_some()
    }
}

/// Builds the patch of `picks` in file `f` and runs `action` with it;
/// Discard waits for a second click on `arm_key`.
fn run_part<V: Staging>(
    v: &mut V,
    doc: &DiffDoc,
    f: usize,
    picks: &[(usize, Vec<usize>)],
    action: PartAction,
    arm_key: String,
    cx: &mut Context<V>,
) {
    let file = &doc.files[f];
    let patch = match selection_patch(file, picks, action.direction()) {
        Ok(p) => p,
        Err(e) => return v.report(e.to_string(), cx),
    };
    match action {
        PartAction::Discard => {
            let target = file.display_path().to_owned();
            arm_discard(v, arm_key, cx, move |a, repo, _| {
                a.discard_patch(repo, &target, &patch)
            });
        }
        PartAction::Stage | PartAction::Unstage => {
            let direction = action.direction();
            v.run_job(
                format!("{} lines", action.verb()),
                cx,
                Box::new(move |a, repo, _| a.apply_patch(repo, &patch, direction)),
            );
        }
    }
}

/// Columns `text` takes in the monospace font, a tab counted as 4.
pub(crate) fn text_columns(text: &str) -> usize {
    text.chars().map(|c| if c == '\t' { 4 } else { 1 }).sum()
}

/// A virtualized diff: only the visible rows are built each frame. With
/// `side`, hunk headers get stage / unstage / discard buttons and changed
/// lines can be selected; with `scroll`, the list can be scrolled from
/// outside. Lines longer than the view scroll horizontally (the list is as
/// wide as its longest line), or with `wrap` wrap at its width, each row as
/// tall as its line. With `split`, the old side shows on the left and the
/// new one on the right (see [`split`]), the text of both scrolling
/// sideways together unless it wraps.
pub(crate) fn diff_list<V: Staging>(
    id: SharedString,
    doc: Arc<DiffDoc>,
    side: Option<DiffSide>,
    scroll: Option<&UniformListScrollHandle>,
    wrap: bool,
    split: bool,
    cx: &mut Context<V>,
) -> AnyElement {
    let count = if split {
        doc.split().rows.len()
    } else {
        doc.rows.len()
    };
    let scroll_id = SharedString::from(format!("{id}-scroll"));
    let rows_doc = doc.clone();
    let widest = doc.widest;
    let sides = (split && !wrap).then(SideScroll::default);
    let rows_sides = sides.clone();
    let rows = if wrap {
        let view = cx.entity();
        Rows::Wrapped(Box::new(move |i, _window, cx| {
            view.update(cx, |this, cx| {
                let armed = this.panel().armed().map(str::to_owned);
                render_item(
                    &doc,
                    i,
                    split.then(|| px(0.0)),
                    side,
                    armed.as_deref(),
                    true,
                    cx,
                )
                .unwrap_or_else(|| div().into_any_element())
            })
        }))
    } else {
        let list = uniform_list(
            id,
            count,
            cx.processor(move |this: &mut V, range: Range<usize>, _window, cx| {
                let armed = this.panel().armed().map(str::to_owned);
                let shift = rows_sides.as_ref().map(SideScroll::shift);
                range
                    .filter_map(|i| render_item(&doc, i, shift, side, armed.as_deref(), false, cx))
                    .collect()
            }),
        );
        // Split, the text scrolls within each side: the list keeps the
        // view's width.
        Rows::Uniform(Box::new(if split {
            list
        } else {
            list.with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
                .with_width_from_item(Some(widest))
        }))
    };
    SelectableList {
        side_id: SharedString::from(format!("{scroll_id}-sides")),
        scroll_id,
        rows,
        scroll: scroll.cloned(),
        doc: rows_doc,
        view: cx.entity_id(),
        split,
        sides,
        actions: side.map_or(0, |side| PartAction::for_side(side).len()),
    }
    .into_any_element()
}

/// Item `i` of a diff's list: the doc's row `i`, or with `split` (how far
/// both sides are scrolled sideways) its split row `i`; `None` past the end.
fn render_item<V: Staging>(
    doc: &Arc<DiffDoc>,
    i: usize,
    split: Option<Pixels>,
    side: Option<DiffSide>,
    armed: Option<&str>,
    wrap: bool,
    cx: &mut Context<V>,
) -> Option<AnyElement> {
    let Some(shift) = split else {
        let row = *doc.rows.get(i)?;
        return Some(render_diff_row(doc, i, row, side, armed, wrap, None, cx));
    };
    match *doc.split().rows.get(i)? {
        SplitRow::Across(r) => Some(render_diff_row(
            doc,
            r,
            doc.rows[r],
            side,
            armed,
            wrap,
            None,
            cx,
        )),
        SplitRow::Pair(old, new) => {
            let mut half = |row: Option<usize>, half: Half| {
                let cell = div().flex_1().min_w_0().overflow_hidden();
                match row {
                    Some(r) => cell.child(render_diff_row(
                        doc,
                        r,
                        doc.rows[r],
                        side,
                        armed,
                        wrap,
                        Some(Cell { half, shift }),
                        cx,
                    )),
                    // No line on this side: a blank, in the gutter's color.
                    None => cell.min_h(code_row_height(cx)).bg(color(cx, T::BgPanel)),
                }
            };
            let (left, right) = (half(old, Half::Old), half(new, Half::New));
            Some(
                div()
                    .w_full()
                    .flex()
                    .when(!wrap, |row| row.h(code_row_height(cx)))
                    .child(left.border_r_1().border_color(color(cx, T::Border)))
                    .child(right)
                    .into_any_element(),
            )
        }
    }
}

/// Renders the row at an index of a wrapped diff.
type RenderRow = Box<dyn FnMut(usize, &mut Window, &mut App) -> AnyElement>;

/// A diff's rows, one line high or wrapped.
enum Rows {
    /// One line a row: the list is as wide as its longest line.
    Uniform(Box<UniformList>),
    /// Lines wrapped at the list's width, each row as tall as its line.
    Wrapped(RenderRow),
}

/// What scrolls a diff's list, per [`Rows`].
#[derive(Clone)]
enum Scroller {
    Uniform(UniformListScrollHandle),
    Wrapped(ListState),
}

/// A diff's list with what selecting its text needs around it: a scroll
/// handle a drag past the list's top or bottom edge scrolls, the button's
/// release heard anywhere, and the right-click menu.
#[derive(IntoElement)]
struct SelectableList {
    scroll_id: SharedString,
    side_id: SharedString,
    rows: Rows,
    scroll: Option<UniformListScrollHandle>,
    doc: Arc<DiffDoc>,
    /// The view drawing the list, redrawn as the selection changes.
    view: EntityId,
    /// The list shows the split rows (see [`split`]), not the doc's.
    split: bool,
    /// What scrolls both sides of a split diff sideways, its lines not
    /// wrapped.
    sides: Option<SideScroll>,
    /// How many buttons the gutters have room for.
    actions: usize,
}

impl RenderOnce for SelectableList {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (doc, view, split) = (self.doc, self.view, self.split);
        // The doc's rows are scrolled to by their index: split, by the
        // split row showing them.
        let scroll_to = doc
            .take_scroll_to()
            .map(|row| if split { doc.split().row_of(row) } else { row });
        let items = if split {
            doc.split().rows.len()
        } else {
            doc.rows.len()
        };
        let (body, scroller) = match self.rows {
            Rows::Uniform(list) => {
                let handle = self.scroll.unwrap_or_else(|| {
                    window
                        .use_keyed_state(
                            SharedString::from(format!("{}-handle", self.scroll_id)),
                            cx,
                            |_, _| UniformListScrollHandle::new(),
                        )
                        .read(cx)
                        .clone()
                });
                if let Some(row) = scroll_to {
                    handle.scroll_to_item(row, ScrollStrategy::Top);
                }
                let body = scroll_list(self.scroll_id, *list)
                    .handle(&handle)
                    .horizontal()
                    .into_any_element();
                (body, Scroller::Uniform(handle))
            }
            Rows::Wrapped(render) => {
                let state = wrapped_state(&self.scroll_id, &doc, items, window, cx);
                if let Some(row) = scroll_to {
                    state.scroll_to(ListOffset {
                        item_ix: row,
                        offset_in_item: px(0.0),
                    });
                }
                let body = div()
                    .id(self.scroll_id)
                    .relative()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .child(list(state.clone(), render).flex_1())
                    .vertical_scrollbar(&state)
                    .into_any_element();
                (body, Scroller::Wrapped(state))
            }
        };
        let body = match self.sides {
            Some(sides) => {
                let ruler = split::ruler(&doc, self.actions, cx);
                side_scroll(self.side_id, body, ruler, &sides, view, window, cx)
            }
            None => body,
        };
        let menu = doc
            .menu()
            .map(|(at, row)| render_menu(&doc, at, row, view, cx));
        let edges = drag_edges(doc.clone(), scroller, split, view);
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(body)
            .child(edges)
            .children(menu)
    }
}

/// What a drag selecting text needs while it leaves the list: its moves
/// past the edges scroll the list (not a `split` one), and the button's
/// release is heard anywhere.
fn drag_edges(
    doc: Arc<DiffDoc>,
    handle: Scroller,
    split: bool,
    view: EntityId,
) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, (), window, cx| {
            if !doc.text_selection().dragging {
                return;
            }
            let row_h = code_row_height(cx);
            let moved = doc.clone();
            window.on_mouse_event(move |e: &MouseMoveEvent, phase, _, cx| {
                if phase != DispatchPhase::Bubble {
                    return;
                }
                if e.pressed_button != Some(MouseButton::Left) {
                    moved.release(); // released out of the window
                    cx.notify(view);
                } else if !split && drag_past_edge(&moved, &handle, bounds, row_h, e.position) {
                    cx.notify(view);
                }
            });
            window.on_mouse_event(move |e: &MouseUpEvent, phase, _, cx| {
                if phase == DispatchPhase::Bubble && e.button == MouseButton::Left {
                    doc.release();
                    cx.notify(view);
                }
            });
        },
    )
    .absolute()
    .size_full()
}

/// The scroll state of the wrapped list kept under `id`, for `doc` shown
/// in `items` rows. A new doc (the diff reloaded once lines are staged,
/// say) is measured again but keeps the place scrolled to.
fn wrapped_state(
    id: &SharedString,
    doc: &Arc<DiffDoc>,
    items: usize,
    window: &mut Window,
    cx: &mut App,
) -> ListState {
    let shows = (Arc::as_ptr(doc).addr(), items);
    let row_h = code_row_height(cx);
    let kept = window.use_keyed_state(SharedString::from(format!("{id}-wrapped")), cx, |_, _| {
        (None, ListState::new(0, ListAlignment::Top, px(400.0)))
    });
    kept.update(cx, |(shown, state), _| {
        if *shown != Some(shows) {
            let top = state.logical_scroll_top();
            // Unmeasured rows count one line high, for the scrollbar.
            state.reset_with_uniform_height(shows.1, row_h);
            state.scroll_to(top);
            *shown = Some(shows);
        }
        state.clone()
    })
}

/// A drag held above or below the list scrolls it that way, the
/// selection following to the first or last row shown; held left or right
/// of a list one line a row, it scrolls sideways (the selection follows as
/// the pointer comes back over the text). Whether it did.
fn drag_past_edge(
    doc: &DiffDoc,
    scroller: &Scroller,
    bounds: Bounds<Pixels>,
    row_h: Pixels,
    at: Point<Pixels>,
) -> bool {
    match scroller {
        Scroller::Uniform(handle) => drag_past_uniform(doc, handle, bounds, row_h, at),
        Scroller::Wrapped(state) => drag_past_wrapped(doc, state, bounds, row_h, at),
    }
}

/// [`drag_past_edge`] on a wrapped list, whose rows are as tall as their
/// lines: the last row shown is found from where the list laid them out.
fn drag_past_wrapped(
    doc: &DiffDoc,
    state: &ListState,
    bounds: Bounds<Pixels>,
    row_h: Pixels,
    at: Point<Pixels>,
) -> bool {
    let rows = doc.rows.len();
    if rows == 0 {
        return false;
    }
    // Faster the further past the edge, up to three lines a move.
    let step = if at.y < bounds.top() {
        -(bounds.top() - at.y).min(row_h * 3.0)
    } else if at.y > bounds.bottom() {
        (at.y - bounds.bottom()).min(row_h * 3.0)
    } else {
        return false;
    };
    // Within the list: scrolling past its end would leave a blank.
    let scrolled = -state.scroll_px_offset_for_scrollbar().y;
    let max = state.max_offset_for_scrollbar().y;
    let step = step.max(-scrolled).min((max - scrolled).max(px(0.0)));
    let before = state.logical_scroll_top();
    state.scroll_by(step);
    let top = state.logical_scroll_top();
    let caret = if at.y < bounds.top() {
        Caret::new(top.item_ix.min(rows - 1), 0)
    } else {
        let mut last = top.item_ix.min(rows - 1);
        while last + 1 < rows
            && let Some(b) = state.bounds_for_item(last + 1)
            && b.top() < bounds.bottom()
        {
            last += 1;
        }
        Caret::new(last, doc.row_text(last).len())
    };
    let moved = doc.drag_to(caret);
    moved || top != before
}

/// [`drag_past_edge`] on a list one line a row.
fn drag_past_uniform(
    doc: &DiffDoc,
    handle: &UniformListScrollHandle,
    bounds: Bounds<Pixels>,
    row_h: Pixels,
    at: Point<Pixels>,
) -> bool {
    let rows = doc.rows.len();
    if rows == 0 || row_h <= px(0.0) {
        return false;
    }
    let scroll = handle.0.borrow().base_handle.clone();
    let offset = scroll.offset();
    // Sideways, at the same pace.
    let x = if at.x < bounds.left() {
        (offset.x + (bounds.left() - at.x).min(row_h * 3.0)).min(px(0.0))
    } else if at.x > bounds.right() {
        (offset.x - (at.x - bounds.right()).min(row_h * 3.0)).max(-scroll.max_offset().x)
    } else {
        offset.x
    };
    if x != offset.x && (bounds.top()..=bounds.bottom()).contains(&at.y) {
        scroll.set_offset(point(x, offset.y));
        return true;
    }
    let row_at = |y: Pixels| {
        // Rows are counted from the top; a fraction is the row it is in.
        let i = (y / row_h).floor().max(0.0);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let i = i as usize;
        i.min(rows - 1)
    };
    // Faster the further past the edge, up to three rows a move.
    let (y, caret) = if at.y < bounds.top() {
        let y = (offset.y + (bounds.top() - at.y).min(row_h * 3.0)).min(px(0.0));
        (y, Caret::new(row_at(-y), 0))
    } else if at.y > bounds.bottom() {
        let step = (at.y - bounds.bottom()).min(row_h * 3.0);
        let y = (offset.y - step).max(-scroll.max_offset().y);
        let last = row_at(-y + bounds.size.height - px(1.0));
        (y, Caret::new(last, doc.row_text(last).len()))
    } else {
        return false;
    };
    scroll.set_offset(point(x, y));
    doc.drag_to(caret);
    true
}

/// The text position under `at` on the line of `row`, laid out as
/// `layout`. Past the list's right edge it is the end of what is shown
/// there; the list scrolls horizontally for the rest.
fn caret_at(doc: &DiffDoc, row: usize, layout: &TextLayout, at: Point<Pixels>) -> Caret {
    let len = doc.row_text(row).len();
    // On the text itself, whatever the height in the row; a wrapped line
    // spans several.
    let text = layout.bounds();
    let y = at.y.min(text.bottom() - px(1.0)).max(text.top());
    let col = match layout.index_for_position(point(at.x, y)) {
        Ok(i) | Err(i) => i,
    };
    Caret::new(row, col.min(len))
}

/// The right-click menu on row `row`: Copy and Copy as patch with a text
/// selection, Copy line on a line, Copy hunk in a hunk.
fn render_menu(
    doc: &Arc<DiffDoc>,
    at: Point<Pixels>,
    row: usize,
    view: EntityId,
    cx: &App,
) -> AnyElement {
    let mut items: Vec<(&'static str, String)> = Vec::new();
    if let Some(text) = doc.selected_text() {
        items.push(("Copy", text));
    }
    if let Some(patch) = doc.selected_patch() {
        items.push(("Copy as patch", patch));
    }
    if doc.line_at(row).is_some() {
        items.push(("Copy line", doc.row_text(row).to_owned()));
    }
    if let Some(hunk) = doc.hunk_rows(row) {
        items.push(("Copy hunk", doc.patch_text(hunk)));
    }
    let close = doc.clone();
    let entries = items.into_iter().map(|(label, text)| {
        let doc = doc.clone();
        menu_item(
            SharedString::from(format!("diff-menu-{label}")),
            label,
            false,
            cx,
        )
        .on_click(move |_, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
            doc.close_menu();
            cx.notify(view);
        })
    });
    popup_at(
        at,
        context_menu(cx)
            .on_mouse_down_out(move |_, _, cx| {
                close.close_menu();
                cx.notify(view);
            })
            .children(entries),
    )
    .into_any_element()
}

/// A key on a view showing the diff `doc`: Ctrl+C copies the selected
/// text (Ctrl+Shift+C as a patch); Ctrl+F opens the find bar, F3 and
/// Shift+F3 go through its matches; Esc closes the right-click menu, else
/// drops the selected text. Whether the key was used.
pub(crate) fn on_key<V: Staging>(
    v: &mut V,
    doc: &Arc<DiffDoc>,
    e: &KeyDownEvent,
    window: &mut Window,
    cx: &mut Context<V>,
) -> bool {
    // The diff is not shown while its file is edited or merged.
    if v.panel().edit.is_some() || v.panel().merge.is_some() {
        return false;
    }
    let doc = &full::cached(v, doc);
    let m = e.keystroke.modifiers;
    let used = match e.keystroke.key.as_str() {
        "c" if (m.control || m.platform) && !m.alt => {
            let text = if m.shift {
                doc.selected_patch()
            } else {
                doc.selected_text()
            };
            let Some(text) = text else {
                return false;
            };
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            true
        }
        "f" if (m.control || m.platform) && !m.alt && !m.shift => {
            find::open(v, window, cx);
            true
        }
        "f3" if v.panel().find.is_some() && !(m.control || m.platform || m.alt) => {
            doc.step_find(!m.shift);
            true
        }
        "escape" if unmodified(m) => {
            doc.close_menu() || {
                let had = doc.has_text();
                doc.clear_text();
                had
            }
        }
        _ => false,
    };
    if used {
        cx.notify();
    }
    used
}

/// Renders one row of a flattened diff: one line high, or with `wrap` a
/// line's row as tall as its wrapped line; a line in a `cell` of a split
/// diff is numbered for that side only.
#[allow(clippy::too_many_arguments)] // the row and how it is shown
fn render_diff_row<V: Staging>(
    doc: &Arc<DiffDoc>,
    index: usize,
    row: DiffRow,
    side: Option<DiffSide>,
    armed: Option<&str>,
    wrap: bool,
    cell: Option<Cell>,
    cx: &mut Context<V>,
) -> AnyElement {
    let base = div()
        .w_full()
        .h(code_row_height(cx))
        .line_height(code_row_height(cx))
        .flex()
        .items_center()
        .px_2()
        .whitespace_nowrap()
        .overflow_hidden();
    match row {
        DiffRow::File(f) => {
            let file = &doc.files[f];
            let (added, removed) = file.line_stats();
            base.justify_between()
                .bg(color(cx, T::BgPanel))
                .border_t_1()
                .border_color(color(cx, T::BorderSubtle))
                .child(div().truncate().child(file.display_path().to_owned()))
                .child(
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(color(cx, T::FgMuted))
                        .child(format!("+{added} −{removed}")),
                )
                .into_any_element()
        }
        DiffRow::Note(note) => base
            .text_color(color(cx, T::FgMuted))
            .child(note)
            .into_any_element(),
        DiffRow::Hunk(f, h) => render_hunk_header(base, doc, index, (f, h), side, armed, cx),
        DiffRow::Line(..) | DiffRow::Gap(..) => {
            render_line_row(doc, index, row, side, armed, wrap, cell, cx)
        }
    }
}

/// The key a line's Discard button arms.
fn line_arm_key(doc: &DiffDoc, (f, h, l): (usize, usize, usize)) -> String {
    format!("\0line-{}-{h}-{l}", doc.files[f].display_path())
}

/// The room of `count` buttons at the start of a line's gutter.
#[allow(clippy::cast_precision_loss)] // one or two buttons
fn actions_slot(count: usize) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(2.0))
        .w(px(18.0 * count as f32))
}

/// The buttons of a working-copy line, at the start of its gutter: one
/// per action on `side` (Discard, Stage or Unstage), on the changed line
/// `target` alone. Shown while the mouse is over the row named `group`,
/// an armed Discard until it fires or times out. Without `target` (an
/// unchanged line) the slot stays empty, as wide, to keep the gutters in
/// line.
fn line_actions<V: Staging>(
    doc: &Arc<DiffDoc>,
    side: DiffSide,
    target: Option<(usize, usize, usize)>,
    armed: Option<&str>,
    group: &SharedString,
    cx: &mut Context<V>,
) -> Div {
    let actions = PartAction::for_side(side);
    let slot = actions_slot(actions.len());
    let Some(target @ (f, h, l)) = target else {
        return slot;
    };
    let key = line_arm_key(doc, target);
    let danger = color(cx, T::StatusError);
    slot.children(actions.iter().map(|&action| {
        let (icon, tooltip) = match action {
            PartAction::Stage => (IconName::Plus, "Stage this line"),
            PartAction::Unstage => (IconName::Minus, "Unstage this line"),
            PartAction::Discard => (IconName::Undo2, "Discard this line (click twice)"),
        };
        let lit = action == PartAction::Discard && armed == Some(key.as_str());
        let (doc, key) = (doc.clone(), key.clone());
        icon_button(
            SharedString::from(format!("line-{}-{f}-{h}-{l}", action.verb())),
            icon,
            tooltip,
            cx,
        )
        // Slim enough for the diff's tight rows.
        .p(px(1.0))
        .when(lit, |b| b.bg(danger.opacity(0.35)))
        .when(!lit, |b| {
            b.opacity(0.0)
                .group_hover(group.clone(), |s| s.opacity(1.0))
        })
        // Neither picks the line nor starts selecting its text.
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(move |v: &mut V, _: &ClickEvent, _, cx| {
            cx.stop_propagation();
            run_part(v, &doc, f, &[(h, vec![l])], action, key.clone(), cx);
        }))
    }))
}

/// A diff line's row, or an unchanged line's around the hunks: changed
/// lines can be picked on a working copy, or staged, unstaged or discarded
/// alone with the buttons the mouse over them shows, and a double-click on
/// any line edits the file (from a commit's diff, as it is in the working
/// copy).
#[allow(clippy::too_many_arguments)] // the row and how it is shown
fn render_line_row<V: Staging>(
    doc: &Arc<DiffDoc>,
    index: usize,
    row: DiffRow,
    side: Option<DiffSide>,
    armed: Option<&str>,
    wrap: bool,
    cell: Option<Cell>,
    cx: &mut Context<V>,
) -> AnyElement {
    let (block, l) = match row {
        DiffRow::Line(f, h, l) => (Block::Hunk(f, h), l),
        DiffRow::Gap(g, l) => (Block::Gap(g), l),
        _ => return div().into_any_element(),
    };
    let (f, lines) = doc.block_lines(block);
    let line = &lines[l];
    let picked = match block {
        Block::Hunk(_, h) if line.origin != LineOrigin::Context => Some(h),
        _ => None,
    };
    let edit_at = match block {
        Block::Hunk(_, h) => doc.new_line_at(f, h, l),
        Block::Gap(_) => line.new_lineno.unwrap_or(1),
    };
    let selectable = side.is_some() && picked.is_some();
    let selected = picked.is_some_and(|h| selectable && doc.is_selected(f, h, l));
    let spans = doc.spans(block, l);
    let text = doc
        .text_selection()
        .on_row(index, doc.row_text(index).len());
    let marks = doc.find_marks(index);
    // An unchanged line shows on both halves of a split diff.
    let group = SharedString::from(match cell.map(|c| c.half) {
        None => format!("diff-line-{index}"),
        Some(Half::Old) => format!("diff-line-{index}-old"),
        Some(Half::New) => format!("diff-line-{index}-new"),
    });
    let actions = side.map(|side| {
        let target = picked.map(|h| (f, h, l));
        line_actions(doc, side, target, armed, &group, cx)
    });
    let (row, layout) = diff_line_row(
        line,
        &spans,
        doc.lineno_width,
        selected,
        text,
        &marks,
        actions,
        wrap,
        cell,
        cx,
    );
    // A commit's diff edits the file as it is in the working copy.
    let editable = doc.editable(f);
    let row = text_handlers(
        row.group(group.clone()).id(group),
        doc,
        index,
        layout,
        editable,
        cx,
    );
    if !selectable && !editable {
        return row.into_any_element();
    }
    let doc = doc.clone();
    row.when(selectable, Styled::cursor_pointer)
        .on_click(cx.listener(move |v: &mut V, e: &ClickEvent, window, cx| {
            // A drag (or Shift+click) selected text: no click.
            if doc.text_selection().dragged {
                return;
            }
            if editable && e.click_count() >= 2 {
                // The first click of the two selected the line.
                doc.clear_selection();
                let file = doc.files[f].display_path().to_owned();
                if side.is_some() {
                    file_edit::open(v, file, edit_at, window, cx);
                } else {
                    doc.return_to(index);
                    v.edit_from_commit(file, edit_at, window, cx);
                }
                return;
            }
            if selectable {
                let m = e.modifiers();
                doc.click_line(index, m.control || m.platform, m.shift);
                cx.notify();
            }
        }))
        .into_any_element()
}

/// A hunk's header row: its range and function, with the stage /
/// unstage / discard buttons on a working copy; a right-click opens the
/// menu (Copy hunk).
fn render_hunk_header<V: Staging>(
    base: Div,
    doc: &Arc<DiffDoc>,
    index: usize,
    (f, h): (usize, usize),
    side: Option<DiffSide>,
    armed: Option<&str>,
    cx: &mut Context<V>,
) -> AnyElement {
    let file = &doc.files[f];
    let hunk = &file.hunks[h];
    let mut header = base
        .justify_between()
        .text_xs()
        .text_color(color(cx, T::FgSubtle))
        .child(format!(
            "@@ -{},{} +{},{} @@ {}",
            hunk.old_start, hunk.old_lines, hunk.new_start, hunk.new_lines, hunk.header
        ));
    if let Some(side) = side {
        let path = file.display_path();
        let buttons = PartAction::for_side(side).iter().map(|&action| {
            let key = format!("\0hunk-{path}-{h}");
            let label = if action == PartAction::Discard && armed == Some(key.as_str()) {
                "Discard hunk?".to_owned()
            } else {
                format!("{} hunk", action.verb())
            };
            let doc = doc.clone();
            button(
                SharedString::from(format!("hunk-{}-{path}-{h}", action.verb())),
                label,
                cx,
            )
            // Slim enough for the diff's tight rows.
            .py_0()
            .line_height(code_row_height(cx) - px(4.0))
            // The patch is built on click, not on every frame.
            .on_click(cx.listener(move |v: &mut V, _, _, cx| {
                let all = (0..doc.files[f].hunks[h].lines.len()).collect();
                run_part(v, &doc, f, &[(h, all)], action, key.clone(), cx);
            }))
        });
        header = header.child(div().flex().flex_none().gap_1().children(buttons));
    }
    let doc = doc.clone();
    header
        .id(SharedString::from(format!("diff-hunk-{index}")))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |v: &mut V, e: &MouseDownEvent, window, cx| {
                doc.open_menu(e.position, index);
                v.keys_focus().focus(window, cx);
                cx.notify();
            }),
        )
        .into_any_element()
}

/// The mouse on a diff line's row: a press starts selecting text (a
/// double-click a word, a triple-click the line, Shift extends), a move
/// with the button held drags the selection, a right-click opens the
/// menu. On an `editable` file a double-click edits instead.
fn text_handlers<V: Staging>(
    row: Stateful<Div>,
    doc: &Arc<DiffDoc>,
    index: usize,
    layout: TextLayout,
    editable: bool,
    cx: &mut Context<V>,
) -> Stateful<Div> {
    let (down, moved, right) = (doc.clone(), doc.clone(), doc.clone());
    let held = layout.clone();
    row.on_mouse_down(
        MouseButton::Left,
        cx.listener(move |v: &mut V, e: &MouseDownEvent, window, cx| {
            down.close_menu();
            if editable && e.click_count >= 2 {
                return;
            }
            let at = caret_at(&down, index, &layout, e.position);
            down.press(at, e.click_count, e.modifiers.shift);
            // Ctrl+C reaches the view's keys from there.
            v.keys_focus().focus(window, cx);
            cx.notify();
        }),
    )
    .on_mouse_move(cx.listener(move |_v: &mut V, e: &MouseMoveEvent, _, cx| {
        if !moved.text_selection().dragging {
            return;
        }
        if e.pressed_button != Some(MouseButton::Left) {
            moved.release(); // released out of the view
            cx.notify();
        } else if moved.drag_to(caret_at(&moved, index, &held, e.position)) {
            cx.notify();
        }
    }))
    .on_mouse_down(
        MouseButton::Right,
        cx.listener(move |v: &mut V, e: &MouseDownEvent, window, cx| {
            right.open_menu(e.position, index);
            v.keys_focus().focus(window, cx);
            cx.notify();
        }),
    )
}

/// One line of a hunk: line-number gutter, +/- marker, then the file's
/// text, colored by `spans`, with the `text` selected on it (and whether
/// its line break is) drawn over them, and the text's layout. A
/// `selected` line has its gutter in the accent color. The gutter starts
/// with `actions`, a working-copy line's buttons. With `wrap` the text
/// wraps at the row's width, the row growing as tall as it. In a `cell` of a
/// split diff, the gutter has that side's line number only, and stays while
/// the text is scrolled sideways.
#[allow(clippy::too_many_arguments)] // a line and its marks
fn diff_line_row(
    line: &DiffLine,
    spans: &[(Range<usize>, T)],
    lineno_width: usize,
    selected: bool,
    text: Option<(Range<usize>, bool)>,
    marks: &[(Range<usize>, bool)],
    actions: Option<Div>,
    wrap: bool,
    cell: Option<Cell>,
    cx: &App,
) -> (Div, TextLayout) {
    let row_h = code_row_height(cx);
    let base = div()
        .w_full()
        .min_h(row_h)
        .line_height(row_h)
        .flex()
        // Wrapped, the gutter stretches down along the line.
        .when(!wrap, |row| row.h(row_h).items_center().whitespace_nowrap())
        .overflow_hidden();
    let bg = match line.origin {
        LineOrigin::Added => Some(color(cx, T::DiffAddBg)),
        LineOrigin::Removed => Some(color(cx, T::DiffDelBg)),
        LineOrigin::Context => None,
    };
    // Over the syntax and diff colors, in light and dark themes alike.
    let sel_bg = color(cx, T::Accent).opacity(0.35);
    // The find bar's matches must stand out over the syntax and diff
    // colors: the current one solid, its text in the app background color
    // (the pair the theme editor checks for contrast); the others a
    // stronger tint, underlined.
    let found = color(cx, T::StatusWarning);
    let on_found = color(cx, T::BgApp);
    let range = text.as_ref().map(|(r, _)| r);
    let styled = StyledText::new(line.content.trim_end_matches('\r').to_owned()).with_highlights(
        find::with_marks(select::runs(spans, range), marks)
            .into_iter()
            .map(|(range, token, selected, mark)| {
                let syntax = token.map(|t| color(cx, t));
                let (background, fg, underline) = match (selected, mark) {
                    (true, _) => (Some(sel_bg), syntax, None),
                    (false, Some(true)) => (Some(found), Some(on_found), None),
                    (false, Some(false)) => (
                        Some(found.opacity(0.45)),
                        syntax,
                        Some(UnderlineStyle {
                            thickness: px(1.0),
                            color: Some(found),
                            wavy: false,
                        }),
                    ),
                    (false, None) => (None, syntax, None),
                };
                let style = HighlightStyle {
                    color: fg,
                    background_color: background,
                    underline,
                    ..HighlightStyle::default()
                };
                (range, style)
            }),
    );
    let layout = styled.layout().clone();
    let row = base
        .font_family(mono_font(cx))
        .text_xs()
        .when_some(bg, gpui_kit::Styled::bg)
        .child(line_gutter(
            line,
            lineno_width,
            selected,
            actions,
            wrap,
            cell.map(|c| c.half),
            cx,
        ));
    // Wrapped, the text gives way to the row's width (the line-break mark
    // still follows it).
    let text_part = div()
        .pl_2()
        .when(wrap, Styled::min_w_0)
        .cursor_text()
        .child(styled);
    let break_mark = text.is_some_and(|(_, line_break)| line_break).then(|| {
        div()
            .flex_none()
            .w(px(6.0))
            .h(code_row_height(cx) * 0.7)
            .bg(sel_bg)
    });
    let row = match cell {
        // Scrolled sideways, the text goes under the gutter.
        Some(cell) if !wrap => row.child(shifted(
            cell.shift,
            div().child(text_part.flex_none()).children(break_mark),
        )),
        _ => row.child(text_part).children(break_mark),
    };
    (row, layout)
}

/// A diff line's gutter: its `actions`, line numbers (on one `half` of a
/// split diff, that side's only) and marker. It sits apart from the file's
/// text, on the panel color behind a separator: the marker must not read as
/// part of the line.
fn line_gutter(
    line: &DiffLine,
    lineno_width: usize,
    selected: bool,
    actions: Option<Div>,
    wrap: bool,
    half: Option<Half>,
    cx: &App,
) -> Div {
    let (marker, marker_fg) = match line.origin {
        LineOrigin::Added => ("+", T::DiffAddFg),
        LineOrigin::Removed => ("-", T::DiffDelFg),
        LineOrigin::Context => (" ", T::FgSubtle),
    };
    // The font is monospace, so padding aligns the gutter.
    let width = lineno_width;
    let number = |n: Option<u32>| n.map_or_else(String::new, |n| n.to_string());
    div()
        .flex_none()
        .when(!wrap, |gutter| gutter.h_full().items_center())
        .flex()
        .whitespace_nowrap()
        .gap_2()
        .px_2()
        .bg(color(cx, if selected { T::Accent } else { T::BgPanel }))
        .border_r_1()
        .border_color(color(cx, T::BorderSubtle))
        .text_color(color(cx, if selected { T::AccentFg } else { T::FgSubtle }))
        .children(actions)
        .child(match half {
            None => format!(
                "{:>width$} {:>width$}",
                number(line.old_lineno),
                number(line.new_lineno)
            ),
            Some(Half::Old) => format!("{:>width$}", number(line.old_lineno)),
            Some(Half::New) => format!("{:>width$}", number(line.new_lineno)),
        })
        .child(
            div()
                .text_color(color(cx, if selected { T::AccentFg } else { marker_fg }))
                .child(marker),
        )
}

/// An open diff with its header (title, note, keys), in place of the
/// graph or the dashboard rows; `doc` is `None` while it loads.
#[allow(clippy::too_many_arguments)] // the header's parts, then the diff
pub(crate) fn render_open<V: Staging>(
    v: &mut V,
    title: String,
    note: &str,
    side: Option<DiffSide>,
    doc: Option<Arc<DiffDoc>>,
    extra: Option<AnyElement>,
    window: &mut gpui_kit::Window,
    cx: &mut Context<V>,
) -> AnyElement {
    // A conflicted working-copy file opens in the merge view instead.
    if side.is_some() && merge_view::is_conflicted(v, &title) {
        return merge_view::render(v, &title, window, cx);
    }
    merge_view::forget(v, None);
    let id = SharedString::from(format!("open-diff-{note}-{title}"));
    // A working-copy diff is titled with its file.
    let editing = file_edit::current(v, side.map(|_| title.as_str()), cx);
    let (image, svg) = image_part(v, side, doc.as_ref(), editing, cx);
    let (id, doc, full_file) = whole_file(v, id, doc, side, !editing && image.is_none(), cx);
    // Hunk / Inline / Split, while the diff shows as lines.
    let lines = !editing && image.is_none() && doc.as_ref().is_some_and(|d| !d.rows.is_empty());
    let split = lines && v.panel().split;
    // The rest of a file new in the index shows whole, never as hunks.
    let forced = lines && full_file.is_none() && full::forced(v);
    let layout = lines.then(|| Layout::shown(full_file, split, forced));
    // Each layout keeps its own scroll.
    let id = if split {
        SharedString::from(format!("{id}-split"))
    } else {
        id
    };
    let keys = keys_hint(side, image.is_some());
    // Wrap, while the diff shows as lines.
    let wrap = (!editing && image.is_none() && doc.as_ref().is_some_and(|d| !d.rows.is_empty()))
        .then_some(v.panel().wrap);
    let selection = side.filter(|_| !editing).zip(
        doc.as_ref()
            .and_then(|d| d.selected().map(|s| (d.clone(), s))),
    );
    // Edit, on a working-copy diff of a text file still in the worktree.
    let edit_at = side
        .filter(|_| !editing)
        .and(doc.as_ref())
        .and_then(|d| (d.files.len() == 1 && d.editable(0)).then(|| d.first_change(0)));
    // Line-ending conversion, on an unstaged diff of a text file still in
    // the worktree: the side whose new lines are the file's.
    let endings = side
        .filter(|&s| !editing && s == DiffSide::Unstaged)
        .and(doc.as_ref())
        // `then`, not `then_some`: an empty diff (a file just discarded)
        // has no `endings[0]`.
        .and_then(|d| (d.files.len() == 1 && d.editable(0)).then(|| d.endings[0]))
        .flatten();
    // A one-file diff of a deleted file says so: all-red lines alone read
    // like an edit that removed everything.
    let deleted = doc
        .as_ref()
        .is_some_and(|d| d.files.len() == 1 && d.files[0].kind == ChangeKind::Deleted);
    let edit_bar = if editing {
        file_edit::render_bar(v, cx)
    } else {
        None
    };
    let header = div()
        .flex()
        .flex_none()
        .items_center()
        .gap_2()
        .px_2()
        .py_1()
        .border_b_1()
        .border_color(color(cx, T::BorderSubtle))
        .when(deleted, |header| header.child(deleted_badge(cx)))
        .child(div().flex_1().min_w_0().truncate().child(title.clone()))
        // What comes and goes while working on the file (the line
        // selection, the line endings, the note) right after the title,
        // which gives way to it: the buttons after them stay put at the
        // right edge.
        .when_some(selection, |header, (side, (doc, (f, picks)))| {
            header.child(selection_bar(v, side, &doc, f, picks, cx))
        })
        .when_some(endings, |header, endings| {
            header.child(endings_bar(title.clone(), endings, cx))
        })
        .when(!editing, |header| {
            header.child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(color(cx, T::FgMuted))
                    .child(format!("{note} · {keys}")),
            )
        })
        .when_some(svg, |header, shown| header.child(svg_button(shown, cx)))
        .when_some(layout, |h, layout| h.child(layout_chips(layout, cx)))
        .when_some(wrap, |h, on| h.child(wrap_button(on, cx)))
        .when(!editing, |header| header.children(extra))
        .when_some(edit_at, |header, line| {
            header.child(button("diff-edit", "Edit", cx).on_click(cx.listener(
                move |v: &mut V, _, window, cx| {
                    file_edit::open(v, title.clone(), line, window, cx);
                },
            )))
        })
        .children(edit_bar);
    let find_bar = doc
        .as_ref()
        .filter(|d| !editing && image.is_none() && !d.rows.is_empty())
        .and_then(|d| find::render_bar(v, d, cx));
    let body = match (doc, image) {
        _ if editing => file_edit::render_body(v, cx),
        (_, Some(image)) => image.into_any_element(),
        (Some(doc), None) if doc.rows.is_empty() => body_note(empty_note(side), cx),
        (Some(doc), None) => diff_list(id, doc, side, None, v.panel().wrap, split, cx),
        (None, None) => body_note("Loading diff…", cx),
    };
    div()
        .flex_1()
        .min_w(px(0.0))
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(header)
        .children(find_bar)
        .child(body)
        .into_any_element()
}

/// The "deleted" badge before the title of a deleted file's diff.
fn deleted_badge<V>(cx: &mut Context<V>) -> Div {
    let del = color(cx, T::DiffDelFg);
    div()
        .flex_none()
        .px_1()
        .text_xs()
        .text_color(del)
        .border_1()
        .border_color(del)
        .rounded_sm()
        .child("deleted")
}

/// A muted note in place of an open diff's lines.
fn body_note<V>(note: &'static str, cx: &mut Context<V>) -> AnyElement {
    div()
        .p_3()
        .text_color(color(cx, T::FgMuted))
        .child(note)
        .into_any_element()
}

/// What an open diff with no lines says in their place. Git can list a
/// working-copy file as modified while its content matches the index: the
/// index keeps a stale size for it (say, from before its line endings were
/// converted back), so `git status` takes it as changed without reading it,
/// while `git diff` reads it and finds nothing. Staging the file rewrites
/// that entry with the same content and clears it.
fn empty_note(side: Option<DiffSide>) -> &'static str {
    match side {
        Some(DiffSide::Unstaged) => {
            "No changes in content: Git's index holds stale file info for it. Staging the file clears it."
        }
        _ => "No changes",
    }
}

/// The whole file in place of the changes only, when asked and `offered`
/// (a text diff shown as lines): the list's id (each mode keeps its own
/// scroll), the doc to show, and whether the whole file shows (`None`: no
/// toggle, as for the rest of a file new in the index, always whole).
fn whole_file<V: Staging>(
    v: &mut V,
    id: SharedString,
    doc: Option<Arc<DiffDoc>>,
    side: Option<DiffSide>,
    offered: bool,
    cx: &mut Context<V>,
) -> (SharedString, Option<Arc<DiffDoc>>, Option<bool>) {
    let Some(base) = doc.clone().filter(|d| offered && full::offered(d)) else {
        return (id, doc, None);
    };
    let forced = full::forced(v);
    if !v.panel().full_file && !forced {
        return (id, Some(base), Some(false));
    }
    let shown = full::shown(v, &base, side, cx);
    (
        SharedString::from(format!("{id}-full")),
        Some(shown),
        (!forced).then_some(true),
    )
}

/// The keys and clicks an open diff takes, in its header.
fn keys_hint(side: Option<DiffSide>, image: bool) -> &'static str {
    if image {
        "↑↓ files · Esc closes"
    } else if side.is_some() {
        "click lines to select · drag selects text · double-click edits · ↑↓ files · Esc closes"
    } else {
        "drag selects text · double-click edits · right-click copies · ↑↓ files · Esc closes"
    }
}

/// The image diff shown in place of the lines, if any (none while
/// editing), and, for a text SVG diff, whether it shows the images.
fn image_part<V: Staging>(
    v: &mut V,
    side: Option<DiffSide>,
    doc: Option<&Arc<DiffDoc>>,
    editing: bool,
    cx: &mut Context<V>,
) -> (Option<Entity<ImageDiff>>, Option<bool>) {
    let image = if editing {
        v.panel().image = None;
        None
    } else {
        image_diff(v, side, doc, cx)
    };
    let svg = doc.and_then(|d| match d.files.as_slice() {
        [f] if !f.binary && image_format(f.display_path()) == Some(ImageFormat::Svg) => {
            Some(image.is_some())
        }
        _ => None,
    });
    (image, svg)
}

/// The image diff of a one-file diff of an image, kept in the panel; the
/// panel drops it for any other diff.
fn image_diff<V: Staging>(
    v: &mut V,
    side: Option<DiffSide>,
    doc: Option<&Arc<DiffDoc>>,
    cx: &mut Context<V>,
) -> Option<Entity<ImageDiff>> {
    let svg_images = v.panel().svg_images;
    let found = doc.and_then(|d| match d.files.as_slice() {
        [f] => Some((d, compare::sides(f, side, d.revs.as_ref(), svg_images)?)),
        _ => None,
    });
    let Some((doc, sides)) = found else {
        v.panel().image = None;
        return None;
    };
    // A reloaded diff is a new doc: the images are read again.
    let read_for = Arc::as_ptr(doc).addr();
    let actions = v.core().repo_actions().clone();
    let repo = v.repo_path().clone();
    match v.panel().image.clone() {
        Some(image) if image.read(cx).shows(&repo, &sides) => {
            image.update(cx, |d, cx| d.refresh(actions, read_for, cx));
            Some(image)
        }
        // Another image: it opens in the mode the last one was left in.
        previous => {
            let prefs = previous.map(|p| p.read(cx).prefs()).unwrap_or_default();
            let image = cx.new(|cx| ImageDiff::new(actions, repo, sides, read_for, prefs, cx));
            v.panel().image = Some(image.clone());
            Some(image)
        }
    }
}

/// The button showing an SVG diff as images or as text (`shown`: as
/// images).
fn svg_button<V: Staging>(shown: bool, cx: &mut Context<V>) -> Stateful<Div> {
    let (label, other) = if shown {
        ("Text", "Images")
    } else {
        ("Images", "Text")
    };
    steady_button("diff-svg-images", label, &[other], cx).on_click(cx.listener(
        |v: &mut V, _, _, cx| {
            let panel = v.panel();
            panel.svg_images = !panel.svg_images;
            cx.notify();
        },
    ))
}

/// How an open diff's lines are laid out, as its header's chips offer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DiffLayout {
    /// The hunks, with Git's context lines.
    Hunk,
    /// The whole file, the changes inline.
    Inline,
    /// The old side left of the new.
    Split,
}

impl DiffLayout {
    const ALL: [Self; 3] = [Self::Hunk, Self::Inline, Self::Split];

    fn label(self) -> &'static str {
        match self {
            Self::Hunk => "Hunk",
            Self::Inline => "Inline",
            Self::Split => "Split",
        }
    }

    fn tooltip(self) -> &'static str {
        match self {
            Self::Hunk => "The changes, with a few lines around each",
            Self::Inline => "The whole file, the changes inline",
            Self::Split => "The old version left of the new one",
        }
    }
}

/// The layouts an open diff offers and the one shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Layout {
    shown: DiffLayout,
    /// The hunks only can be shown (not the rest of a file new in the
    /// index, always whole).
    hunk: bool,
    /// The whole file can be shown inline.
    inline: bool,
}

impl Layout {
    /// From what [`whole_file`] said of the whole file (`None`: no choice,
    /// `Some(on)`: shown or not) and whether the diff shows split.
    fn shown(full_file: Option<bool>, split: bool, forced: bool) -> Self {
        let shown = match full_file {
            _ if split => DiffLayout::Split,
            Some(true) => DiffLayout::Inline,
            None if forced => DiffLayout::Inline,
            _ => DiffLayout::Hunk,
        };
        Self {
            shown,
            hunk: !forced,
            inline: full_file.is_some() || forced,
        }
    }

    fn offers(self, layout: DiffLayout) -> bool {
        match layout {
            DiffLayout::Hunk => self.hunk,
            DiffLayout::Inline => self.inline,
            DiffLayout::Split => true,
        }
    }
}

/// The chips choosing an open diff's layout: Hunk, Inline, Split, those
/// `layout` offers, the one shown highlighted. The choice carries over to
/// the next diff.
fn layout_chips<V: Staging>(layout: Layout, cx: &mut Context<V>) -> Div {
    div().flex().flex_none().gap_1().children(
        DiffLayout::ALL
            .into_iter()
            .filter(|&l| layout.offers(l))
            .map(|l| {
                chip(
                    SharedString::from(format!("diff-layout-{}", l.label())),
                    l.label(),
                    layout.shown == l,
                    cx,
                )
                .tooltip(move |_, cx| TextTooltip::view(&[l.tooltip().into()], cx))
                .on_click(cx.listener(move |v: &mut V, _, _, cx| {
                    let panel = v.panel();
                    match l {
                        DiffLayout::Hunk | DiffLayout::Inline => {
                            let whole = l == DiffLayout::Inline;
                            if panel.full_file != whole {
                                panel.full_file = whole;
                                panel.full = None;
                            }
                            panel.split = false;
                        }
                        DiffLayout::Split => panel.split = true,
                    }
                    cx.notify();
                }))
            }),
    )
}

/// The button wrapping long lines at the view's width or scrolling them
/// sideways (`on`: wrapped).
fn wrap_button<V: Staging>(on: bool, cx: &mut Context<V>) -> Stateful<Div> {
    let (label, other) = if on {
        ("No wrap", "Wrap")
    } else {
        ("Wrap", "No wrap")
    };
    steady_button("diff-wrap", label, &[other], cx).on_click(cx.listener(|v: &mut V, _, _, cx| {
        let panel = v.panel();
        panel.wrap = !panel.wrap;
        cx.notify();
    }))
}

/// The file's line ending and a button converting it to the other one, in
/// the open diff's header; says so when only line endings changed.
fn endings_bar<V: Staging>(file: String, endings: Endings, cx: &mut Context<V>) -> Div {
    let to = endings.new.other();
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap_1()
        .text_xs()
        .child(
            div()
                .text_color(color(
                    cx,
                    if endings.only {
                        T::StatusWarning
                    } else {
                        T::FgMuted
                    },
                ))
                .child(if endings.only {
                    format!("only line endings changed · {}", endings.new.name())
                } else {
                    endings.new.name().to_owned()
                }),
        )
        .child(
            button("diff-eol", format!("To {}", to.name()), cx).on_click(cx.listener(
                move |v: &mut V, _, _, cx| file_edit::convert_file(v, file.clone(), to, cx),
            )),
        )
}

/// The selected lines' count and actions, in the open diff's header.
fn selection_bar<V: Staging>(
    v: &mut V,
    side: DiffSide,
    doc: &Arc<DiffDoc>,
    f: usize,
    picks: Picks,
    cx: &mut Context<V>,
) -> Div {
    let count: usize = picks.iter().map(|(_, l)| l.len()).sum();
    let picks = Arc::new(picks);
    let armed = v.panel().armed().map(str::to_owned);
    let key = format!("\0lines-{}", doc.files[f].display_path());
    let buttons = PartAction::for_side(side).iter().map(|&action| {
        let label = if action == PartAction::Discard && armed.as_deref() == Some(key.as_str()) {
            "Discard lines?".to_owned()
        } else {
            format!("{} lines", action.verb())
        };
        let (doc, picks, key) = (doc.clone(), picks.clone(), key.clone());
        // As wide armed or not, so arming Discard doesn't move Clear.
        let others: &[&str] = if action == PartAction::Discard {
            &["Discard lines?"]
        } else {
            &[]
        };
        steady_button(
            SharedString::from(format!("selection-{}", action.verb())),
            label,
            others,
            cx,
        )
        .on_click(cx.listener(move |v: &mut V, _, _, cx| {
            run_part(v, &doc, f, &picks, action, key.clone(), cx);
        }))
    });
    let clear = {
        let doc = doc.clone();
        button("selection-clear", "Clear", cx).on_click(cx.listener(move |_v: &mut V, _, _, cx| {
            doc.clear_selection();
            cx.notify();
        }))
    };
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap_1()
        .text_xs()
        // As wide up to a thousand lines, so the buttons don't move as the
        // count grows a digit.
        .child(
            steady_label(format!("{count} selected"), &["000 selected"])
                .text_color(color(cx, T::FgMuted)),
        )
        .children(buttons)
        .child(clear)
}

/// The note naming a working-copy side.
pub(crate) fn side_note(side: DiffSide) -> &'static str {
    match side {
        DiffSide::Staged => "Staged",
        DiffSide::Unstaged => "Unstaged",
    }
}

/// Working-copy files in the staging panel's order: unstaged, then staged.
pub(crate) fn worktree_files(changes: &[FileChange]) -> Vec<(String, DiffSide)> {
    let unstaged = changes.iter().filter(|c| c.is_unstaged());
    let staged = changes.iter().filter(|c| c.is_staged());
    unstaged
        .map(|c| (c.path.clone(), DiffSide::Unstaged))
        .chain(staged.map(|c| (c.path.clone(), DiffSide::Staged)))
        .collect()
}

/// The files with changes on `side`, in the staging panel's order.
fn side_files(changes: &[FileChange], side: DiffSide) -> impl Iterator<Item = &str> {
    changes
        .iter()
        .filter(move |c| match side {
            DiffSide::Staged => c.is_staged(),
            DiffSide::Unstaged => c.is_unstaged(),
        })
        .map(|c| c.path.as_str())
}

/// Where the open diff of `file` on `side` goes once the working copy
/// changed from `before` to `after`: the same file while it has changes
/// on that side; once they all left it (file or hunks staged, unstaged or
/// discarded), the file that took its place in that side's list, as the
/// panel's row under it did; that side emptied, the file on the other
/// side once its changes went there; else nowhere.
pub(crate) fn follow(
    before: &[FileChange],
    after: &[FileChange],
    file: &str,
    side: DiffSide,
) -> Option<(String, DiffSide)> {
    if side_files(after, side).any(|f| f == file) {
        return Some((file.to_owned(), side));
    }
    let remaining: Vec<&str> = side_files(after, side).collect();
    if let Some(at) = side_files(before, side).position(|f| f == file)
        && let Some(last) = remaining.len().checked_sub(1)
    {
        return Some((remaining[at.min(last)].to_owned(), side));
    }
    let other = match side {
        DiffSide::Staged => DiffSide::Unstaged,
        DiffSide::Unstaged => DiffSide::Staged,
    };
    side_files(after, other)
        .any(|f| f == file)
        .then(|| (file.to_owned(), other))
}

/// The file `delta` places from `file` on `side` in `files`, clamped to
/// the list; `None` when the open file is not in it.
pub(crate) fn step(
    files: &[(String, DiffSide)],
    file: &str,
    side: DiffSide,
    delta: i64,
) -> Option<(String, DiffSide)> {
    let at = files.iter().position(|(f, s)| f == file && *s == side)?;
    let last = i64::try_from(files.len()).unwrap_or(i64::MAX) - 1;
    let at = i64::try_from(at).unwrap_or(0);
    let next = usize::try_from((at + delta).clamp(0, last)).unwrap_or(0);
    files.get(next).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use archipel_model::diff::Hunk;

    #[test]
    fn the_layouts_offered_follow_what_the_file_can_show() {
        let offered = |l: Layout| -> Vec<DiffLayout> {
            DiffLayout::ALL
                .into_iter()
                .filter(|&d| l.offers(d))
                .collect()
        };
        // A modified file: all three, the hunks or the whole file shown.
        let hunk = Layout::shown(Some(false), false, false);
        assert_eq!(hunk.shown, DiffLayout::Hunk);
        assert_eq!(offered(hunk), DiffLayout::ALL);
        assert_eq!(
            Layout::shown(Some(true), false, false).shown,
            DiffLayout::Inline
        );
        assert_eq!(
            Layout::shown(Some(true), true, false).shown,
            DiffLayout::Split
        );
        // No whole file (an added or binary file): hunks or split.
        let added = Layout::shown(None, false, false);
        assert_eq!(added.shown, DiffLayout::Hunk);
        assert_eq!(offered(added), [DiffLayout::Hunk, DiffLayout::Split]);
        // The rest of a file new in the index: always whole.
        let forced = Layout::shown(None, false, true);
        assert_eq!(forced.shown, DiffLayout::Inline);
        assert_eq!(offered(forced), [DiffLayout::Inline, DiffLayout::Split]);
    }

    fn file(lines: &[(LineOrigin, &str)]) -> FileDiff {
        FileDiff {
            old_path: Some("a".into()),
            new_path: Some("a".into()),
            kind: ChangeKind::Modified,
            binary: false,
            hunks: vec![Hunk {
                old_start: 1,
                old_lines: 0,
                new_start: 1,
                new_lines: 0,
                header: String::new(),
                lines: lines
                    .iter()
                    .map(|&(origin, content)| DiffLine {
                        origin,
                        content: content.into(),
                        old_lineno: None,
                        new_lineno: None,
                        no_newline_at_eof: false,
                    })
                    .collect(),
            }],
            truncated: false,
        }
    }

    #[test]
    fn endings_follow_the_new_side() {
        use LineOrigin::{Added, Context, Removed};
        let e = Endings::of(&file(&[
            (Removed, "a"),
            (Removed, "b"),
            (Added, "a\r"),
            (Added, "b\r"),
        ]))
        .unwrap();
        assert_eq!(e.new, LineEnding::Crlf);
        assert!(e.only);

        let e = Endings::of(&file(&[(Context, "x"), (Removed, "a\r"), (Added, "a")])).unwrap();
        assert_eq!(e.new, LineEnding::Lf);
        assert!(e.only);

        let e = Endings::of(&file(&[(Context, "x\r"), (Removed, "a\r"), (Added, "b\r")])).unwrap();
        assert_eq!(e.new, LineEnding::Crlf);
        assert!(!e.only);
    }

    fn change(path: &str, staged: ChangeKind, unstaged: ChangeKind) -> FileChange {
        FileChange {
            path: path.into(),
            original_path: None,
            state: archipel_model::changes::FileState::Tracked { staged, unstaged },
        }
    }

    #[test]
    fn a_staged_file_hands_its_diff_to_the_next_one() {
        use ChangeKind::{Modified as M, Unmodified as U};
        use DiffSide::{Staged, Unstaged};
        let before = [change("a", U, M), change("b", U, M), change("c", U, M)];
        let open = |after: &[FileChange], file| follow(&before, after, file, Unstaged);
        // Partly staged: the diff stays on it.
        let after = [change("a", M, M), change("b", U, M), change("c", U, M)];
        assert_eq!(open(&after, "a"), Some(("a".into(), Unstaged)));
        // Wholly staged: the file that took its row.
        let after = [change("a", U, M), change("b", M, U), change("c", U, M)];
        assert_eq!(open(&after, "b"), Some(("c".into(), Unstaged)));
        // The last one: the one before it.
        let after = [change("a", U, M), change("b", U, M), change("c", M, U)];
        assert_eq!(open(&after, "c"), Some(("b".into(), Unstaged)));
        // Nothing left unstaged: it follows its changes.
        let before = [change("a", U, M)];
        let after = [change("a", M, U)];
        assert_eq!(
            follow(&before, &after, "a", Unstaged),
            Some(("a".into(), Staged))
        );
        assert_eq!(follow(&before, &[], "a", Unstaged), None);
    }
}

// Needs a headless renderer, which gpui only has on Linux and macOS.
#[cfg(test)]
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) mod render_tests;
