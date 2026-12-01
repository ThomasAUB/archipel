//! New release… on a real repository (issue #142): the release read from
//! the tags and commits, bump rules learned from the last bump commit, the
//! preview, then the release itself (bump commit, tag, push) and the rules
//! saved to the project.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use archipel_app::release::Version;
use archipel_app::{App, ReleasePlan};
use archipel_compose::{AppDirs, Composition, compose};
use archipel_ops::PushState;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn write_commit(repo: &Path, file: &str, text: &str, message: &str) {
    std::fs::write(repo.join(file), text).unwrap();
    git(repo, &["add", file]);
    git(repo, &["commit", "-qm", message]);
}

fn manifest(version: &str) -> String {
    format!("[package]\nname = \"app\"\nversion = \"{version}\"\n")
}

/// A repo released twice (v0.1.0, then the bump commit of v0.2.0), with
/// two commits since, tracking a bare `origin`; and the app.
struct Env {
    _home: tempfile::TempDir,
    repo: PathBuf,
    bare: PathBuf,
    c: Composition,
}

impl Env {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let repo = home.path().join("ws").join("app");
        let bare = home.path().join("origin.git");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.email", "a@example.com"]);
        git(&repo, &["config", "user.name", "a"]);
        write_commit(&repo, "Cargo.toml", &manifest("0.1.0"), "Initial version");
        git(&repo, &["tag", "-a", "v0.1.0", "-m", "v0.1.0"]);
        write_commit(&repo, "lib.rs", "fn a() {}\n", "feat: first feature");
        write_commit(
            &repo,
            "Cargo.toml",
            &manifest("0.2.0"),
            "Bump version to 0.2.0",
        );
        git(&repo, &["tag", "-a", "v0.2.0", "-m", "v0.2.0"]);
        write_commit(&repo, "lib.rs", "fn a() {}\nfn b() {}\n", "feat: add b");
        write_commit(&repo, "lib.rs", "fn a() {}\nfn b() { }\n", "fix: tidy b");
        git(
            home.path(),
            &["init", "-q", "--bare", bare.to_str().unwrap()],
        );
        git(&repo, &["remote", "add", "origin", bare.to_str().unwrap()]);
        git(&repo, &["push", "-q", "-u", "origin", "main", "--tags"]);
        let dirs = AppDirs::under(&home.path().join("home"));
        std::fs::create_dir_all(&dirs.config).unwrap();
        let c = compose(dirs).unwrap();
        Self {
            _home: home,
            repo,
            bare,
            c,
        }
    }

    fn app(&self) -> &App {
        &self.c.app
    }

    fn open(&self) {
        let app = self.app();
        let id = app
            .new_project_from_folder(self.repo.parent().unwrap())
            .unwrap();
        app.open_project(&id).unwrap();
        let start = Instant::now();
        while app.rows().iter().any(|r| r.summary().is_none()) {
            assert!(start.elapsed() < Duration::from_secs(10), "rows not read");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn block_on<T>(&self, f: impl Future<Output = T>) -> T {
        self.app().scheduler().runtime().block_on(f)
    }
}

#[test]
fn releases_a_repo_with_rules_learned_from_its_last_bump() {
    let e = Env::new();
    e.open();
    let app = e.app();

    let candidates = e.block_on(app.release_candidates(&[])).unwrap();
    let c = &candidates[0];
    assert_eq!(c.blocked, None);
    assert_eq!(c.latest.as_ref().unwrap().0, "v0.2.0");
    assert_eq!(c.commits, ["fix: tidy b", "feat: add b"]);
    // Before 1.0 a feature is a patch.
    assert_eq!(c.suggested.version, Version::parse("0.2.1").unwrap());
    assert!(
        c.learned_from
            .as_deref()
            .is_some_and(|f| f.ends_with("Bump version to 0.2.0")),
        "{:?}",
        c.learned_from
    );
    assert_eq!(c.commit_message, "Bump version to {version}");
    assert!(c.forge.is_err(), "a local bare remote is on no forge");

    let version = Version::parse("0.3.0").unwrap();
    let preview = e.block_on(app.release_preview(c, &version)).unwrap();
    assert_eq!(preview.tag, "v0.3.0");
    assert_eq!(preview.commit_message, "Bump version to 0.3.0");
    assert!(preview.notes.contains("add b"), "{}", preview.notes);
    assert_eq!(preview.bump.edits.len(), 1);
    assert_eq!(preview.bump.edits[0].path, "Cargo.toml");

    let learned = Some((c.rules.clone(), c.commit_message.clone()));
    let outcomes = e
        .block_on(app.release(
            vec![ReleasePlan {
                repo: c.repo,
                version,
                preview,
                push: true,
                forge: None,
            }],
            learned,
        ))
        .unwrap();
    let released = outcomes[0].result.as_ref().unwrap();
    assert_eq!(released.push, PushState::Pushed("origin".into()));
    assert_eq!(outcomes[0].forge, None);

    let manifest_now = std::fs::read_to_string(e.repo.join("Cargo.toml")).unwrap();
    assert_eq!(manifest_now, manifest("0.3.0"));
    assert_eq!(
        git(&e.repo, &["log", "-1", "--format=%s"]),
        "Bump version to 0.3.0"
    );
    assert_eq!(
        git(&e.bare, &["rev-parse", "v0.3.0^{commit}"]),
        git(&e.repo, &["rev-parse", "HEAD"])
    );

    // The rules learned were saved to the project: the next release uses
    // them without learning.
    let saved = app.project_settings();
    assert!(!saved.release_bump.is_empty());
    assert_eq!(
        saved.release_commit_message.as_deref(),
        Some("Bump version to {version}")
    );
    let again = e.block_on(app.release_candidates(&[])).unwrap();
    assert_eq!(again[0].latest.as_ref().unwrap().0, "v0.3.0");
    assert!(again[0].commits.is_empty());
    assert_eq!(again[0].learned_from, None);
}
