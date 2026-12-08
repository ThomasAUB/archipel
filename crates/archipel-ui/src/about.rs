//! About Archipel (palette: About): the version, when it was released (or
//! built), the commit it was built from and the contributors, on a card
//! framed by a git graph drawn in the theme's lane colors: a main line
//! running around the card, branches forking off and merging back, commits
//! as dots on the lines, the version as a tag on the last one.

use std::fmt::Write as _;
use std::sync::{Arc, OnceLock};

use archipel_theme::ColorToken as T;
use gpui_kit::prelude::*;
use gpui_kit::{
    Bounds, Context, EventEmitter, FontWeight, Image, ImageFormat, ImageSource, ObjectFit,
    PathBuilder, Pixels, Point, SharedString, Window, canvas, div, img, point, px, size,
};

use crate::theme::{color, lane, mono_font, radius};
use crate::widgets::{button, primary_button};

/// Size of the panel, graph included.
const WIDTH: f32 = 600.0;
const HEIGHT: f32 = 420.0;
/// Margin between the panel's edge and the card, where the graph runs.
const INSET: f32 = 56.0;
/// Where the main line runs: this far from the panel's edges.
const MAIN: f32 = 32.0;
/// Where the branches run: this far from the panel's edges.
const BRANCH: f32 = 12.0;
/// Radius of the main line's corners.
const CORNER: f32 = 18.0;
/// Radius of a commit's dot, the last commit's.
const NODE: f32 = 4.5;
const HEAD_NODE: f32 = 6.5;

/// What the panel reports to the workspace.
pub enum AboutEvent {
    /// Closed (Close, Escape or a click outside).
    Closed,
}

/// About Archipel.
pub struct About {
    /// The version was copied: the button says so.
    copied: bool,
}

impl EventEmitter<AboutEvent> for About {}

impl About {
    pub fn new(_window: &mut Window, _cx: &mut Context<Self>) -> Self {
        Self { copied: false }
    }
}

/// The build the app runs, as `build.rs` found it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Build {
    version: &'static str,
    /// Short id of the commit built, empty when unknown.
    commit: &'static str,
    /// Its date (`2026-12-04 16:12 +0100`), empty when unknown.
    date: &'static str,
    /// Whether that commit is the release tag of `version`.
    released: bool,
}

impl Build {
    fn current() -> Self {
        Self {
            version: env!("CARGO_PKG_VERSION"),
            commit: env!("ARCHIPEL_COMMIT"),
            date: env!("ARCHIPEL_COMMIT_DATE"),
            released: !env!("ARCHIPEL_RELEASED").is_empty(),
        }
    }

    /// The line Copy puts on the clipboard.
    fn summary(self) -> String {
        let mut text = format!("Archipel {}", self.version);
        let details: Vec<&str> = [self.commit, self.date]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect();
        if !details.is_empty() {
            let _ = write!(text, " ({})", details.join(", "));
        }
        if !self.released {
            text.push_str(" development build");
        }
        text
    }
}

/// The contributors' names, from the workspace's `authors` (an e-mail
/// after a name is left out).
fn contributors(authors: &str) -> Vec<&str> {
    authors
        .split(':')
        .map(|a| a.split('<').next().unwrap_or_default().trim())
        .filter(|a| !a.is_empty())
        .collect()
}

/// The logo (a git graph drawing an "A"), decoded once.
fn logo() -> Arc<Image> {
    static LOGO: OnceLock<Arc<Image>> = OnceLock::new();
    LOGO.get_or_init(|| {
        Arc::new(Image::from_bytes(
            ImageFormat::Svg,
            include_bytes!("../../../assets/logo/archipel.svg").to_vec(),
        ))
    })
    .clone()
}

/// A stretch of a lane, from where the previous one ends.
#[derive(Clone, Copy, Debug)]
enum Step {
    /// Straight to the point.
    Line(f32, f32),
    /// A fork or merge: an S curve, leaving and arriving vertically.
    Vertical(f32, f32),
    /// A fork or merge: an S curve, leaving and arriving horizontally.
    Horizontal(f32, f32),
    /// A corner: leaving vertically, arriving horizontally.
    VerticalFirst(f32, f32),
    /// A corner: leaving horizontally, arriving vertically.
    HorizontalFirst(f32, f32),
}

impl Step {
    fn end(self) -> (f32, f32) {
        match self {
            Self::Line(x, y)
            | Self::Vertical(x, y)
            | Self::Horizontal(x, y)
            | Self::VerticalFirst(x, y)
            | Self::HorizontalFirst(x, y) => (x, y),
        }
    }
}

/// A lane of the graph: its color (a theme lane), start and stretches.
struct Lane {
    color: u32,
    start: (f32, f32),
    steps: &'static [Step],
}

/// A commit: where, its lane color, the last one (HEAD) drawn larger.
struct Commit {
    at: (f32, f32),
    color: u32,
    head: bool,
}

const RIGHT: f32 = WIDTH - MAIN;
const OUT_RIGHT: f32 = WIDTH - BRANCH;
/// Past the bottom edge: a line leaving the panel.
const PAST: f32 = HEIGHT + 2.0;
/// The row the bottom branch runs on.
const BOTTOM: f32 = HEIGHT - MAIN;

/// The lanes: the main line around the card, three branches merged back
/// (left, top, right) and one still open, leaving at the bottom.
const LANES: [Lane; 5] = [
    Lane {
        color: 0,
        start: (MAIN, PAST),
        steps: &[
            Step::Line(MAIN, MAIN + CORNER),
            Step::VerticalFirst(MAIN + CORNER, MAIN),
            Step::Line(RIGHT - CORNER, MAIN),
            Step::HorizontalFirst(RIGHT, MAIN + CORNER),
            Step::Line(RIGHT, PAST),
        ],
    },
    Lane {
        color: 1,
        start: (MAIN, 340.0),
        steps: &[
            Step::Vertical(BRANCH, 305.0),
            Step::Line(BRANCH, 145.0),
            Step::Vertical(MAIN, 110.0),
        ],
    },
    Lane {
        color: 2,
        start: (170.0, MAIN),
        steps: &[
            Step::Horizontal(205.0, BRANCH),
            Step::Line(355.0, BRANCH),
            Step::Horizontal(390.0, MAIN),
        ],
    },
    Lane {
        color: 3,
        start: (RIGHT, 120.0),
        steps: &[
            Step::Vertical(OUT_RIGHT, 155.0),
            Step::Line(OUT_RIGHT, 265.0),
            Step::Vertical(RIGHT, 300.0),
        ],
    },
    Lane {
        color: 4,
        start: (RIGHT, 330.0),
        steps: &[
            Step::VerticalFirst(RIGHT - 30.0, BOTTOM),
            Step::Line(140.0, BOTTOM),
            Step::HorizontalFirst(110.0, PAST),
        ],
    },
];

/// The commits on the lanes: forks and merges where branches meet the
/// main line, and a few along each.
const COMMITS: [Commit; 20] = [
    // Main line, up the left side, along the top, down the right side.
    Commit {
        at: (MAIN, 385.0),
        color: 0,
        head: false,
    },
    Commit {
        at: (MAIN, 340.0),
        color: 0,
        head: false,
    },
    Commit {
        at: (MAIN, 225.0),
        color: 0,
        head: false,
    },
    Commit {
        at: (MAIN, 110.0),
        color: 0,
        head: false,
    },
    Commit {
        at: (110.0, MAIN),
        color: 0,
        head: false,
    },
    Commit {
        at: (170.0, MAIN),
        color: 0,
        head: false,
    },
    Commit {
        at: (390.0, MAIN),
        color: 0,
        head: false,
    },
    Commit {
        at: (RIGHT, 120.0),
        color: 0,
        head: false,
    },
    Commit {
        at: (RIGHT, 210.0),
        color: 0,
        head: false,
    },
    Commit {
        at: (RIGHT, 300.0),
        color: 0,
        head: false,
    },
    Commit {
        at: (RIGHT, 330.0),
        color: 0,
        head: false,
    },
    // The last commit, tagged with the version.
    Commit {
        at: (480.0, MAIN),
        color: 0,
        head: true,
    },
    // Branches.
    Commit {
        at: (BRANCH, 260.0),
        color: 1,
        head: false,
    },
    Commit {
        at: (BRANCH, 190.0),
        color: 1,
        head: false,
    },
    Commit {
        at: (250.0, BRANCH),
        color: 2,
        head: false,
    },
    Commit {
        at: (310.0, BRANCH),
        color: 2,
        head: false,
    },
    Commit {
        at: (OUT_RIGHT, 210.0),
        color: 3,
        head: false,
    },
    Commit {
        at: (430.0, BOTTOM),
        color: 4,
        head: false,
    },
    Commit {
        at: (310.0, BOTTOM),
        color: 4,
        head: false,
    },
    Commit {
        at: (190.0, BOTTOM),
        color: 4,
        head: false,
    },
];

/// Bézier handle length approximating a quarter circle.
const K: f32 = 0.552_285;

/// Strokes `lane` from `origin` (the panel's top-left corner).
fn paint_lane(window: &mut Window, origin: Point<Pixels>, lane: &Lane, stroke: gpui_kit::Hsla) {
    let at = |(x, y): (f32, f32)| point(origin.x + px(x), origin.y + px(y));
    let mut path = PathBuilder::stroke(px(2.0));
    path.move_to(at(lane.start));
    let mut from = lane.start;
    for step in lane.steps {
        let to = step.end();
        let (mx, my) = (f32::midpoint(from.0, to.0), f32::midpoint(from.1, to.1));
        let (dx, dy) = (to.0 - from.0, to.1 - from.1);
        match *step {
            Step::Line(..) => path.line_to(at(to)),
            Step::Vertical(..) => path.cubic_bezier_to(at(to), at((from.0, my)), at((to.0, my))),
            Step::Horizontal(..) => {
                path.cubic_bezier_to(at(to), at((mx, from.1)), at((mx, to.1)));
            }
            Step::VerticalFirst(..) => path.cubic_bezier_to(
                at(to),
                at((from.0, from.1 + dy * K)),
                at((to.0 - dx * K, to.1)),
            ),
            Step::HorizontalFirst(..) => path.cubic_bezier_to(
                at(to),
                at((from.0 + dx * K, from.1)),
                at((to.0, to.1 - dy * K)),
            ),
        }
        from = to;
    }
    if let Ok(p) = path.build() {
        window.paint_path(p, stroke);
    }
}

/// A disk of radius `r` centered on `center`.
fn paint_disk(window: &mut Window, center: Point<Pixels>, r: f32, fill: gpui_kit::Hsla) {
    let r = px(r);
    window.paint_quad(
        gpui_kit::fill(
            Bounds::new(point(center.x - r, center.y - r), size(r * 2.0, r * 2.0)),
            fill,
        )
        .corner_radii(r),
    );
}

/// The graph around the card, over the whole panel.
fn graph(cx: &gpui_kit::App) -> impl IntoElement {
    let lanes: Vec<_> = (0..5).map(|i| lane(cx, i)).collect();
    let ring = color(cx, T::BgElevated);
    canvas(
        |_, _, _| {},
        move |bounds: Bounds<Pixels>, (), window, _| {
            let origin = bounds.origin;
            for l in &LANES {
                paint_lane(window, origin, l, lanes[l.color as usize]);
            }
            for c in &COMMITS {
                let center = point(origin.x + px(c.at.0), origin.y + px(c.at.1));
                let r = if c.head { HEAD_NODE } else { NODE };
                // A ring of the panel's color sets the dot off its line.
                paint_disk(window, center, r + 2.0, ring);
                paint_disk(window, center, r, lanes[c.color as usize]);
            }
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// A labelled fact of the card.
fn fact(label: &'static str, value: impl IntoElement, cx: &gpui_kit::App) -> gpui_kit::Div {
    div()
        .flex()
        .items_center()
        .gap_3()
        .child(
            div()
                .w(px(96.0))
                .flex_none()
                .text_color(color(cx, T::FgMuted))
                .child(label),
        )
        .child(value)
}

/// The card's title: the logo, the name and what it is.
fn title(cx: &gpui_kit::App) -> gpui_kit::Div {
    div()
        .flex()
        .items_center()
        .gap_3()
        .child(
            img(ImageSource::Image(logo()))
                .size(px(48.0))
                .object_fit(ObjectFit::Contain),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .child(
                    div()
                        .text_2xl()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Archipel"),
                )
                .child(
                    div()
                        .text_color(color(cx, T::FgMuted))
                        .child("A Git client built around projects"),
                ),
        )
}

/// The card's facts: version, date, commit and contributors, each
/// contributor with a dot of a lane color.
fn facts(build: Build, cx: &gpui_kit::App) -> gpui_kit::Div {
    let unknown = |s: &'static str| if s.is_empty() { "unknown" } else { s };
    let people = contributors(env!("CARGO_PKG_AUTHORS"))
        .into_iter()
        .zip(1u32..)
        .map(|(name, i)| {
            div()
                .flex()
                .items_center()
                .gap_1p5()
                .px_2()
                .py_0p5()
                .rounded_full()
                .border_1()
                .border_color(color(cx, T::BorderSubtle))
                .child(div().size(px(8.0)).rounded_full().bg(lane(cx, i)))
                .child(name)
        });
    let version = if build.released {
        build.version.to_owned()
    } else {
        format!("{} · development build", build.version)
    };
    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(fact("Version", div().child(version), cx))
        .child(fact(
            if build.released {
                "Released"
            } else {
                "Built from"
            },
            div().child(unknown(build.date)),
            cx,
        ))
        .child(fact(
            "Commit",
            div()
                .font_family(mono_font(cx))
                .child(unknown(build.commit)),
            cx,
        ))
        .child(fact(
            "Contributors",
            div().flex().flex_wrap().gap_1p5().children(people),
            cx,
        ))
}

/// The version as a tag on the last commit, as the graph shows refs: a
/// development build's is suffixed `-dev`.
fn tag(build: Build, cx: &gpui_kit::App) -> gpui_kit::Div {
    let head = lane(cx, 0);
    let suffix = if build.released { "" } else { "-dev" };
    div()
        .absolute()
        .left(px(480.0 + HEAD_NODE + 8.0))
        .top(px(MAIN - 10.0))
        .h(px(20.0))
        .px_2()
        .flex()
        .items_center()
        .rounded(radius(cx))
        .text_xs()
        .font_family(mono_font(cx))
        // Opaque, over the line it sits on, as a ref label in the graph.
        .bg(color(cx, T::BgElevated))
        .border_1()
        .border_color(head)
        .text_color(head)
        .child(SharedString::from(format!("v{}{suffix}", build.version)))
}

impl About {
    /// The card's last row: the repository's link, Copy version and Close.
    fn footer(&self, build: Build, cx: &mut Context<Self>) -> gpui_kit::Div {
        let repository = env!("CARGO_PKG_REPOSITORY");
        div()
            .mt_auto()
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .id("about-repository")
                    .text_xs()
                    .text_color(color(cx, T::AccentText))
                    .cursor_pointer()
                    .hover(Styled::underline)
                    .child(repository.trim_start_matches("https://"))
                    .on_click(|_, _, cx| cx.open_url(repository)),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        button(
                            "about-copy",
                            if self.copied {
                                "Copied"
                            } else {
                                "Copy version"
                            },
                            cx,
                        )
                        .on_click(cx.listener(move |a, _, _, cx| {
                            cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(
                                build.summary(),
                            ));
                            a.copied = true;
                            cx.notify();
                        })),
                    )
                    .child(
                        primary_button("about-close", "Close", cx)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(AboutEvent::Closed))),
                    ),
            )
    }
}

impl Render for About {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let build = Build::current();
        let card = div()
            .absolute()
            .left(px(INSET))
            .top(px(INSET))
            .w(px(WIDTH - 2.0 * INSET))
            .h(px(HEIGHT - 2.0 * INSET))
            .flex()
            .flex_col()
            .gap_3()
            .p_5()
            .bg(color(cx, T::BgApp))
            .border_1()
            .border_color(color(cx, T::BorderSubtle))
            .rounded(radius(cx))
            .text_sm()
            .text_color(color(cx, T::FgDefault))
            .child(title(cx))
            .child(div().h(px(1.0)).bg(color(cx, T::BorderSubtle)))
            .child(facts(build, cx))
            .child(self.footer(build, cx));
        div()
            .id("about")
            .occlude()
            .relative()
            .w(px(WIDTH))
            .h(px(HEIGHT))
            .overflow_hidden()
            .bg(color(cx, T::BgElevated))
            .border_1()
            .border_color(color(cx, T::Border))
            .rounded(radius(cx))
            .shadow_lg()
            .child(graph(cx))
            .child(card)
            .child(tag(build, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contributors_are_names_without_emails() {
        assert_eq!(
            contributors("Thomas Aubert:Tim Behety <tim@example.com>:"),
            ["Thomas Aubert", "Tim Behety"]
        );
        assert!(contributors("").is_empty());
    }

    #[test]
    fn the_summary_names_the_build() {
        let release = Build {
            version: "0.18.0",
            commit: "abc123456",
            date: "2026-12-04 16:12 +0100",
            released: true,
        };
        assert_eq!(
            release.summary(),
            "Archipel 0.18.0 (abc123456, 2026-12-04 16:12 +0100)"
        );
        let source = Build {
            commit: "",
            date: "",
            released: false,
            ..release
        };
        assert_eq!(source.summary(), "Archipel 0.18.0 development build");
    }

    /// Whether `(x, y)` lies under the card.
    fn under_card((x, y): (f32, f32)) -> bool {
        (INSET..=WIDTH - INSET).contains(&x) && (INSET..=HEIGHT - INSET).contains(&y)
    }

    #[test]
    fn the_graph_runs_around_the_card() {
        for l in &LANES {
            let points = std::iter::once(l.start).chain(l.steps.iter().map(|s| s.end()));
            for p in points {
                assert!(!under_card(p), "lane {} at {p:?}", l.color);
                assert!((0.0..=WIDTH).contains(&p.0) && (0.0..=PAST).contains(&p.1));
            }
        }
        for c in &COMMITS {
            assert!(!under_card(c.at), "commit at {:?}", c.at);
        }
        assert_eq!(COMMITS.iter().filter(|c| c.head).count(), 1);
    }

    #[test]
    #[allow(clippy::float_cmp)] // exact coordinates, from the same constants
    fn every_commit_sits_on_its_lane() {
        // On a straight stretch of its lane, or at one of its ends.
        let on = |c: &Commit| {
            LANES.iter().filter(|l| l.color == c.color).any(|l| {
                let mut from = l.start;
                std::iter::once(from == c.at)
                    .chain(l.steps.iter().map(|s| {
                        let to = s.end();
                        let hit = to == c.at
                            || matches!(s, Step::Line(..))
                                && ((from.0 == to.0
                                    && from.0 == c.at.0
                                    && (from.1.min(to.1)..=from.1.max(to.1)).contains(&c.at.1))
                                    || (from.1 == to.1
                                        && from.1 == c.at.1
                                        && (from.0.min(to.0)..=from.0.max(to.0))
                                            .contains(&c.at.0)));
                        from = to;
                        hit
                    }))
                    .any(|hit| hit)
            })
        };
        for c in &COMMITS {
            assert!(on(c), "commit at {:?} is off its lane", c.at);
        }
    }
}
