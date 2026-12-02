//! Interactive rebase of the current branch onto a commit or a branch: the
//! commits of `HEAD` that the target lacks, reordered, reworded, squashed,
//! fixed up or dropped, then replayed on the target.
//!
//! A real `git rebase -i`, so a step that conflicts stops it like any
//! rebase (continued, skipped or aborted with `sequence`). Archipel writes
//! the todo list and hands it to git as the sequence editor's result
//! (`GIT_SEQUENCE_EDITOR` copies it over git's). A new message is set by an
//! `exec git commit --amend -F <file>` line after its step: it runs once
//! the step is committed, even after a conflict was resolved. Local changes
//! are stashed and restored (`--autostash`).

use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use archipel_model::history::RebaseCommit;
use archipel_model::ports::RefReader as _;
use archipel_model::requests::{RebaseAction, RebaseStep};
use archipel_model::{GitError, Oid, RepoPath};

use super::GitCli;
use super::runner::{Cmd, CmdKind};
use super::squash::{normalized, refuse};
use crate::gitdir::GitDirs;

/// Directory of the Git directory holding the todo list and the messages.
const WORK_DIR: &str = "archipel-rebase";

/// The line setting the message of the commit made so far to a file's.
const AMEND: &str = "exec git commit --amend --allow-empty --no-verify --quiet -F";

impl GitCli {
    /// The commit `onto` names, and the commits of `HEAD` it lacks, oldest
    /// first: those `git rebase -i <onto>` lists (merges, and commits whose
    /// changes `onto` already has, left out).
    fn rebase_plan(&self, repo: &RepoPath, onto: &str) -> Result<(Oid, Vec<Oid>), GitError> {
        if GitDirs::locate(repo.as_path())?.in_progress().is_some() {
            return Err(refuse("finish or abort the operation in progress first"));
        }
        let head = self
            .resolve(repo, "HEAD")?
            .ok_or_else(|| refuse("HEAD has no commit"))?;
        let base = self
            .resolve(repo, onto)?
            .ok_or_else(|| refuse(format!("{onto} is not a commit")))?;
        let read = |args: &[&str], range: String| {
            self.runner
                .run(
                    Cmd::new(repo.as_path(), CmdKind::Read, args)
                        .arg("--end-of-options")
                        .arg(range),
                )
                .map(|out| out.stdout_text())
        };
        let merges = read(
            &["rev-list", "--min-parents=2", "--max-count=1"],
            format!("{}..{}", base.to_hex(), head.to_hex()),
        )?;
        if let Some(merge) = merges.lines().find(|l| !l.is_empty()) {
            return Err(refuse(format!(
                "{} is a merge: an interactive rebase cannot rework a history with merges",
                merge.get(..8).unwrap_or(merge)
            )));
        }
        let listed = read(
            &[
                "rev-list",
                "--reverse",
                "--topo-order",
                "--right-only",
                "--cherry-pick",
                "--no-merges",
            ],
            format!("{}...{}", base.to_hex(), head.to_hex()),
        )?;
        let commits = listed
            .lines()
            .filter(|l| !l.is_empty())
            .map(|l| {
                Oid::from_hex(l).map_err(|_| GitError::Parse {
                    what: "git rev-list",
                    detail: l.to_owned(),
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        if commits.is_empty() {
            return Err(refuse(format!(
                "nothing to rebase: {onto} already has every commit of HEAD"
            )));
        }
        Ok((base, commits))
    }

    pub(super) fn rebase_commits_impl(
        &self,
        repo: &RepoPath,
        onto: &str,
    ) -> Result<Vec<RebaseCommit>, GitError> {
        let (_, oids) = self.rebase_plan(repo, onto)?;
        let recorded = self.recorded(repo, &oids)?;
        Ok(oids
            .into_iter()
            .zip(recorded)
            .map(|(oid, r)| RebaseCommit {
                oid,
                author: r.author_name,
                message: r.message,
            })
            .collect())
    }

    pub(super) fn interactive_rebase_impl(
        &self,
        repo: &RepoPath,
        onto: &str,
        steps: &[RebaseStep],
    ) -> Result<(), GitError> {
        let (base, oids) = self.rebase_plan(repo, onto)?;
        check_steps(&oids, steps)?;
        let dirs = GitDirs::locate(repo.as_path())?;
        let git_dir = if dirs.git_dir.is_absolute() {
            dirs.git_dir
        } else {
            repo.as_path().join(dirs.git_dir)
        };
        let work = git_dir.join(WORK_DIR);
        let _ = std::fs::remove_dir_all(&work);
        std::fs::create_dir_all(&work).map_err(|e| io_error(&work, &e))?;
        let todo = todo_list(steps, |i, message| {
            let path = work.join(format!("message-{i}"));
            std::fs::write(&path, normalized(message)).map_err(|e| io_error(&path, &e))?;
            Ok(path)
        })?;
        let todo_path = work.join("todo");
        std::fs::write(&todo_path, todo).map_err(|e| io_error(&todo_path, &e))?;
        // git runs the sequence editor through its shell, on its todo
        // file: ours replaces it.
        let cmd = Cmd::new(
            repo.as_path(),
            CmdKind::Write,
            &["rebase", "--interactive", "--autostash"],
        )
        .env(
            "GIT_SEQUENCE_EDITOR",
            format!("cp {}", sh_quote(&todo_path)),
        )
        .arg("--end-of-options")
        .arg(base.to_hex());
        self.runner.run(cmd).map(drop)
    }
}

/// Checks `steps` against `commits`: each commit exactly once, something
/// before a squash or fixup to meld it into, no empty message.
fn check_steps(commits: &[Oid], steps: &[RebaseStep]) -> Result<(), GitError> {
    let known: HashSet<Oid> = commits.iter().copied().collect();
    let mut seen = HashSet::new();
    for step in steps {
        if !known.contains(&step.commit) {
            return Err(refuse(format!(
                "{} is not among the commits rebased",
                step.commit.short(8)
            )));
        }
        if !seen.insert(step.commit) {
            return Err(refuse(format!("{} is listed twice", step.commit.short(8))));
        }
    }
    if seen.len() != known.len() {
        return Err(refuse(
            "every commit must be listed (drop the ones to leave out)",
        ));
    }
    let first_kept = steps.iter().find(|s| s.action != RebaseAction::Drop);
    if first_kept.is_none() {
        return Err(refuse("every commit is dropped: keep at least one"));
    }
    if let Some(step) = first_kept
        && matches!(step.action, RebaseAction::Squash | RebaseAction::Fixup)
    {
        return Err(refuse(format!(
            "{} has no commit before it to be melded into",
            step.commit.short(8)
        )));
    }
    if steps
        .iter()
        .any(|s| s.message.as_ref().is_some_and(|m| m.trim().is_empty()))
    {
        return Err(refuse("a commit message cannot be empty"));
    }
    Ok(())
}

/// The todo list of `steps`; `message_file` writes the new message of step
/// `i` and returns its path.
fn todo_list(
    steps: &[RebaseStep],
    mut message_file: impl FnMut(usize, &str) -> Result<PathBuf, GitError>,
) -> Result<String, GitError> {
    let mut todo = String::new();
    for (i, step) in steps.iter().enumerate() {
        let verb = match step.action {
            RebaseAction::Pick => "pick",
            RebaseAction::Squash => "squash",
            RebaseAction::Fixup => "fixup",
            RebaseAction::Drop => "drop",
        };
        let _ = writeln!(todo, "{verb} {}", step.commit.to_hex());
        if let Some(message) = &step.message
            && step.action != RebaseAction::Drop
        {
            let path = message_file(i, message)?;
            let _ = writeln!(todo, "{AMEND} {}", sh_quote(&path));
        }
    }
    Ok(todo)
}

/// `path` as one single-quoted word of git's shell (forward slashes: the
/// shell of Git for Windows reads `C:/…`).
fn sh_quote(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    format!("'{}'", text.replace('\'', r"'\''"))
}

fn io_error(path: &Path, e: &std::io::Error) -> GitError {
    GitError::Backend(format!("cannot write {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn oid(n: u8) -> Oid {
        Oid::from_hex(&format!("{n:02x}").repeat(20)).unwrap()
    }

    fn step(n: u8, action: RebaseAction, message: Option<&str>) -> RebaseStep {
        RebaseStep {
            commit: oid(n),
            action,
            message: message.map(str::to_owned),
        }
    }

    fn commits(ns: &[u8]) -> Vec<Oid> {
        ns.iter().map(|&n| oid(n)).collect()
    }

    #[test]
    fn the_todo_list_sets_messages_after_their_step() {
        let steps = [
            step(2, RebaseAction::Pick, Some("new two")),
            step(1, RebaseAction::Pick, None),
            step(3, RebaseAction::Squash, Some("one and three")),
            step(4, RebaseAction::Drop, Some("ignored")),
        ];
        let todo = todo_list(&steps, |i, _| {
            Ok(PathBuf::from(format!(r"C:\git\it's\m{i}")))
        })
        .unwrap();
        let expected = [
            format!("pick {}", oid(2).to_hex()),
            format!(r"{AMEND} 'C:/git/it'\''s/m0'"),
            format!("pick {}", oid(1).to_hex()),
            format!("squash {}", oid(3).to_hex()),
            format!(r"{AMEND} 'C:/git/it'\''s/m2'"),
            format!("drop {}", oid(4).to_hex()),
        ];
        assert_eq!(todo, expected.join("\n") + "\n");
    }

    #[test]
    fn steps_list_every_commit_once_with_something_to_meld_into() {
        let all = commits(&[1, 2, 3]);
        let ok = [
            step(1, RebaseAction::Drop, None),
            step(2, RebaseAction::Pick, None),
            step(3, RebaseAction::Fixup, None),
        ];
        assert!(check_steps(&all, &ok).is_ok());
        let missing = [
            step(1, RebaseAction::Pick, None),
            step(2, RebaseAction::Pick, None),
        ];
        assert!(check_steps(&all, &missing).is_err());
        let twice = [
            step(1, RebaseAction::Pick, None),
            step(1, RebaseAction::Pick, None),
            step(3, RebaseAction::Pick, None),
        ];
        assert!(check_steps(&all, &twice).is_err());
        let nothing_before = [
            step(1, RebaseAction::Drop, None),
            step(2, RebaseAction::Squash, None),
            step(3, RebaseAction::Pick, None),
        ];
        assert!(check_steps(&all, &nothing_before).is_err());
        let empty_message = [
            step(1, RebaseAction::Pick, Some("  ")),
            step(2, RebaseAction::Pick, None),
            step(3, RebaseAction::Pick, None),
        ];
        assert!(check_steps(&all, &empty_message).is_err());
        let all_dropped = [
            step(1, RebaseAction::Drop, None),
            step(2, RebaseAction::Drop, None),
            step(3, RebaseAction::Drop, None),
        ];
        assert!(check_steps(&all, &all_dropped).is_err());
    }
}
