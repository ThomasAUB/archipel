//! (Test file: unwrap/expect/panic are the expected failure mode in tests.)
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

//! Differential tests: the `gix` reader must agree with the `git` CLI on every
//! fixture state (PLAN §5.3).

use std::collections::HashSet;
use std::ops::ControlFlow;
use std::sync::OnceLock;

use archipel_fixtures::project::{GeneratedRepo, RepoState, generate_project};
use archipel_git::{GitCli, GixReader};
use archipel_model::history::WalkOrder;
use archipel_model::ports::{HistoryReader, RefReader, StashReader, StatusReader};
use archipel_model::{CancelToken, ContainingBranch, RepoOp, RepoPath, RepoSummary};

struct Fixture {
    _dir: tempfile::TempDir,
    repos: Vec<GeneratedRepo>,
}

fn fixture() -> &'static Fixture {
    static FIXTURE: OnceLock<Fixture> = OnceLock::new();
    FIXTURE.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        let repos = generate_project(dir.path(), RepoState::CYCLE.len(), 6).unwrap();
        Fixture { _dir: dir, repos }
    })
}

/// `describe` hash abbreviations may differ in length: compare the tag and distance.
fn describe_key(s: &RepoSummary) -> Option<String> {
    s.describe
        .as_ref()
        .map(|d| d.split("-g").next().unwrap_or(d).to_owned())
}

#[test]
fn summaries_agree() {
    let (cli, gix) = (GitCli::default(), GixReader::default());
    for repo in &fixture().repos {
        let path = RepoPath::new(&repo.path);
        let a = cli.summary(&path).unwrap();
        let b = gix.summary(&path).unwrap();
        let ctx = format!("{:?}", repo.state);
        assert_eq!(a.head, b.head, "{ctx}");
        assert_eq!(a.head_oid, b.head_oid, "{ctx}");
        assert_eq!(a.upstream, b.upstream, "{ctx}");
        assert_eq!(a.changes, b.changes, "{ctx}");
        assert_eq!(a.stash_count, b.stash_count, "{ctx}");
        assert_eq!(describe_key(&a), describe_key(&b), "{ctx}");
        assert_eq!(a.in_progress, b.in_progress, "{ctx}");
        assert_eq!(a.containing_branches, b.containing_branches, "{ctx}");
    }
}

#[test]
fn summaries_reflect_states() {
    let cli = GitCli::default();
    for repo in &fixture().repos {
        let s = cli.summary(&RepoPath::new(&repo.path)).unwrap();
        match repo.state {
            RepoState::Clean => assert!(!s.changes.is_dirty() && s.ahead() == 0 && s.behind() == 0),
            RepoState::Dirty => assert_eq!(s.changes.modified, 1),
            RepoState::Staged => assert_eq!(s.changes.staged, 1),
            RepoState::Untracked => assert_eq!(s.changes.untracked, 1),
            RepoState::Ahead => assert_eq!((s.ahead(), s.behind()), (1, 0)),
            RepoState::Behind => assert_eq!((s.ahead(), s.behind()), (0, 1)),
            RepoState::Diverged => assert_eq!((s.ahead(), s.behind()), (1, 1)),
            RepoState::Detached => {
                assert!(s.head.branch().is_none());
                // Checked out at `main~1`: `main` and `origin/main` contain it.
                let labels: Vec<String> = s
                    .containing_branches
                    .iter()
                    .map(ContainingBranch::label)
                    .collect();
                assert_eq!(labels, ["main~1", "origin/main~1"]);
            }
            RepoState::Stashed => assert_eq!(s.stash_count, 1),
            RepoState::MergeConflict => {
                assert_eq!(s.in_progress, Some(RepoOp::Merge));
                assert_eq!(s.changes.conflicted, 1);
            }
        }
        assert!(
            s.describe
                .as_deref()
                .unwrap_or_default()
                .starts_with("v1.0.0"),
            "{:?}",
            s.describe
        );
    }
}

#[test]
fn changes_agree() {
    let (cli, gix) = (GitCli::default(), GixReader::default());
    for repo in &fixture().repos {
        let path = RepoPath::new(&repo.path);
        let mut a = cli.changes(&path).unwrap();
        let mut b = gix.changes(&path).unwrap();
        a.sort_by(|x, y| x.path.cmp(&y.path));
        b.sort_by(|x, y| x.path.cmp(&y.path));
        assert_eq!(a, b, "{:?}", repo.state);
    }
}

#[test]
fn refs_agree() {
    let (cli, gix) = (GitCli::default(), GixReader::default());
    for repo in &fixture().repos {
        let path = RepoPath::new(&repo.path);
        let mut a = cli.branches(&path).unwrap();
        let mut b = gix.branches(&path).unwrap();
        a.sort_by(|x, y| x.name.cmp(&y.name));
        b.sort_by(|x, y| x.name.cmp(&y.name));
        assert_eq!(a, b, "{:?}", repo.state);
        assert_eq!(cli.tags(&path).unwrap(), gix.tags(&path).unwrap());
        assert_eq!(cli.stashes(&path).unwrap(), gix.stashes(&path).unwrap());
        let mut ta = cli.ref_tips(&path).unwrap();
        let mut tb = gix.ref_tips(&path).unwrap();
        ta.sort_by(|x, y| x.name.cmp(&y.name));
        tb.sort_by(|x, y| x.name.cmp(&y.name));
        assert_eq!(ta, tb);
        for rev in ["HEAD", "main", "v1.0.0", "does-not-exist"] {
            assert_eq!(
                cli.resolve(&path, rev).unwrap(),
                gix.resolve(&path, rev).unwrap(),
                "{rev}"
            );
        }
        let names = vec![
            "refs/heads/main".to_owned(),
            "refs/heads/missing".to_owned(),
        ];
        assert_eq!(
            cli.snapshot(&path, &names).unwrap(),
            gix.snapshot(&path, &names).unwrap()
        );
    }
}

fn walk(reader: &dyn HistoryReader, path: &RepoPath) -> Vec<archipel_model::history::TopologyNode> {
    let mut nodes = Vec::new();
    reader
        .walk_topology(
            path,
            WalkOrder::Topological,
            &mut |n| {
                nodes.push(n);
                ControlFlow::Continue(())
            },
            &CancelToken::new(),
        )
        .unwrap();
    nodes
}

#[test]
fn history_agrees_and_is_topological() {
    let (cli, gix) = (GitCli::default(), GixReader::default());
    for repo in &fixture().repos {
        let path = RepoPath::new(&repo.path);
        let a = walk(&cli, &path);
        let b = walk(&gix, &path);
        let set_a: HashSet<_> = a.iter().map(|n| (n.oid, n.parents.clone())).collect();
        let set_b: HashSet<_> = b.iter().map(|n| (n.oid, n.parents.clone())).collect();
        assert_eq!(set_a, set_b, "{:?}", repo.state);
        // Children always come before their parents.
        let mut seen = HashSet::new();
        for node in &b {
            for p in &node.parents {
                assert!(!seen.contains(p), "parent emitted before child");
            }
            seen.insert(node.oid);
        }
        let oids: Vec<_> = b.iter().take(5).map(|n| n.oid).collect();
        assert_eq!(
            cli.commit_meta(&path, &oids).unwrap(),
            gix.commit_meta(&path, &oids).unwrap()
        );
        assert_eq!(
            cli.commit_texts(&path, &oids).unwrap(),
            gix.commit_texts(&path, &oids).unwrap()
        );
        let (first, last) = (b[0].oid, b[b.len() - 1].oid);
        assert_eq!(
            cli.is_ancestor(&path, last, first).unwrap(),
            gix.is_ancestor(&path, last, first).unwrap()
        );
        assert_eq!(
            cli.is_ancestor(&path, first, last).unwrap(),
            gix.is_ancestor(&path, first, last).unwrap()
        );
    }
}

#[test]
fn walk_skips_unlabelled_refs() {
    let repo = archipel_fixtures::TestRepo::new().unwrap();
    repo.write("a.txt", "a").unwrap();
    let base = repo.commit_all("base").unwrap();
    repo.write("a.txt", "rewritten away").unwrap();
    let old = repo.commit_all("old").unwrap();
    // A `filter-branch` backup, a note and a stash on the old commit.
    repo.git(&["update-ref", "refs/original/refs/heads/main", &old])
        .unwrap();
    repo.git(&["notes", "add", "-m", "n", &old]).unwrap();
    repo.write("a.txt", "dirty").unwrap();
    repo.git(&["stash"]).unwrap();
    repo.git(&["reset", "-q", "--hard", &base]).unwrap();
    let path = RepoPath::new(repo.path());
    let base = archipel_model::Oid::from_hex(&base).unwrap();
    for reader in [
        &GitCli::default() as &dyn HistoryReader,
        &GixReader::default(),
    ] {
        let oids: Vec<_> = walk(reader, &path).iter().map(|n| n.oid).collect();
        assert_eq!(oids, vec![base]);
    }
}

#[test]
fn walk_can_stop_early_and_be_cancelled() {
    let path = RepoPath::new(&fixture().repos[0].path);
    for reader in [
        &GitCli::default() as &dyn HistoryReader,
        &GixReader::default(),
    ] {
        let mut count = 0;
        reader
            .walk_topology(
                &path,
                WalkOrder::Topological,
                &mut |_| {
                    count += 1;
                    if count == 2 {
                        ControlFlow::Break(())
                    } else {
                        ControlFlow::Continue(())
                    }
                },
                &CancelToken::new(),
            )
            .unwrap();
        assert_eq!(count, 2);
        let cancel = CancelToken::new();
        cancel.cancel();
        let r = reader.walk_topology(
            &path,
            WalkOrder::Topological,
            &mut |_| ControlFlow::Continue(()),
            &cancel,
        );
        assert!(matches!(r, Err(archipel_model::GitError::Cancelled)));
    }
}

#[test]
fn missing_repo_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let path = RepoPath::new(dir.path());
    assert!(matches!(
        GitCli::default().summary(&path),
        Err(archipel_model::GitError::NotARepository { .. })
    ));
    assert!(matches!(
        GixReader::default().summary(&path),
        Err(archipel_model::GitError::NotARepository { .. })
    ));
}

#[test]
fn cached_gix_handles_see_new_commits_refs_and_config() {
    let repo = archipel_fixtures::TestRepo::new().unwrap();
    repo.write("a.txt", "a").unwrap();
    repo.commit_all("one").unwrap();
    let path = RepoPath::new(repo.path());
    let gix = GixReader::default();
    let first = gix.summary(&path).unwrap();
    assert!(first.upstream.is_none());
    // New commit and new branch, written by the CLI behind the cached handle.
    repo.write("b.txt", "b").unwrap();
    let new = archipel_model::Oid::from_hex(&repo.commit_all("two").unwrap()).unwrap();
    repo.git(&["branch", "side"]).unwrap();
    assert_eq!(gix.summary(&path).unwrap().head_oid, Some(new));
    assert_eq!(gix.commit_meta(&path, &[new]).unwrap()[0].summary, "two");
    assert!(
        gix.branches(&path)
            .unwrap()
            .iter()
            .any(|b| b.name == "side")
    );
    // Repacking moves objects into a new pack.
    repo.git(&["gc", "-q"]).unwrap();
    assert_eq!(gix.commit_meta(&path, &[new]).unwrap()[0].summary, "two");
    // Config edit (new upstream) is picked up.
    repo.git(&["update-ref", "refs/remotes/origin/main", "HEAD"])
        .unwrap();
    repo.git(&["config", "remote.origin.url", "https://example.com/r.git"])
        .unwrap();
    repo.git(&[
        "config",
        "remote.origin.fetch",
        "+refs/heads/*:refs/remotes/origin/*",
    ])
    .unwrap();
    repo.git(&["branch", "--set-upstream-to=origin/main"])
        .unwrap();
    assert_eq!(
        gix.summary(&path).unwrap().upstream.unwrap().name,
        "origin/main"
    );
}

#[test]
fn commit_texts_hold_the_full_message() {
    let repo = archipel_fixtures::TestRepo::new().unwrap();
    repo.write("a.txt", "a").unwrap();
    let one = repo.commit_all("one").unwrap();
    repo.write("b.txt", "b").unwrap();
    let two = repo
        .commit_all("Fix the parser\n\nCloses #42.\n\nCo-authored-by: Dev <dev@example.com>\n")
        .unwrap();
    let path = RepoPath::new(repo.path());
    let oids = [
        archipel_model::Oid::from_hex(&two).unwrap(),
        archipel_model::Oid::from_hex(&one).unwrap(),
    ];
    let (cli, gix) = (GitCli::default(), GixReader::default());
    let texts = gix.commit_texts(&path, &oids).unwrap();
    assert_eq!(cli.commit_texts(&path, &oids).unwrap(), texts);
    assert_eq!(texts[0].meta.oid, oids[0]);
    assert_eq!(texts[0].meta.summary, "Fix the parser");
    assert_eq!(
        texts[0].message,
        "Fix the parser\n\nCloses #42.\n\nCo-authored-by: Dev <dev@example.com>"
    );
    assert_eq!(texts[1].message, "one");
    assert_eq!(
        texts[0].meta,
        gix.commit_meta(&path, &oids[..1]).unwrap()[0]
    );
}

/// Runs `git` in `dir` with both dates set to `seconds` (issue #71).
fn git_at(dir: &std::path::Path, seconds: i64, args: &[&str]) {
    let date = format!("@{seconds} +0000");
    let status = archipel_fixtures::base_command(dir)
        .env("GIT_AUTHOR_DATE", &date)
        .env("GIT_COMMITTER_DATE", &date)
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

#[test]
fn tags_carry_when_they_were_made() {
    let repo = archipel_fixtures::TestRepo::new().unwrap();
    let dir = repo.path();
    repo.write("a.txt", "a").unwrap();
    git_at(dir, 1_000, &["add", "-A"]);
    git_at(dir, 1_000, &["commit", "-q", "-m", "one"]);
    repo.write("a.txt", "b").unwrap();
    git_at(dir, 2_000, &["add", "-A"]);
    git_at(dir, 2_000, &["commit", "-q", "-m", "two"]);
    // Lightweight on the newest commit; annotated, later, on the oldest.
    git_at(dir, 2_500, &["tag", "v9"]);
    git_at(dir, 3_000, &["tag", "-a", "-m", "ten", "v10", "HEAD~1"]);
    let path = RepoPath::new(dir);
    for tags in [
        GitCli::default().tags(&path).unwrap(),
        GixReader::default().tags(&path).unwrap(),
    ] {
        let time = |name: &str| tags.iter().find(|t| t.name == name).unwrap().time.0;
        assert_eq!(time("v9"), 2_000, "{tags:?}");
        assert_eq!(time("v10"), 3_000, "{tags:?}");
    }
}

#[test]
fn range_commits_are_what_the_range_diff_holds() {
    use archipel_model::ports::{DiffReader, RangeStart};

    let repo = archipel_fixtures::TestRepo::new().unwrap();
    let dir = repo.path();
    let path = RepoPath::new(dir);
    let cli = GitCli::default();
    let mut at = 1_000;
    let mut commit = |text: &str| {
        repo.write(&format!("{text}.txt"), text).unwrap();
        git_at(dir, at, &["add", "-A"]);
        git_at(dir, at, &["commit", "-q", "-m", text]);
        at += 1_000;
        cli.resolve(&path, "HEAD").unwrap().unwrap()
    };
    let zero = commit("zero");
    let one = commit("one");
    let two = commit("two");
    let three = commit("three");
    git_at(dir, 9_000, &["checkout", "-q", "-b", "side", "HEAD~2"]);
    let s1 = commit("s1");
    let s2 = commit("s2");
    let sorted = |mut v: Vec<archipel_model::Oid>| {
        v.sort_unstable();
        v
    };
    let from = |start, newest| {
        let (applied, undone) = cli.range_commits(&path, start, newest).unwrap();
        (sorted(applied), sorted(undone))
    };
    let range = |oldest, newest| from(RangeStart::ParentOf(oldest), newest);

    // One line: the commits from the oldest to the newest.
    assert_eq!(range(one, two), (sorted(vec![one, two]), vec![]));
    // From a root commit: everything up to the newest.
    assert_eq!(range(zero, one), (sorted(vec![zero, one]), vec![]));
    // Two lines: from `three`'s parent (`two`) to `s2` applies the side
    // branch and takes `two` back; `three` itself is in neither tree.
    assert_eq!(range(three, s2), (sorted(vec![s1, s2]), vec![two]));
    // From `two`'s parent, on the side branch's line: nothing taken back.
    assert_eq!(range(two, s2), (sorted(vec![s1, s2]), vec![]));
    // Between two commits: not the oldest one.
    assert_eq!(from(RangeStart::At(one), two), (vec![two], vec![]));
    assert_eq!(
        from(RangeStart::At(two), s2),
        (sorted(vec![s1, s2]), vec![two])
    );
}

#[test]
fn reflog_tips_are_the_lost_lines_of_history() {
    let repo = archipel_fixtures::TestRepo::new().unwrap();
    let dir = repo.path();
    let commit = |at: i64, text: &str, extra: &[&str]| {
        repo.write("a.txt", text).unwrap();
        git_at(dir, at, &["add", "-A"]);
        let mut args = vec!["commit", "-q", "-m", text];
        args.extend_from_slice(extra);
        git_at(dir, at, &args);
    };
    commit(1_000, "one", &[]);
    commit(2_000, "two", &[]);
    commit(3_000, "three", &[]);
    let three = GixReader::default()
        .resolve(&RepoPath::new(dir), "HEAD")
        .unwrap()
        .unwrap();
    // Reset away `two` and `three`, then amend `four` away.
    git_at(dir, 4_000, &["reset", "-q", "--hard", "HEAD~2"]);
    commit(5_000, "four", &[]);
    let path = RepoPath::new(dir);
    let gix = GixReader::default();
    let four = gix.resolve(&path, "HEAD").unwrap().unwrap();
    commit(6_000, "four again", &["--amend"]);

    let tips = gix.ref_tips(&path).unwrap();
    let lost: Vec<(String, archipel_model::Oid)> = gix
        .reflog_tips(&path, &tips)
        .unwrap()
        .into_iter()
        .inspect(|t| assert_eq!(t.kind, archipel_model::refs::RefKind::Reflog))
        .map(|t| (t.name, t.target))
        .collect();
    // `two` is under `three`; `one` is still on `main`.
    assert_eq!(
        lost,
        [
            ("HEAD@{1}".to_owned(), four),
            ("HEAD@{3}".to_owned(), three)
        ]
    );
}

#[test]
fn a_walk_from_given_commits_agrees_and_stays_in_their_history() {
    let repo = archipel_fixtures::TestRepo::new().unwrap();
    let path = RepoPath::new(repo.path());
    repo.write("a.txt", "one").unwrap();
    repo.commit_all("one").unwrap();
    repo.git(&["checkout", "-q", "-b", "side"]).unwrap();
    repo.write("s.txt", "side").unwrap();
    let side = archipel_model::Oid::from_hex(&repo.commit_all("side").unwrap()).unwrap();
    repo.git(&["checkout", "-q", "-"]).unwrap();
    repo.write("a.txt", "two").unwrap();
    let two = archipel_model::Oid::from_hex(&repo.commit_all("two").unwrap()).unwrap();
    let from = |reader: &dyn HistoryReader| {
        let mut oids = Vec::new();
        reader
            .walk_topology_from(
                &path,
                WalkOrder::Topological,
                &[side],
                &mut |n| {
                    oids.push(n.oid);
                    ControlFlow::Continue(())
                },
                &CancelToken::new(),
            )
            .unwrap();
        oids
    };
    let (a, b) = (from(&GitCli::default()), from(&GixReader::default()));
    assert_eq!(a, b);
    assert_eq!(a.first(), Some(&side));
    assert!(!a.contains(&two));
}
