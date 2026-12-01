//! Releasing repositories (issue #142): bump commit, annotated tag, push,
//! refusals and undo, on real repositories.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::HashMap;
use std::sync::Arc;

use archipel_fixtures::{TestRepo, git};
use archipel_git::GitCli;
use archipel_model::ports::{JournalStore, RefReader, StatusReader};
use archipel_model::settings::Settings;
use archipel_model::testing::InMemoryStore;
use archipel_model::{CancelToken, NoProgress, RepoPath};
use archipel_ops::batch::BatchTarget;
use archipel_ops::{
    BatchOps, Direction, FileEdit, GitPorts, Journal, OpError, Outcome, PushState, ReleaseRequest,
    RepoActions, Scheduler, UndoService,
};

const OLD: &str = "[package]\nversion = \"1.0.0\"\n";
const NEW: &str = "[package]\nversion = \"1.1.0\"\n";

struct Env {
    repo: TestRepo,
    path: RepoPath,
    cli: Arc<GitCli>,
    store: Arc<InMemoryStore>,
    actions: RepoActions,
    undo: UndoService,
    remote: Option<tempfile::TempDir>,
}

fn env() -> Env {
    let repo = TestRepo::new().unwrap();
    repo.write("Cargo.toml", OLD).unwrap();
    repo.commit_all("initial").unwrap();
    let path = RepoPath::new(repo.path());
    let cli = Arc::new(GitCli::default());
    let store = Arc::new(InMemoryStore::new());
    let ports = GitPorts::from_backend(cli.clone());
    let journal = Journal::new(store.clone(), cli.clone(), cli.clone(), 200);
    Env {
        actions: RepoActions::new(ports.clone(), journal.clone()),
        undo: UndoService::new(ports, journal),
        repo,
        path,
        cli,
        store,
        remote: None,
    }
}

/// An `env` whose `main` tracks `origin/main` in a bare repo.
fn env_with_remote() -> (Env, std::path::PathBuf) {
    let mut e = env();
    let dir = tempfile::tempdir().unwrap();
    let bare = dir.path().join("origin.git");
    git(
        dir.path(),
        &["init", "-q", "--bare", bare.to_str().unwrap()],
    )
    .unwrap();
    e.repo
        .git(&["remote", "add", "origin", bare.to_str().unwrap()])
        .unwrap();
    e.repo.git(&["push", "-q", "-u", "origin", "main"]).unwrap();
    e.remote = Some(dir);
    (e, bare)
}

fn request(push: bool) -> ReleaseRequest {
    ReleaseRequest {
        edits: vec![FileEdit {
            path: "Cargo.toml".into(),
            expected: OLD.into(),
            contents: NEW.into(),
        }],
        commit_message: "Bump version to 1.1.0".into(),
        tag: "v1.1.0".into(),
        tag_message: "## Features\n\n- things\n".into(),
        push,
    }
}

impl Env {
    fn release(&self, request: &ReleaseRequest) -> Result<archipel_ops::Released, OpError> {
        self.actions
            .release(&self.path, request, &NoProgress, &CancelToken::new(), None)
    }
    fn read(&self) -> String {
        std::fs::read_to_string(self.repo.path().join("Cargo.toml")).unwrap()
    }
    fn tag(&self, name: &str) -> Option<archipel_model::Oid> {
        self.cli
            .resolve(&self.path, &format!("refs/tags/{name}"))
            .unwrap()
    }
    fn head(&self) -> archipel_model::Oid {
        self.cli.resolve(&self.path, "HEAD").unwrap().unwrap()
    }
}

#[test]
fn releases_a_repo_with_bump_commit_annotated_tag_and_push() {
    let (e, bare) = env_with_remote();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let scheduler = Arc::new(Scheduler::new(rt.handle().clone(), &Settings::default()));
    let batches = BatchOps::new(scheduler, e.actions.clone());
    let target = BatchTarget::new(e.path.clone());
    let report = rt.block_on(batches.release_all(
        std::slice::from_ref(&target),
        HashMap::from([(target.id, request(true))]),
    ));
    let Some(Outcome::Done(released)) = report.outcome(target.id) else {
        panic!("{report:?}");
    };
    assert_eq!(released.push, PushState::Pushed("origin".into()));
    assert_eq!(released.bump, Some(e.head()));
    assert_eq!(e.read(), NEW);
    assert_eq!(
        e.repo.git(&["log", "-1", "--format=%s"]).unwrap().trim(),
        "Bump version to 1.1.0"
    );
    assert_eq!(
        e.repo.git(&["cat-file", "-t", "v1.1.0"]).unwrap().trim(),
        "tag"
    );
    let message = e
        .repo
        .git(&["tag", "-l", "--format=%(contents)", "v1.1.0"])
        .unwrap();
    assert!(message.contains("- things"), "{message}");
    let head = e.head().to_string();
    let remote_main = git(&bare, &["rev-parse", "main"]).unwrap();
    assert_eq!(remote_main.trim(), head);
    let remote_tag = git(&bare, &["rev-parse", "v1.1.0^{commit}"]).unwrap();
    assert_eq!(remote_tag.trim(), head);
    assert!(!e.cli.summary(&e.path).unwrap().changes.is_dirty());
}

#[test]
fn undoing_a_local_release_takes_back_the_tag_and_the_files() {
    let e = env();
    let before = e.head();
    let target = BatchTarget::new(e.path.clone());
    let batch = archipel_model::journal::BatchId(7);
    e.actions
        .release(
            &e.path,
            &request(false),
            &NoProgress,
            &CancelToken::new(),
            Some(batch),
        )
        .unwrap();
    assert_eq!(e.store.batch(batch).unwrap().len(), 2);
    let locate = |id| (id == target.id).then(|| e.path.clone());
    let undone = e
        .undo
        .execute_batch(batch, Direction::Undo, &locate)
        .unwrap();
    assert_eq!(undone.counts(), (2, 0, 0), "{undone:?}");
    assert_eq!(e.head(), before);
    assert_eq!(e.tag("v1.1.0"), None);
    assert_eq!(e.read(), OLD);
    assert!(!e.cli.summary(&e.path).unwrap().changes.is_dirty());

    let redone = e
        .undo
        .execute_batch(batch, Direction::Redo, &locate)
        .unwrap();
    assert_eq!(redone.counts(), (2, 0, 0), "{redone:?}");
    assert_eq!(e.read(), NEW);
    assert!(e.tag("v1.1.0").is_some());
}

#[test]
fn a_release_without_bump_only_tags_head() {
    let e = env();
    let head = e.head();
    let released = e
        .release(&ReleaseRequest {
            edits: Vec::new(),
            tag_message: String::new(),
            ..request(false)
        })
        .unwrap();
    assert_eq!(released.bump, None);
    assert_eq!(released.push, PushState::Local);
    assert_eq!(e.head(), head);
    assert_eq!(
        e.repo.git(&["cat-file", "-t", "v1.1.0"]).unwrap().trim(),
        "tag"
    );
}

#[test]
fn refused_releases_change_nothing() {
    let refused = |e: &Env, request: &ReleaseRequest, why: &str| {
        let head = e.head();
        match e.release(request) {
            Err(OpError::Refused(m)) => assert!(m.contains(why), "{m}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(e.head(), head);
        assert_eq!(e.tag("v1.1.0"), None);
    };

    let e = env();
    refused(&e, &request(true), "no upstream");

    e.repo.write("other.txt", "x\n").unwrap();
    e.repo.git(&["add", "other.txt"]).unwrap();
    refused(&e, &request(false), "staged changes");
    e.repo.git(&["reset", "-q"]).unwrap();

    e.repo.write("Cargo.toml", "edited\n").unwrap();
    refused(&e, &request(false), "changed since");
    assert_eq!(e.read(), "edited\n");
    e.repo.write("Cargo.toml", OLD).unwrap();

    e.repo.git(&["checkout", "-q", "--detach"]).unwrap();
    refused(&e, &request(false), "detached");
    e.repo.git(&["checkout", "-q", "main"]).unwrap();

    e.repo.git(&["tag", "v1.1.0"]).unwrap();
    match e.release(&request(false)) {
        Err(OpError::Refused(m)) => assert!(m.contains("already exists"), "{m}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(e.read(), OLD);
}

#[test]
fn a_refused_bump_commit_puts_the_files_back() {
    let e = env();
    let hook = e.repo.path().join(".git/hooks/pre-commit");
    std::fs::write(&hook, "#!/bin/sh\necho 'no release today' >&2\nexit 1\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let head = e.head();
    assert!(e.release(&request(false)).is_err());
    assert_eq!(e.head(), head);
    assert_eq!(e.read(), OLD);
    assert_eq!(e.tag("v1.1.0"), None);
    assert!(!e.cli.summary(&e.path).unwrap().changes.is_dirty());
    assert!(e.store.recent(e.path.id(), 5).unwrap().is_empty());
}
