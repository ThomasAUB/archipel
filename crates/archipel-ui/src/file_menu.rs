//! The right-click menu of a file in the staging panel: stashing that file
//! alone, in a new stash or in one already made on the current commit.

use archipel_model::changes::{ChangeKind, FileChange, FileState};
use archipel_model::refs::StashEntry;
use archipel_model::{Oid, RepoPath};
use archipel_ops::{OpContext, OpError, RepoActions};
use archipel_theme::ColorToken as T;
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, Context, Pixels, Point, div};

use crate::staging::Staging;
use crate::theme::color;
use crate::widgets::{context_menu, menu_item, popup_at};

/// Characters of a stash's title shown in the menu.
const TITLE_CHARS: usize = 48;

/// The open menu, kept in the staging panel's state.
#[derive(Clone)]
pub(crate) struct FileMenu {
    file: String,
    /// What stashing the file covers.
    paths: Vec<String>,
    /// The stashes made on `HEAD`, newest first.
    stashes: Vec<StashEntry>,
    position: Point<Pixels>,
}

/// The paths to stash for `change`: the file, and the one it was renamed
/// from. `None` for a conflicted file, which Git cannot stash.
fn stashed_paths(change: &FileChange) -> Option<Vec<String>> {
    let renamed = match change.state {
        FileState::Conflicted => return None,
        FileState::Untracked => false,
        FileState::Tracked { staged, unstaged } => {
            staged == ChangeKind::Renamed || unstaged == ChangeKind::Renamed
        }
    };
    let from = change.original_path.clone().filter(|_| renamed);
    Some(std::iter::once(change.path.clone()).chain(from).collect())
}

/// Right-click on `change`: reads the stash list off the UI thread, then
/// opens the menu.
pub(crate) fn open<V: Staging>(
    v: &mut V,
    change: &FileChange,
    position: Point<Pixels>,
    cx: &mut Context<V>,
) {
    let Some(paths) = stashed_paths(change) else {
        v.report(
            format!("{} is conflicted: resolve it first", change.path),
            cx,
        );
        return;
    };
    let file = change.path.clone();
    let head = v.panel().summary().and_then(|s| s.head_oid);
    let reader = v.core().repo_actions().ports().stashes.clone();
    let repo = v.repo_path().clone();
    let task = cx.background_spawn(async move { reader.stashes(&repo) });
    cx.spawn(async move |this, cx| {
        let result = task.await;
        let _ = this.update(cx, |v: &mut V, cx| match result {
            Ok(mut stashes) => {
                stashes.retain(|s| Some(s.base) == head);
                v.panel().file_menu = Some(FileMenu {
                    file,
                    paths,
                    stashes,
                    position,
                });
                cx.notify();
            }
            Err(e) => v.report(format!("Cannot read the stashes: {e}"), cx),
        });
    })
    .detach();
}

/// Closes the menu and stashes its file: in the stash `into`, or a new one.
fn stash<V: Staging>(v: &mut V, into: Option<Oid>, cx: &mut Context<V>) {
    let Some(FileMenu { file, paths, .. }) = v.panel().file_menu.take() else {
        return;
    };
    let (label, job): (_, crate::staging::Job) = match into {
        None => (
            format!("Stash {file}"),
            Box::new(move |a: &RepoActions, p: &RepoPath, _: &OpContext| a.stash_paths(p, &paths)),
        ),
        Some(oid) => (
            format!("Add {file} to stash"),
            Box::new(
                move |a: &RepoActions, p: &RepoPath, _: &OpContext| -> Result<(), OpError> {
                    a.stash_add_paths(p, oid, &paths)
                },
            ),
        ),
    };
    v.run_job(label, cx, job);
    cx.notify();
}

/// `title` cut to the menu's width.
fn shortened(title: &str) -> String {
    if title.chars().count() <= TITLE_CHARS {
        return title.to_owned();
    }
    let kept: String = title.chars().take(TITLE_CHARS - 1).collect();
    format!("{kept}…")
}

/// The open menu, if any.
pub(crate) fn render<V: Staging>(v: &mut V, cx: &mut Context<V>) -> Option<AnyElement> {
    let menu = v.panel().file_menu.clone()?;
    let list = context_menu(cx)
        .on_mouse_down_out(cx.listener(|v: &mut V, _, _, cx| {
            v.panel().file_menu = None;
            cx.notify();
        }))
        .child(
            div()
                .px_3()
                .py_1()
                .text_color(color(cx, T::FgMuted))
                .child(menu.file.clone()),
        )
        .child(
            menu_item("file-menu-stash", "Stash file", false, cx)
                .on_click(cx.listener(|v: &mut V, _, _, cx| stash(v, None, cx))),
        )
        .children(menu.stashes.iter().enumerate().map(|(i, s)| {
            let oid = s.oid;
            let label = format!("Add to stash “{}”", shortened(s.title()));
            menu_item(("file-menu-add", i), label, false, cx)
                .on_click(cx.listener(move |v: &mut V, _, _, cx| stash(v, Some(oid), cx)))
        }));
    Some(popup_at(menu.position, list).into_any_element())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(state: FileState, from: Option<&str>) -> FileChange {
        FileChange {
            path: "b".into(),
            original_path: from.map(Into::into),
            state,
        }
    }

    #[test]
    fn a_renamed_file_is_stashed_with_its_former_path() {
        let staged = |staged| FileState::Tracked {
            staged,
            unstaged: ChangeKind::Unmodified,
        };
        let paths = |c: &FileChange| stashed_paths(c);
        let both = Some(vec!["b".to_owned(), "a".to_owned()]);
        let one = Some(vec!["b".to_owned()]);
        assert_eq!(paths(&change(staged(ChangeKind::Renamed), Some("a"))), both);
        // The source of a copy did not change.
        assert_eq!(paths(&change(staged(ChangeKind::Copied), Some("a"))), one);
        assert_eq!(paths(&change(FileState::Untracked, None)), one);
        assert_eq!(paths(&change(FileState::Conflicted, None)), None);
    }

    #[test]
    fn long_stash_titles_are_cut() {
        assert_eq!(shortened("wip"), "wip");
        let cut = shortened(&"é".repeat(100));
        assert_eq!(cut.chars().count(), TITLE_CHARS);
        assert!(cut.ends_with('…'));
    }
}
