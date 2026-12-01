use super::*;
use crate::message::DEFAULT_TYPES;

fn types() -> Vec<String> {
    DEFAULT_TYPES.iter().map(|&t| t.to_owned()).collect()
}

fn v(text: &str) -> Version {
    Version::parse(text).unwrap()
}

#[test]
fn parses_versions_and_tags() {
    assert_eq!(v("1.2.3"), Version::new(1, 2, 3));
    assert_eq!(v("v0.14.0"), Version::new(0, 14, 0));
    assert_eq!(v("2.0"), Version::new(2, 0, 0));
    assert_eq!(v("3"), Version::new(3, 0, 0));
    let rc = v("1.2.0-rc.1+build.5");
    assert_eq!(rc.pre.as_deref(), Some("rc.1"));
    assert_eq!(rc.to_string(), "1.2.0-rc.1");
    assert_eq!(
        split_tag("app-2.1.0"),
        Some(("app-", Version::new(2, 1, 0)))
    );
    assert_eq!(split_tag("release/1.0.0").map(|t| t.0), Some("release/"));
    assert_eq!(Version::parse("nightly"), None);
    assert_eq!(Version::parse("1.2.x"), None);
    assert_eq!(Version::parse("build42"), None);
    assert_eq!(Version::parse("dev3"), None);
    assert_eq!(
        split_tag("release/v3"),
        Some(("release/v", Version::new(3, 0, 0)))
    );
}

#[test]
fn orders_by_semver_precedence() {
    let mut list = [
        "1.0.0",
        "1.0.0-rc.1",
        "1.0.0-alpha",
        "1.0.0-alpha.1",
        "1.0.0-alpha.beta",
        "1.0.0-beta.11",
        "1.0.0-beta.2",
        "0.9.12",
    ]
    .map(v);
    list.sort();
    let sorted: Vec<String> = list.iter().map(ToString::to_string).collect();
    assert_eq!(
        sorted,
        [
            "0.9.12",
            "1.0.0-alpha",
            "1.0.0-alpha.1",
            "1.0.0-alpha.beta",
            "1.0.0-beta.2",
            "1.0.0-beta.11",
            "1.0.0-rc.1",
            "1.0.0",
        ]
    );
}

#[test]
fn bumps_and_releases_prereleases() {
    let base = v("1.2.3");
    assert_eq!(base.bump(Bump::Patch), v("1.2.4"));
    assert_eq!(base.bump(Bump::Minor), v("1.3.0"));
    assert_eq!(base.bump(Bump::Major), v("2.0.0"));
    // A pre-release is released as is when the bump leads to it.
    assert_eq!(v("1.3.0-rc.1").bump(Bump::Minor), v("1.3.0"));
    assert_eq!(v("1.3.0-rc.1").bump(Bump::Patch), v("1.3.0"));
    assert_eq!(v("2.0.0-beta").bump(Bump::Major), v("2.0.0"));
    // …and bumped past when it doesn't.
    assert_eq!(v("1.3.1-rc.1").bump(Bump::Minor), v("1.4.0"));
    assert_eq!(v("1.3.0-rc.1").bump(Bump::Major), v("2.0.0"));
}

#[test]
fn detects_the_tag_format() {
    assert_eq!(
        detect_tag_format(&["v0.13.1", "v0.14.0", "nightly"]),
        "v{version}"
    );
    assert_eq!(detect_tag_format(&["1.0.0", "1.1.0", "v0.9"]), "{version}");
    assert_eq!(detect_tag_format(&["app-1.0", "app-1.1"]), "app-{version}");
    // A tie goes to the first tag seen.
    assert_eq!(detect_tag_format(&["2.0.0", "v1.0.0"]), "{version}");
    assert_eq!(detect_tag_format::<&str>(&[]), DEFAULT_TAG_FORMAT);
    assert_eq!(
        detect_tag_format(&["nightly", "stable"]),
        DEFAULT_TAG_FORMAT
    );
}

#[test]
fn names_tags() {
    let version = v("1.4.0");
    assert_eq!(tag_name(&version, "v{version}"), "v1.4.0");
    assert_eq!(tag_name(&version, "{version}"), "1.4.0");
    assert_eq!(tag_name(&version, "app-{version}-final"), "app-1.4.0-final");
    assert_eq!(tag_name(&version, "release-"), "release-1.4.0");
}

#[test]
fn finds_the_latest_release_in_the_format() {
    let tags = ["v0.9.0", "v0.10.0", "v0.10.0-rc.1", "1.5.0", "nightly"];
    assert_eq!(
        latest_release(&tags, "v{version}"),
        Some(("v0.10.0", v("0.10.0")))
    );
    assert_eq!(
        latest_release(&tags, "{version}"),
        Some(("1.5.0", v("1.5.0")))
    );
    assert_eq!(latest_release(&tags, "app-{version}"), None);
}

#[test]
fn reads_the_bump_from_conventional_commits() {
    let t = types();
    assert_eq!(
        conventional_bump(&["fix: a", "docs: b", "chore: c"], &t),
        Some(Bump::Patch)
    );
    assert_eq!(
        conventional_bump(&["fix: a", "feat(ui): b", "chore: c"], &t),
        Some(Bump::Minor)
    );
    assert_eq!(
        conventional_bump(&["fix: a", "feat!: b", "chore: c"], &t),
        Some(Bump::Major)
    );
    assert_eq!(
        conventional_bump(
            &[
                "fix: a",
                "refactor: b\n\nBREAKING CHANGE: drops the old API",
                "chore: c"
            ],
            &t
        ),
        Some(Bump::Major)
    );
    // Not the convention: no suggestion from it.
    assert_eq!(
        conventional_bump(&["Add a thing", "Fix it", "feat: c"], &t),
        None
    );
}

#[test]
fn breaking_footer_must_start_a_line_of_the_body() {
    assert!(is_breaking("feat!: x"));
    assert!(is_breaking("feat: x\n\nBREAKING-CHANGE: y"));
    assert!(!is_breaking(
        "feat: mention BREAKING CHANGE: in the subject"
    ));
    assert!(!is_breaking("feat: x\n\nno BREAKING CHANGE: here"));
}

#[test]
fn suggests_the_next_version() {
    let t = types();
    let feat = ["feat: a", "fix: b", "fix: c"];
    let next = next_version(Some(&v("1.2.3")), &feat, &t);
    assert_eq!(next.version, v("1.3.0"));
    assert_eq!(next.bump, Bump::Minor);
    assert!(next.conventional);

    // Before 1.0 a bump goes one level lower.
    let breaking = ["feat!: a", "fix: b", "fix: c"];
    assert_eq!(
        next_version(Some(&v("0.14.0")), &breaking, &t).version,
        v("0.15.0")
    );
    assert_eq!(
        next_version(Some(&v("0.14.0")), &feat, &t).version,
        v("0.14.1")
    );

    // Without the convention: a patch.
    let plain = ["Add a thing", "Group branches by folder", "Fix a crash"];
    let next = next_version(Some(&v("0.15.0")), &plain, &t);
    assert_eq!((next.version, next.conventional), (v("0.15.1"), false));

    // No release yet.
    assert_eq!(next_version(None, &plain, &t).version, FIRST_VERSION);
}

#[test]
fn groups_conventional_notes() {
    let messages = [
        "feat(ui): release dialog (#142)",
        "fix: crash on empty repo\n\nCloses #7",
        "Merge branch 'main' into topic",
        "perf: faster graph",
        "refactor!: drop the old config\n\nBREAKING CHANGE: `foo` is gone",
        "docs: README",
        "Bump version to 0.15.0",
    ];
    let notes = release_notes(
        &messages,
        &NotesOptions {
            conventional: true,
            links: Some(RepoLinks {
                url: "https://github.com/o/r/",
                style: LinkStyle::GitHub,
            }),
            previous_tag: Some("v0.14.0"),
            tag: "v0.15.0",
            header: None,
            footer: Some("Thanks!"),
        },
    );
    assert_eq!(
        notes,
        "## Breaking changes\n\n- drop the old config\n\n\
         ## Features\n\n- **ui:** release dialog ([#142](https://github.com/o/r/issues/142))\n\n\
         ## Fixes\n\n- crash on empty repo\n\n\
         ## Performance\n\n- faster graph\n\n\
         ## Other\n\n- README\n- Bump version to 0.15.0\n\n\
         **Full changelog:** [v0.14.0...v0.15.0](https://github.com/o/r/compare/v0.14.0...v0.15.0)\n\n\
         Thanks!\n"
    );
}

#[test]
fn lists_plain_notes_with_gitlab_links() {
    let notes = release_notes(
        &[
            "Fix #3 in the parser",
            "Add [#4](https://x) as is",
            "Group branches",
        ],
        &NotesOptions {
            links: Some(RepoLinks {
                url: "https://gitlab.com/g/p",
                style: LinkStyle::GitLab,
            }),
            previous_tag: Some("1.0.0"),
            tag: "1.0.1",
            header: Some("Release 1.0.1"),
            ..NotesOptions::default()
        },
    );
    assert_eq!(
        notes,
        "Release 1.0.1\n\n\
         - Fix [#3](https://gitlab.com/g/p/-/issues/3) in the parser\n\
         - Add [#4](https://x) as is\n\
         - Group branches\n\n\
         **Full changelog:** [1.0.0...1.0.1](https://gitlab.com/g/p/-/compare/1.0.0...1.0.1)\n"
    );
}

#[test]
fn notes_without_links_or_previous_tag() {
    let notes = release_notes(
        &["fix: #12 stays text"],
        &NotesOptions {
            conventional: true,
            tag: "v0.1.0",
            ..NotesOptions::default()
        },
    );
    assert_eq!(notes, "## Fixes\n\n- #12 stays text\n");
}

#[test]
fn reads_the_release_settings() {
    use archipel_model::project::ProjectSettings;

    let mut settings = ProjectSettings::default();
    assert_eq!(tag_format(&settings, &["1.0.0", "1.1.0"]), "{version}");
    assert_eq!(notes_frame(&settings), (None, None));
    assert_eq!(
        commit_message(&settings, &v("1.2.0")),
        "Bump version to 1.2.0"
    );

    settings.release_tag_format = Some("app-{version}".into());
    settings.release_notes_template = Some("Hello\n\n{notes}\n\nBye".into());
    settings.release_commit_message = Some("chore(release): {version}".into());
    assert_eq!(tag_format(&settings, &["1.0.0"]), "app-{version}");
    assert_eq!(notes_frame(&settings), (Some("Hello\n\n"), Some("\n\nBye")));
    assert_eq!(
        commit_message(&settings, &v("1.2.0")),
        "chore(release): 1.2.0"
    );

    settings.release_notes_template = Some("Header only".into());
    assert_eq!(notes_frame(&settings), (Some("Header only"), None));
    settings.release_notes_template = Some("{notes}\nFooter".into());
    assert_eq!(notes_frame(&settings), (None, Some("\nFooter")));
}

#[test]
fn the_forge_release_follows_the_settings_and_version() {
    use archipel_model::project::ProjectSettings;

    let mut settings = ProjectSettings::default();
    let draft = forge_release_draft(&settings, &v("1.2.0"), "v1.2.0", "notes");
    assert_eq!(
        (draft.name.as_str(), draft.draft, draft.prerelease),
        ("v1.2.0", false, false)
    );
    settings.release_draft = true;
    let draft = forge_release_draft(&settings, &v("2.0.0-rc.1"), "v2.0.0-rc.1", "notes");
    assert!(draft.draft && draft.prerelease);
    assert_eq!(draft.notes, "notes");
}

#[test]
fn dates_and_unreleased_counts() {
    use archipel_model::Timestamp;

    assert_eq!(iso_date(Timestamp(0)), "1970-01-01");
    assert_eq!(iso_date(Timestamp(1_796_083_200)), "2026-12-01");
    assert_eq!(iso_date(Timestamp(951_782_400)), "2000-02-29");
    assert_eq!(unreleased_since("v1.2.0-5-gabc1234"), Some(("v1.2.0", 5)));
    assert_eq!(
        unreleased_since("app-v2-1.0.0-12-g0f0f0f0"),
        Some(("app-v2-1.0.0", 12))
    );
    assert_eq!(unreleased_since("v1.2.0"), None);
    assert_eq!(unreleased_since("nightly-3-gabc"), None);
}

#[test]
fn a_short_release_of_a_conventional_repo_still_bumps_by_type() {
    // One commit is too few to tell the convention: the repo's history did.
    let next = suggest_version(Some(&v("1.2.3")), &["feat: one thing"], true);
    assert_eq!((next.version, next.bump), (v("1.3.0"), Bump::Minor));
    assert!(next.conventional);
    let next = suggest_version(Some(&v("1.2.3")), &["feat: one thing"], false);
    assert_eq!(next.version, v("1.2.4"));
    assert_eq!(commits_bump(&["fix: a", "feat!: b"]), Bump::Major);
}
