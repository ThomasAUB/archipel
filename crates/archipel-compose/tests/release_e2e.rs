//! New release… end to end (issue #142): two repos released at once with
//! real Git against a fake GitHub. One forge release is refused and one
//! push fails; the report says which, and a retry takes both up.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use archipel_app::forge::ForgePorts;
use archipel_app::{ReleaseOutcome, ReleasePlan, release_summary};
use archipel_compose::{AppDirs, ComposeOptions, compose_with};
use archipel_model::ForgeError;
use archipel_model::forge::{ForgeAccount, ForgeKind, ForgeToken};
use archipel_model::ports::{CredentialStore, ForgeAccountStore};
use archipel_model::testing::{FakeForge, InMemoryCredentials};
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

/// A repo at `dir/ws/name` tagged `v1.0.0`, with one commit (`message`)
/// since, whose `origin` reads as `github.com/acme/<name>` but pushes to a
/// bare repo beside it. Returns the repo and the bare repo.
fn repo(dir: &Path, name: &str, message: &str) -> (PathBuf, PathBuf) {
    let repo = dir.join("ws").join(name);
    let bare = dir.join(format!("{name}.git"));
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.email", "a@example.com"]);
    git(&repo, &["config", "user.name", "a"]);
    write_commit(&repo, "README.md", "# repo\n", "Initial version");
    write_commit(&repo, "ci.yml", "on: push\n", "chore: add the CI");
    git(&repo, &["tag", "-a", "v1.0.0", "-m", "v1.0.0"]);
    write_commit(&repo, "lib.rs", "// more\n", message);
    git(dir, &["init", "-q", "--bare", bare.to_str().unwrap()]);
    let url = format!("https://github.com/acme/{name}.git");
    git(&repo, &["remote", "add", "origin", &url]);
    set_push_url(&repo, &bare);
    git(&repo, &["push", "-q", "origin", "main", "--tags"]);
    // The upstream, without fetching from github.com.
    git(
        &repo,
        &["update-ref", "refs/remotes/origin/main", "v1.0.0^{commit}"],
    );
    git(&repo, &["branch", "-q", "--set-upstream-to=origin/main"]);
    (repo, bare)
}

fn set_push_url(repo: &Path, url: &Path) {
    git(
        repo,
        &[
            "remote",
            "set-url",
            "--push",
            "origin",
            url.to_str().unwrap(),
        ],
    );
}

/// The fake forge, with `github.com` signed in.
fn fake_forge() -> (Arc<FakeForge>, ForgePorts) {
    let forge = Arc::new(FakeForge::new());
    forge.with_host("github.com", ForgeKind::github(), "tok", "me");
    let creds = Arc::new(InMemoryCredentials::new());
    creds
        .set_token("github.com", &ForgeToken::new("tok"))
        .unwrap();
    creds
        .save_accounts(&[ForgeAccount {
            host: "github.com".into(),
            kind: ForgeKind::github(),
            api_url: "https://api.github.com".into(),
            user: "me".into(),
        }])
        .unwrap();
    let ports = ForgePorts::from_backend(forge.clone(), creds);
    (forge, ports)
}

fn by_name(outcomes: &[ReleaseOutcome], name: &str) -> ReleaseOutcome {
    outcomes.iter().find(|o| o.name == name).cloned().unwrap()
}

/// What the dialog leaves for every repo of the project: the suggested
/// version, pushed, with its forge release.
fn plan_all(app: &archipel_app::App, rt: &tokio::runtime::Handle) -> Vec<ReleasePlan> {
    let candidates = rt.block_on(app.release_candidates(&[])).unwrap();
    assert_eq!(candidates.len(), 2);
    candidates
        .iter()
        .map(|c| {
            let forge_repo = c.forge.clone().unwrap();
            assert_eq!(forge_repo.path, format!("acme/{}", c.name));
            let version = c.suggested.version.clone();
            let preview = rt.block_on(app.release_preview(c, &version)).unwrap();
            ReleasePlan {
                repo: c.repo,
                version,
                preview,
                push: true,
                forge: Some(forge_repo),
                learned: None,
            }
        })
        .collect()
}

#[test]
fn releases_two_repos_reports_failures_and_retries_them() {
    let home = tempfile::tempdir().unwrap();
    let (app_repo, _) = repo(home.path(), "app", "feat: add a");
    let (lib_repo, lib_bare) = repo(home.path(), "lib", "fix: b");
    let (forge, ports) = fake_forge();
    let dirs = AppDirs::under(&home.path().join("home"));
    std::fs::create_dir_all(&dirs.config).unwrap();
    std::fs::write(dirs.settings_file(), "auto_fetch_secs = 0\n").unwrap();
    let c = compose_with(
        dirs,
        ComposeOptions {
            forge: Some(ports),
            ..ComposeOptions::default()
        },
    )
    .unwrap();
    let app = &c.app;
    let id = app
        .new_project_from_folder(app_repo.parent().unwrap())
        .unwrap();
    app.open_project(&id).unwrap();
    let start = Instant::now();
    while app.rows().len() < 2 || app.rows().iter().any(|r| r.summary().is_none()) {
        assert!(start.elapsed() < Duration::from_secs(10), "rows not read");
        std::thread::sleep(Duration::from_millis(20));
    }
    let rt = app.scheduler().runtime().clone();

    let plans = plan_all(app, &rt);

    // The forge refuses the app's release; the lib's push goes nowhere.
    forge.fail(
        "acme/app",
        ForgeError::Http {
            host: "github.com".into(),
            status: 500,
            message: "down".into(),
        },
    );
    set_push_url(&lib_repo, &home.path().join("missing.git"));
    let outcomes = rt.block_on(app.release(plans)).unwrap();
    let app_out = by_name(&outcomes, "app");
    let lib_out = by_name(&outcomes, "lib");
    assert_eq!(app_out.tag, "v1.1.0");
    assert_eq!(lib_out.tag, "v1.0.1");
    assert!(matches!(
        app_out.result.as_ref().unwrap().push,
        PushState::Pushed(_)
    ));
    assert!(matches!(app_out.forge, Some(Err(_))), "{:?}", app_out.forge);
    assert!(matches!(
        lib_out.result.as_ref().unwrap().push,
        PushState::Failed(_)
    ));
    assert_eq!(lib_out.forge, None, "no forge release before the push");
    assert!(app_out.can_retry() && lib_out.can_retry());
    assert_eq!(
        release_summary(&outcomes),
        "Released app v1.1.0, lib v1.0.1 · 2 to retry"
    );
    assert!(forge.releases().is_empty());

    // Both fixed: the retry pushes the lib and creates both releases.
    forge.recover("acme/app");
    set_push_url(&lib_repo, &lib_bare);
    let app_out = rt.block_on(app.retry_release(app_out));
    let lib_out = rt.block_on(app.retry_release(lib_out));
    assert!(app_out.is_complete(), "{app_out:?}");
    assert!(lib_out.is_complete(), "{lib_out:?}");
    assert!(!lib_out.can_retry());
    assert_eq!(
        git(&lib_bare, &["rev-parse", "v1.0.1^{commit}"]),
        git(&lib_repo, &["rev-parse", "HEAD"])
    );
    let mut released: Vec<(String, String)> = forge
        .releases()
        .into_iter()
        .map(|(repo, draft)| (repo, draft.tag))
        .collect();
    released.sort();
    assert_eq!(
        released,
        [
            ("acme/app".to_owned(), "v1.1.0".to_owned()),
            ("acme/lib".to_owned(), "v1.0.1".to_owned()),
        ]
    );
    let (_, app_draft) = forge
        .releases()
        .into_iter()
        .find(|(r, _)| r == "acme/app")
        .unwrap();
    assert!(app_draft.notes.contains("add a"), "{}", app_draft.notes);
    assert!(
        app_draft
            .notes
            .contains("https://github.com/acme/app/compare/v1.0.0...v1.1.0"),
        "{}",
        app_draft.notes
    );
    assert!(!app_draft.draft && !app_draft.prerelease);
}
