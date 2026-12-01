//! New release… on a real repository (issue #142): the release read from
//! the tags and commits, bump rules learned from the last bump commit, the
//! preview, then the release itself (bump commit, tag, push) and the rules
//! saved to the repo's entry.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use archipel_app::release::Version;
use archipel_app::{App, ReleasePlan};
use archipel_compose::{AppDirs, Composition, compose};
use archipel_model::project::RepoEntry;
use archipel_model::release::{BumpKind, BumpRule};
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

    /// The project file's entry of the repo.
    fn entry(&self) -> RepoEntry {
        self.app().project().unwrap().1.repos[0].clone()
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

    let outcomes = e
        .block_on(app.release(vec![ReleasePlan {
            repo: c.repo,
            version,
            preview,
            push: true,
            forge: None,
            learned: Some((c.rules.clone(), c.commit_message.clone())),
        }]))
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

    // The rules learned were saved to the repo, not the project: the next
    // release uses them without learning.
    let saved = e.entry();
    assert_eq!(saved.release_bump, c.rules);
    assert_eq!(
        saved.release_commit_message.as_deref(),
        Some("Bump version to {version}")
    );
    let project = app.project_settings();
    assert!(project.release_bump.is_empty());
    assert_eq!(project.release_commit_message, None);
    let again = e.block_on(app.release_candidates(&[])).unwrap();
    assert_eq!(again[0].latest.as_ref().unwrap().0, "v0.3.0");
    assert!(again[0].commits.is_empty());
    assert_eq!(again[0].learned_from, None);
}

#[test]
fn a_picked_template_warnings_leftovers_and_the_bump_diff() {
    let e = Env::new();
    // Not pushed, mentions the old version, and something uncommitted.
    write_commit(
        &e.repo,
        "README.md",
        "Install 0.2.0 from crates.io\n",
        "docs: readme",
    );
    std::fs::write(e.repo.join("notes.txt"), "draft\n").unwrap();
    e.open();
    let app = e.app();
    let repo = app.rows()[0].id;

    let bump = git(
        &e.repo,
        &["log", "--format=%H", "--grep=Bump version to 0.2.0"],
    );
    let bump = archipel_model::Oid::from_hex(&bump).unwrap();
    let learned = e.block_on(app.use_release_template(repo, bump)).unwrap();
    assert_eq!(
        (learned.old.to_string(), learned.new.to_string()),
        ("0.1.0".to_owned(), "0.2.0".to_owned())
    );
    assert!(!learned.rules.is_empty());
    let saved = e.entry();
    assert_eq!(saved.release_bump, learned.rules);
    assert_eq!(
        saved.release_commit_message.as_deref(),
        Some("Bump version to {version}")
    );
    let not_a_bump = git(&e.repo, &["log", "--format=%H", "--grep=feat: add b"]);
    let not_a_bump = archipel_model::Oid::from_hex(&not_a_bump).unwrap();
    assert!(
        e.block_on(app.use_release_template(repo, not_a_bump))
            .is_err()
    );

    let c = &e.block_on(app.release_candidates(&[])).unwrap()[0];
    assert_eq!(c.learned_from, None, "the repo's rules are used");
    assert_eq!(c.rules, learned.rules);
    assert!(
        c.warnings
            .iter()
            .any(|w| w.starts_with("1 commit not pushed")),
        "{:?}",
        c.warnings
    );
    assert!(
        c.warnings
            .iter()
            .any(|w| w.starts_with("Uncommitted changes")),
        "{:?}",
        c.warnings
    );

    let p = e
        .block_on(app.release_preview(c, &Version::parse("0.3.0").unwrap()))
        .unwrap();
    let lines = &p.bump.lines[0];
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].line, 3);
    assert_eq!(lines[0].old.as_deref(), Some("version = \"0.2.0\""));
    assert_eq!(lines[0].new, "version = \"0.3.0\"");
    assert_eq!(p.leftovers.len(), 1, "{:?}", p.leftovers);
    assert_eq!(p.leftovers[0].0, "README.md");
    assert_eq!(p.leftovers[0].1.line, 1);
}

#[test]
fn the_project_rules_are_the_default_of_repos_with_nothing_to_learn() {
    let e = Env::new();
    // Move v0.2.0 below its bump commit (onto "feat: first feature"): no
    // release template between the tags any more.
    git(&e.repo, &["tag", "-d", "v0.2.0"]);
    git(&e.repo, &["tag", "-a", "v0.2.0", "-m", "v0.2.0", "HEAD~3"]);
    std::fs::write(
        e.repo.parent().unwrap().join("archipel.toml"),
        r#"version = 1
name = "ws"

[[repo]]
path = "app"

[settings]
release_commit_message = "chore: {version}"

[[settings.release_bump]]
file = "Cargo.toml"
pattern = 'version = "{version}"'
"#,
    )
    .unwrap();
    e.open();
    let app = e.app();

    let c = &e.block_on(app.release_candidates(&[])).unwrap()[0];
    assert_eq!(c.learned_from, None);
    assert_eq!(
        c.rules,
        [BumpRule {
            file: "Cargo.toml".to_owned(),
            kind: BumpKind::Line,
            pattern: "version = \"{version}\"".to_owned(),
            anchors: Vec::new(),
        }]
    );
    assert_eq!(c.commit_message, "chore: {version}");
}

#[test]
fn a_repo_template_wins_over_the_project_rules() {
    let e = Env::new();
    std::fs::write(
        e.repo.parent().unwrap().join("archipel.toml"),
        r#"version = 1
name = "ws"

[[repo]]
path = "app"

[settings]
release_commit_message = "chore: {version}"

[[settings.release_bump]]
file = "version.txt"
pattern = "{version}"
"#,
    )
    .unwrap();
    e.open();
    let app = e.app();

    let c = &e.block_on(app.release_candidates(&[])).unwrap()[0];
    assert!(c.learned_from.is_some(), "learned from its own bump commit");
    assert_eq!(c.rules[0].file, "Cargo.toml");
    assert_eq!(c.commit_message, "Bump version to {version}");
}
