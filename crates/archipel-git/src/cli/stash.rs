//! Stashing some files only, in a new stash or on top of an existing one.
//!
//! `git stash push -- <path>` also records what other files have staged, and
//! nothing in Git adds a file to a stash. So the stash commit is built with
//! plumbing in a private index: it has the shape `git stash` gives it (the
//! worktree on top of `HEAD`, the index and, if any, the untracked files),
//! and `git stash apply` / `pop` read it as any other.

use std::collections::BTreeSet;

use archipel_model::ports::RefReader;
use archipel_model::{GitError, Oid, RepoPath};

use super::GitCli;
use super::read::oid;
use super::runner::{Cmd, CmdKind};
use super::squash::refuse;
use super::write::{nul_separated, pathspec_stdin};
use crate::gitdir::GitDirs;

/// The mode of a submodule in an index or a tree.
const GITLINK: &str = "160000";

fn literal(path: &str) -> String {
    format!(":(literal){path}")
}

/// The files of a set of paths, as a stash tells them apart.
struct Files {
    /// In the index or in `HEAD`.
    tracked: Vec<String>,
    /// The tracked ones `HEAD` has.
    in_head: BTreeSet<String>,
    /// Neither; folders listed file by file.
    untracked: Vec<String>,
    /// The index entries of the tracked ones: `<mode> <oid> 0\t<path>`.
    entries: Vec<String>,
}

/// The path of a `ls-files -s` or `ls-tree` record.
fn path_of(record: &str) -> Option<&str> {
    record.split_once('\t').map(|(_, path)| path)
}

impl GitCli {
    /// Reads a NUL-separated listing of `paths` (none: of everything).
    fn listing(
        &self,
        repo: &RepoPath,
        args: &[&str],
        paths: &[String],
    ) -> Result<Vec<String>, GitError> {
        let mut cmd = Cmd::new(repo.as_path(), CmdKind::Read, args);
        if !paths.is_empty() {
            cmd = cmd.arg("--").args(paths.iter().map(|p| literal(p)));
        }
        Ok(nul_separated(&self.runner.run(cmd)?.stdout))
    }

    fn files_of(&self, repo: &RepoPath, paths: &[String]) -> Result<Files, GitError> {
        // `ls-files` without a path lists the whole repository.
        if paths.is_empty() {
            return Err(refuse("no file to stash"));
        }
        let entries = self.listing(repo, &["ls-files", "-s", "-z"], paths)?;
        let conflicted = |e: &String| !e.split('\t').next().is_some_and(|m| m.ends_with(" 0"));
        if let Some(path) = entries
            .iter()
            .find(|e| conflicted(e))
            .and_then(|e| path_of(e))
        {
            return Err(refuse(format!("{path} is conflicted: resolve it first")));
        }
        // `ls-tree` takes plain paths, no pathspec magic.
        let head = nul_separated(
            &self
                .runner
                .run(
                    Cmd::new(
                        repo.as_path(),
                        CmdKind::Read,
                        &["ls-tree", "-r", "-z", "HEAD", "--"],
                    )
                    .args(paths.iter().map(String::as_str)),
                )?
                .stdout,
        );
        if let Some(path) = entries
            .iter()
            .chain(&head)
            .find(|e| e.starts_with(GITLINK))
            .and_then(|e| path_of(e))
        {
            return Err(refuse(format!(
                "{path} is a submodule: Git does not stash those"
            )));
        }
        let names = |records: &[String]| -> BTreeSet<String> {
            records
                .iter()
                .filter_map(|e| path_of(e).map(str::to_owned))
                .collect()
        };
        let in_head = names(&head);
        let tracked: Vec<String> = names(&entries).union(&in_head).cloned().collect();
        let mut untracked = self.listing(
            repo,
            &["ls-files", "--others", "--exclude-standard", "-z"],
            paths,
        )?;
        // Out of the index but in `HEAD`: a change of a tracked file.
        untracked.retain(|p| !in_head.contains(p));
        if let Some(nested) = untracked.iter().find(|p| p.ends_with('/')) {
            return Err(refuse(format!("{nested} is a repository of its own")));
        }
        Ok(Files {
            tracked,
            in_head,
            untracked,
            entries,
        })
    }

    /// The files the stash `stash` made on `head` changes or adds.
    fn stashed_files(
        &self,
        repo: &RepoPath,
        head: Oid,
        stash: Oid,
        untracked: Option<Oid>,
    ) -> Result<BTreeSet<String>, GitError> {
        let mut found = BTreeSet::new();
        for side in [stash.to_hex(), format!("{}^2", stash.to_hex())] {
            found.extend(self.listing(
                repo,
                &[
                    "diff-tree",
                    "-r",
                    "-z",
                    "--name-only",
                    "--no-renames",
                    &head.to_hex(),
                    &side,
                ],
                &[],
            )?);
        }
        if let Some(u) = untracked {
            found.extend(self.listing(
                repo,
                &["ls-tree", "-r", "-z", "--name-only", &u.to_hex()],
                &[],
            )?);
        }
        Ok(found)
    }

    /// See [`archipel_model::ports::StashWriter::stash_create_paths`].
    pub(super) fn create_path_stash(
        &self,
        repo: &RepoPath,
        paths: &[String],
        onto: Option<Oid>,
        message: &str,
    ) -> Result<Oid, GitError> {
        let head = self
            .resolve(repo, "HEAD")?
            .ok_or_else(|| refuse("HEAD has no commit to stash on"))?;
        let files = self.files_of(repo, paths)?;
        // What the stash starts from: the one added to, else nothing.
        let (mut worktree_base, mut index_base) = (head.to_hex(), head.to_hex());
        let mut stashed_untracked = None;
        if let Some(stash) = onto {
            let parents = self.parents(repo, stash)?;
            let [base, index, rest @ ..] = parents.as_slice() else {
                return Err(refuse(format!("{} is not a stash", stash.short(8))));
            };
            if *base != head {
                return Err(refuse("this stash was not made on the current commit"));
            }
            stashed_untracked = rest.first().copied();
            let already = self.stashed_files(repo, head, stash, stashed_untracked)?;
            // Adding it again would lose the version stashed first.
            if let Some(path) = files
                .tracked
                .iter()
                .chain(&files.untracked)
                .find(|p| already.contains(*p))
            {
                return Err(refuse(format!("{path} is already in this stash")));
            }
            (worktree_base, index_base) = (stash.to_hex(), index.to_hex());
        }
        let index = GitDirs::locate(repo.as_path())?
            .git_dir
            .join(format!("archipel-stash-{}.index", std::process::id()));
        let build = Build {
            cli: self,
            repo,
            index: &index,
        };
        let made = (|| {
            let staged = build.tree(&index_base, &["--index-info"], index_info(&files, head))?;
            let worktree = build.tree(
                &worktree_base,
                &["--add", "--remove", "--stdin"],
                pathspec_stdin(&files.tracked),
            )?;
            if files.untracked.is_empty()
                && staged == self.tree_of(repo, &index_base)?
                && worktree == self.tree_of(repo, &worktree_base)?
            {
                return Err(refuse("nothing to stash: the file has no change"));
            }
            let untracked = if files.untracked.is_empty() {
                stashed_untracked
            } else {
                let from = stashed_untracked.map_or_else(|| "--empty".to_owned(), |u| u.to_hex());
                let tree = build.tree(
                    &from,
                    &["--add", "--stdin"],
                    pathspec_stdin(&files.untracked),
                )?;
                Some(build.commit(&tree, &[], &format!("untracked files {message}"))?)
            };
            let staged = build.commit(&staged, &[head], &format!("index {message}"))?;
            let mut parents = vec![head, staged];
            parents.extend(untracked);
            build.commit(&worktree, &parents, message)
        })();
        let _ = std::fs::remove_file(&index);
        made
    }

    /// See [`archipel_model::ports::StashWriter::stash_clear_paths`].
    pub(super) fn clear_stashed_paths(
        &self,
        repo: &RepoPath,
        paths: &[String],
    ) -> Result<(), GitError> {
        let files = self.files_of(repo, paths)?;
        let run = |args: &[&str], paths: &mut dyn Iterator<Item = &String>| {
            let paths: Vec<String> = paths.map(|p| literal(p)).collect();
            if paths.is_empty() {
                return Ok(());
            }
            self.runner
                .run(Cmd::new(repo.as_path(), CmdKind::Write, args).args(paths))
                .map(drop)
        };
        run(
            &["restore", "--source=HEAD", "--staged", "--worktree", "--"],
            &mut files.in_head.iter(),
        )?;
        run(
            &["rm", "-q", "-f", "--"],
            &mut files.tracked.iter().filter(|p| !files.in_head.contains(*p)),
        )?;
        run(&["clean", "-f", "-q", "--"], &mut files.untracked.iter())
    }

    fn tree_of(&self, repo: &RepoPath, commit: &str) -> Result<String, GitError> {
        let rev = format!("{commit}^{{tree}}");
        let args = ["rev-parse", "--verify", "--end-of-options", &rev];
        Ok(self
            .runner
            .run(Cmd::new(repo.as_path(), CmdKind::Read, &args))?
            .stdout_text())
    }
}

/// `update-index --index-info` records giving an index the entries the real
/// one has for `files`, or none.
fn index_info(files: &Files, head: Oid) -> Vec<u8> {
    let staged: BTreeSet<&str> = files.entries.iter().filter_map(|e| path_of(e)).collect();
    let none = "0".repeat(head.to_hex().len());
    let removed = files
        .tracked
        .iter()
        .filter(|p| !staged.contains(p.as_str()))
        .map(|p| format!("0 {none}\t{p}"));
    let records: Vec<String> = removed.chain(files.entries.iter().cloned()).collect();
    pathspec_stdin(&records)
}

/// Builds trees in a private index, so the real one is never touched.
struct Build<'a> {
    cli: &'a GitCli,
    repo: &'a RepoPath,
    index: &'a std::path::Path,
}

impl Build<'_> {
    fn run(&self, args: &[&str], stdin: Option<Vec<u8>>) -> Result<String, GitError> {
        let mut cmd =
            Cmd::new(self.repo.as_path(), CmdKind::Write, args).env("GIT_INDEX_FILE", self.index);
        if let Some(stdin) = stdin {
            cmd = cmd.stdin(stdin);
        }
        Ok(self.cli.runner.run(cmd)?.stdout_text())
    }

    /// The tree of `from` (a commit, or `--empty`) changed by
    /// `git update-index -z <update>` reading `stdin`.
    fn tree(&self, from: &str, update: &[&str], stdin: Vec<u8>) -> Result<String, GitError> {
        self.run(&["read-tree", from], None)?;
        if !stdin.is_empty() {
            let args = [&["update-index", "-z"], update].concat();
            self.run(&args, Some(stdin))?;
        }
        self.run(&["write-tree"], None)
    }

    fn commit(&self, tree: &str, parents: &[Oid], message: &str) -> Result<Oid, GitError> {
        let mut args = vec!["commit-tree", "--no-gpg-sign", tree, "-m", message];
        let parents: Vec<String> = parents.iter().map(Oid::to_hex).collect();
        for p in &parents {
            args.extend(["-p", p]);
        }
        oid(&self.run(&args, None)?, "git commit-tree")
    }
}
