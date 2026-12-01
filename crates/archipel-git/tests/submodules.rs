//! (Test file: unwrap/expect/panic are the expected failure mode in tests.)
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

//! Submodule reads and updates of the CLI adapter on real repositories.

use archipel_fixtures::TestRepo;
use archipel_git::GitCli;
use archipel_model::ports::{
    IndexWriter, RefReader, StatusReader, SubmoduleReader, SubmoduleWriter, WorktreeSnapshots,
};
use archipel_model::requests::{SubmoduleAdd, SubmoduleUpdate};
use archipel_model::{CancelToken, NoProgress, Oid, RepoPath};

/// A parent repository with one submodule at `libs/lib`; returns the
/// parent, the library and the pinned commit.
fn parent_with_submodule() -> (TestRepo, TestRepo, Oid) {
    let lib = TestRepo::new().unwrap();
    lib.write("lib.txt", "v1\n").unwrap();
    let pinned = Oid::from_hex(&lib.commit_all("lib v1").unwrap()).unwrap();
    let parent = TestRepo::new().unwrap();
    parent.write("app.txt", "app\n").unwrap();
    parent.commit_all("app").unwrap();
    let url = lib.path().to_string_lossy().replace('\\', "/");
    parent
        .git(&[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            &url,
            "libs/lib",
        ])
        .unwrap();
    parent.commit_all("add lib").unwrap();
    (parent, lib, pinned)
}

#[test]
fn repo_without_submodules_lists_nothing() {
    let repo = TestRepo::new().unwrap();
    repo.commit_all("empty").unwrap();
    let cli = GitCli::default();
    assert!(
        cli.submodules(&RepoPath::new(repo.path()))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn lists_in_sync_then_out_of_sync_submodule() {
    let (parent, _lib, pinned) = parent_with_submodule();
    let cli = GitCli::default();
    let repo = RepoPath::new(parent.path());
    let subs = cli.submodules(&repo).unwrap();
    assert_eq!(subs.len(), 1);
    let s = &subs[0];
    assert_eq!(s.name, "libs/lib");
    assert!(s.initialized);
    assert_eq!(s.pinned, Some(pinned));
    assert_eq!(s.checked_out, Some(pinned));
    assert!(!s.is_out_of_sync());

    // A new commit inside the submodule: checked out ≠ pinned.
    let sub_dir = parent.path().join("libs/lib");
    archipel_fixtures::configure(&sub_dir).unwrap();
    archipel_fixtures::write_file(&sub_dir, "lib.txt", "v2\n").unwrap();
    archipel_fixtures::git(&sub_dir, &["commit", "-q", "-am", "lib v2"]).unwrap();
    let subs = cli.submodules(&repo).unwrap();
    assert!(subs[0].is_out_of_sync());
    assert_eq!(subs[0].pinned, Some(pinned));
    assert_ne!(subs[0].checked_out, Some(pinned));
}

#[test]
fn update_initializes_a_deinitialized_submodule() {
    let (parent, _lib, pinned) = parent_with_submodule();
    // Deinit keeps the module repository in `.git/modules`: no clone needed.
    parent
        .git(&["submodule", "deinit", "-q", "-f", "libs/lib"])
        .unwrap();
    let cli = GitCli::default();
    let repo = RepoPath::new(parent.path());
    let subs = cli.submodules(&repo).unwrap();
    assert!(!subs[0].initialized);
    assert_eq!(subs[0].pinned, Some(pinned));
    assert_eq!(subs[0].checked_out, None);

    let request = SubmoduleUpdate {
        paths: vec!["libs/lib".into()],
        init: true,
        recursive: true,
    };
    cli.update_submodules(&repo, &request, &NoProgress, &CancelToken::new())
        .unwrap();
    let subs = cli.submodules(&repo).unwrap();
    assert!(subs[0].initialized);
    assert_eq!(subs[0].checked_out, Some(pinned));
}

#[test]
fn discard_resets_a_moved_submodule_and_restore_brings_it_back() {
    let (parent, _lib, pinned) = parent_with_submodule();
    let sub_dir = parent.path().join("libs/lib");
    archipel_fixtures::configure(&sub_dir).unwrap();
    archipel_fixtures::write_file(&sub_dir, "lib.txt", "v2\n").unwrap();
    archipel_fixtures::git(&sub_dir, &["commit", "-q", "-am", "lib v2"]).unwrap();
    let cli = GitCli::default();
    let repo = RepoPath::new(parent.path());
    let moved = cli.submodules(&repo).unwrap()[0].checked_out;
    assert_ne!(moved, Some(pinned));

    let paths = vec!["libs/lib".to_owned()];
    let snapshot = cli.snapshot_paths(&repo, &paths).unwrap().unwrap();
    cli.discard(&repo, &paths).unwrap();
    assert_eq!(cli.submodules(&repo).unwrap()[0].checked_out, Some(pinned));
    assert!(!cli.summary(&repo).unwrap().changes.is_dirty());

    cli.restore_paths(&repo, snapshot).unwrap();
    assert_eq!(cli.submodules(&repo).unwrap()[0].checked_out, moved);
}

#[test]
fn discard_drops_changes_inside_a_submodule() {
    let (parent, _lib, pinned) = parent_with_submodule();
    let sub_dir = parent.path().join("libs/lib");
    archipel_fixtures::write_file(&sub_dir, "lib.txt", "edited\n").unwrap();
    archipel_fixtures::write_file(&sub_dir, "new.txt", "new\n").unwrap();
    let cli = GitCli::default();
    let repo = RepoPath::new(parent.path());
    assert!(cli.summary(&repo).unwrap().changes.is_dirty());

    cli.discard(&repo, &["libs/lib".to_owned()]).unwrap();
    assert!(!cli.summary(&repo).unwrap().changes.is_dirty());
    assert_eq!(cli.submodules(&repo).unwrap()[0].checked_out, Some(pinned));
    assert!(!sub_dir.join("new.txt").exists());
}

#[test]
fn discard_removes_a_stale_submodule_folder() {
    let (parent, _lib, pinned) = parent_with_submodule();
    // Back to a commit without the submodule: Git leaves its folder behind,
    // untracked (a nested repository `git clean -f` skips).
    parent.git(&["checkout", "-q", "HEAD~1"]).unwrap();
    let cli = GitCli::default();
    let repo = RepoPath::new(parent.path());
    let paths: Vec<String> = cli
        .changes(&repo)
        .unwrap()
        .into_iter()
        .map(|c| c.path)
        .collect();
    assert!(paths.iter().any(|p| p.starts_with("libs")), "{paths:?}");

    // As the app does: a snapshot first, for undo.
    let snapshot = cli.snapshot_paths(&repo, &paths).unwrap();
    cli.discard(&repo, &paths).unwrap();
    assert!(!parent.path().join("libs/lib").exists());
    assert!(cli.changes(&repo).unwrap().is_empty());
    // The module's clone stays under `.git/modules` for a later checkout.
    assert!(parent.path().join(".git/modules/libs/lib").is_dir());

    // Undo brings the folder back, checked out as it was. Checked through
    // `cli`, which reads the machine's Git config like the checkout did
    // (the fixtures force `core.autocrlf=false`; CI's Windows sets it).
    cli.restore_paths(&repo, snapshot.unwrap()).unwrap();
    let restored = std::fs::read_to_string(parent.path().join("libs/lib/lib.txt")).unwrap();
    assert_eq!(restored.trim_end(), "v1");
    let sub = RepoPath::new(parent.path().join("libs/lib"));
    assert_eq!(cli.resolve(&sub, "HEAD").unwrap(), Some(pinned));
    assert!(cli.changes(&sub).unwrap().is_empty());
}

#[test]
fn discard_keeps_a_nested_repository_that_is_not_a_submodule() {
    let parent = TestRepo::new().unwrap();
    parent.write("app.txt", "app\n").unwrap();
    parent.commit_all("app").unwrap();
    let nested = parent.path().join("nested");
    std::fs::create_dir(&nested).unwrap();
    archipel_fixtures::git(&nested, &["init", "-q"]).unwrap();
    archipel_fixtures::write_file(&nested, "own.txt", "history\n").unwrap();
    let cli = GitCli::default();
    let repo = RepoPath::new(parent.path());

    // Its own `.git` folder holds its whole history: never deleted.
    assert!(cli.discard(&repo, &["nested/".to_owned()]).is_err());
    assert!(nested.join("own.txt").exists());
}

#[test]
fn add_clones_and_stages_a_new_submodule() {
    let lib = TestRepo::new().unwrap();
    lib.write(
        "lib.txt", "v1
",
    )
    .unwrap();
    let head = Oid::from_hex(&lib.commit_all("lib v1").unwrap()).unwrap();
    let parent = TestRepo::new().unwrap();
    parent
        .write(
            "app.txt", "app
",
        )
        .unwrap();
    parent.commit_all("app").unwrap();
    let cli = GitCli::default();
    let repo = RepoPath::new(parent.path());

    let request = SubmoduleAdd {
        url: lib.path().to_string_lossy().into_owned(),
        path: "vendor/lib".into(),
    };
    cli.add_submodule(&repo, &request, &NoProgress, &CancelToken::new())
        .unwrap();
    let subs = cli.submodules(&repo).unwrap();
    assert_eq!(subs.len(), 1);
    assert_eq!(subs[0].name, "vendor/lib");
    assert!(subs[0].initialized);
    assert_eq!(subs[0].checked_out, Some(head));
    assert!(parent.path().join("vendor/lib/lib.txt").exists());
    // Staged, ready to commit: `.gitmodules` and the gitlink.
    let staged = parent.git(&["diff", "--cached", "--name-only"]).unwrap();
    assert!(staged.contains(".gitmodules"), "{staged}");
    assert!(staged.contains("vendor/lib"), "{staged}");
}

#[test]
fn remove_deinits_unstages_and_forgets_a_submodule() {
    let (parent, _lib, _) = parent_with_submodule();
    let cli = GitCli::default();
    let repo = RepoPath::new(parent.path());
    let module_dir = parent.path().join(".git/modules/libs/lib");
    assert!(module_dir.is_dir());

    cli.remove_submodule(&repo, "libs/lib", &CancelToken::new())
        .unwrap();
    assert!(cli.submodules(&repo).unwrap().is_empty());
    assert!(!parent.path().join("libs/lib").exists());
    assert!(!module_dir.exists());
    // Staged, ready to commit: the gitlink gone, `.gitmodules` changed.
    let staged = parent.git(&["diff", "--cached", "--name-status"]).unwrap();
    assert!(staged.contains("D\tlibs/lib"), "{staged}");
    assert!(staged.contains(".gitmodules"), "{staged}");
    let config = parent.git(&["config", "--list", "--local"]).unwrap();
    assert!(!config.contains("submodule.libs/lib"), "{config}");
}

#[test]
fn remove_refuses_a_submodule_with_local_changes() {
    let (parent, _lib, _) = parent_with_submodule();
    let cli = GitCli::default();
    let repo = RepoPath::new(parent.path());
    std::fs::write(parent.path().join("libs/lib/lib.txt"), "edited\n").unwrap();

    assert!(
        cli.remove_submodule(&repo, "libs/lib", &CancelToken::new())
            .is_err()
    );
    assert_eq!(cli.submodules(&repo).unwrap().len(), 1);
    assert!(parent.path().join("libs/lib/lib.txt").exists());
}
