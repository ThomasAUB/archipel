//! (Test file: unwrap/expect/panic are the expected failure mode in tests.)
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

//! Integration tests of every write operation of the CLI adapter, on real
//! temporary repositories.

use std::ops::ControlFlow;

use archipel_fixtures::{TestRepo, git};
use archipel_git::{CliConfig, GitCli};
use archipel_model::changes::ChangeKind;
use archipel_model::hooks::{HookProgress, HookRun, HookState, HookStep};
use archipel_model::ports::{
    BranchWriter, ChurnReader, CommitWriter, DiffReader, DiffSide, HistoryRewriter, IndexWriter,
    RefReader, RefWriter, RemoteOps, RemoteReader, RemoteUrlScope, RemoteWriter, RepoCreator,
    StashReader, StashWriter, StatusReader, TagWriter, TreeReader, WorktreeSnapshots,
};
use archipel_model::requests::{
    CheckoutTarget, CommitMode, CommitRequest, DeleteMode, FetchRequest, ForceMode, MergeMode,
    PatchDirection, PullMode, PushRequest, RebaseAction, RebaseStep, ResetMode, SequenceAction,
    StashApplyMode, StashRequest, TagRequest, UntrackedMode,
};
use archipel_model::{
    CancelToken, GitError, HeadState, NoProgress, Oid, Progress, ProgressSink, RepoOp, RepoPath,
};

fn setup() -> (TestRepo, RepoPath, GitCli) {
    let repo = TestRepo::new().unwrap();
    repo.write("a.txt", "one\ntwo\nthree\n").unwrap();
    repo.commit_all("initial").unwrap();
    let path = RepoPath::new(repo.path());
    (repo, path, GitCli::default())
}

fn commit(cli: &GitCli, path: &RepoPath, message: &str) -> Result<Oid, GitError> {
    cli.commit(
        path,
        &CommitRequest {
            message: message.into(),
            mode: CommitMode::New,
        },
    )
}

#[test]
fn commit_and_amend() {
    let (repo, path, cli) = setup();
    repo.write("b.txt", "b\n").unwrap();
    cli.stage(&path, &["b.txt".into()]).unwrap();
    let oid = commit(&cli, &path, "add b\n\nbody line").unwrap();
    assert_eq!(cli.resolve(&path, "HEAD").unwrap(), Some(oid));
    assert_eq!(
        repo.git(&["log", "-1", "--format=%B"]).unwrap(),
        "add b\n\nbody line"
    );
    let amended = cli
        .commit(
            &path,
            &CommitRequest {
                message: "add b (amended)".into(),
                mode: CommitMode::Amend,
            },
        )
        .unwrap();
    assert_ne!(amended, oid);
    assert_eq!(repo.git(&["rev-list", "--count", "HEAD"]).unwrap(), "2");
}

#[test]
fn failing_hook_reports_its_output() {
    let (repo, path, cli) = setup();
    let hook = repo.path().join(".git/hooks/pre-commit");
    std::fs::write(
        &hook,
        "#!/bin/sh\necho 'lint failed: missing semicolon' >&2\nexit 1\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    repo.write("b.txt", "b\n").unwrap();
    cli.stage(&path, &["b.txt".into()]).unwrap();
    match commit(&cli, &path, "blocked") {
        Err(GitError::CommandFailed {
            stderr, command, ..
        }) => {
            assert!(stderr.contains("lint failed"), "{stderr}");
            assert!(command.starts_with("git commit"));
        }
        other => panic!("expected hook failure, got {other:?}"),
    }
}

#[test]
fn stage_unstage_discard() {
    let (repo, path, cli) = setup();
    repo.write("a.txt", "changed\n").unwrap();
    repo.write("new.txt", "new\n").unwrap();
    cli.stage(&path, &["a.txt".into()]).unwrap();
    let s = cli.summary(&path).unwrap();
    assert_eq!((s.changes.staged, s.changes.untracked), (1, 1));
    cli.unstage(&path, &["a.txt".into()]).unwrap();
    assert_eq!(cli.summary(&path).unwrap().changes.modified, 1);
    cli.discard(&path, &["a.txt".into(), "new.txt".into()])
        .unwrap();
    assert!(!cli.summary(&path).unwrap().changes.is_dirty());
    assert_eq!(
        std::fs::read_to_string(repo.path().join("a.txt")).unwrap(),
        "one\ntwo\nthree\n"
    );
    assert!(!repo.path().join("new.txt").exists());
}

#[test]
fn unstage_on_unborn_head() {
    let repo = TestRepo::new().unwrap();
    let path = RepoPath::new(repo.path());
    let cli = GitCli::default();
    repo.write("x.txt", "x\n").unwrap();
    cli.stage(&path, &["x.txt".into()]).unwrap();
    cli.unstage(&path, &["x.txt".into()]).unwrap();
    assert_eq!(cli.summary(&path).unwrap().changes.untracked, 1);
}

#[test]
fn partial_staging_with_patches() {
    let (repo, path, cli) = setup();
    repo.write("a.txt", "ONE\ntwo\nTHREE\n").unwrap();
    // Stage only the first change: a patch with a single hunk.
    let first_hunk =
        "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1,2 +1,2 @@\n-one\n+ONE\n two\n";
    cli.apply_patch(&path, first_hunk, PatchDirection::Forward)
        .unwrap();
    let staged = cli.worktree_diff(&path, DiffSide::Staged, None).unwrap();
    assert_eq!(staged[0].line_stats(), (1, 1));
    let unstaged = cli
        .worktree_diff(&path, DiffSide::Unstaged, Some("a.txt"))
        .unwrap();
    assert_eq!(unstaged[0].line_stats(), (1, 1));
    assert!(
        unstaged[0].hunks[0]
            .lines
            .iter()
            .any(|l| l.content == "THREE")
    );
    cli.apply_patch(&path, first_hunk, PatchDirection::Reverse)
        .unwrap();
    assert!(
        cli.worktree_diff(&path, DiffSide::Staged, None)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn untracked_file_diff() {
    let (repo, path, cli) = setup();
    repo.write("new.txt", "hello\nworld\n").unwrap();
    let diff = cli
        .worktree_diff(&path, DiffSide::Unstaged, Some("new.txt"))
        .unwrap();
    assert_eq!(diff.len(), 1);
    assert_eq!(diff[0].kind, ChangeKind::Added);
    assert_eq!(diff[0].display_path(), "new.txt");
    assert_eq!(diff[0].line_stats(), (2, 0));
}

#[test]
fn branches_and_checkout() {
    let (repo, path, cli) = setup();
    cli.create_branch(&path, "feature", None).unwrap();
    cli.checkout(&path, &CheckoutTarget::Branch("feature".into()))
        .unwrap();
    assert_eq!(cli.summary(&path).unwrap().head.branch(), Some("feature"));
    cli.rename_branch(&path, "feature", "feat").unwrap();
    assert_eq!(cli.summary(&path).unwrap().head.branch(), Some("feat"));
    cli.checkout(&path, &CheckoutTarget::Branch("main".into()))
        .unwrap();
    repo.write("f.txt", "f\n").unwrap();
    repo.git(&["checkout", "-q", "feat"]).unwrap();
    repo.commit_all("on feat").unwrap();
    repo.git(&["checkout", "-q", "main"]).unwrap();
    let err = cli
        .delete_branch(&path, "feat", DeleteMode::Safe)
        .unwrap_err();
    assert!(matches!(err, GitError::CommandFailed { .. }));
    cli.delete_branch(&path, "feat", DeleteMode::Force).unwrap();
    assert!(
        cli.branches(&path)
            .unwrap()
            .iter()
            .all(|b| b.name != "feat")
    );
    let head = cli.resolve(&path, "HEAD").unwrap().unwrap();
    cli.checkout(&path, &CheckoutTarget::Detached(head))
        .unwrap();
    assert!(cli.summary(&path).unwrap().head.branch().is_none());
}

#[test]
fn branch_on_a_repo_with_no_commit_moves_head() {
    let repo = TestRepo::new().unwrap();
    let path = RepoPath::new(repo.path());
    let cli = GitCli::default();
    repo.write("a.txt", "a\n").unwrap();
    cli.stage(&path, &["a.txt".into()]).unwrap();
    // What the UI runs: create on HEAD, then check out.
    cli.create_branch(&path, "dev", None).unwrap();
    cli.checkout(&path, &CheckoutTarget::Branch("dev".into()))
        .unwrap();
    let head = cli.summary(&path).unwrap().head;
    assert_eq!(head, HeadState::Unborn("dev".into()));
    // Back to the first unborn name (undo of the checkout).
    cli.checkout(&path, &CheckoutTarget::Branch("main".into()))
        .unwrap();
    assert_eq!(
        cli.summary(&path).unwrap().head,
        HeadState::Unborn("main".into())
    );
    // The staged file is kept, and the first commit lands on HEAD's branch.
    let oid = commit(&cli, &path, "initial").unwrap();
    assert_eq!(cli.resolve(&path, "refs/heads/main").unwrap(), Some(oid));
    assert!(cli.create_branch(&path, "bad..name", None).is_err());
}

#[test]
fn branch_on_an_orphan_branch_moves_head() {
    let (repo, path, cli) = setup();
    repo.git(&["switch", "-q", "--orphan", "fresh"]).unwrap();
    cli.create_branch(&path, "other", None).unwrap();
    cli.checkout(&path, &CheckoutTarget::Branch("other".into()))
        .unwrap();
    assert_eq!(
        cli.summary(&path).unwrap().head,
        HeadState::Unborn("other".into())
    );
    // An existing branch is switched to, not shadowed.
    cli.checkout(&path, &CheckoutTarget::Branch("main".into()))
        .unwrap();
    assert_eq!(
        cli.summary(&path).unwrap().head,
        HeadState::Branch("main".into())
    );
    // With a commit on HEAD, an unknown branch is still an error.
    assert!(
        cli.checkout(&path, &CheckoutTarget::Branch("nope".into()))
            .is_err()
    );
}

#[test]
fn tags_refs_and_reset() {
    let (repo, path, cli) = setup();
    let first = cli.resolve(&path, "HEAD").unwrap().unwrap();
    cli.create_tag(
        &path,
        &TagRequest {
            name: "v1".into(),
            target: None,
            message: Some("release".into()),
        },
    )
    .unwrap();
    cli.create_tag(
        &path,
        &TagRequest {
            name: "light".into(),
            target: None,
            message: None,
        },
    )
    .unwrap();
    let tags = cli.tags(&path).unwrap();
    assert!(
        tags.iter()
            .any(|t| t.name == "v1" && t.annotated && t.target == first)
    );
    assert!(tags.iter().any(|t| t.name == "light" && !t.annotated));
    cli.delete_tag(&path, "light").unwrap();
    assert_eq!(cli.tags(&path).unwrap().len(), 1);

    repo.write("b.txt", "b\n").unwrap();
    let second = Oid::from_hex(&repo.commit_all("second").unwrap()).unwrap();
    cli.reset(&path, &first.to_hex(), ResetMode::Keep).unwrap();
    assert_eq!(cli.resolve(&path, "HEAD").unwrap(), Some(first));
    cli.update_ref(&path, "refs/heads/main", Some(second), Some(first))
        .unwrap();
    assert_eq!(cli.resolve(&path, "main").unwrap(), Some(second));
    // Wrong expected old value is refused.
    assert!(
        cli.update_ref(&path, "refs/heads/main", Some(first), Some(first))
            .is_err()
    );
    cli.update_ref(&path, "refs/heads/tmp", Some(first), None)
        .unwrap();
    cli.update_ref(&path, "refs/heads/tmp", None, None).unwrap();
    assert_eq!(cli.resolve(&path, "tmp").unwrap(), None);
    cli.set_symbolic_head(&path, "refs/heads/main").unwrap();
    let snap = cli.snapshot(&path, &["refs/heads/main".into()]).unwrap();
    assert_eq!(snap.target("refs/heads/main"), Some(second));
}

#[test]
fn stash_lifecycle() {
    let (repo, path, cli) = setup();
    assert!(
        !cli.stash_push(&path, &StashRequest::default()).unwrap(),
        "nothing to stash"
    );
    repo.write("a.txt", "wip\n").unwrap();
    repo.write("u.txt", "untracked\n").unwrap();
    assert!(
        cli.stash_push(
            &path,
            &StashRequest {
                message: Some("wip".into()),
                untracked: UntrackedMode::Include
            }
        )
        .unwrap()
    );
    let stashes = cli.stashes(&path).unwrap();
    assert_eq!(stashes.len(), 1);
    assert!(stashes[0].message.contains("wip"));
    assert_eq!(Some(stashes[0].base), cli.summary(&path).unwrap().head_oid);
    assert!(!cli.summary(&path).unwrap().changes.is_dirty());
    cli.stash_apply(&path, 0, StashApplyMode::Keep).unwrap();
    assert_eq!(cli.stashes(&path).unwrap().len(), 1);
    cli.discard(&path, &["a.txt".into(), "u.txt".into()])
        .unwrap();
    let dropped = cli.stashes(&path).unwrap()[0].clone();
    cli.drop_stash(&path, 0).unwrap();
    assert!(cli.stashes(&path).unwrap().is_empty());
    cli.stash_store(&path, dropped.oid, "restored").unwrap();
    assert_eq!(cli.stashes(&path).unwrap()[0].oid, dropped.oid);
    cli.stash_apply(&path, 0, StashApplyMode::Pop).unwrap();
    assert!(cli.stashes(&path).unwrap().is_empty());
    // Snapshot does not touch the stash list.
    let snap = cli.snapshot_worktree(&path).unwrap();
    assert!(snap.is_some());
    assert!(cli.stashes(&path).unwrap().is_empty());
}

#[test]
fn set_remote_url_changes_or_adds_the_remote() {
    let (repo, path, cli) = setup();
    let remote = |name: &str| {
        cli.remotes(&path)
            .unwrap()
            .into_iter()
            .find(|r| r.name == name)
            .map(|r| (r.url, r.push_url))
    };
    let both = RemoteUrlScope::Both;
    // No remote yet: it is added.
    cli.set_remote_url(&path, "origin", "https://example.com/a.git", both)
        .unwrap();
    assert_eq!(
        remote("origin"),
        Some(("https://example.com/a.git".into(), None))
    );
    // An existing one is changed, the others left alone.
    repo.git(&["remote", "add", "fork", "https://example.com/f.git"])
        .unwrap();
    cli.set_remote_url(&path, "origin", "git@example.com:b.git", both)
        .unwrap();
    assert_eq!(
        remote("origin"),
        Some(("git@example.com:b.git".into(), None))
    );
    assert_eq!(
        remote("fork"),
        Some(("https://example.com/f.git".into(), None))
    );
    assert_eq!(cli.remotes(&path).unwrap().len(), 2);
}

#[test]
fn set_remote_url_changes_the_fetch_and_push_urls_independently() {
    let (repo, path, cli) = setup();
    let remote = || {
        cli.remotes(&path)
            .unwrap()
            .into_iter()
            .find(|r| r.name == "origin")
            .map(|r| (r.url, r.push_url))
            .unwrap()
    };
    let pair = |fetch: &str, push: Option<&str>| (fetch.to_owned(), push.map(str::to_owned));
    repo.git(&["remote", "add", "origin", "https://example.com/a.git"])
        .unwrap();
    // Fetch only: pushes keep going to the old URL.
    cli.set_remote_url(
        &path,
        "origin",
        "https://example.com/b.git",
        RemoteUrlScope::Fetch,
    )
    .unwrap();
    assert_eq!(
        remote(),
        pair(
            "https://example.com/b.git",
            Some("https://example.com/a.git")
        )
    );
    // Push only: fetches keep their URL.
    cli.set_remote_url(
        &path,
        "origin",
        "https://example.com/p.git",
        RemoteUrlScope::Push,
    )
    .unwrap();
    assert_eq!(
        remote(),
        pair(
            "https://example.com/b.git",
            Some("https://example.com/p.git")
        )
    );
    // Git pushes there.
    let push = repo
        .git(&["remote", "get-url", "--push", "origin"])
        .unwrap();
    assert_eq!(push.trim(), "https://example.com/p.git");
    // A push URL equal to the fetch URL is dropped.
    cli.set_remote_url(
        &path,
        "origin",
        "https://example.com/b.git",
        RemoteUrlScope::Push,
    )
    .unwrap();
    assert_eq!(remote(), pair("https://example.com/b.git", None));
    // Both: one URL, any separate push URL dropped.
    repo.git(&[
        "remote",
        "set-url",
        "--push",
        "origin",
        "https://example.com/p.git",
    ])
    .unwrap();
    cli.set_remote_url(
        &path,
        "origin",
        "https://example.com/c.git",
        RemoteUrlScope::Both,
    )
    .unwrap();
    assert_eq!(remote(), pair("https://example.com/c.git", None));
    let push = repo
        .git(&["remote", "get-url", "--push", "origin"])
        .unwrap();
    assert_eq!(push.trim(), "https://example.com/c.git");
}

#[test]
fn remote_operations_with_progress() {
    let (repo, path, cli) = setup();
    let remote_dir = tempfile::tempdir().unwrap();
    let remote = remote_dir.path().join("remote.git");
    git(
        remote_dir.path(),
        &[
            "init",
            "-q",
            "--bare",
            "-b",
            "main",
            remote.to_str().unwrap(),
        ],
    )
    .unwrap();
    repo.git(&["remote", "add", "origin", remote.to_str().unwrap()])
        .unwrap();
    assert_eq!(cli.remotes(&path).unwrap()[0].name, "origin");

    let none = CancelToken::new();
    cli.push(
        &path,
        &PushRequest {
            refspec: Some("main".into()),
            set_upstream: true,
            ..Default::default()
        },
        &NoProgress,
        &none,
    )
    .unwrap();
    assert_eq!(
        cli.summary(&path).unwrap().upstream.unwrap().name,
        "origin/main"
    );

    // A teammate clone pushes a commit.
    let other_dir = tempfile::tempdir().unwrap();
    let other = other_dir.path().join("other");
    let events = std::sync::Mutex::new(Vec::<Progress>::new());
    let sink = |p: Progress| events.lock().unwrap().push(p);
    let cloned = cli
        .clone_repo(remote.to_str().unwrap(), &other, &sink, &none)
        .unwrap();
    archipel_fixtures::configure(cloned.as_path()).unwrap();
    std::fs::write(other.join("t.txt"), "teammate\n").unwrap();
    git(&other, &["add", "-A"]).unwrap();
    git(&other, &["commit", "-q", "-m", "teammate"]).unwrap();
    git(&other, &["push", "-q"]).unwrap();

    // A background fetch tells whether it brought anything.
    assert!(cli.fetch_background(&path, &none).unwrap());
    assert!(!cli.fetch_background(&path, &none).unwrap());

    // A branch the teammate deletes on the remote leaves the
    // remote-tracking branches at the next background fetch.
    git(&other, &["push", "-q", "origin", "HEAD:refs/heads/gone"]).unwrap();
    assert!(cli.fetch_background(&path, &none).unwrap());
    assert!(cli.resolve(&path, "origin/gone").unwrap().is_some());
    git(&other, &["push", "-q", "origin", "--delete", "gone"]).unwrap();
    assert!(cli.fetch_background(&path, &none).unwrap());
    assert!(cli.resolve(&path, "origin/gone").unwrap().is_none());

    cli.fetch(
        &path,
        &FetchRequest {
            remote: Some("origin".into()),
            prune: true,
        },
        &NoProgress,
        &none,
    )
    .unwrap();
    let s = cli.summary(&path).unwrap();
    assert_eq!(s.behind(), 1);
    assert!(s.last_fetch.is_some());
    cli.pull(&path, PullMode::FastForwardOnly, &NoProgress, &none)
        .unwrap();
    assert_eq!(cli.summary(&path).unwrap().behind(), 0);

    // Rewrite local history, then force-with-lease: refused with a stale
    // expectation, accepted with the actual remote value.
    let remote_tip = cli.resolve(&path, "origin/main").unwrap();
    let stale = cli.resolve(&path, "HEAD~1").unwrap();
    repo.git(&["reset", "-q", "--hard", "HEAD~1"]).unwrap();
    repo.write("rewrite.txt", "x\n").unwrap();
    repo.commit_all("rewritten").unwrap();
    let push = |expected| PushRequest {
        refspec: Some("main".into()),
        force: ForceMode::WithLease(expected),
        ..Default::default()
    };
    assert!(cli.push(&path, &push(stale), &NoProgress, &none).is_err());
    cli.push(&path, &push(remote_tip), &NoProgress, &none)
        .unwrap();

    // A cancelled fetch reports cancellation.
    let cancelled = CancelToken::new();
    cancelled.cancel();
    assert!(matches!(
        cli.fetch(&path, &FetchRequest::default(), &NoProgress, &cancelled),
        Err(GitError::Cancelled)
    ));
}

#[test]
fn merge_rebase_cherry_pick_revert() {
    let (repo, path, cli) = setup();
    repo.git(&["checkout", "-q", "-b", "topic"]).unwrap();
    repo.write("t.txt", "t\n").unwrap();
    let topic = Oid::from_hex(&repo.commit_all("topic").unwrap()).unwrap();
    repo.git(&["checkout", "-q", "main"]).unwrap();
    cli.merge(&path, "topic", MergeMode::FastForwardOnly)
        .unwrap();
    assert_eq!(cli.resolve(&path, "HEAD").unwrap(), Some(topic));

    cli.revert(&path, topic).unwrap();
    assert!(!repo.path().join("t.txt").exists());
    cli.cherry_pick(&path, &[topic]).unwrap();
    assert!(repo.path().join("t.txt").exists());

    // Conflict, then abort.
    repo.git(&["checkout", "-q", "-b", "side", "HEAD~2"])
        .unwrap();
    repo.write("a.txt", "side\n").unwrap();
    repo.commit_all("side").unwrap();
    repo.git(&["checkout", "-q", "main"]).unwrap();
    repo.write("a.txt", "main\n").unwrap();
    repo.commit_all("main change").unwrap();
    assert!(cli.merge(&path, "side", MergeMode::NoFastForward).is_err());
    assert_eq!(cli.summary(&path).unwrap().in_progress, Some(RepoOp::Merge));
    assert!(cli.sequence(&path, SequenceAction::Skip).is_err());
    cli.sequence(&path, SequenceAction::Abort).unwrap();
    assert_eq!(cli.summary(&path).unwrap().in_progress, None);

    assert!(cli.rebase(&path, "side").is_err());
    assert_eq!(
        cli.summary(&path).unwrap().in_progress,
        Some(RepoOp::Rebase)
    );
    cli.sequence(&path, SequenceAction::Abort).unwrap();
    assert_eq!(cli.summary(&path).unwrap().in_progress, None);
}

#[test]
fn squash_rewrites_the_branch_and_keeps_the_worktree() {
    let (repo, path, cli) = setup();
    let base = cli.resolve(&path, "HEAD").unwrap().unwrap();
    let mut ids = Vec::new();
    for (file, message) in [
        ("b.txt", "add b"),
        ("c.txt", "add c\n\nwith a body"),
        ("d.txt", "add d"),
    ] {
        repo.write(file, "x\n").unwrap();
        ids.push(Oid::from_hex(&repo.commit_all(message).unwrap()).unwrap());
    }
    // A merge after the range is recreated as a merge.
    repo.git(&["checkout", "-q", "-b", "side", &ids[0].to_hex()])
        .unwrap();
    repo.write("s.txt", "s\n").unwrap();
    let side = Oid::from_hex(&repo.commit_all("side").unwrap()).unwrap();
    repo.git(&["checkout", "-q", "main"]).unwrap();
    repo.git(&["merge", "-q", "--no-ff", "-m", "merge side", "side"])
        .unwrap();
    let tree_before = repo.git(&["rev-parse", "HEAD^{tree}"]).unwrap();
    // Uncommitted changes stay as they are.
    repo.write("a.txt", "dirty\n").unwrap();
    repo.write("e.txt", "staged\n").unwrap();
    repo.git(&["add", "e.txt"]).unwrap();

    let preview = cli.squash_preview(&path, ids[0], ids[2]).unwrap();
    assert_eq!(preview.commits, ids);
    assert_eq!(preview.message, "add b\n\nadd c\n\nwith a body\n\nadd d");
    cli.squash(&path, ids[0], ids[1], "add b and c\n").unwrap();

    assert_eq!(
        repo.git(&["rev-parse", "HEAD^{tree}"]).unwrap(),
        tree_before
    );
    let range = format!("{}..HEAD", base.to_hex());
    assert_eq!(
        repo.git(&["log", "--first-parent", "--format=%s", &range])
            .unwrap(),
        "merge side\nadd d\nadd b and c"
    );
    assert_eq!(
        repo.git(&["rev-parse", "HEAD^2"]).unwrap(),
        side.to_hex(),
        "the merge keeps its second parent"
    );
    assert_eq!(repo.git(&["rev-parse", "HEAD~2^"]).unwrap(), base.to_hex());
    assert_eq!(
        repo.git(&["symbolic-ref", "HEAD"]).unwrap(),
        "refs/heads/main",
        "still on the branch"
    );
    let status = repo.git(&["status", "--porcelain"]).unwrap();
    assert!(
        status.contains(" M a.txt") && status.contains("A  e.txt"),
        "{status}"
    );

    // Up to HEAD, through the merge: refused.
    let head = cli.resolve(&path, "HEAD").unwrap().unwrap();
    let squashed = cli.resolve(&path, "HEAD~2").unwrap().unwrap();
    assert!(matches!(
        cli.squash(&path, squashed, head, "all"),
        Err(GitError::InvalidRequest(_))
    ));
    // A commit off the first-parent history: refused.
    assert!(matches!(
        cli.squash_preview(&path, side, head),
        Err(GitError::InvalidRequest(_))
    ));
}

#[test]
fn squash_from_the_root_up_to_head() {
    let (repo, path, cli) = setup();
    let root = cli.resolve(&path, "HEAD").unwrap().unwrap();
    repo.write("b.txt", "b\n").unwrap();
    let last = Oid::from_hex(&repo.commit_all("add b").unwrap()).unwrap();
    let tip = cli.squash(&path, root, last, "everything").unwrap();
    assert_eq!(cli.resolve(&path, "HEAD").unwrap(), Some(tip));
    assert_eq!(repo.git(&["rev-list", "--count", "HEAD"]).unwrap(), "1");
    assert_eq!(
        repo.git(&["log", "-1", "--format=%B"]).unwrap(),
        "everything"
    );
    assert!(repo.path().join("b.txt").exists());
}

#[test]
fn reword_rewrites_one_message_and_keeps_the_rest() {
    let (repo, path, cli) = setup();
    let base = cli.resolve(&path, "HEAD").unwrap().unwrap();
    let mut ids = Vec::new();
    for (file, message) in [("b.txt", "add b"), ("c.txt", "add c")] {
        repo.write(file, "x\n").unwrap();
        ids.push(Oid::from_hex(&repo.commit_all(message).unwrap()).unwrap());
    }
    let tree_before = repo.git(&["rev-parse", "HEAD^{tree}"]).unwrap();
    repo.write("a.txt", "dirty\n").unwrap();

    let tip = cli
        .reword(&path, ids[0], "  add b, reworded  \n\nbody\n\n")
        .unwrap();

    assert_eq!(cli.resolve(&path, "HEAD").unwrap(), Some(tip));
    assert_eq!(
        repo.git(&["rev-parse", "HEAD^{tree}"]).unwrap(),
        tree_before
    );
    assert_eq!(
        repo.git(&["log", "-1", "--format=%B", "HEAD~1"]).unwrap(),
        "add b, reworded\n\nbody"
    );
    assert_eq!(
        repo.git(&["log", "-1", "--format=%s", "HEAD"]).unwrap(),
        "add c"
    );
    assert_eq!(repo.git(&["rev-parse", "HEAD~2"]).unwrap(), base.to_hex());
    assert_eq!(
        std::fs::read_to_string(repo.path().join("a.txt")).unwrap(),
        "dirty\n"
    );
    // The tip, and an empty message.
    cli.reword(&path, tip, "c").unwrap();
    assert_eq!(repo.git(&["log", "-1", "--format=%B"]).unwrap(), "c");
    assert!(matches!(
        cli.reword(&path, tip, " \n"),
        Err(GitError::InvalidRequest(_))
    ));
}

#[test]
fn range_diff_holds_its_oldest_commit() {
    let (repo, path, cli) = setup();
    let root = Oid::from_hex(&repo.git(&["rev-parse", "HEAD"]).unwrap()).unwrap();
    repo.write("b.txt", "b\n").unwrap();
    let second = Oid::from_hex(&repo.commit_all("add b").unwrap()).unwrap();
    repo.write("c.txt", "c\n").unwrap();
    let third = Oid::from_hex(&repo.commit_all("add c").unwrap()).unwrap();
    let paths = |oldest, newest| -> Vec<String> {
        let mut p: Vec<String> = cli
            .range_diff(
                &path,
                archipel_model::ports::RangeStart::ParentOf(oldest),
                newest,
            )
            .unwrap()
            .into_iter()
            .filter_map(|f| f.new_path)
            .collect();
        p.sort();
        p
    };
    assert_eq!(paths(second, third), ["b.txt", "c.txt"]);
    assert_eq!(paths(third, third), ["c.txt"]);
    // From a root commit: from the empty tree.
    assert_eq!(paths(root, second), ["a.txt", "b.txt"]);
    // Between two commits: without the oldest one's changes.
    let between: Vec<String> = cli
        .range_diff(&path, archipel_model::ports::RangeStart::At(second), third)
        .unwrap()
        .into_iter()
        .filter_map(|f| f.new_path)
        .collect();
    assert_eq!(between, ["c.txt"]);
}

#[test]
fn diffs_and_churn() {
    let (repo, path, cli) = setup();
    repo.write("a.txt", "one\n2\nthree\nfour\n").unwrap();
    repo.git(&["mv", "a.txt", "b.txt"]).unwrap();
    let head = Oid::from_hex(&repo.commit_all("edit and rename").unwrap()).unwrap();
    let diff = cli.commit_diff(&path, head).unwrap();
    assert_eq!(diff.len(), 1);
    assert_eq!(diff[0].kind, ChangeKind::Renamed);
    assert_eq!(diff[0].line_stats(), (2, 1));

    let mut commits = Vec::new();
    cli.walk_churn(
        &path,
        None,
        &mut |c| {
            commits.push(c);
            ControlFlow::Continue(())
        },
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(commits.len(), 2);
    assert_eq!(commits[0].oid, head);
    assert!(commits[0].files.iter().any(|f| f.path == "b.txt"));
    let mut newer = 0;
    cli.walk_churn(
        &path,
        Some(head),
        &mut |_| {
            newer += 1;
            ControlFlow::Continue(())
        },
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(newer, 0);
}

#[test]
fn records_and_storage_for_statistics() {
    let (repo, path, cli) = setup();
    repo.git(&["checkout", "-b", "feature"]).unwrap();
    repo.write("big.bin", &"x".repeat(50_000)).unwrap();
    repo.commit_all("add a big file").unwrap();
    repo.git(&["checkout", "-"]).unwrap();
    repo.git(&[
        "merge",
        "--no-ff",
        "-m",
        "Merge branch 'feature'",
        "feature",
    ])
    .unwrap();
    let mut records = Vec::new();
    cli.walk_records(
        &path,
        "HEAD",
        &mut |r| {
            records.push(r);
            ControlFlow::Continue(())
        },
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(records.len(), 3);
    assert_eq!(records[0].parents.len(), 2);
    assert_eq!(records[0].subject, "Merge branch 'feature'");
    assert!(records[0].files.is_empty());
    assert!(
        records
            .iter()
            .any(|r| r.files.iter().any(|f| f.path == "big.bin"))
    );

    let storage = cli.storage(&path, 2, &CancelToken::new()).unwrap();
    assert!(storage.git_dir_bytes > 0);
    assert!(storage.loose_objects > 0);
    assert_eq!(storage.largest_blobs.len(), 2);
    assert_eq!(storage.largest_blobs[0].path, "big.bin");
    assert_eq!(storage.largest_blobs[0].bytes, 50_000);
    assert!(storage.largest_blobs[0].reachable);
    assert!(!storage.shallow);
    let root = records.iter().find(|r| r.parents.is_empty()).unwrap().oid;
    assert_eq!(cli.count_commits(&path, "HEAD", root).unwrap(), Some(2));
}

#[test]
fn tree_files_for_the_language_breakdown() {
    let (repo, path, cli) = setup();
    repo.write("src/main.rs", "fn main() {\n}\n").unwrap();
    repo.write("gen/schema.rs", "// generated\n").unwrap();
    repo.write("blob.bin", "a\0b\nc").unwrap();
    repo.write(".gitattributes", "gen/** linguist-generated\n")
        .unwrap();
    repo.commit_all("sources").unwrap();
    // Not committed: not counted.
    repo.write("src/lib.rs", "x\n").unwrap();
    let mut files = cli.tree_files(&path, "HEAD", &CancelToken::new()).unwrap();
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(
        paths,
        [".gitattributes", "a.txt", "gen/schema.rs", "src/main.rs"]
    );
    assert_eq!(files[1].lines, 3);
    assert_eq!(files[3].lines, 2);
    assert_eq!(files[2].excluded, Some(true));
    assert_eq!(files[3].excluded, None);
}

#[test]
fn branch_upstream_configuration() {
    let (repo, path, cli) = setup();
    repo.git(&["update-ref", "refs/remotes/origin/main", "HEAD"])
        .unwrap();
    repo.git(&["config", "remote.origin.url", "https://example.com/x.git"])
        .unwrap();
    repo.git(&[
        "config",
        "remote.origin.fetch",
        "+refs/heads/*:refs/remotes/origin/*",
    ])
    .unwrap();
    cli.set_upstream(&path, "main", Some("origin/main"))
        .unwrap();
    assert_eq!(
        cli.summary(&path).unwrap().upstream.unwrap().name,
        "origin/main"
    );
    cli.set_upstream(&path, "main", None).unwrap();
    assert!(cli.summary(&path).unwrap().upstream.is_none());
}

#[test]
fn push_without_remote_follows_the_upstream() {
    let (repo, path, cli) = setup();
    let remote_dir = tempfile::tempdir().unwrap();
    let remote = remote_dir.path().join("fork.git");
    git(
        remote_dir.path(),
        &[
            "init",
            "-q",
            "--bare",
            "-b",
            "main",
            remote.to_str().unwrap(),
        ],
    )
    .unwrap();
    // No `origin`: only a remote named `fork`.
    repo.git(&["remote", "add", "fork", remote.to_str().unwrap()])
        .unwrap();
    repo.git(&["push", "-q", "-u", "fork", "main"]).unwrap();
    repo.write("b.txt", "b\n").unwrap();
    let tip: Oid = repo.commit_all("second").unwrap().trim().parse().unwrap();
    cli.push(
        &path,
        &PushRequest::default(),
        &NoProgress,
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(
        cli.resolve(&path, "refs/remotes/fork/main").unwrap(),
        Some(tip)
    );
}

#[test]
fn arguments_starting_with_a_dash_are_not_options() {
    let (repo, path, cli) = setup();
    let marker = repo.path().join("pwned");
    let request = FetchRequest {
        remote: Some(format!("--upload-pack=touch {}", marker.display())),
        ..Default::default()
    };
    assert!(
        cli.fetch(&path, &request, &NoProgress, &CancelToken::new())
            .is_err()
    );
    assert!(!marker.exists());
    assert!(cli.reset(&path, "--hard", ResetMode::Keep).is_err());
    assert!(
        cli.checkout(&path, &CheckoutTarget::Branch("--orphan=x".into()))
            .is_err()
    );
}

#[test]
fn lists_and_reads_files_at_a_commit_and_in_the_working_copy() {
    let (repo, path, cli) = setup();
    repo.write(
        "src/lib.rs",
        "pub fn f() {}
",
    )
    .unwrap();
    repo.write(
        ".gitignore",
        "target/
",
    )
    .unwrap();
    let first = commit_all(&repo, &path, &cli);
    repo.write(
        "a.txt", "changed
",
    )
    .unwrap();
    repo.write(
        "new.txt",
        "untracked
",
    )
    .unwrap();
    repo.write(
        "target/out.bin",
        "ignored
",
    )
    .unwrap();
    std::fs::remove_file(repo.path().join("src/lib.rs")).unwrap();

    let names = |files: Vec<archipel_model::tree::TreeEntry>| -> Vec<String> {
        files.into_iter().map(|e| e.path).collect()
    };
    assert_eq!(
        names(cli.list_files(&path, Some(first)).unwrap()),
        [".gitignore", "a.txt", "src/lib.rs"]
    );
    assert_eq!(
        names(cli.list_files(&path, None).unwrap()),
        [".gitignore", "a.txt", "new.txt"]
    );
    assert_eq!(
        cli.read_blob(&path, first, "a.txt").unwrap(),
        b"one
two
three
"
    );
    assert_eq!(
        cli.read_blob(&path, first, "src/lib.rs").unwrap(),
        b"pub fn f() {}
"
    );
    assert!(cli.read_blob(&path, first, "missing.txt").is_err());
}

fn commit_all(repo: &TestRepo, path: &RepoPath, cli: &GitCli) -> Oid {
    repo.git(&["add", "-A"]).unwrap();
    commit(cli, path, "more").unwrap()
}

#[test]
fn init_repo_creates_the_folder_and_names_the_first_branch() {
    let tmp = tempfile::tempdir().unwrap();
    let cli = GitCli::default();
    // A missing folder, with a branch name.
    let dir = tmp.path().join("a").join("new");
    let path = cli.init_repo(&dir, Some("trunk")).unwrap();
    assert_eq!(path, RepoPath::new(&dir));
    let head = std::fs::read_to_string(dir.join(".git").join("HEAD")).unwrap();
    assert_eq!(head.trim(), "ref: refs/heads/trunk");
    // A folder holding files: they stay, untracked.
    let old = tmp.path().join("old");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join("notes.txt"), "keep").unwrap();
    let path = cli.init_repo(&old, None).unwrap();
    assert!(old.join(".git").is_dir());
    assert_eq!(
        std::fs::read_to_string(old.join("notes.txt")).unwrap(),
        "keep"
    );
    assert_eq!(cli.summary(&path).unwrap().changes.untracked, 1);
}

#[test]
fn reads_the_staged_version_of_a_file() {
    let (repo, path, cli) = setup();
    repo.write("a.txt", "staged\n").unwrap();
    repo.git(&["add", "a.txt"]).unwrap();
    repo.write("a.txt", "on disk\n").unwrap();
    repo.write("-dash.txt", "dash\n").unwrap();
    repo.git(&["add", "--", "-dash.txt"]).unwrap();
    assert_eq!(cli.read_index_blob(&path, "a.txt").unwrap(), b"staged\n");
    assert_eq!(cli.read_index_blob(&path, "-dash.txt").unwrap(), b"dash\n");
    assert!(cli.read_index_blob(&path, "missing.txt").is_err());
}

/// Commits `file` with `content`; returns the commit.
fn commit_file(repo: &TestRepo, file: &str, content: &str, message: &str) -> Oid {
    repo.write(file, content).unwrap();
    Oid::from_hex(&repo.commit_all(message).unwrap()).unwrap()
}

/// The subjects of the first-parent history of `HEAD`, newest first.
fn subjects(repo: &TestRepo) -> Vec<String> {
    repo.git(&["log", "--first-parent", "--format=%s"])
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

fn rebase_step(commit: Oid, action: RebaseAction, message: Option<&str>) -> RebaseStep {
    RebaseStep {
        commit,
        action,
        message: message.map(str::to_owned),
    }
}

#[test]
fn interactive_rebase_reorders_rewords_melds_and_drops() {
    use RebaseAction::{Drop, Fixup, Pick, Squash};

    let (repo, path, cli) = setup();
    let base = cli.resolve(&path, "HEAD").unwrap().unwrap().to_hex();
    let add_a = commit_file(&repo, "a1.txt", "a\n", "add a");
    let add_b = commit_file(&repo, "b.txt", "b\n", "add b");
    let add_c = commit_file(&repo, "c.txt", "c\n", "add c");
    let add_d = commit_file(&repo, "d.txt", "d\n", "add d");
    let add_e = commit_file(&repo, "e.txt", "e\n", "add e");
    // A local change the rebase stashes and restores.
    repo.write("a.txt", "local\n").unwrap();

    let listed = cli.rebase_commits(&path, &base).unwrap();
    assert_eq!(listed[0].author, "Fixture Author");
    let listed: Vec<Oid> = listed.iter().map(|c| c.oid).collect();
    assert_eq!(listed, [add_a, add_b, add_c, add_d, add_e]);

    let steps = [
        rebase_step(add_c, Pick, Some("c, reworded")),
        rebase_step(add_a, Pick, None),
        rebase_step(add_b, Squash, Some("a and b")),
        rebase_step(add_d, Drop, None),
        rebase_step(add_e, Fixup, None),
    ];
    cli.interactive_rebase(&path, &base, &steps).unwrap();

    assert_eq!(subjects(&repo), ["a and b", "c, reworded", "initial"]);
    // `e` melded into `a and b`, `d` left out.
    assert!(repo.path().join("e.txt").exists());
    assert!(!repo.path().join("d.txt").exists());
    assert_eq!(
        std::fs::read_to_string(repo.path().join("a.txt")).unwrap(),
        "local\n"
    );
    assert_eq!(cli.summary(&path).unwrap().in_progress, None);
}

#[test]
fn interactive_rebase_onto_another_branch() {
    use RebaseAction::Pick;

    let (repo, path, cli) = setup();
    repo.git(&["checkout", "-q", "-b", "side"]).unwrap();
    let shared = commit_file(&repo, "shared.txt", "shared\n", "shared");
    commit_file(&repo, "s.txt", "s\n", "side");
    repo.git(&["checkout", "-q", "-"]).unwrap();
    let b = commit_file(&repo, "b.txt", "b\n", "add b");
    // The same change as `shared`, which `side` already has: left out.
    repo.git(&["cherry-pick", &shared.to_hex()]).unwrap();
    let c = commit_file(&repo, "c.txt", "c\n", "add c");

    let listed: Vec<Oid> = cli
        .rebase_commits(&path, "side")
        .unwrap()
        .iter()
        .map(|c| c.oid)
        .collect();
    assert_eq!(listed, [b, c]);
    cli.interactive_rebase(
        &path,
        "side",
        &[rebase_step(c, Pick, None), rebase_step(b, Pick, None)],
    )
    .unwrap();
    assert_eq!(
        subjects(&repo),
        ["add b", "add c", "side", "shared", "initial"]
    );
}

#[test]
fn interactive_rebase_stops_on_a_conflict_and_aborts() {
    use RebaseAction::Pick;

    let (repo, path, cli) = setup();
    let base = cli.resolve(&path, "HEAD").unwrap().unwrap().to_hex();
    let one = commit_file(&repo, "a.txt", "one\nTWO\nthree\n", "two upper");
    let two = commit_file(&repo, "a.txt", "one\nTWO!\nthree\n", "two loud");
    let head = cli.resolve(&path, "HEAD").unwrap();
    // `two` before `one`: its change does not apply without `one`'s.
    let swapped = [rebase_step(two, Pick, None), rebase_step(one, Pick, None)];
    assert!(cli.interactive_rebase(&path, &base, &swapped).is_err());
    assert_eq!(
        cli.summary(&path).unwrap().in_progress,
        Some(RepoOp::Rebase)
    );
    cli.sequence(&path, SequenceAction::Abort).unwrap();
    assert_eq!(cli.summary(&path).unwrap().in_progress, None);
    assert_eq!(cli.resolve(&path, "HEAD").unwrap(), head);
}

#[test]
fn interactive_rebase_refuses_merges_and_nothing_to_rebase() {
    let (repo, path, cli) = setup();
    let base = cli.resolve(&path, "HEAD").unwrap().unwrap().to_hex();
    repo.git(&["checkout", "-q", "-b", "side"]).unwrap();
    commit_file(&repo, "s.txt", "s\n", "side");
    repo.git(&["checkout", "-q", "-"]).unwrap();
    commit_file(&repo, "m.txt", "m\n", "main");
    repo.git(&["merge", "-q", "--no-edit", "side"]).unwrap();
    // A merge is after `base`.
    let err = cli.rebase_commits(&path, &base).unwrap_err().to_string();
    assert!(err.contains("merge"), "{err}");
    // `HEAD` itself has every commit of `HEAD`.
    let err = cli.rebase_commits(&path, "HEAD").unwrap_err().to_string();
    assert!(err.contains("nothing to rebase"), "{err}");
}

/// A repository with `a.txt`, `b.txt` and `c.txt` committed.
fn setup_three() -> (TestRepo, RepoPath, GitCli) {
    let (repo, path, cli) = setup();
    repo.write("b.txt", "b\n").unwrap();
    repo.write("c.txt", "c\n").unwrap();
    repo.commit_all("three").unwrap();
    (repo, path, cli)
}

fn read(repo: &TestRepo, name: &str) -> String {
    std::fs::read_to_string(repo.path().join(name)).unwrap()
}

fn porcelain(repo: &TestRepo) -> String {
    repo.git(&["status", "--porcelain", "--untracked-files=all"])
        .unwrap()
}

#[test]
fn a_path_stash_holds_that_file_only() {
    let (repo, path, cli) = setup_three();
    // `a.txt` staged then edited again; `b.txt` staged: it stays out.
    repo.write("a.txt", "staged\n").unwrap();
    repo.write("b.txt", "other\n").unwrap();
    cli.stage(&path, &["a.txt".into(), "b.txt".into()]).unwrap();
    repo.write("a.txt", "edited\n").unwrap();
    let paths = ["a.txt".to_owned()];
    let stash = cli
        .stash_create_paths(&path, &paths, None, "On main: a.txt")
        .unwrap();
    // Nothing is touched until it is stored and the file cleared.
    assert!(cli.stashes(&path).unwrap().is_empty());
    assert_eq!(read(&repo, "a.txt"), "edited\n");
    cli.stash_store(&path, stash, "On main: a.txt").unwrap();
    cli.stash_clear_paths(&path, &paths).unwrap();
    assert_eq!(porcelain(&repo).trim_end(), "M  b.txt");
    let listed = cli.stashes(&path).unwrap();
    assert_eq!(listed[0].title(), "a.txt");
    assert_eq!(Some(listed[0].base), cli.resolve(&path, "HEAD").unwrap());
    let shown = repo
        .git(&["stash", "show", "--include-untracked", "--name-only"])
        .unwrap();
    assert_eq!(shown.trim(), "a.txt");
    // Git reads it back, what was staged included.
    cli.unstage(&path, &["b.txt".into()]).unwrap();
    cli.discard(&path, &["b.txt".into()]).unwrap();
    cli.stash_apply_index(&path, 0).unwrap();
    assert_eq!(read(&repo, "a.txt"), "edited\n");
    assert_eq!(repo.git(&["show", ":a.txt"]).unwrap().trim(), "staged");
}

#[test]
fn path_stashes_take_new_deleted_and_renamed_files() {
    let (repo, path, cli) = setup_three();
    let root = repo.path().to_path_buf();
    std::fs::create_dir_all(root.join("dir")).unwrap();
    repo.write("dir/new [1].txt", "new\n").unwrap();
    repo.write("dir/two.txt", "two\n").unwrap();
    repo.write("added.txt", "added\n").unwrap();
    cli.stage(&path, &["added.txt".into()]).unwrap();
    std::fs::remove_file(root.join("c.txt")).unwrap();
    repo.git(&["mv", "b.txt", "moved.txt"]).unwrap();
    let before = porcelain(&repo);
    let sets: [&[&str]; 4] = [
        &["dir/"],
        &["added.txt"],
        &["c.txt"],
        &["moved.txt", "b.txt"],
    ];
    for set in sets {
        let paths: Vec<String> = set.iter().map(|&p| p.to_owned()).collect();
        let onto = cli.stashes(&path).unwrap().first().map(|s| s.oid);
        let stash = cli.stash_create_paths(&path, &paths, onto, "all").unwrap();
        cli.stash_store(&path, stash, "all").unwrap();
        cli.stash_clear_paths(&path, &paths).unwrap();
    }
    assert_eq!(porcelain(&repo), "");
    assert_eq!(read(&repo, "b.txt"), "b\n");
    // The last one holds them all.
    cli.stash_apply_index(&path, 0).unwrap();
    assert_eq!(porcelain(&repo), before);
}

#[test]
fn path_stashes_refuse_what_would_lose_changes() {
    let (repo, path, cli) = setup_three();
    let a = ["a.txt".to_owned()];
    let refused = |r: Result<Oid, GitError>, why: &str| {
        let e = r.unwrap_err().to_string();
        assert!(e.contains(why), "{e}");
    };
    refused(
        cli.stash_create_paths(&path, &a, None, "m"),
        "nothing to stash",
    );
    repo.write("a.txt", "first\n").unwrap();
    let stash = cli.stash_create_paths(&path, &a, None, "m").unwrap();
    // The version stashed first would be lost.
    repo.write("a.txt", "second\n").unwrap();
    refused(
        cli.stash_create_paths(&path, &a, Some(stash), "m"),
        "already in this stash",
    );
    // Not on `HEAD` any more.
    repo.commit_all("moved on").unwrap();
    repo.write("b.txt", "edited\n").unwrap();
    refused(
        cli.stash_create_paths(&path, &["b.txt".into()], Some(stash), "m"),
        "not made on the current commit",
    );
}

#[test]
fn a_stash_is_split_by_file() {
    let (repo, path, cli) = setup_three();
    let root = repo.path().to_path_buf();
    repo.write("a.txt", "staged\n").unwrap();
    cli.stage(&path, &["a.txt".into()]).unwrap();
    repo.write("a.txt", "edited\n").unwrap();
    repo.git(&["mv", "b.txt", "moved.txt"]).unwrap();
    std::fs::remove_file(root.join("c.txt")).unwrap();
    repo.write("new [1].txt", "new\n").unwrap();
    repo.write("other.txt", "other\n").unwrap();
    repo.git(&["stash", "push", "-q", "-u", "-m", "all"])
        .unwrap();
    let mut stash = cli.stashes(&path).unwrap()[0].oid;
    let files = |oid: Oid| {
        repo.git(&[
            "stash",
            "show",
            "--include-untracked",
            "--no-renames",
            "--name-only",
            &oid.to_hex(),
        ])
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect::<Vec<_>>()
    };
    let sets: [&[&str]; 5] = [
        &["new [1].txt"],
        &["a.txt"],
        &["moved.txt", "b.txt"],
        &["other.txt"],
        &["c.txt"],
    ];
    for (i, set) in sets.iter().enumerate() {
        let paths: Vec<String> = set.iter().map(|&p| p.to_owned()).collect();
        let before = files(stash);
        let split = cli.stash_split_paths(&path, stash, &paths, "all").unwrap();
        let mut taken = files(split.taken);
        taken.sort();
        let mut wanted = paths.clone();
        wanted.sort();
        assert_eq!(taken, wanted);
        cli.stash_apply_commit(&path, split.taken).unwrap();
        assert_eq!(split.left.is_none(), i == sets.len() - 1);
        if let Some(left) = split.left {
            let rest: Vec<_> = before.into_iter().filter(|f| !paths.contains(f)).collect();
            assert_eq!(files(left), rest);
            let again = cli.stash_split_paths(&path, left, &paths, "all");
            assert!(again.unwrap_err().to_string().contains("not in this stash"));
            stash = left;
        }
    }
    assert_eq!(read(&repo, "a.txt"), "edited\n");
    assert_eq!(read(&repo, "moved.txt"), "b\n");
    assert_eq!(read(&repo, "new [1].txt"), "new\n");
    assert_eq!(read(&repo, "other.txt"), "other\n");
    assert!(!root.join("b.txt").exists() && !root.join("c.txt").exists());
}

/// Writes a hook of `repo`.
fn add_hook(repo: &TestRepo, name: &str, script: &str) {
    let hook = repo.path().join(".git/hooks").join(name);
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(&hook, format!("#!/bin/sh\n{script}\n")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

/// Keeps every state of the hooks reported.
#[derive(Default)]
struct HookLog(std::sync::Mutex<Vec<HookProgress>>);

impl ProgressSink for HookLog {
    fn report(&self, _progress: Progress) {}
    fn report_hooks(&self, hooks: HookProgress) {
        self.0.lock().unwrap().push(hooks);
    }
}

/// A line of the pre-commit framework, in two parts around its check.
fn check(name: &str, then: &str, result: &str) -> String {
    let dots = ".".repeat(79 - 6 - name.len());
    format!("printf '{name}{dots}' >&2\n{then}\necho {result} >&2")
}

fn request(message: &str) -> CommitRequest {
    CommitRequest {
        message: message.into(),
        mode: CommitMode::New,
    }
}

#[test]
fn hooks_are_reported_as_they_run() {
    let (repo, path, cli) = setup();
    add_hook(
        &repo,
        "pre-commit",
        &[
            check("first", "", "Passed"),
            // Git run by a hook traces to the same file.
            check("second", "git status >/dev/null; sleep 1", "Failed"),
            "echo '- hook id: second' >&2\nexit 1".into(),
        ]
        .join("\n"),
    );
    repo.write("b.txt", "b\n").unwrap();
    cli.stage(&path, &["b.txt".into()]).unwrap();
    let log = HookLog::default();
    let result = cli.commit_watched(&path, &request("b"), &log, &CancelToken::new());
    assert!(matches!(result, Err(GitError::CommandFailed { .. })));
    let log = log.0.into_inner().unwrap();
    let step = |name: &str, state| HookStep {
        name: name.into(),
        state,
    };
    // Seen while it ran, not only once done.
    assert!(
        log.iter().any(|p| p.running()
            && p.hooks[0].steps
                == [
                    step("first", HookState::Passed),
                    step("second", HookState::Running)
                ]),
        "{log:?}"
    );
    assert_eq!(
        log.last().unwrap(),
        &HookProgress {
            hooks: vec![HookRun {
                name: "pre-commit".into(),
                state: HookState::Failed,
                steps: vec![
                    step("first", HookState::Passed),
                    step("second", HookState::Failed)
                ],
            }],
            output: vec!["- hook id: second".into()],
            ended: true,
        }
    );
}

#[test]
fn a_commit_without_hooks_reports_none() {
    let (repo, path, cli) = setup();
    repo.write("b.txt", "b\n").unwrap();
    cli.stage(&path, &["b.txt".into()]).unwrap();
    let log = HookLog::default();
    cli.commit_watched(&path, &request("b"), &log, &CancelToken::new())
        .unwrap();
    assert_eq!(log.0.into_inner().unwrap(), []);
}

#[test]
fn a_long_hook_does_not_time_out() {
    let (repo, path, _) = setup();
    let cli = GitCli::new(CliConfig {
        local_timeout: std::time::Duration::from_secs(2),
        ..CliConfig::default()
    });
    add_hook(&repo, "pre-commit", "sleep 4");
    repo.write("b.txt", "b\n").unwrap();
    cli.stage(&path, &["b.txt".into()]).unwrap();
    commit(&cli, &path, "slow").unwrap();
}

#[test]
fn cancelling_stops_the_commit_until_it_is_created() {
    /// Cancels as soon as a hook runs.
    struct CancelOnHook(CancelToken);
    impl ProgressSink for CancelOnHook {
        fn report(&self, _progress: Progress) {}
        fn report_hooks(&self, hooks: HookProgress) {
            if hooks.running() {
                self.0.cancel();
            }
        }
    }
    let (repo, path, cli) = setup();
    let head = cli.resolve(&path, "HEAD").unwrap();
    repo.write("b.txt", "b\n").unwrap();
    cli.stage(&path, &["b.txt".into()]).unwrap();
    add_hook(&repo, "pre-commit", "sleep 2");
    let sink = CancelOnHook(CancelToken::new());
    let result = cli.commit_watched(&path, &request("b"), &sink, &sink.0);
    assert!(matches!(result, Err(GitError::Cancelled)), "{result:?}");
    // Not a moment later either, once the hook has ended.
    std::thread::sleep(std::time::Duration::from_secs(4));
    assert_eq!(cli.resolve(&path, "HEAD").unwrap(), head);

    // The commit exists once post-commit runs: it is told as done.
    std::fs::remove_file(repo.path().join(".git/hooks/pre-commit")).unwrap();
    add_hook(&repo, "post-commit", "sleep 2");
    let sink = CancelOnHook(CancelToken::new());
    let oid = cli
        .commit_watched(&path, &request("b"), &sink, &sink.0)
        .unwrap();
    assert_ne!(Some(oid), head);
}
