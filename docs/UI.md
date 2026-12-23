# Archipel — UI vocabulary

The names of the windows, views, panels and parts of the interface, so that
specs, issues, commits and code reviews all use the same words.

Each name is **bold** where it is defined. Names are in Title Case when they
refer to the UI element ("the Quick Edit Pane"), and the code location says
where it is rendered. When a name in the code differs, the code name is given
too; prefer the names of this document in prose and in new code.

## 1. Overview

```text
┌──────────────────────────────────────────────────────────────────────────┐
│ Project Band (thin strip in the project's accent color)                  │
├──────────────┬───────────────────────────────────────────────────────────┤
│ SIDEBAR      │ TAB BAR   [Dashboard] [repo-a] [repo-b]                   │
│              ├───────────────────────────────────────────────────────────┤
│ Project      │                                                           │
│ Header       │ MAIN AREA                                                 │
│              │   the Dashboard        (Dashboard Tab active)             │
│ REPOSITORIES │   or a Repo View       (a Repo Tab active)                │
│   Repo List  │                                                           │
│              │                                                           │
│ Add / Clone  │                                                           │
├──────────────┴───────────────────────────────────────────────────────────┤
│ OPERATIONS DRAWER  (Ctrl+J, hidden by default)                           │
├──────────────────────────────────────────────────────────────────────────┤
│ Status Bar                                                               │
└──────────────────────────────────────────────────────────────────────────┘
  + Overlays on top: Palette, Commit Panel, Forge Panel, Branches Panel, Worktree Dialogs, Context Menus
```

| Name | What it is | Code |
| ---- | ---------- | ---- |
| **Window** | One project per window; several windows share one process. | [windows.rs](../crates/archipel-ui/src/windows.rs) |
| **Workspace** | Everything inside a window: the root view. | `Workspace` in [workspace.rs](../crates/archipel-ui/src/workspace.rs) |
| **Project Band** | Thin strip in the project's accent color at the very top. | `Workspace::render` (`BAND_HEIGHT`) |
| **Sidebar** | Left column: project and repos. | `Workspace::render_sidebar` |
| **Tab Bar** | The tabs above the Main Area. | `Workspace::render_tabs` |
| **Main Area** | What the active tab shows: the Dashboard or a Repo View. | `Workspace::render` |
| **Operations Drawer** | Log of operations, progress and errors (`Ctrl+J`). | `Workspace::render_drawer` |
| **Status Bar** | One line at the bottom: notice, warning or shortcut hints; click to dismiss a notice. At its right end, with a newer release out, the **Update Badge**: "↑ Update x.y.z" installs it in the background ("↓ Updating n%"), then "↻ Restart to update" restarts into it; "⚠ Update failed" (reason on hover) tries again; right-click opens the release page, × hides the badge until the next release. Then the **Project Color** swatch (with a project open): click for a color picker setting the project's accent color, as *Set the project color…* does. Then the **Theme Picker**: the current theme's name; click to pick another (Classic Dark, Classic Light, High Contrast, user themes). The choice is remembered across launches. | `Workspace::render_status` |
| **Hooks Window** | Blocks the window while the Git hooks of a commit run (after 0.4 s, so quick hooks show nothing): each hook, its checks (● running, ✓ passed, ✗ failed, – skipped), the time elapsed and the last line printed. **Cancel commit** stops it, **Run in background** or Esc hides it. Closes by itself when the hooks pass; a failure keeps it open with their output, **Copy output** and **Close**. | `Workspace::render_hooks` |
| **Overlay** | A panel drawn over the Workspace: Palette, Commit Panel, Forge Panel or Branches Panel. | `Overlay` enum |

## 2. Sidebar

```text
┌────────────────────────┐
│ PROJECT  (Ctrl+P)      │  <- Project Header
│ myproject              │
├────────────────────────┤
│ REPOSITORIES           │  <- Repo List
│ [Search repos…]    [◂] │  <- Repo Search, collapse button
│ v libs (2)             │  <- Category Header
│     * libfoo      +2   │  <- Sidebar Repo Row
│     o libbar           │
│ v Uncategorized (1)    │
│     * app         -3   │
├────────────────────────┤
│[Add repos][New][Clone] │
└────────────────────────┘
  * / o  Status Dot (dirty / clean)    +2 / -3  Sync Badge (ahead / behind)
```

| Name | What it is |
| ---- | ---------- |
| **Project Header** | Current project name and icon; click opens the Project Switcher. Shows "No project" when none is open. |
| **Repo List** | The project's repositories, grouped by category when the project has categories (flat list otherwise). |
| **Repo Search** | Narrows the Repo List to the repos whose name holds the text (case ignored); groups without a match are left out, the others show their matches even when collapsed. Enter opens the first repo listed, Esc clears the search. ([sidebar.rs](../crates/archipel-ui/src/workspace/sidebar.rs)) |
| **Sidebar Strip** | The Sidebar collapsed with the **◂** button beside the Repo Search; a click expands it back. Kept per project (`UiState::sidebar_collapsed`). (`collapsed_strip`, shared with the Refs Panel) |
| **Category Header** | Collapsible group title with its repo count. Right-click opens the **Category Menu** (rename, remove). |
| **Sidebar Repo Row** | One repo: **Status Dot** (clean / dirty / …) and **Sync Badge** (`↑ahead ↓behind`). |
| **Add repos… / New… / Clone…** | Add local repos (pick a repo or a folder to scan), create one in a local folder (the **New Repository** dialog: folder, first branch, "Commit the files already in the folder"; the new repo joins the Repo List selected), or open the Forge Panel's **Clone** tab. ([new_repo_dialog.rs](../crates/archipel-ui/src/new_repo_dialog.rs)) |

## 3. Tab Bar

| Name | What it is |
| ---- | ---------- |
| **Dashboard Tab** | Always the first tab; shows the Dashboard. |
| **Repo Tab** | One per opened repo; shows its Repo View. `Ctrl+Tab` / `Ctrl+Shift+Tab` cycle tabs. Drag a repo tab onto another to reorder them (the Dashboard Tab stays first). Middle-click a repo tab to close it. |
| **Tab Menu** | Right-click on a tab: Close, Close others, Close tabs to the right, Close all. (`Menu::Tab`, `Workspace::tab_menu`) |

## 4. Dashboard

The project overview, one row per repo (spec §3). Rendered by
`Workspace::render_dashboard`; columns come from
[dashboard.rs](../crates/archipel-app/src/dashboard.rs).

```text
┌────────────────────────────────────────────────────┬───────────────────────┐
│ [Dirty] [Behind remote] [Category: all v] [Tree]   │ QUICK EDIT PANE       │  <- Dashboard Toolbar
├────────────────────────────────────────────────────┤                       │
│ Repo    Branch  Sync  Changes  Version  Fetch      │ libfoo  [Open] [x]    │  <- Column Header
├────────────────────────────────────────────────────┤ main  +2              │
│ libfoo  main    +2    3 M      v1.2.0   2m ago     │ ┌───────────────────┐ │  <- Dashboard Rows
│ libbar  dev     ok                      1h ago     │ │ Staging Panel     │ │
│ app     main    -3    1 S               5m ago     │ │                   │ │
│                                                    │ └───────────────────┘ │
└────────────────────────────────────────────────────┴───────────────────────┘
```

| Name | What it is |
| ---- | ---------- |
| **Welcome Screen** | Dashboard with no project open: "New project from a folder…", "Open an archipel.toml…". |
| **Dashboard Toolbar** | Above the rows: Filter Chips, Category Filter, View Chips, and the scan progress ("Scanning the folder… N found" + Stop). (`render_dashboard_toolbar`) |
| **Filter Chips** | Toggle filters (Dirty, Behind remote, Open pull request, CI failing, Will conflict, …); they combine with AND. |
| **Forecast Badge** | Pill after the Sync cell's text: **will conflict · n** when the current branch would conflict with its upstream or its pull request target (default branch), else **touches n modified** when a pull would change locally changed files; files on hover (spec §3). Also in the Quick Edit Header and the Repo Toolbar. ([forecast_badge.rs](../crates/archipel-ui/src/forecast_badge.rs)) |
| **Category Filter** | Dropdown button "Category: …" with a checklist of categories. (`render_category_filter`, `Menu::CategoryFilter`) |
| **View Chips** | **Tree** (shows the Dependency Tree), **Branches…** (opens the Branches Panel) and **Hidden (N)** (shows hidden repos). |
| **Column Header** | Column titles; click sorts. Columns: Repo, Branch, Sync, Changes, Version, Fetch, then forge columns Pull request and CI. |
| **Column Resize Handle** | Grab area on the right edge of every header cell but the last (resize cursor, accent line on hover). Dragging it moves the border with the next column, which gives or takes the room (none narrower than 40 px); the rows and the Dependency Tree follow. Double-click resets the column to its default width. Widths are relative, so the columns keep filling the rows area (Quick Edit Pane open or not), and are remembered per project (`UiState::column_widths`). (`column_handle`, `ColumnDrag`) |
| **Dashboard Row** | One repo. Click: select it and open the Quick Edit Pane; Ctrl+click: add to the selection; double-click: open its Repo Tab. |
| **Dependency Tree** | Replaces the flat rows when Tree is on: repos and nested submodules with connectors, each **Tree Node** with its state and actions (init / update / open / add); a submodule that is a project repo keeps its dashboard columns and shows its init / update buttons on hover. (`render_tree`) |
| **Row Menu** | Right-click on a row: Open, Fetch, Hide / Unhide, Set category…, Set category from GitLab group, Commit… (Commit on N repos… with several selected: the Commit Panel, those repos checked), Remove from project, forge entries (pull request, CI run, Rerun failed jobs when the CI fails, New issue…, Open issues…). (`Menu::Row`, `Workspace::row_menu`) |
| **Quick Edit Pane** | Resizable pane over the right edge of the rows, for everyday edits without the Repo Tab: a **Quick Edit Header** (repo name, branch, sync, Forecast Badge, Open, Close) above a Staging Panel. A click on the same row or Esc closes it. ([quick_edit.rs](../crates/archipel-ui/src/quick_edit.rs)) |
| **Quick Edit Diff** | A file clicked in the Quick Edit Pane shows its Diff View in place of the rows (toolbar and header included). |

## 5. Repo View

What a Repo Tab shows (spec §5). [repo_view.rs](../crates/archipel-ui/src/repo_view.rs).

```text
┌──────────────────────────────────────────────────────────────────────────┐
│ libfoo  CI ✓ 12  [Branch] [Fetch] [Pull] [Push] [PR #4] [Stash] [Undo] … │  <- Repo Toolbar, CI Badge, Repo Actions Bar
│ New branch at HEAD: [__________] [OK] [Cancel]                           │  <- Name Form
├────────────┬───────────────────────────────────┬─────────────────────────┤
│ REFS PANEL │ GRAPH PANE                        │ DETAILS PANE    [Files] │  <- Files button
│ LOCAL (2)  │ o Uncommitted changes (4)         │ Fix parser              │  <- WIP Row
│   main     │ | # stash@{0}                     │ Jane <jane@example.com> │  <- Stash Row
│   dev      │ * fix parser  [main]              │ 3f2a9c1...              │  <- Commit Row, Ref Badge
│ REMOTE (2) │ * add tests                       │ changed files...        │
│ TAGS (12)  │ |\                                │                         │
│ SUBMODULES │ * * ...                           │                         │
├────────────┴───────────────────────────────────┴─────────────────────────┤
│ Repo Status Line (click to dismiss)                                      │
└──────────────────────────────────────────────────────────────────────────┘
  The │ between panes are Splitters (drag to resize).
```

| Name | What it is |
| ---- | ---------- |
| **Repo Toolbar** | Top line, above the panes: the repo name, the **CI Badge** (the latest CI run of the current branch, as in the Dashboard's CI column; jobs on hover, click opens the run; on a failing run the hover is the **CI Tooltip**: the last error lines of each failed job's log, "Open the full log", "Rerun failed jobs" — the same as the CI cell's, [ci_tooltip.rs](../crates/archipel-ui/src/ci_tooltip.rs)), the Forecast Badge, and the **Repo Actions Bar** led by a Branch button. It stays put whatever is selected. (`render_toolbar`, `render_ci`, `render_repo_actions`) |
| **Name Form** | Inline form under the Repo Toolbar to name a new branch, a new tag, or rename a branch. (`NameForm`, `render_name_form`) |
| **Refs Panel** | Left pane, virtualized: sections **LOCAL**, **REMOTE**, **TAGS** (newest first, by when each tag was made), **SUBMODULES**, each collapsible. In LOCAL and REMOTE, branches are grouped by the folders their names make (`feature/login` under **feature/**, a remote's branches under the remote's folder), folders first; a folder row shows how many branches it holds and a dot when the checked-out one is inside, and collapses on click (kept with the sections). Branch rows can be dragged onto other branches. A branch or folder row's **M** (Mute) and **S** (Solo) toggles, shown on hover or while on, leave the branch (the folder's branches) out of the graph or show it alone; the branches left out are dimmed. A **search** field at the top (left of the collapse button) narrows the panel to the branches, tags, worktrees and submodules whose name holds the text (case ignored), each under its section and folders, shown open while searching; Esc clears it. (`render_refs`, `FilterMark`, `found_rows`) |
| **Graph Pane** | Centre pane: the virtualized **Commit Graph**, or an Open Diff. *Show / don't show the reflog in the graph* (palette, saved per project) adds the commits only `HEAD`'s reflog still reaches (reset away, amended, on deleted branches); the latest of each such line carries a dim, outlined `HEAD@{n}` badge, and a double-click on it checks it out detached. Meanwhile a **Reflog Banner** above the graph reads "Reflog mode enabled", its **Exit** turning it off. (`render_graph`, `render_reflog_banner`, `RefKind::Reflog`) |
| **Graph Header** | Column titles above the Commit Graph (Message, Author, Age, Date, Commit). Right-click opens a menu ticking the shown optional columns; clicking one shows or hides it (saved per project). Age is the commit time relative to now; Date, the exact local date and time to the minute (`08/11/2026 14:32`, day and month in the system locale's order, `DateOrder`), is hidden by default. (`render_graph_header`, `GraphColumn`) |
| **WIP Row** | First row of the graph, "uncommitted changes", linked to HEAD by its own lane. Selecting it shows the Staging Panel in the Details Pane. |
| **Stash Row** | A stash, drawn just above the commit it was made on. |
| **Commit Row** | A commit with its lanes, **Ref Badges** (branches, tags — draggable) and metadata. Click: select; Ctrl+click: add to / remove from the selection; Shift+click: select the commits of the range from the selected one (other branches' commits in between left out); Esc: back to one. Several selected: the details pane shows their changes together: two picked with Ctrl+click, what changed between them (diff from the oldest to the newest); more, or a Shift+click range, the changes of all of them (diff from the oldest one's parent to the newest); a **Compare Mark** on the right edge of the rows shows which commits that diff covers: solid for those it applies, faint for those it takes back (on the oldest's line, not the newest's), counted under From / To. (`compare_mark`, `range_commits`) |
| **Details Pane** | Right pane, follows the selection: the **Commit Details** (summary, author, id — a click copies it —, changed files; a double-click on the message opens the **Reword Editor**: Summary input and Description textarea as in the Commit Box, Cancel / Save) or **Stash Details** (message, base commit, Apply / Pop / Drop, its files, untracked ones included; a right-click on a file: Apply this file, Pop this file); for the WIP Row, the Staging Panel without its Repo Actions Bar (it is in the Repo Toolbar). Its top row holds the **Files** button, which swaps the pane for the repo's file tree (accented while on). (`render_details`, `render_details_top`) |
| **Open Diff** | A file clicked in the Details Pane opens its Diff View in place of the Commit Graph; Esc goes back. `Ctrl+F` opens a find bar above its lines (`diff_view::find`). Either one file or all files of a commit / stash. (`OpenDiff`) |
| **Image Viewer** | An image file opened from the file browser: size, format and weight, the zoom (its percentage, and **Fit** to fit again), the image over a checkerboard, zoomed with the scroll wheel and dragged around; an SVG gets **Source** / **Image**. ([image_view](../crates/archipel-ui/src/image_view.rs)) |
| **Markdown View** | A Markdown file opened from the file browser, rendered: text, tables, highlighted code, images from the same commit and Mermaid diagrams; links followed in the viewer; **Source** / **Rendered** switches. ([markdown_view](../crates/archipel-ui/src/markdown_view.rs)) |
| **Splitter** | Draggable separator resizing the Refs Panel and the Details Pane (widths saved per project). (`widgets::splitter`, `Pane`) |
| **Graph Menu** | Right-click on a commit, a multi-selection of commits (Cherry-pick, Squash, Copy commit ids), ref, stash, submodule or the Graph Header: checkout, branch, tag, merge, rebase, cherry-pick, revert, squash, reset, delete…; when several entries start with New, Squash, Reset, Rebase or Delete, they are gathered in a **Submenu** of that name, where the first of them was, opening beside it on hover or click (a lone one stays as is), red when its entries all are. (`MenuTarget`, `render_menu`, `grouped`) |
| **Drop Menu** | Shown when a branch is dropped on another: merge, rebase, fast-forward. Never a silent action. |
| **Confirm Dialog** | Modal asking before an action that may lose work. (`render_confirm`) |
| **Squash Dialog** | Modal opened from the Graph Menu once the commits to squash are checked: the combined messages to edit, Squash / Cancel. (`render_squash`) |
| **Interactive Rebase View** | Shown in place of the Commit Graph by *Rebase <branch> onto … (interactive)…* in the Graph Menu: a header (branch, target, count, keys), the commits rebased newest on top above the target, each row with a drag handle, its action buttons P / R / S / F / D (the current one filled with its color), id, summary (struck out when dropped, indented with ↳ when melded) and author, a message editor under it while reworded; Reset / Cancel / Start rebase below. (`rebase::RebaseDialog`, `render_rebase`) |
| **Repo Status Line** | Last operation result under the panes, git's hard-wrapped lines joined back across the width; long messages are condensed to a few lines with **Show all** / **Less**, **Copy** copies the whole message, a click on the text dismisses it. |

## 6. Shared panels

Panels used in more than one place.

### Staging Panel

The working-copy panel, shared by the Repo View (WIP Row selected) and the
Quick Edit Pane (`render`). In the Repo View, the Repo Actions Bar is in the
Repo Toolbar instead (`render_body`). [staging.rs](../crates/archipel-ui/src/staging.rs).

```text
┌─ Repo Actions Bar ─────────────────────────────────┐
│ [Fetch] [Pull] [Push] [Stash] [Pop] [Undo] [Redo]  │
├─ Operation Banner (during a merge, rebase...) ─────┤
│ Rebase in progress     [Continue] [Abort]          │
├─ BRANCH ───────────────────────────────────────────┤
│ switch to: [dev v]  [New branch name] [Create]     │
├─ Unstaged Files ─────── [Stage all] [Discard all] ─┤
│   M src/lib.rs                           [+]       │
├─ Staged Files ───────────────────── [Unstage all] ─┤
│   A src/new.rs                           [-]       │  <- accent color
├─ Commit Box ───────────────────────────────────────┤
│ (feat) (fix) (docs) … (!)   (ui) (app)             │  <- Conventional Chips
│ [Summary                                    72]    │  <- Characters Left
│ ⚠ subject is 80 characters (max 72)                │  <- Conventional Lint
│ [ ] Amend    [Commit]  /  [Commit and push]        │
└────────────────────────────────────────────────────┘
```

| Name | What it is |
| ---- | ---------- |
| **Repo Actions Bar** | Fetch, Pull, Push, a pull request button (**Create PR…**, or **PR #n** when the branch has one: opens the Forge Panel on that repo; hidden when the repo is not on a forge), Stash, Pop, Undo, Redo (+ Branch in the Repo Toolbar). Right-click on Push opens the **Push Menu**: "Push *branch* to" each remote (`origin` first, the upstream's ticked, URL as tooltip); another remote is pushed to and tracked from then on. (`render_actions`) |
| **Operation Banner** | Shown while a merge, rebase, cherry-pick or revert is in progress: Continue / Abort. |
| **Branch Section** | Switch to another local branch or create one. |
| **Unstaged Files** | Working-tree changes, with Stage all / Discard all and per-file stage / discard. Discard asks for a second click. A double-click on a file stages it (not a conflicted one). |
| **File Menu** | Right-click on an unstaged or staged file: Stash file, and Add to stash “…” for each stash made on the current commit. ([file_menu.rs](../crates/archipel-ui/src/file_menu.rs)) |
| **Staged Files** | The "ready to commit" list, in the accent color, with Unstage all and per-file unstage. A double-click on a file unstages it. |
| **Commit Box** | Message input and Commit / Commit and push. The Summary field ends with the **Characters Left** before 72 (orange and negative past it), as in the Reword Editor and the Commit Panel. (`subject_input`) |
| **Conventional Chips** | Above the message, when the Conventional Commits helper shows: type chips, `!` and scope suggestions editing the `type(scope)!: ` header. ([conventional.rs](../crates/archipel-ui/src/conventional.rs)) |
| **Conventional Lint** | Muted line under the message listing the Conventional Commits rules it breaks; only a warning. |

### Diff View

A diff rendered as virtualized rows, scrolling sideways (horizontal scrollbar) when lines are wider than the view, or with **Wrap** in the open diff's header wrapping them at its width (rows as tall as their lines, in a variable-height list). [diff_view.rs](../crates/archipel-ui/src/diff_view.rs).
Shown as the Open Diff (Repo View) and as the Quick Edit Diff (Dashboard).

| Name | What it is |
| ---- | ---------- |
| **Diff Header** | File name, side (**Staged** / **Unstaged**), the **Layout Chips** (**Hunk**: the changes only; **Inline**: the whole file, changes inline; **Split**: old version left, new right), Wrap, and **Edit** on a working-copy diff. (`render_open`, `layout_chips`) |
| **Hunk Buttons** | Stage / Unstage / Discard on each hunk of a working-copy diff. |
| **Line Selection** | Changed lines picked with click, Ctrl+click, Shift+click; a **Selection Bar** offers Stage / Unstage / Discard lines and Clear. |
| **Line Buttons** | At the start of a working-copy line's gutter, shown while the mouse is over the row: ↶ Discard (click twice, lit while armed) and + Stage on an unstaged diff, − Unstage on a staged one; each acts on that line alone. (`line_actions`) |
| **Text Selection** | Code selected with the mouse: drag, double-click a word, triple-click a line, Shift+click extends; a drag past an edge scrolls that way. On a working-copy diff a click still picks lines and a double-click still edits, so only a drag (or Shift+click once text is selected) selects text there. Drawn over the syntax colors. `Ctrl+C` copies the code alone (no line numbers, `+` / `-` markers or hunk headers), `Ctrl+Shift+C` as a patch; `Esc` drops it. ([select.rs](../crates/archipel-ui/src/diff_view/select.rs)) |
| **Diff Menu** | Right-click on a line or hunk header: **Copy** and **Copy as patch** (with text selected), **Copy line**, **Copy hunk** (as a patch). |
| **File Editor** | Replaces the Diff View to edit the file in place (Edit or double-click a line): Save (`Ctrl+S`), Cancel (`Esc`). An **EDIT MODE** label leads the header and the editor is framed in the same (warning) color. ([file_edit.rs](../crates/archipel-ui/src/file_edit.rs)) |
| **Image Diff** | Replaces the Diff View of a binary image (or of an SVG on **Images**): a bar with the **Compare Modes** chips (**Side by side**, **Swipe**, **Onion skin**, **Blink**, **Difference**), the mode's controls (opacity slider; **Hold for before** and **Auto**; **Amplify ×4** and the changed-pixel count) and the zoom with **Fit**; then the images, zoomed and dragged around together, each labelled with its size, format and weight. ([compare.rs](../crates/archipel-ui/src/image_view/compare.rs)) |
| **Merge View** | Replaces the Diff View of a conflicted file: **Ours** / **Theirs** panes above the editable **Result**, their conflicting lines picked with the mouse (click, drag, Shift+click, double-click or the block's box for the whole block), the Result rebuilt on release; conflicts tinted, picked lines barred, the current conflict framed; a **Conflict Bar** (Conflict n of m · k left, ↑ ↓, Ours / Theirs / Both / ⇅ / Base / None, All left: Ours / Theirs, **Sync scroll**: Ours and Theirs scrolling together) and **Mark resolved** (`Ctrl+Enter`, then the next conflicted file); `Ctrl+S` saves. A binary or deleted-side conflict is resolved whole. ([merge_view.rs](../crates/archipel-ui/src/merge_view.rs)) |

## 7. Overlays

An Overlay sits on a transparent backdrop: clicking outside it dismisses it
(like `Esc`), and that click does not reach the Workspace underneath.

| Name | What it is | Opened by |
| ---- | ---------- | --------- |
| **Palette** | Fuzzy list with an input ([palette.rs](../crates/archipel-ui/src/palette.rs)). Its variants below. | — |
| ↳ **Project Switcher** | Pick a project (recent first). | `Ctrl+P`, Project Header |
| ↳ **Action Palette** | Every action by name. | `Ctrl+Shift+P` |
| ↳ **Prompt Palette** | The Palette as a one-line prompt: checkout target, branch name, tag name, category (with suggestions), category rename, project color, background tint, icon, worktree lock reason, set rename. (`PaletteKind`) | Actions |
| ↳ **Worktree Switcher** | Every worktree of the project (`repo · branch`, folder), open tabs first; from the Worktree Chip, only the worktrees of that repo. Enter opens its Repo Tab. | `Ctrl+Shift+O`, Worktree Chip |
| **Commit Panel** | Multi-repo commit (spec §4): repo list (the dashboard's repos, in its order and with its filters, followed live) with staged-file previews, branch mismatch warning, one message, push option, per-repo report and Retry failed. ([commit_panel.rs](../crates/archipel-ui/src/commit_panel.rs)) | `Ctrl+K` |
| **Forge Panel** | Forge integration (spec §8), with six **Forge Tabs**: **Accounts** (sign in / out), **Pull requests** (open PRs of the selected repos, merge with a confirming second click), **New pull request** (create PRs for the selected repos), **Issues** (open issues of the selected repos, close with a reason and a comment and a confirming second click, reopen one closed in the session), **New issue** (repo picker, title, description, the repo's labels and assignees), **Clone** (into a folder, by default the project file's: from URLs typed or pasted, no account needed, or by browsing an account / org / group; clones join the Repo List expanded, selected and scrolled into view). ([forge_panel.rs](../crates/archipel-ui/src/forge_panel.rs)) | Action Palette, Row Menu |
| **Publish Dialog** | Push on a repo without remote: create it on a signed-in account (**Account**, **Owner**: the user or an org / group, **Name** from the folder, **Description**, **Private**, **Push over SSH**), or give the **URL** of an existing empty repository; it becomes `origin`, the branch is pushed and tracked. **Sign in…** opens the Forge Panel's Accounts without an account. ([publish_dialog.rs](../crates/archipel-ui/src/publish_dialog.rs)) | Push (Repo Actions Bar, Quick Edit) |
| **Branches Panel** | Branch cleanup across the selected repos (all when none), spec §7: **merged, not deleted** (pre-checked) and **stale** (unmerged, no commit for 90 days) local branches; Delete asks for a confirming second click, skips a branch that moved meanwhile; Undo on a repo restores its deleted branches one at a time. ([branches_panel.rs](../crates/archipel-ui/src/branches_panel.rs)) | Branches… chip, Action Palette |
| **New Worktree Dialog** | Branch (existing, remote to track, or new from a base), detached, folder (from the location template, `…` to pick), Init submodules, Copy local files, Open in a tab. ([worktree_dialog.rs](../crates/archipel-ui/src/worktree_dialog.rs)) | Row Menu, Graph Menu, WORKTREES `+`, Action Palette |
| **Remove Worktree Dialog** | What removing a worktree would lose (changes, unpushed commits, operation in progress with an Abort button), Also delete branch; **Remove anyway…** needs a second click. Undo (`Ctrl+Z` on the repo) brings it back. | Worktree Menu, Graph Menu |
| **New Worktree Set Dialog** | Name (the branch), Set Folder, one row per repo (base, "new branch" / "branch exists → use it" / blocked when checked out elsewhere), Init submodules, Copy local files; per-repo result with Retry failed, Copy folder path, Reveal folder. ([worktree_set_dialog.rs](../crates/archipel-ui/src/worktree_set_dialog.rs)) | Set Selector, Action Palette |
| **Finish Set Dialog** | Each member with what removing it would lose (safe ones checked, in progress not checkable), delete branch per member; removes the Set Folder when empty. | Set Selector, Action Palette |
| **About** | Version, release date and time (or the built commit's, for a development build), commit, contributors; Copy version, repository link; framed by a git graph in the lane colors, the version tagged on its last commit. ([about.rs](../crates/archipel-ui/src/about.rs)) | Action Palette: About Archipel |
| **Context Menus** | Row Menu (with the **Worktree Menu** entries on worktree rows), Category Menu, Tab Menu, Set Selector menu (Workspace); Graph Menu, Drop Menu (Repo View); Push Menu (Repo Actions Bar). | Right-click |

## 8. Worktrees

Spec §10, [WORKTREES.md](WORKTREES.md). UI code: [workspace/worktrees.rs](../crates/archipel-ui/src/workspace/worktrees.rs), [repo_view/worktrees.rs](../crates/archipel-ui/src/repo_view/worktrees.rs).

| Name | What it is | Code |
| ---- | ---------- | ---- |
| **Worktree Glyph** | `⧉`, marking linked worktrees wherever they show. | `dashboard::WORKTREE_GLYPH` |
| **Worktree Count** | `⧉2 ▸` on a repo row with linked worktrees (Sidebar, Dashboard); click lists or unlists them. | `nested_cell`, `render_sidebar` |
| **Sidebar Worktree Row** | A linked worktree under its repo in the Sidebar: glyph, Status Dot, branch, sync, lock or "missing". | `Workspace::sidebar_worktree_rows` |
| **Worktree Row** | A linked worktree under its repo on the Dashboard, with tree connectors; every column but Fetch is its own. | `Nesting::Worktree` |
| **Set Selector** | View Chip `Worktrees: all ▾`: All, Main only, each set, New set…, Rename / Finish / Forget the active set, Show other repos. A set view shows its worktrees in place of their repos, stripes the Project Band and names the set in the window title. | `Workspace::render_set_selector` |
| **WORKTREES** | Refs Panel section after LOCAL: every worktree of the repo (current one marked), `+` for a new one; double-click opens, right-click gives the Worktree Menu. | `render_worktree_row` |
| **Worktree Chip** | Repo Toolbar chip `⧉ worktree of libfoo · branch` (or `⧉ n worktrees`); click opens the Worktree Switcher on that repo's worktrees. | `RepoView::render_worktree_chip` |
| **Worktree Prompt** | Replaces Git's "already checked out" refusal: Open that worktree · Check out detached · Cancel. | `RepoView::render_worktree_prompt` |

## 9. Naming rules

- **Pane** is a resizable region inside a view (Refs Panel's sibling panes,
  Quick Edit Pane); **Panel** is a self-contained block of UI that can be
  placed in several spots (Staging Panel) or shown as an Overlay (Commit
  Panel, Forge Panel); **View** is what a tab shows (Repo View) or a reusable
  renderer (Diff View).
- Say **Repo View** for the content and **Repo Tab** for the tab itself.
- Say **Commit Panel** for the multi-repo commit, **Commit Box** for the
  single-repo message area of the Staging Panel.
- Say **Operations Drawer** (not "log" or "console") and **Status Bar** (not
  "footer"); the line inside a Repo View is the **Repo Status Line**.
- Say **WIP Row** for the uncommitted-changes row of the graph.
- When adding a new panel or view, add it here with its code location.
