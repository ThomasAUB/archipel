//! The sidebar: the project switcher and the repos of the project,
//! grouped by category, sized to fit their names.

use archipel_app::dashboard::{DashboardRow, RepoStatus};
use archipel_app::groups::filter_groups;
use archipel_app::{Command, ProjectIcon};
use archipel_theme::ColorToken as T;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, ClickEvent, Context, Entity, KeyDownEvent, MouseButton, MouseDownEvent, ObjectFit,
    Pixels, SharedString, Subscription, TextRun, Window, div, font, img, px, rems,
};

use crate::forge_panel::ForgeTab;
use crate::theme::{clean_dot, color, radius, repo_surface, row_height, text_size, ui_font};
use crate::widgets::{button, collapse_button, collapsed_strip, dot, list_row, section};

use super::Workspace;
use super::dashboard::row_click;
use super::menus::Menu;
use super::overlays::PaletteKind;

impl Workspace {
    /// The sidebar's search input: typing narrows the repo list, Enter
    /// opens the first repo listed.
    pub(super) fn new_repo_filter(
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<InputState>, Subscription) {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Search repos…"));
        let sub = cx.subscribe_in(
            &filter,
            window,
            |this: &mut Self, _, event: &InputEvent, _, cx| match event {
                InputEvent::Change => {
                    this.sidebar_scroll.set_offset(gpui_kit::Point::default());
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.open_first_filtered(cx),
                _ => {}
            },
        );
        (filter, sub)
    }

    /// Enter in the sidebar's search: opens the first repo it lists.
    fn open_first_filtered(&mut self, cx: &mut Context<Self>) {
        let filter = self.repo_filter.read(cx).value().to_string();
        if filter.trim().is_empty() {
            return;
        }
        let first = filter_groups(self.core.sidebar_groups(), &filter)
            .into_iter()
            .find_map(|g| g.rows.into_iter().next());
        if let Some(row) = first {
            self.dispatch(Command::Select(Some(row.id)), cx);
            self.dispatch(Command::OpenRepoTab(row.id), cx);
        }
    }

    /// Esc in the sidebar's search clears it and gives the keyboard back to
    /// the workspace.
    fn repo_filter_key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if e.keystroke.key != "escape" {
            return;
        }
        self.repo_filter
            .update(cx, |f, cx| f.set_value("", window, cx));
        self.focus.focus(window, cx);
        cx.stop_propagation();
        cx.notify();
    }

    /// Collapses the sidebar to a thin strip, or expands it back (kept with
    /// the project).
    fn toggle_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.core
            .update_ui_state(|ui| ui.sidebar_collapsed = !ui.sidebar_collapsed);
        // The search may have the keyboard, and be gone.
        self.focus.focus(window, cx);
        cx.notify();
    }

    /// The sidebar, or the thin strip expanding it back when collapsed.
    /// Without a project it always shows: it is where one is opened.
    pub(super) fn render_sidebar(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        match self.core.ui_state() {
            Some(ui) if ui.sidebar_collapsed => {
                collapsed_strip("side-strip", "Show the project and its repositories", cx)
                    .h_full()
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_sidebar(window, cx)))
                    .into_any_element()
            }
            ui => self
                .render_expanded_sidebar(ui.is_some(), window, cx)
                .into_any_element(),
        }
    }

    /// The sidebar at its width; `collapsible`: with its collapse button.
    #[allow(clippy::too_many_lines)] // declarative element tree
    fn render_expanded_sidebar(
        &mut self,
        collapsible: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let identity = self.core.identity();
        let groups = self.core.sidebar_groups();
        // Headers only once at least one repo has a category (spec §1),
        // decided before the search narrows the groups.
        let grouped = groups.len() > 1 || groups.first().is_some_and(|g| g.category.is_some());
        let filter = self.repo_filter.read(cx).value().to_string();
        let groups = filter_groups(groups, &filter);
        let selected = self
            .core
            .ui_state()
            .map(|u| u.batch_selection())
            .unwrap_or_default();
        let hover = color(cx, T::BgHover);
        let expanded_worktrees = self
            .core
            .ui_state()
            .map(|u| u.expanded_worktrees)
            .unwrap_or_default();
        let repo_row = |row: DashboardRow, cx: &mut Context<Self>| {
            let id = row.id;
            let (token, extra) = side_status(&row.status);
            let worktrees = row.linked_worktrees;
            let expanded = expanded_worktrees.contains(&id);
            list_row(
                SharedString::from(format!("side-{}", row.id)),
                selected.contains(&id),
                cx,
            )
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .when(grouped, Styled::pl_5)
            .h(row_height(cx))
            .rounded(radius(cx))
            .on_click(cx.listener(move |this, e: &ClickEvent, _, cx| {
                // Unlike the dashboard, a plain click opens the repo.
                let cmd = row_click(id, e);
                if matches!(cmd, Command::Select(_)) {
                    this.dispatch(cmd, cx);
                    this.dispatch(Command::OpenRepoTab(id), cx);
                } else {
                    this.dispatch(cmd, cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    this.open_menu(Menu::Row(id), e.position, cx);
                }),
            )
            .child(dot(if token == T::StatusSuccess {
                clean_dot()
            } else {
                color(cx, token)
            }))
            .child(div().flex_1().min_w_0().truncate().child(row.name))
            .child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .text_xs()
                    .text_color(color(cx, T::FgMuted))
                    .child(extra),
            )
            .when(worktrees > 0, |d| {
                // The Worktree Count: lists or unlists its worktrees.
                d.child(
                    div()
                        .id(SharedString::from(format!("side-wt-count-{id}")))
                        .flex_none()
                        .px_1()
                        .rounded(radius(cx))
                        .text_xs()
                        .text_color(color(cx, T::FgSubtle))
                        .hover(move |s| s.bg(hover))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.dispatch(Command::ToggleWorktrees(id), cx);
                        }))
                        .child(format!(
                            "{}{worktrees}{}",
                            archipel_app::dashboard::WORKTREE_GLYPH,
                            if expanded { "▾" } else { "▸" }
                        )),
                )
            })
            .into_any_element()
        };
        // Fits the longest visible name (repo or category), never narrower
        // than its footer buttons; capped at half the window.
        let (size, xs) = (text_size(cx), rems(0.75).to_pixels(window.rem_size()));
        let measure = |text: &str, size| text_width(text, size, window, cx).ceil();
        // List padding (pl_1, and pr_3 keeping rows clear of the overlaid
        // scrollbar thumb) and right border, plus a pixel of slack so
        // rounding never truncates the longest name.
        let frame = 4.0 + 12.0 + 1.0 + 1.0;
        // Repo row: left padding (pl_5 grouped, else px_2), right padding,
        // dot, and the gaps around the name.
        let row_frame = if grouped { 20.0 } else { 8.0 } + 8.0 + 8.0 + 2.0 * 8.0;
        // Group header: padding (px_2), arrow, and the gaps around the name.
        let header_frame = 16.0 + 12.0 + 2.0 * 4.0;
        // Footer: padding, the three buttons' padding and border, the gaps.
        let mut fit: f32 = 16.0
            + 3.0 * 18.0
            + 2.0 * 8.0
            + measure("Add repos…", size)
            + measure("New…", size)
            + measure("Clone…", size);
        for group in &groups {
            if grouped {
                let name = group.category.as_deref().unwrap_or("Uncategorized");
                let count = group.rows.len().to_string();
                fit = fit.max(frame + header_frame + measure(name, xs) + measure(&count, xs));
            }
            if group.collapsed {
                continue;
            }
            for row in &group.rows {
                let extra = side_status(&row.status).1;
                fit = fit.max(frame + row_frame + measure(&row.name, size) + measure(&extra, xs));
            }
        }
        let fit = fit.min(f32::from(window.viewport_size().width) / 2.0);
        let mut repos: Vec<AnyElement> = Vec::new();
        for (i, group) in groups.into_iter().enumerate() {
            if grouped {
                let key = group.key().to_owned();
                // A collapsed group holding the selection stays noticeable.
                let holds_selection =
                    group.collapsed && group.rows.iter().any(|r| selected.contains(&r.id));
                repos.push(
                    div()
                        .id(SharedString::from(format!("side-group-{i}")))
                        .flex()
                        .items_center()
                        .gap_1()
                        .px_2()
                        .h(row_height(cx))
                        .rounded(radius(cx))
                        .cursor_pointer()
                        .text_xs()
                        .text_color(color(
                            cx,
                            if holds_selection {
                                T::Accent
                            } else {
                                T::FgSubtle
                            },
                        ))
                        .hover(move |s| s.bg(hover))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.dispatch(Command::ToggleCategory(key.clone()), cx);
                        }))
                        .when_some(group.category.clone(), |d, category| {
                            d.on_mouse_down(
                                MouseButton::Right,
                                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                                    this.open_menu(
                                        Menu::Category(category.clone()),
                                        e.position,
                                        cx,
                                    );
                                }),
                            )
                        })
                        .child(div().w(px(12.0)).flex_none().child(if group.collapsed {
                            "▸"
                        } else {
                            "▾"
                        }))
                        .child(
                            div().flex_1().min_w_0().truncate().child(
                                group
                                    .category
                                    .clone()
                                    .unwrap_or_else(|| "Uncategorized".into()),
                            ),
                        )
                        .child(div().flex_none().child(group.rows.len().to_string()))
                        .into_any_element(),
                );
            }
            if !group.collapsed {
                for row in group.rows {
                    if self.reveal == Some(row.id) {
                        self.sidebar_scroll.scroll_to_item(repos.len());
                        self.reveal = None;
                    }
                    let (id, expanded) = (row.id, expanded_worktrees.contains(&row.id));
                    let has_worktrees = row.linked_worktrees > 0;
                    repos.push(repo_row(row, cx));
                    if has_worktrees && expanded {
                        repos.extend(self.sidebar_worktree_rows(id, &selected, cx));
                    }
                }
            }
        }
        div()
            .w(px(fit))
            .border_r_1()
            .border_color(color(cx, T::BorderSubtle))
            .h_full()
            .flex()
            .flex_col()
            .flex_none()
            .bg(repo_surface(cx))
            .child(
                div()
                    .id("project-switcher")
                    .m_2()
                    .px_2()
                    .py_1()
                    .rounded(radius(cx))
                    .border_1()
                    .border_color(color(cx, T::Border))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_palette(PaletteKind::Projects, window, cx);
                    }))
                    .child(div().text_xs().text_color(color(cx, T::FgSubtle)).child(
                        match self.shortcut("palette.projects") {
                            Some(key) => format!("PROJECT  ({key})"),
                            None => "PROJECT".to_owned(),
                        },
                    ))
                    .child(match identity {
                        None => div().child("No project — open or create one"),
                        Some(identity) => div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_color(color(cx, T::AccentText))
                            .children(identity.icon.map(|icon| project_icon(icon, cx)))
                            .child(div().truncate().child(identity.name)),
                    }),
            )
            .child(section("REPOSITORIES", cx))
            .child(
                div()
                    .px_2()
                    .pb_1()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .id("side-search")
                            .flex_1()
                            .min_w_0()
                            .on_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                                this.repo_filter_key(e, window, cx);
                            }))
                            .child(Input::new(&self.repo_filter).cleanable(true)),
                    )
                    .when(collapsible, |d| {
                        d.child(
                            collapse_button("side-hide", "Collapse the project pane", cx).on_click(
                                cx.listener(|this, _, window, cx| this.toggle_sidebar(window, cx)),
                            ),
                        )
                    }),
            )
            .child(
                // The scrollbar hangs on this frame, not on the list: drawn
                // inside the scrolling element, it would be laid out with
                // the rows and scroll away with them.
                div()
                    .relative()
                    .flex_1()
                    .min_h(px(0.0))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .id("side-repos")
                            .flex_1()
                            .overflow_y_scroll()
                            .track_scroll(&self.sidebar_scroll)
                            // The scrollbar is drawn over the list: the right
                            // gutter keeps the row highlights out from under it.
                            .pl_1()
                            .pr_3()
                            .children(repos),
                    )
                    .vertical_scrollbar(&self.sidebar_scroll),
            )
            .child(
                div()
                    .p_2()
                    .flex()
                    .gap_2()
                    .border_t_1()
                    .border_color(color(cx, T::BorderSubtle))
                    .child(
                        button("add-repo", "Add repos…", cx)
                            .on_click(cx.listener(|this, _, _, cx| this.add_repos(cx))),
                    )
                    .child(button("new-repo", "New…", cx).on_click(
                        cx.listener(|this, _, window, cx| this.open_new_repo(window, cx)),
                    ))
                    .child(button("clone-repo", "Clone…", cx).on_click(cx.listener(
                        |this, _, window, cx| this.open_forge(ForgeTab::Clone, window, cx),
                    ))),
            )
    }
}

/// A sidebar row's status dot color and its ahead/behind badge.
pub(super) fn side_status(status: &RepoStatus) -> (T, String) {
    match status {
        RepoStatus::Ready(s) if s.changes.conflicted > 0 || s.in_progress.is_some() => {
            (T::StatusConflict, String::new())
        }
        RepoStatus::Ready(s) => {
            let sync = match (s.ahead(), s.behind()) {
                (0, 0) => String::new(),
                (a, 0) => format!("↑{a}"),
                (0, b) => format!("↓{b}"),
                (a, b) => format!("↑{a}↓{b}"),
            };
            (
                if s.changes.is_dirty() {
                    T::StatusDirty
                } else {
                    T::StatusSuccess
                },
                sync,
            )
        }
        RepoStatus::Loading => (T::FgSubtle, String::new()),
        RepoStatus::Missing | RepoStatus::Error(_) => (T::StatusError, String::new()),
    }
}

/// Width of one line of `text` in the UI font at `size`.
fn text_width(text: &str, size: Pixels, window: &Window, cx: &gpui_kit::App) -> f32 {
    let run = TextRun {
        len: text.len(),
        font: gpui_kit::Font {
            weight: crate::theme::ui_weight(cx),
            ..font(ui_font(cx))
        },
        color: color(cx, T::FgDefault),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let line = window
        .text_system()
        .shape_line(text.to_owned().into(), size, &[run], None);
    f32::from(line.width)
}

/// A project icon next to its name: the text, or the image sized to the
/// line (nothing is drawn when the file cannot be read).
pub(super) fn project_icon(icon: ProjectIcon, cx: &gpui_kit::App) -> AnyElement {
    match icon {
        ProjectIcon::Text(text) => div().child(text).into_any_element(),
        ProjectIcon::Image(path) => img(path)
            .size(rems(1.25))
            .flex_none()
            .rounded(radius(cx))
            .object_fit(ObjectFit::Contain)
            .into_any_element(),
    }
}
