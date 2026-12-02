use archipel_model::changes::ChangeKind;
use archipel_model::diff::{DiffLine, Hunk};

use super::*;

fn v(text: &str) -> Version {
    Version::parse(text).unwrap()
}

/// Parses a `git show` unified diff into file diffs.
fn parse_diff(text: &str) -> Vec<FileDiff> {
    let mut files: Vec<FileDiff> = Vec::new();
    let (mut old_no, mut new_no) = (0, 0);
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("diff --git a/") {
            let path = rest.split(" b/").next().unwrap().to_owned();
            files.push(FileDiff {
                old_path: Some(path.clone()),
                new_path: Some(path),
                kind: ChangeKind::Modified,
                binary: false,
                hunks: Vec::new(),
                truncated: false,
            });
        } else if let Some(rest) = line.strip_prefix("@@ -") {
            let nums: Vec<u32> = rest
                .split(|c: char| !c.is_ascii_digit())
                .filter(|s| !s.is_empty())
                .take(4)
                .map(|s| s.parse().unwrap())
                .collect();
            (old_no, new_no) = (nums[0], nums[2]);
            files.last_mut().unwrap().hunks.push(Hunk {
                old_start: nums[0],
                old_lines: nums[1],
                new_start: nums[2],
                new_lines: nums[3],
                header: String::new(),
                lines: Vec::new(),
            });
        } else if let Some(hunk) = files.last_mut().and_then(|f| f.hunks.last_mut()) {
            let (origin, content) = match line.chars().next() {
                Some('+') => (LineOrigin::Added, &line[1..]),
                Some('-') => (LineOrigin::Removed, &line[1..]),
                Some(' ') => (LineOrigin::Context, &line[1..]),
                None => (LineOrigin::Context, ""),
                _ => continue,
            };
            let old_lineno = (origin != LineOrigin::Added).then(|| {
                old_no += 1;
                old_no - 1
            });
            let new_lineno = (origin != LineOrigin::Removed).then(|| {
                new_no += 1;
                new_no - 1
            });
            hunk.lines.push(DiffLine {
                origin,
                content: content.to_owned(),
                old_lineno,
                new_lineno,
                no_newline_at_eof: false,
            });
        }
    }
    files
}

const D224256: &str = include_str!("../fixtures/d224256.diff");

fn cx<'a>(old: &'a Version, new: &'a Version) -> BumpContext<'a> {
    BumpContext {
        old,
        new,
        date: "2026-12-01",
        notes: "- one\n- two",
    }
}

#[test]
fn learns_the_cargo_bump_of_d224256() {
    let learned = learn_bump_rules(&parse_diff(D224256), &v("0.13.1"), &v("0.14.0"));
    assert_eq!(learned.unmatched, []);
    assert_eq!(
        learned.rules,
        [
            BumpRule {
                file: "Cargo.lock".into(),
                kind: BumpKind::Line,
                pattern: "version = \"{version}\"".into(),
                anchors: vec!["name = \"archipel-*\"".into(), "name = \"xtask\"".into()],
            },
            BumpRule {
                file: "Cargo.toml".into(),
                kind: BumpKind::Line,
                pattern: "version = \"{version}\"".into(),
                anchors: vec!["[workspace.package]".into()],
            },
        ]
    );
}

const LOCK: &str = "\
[[package]]
name = \"archipel-app\"
version = \"0.14.0\"

[[package]]
name = \"archipel-new\"
version = \"0.14.0\"

[[package]]
name = \"kurbo\"
version = \"0.14.0\"

[[package]]
name = \"xtask\"
version = \"0.14.0\"
";

#[test]
fn applies_the_learned_rules_to_a_later_release() {
    let learned = learn_bump_rules(&parse_diff(D224256), &v("0.13.1"), &v("0.14.0"));
    let (old, new) = (v("0.14.0"), v("0.15.0"));
    let applied = apply_bump_rules("Cargo.lock", LOCK, &learned.rules, &cx(&old, &new));
    // archipel-new came after the template; kurbo is third-party.
    assert_eq!(applied.changes, 3);
    assert_eq!(
        applied.content,
        LOCK.replacen("0.14.0", "0.15.0", 2).replace(
            "xtask\"\nversion = \"0.14.0\"",
            "xtask\"\nversion = \"0.15.0\""
        )
    );
    assert!(applied.content.contains("kurbo\"\nversion = \"0.14.0\""));

    let toml = "[workspace]\nmembers = []\n\n[workspace.package]\nversion = \"0.14.0\"\n\n[dependencies]\nfoo = { version = \"0.14.0\" }\n";
    let applied = apply_bump_rules("Cargo.toml", toml, &learned.rules, &cx(&old, &new));
    assert_eq!(applied.changes, 1);
    assert_eq!(applied.content, toml.replacen("0.14.0", "0.15.0", 1));
}

#[test]
fn keeps_crlf_line_endings() {
    let rules = [BumpRule {
        file: "a.txt".into(),
        kind: BumpKind::Line,
        pattern: "v{version}".into(),
        anchors: Vec::new(),
    }];
    let (old, new) = (v("1.0.0"), v("1.1.0"));
    let applied = apply_bump_rules("a.txt", "x\r\nv1.0.0\r\n", &rules, &cx(&old, &new));
    assert_eq!(applied.content, "x\r\nv1.1.0\r\n");
}

const NPM_ANDROID: &str = r#"diff --git a/package.json b/package.json
--- a/package.json
+++ b/package.json
@@ -1,4 +1,4 @@
 {
   "name": "app",
-  "version": "1.2.3",
+  "version": "1.3.0",
   "private": true
diff --git a/app/build.gradle b/app/build.gradle
--- a/app/build.gradle
+++ b/app/build.gradle
@@ -8,8 +8,8 @@ android {
     defaultConfig {
         applicationId "com.example.app"
-        versionCode 41
-        versionName "1.2"
+        versionCode 42
+        versionName "1.3"
     }
diff --git a/src/version.h b/src/version.h
--- a/src/version.h
+++ b/src/version.h
@@ -1,3 +1,3 @@
 #pragma once
-#define APP_VERSION_1_2_3
-#define BUILT "2026-01-02"
+#define APP_VERSION_1_3_0
+#define BUILT "2026-02-03"
diff --git a/README.md b/README.md
--- a/README.md
+++ b/README.md
@@ -1,3 +1,3 @@
 # App
-Some old text
+Some new text
"#;

#[test]
fn learns_forms_counters_and_dates() {
    let learned = learn_bump_rules(&parse_diff(NPM_ANDROID), &v("1.2.3"), &v("1.3.0"));
    let patterns: Vec<(&str, &str, Vec<&str>)> = learned
        .rules
        .iter()
        .map(|r| {
            (
                r.file.as_str(),
                r.pattern.as_str(),
                r.anchors.iter().map(String::as_str).collect(),
            )
        })
        .collect();
    assert_eq!(
        patterns,
        [
            (
                "package.json",
                r#"  "version": "{version}","#,
                vec![r#""name": "app","#]
            ),
            (
                "app/build.gradle",
                "        versionCode {counter}",
                vec![r#"applicationId "com.example.app""#]
            ),
            (
                "app/build.gradle",
                r#"        versionName "{major}.{minor}""#,
                vec![r#"applicationId "com.example.app""#]
            ),
            (
                "src/version.h",
                "#define APP_VERSION_{major}_{minor}_{patch}",
                vec!["#pragma once"]
            ),
            (
                "src/version.h",
                r#"#define BUILT "{date}""#,
                vec!["#pragma once"]
            ),
        ]
    );
    assert_eq!(
        learned.unmatched,
        [Unmatched {
            file: "README.md".into(),
            removed: vec!["Some old text".into()],
            added: vec!["Some new text".into()],
        }]
    );
}

#[test]
fn bumps_counters_dates_and_short_forms() {
    let learned = learn_bump_rules(&parse_diff(NPM_ANDROID), &v("1.2.3"), &v("1.3.0"));
    let (old, new) = (v("1.3.0"), v("1.4.0"));
    let gradle = "    defaultConfig {\n        applicationId \"com.example.app\"\n        versionCode 42\n        versionName \"1.3\"\n    }\n";
    let applied = apply_bump_rules("app/build.gradle", gradle, &learned.rules, &cx(&old, &new));
    // versionName is anchored past the versionCode line, rewritten too.
    assert_eq!(
        applied.content,
        "    defaultConfig {\n        applicationId \"com.example.app\"\n        versionCode 43\n        versionName \"1.4\"\n    }\n"
    );
    let header = "#pragma once\n#define APP_VERSION_1_3_0\n#define BUILT \"2026-02-03\"\n";
    let applied = apply_bump_rules("src/version.h", header, &learned.rules, &cx(&old, &new));
    assert_eq!(
        applied.content,
        "#pragma once\n#define APP_VERSION_1_4_0\n#define BUILT \"2026-12-01\"\n"
    );
}

const CHANGELOG: &str = "diff --git a/CHANGELOG.md b/CHANGELOG.md
--- a/CHANGELOG.md
+++ b/CHANGELOG.md
@@ -1,5 +1,11 @@
 # Changelog

+## [0.14.0] - 2026-11-30
+
+- Group branches by folder
+- Faster graph
+
 ## [0.13.1] - 2026-11-02

 - Fix a crash
";

#[test]
fn learns_and_inserts_a_changelog_block() {
    let learned = learn_bump_rules(&parse_diff(CHANGELOG), &v("0.13.1"), &v("0.14.0"));
    assert_eq!(
        learned.rules,
        [BumpRule {
            file: "CHANGELOG.md".into(),
            kind: BumpKind::Block,
            pattern: "## [{version}] - {date}\n\n{notes}\n".into(),
            anchors: vec!["# Changelog".into()],
        }]
    );
    let (old, new) = (v("0.14.0"), v("0.15.0"));
    let file = "# Changelog\n\n## [0.14.0] - 2026-11-30\n\n- Older\n";
    let applied = apply_bump_rules("CHANGELOG.md", file, &learned.rules, &cx(&old, &new));
    assert_eq!(
        applied.content,
        "# Changelog\n\n## [0.15.0] - 2026-12-01\n\n- one\n- two\n\n## [0.14.0] - 2026-11-30\n\n- Older\n"
    );
    // Applying again doesn't insert it twice.
    let again = apply_bump_rules(
        "CHANGELOG.md",
        &applied.content,
        &learned.rules,
        &cx(&old, &new),
    );
    assert_eq!(again.changes, 0);
}

#[test]
fn learns_from_every_commit_of_a_release() {
    let bump = parse_diff(D224256);
    let feature = parse_diff(
        "diff --git a/README.md b/README.md
@@ -1,1 +1,1 @@
-a
+b
",
    );
    let changelog = parse_diff(
        "diff --git a/version.txt b/version.txt
@@ -1,1 +1,1 @@
-0.13.1
+0.14.0
",
    );
    let (old, new) = (v("0.13.1"), v("0.14.0"));
    let alone = learn_bump_rules(&bump, &old, &new);
    // Newest first: the version file bumped apart, a feature, the manifests.
    let (learned, used) = learn_from_commits(
        [changelog.as_slice(), feature.as_slice(), bump.as_slice()],
        &old,
        &new,
    );
    assert_eq!(used, [0, 2]);
    assert_eq!(learned.rules.len(), alone.rules.len() + 1);
    assert_eq!(learned.rules[0].file, "version.txt");
    assert_eq!(learned.rules[0].pattern, "{version}");
    // A file written again by an older commit is taken from the newest.
    let (twice, used) = learn_from_commits([bump.as_slice(), bump.as_slice()], &old, &new);
    assert_eq!(used, [0]);
    assert_eq!(twice.rules, alone.rules);
    let (none, used) = learn_from_commits([feature.as_slice()], &old, &new);
    assert!(none.rules.is_empty() && used.is_empty());
}

#[test]
fn message_template_and_render() {
    let pattern = message_template("Bump version to 0.14.0\n", &v("0.14.0"));
    assert_eq!(pattern, "Bump version to {version}");
    let (old, new) = (v("0.14.0"), v("0.15.0"));
    assert_eq!(
        render(&pattern, &cx(&old, &new), None),
        "Bump version to 0.15.0"
    );
    // Unknown braces stay literal.
    assert_eq!(render("{ {name} }", &cx(&old, &new), None), "{ {name} }");
}

#[test]
fn reports_leftovers_in_files_no_rule_covers() {
    let rules = [BumpRule {
        file: "Cargo.toml".into(),
        kind: BumpKind::Line,
        pattern: "version = \"{version}\"".into(),
        anchors: Vec::new(),
    }];
    let old = v("0.14.0");
    let readme = "Install 0.14.0\nNot 10.14.0 nor 0.14.01 nor 0.14.0.1\n";
    assert_eq!(
        leftover_versions("README.md", readme, &rules, &old),
        [Leftover {
            line: 1,
            text: "Install 0.14.0".into()
        }]
    );
    assert_eq!(leftover_versions("Cargo.toml", readme, &rules, &old), []);
}

#[test]
fn bounded_versions_and_globs() {
    assert_eq!(
        substitute_version("v0.13.1 10.13.1 0.13.10", &v("0.13.1")),
        "v{version} 10.13.1 0.13.10"
    );
    assert!(glob_match(
        "name = \"archipel-*\"",
        "name = \"archipel-ui\""
    ));
    assert!(!glob_match("name = \"archipel-*\"", "name = \"kurbo\""));
    assert!(glob_match("a*b*c", "a-b-c"));
    assert!(!glob_match("ab*ba", "aba"));
    assert_eq!(
        generalize_anchors(vec![
            "name = \"foo-b\"".into(),
            "name = \"bar\"".into(),
            "name = \"foo-a\"".into(),
        ]),
        ["name = \"bar\"", "name = \"foo-*\""]
    );
}

#[test]
fn bump_edits_change_each_file_once() {
    let rule = |file: &str, pattern: &str| BumpRule {
        file: file.into(),
        kind: BumpKind::Line,
        pattern: pattern.into(),
        anchors: Vec::new(),
    };
    let rules = [
        rule("Cargo.toml", "version = \"{version}\""),
        rule("Cargo.toml", "# v{version}"),
        rule("done.txt", "{version}"),
        rule("gone.txt", "{version}"),
        rule("bin.dat", "{version}"),
    ];
    let (old, new) = (v("1.2.3"), v("1.3.0"));
    let edits = bump_edits(&rules, &cx(&old, &new), |file| match file {
        "Cargo.toml" => Some(b"# v1.2.3\r\nversion = \"1.2.3\"\r\n".to_vec()),
        "done.txt" => Some(b"1.3.0\n".to_vec()),
        "bin.dat" => Some(vec![0xff, 0xfe]),
        _ => None,
    });
    assert_eq!(edits.edits.len(), 1);
    assert_eq!(edits.edits[0].path, "Cargo.toml");
    assert_eq!(
        String::from_utf8(edits.edits[0].contents.clone()).unwrap(),
        "# v1.3.0\r\nversion = \"1.3.0\"\r\n"
    );
    assert_eq!(
        edits.edits[0].expected,
        b"# v1.2.3\r\nversion = \"1.2.3\"\r\n"
    );
    assert_eq!(edits.unchanged, ["done.txt"]);
    assert_eq!(edits.unreadable, ["gone.txt", "bin.dat"]);
}

#[test]
fn bumps_say_which_lines_they_change() {
    let rules = [
        BumpRule {
            file: "CHANGELOG.md".into(),
            kind: BumpKind::Block,
            pattern: "## {version}\n".into(),
            anchors: vec!["# Changelog".into()],
        },
        BumpRule {
            file: "CHANGELOG.md".into(),
            kind: BumpKind::Line,
            pattern: "Latest: {version}".into(),
            anchors: Vec::new(),
        },
    ];
    let (old, new) = (v("1.2.3"), v("1.3.0"));
    let text = "# Changelog\n\nLatest: 1.2.3\n\n## 1.2.3\n";
    let applied = apply_bump_rules("CHANGELOG.md", text, &rules, &cx(&old, &new));
    assert_eq!(
        applied.content,
        "# Changelog\n\n## 1.3.0\n\nLatest: 1.3.0\n\n## 1.2.3\n"
    );
    let lines: Vec<(usize, Option<&str>, &str)> = applied
        .lines
        .iter()
        .map(|c| (c.line, c.old.as_deref(), c.new.as_str()))
        .collect();
    assert_eq!(
        lines,
        [
            (3, None, "## 1.3.0"),
            (4, None, ""),
            (5, Some("Latest: 1.2.3"), "Latest: 1.3.0"),
        ]
    );
}

#[test]
fn finds_the_release_of_a_template_commit() {
    let diff = parse_diff(D224256);
    let found = template_versions(&diff, "Bump version to 0.14.0");
    assert_eq!(found, Some((v("0.13.1"), v("0.14.0"))));
    assert_eq!(
        template_versions(&diff[..0], "Bump version to 0.14.0"),
        None
    );
}

#[test]
fn leftover_hits_skip_files_with_rules() {
    let rules = [BumpRule {
        file: "Cargo.toml".into(),
        kind: BumpKind::Line,
        pattern: "version = \"{version}\"".into(),
        anchors: Vec::new(),
    }];
    let hits = vec![
        ("Cargo.toml".to_owned(), 3, "version = \"1.2.3\"".to_owned()),
        ("README.md".to_owned(), 7, "Install 1.2.3 now".to_owned()),
        ("README.md".to_owned(), 9, "Needs 11.2.3".to_owned()),
    ];
    let left = leftover_hits(&hits, &rules, &v("1.2.3"), 10);
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].0, "README.md");
    assert_eq!(left[0].1.line, 7);
}
