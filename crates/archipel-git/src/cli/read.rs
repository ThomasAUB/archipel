//! Reader traits implemented with the CLI (also the fallback for `gix`).

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::ops::ControlFlow;
use std::thread;

use archipel_model::changes::FileChange;
use archipel_model::diff::{FileDiff, NumStat};
use archipel_model::history::{CommitMeta, CommitText, TopologyNode, WalkOrder};
use archipel_model::journal::{HeadRef, RefSnapshot};
use archipel_model::ports::{
    ChurnReader, CommitChurn, DiffReader, DiffSide, HistoryReader, RangeStart, RefReader,
    RemoteInfo, RemoteReader, StashReader, StatusReader,
};
use archipel_model::refs::{BranchInfo, RefKind, RefTip, StashEntry, TagInfo};
use archipel_model::stats::{BlobSize, CommitRecord, RepoStorage, TreeFile};
use archipel_model::{
    CancelToken, ChangedFiles, ContainingBranch, GitError, HeadState, Oid, RepoPath, RepoSummary,
    Timestamp, Upstream,
};

use super::GitCli;
use super::runner::{Cmd, CmdKind};
use crate::gitdir::{GitDirs, has_submodules};
use crate::parse::diff::parse_unified_diff;
use crate::parse::insight::{
    LINGUIST_ATTRS, RECORD_FORMAT, apply_linguist_attrs, parse_blob_size, parse_count_objects,
    parse_grep_count, parse_record,
};
use crate::parse::numstat::{CHURN_FORMAT, parse_churn_record, parse_numstat};
use crate::parse::refs::{
    BRANCH_FORMAT, TAG_FORMAT, TIP_FORMAT, parse_branches, parse_tags, parse_tips,
};
use crate::parse::status::{StatusReport, parse_status};

pub(super) const META_FORMAT: &str = "--format=%H%x1f%s%x1f%an%x1f%ae%x1f%at%x1f%ct";
/// [`META_FORMAT`] then the full message; records separated by NUL (`-z`).
const TEXT_FORMAT: &str = "--format=%H%x1f%s%x1f%an%x1f%ae%x1f%at%x1f%ct%x1f%B";

impl GitCli {
    fn read(&self, repo: &RepoPath, args: &[&str]) -> Result<String, GitError> {
        Ok(self
            .runner
            .run(Cmd::new(repo.as_path(), CmdKind::Read, args))?
            .stdout_text())
    }

    fn status_report(
        &self,
        repo: &RepoPath,
        untracked_all: bool,
    ) -> Result<StatusReport, GitError> {
        let untracked = if untracked_all {
            "--untracked-files=all"
        } else {
            "--untracked-files=normal"
        };
        let out = self.runner.run(Cmd::new(
            repo.as_path(),
            CmdKind::Read,
            &[
                "status",
                "--porcelain=v2",
                "--branch",
                "--show-stash",
                "-z",
                untracked,
            ],
        ))?;
        parse_status(&out.stdout)
    }

    /// The local and remote-tracking branches whose history contains `head`.
    fn containing_branches(
        &self,
        repo: &RepoPath,
        head: Oid,
    ) -> Result<Vec<ContainingBranch>, GitError> {
        let head = head.to_hex();
        let refs = self.read(
            repo,
            &[
                "for-each-ref",
                "--format=%(refname)",
                "--contains",
                &head,
                "refs/heads",
                "refs/remotes",
            ],
        )?;
        let candidates: Vec<(&str, String, bool)> = refs
            .lines()
            .filter_map(|full| {
                if let Some(n) = full.strip_prefix("refs/heads/") {
                    Some((full, n.to_owned(), false))
                } else {
                    let n = full.strip_prefix("refs/remotes/")?;
                    (!n.ends_with("/HEAD")).then(|| (full, n.to_owned(), true))
                }
            })
            .collect();
        // One `rev-list --count` per branch, a few at a time.
        let mut out = Vec::with_capacity(candidates.len());
        for chunk in candidates.chunks(8) {
            let counts = thread::scope(|s| {
                let handles: Vec<_> = chunk
                    .iter()
                    .map(|(full, _, _)| {
                        let range = format!("{head}..{full}");
                        s.spawn(move || self.read(repo, &["rev-list", "--count", &range]))
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|h| {
                        h.join()
                            .map_err(|_| GitError::Backend("rev-list thread panicked".into()))?
                    })
                    .collect::<Result<Vec<_>, GitError>>()
            })?;
            for ((_, name, is_remote), count) in chunk.iter().zip(counts) {
                let ahead = count.trim().parse().map_err(|_| GitError::Parse {
                    what: "git rev-list --count",
                    detail: count.clone(),
                })?;
                out.push(ContainingBranch {
                    name: name.clone(),
                    is_remote: *is_remote,
                    ahead,
                });
            }
        }
        Ok(ContainingBranch::nearest(out))
    }

    /// `git describe --tags`; `None` when there is no tag (or no commit).
    pub(crate) fn describe(&self, repo: &RepoPath) -> Result<Option<String>, GitError> {
        let out = self.runner.run(
            Cmd::new(repo.as_path(), CmdKind::Read, &["describe", "--tags"]).ok_codes(&[0, 128]),
        )?;
        let text = out.stdout_text();
        Ok((out.code == Some(0) && !text.is_empty()).then_some(text))
    }
}

pub(super) fn oid(text: &str, what: &'static str) -> Result<Oid, GitError> {
    Oid::from_hex(text).map_err(|_| GitError::Parse {
        what,
        detail: text.to_owned(),
    })
}

impl StatusReader for GitCli {
    fn summary(&self, repo: &RepoPath) -> Result<RepoSummary, GitError> {
        let dirs = GitDirs::locate(repo.as_path())?;
        // `describe` and `status` are independent: run them concurrently.
        let (status, describe) = thread::scope(|s| {
            let describe = s.spawn(|| self.describe(repo));
            let status = self.status_report(repo, false);
            (status, describe.join())
        });
        let status = status?;
        let describe =
            describe.map_err(|_| GitError::Backend("describe thread panicked".into()))??;
        let head = match (&status.branch, status.head_oid) {
            (Some(b), Some(_)) => HeadState::Branch(b.clone()),
            (Some(b), None) => HeadState::Unborn(b.clone()),
            (None, Some(o)) => HeadState::Detached(o),
            (None, None) => {
                return Err(GitError::Parse {
                    what: "git status",
                    detail: "no HEAD".into(),
                });
            }
        };
        let containing_branches = match head {
            HeadState::Detached(oid) => self.containing_branches(repo, oid)?,
            _ => Vec::new(),
        };
        let upstream = status.upstream.as_ref().map(|name| {
            let (ahead, behind) = status.ahead_behind.unwrap_or((0, 0));
            Upstream {
                name: name.clone(),
                ahead,
                behind,
                gone: status.ahead_behind.is_none(),
            }
        });
        Ok(RepoSummary {
            head,
            head_oid: status.head_oid,
            upstream,
            changes: status.counts(),
            stash_count: status.stash_count,
            describe,
            last_fetch: dirs.last_fetch(),
            in_progress: dirs.in_progress(),
            has_submodules: has_submodules(repo.as_path()),
            computed_at: Timestamp::now(),
            changed_files: ChangedFiles::capped(status.changes),
            containing_branches,
        })
    }

    fn changes(&self, repo: &RepoPath) -> Result<Vec<FileChange>, GitError> {
        Ok(self.status_report(repo, true)?.changes)
    }
}

impl RefReader for GitCli {
    fn branches(&self, repo: &RepoPath) -> Result<Vec<BranchInfo>, GitError> {
        let format = format!("--format={BRANCH_FORMAT}");
        parse_branches(&self.read(
            repo,
            &["for-each-ref", &format, "refs/heads", "refs/remotes"],
        )?)
    }

    fn tags(&self, repo: &RepoPath) -> Result<Vec<TagInfo>, GitError> {
        let format = format!("--format={TAG_FORMAT}");
        parse_tags(&self.read(repo, &["for-each-ref", &format, "refs/tags"])?)
    }

    fn ref_tips(&self, repo: &RepoPath) -> Result<Vec<RefTip>, GitError> {
        let format = format!("--format={TIP_FORMAT}");
        let mut tips = parse_tips(&self.read(repo, &["for-each-ref", &format])?)?;
        if let Some(head) = self.resolve(repo, "HEAD")? {
            tips.insert(
                0,
                RefTip {
                    name: "HEAD".into(),
                    kind: RefKind::Head,
                    target: head,
                },
            );
        }
        Ok(tips)
    }

    fn resolve(&self, repo: &RepoPath, rev: &str) -> Result<Option<Oid>, GitError> {
        let spec = format!("{rev}^{{commit}}");
        let out = self.runner.run(
            Cmd::new(
                repo.as_path(),
                CmdKind::Read,
                &["rev-parse", "-q", "--verify", "--end-of-options", &spec],
            )
            .ok_codes(&[0, 1, 128]),
        )?;
        let text = out.stdout_text();
        if out.code == Some(0) && !text.is_empty() {
            oid(&text, "git rev-parse").map(Some)
        } else {
            Ok(None)
        }
    }

    fn snapshot(&self, repo: &RepoPath, refs: &[String]) -> Result<RefSnapshot, GitError> {
        let sym = self.runner.run(
            Cmd::new(
                repo.as_path(),
                CmdKind::Read,
                &["symbolic-ref", "-q", "HEAD"],
            )
            .ok_codes(&[0, 1]),
        )?;
        let head = if sym.code == Some(0) {
            HeadRef::Symbolic(sym.stdout_text())
        } else {
            let target = self
                .resolve(repo, "HEAD")?
                .ok_or_else(|| GitError::InvalidRequest("HEAD is invalid".into()))?;
            HeadRef::Detached(target)
        };
        let mut values = Vec::with_capacity(refs.len());
        if !refs.is_empty() {
            let out = self.runner.run(
                Cmd::new(
                    repo.as_path(),
                    CmdKind::Read,
                    &["for-each-ref", "--format=%(refname)%00%(objectname)"],
                )
                .args(refs.iter().map(String::as_str)),
            )?;
            let text = out.stdout_text();
            let found: Vec<(&str, &str)> =
                text.lines().filter_map(|l| l.split_once('\0')).collect();
            for name in refs {
                let target = found
                    .iter()
                    .find(|(n, _)| n == name)
                    .map(|(_, o)| oid(o, "for-each-ref"))
                    .transpose()?;
                values.push((name.clone(), target));
            }
        }
        Ok(RefSnapshot { head, refs: values })
    }
}

impl RemoteReader for GitCli {
    fn remotes(&self, repo: &RepoPath) -> Result<Vec<RemoteInfo>, GitError> {
        let out = self.runner.run(
            Cmd::new(
                repo.as_path(),
                CmdKind::Read,
                &["config", "--get-regexp", r"^remote\..*\.(push)?url$"],
            )
            .ok_codes(&[0, 1]),
        )?;
        let mut remotes: Vec<RemoteInfo> = Vec::new();
        let mut push_urls: Vec<(String, String)> = Vec::new();
        for l in out.stdout_text().lines() {
            let Some((key, url)) = l.split_once(' ') else {
                continue;
            };
            let Some(key) = key.strip_prefix("remote.") else {
                continue;
            };
            if let Some(name) = key.strip_suffix(".pushurl") {
                push_urls.push((name.to_owned(), url.to_owned()));
            } else if let Some(name) = key.strip_suffix(".url") {
                remotes.push(RemoteInfo {
                    name: name.to_owned(),
                    url: url.to_owned(),
                    push_url: None,
                });
            }
        }
        // The first push URL of a remote is the one pushes use.
        for (name, url) in push_urls {
            if let Some(r) = remotes
                .iter_mut()
                .find(|r| r.name == name && r.push_url.is_none())
            {
                r.push_url = Some(url);
            }
        }
        Ok(remotes)
    }
}

impl HistoryReader for GitCli {
    fn walk_topology(
        &self,
        repo: &RepoPath,
        order: WalkOrder,
        sink: &mut dyn FnMut(TopologyNode) -> ControlFlow<()>,
        cancel: &CancelToken,
    ) -> Result<(), GitError> {
        self.walk_topology_with(repo, order, &[], sink, cancel)
    }

    fn walk_topology_with(
        &self,
        repo: &RepoPath,
        order: WalkOrder,
        extra: &[Oid],
        sink: &mut dyn FnMut(TopologyNode) -> ControlFlow<()>,
        cancel: &CancelToken,
    ) -> Result<(), GitError> {
        // Only the refs the graph labels start a walk: backups such as
        // `refs/original/*` or `refs/notes/*` would draw unlabelled lines.
        let head = self.resolve(repo, "HEAD")?;
        if head.is_none()
            && extra.is_empty()
            && self
                .read(
                    repo,
                    &[
                        "for-each-ref",
                        "--count=1",
                        "refs/heads",
                        "refs/remotes",
                        "refs/tags",
                    ],
                )?
                .is_empty()
        {
            return Ok(()); // nothing to draw
        }
        let order = match order {
            WalkOrder::Topological => "--topo-order",
            WalkOrder::Date => "--date-order",
        };
        let mut args = vec!["rev-list", "--parents", order];
        if head.is_some() {
            args.push("HEAD");
        }
        args.extend(["--branches", "--remotes", "--tags"]);
        let extra: Vec<String> = extra.iter().map(ToString::to_string).collect();
        args.extend(extra.iter().map(String::as_str));
        let cmd = Cmd::new(repo.as_path(), CmdKind::Read, &args).cancel(cancel);
        self.runner.stream(cmd, b'\n', &mut |line| {
            let text = std::str::from_utf8(line).map_err(|e| GitError::Backend(e.to_string()))?;
            let mut ids = text.split(' ').filter(|s| !s.is_empty());
            let Some(first) = ids.next() else {
                return Ok(ControlFlow::Continue(()));
            };
            let node = TopologyNode {
                oid: oid(first, "git rev-list")?,
                parents: ids
                    .map(|p| oid(p, "git rev-list"))
                    .collect::<Result<_, _>>()?,
            };
            Ok(sink(node))
        })
    }

    fn walk_topology_from(
        &self,
        repo: &RepoPath,
        order: WalkOrder,
        starts: &[Oid],
        sink: &mut dyn FnMut(TopologyNode) -> ControlFlow<()>,
        cancel: &CancelToken,
    ) -> Result<(), GitError> {
        if starts.is_empty() {
            return Ok(());
        }
        let order = match order {
            WalkOrder::Topological => "--topo-order",
            WalkOrder::Date => "--date-order",
        };
        let starts: Vec<String> = starts.iter().map(ToString::to_string).collect();
        let mut args = vec!["rev-list", "--parents", order];
        args.extend(starts.iter().map(String::as_str));
        let cmd = Cmd::new(repo.as_path(), CmdKind::Read, &args).cancel(cancel);
        self.runner.stream(cmd, b'\n', &mut |line| {
            let text = std::str::from_utf8(line).map_err(|e| GitError::Backend(e.to_string()))?;
            let mut ids = text.split(' ').filter(|s| !s.is_empty());
            let Some(first) = ids.next() else {
                return Ok(ControlFlow::Continue(()));
            };
            let node = TopologyNode {
                oid: oid(first, "git rev-list")?,
                parents: ids
                    .map(|p| oid(p, "git rev-list"))
                    .collect::<Result<_, _>>()?,
            };
            Ok(sink(node))
        })
    }

    fn commit_meta(&self, repo: &RepoPath, oids: &[Oid]) -> Result<Vec<CommitMeta>, GitError> {
        if oids.is_empty() {
            return Ok(Vec::new());
        }
        let out = self.runner.run(
            Cmd::new(
                repo.as_path(),
                CmdKind::Read,
                &["log", "--no-walk=unsorted", "--stdin", META_FORMAT],
            )
            .stdin(oid_lines(oids)),
        )?;
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter(|l| !l.is_empty())
            .map(parse_meta)
            .collect()
    }

    fn commit_texts(&self, repo: &RepoPath, oids: &[Oid]) -> Result<Vec<CommitText>, GitError> {
        if oids.is_empty() {
            return Ok(Vec::new());
        }
        let out = self.runner.run(
            Cmd::new(
                repo.as_path(),
                CmdKind::Read,
                &["log", "-z", "--no-walk=unsorted", "--stdin", TEXT_FORMAT],
            )
            .stdin(oid_lines(oids)),
        )?;
        String::from_utf8_lossy(&out.stdout)
            .split('\0')
            .map(|r| r.trim_start_matches('\n'))
            .filter(|r| !r.is_empty())
            .map(parse_text)
            .collect()
    }

    fn commit_message(&self, repo: &RepoPath, commit: Oid) -> Result<String, GitError> {
        let out = self.runner.run(
            Cmd::new(
                repo.as_path(),
                CmdKind::Read,
                &["show", "-s", "--format=%B"],
            )
            .arg(commit.to_hex()),
        )?;
        Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_owned())
    }

    fn is_ancestor(
        &self,
        repo: &RepoPath,
        ancestor: Oid,
        descendant: Oid,
    ) -> Result<bool, GitError> {
        let out = self.runner.run(
            Cmd::new(
                repo.as_path(),
                CmdKind::Read,
                &["merge-base", "--is-ancestor"],
            )
            .arg(ancestor.to_hex())
            .arg(descendant.to_hex())
            .ok_codes(&[0, 1]),
        )?;
        Ok(out.code == Some(0))
    }

    fn commits_between(
        &self,
        repo: &RepoPath,
        since: Option<Oid>,
        tip: Oid,
        limit: usize,
        cancel: &CancelToken,
    ) -> Result<Vec<CommitText>, GitError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let max = format!("--max-count={limit}");
        let mut cmd = Cmd::new(
            repo.as_path(),
            CmdKind::Read,
            &["log", "-z", TEXT_FORMAT, &max],
        )
        .arg(tip.to_hex())
        .cancel(cancel);
        if let Some(since) = since {
            cmd = cmd.arg(format!("^{}", since.to_hex()));
        }
        let out = self.runner.run(cmd.arg("--"))?;
        String::from_utf8_lossy(&out.stdout)
            .split('\0')
            .map(|r| r.trim_start_matches('\n'))
            .filter(|r| !r.is_empty())
            .map(parse_text)
            .collect()
    }
}

/// Commit ids one per line, for `--stdin`.
fn oid_lines(oids: &[Oid]) -> String {
    let mut input = String::with_capacity(oids.len() * 65);
    for o in oids {
        input.push_str(&o.to_hex());
        input.push('\n');
    }
    input
}

/// A [`TEXT_FORMAT`] record: the metadata fields, then the message (which
/// may hold anything, so it is split off last).
fn parse_text(record: &str) -> Result<CommitText, GitError> {
    let Some(i) = record.match_indices('\x1f').nth(5).map(|(i, _)| i) else {
        return Err(GitError::Parse {
            what: "git log text",
            detail: record.to_owned(),
        });
    };
    Ok(CommitText {
        meta: parse_meta(&record[..i])?,
        message: record[i + 1..].trim_end().to_owned(),
    })
}

pub(super) fn parse_meta(line: &str) -> Result<CommitMeta, GitError> {
    let f: Vec<&str> = line.split('\x1f').collect();
    let [hash, summary, name, email, at, ct] = f[..] else {
        return Err(GitError::Parse {
            what: "git log meta",
            detail: line.to_owned(),
        });
    };
    Ok(CommitMeta {
        oid: oid(hash, "git log")?,
        summary: summary.to_owned(),
        author_name: name.to_owned(),
        author_email: email.to_owned(),
        author_time: Timestamp(at.parse().unwrap_or(0)),
        commit_time: Timestamp(ct.parse().unwrap_or(0)),
    })
}

impl ChurnReader for GitCli {
    fn walk_churn(
        &self,
        repo: &RepoPath,
        since: Option<Oid>,
        sink: &mut dyn FnMut(CommitChurn) -> ControlFlow<()>,
        cancel: &CancelToken,
    ) -> Result<(), GitError> {
        if self.resolve(repo, "HEAD")?.is_none() {
            return Ok(());
        }
        let mut cmd = Cmd::new(
            repo.as_path(),
            CmdKind::Read,
            &[
                "log",
                "-z",
                "--numstat",
                "--no-renames",
                CHURN_FORMAT,
                "HEAD",
            ],
        )
        .cancel(cancel);
        if let Some(since) = since {
            cmd = cmd.arg(format!("^{since}"));
        }
        self.runner.stream(cmd, 0x1e, &mut |record| {
            if record.is_empty() {
                return Ok(ControlFlow::Continue(()));
            }
            let churn = parse_churn_record(&String::from_utf8_lossy(record))?;
            Ok(sink(churn))
        })
    }

    fn walk_records(
        &self,
        repo: &RepoPath,
        rev: &str,
        sink: &mut dyn FnMut(CommitRecord) -> ControlFlow<()>,
        cancel: &CancelToken,
    ) -> Result<(), GitError> {
        if self.resolve(repo, rev)?.is_none() {
            return Ok(());
        }
        let cmd = Cmd::new(
            repo.as_path(),
            CmdKind::Read,
            &["log", "-z", "--numstat", "--no-renames", RECORD_FORMAT],
        )
        .arg(rev)
        .arg("--")
        .cancel(cancel);
        self.runner.stream(cmd, 0x1e, &mut |record| {
            if record.is_empty() {
                return Ok(ControlFlow::Continue(()));
            }
            Ok(sink(parse_record(&String::from_utf8_lossy(record))?))
        })
    }

    fn count_commits(
        &self,
        repo: &RepoPath,
        rev: &str,
        exclude: Oid,
    ) -> Result<Option<u64>, GitError> {
        let out = self.read(
            repo,
            &[
                "rev-list",
                "--count",
                rev,
                &format!("^{}", exclude.to_hex()),
                "--",
            ],
        )?;
        Ok(out.trim().parse().ok())
    }

    fn storage(
        &self,
        repo: &RepoPath,
        largest: usize,
        cancel: &CancelToken,
    ) -> Result<RepoStorage, GitError> {
        let mut storage = RepoStorage::default();
        parse_count_objects(&self.read(repo, &["count-objects", "-v"])?, &mut storage);
        let dirs = GitDirs::locate(repo.as_path())?;
        storage.git_dir_bytes = dir_size(&dirs.common_dir, cancel)?;
        storage.shallow = dirs.common_dir.join("shallow").is_file();
        storage.lfs = dirs.common_dir.join("lfs").is_dir()
            || std::fs::read_to_string(repo.as_path().join(".gitattributes"))
                .is_ok_and(|a| a.contains("filter=lfs"));
        if largest == 0 {
            return Ok(storage);
        }
        // The biggest blobs, kept in a bounded min-heap; more than asked
        // for, as some may be unreachable.
        let candidates = largest * 4;
        let mut top: BinaryHeap<Reverse<(u64, Oid)>> = BinaryHeap::with_capacity(candidates + 1);
        let cmd = Cmd::new(
            repo.as_path(),
            CmdKind::Read,
            &[
                "cat-file",
                "--batch-all-objects",
                "--batch-check=%(objecttype) %(objectname) %(objectsize)",
            ],
        )
        .cancel(cancel);
        self.runner.stream(cmd, b'\n', &mut |line| {
            if let Some((oid, size)) = parse_blob_size(&String::from_utf8_lossy(line)) {
                top.push(Reverse((size, oid)));
                if top.len() > candidates {
                    top.pop();
                }
            }
            Ok(ControlFlow::Continue(()))
        })?;
        let mut blobs: Vec<BlobSize> = top
            .into_iter()
            .map(|Reverse((bytes, oid))| BlobSize {
                oid,
                path: String::new(),
                reachable: false,
                bytes,
            })
            .collect();
        blobs.sort_by_key(|b| Reverse(b.bytes));
        // Their paths, from the objects reachable from any ref.
        let mut missing = blobs.len();
        if missing > 0 {
            let cmd = Cmd::new(
                repo.as_path(),
                CmdKind::Read,
                &["rev-list", "--objects", "--all"],
            )
            .cancel(cancel);
            self.runner.stream(cmd, b'\n', &mut |line| {
                let line = String::from_utf8_lossy(line);
                let Some((hex, path)) = line.trim_end().split_once(' ') else {
                    return Ok(ControlFlow::Continue(()));
                };
                let Ok(oid) = Oid::from_hex(hex) else {
                    return Ok(ControlFlow::Continue(()));
                };
                for blob in blobs.iter_mut().filter(|b| b.oid == oid && !b.reachable) {
                    path.clone_into(&mut blob.path);
                    blob.reachable = true;
                    missing -= 1;
                }
                Ok(if missing == 0 {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                })
            })?;
        }
        // The largest reachable blobs, and the few largest unreachable ones.
        let (reachable, unreachable): (Vec<BlobSize>, Vec<BlobSize>) =
            blobs.into_iter().partition(|b| b.reachable);
        let mut blobs: Vec<BlobSize> = reachable
            .into_iter()
            .take(largest)
            .chain(unreachable.into_iter().take(3))
            .collect();
        blobs.sort_by_key(|b| Reverse(b.bytes));
        storage.largest_blobs = blobs;
        Ok(storage)
    }

    fn tree_files(
        &self,
        repo: &RepoPath,
        rev: &str,
        cancel: &CancelToken,
    ) -> Result<Vec<TreeFile>, GitError> {
        let Some(oid) = self.resolve(repo, rev)? else {
            return Ok(Vec::new());
        };
        let hex = oid.to_hex();
        // Every line matches the empty pattern; `-I` leaves binary files
        // out, and submodules are not searched. Exit code 1: no text file.
        let cmd = Cmd::new(
            repo.as_path(),
            CmdKind::Read,
            &["grep", "-c", "-I", "-z", "--no-color", "-e", ""],
        )
        .arg(hex.as_str())
        .arg("--")
        .ok_codes(&[0, 1])
        .cancel(cancel);
        let mut files = Vec::new();
        self.runner.stream(cmd, b'\n', &mut |line| {
            files.extend(parse_grep_count(line, &hex));
            Ok(ControlFlow::Continue(()))
        })?;
        // `linguist-*` attributes, as of that commit (`--source`, Git 2.40),
        // when the tree has a `.gitattributes`.
        let attributed = files
            .iter()
            .any(|f| f.path.rsplit('/').next() == Some(".gitattributes"));
        if attributed {
            cancel.check()?;
            let paths: Vec<u8> = files
                .iter()
                .flat_map(|f| f.path.bytes().chain([0]))
                .collect();
            let out = self.runner.run(
                Cmd::new(
                    repo.as_path(),
                    CmdKind::Read,
                    &["check-attr", "-z", "--stdin"],
                )
                .arg(format!("--source={hex}"))
                .args(LINGUIST_ATTRS)
                .stdin(paths)
                .cancel(cancel),
            );
            match out {
                Ok(out) => apply_linguist_attrs(&out.stdout, &mut files),
                Err(GitError::Cancelled) => return Err(GitError::Cancelled),
                Err(e) => tracing::debug!("linguist attributes: {e}"),
            }
        }
        Ok(files)
    }
}

/// Total size of the files under `dir`, in bytes.
fn dir_size(dir: &std::path::Path, cancel: &CancelToken) -> Result<u64, GitError> {
    let mut total = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        cancel.check()?;
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                stack.push(entry.path());
            } else {
                total += meta.len();
            }
        }
    }
    Ok(total)
}

const DIFF_ARGS: [&str; 5] = [
    "-M",
    "--no-ext-diff",
    "--src-prefix=a/",
    "--dst-prefix=b/",
    "--no-color",
];

impl GitCli {
    /// The commit a range diff from `start` starts from; `None` from the
    /// empty tree (before a root commit).
    fn range_base(&self, repo: &RepoPath, start: RangeStart) -> Result<Option<Oid>, GitError> {
        match start {
            RangeStart::ParentOf(oid) => self.resolve(repo, &format!("{}^", oid.to_hex())),
            RangeStart::At(oid) => Ok(Some(oid)),
        }
    }
}

impl DiffReader for GitCli {
    fn commit_diff(&self, repo: &RepoPath, commit: Oid) -> Result<Vec<FileDiff>, GitError> {
        let out = self.runner.run(
            Cmd::new(
                repo.as_path(),
                CmdKind::Read,
                &["show", "--format=", "--diff-merges=first-parent"],
            )
            .args(DIFF_ARGS)
            .arg(commit.to_hex()),
        )?;
        Ok(parse_unified_diff(
            &String::from_utf8_lossy(&out.stdout),
            self.max_diff_bytes,
        ))
    }

    fn range_diff(
        &self,
        repo: &RepoPath,
        start: RangeStart,
        newest: Oid,
    ) -> Result<Vec<FileDiff>, GitError> {
        let base = match self.range_base(repo, start)? {
            Some(base) => base.to_hex(),
            // A root commit: from the empty tree, whose id depends on the
            // repository's hash function.
            None => self
                .runner
                .run(
                    Cmd::new(
                        repo.as_path(),
                        CmdKind::Read,
                        &["hash-object", "-t", "tree", "--stdin"],
                    )
                    .stdin(Vec::new()),
                )?
                .stdout_text(),
        };
        let out = self.runner.run(
            Cmd::new(repo.as_path(), CmdKind::Read, &["diff"])
                .args(DIFF_ARGS)
                .args([base, newest.to_hex()]),
        )?;
        Ok(parse_unified_diff(
            &String::from_utf8_lossy(&out.stdout),
            self.max_diff_bytes,
        ))
    }

    fn range_commits(
        &self,
        repo: &RepoPath,
        start: RangeStart,
        newest: Oid,
    ) -> Result<(Vec<Oid>, Vec<Oid>), GitError> {
        let newest = newest.to_hex();
        let range = match self.range_base(repo, start)? {
            Some(base) => format!("{}...{newest}", base.to_hex()),
            // A root commit: the diff starts from the empty tree.
            None => newest,
        };
        let text = self.read(repo, &["rev-list", "--left-right", &range])?;
        let (mut applied, mut undone) = (Vec::new(), Vec::new());
        for line in text.lines() {
            // `<` marks the base's side, `>` the newest's; none without a
            // base.
            match line.split_at_checked(1) {
                Some(("<", id)) => undone.push(oid(id, "git rev-list")?),
                Some((">", id)) => applied.push(oid(id, "git rev-list")?),
                _ if !line.is_empty() => applied.push(oid(line, "git rev-list")?),
                _ => {}
            }
        }
        Ok((applied, undone))
    }

    fn worktree_diff(
        &self,
        repo: &RepoPath,
        side: DiffSide,
        path: Option<&str>,
    ) -> Result<Vec<FileDiff>, GitError> {
        let mut cmd = Cmd::new(repo.as_path(), CmdKind::Read, &["diff"]).args(DIFF_ARGS);
        if side == DiffSide::Staged {
            cmd = cmd.arg("--cached");
        }
        if let Some(path) = path {
            cmd = cmd.arg("--").arg(path);
        }
        let out = self.runner.run(cmd)?;
        let files = parse_unified_diff(&String::from_utf8_lossy(&out.stdout), self.max_diff_bytes);
        match path {
            // `git diff` ignores untracked files: show them as added.
            Some(path) if files.is_empty() && side == DiffSide::Unstaged => {
                self.untracked_diff(repo, path)
            }
            _ => Ok(files),
        }
    }

    fn staged_numstat(&self, repo: &RepoPath) -> Result<Vec<NumStat>, GitError> {
        let text = self.read(
            repo,
            &[
                "diff",
                "--cached",
                "-z",
                "--numstat",
                "--no-renames",
                "--no-ext-diff",
            ],
        )?;
        parse_numstat(&text)
    }
}

impl GitCli {
    /// Diff of untracked file `path` against nothing (empty if it is not untracked).
    fn untracked_diff(&self, repo: &RepoPath, path: &str) -> Result<Vec<FileDiff>, GitError> {
        let listed = self.runner.run(Cmd::new(
            repo.as_path(),
            CmdKind::Read,
            &[
                "ls-files",
                "-z",
                "--others",
                "--exclude-standard",
                "--",
                path,
            ],
        ))?;
        if listed.stdout.is_empty() {
            return Ok(Vec::new());
        }
        // `--no-index` exits with 1 when the files differ.
        let out = self.runner.run(
            Cmd::new(repo.as_path(), CmdKind::Read, &["diff", "--no-index"])
                .args(DIFF_ARGS)
                .args(["--", "/dev/null", path])
                .ok_codes(&[0, 1]),
        )?;
        Ok(parse_unified_diff(
            &String::from_utf8_lossy(&out.stdout),
            self.max_diff_bytes,
        ))
    }
}

impl StashReader for GitCli {
    fn stashes(&self, repo: &RepoPath) -> Result<Vec<StashEntry>, GitError> {
        let text = self.read(repo, &["stash", "list", "--format=%H%x00%P%x00%ct%x00%gs"])?;
        text.lines()
            .filter(|l| !l.is_empty())
            .enumerate()
            .map(|(i, line)| {
                let mut fields = line.splitn(4, '\0');
                let mut next = || fields.next().unwrap_or_default();
                let (hash, parents, time, message) = (next(), next(), next(), next());
                let base = parents.split(' ').next().unwrap_or_default();
                Ok(StashEntry {
                    index: u32::try_from(i).unwrap_or(u32::MAX),
                    oid: oid(hash, "git stash list")?,
                    base: oid(base, "git stash list")?,
                    time: Timestamp(time.parse().unwrap_or(0)),
                    message: message.to_owned(),
                })
            })
            .collect()
    }
}
