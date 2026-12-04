#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! `archipel.toml` round trips, error cases and private-project delegation.

use std::fs;
use std::path::{Path, PathBuf};

use archipel_model::error::ProjectError;
use archipel_model::ids::RepoPath;
use archipel_model::ports::project::ProjectSource;
use archipel_model::project::{
    ConventionalCommits, MessageTemplateDef, ProjectDef, ProjectLocation, ProjectSettings,
    RepoEntry,
};
use archipel_model::release::{BumpKind, BumpRule};
use archipel_project::{FileProjectSource, PROJECT_FILE_NAME};

fn source() -> FileProjectSource {
    FileProjectSource::new()
}

fn entry(path: PathBuf, alias: Option<&str>) -> RepoEntry {
    RepoEntry {
        alias: alias.map(str::to_owned),
        ..RepoEntry::new(RepoPath::new(path))
    }
}

fn sample(root: &Path) -> ProjectDef {
    ProjectDef {
        name: "My product".to_owned(),
        repos: vec![
            RepoEntry {
                release_commit_message: Some("release {version}".to_owned()),
                release_bump: vec![BumpRule {
                    file: "version.txt".to_owned(),
                    kind: BumpKind::Line,
                    pattern: "{version}".to_owned(),
                    anchors: Vec::new(),
                }],
                ..entry(root.join("proj").join("app"), None)
            },
            RepoEntry {
                category: Some("libs".to_owned()),
                copy_to_worktrees: vec![".env".to_owned(), "config/local.toml".to_owned()],
                ..entry(root.join("shared").join("libfoo"), Some("libfoo"))
            },
            entry(root.join("proj"), Some("root")),
        ],
        settings: ProjectSettings {
            require_same_branch: true,
            ticket_prefix: Some("JIRA-1".to_owned()),
            ticket_from_branch: Some(r"([A-Z]+-\d+)".to_owned()),
            message_templates: vec![MessageTemplateDef {
                name: "fix".to_owned(),
                body: "{ticket} fix: \"quoted\"\nsecond line".to_owned(),
            }],
            accent: Some("#3b82f6".to_owned()),
            background_tint: Some(15),
            icon: Some("🚀".to_owned()),
            conventional_commits: ConventionalCommits::On,
            conventional_types: vec!["feat".to_owned(), "deps".to_owned()],
            conventional_emoji: true,
            release_tag_format: Some("app-{version}".to_owned()),
            release_notes_template: Some("{notes}\n\nThanks!".to_owned()),
            release_draft: true,
            release_commit_message: Some("chore: release {version}".to_owned()),
            release_bump: vec![
                BumpRule {
                    file: "Cargo.lock".to_owned(),
                    kind: BumpKind::Line,
                    pattern: "version = \"{version}\"".to_owned(),
                    anchors: vec![
                        "name = \"archipel-*\"".to_owned(),
                        "name = \"xtask\"".to_owned(),
                    ],
                },
                BumpRule {
                    file: "CHANGELOG.md".to_owned(),
                    kind: BumpKind::Block,
                    pattern: "## [{version}] - {date}\n\n{notes}\n".to_owned(),
                    anchors: Vec::new(),
                },
            ],
        },
    }
}

fn shared(dir: &Path) -> (PathBuf, ProjectLocation) {
    let file = dir.join("proj").join(PROJECT_FILE_NAME);
    (file.clone(), ProjectLocation::SharedFile(file))
}

fn load_text(text: &str) -> (tempfile::TempDir, Result<ProjectDef, ProjectError>) {
    let dir = tempfile::tempdir().unwrap();
    let (file, location) = shared(dir.path());
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, text).unwrap();
    let result = source().load(&location);
    (dir, result)
}

#[test]
fn round_trip_load_save_load() {
    let dir = tempfile::tempdir().unwrap();
    let (file, location) = shared(dir.path());
    let project = sample(dir.path());
    let src = source();

    src.save(&location, &project).unwrap();
    let loaded = src.load(&location).unwrap();
    assert_eq!(loaded, project);

    let first = fs::read_to_string(&file).unwrap();
    src.save(&location, &loaded).unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), first, "save is stable");
    assert_eq!(src.load(&location).unwrap(), project);
}

#[test]
fn saved_paths_are_relative_with_forward_slashes() {
    let dir = tempfile::tempdir().unwrap();
    let (file, location) = shared(dir.path());
    source().save(&location, &sample(dir.path())).unwrap();
    let text = fs::read_to_string(&file).unwrap();
    assert!(text.contains("version = 1"), "{text}");
    assert!(text.contains(r#"path = "app""#), "{text}");
    assert!(text.contains(r#"path = "../shared/libfoo""#), "{text}");
    assert!(text.contains(r#"path = ".""#), "{text}");
    assert!(
        text.lines()
            .filter(|l| l.starts_with("path"))
            .all(|l| !l.contains('\\')),
        "{text}"
    );
    assert!(text.contains("[[settings.template]]"), "{text}");
    assert!(text.contains(r#"category = "libs""#), "{text}");
    assert_eq!(text.matches("category").count(), 1, "{text}");
}

#[test]
fn blank_category_is_no_category() {
    let (_dir, result) = load_text(
        "version = 1\nname = \"x\"\n[[repo]]\npath = \"a\"\ncategory = \"  \"\n\
         [[repo]]\npath = \"b\"\ncategory = \" libs \"\n",
    );
    let repos = result.unwrap().repos;
    assert_eq!(repos[0].category, None);
    assert_eq!(repos[1].category.as_deref(), Some("libs"));
}

#[test]
fn minimal_project_omits_settings() {
    let dir = tempfile::tempdir().unwrap();
    let (file, location) = shared(dir.path());
    let project = ProjectDef {
        name: "Empty".to_owned(),
        repos: Vec::new(),
        settings: ProjectSettings::default(),
    };
    source().save(&location, &project).unwrap();
    let text = fs::read_to_string(&file).unwrap();
    assert!(!text.contains("settings"), "{text}");
    assert_eq!(source().load(&location).unwrap(), project);
}

#[test]
fn loads_plan_example_with_dot_dot_and_windows_separators() {
    let (dir, result) = load_text(
        r#"
version = 1
name = "My product"

[[repo]]
path = "app"

[[repo]]
path = '..\shared\libfoo'
alias = "libfoo"

[[repo]]
path = "./tools/../cli/"
"#,
    );
    let project = result.unwrap();
    let root = dir.path();
    assert_eq!(project.name, "My product");
    assert_eq!(
        project.repos,
        vec![
            entry(root.join("proj").join("app"), None),
            entry(root.join("shared").join("libfoo"), Some("libfoo")),
            entry(root.join("proj").join("cli"), None),
        ]
    );
    assert_eq!(project.settings, ProjectSettings::default());
}

#[test]
fn missing_repositories_are_not_errors() {
    let (_dir, result) =
        load_text("version = 1\nname = \"x\"\n[[repo]]\npath = \"does/not/exist\"\n");
    assert_eq!(result.unwrap().repos.len(), 1);
}

#[test]
fn duplicate_repositories_are_deduplicated() {
    let (_dir, result) = load_text(
        r#"
version = 1
name = "dup"
[[repo]]
path = "app"
alias = "first"
[[repo]]
path = "./app/"
[[repo]]
path = "other/../app"
"#,
    );
    let repos = result.unwrap().repos;
    assert_eq!(repos.len(), 1);
    assert_eq!(repos[0].alias.as_deref(), Some("first"));
}

#[cfg(windows)]
#[test]
fn other_drive_is_stored_absolute() {
    let dir = tempfile::tempdir().unwrap();
    let (file, location) = shared(dir.path());
    let drive = if dir.path().to_string_lossy().starts_with(['Z', 'z']) {
        r"Y:\elsewhere\repo"
    } else {
        r"Z:\elsewhere\repo"
    };
    let project = ProjectDef {
        name: "drives".to_owned(),
        repos: vec![entry(PathBuf::from(drive), None)],
        settings: ProjectSettings::default(),
    };
    source().save(&location, &project).unwrap();
    let text = fs::read_to_string(&file).unwrap();
    assert!(
        text.contains(":\\\\elsewhere") || text.contains(r":\elsewhere"),
        "{text}"
    );
    assert_eq!(source().load(&location).unwrap(), project);
}

#[test]
fn absolute_path_in_file_is_kept() {
    let other = tempfile::tempdir().unwrap();
    let abs = other.path().join("repo");
    let text = format!(
        "version = 1\nname = \"abs\"\n[[repo]]\npath = '{}'\n",
        abs.display()
    );
    let (_dir, result) = load_text(&text);
    assert_eq!(result.unwrap().repos, vec![entry(abs, None)]);
}

#[test]
fn future_version_is_unsupported() {
    let (_dir, result) = load_text("version = 2\nname = \"x\"\n[[repo]]\nlocation = \"y\"\n");
    assert_eq!(
        result.unwrap_err(),
        ProjectError::UnsupportedVersion {
            found: 2,
            supported: 1
        }
    );
}

fn invalid_message(result: Result<ProjectDef, ProjectError>) -> String {
    match result {
        Err(ProjectError::Invalid { message, .. }) => message,
        other => panic!("expected Invalid, got {other:?}"),
    }
}

#[test]
fn malformed_toml_is_invalid() {
    let (_dir, result) = load_text("version = 1\nname = \"unterminated\n");
    assert!(!invalid_message(result).is_empty());
}

#[test]
fn missing_name_is_invalid() {
    let (_dir, result) = load_text("version = 1\n");
    assert!(invalid_message(result).contains("name"));
}

#[test]
fn empty_name_is_invalid() {
    let (_dir, result) = load_text("version = 1\nname = \"  \"\n");
    assert!(invalid_message(result).contains("name"));
}

#[test]
fn missing_or_bad_version_is_invalid() {
    let (_dir, result) = load_text("name = \"x\"\n");
    assert!(invalid_message(result).contains("version"));
    let (_dir, result) = load_text("version = \"one\"\nname = \"x\"\n");
    assert!(invalid_message(result).contains("version"));
    let (_dir, result) = load_text("version = 0\nname = \"x\"\n");
    assert!(invalid_message(result).contains("version"));
}

#[test]
fn wrong_field_type_is_invalid() {
    let (_dir, result) = load_text("version = 1\nname = \"x\"\n[[repo]]\nalias = \"no path\"\n");
    assert!(invalid_message(result).contains("path"));
}

#[test]
fn missing_file_is_io_error() {
    let dir = tempfile::tempdir().unwrap();
    let (_, location) = shared(dir.path());
    assert!(matches!(
        source().load(&location),
        Err(ProjectError::Io { .. })
    ));
}

#[test]
fn save_overwrites_atomically_without_leftovers() {
    let dir = tempfile::tempdir().unwrap();
    let (file, location) = shared(dir.path());
    let mut project = sample(dir.path());
    source().save(&location, &project).unwrap();
    project.name = "Renamed".to_owned();
    source().save(&location, &project).unwrap();
    assert_eq!(source().load(&location).unwrap().name, "Renamed");
    let names: Vec<_> = fs::read_dir(file.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, [PROJECT_FILE_NAME]);
}

#[test]
fn reads_release_settings_written_by_hand() {
    let (_dir, result) = load_text(
        r##"
version = 1
name = "p"

[settings]
release_tag_format = "  v{version} "
release_notes_template = "   "
release_draft = true

[[settings.release_bump]]
file = 'pkg\package.json '
pattern = '  "version": "{version}",'
anchors = [' "name": "app",', "  "]

[[settings.release_bump]]
file = "CHANGELOG.md"
kind = "block"
pattern = "# {version}\n\n{notes}\n"

[[settings.release_bump]]
file = ""
pattern = "dropped: no file"
"##,
    );
    let settings = result.unwrap().settings;
    assert_eq!(settings.release_tag_format.as_deref(), Some("v{version}"));
    assert_eq!(settings.release_notes_template, None);
    assert!(settings.release_draft);
    assert_eq!(settings.release_commit_message, None);
    assert_eq!(
        settings.release_bump,
        [
            BumpRule {
                file: "pkg/package.json".to_owned(),
                kind: BumpKind::Line,
                // Whole-line patterns keep their indentation.
                pattern: "  \"version\": \"{version}\",".to_owned(),
                anchors: vec!["\"name\": \"app\",".to_owned()],
            },
            BumpRule {
                file: "CHANGELOG.md".to_owned(),
                kind: BumpKind::Block,
                pattern: "# {version}\n\n{notes}\n".to_owned(),
                anchors: Vec::new(),
            },
        ]
    );
}

#[test]
fn reads_repo_release_settings_written_by_hand() {
    let (_dir, result) = load_text(
        r#"
version = 1
name = "p"

[[repo]]
path = "app"
release_commit_message = "  release {version} "

[[repo.release_bump]]
file = 'src\version.h '
pattern = '#define VERSION "{version}"'

[[repo.release_bump]]
file = "VERSION"
pattern = "   "

[[repo]]
path = "lib"
release_commit_message = " "

[settings]
release_commit_message = "bump to {version}"

[[settings.release_bump]]
file = "version.txt"
pattern = "{version}"
"#,
    );
    let def = result.unwrap();
    let (app, lib) = (&def.repos[0], &def.repos[1]);
    assert_eq!(
        app.release_commit_message.as_deref(),
        Some("release {version}")
    );
    assert_eq!(
        app.release_bump,
        [BumpRule {
            file: "src/version.h".to_owned(),
            kind: BumpKind::Line,
            pattern: "#define VERSION \"{version}\"".to_owned(),
            anchors: Vec::new(),
        }]
    );
    assert_eq!(lib.release_commit_message, None);
    assert!(lib.release_bump.is_empty());
    assert_eq!(
        def.settings.release_bump.len(),
        1,
        "the project default stays"
    );
}

#[test]
fn saves_repo_rules_under_their_repo() {
    let dir = tempfile::tempdir().unwrap();
    let (file, location) = shared(dir.path());
    source().save(&location, &sample(dir.path())).unwrap();
    let text = fs::read_to_string(&file).unwrap();
    let repo_rule = text.find("[[repo.release_bump]]").expect(&text);
    let second_repo = text.match_indices("[[repo]]").nth(1).expect(&text).0;
    assert!(repo_rule < second_repo, "{text}");
    assert!(
        text.contains(r#"release_commit_message = "release {version}""#),
        "{text}"
    );
}

#[test]
fn rejects_an_unknown_bump_kind() {
    let (_dir, result) = load_text(
        "version = 1\nname = \"p\"\n\n[[settings.release_bump]]\nfile = \"a\"\nkind = \"sed\"\npattern = \"x\"\n",
    );
    assert!(matches!(result, Err(ProjectError::Invalid { .. })));
}
