//! Setting up the version bump of a repo (issue #142): the lines of its
//! files holding the version, offered as rules for the user to tick, and
//! the changelog section. Nothing here is applied without the user saving
//! it; the release only ever uses saved rules.
//!
//! Pure functions: the release flow searches and reads the files.

use archipel_model::release::{BumpKind, BumpRule};

use super::Version;
use super::bump::{
    anchor_of, bounded_matches, generalize_anchors, substitute_date, substitute_version,
    version_forms,
};

/// A line of a file holding the version, as a rule to tick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetupLine {
    /// The file, `/`-separated.
    pub file: String,
    /// 1-based line number.
    pub line: usize,
    /// The line as written.
    pub text: String,
    /// The line with its version as placeholders.
    pub pattern: String,
    /// The nearest non-blank line above, versions as `*`; `None` at the top
    /// of the file.
    pub anchor: Option<String>,
    /// Ticked at first: the version line of a known manifest.
    pub suggested: bool,
}

/// The file name of `path`.
fn name_of(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// A lock file, rewritten by its tool: never suggested.
#[must_use]
pub fn is_lock_file(path: &str) -> bool {
    let name = name_of(path);
    std::path::Path::new(name)
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("lock"))
        || matches!(
            name,
            "package-lock.json" | "npm-shrinkwrap.json" | "pnpm-lock.yaml" | "go.sum"
        )
}

/// A changelog: its old sections keep their version.
#[must_use]
pub fn is_changelog(path: &str) -> bool {
    let name = name_of(path).to_ascii_uppercase();
    ["CHANGELOG", "CHANGES", "HISTORY", "NEWS", "RELEASE"]
        .iter()
        .any(|p| name.starts_with(p))
}

/// A file whose version line names the package's version.
fn is_manifest(path: &str) -> bool {
    let name = name_of(path);
    matches!(
        name,
        "Cargo.toml"
            | "package.json"
            | "pyproject.toml"
            | "setup.cfg"
            | "setup.py"
            | "pubspec.yaml"
            | "Chart.yaml"
            | "build.gradle"
            | "build.gradle.kts"
            | "gradle.properties"
            | "pom.xml"
            | "manifest.json"
            | "composer.json"
            | "CMakeLists.txt"
            | "meson.build"
            | "Directory.Build.props"
            | "VERSION"
            | "version.txt"
    ) || [".csproj", ".podspec", ".nuspec", ".gemspec", "version.rb"]
        .iter()
        .any(|e| name.ends_with(e))
}

/// The lines of `content` (the file `file`) holding `version`: in full,
/// or with `any_form` also as `{major}_{minor}_{patch}` and
/// `{major}.{minor}`.
#[must_use]
pub fn setup_lines(file: &str, content: &str, version: &Version, any_form: bool) -> Vec<SetupLine> {
    let forms = version_forms(version);
    let forms: Vec<&String> = if any_form {
        forms.iter().map(|(f, _)| f).collect()
    } else {
        forms.iter().take(1).map(|(f, _)| f).collect()
    };
    let lines: Vec<&str> = content.lines().collect();
    let manifest = is_manifest(file) && !is_lock_file(file);
    let mut out = Vec::new();
    for (i, &line) in lines.iter().enumerate() {
        if !forms.iter().any(|f| !bounded_matches(line, f).is_empty()) {
            continue;
        }
        let pattern = substitute_version(line, version);
        if pattern == line {
            continue;
        }
        let anchor = lines[..i]
            .iter()
            .rev()
            .find(|l| !l.trim().is_empty())
            .map(|above| anchor_of(above, version));
        let lower = line.to_ascii_lowercase();
        out.push(SetupLine {
            file: file.to_owned(),
            line: i + 1,
            text: line.to_owned(),
            pattern,
            anchor,
            suggested: manifest && lower.contains("version"),
        });
    }
    out
}

/// The rules of the `lines` ticked: one per file and pattern, its anchors
/// merged (`name = "archipel-*"`); a line at the top of its file makes the
/// rule apply anywhere in it.
#[must_use]
pub fn rules_from_lines<'a>(lines: impl IntoIterator<Item = &'a SetupLine>) -> Vec<BumpRule> {
    let mut found: Vec<(String, String, Option<Vec<String>>)> = Vec::new();
    for l in lines {
        let at = found
            .iter()
            .position(|(f, p, _)| *f == l.file && *p == l.pattern);
        let i = at.unwrap_or_else(|| {
            found.push((l.file.clone(), l.pattern.clone(), Some(Vec::new())));
            found.len() - 1
        });
        match (&l.anchor, &mut found[i].2) {
            (Some(a), Some(list)) if !a.is_empty() => list.push(a.clone()),
            _ => found[i].2 = None,
        }
    }
    found
        .into_iter()
        .map(|(file, pattern, anchors)| BumpRule {
            file,
            kind: BumpKind::Line,
            pattern,
            anchors: anchors.map(generalize_anchors).unwrap_or_default(),
        })
        .collect()
}

/// The default heading of a changelog section.
pub const CHANGELOG_HEADING: &str = "## {version} - {date}";

/// The block rule inserting each release's notes in the changelog `file`
/// (`content`, `None` when it doesn't exist yet): its heading taken from
/// the section of `old` (`## [{version}] - {date}`), else
/// [`CHANGELOG_HEADING`]; inserted above that section (after the line
/// above it), else under the file's `# ` title, else at the top.
#[must_use]
pub fn changelog_rule(file: &str, content: Option<&str>, old: Option<&Version>) -> BumpRule {
    let lines: Vec<&str> = content.map(|c| c.lines().collect()).unwrap_or_default();
    let section = old.and_then(|old| {
        let needle = old.to_string();
        lines.iter().position(|l| {
            l.trim_start().starts_with('#') && !bounded_matches(l, &needle).is_empty()
        })
    });
    let (heading, anchors) = if let (Some(i), Some(old)) = (section, old) {
        {
            let heading = substitute_date(&substitute_version(lines[i].trim_end(), old));
            let above = lines[..i]
                .iter()
                .rev()
                .find(|l| !l.trim().is_empty())
                .map(|a| anchor_of(a, old));
            (heading, above.into_iter().collect())
        }
    } else {
        {
            let title = lines
                .iter()
                .find(|l| !l.trim().is_empty())
                .filter(|l| l.starts_with("# "))
                .map(|l| l.trim().to_owned());
            (CHANGELOG_HEADING.to_owned(), title.into_iter().collect())
        }
    };
    BumpRule {
        file: file.to_owned(),
        kind: BumpKind::Block,
        pattern: format!("{heading}\n\n{{notes}}\n"),
        anchors,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::release::bump::{BumpContext, apply_bump_rules};

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    const CARGO: &str =
        "[package]\nname = \"app\"\nversion = \"0.2.0\"\n\n[dependencies]\nserde = \"0.2.0\"\n";

    #[test]
    fn offers_the_lines_holding_the_version() {
        let lines = setup_lines("Cargo.toml", CARGO, &v("0.2.0"), false);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].line, 3);
        assert_eq!(lines[0].pattern, "version = \"{version}\"");
        assert_eq!(lines[0].anchor.as_deref(), Some("name = \"app\""));
        assert!(lines[0].suggested);
        assert_eq!(lines[1].anchor.as_deref(), Some("[dependencies]"));
        assert!(!lines[1].suggested, "a dependency is not the version");
        let lock = setup_lines("Cargo.lock", CARGO, &v("0.2.0"), false);
        assert!(lock.iter().all(|l| !l.suggested));
        assert!(is_lock_file("web/package-lock.json"));
        assert!(is_changelog("CHANGELOG.md"));
        // Other forms only when asked.
        let ver = "#define V 0_2_0\n#define W 0.2\n";
        assert!(setup_lines("v.h", ver, &v("0.2.0"), false).is_empty());
        let any = setup_lines("v.h", ver, &v("0.2.0"), true);
        assert_eq!(any[0].pattern, "#define V {major}_{minor}_{patch}");
        assert_eq!(any[1].pattern, "#define W {major}.{minor}");
    }

    #[test]
    fn lines_ticked_make_rules_that_bump_only_them() {
        let lines = setup_lines("Cargo.toml", CARGO, &v("0.2.0"), false);
        let rules = rules_from_lines(lines.iter().filter(|l| l.suggested));
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].anchors, ["name = \"app\""]);
        let (old, new) = (v("0.2.0"), v("0.3.0"));
        let cx = BumpContext {
            old: &old,
            new: &new,
            date: "2026-12-02",
            notes: "",
        };
        let applied = apply_bump_rules("Cargo.toml", CARGO, &rules, &cx);
        assert_eq!(
            applied.content,
            CARGO.replacen("version = \"0.2.0\"", "version = \"0.3.0\"", 1)
        );
        // Two crates of one workspace: one rule, anchors merged.
        let two = "name = \"x-app\"\nversion = \"1.0.0\"\nname = \"x-ui\"\nversion = \"1.0.0\"\n";
        let rules = rules_from_lines(&setup_lines("Cargo.toml", two, &v("1.0.0"), false));
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].anchors, ["name = \"x-*\""]);
        // A line at the top of its file applies anywhere.
        let rules = rules_from_lines(&setup_lines("VERSION", "1.0.0\n", &v("1.0.0"), false));
        assert!(rules[0].anchors.is_empty());
    }

    #[test]
    fn the_changelog_section_follows_the_file() {
        let (old, new) = (v("0.2.0"), v("0.3.0"));
        let cx = BumpContext {
            old: &old,
            new: &new,
            date: "2026-12-02",
            notes: "- one",
        };
        let log = "# Changelog\n\nAll changes.\n\n## [0.2.0] - 2026-01-01\n\n- old\n";
        let rule = changelog_rule("CHANGELOG.md", Some(log), Some(&old));
        assert_eq!(rule.pattern, "## [{version}] - {date}\n\n{notes}\n");
        assert_eq!(rule.anchors, ["All changes."]);
        let applied = apply_bump_rules("CHANGELOG.md", log, &[rule], &cx);
        assert_eq!(
            applied.content,
            "# Changelog\n\nAll changes.\n\n## [0.3.0] - 2026-12-02\n\n- one\n\n## [0.2.0] - 2026-01-01\n\n- old\n"
        );
        // No section of the old version: under the title.
        let rule = changelog_rule("CHANGELOG.md", Some("# Changelog\n"), Some(&old));
        assert_eq!(rule.pattern, "## {version} - {date}\n\n{notes}\n");
        assert_eq!(rule.anchors, ["# Changelog"]);
        let rule = changelog_rule("CHANGELOG.md", None, None);
        assert!(rule.anchors.is_empty());
    }
}
