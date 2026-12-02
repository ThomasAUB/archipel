//! Release helpers (issue #142): the next version from the commits since
//! the latest tag, the tag name following the repo's pattern, and the
//! release notes built from those commits.
//!
//! Pure functions: the dialog and the batch action feed them the tags and
//! commit messages they read through the git ports.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::fmt;
use std::sync::LazyLock;

use archipel_model::project::ProjectSettings;
use regex::Regex;

use crate::message::{follows_convention, is_generated, parse_header};

pub mod bump;
pub mod setup;

/// The placeholder of a tag format (`v{version}`).
pub const VERSION_PLACEHOLDER: &str = "{version}";

/// The tag format used when the repo has no version tag yet.
pub const DEFAULT_TAG_FORMAT: &str = "v{version}";

/// The version of a release: `major.minor.patch`, with an optional
/// pre-release (`1.2.0-rc.1`). Build metadata (`+…`) is dropped.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Version {
    /// Incompatible changes.
    pub major: u64,
    /// New features.
    pub minor: u64,
    /// Fixes.
    pub patch: u64,
    /// The pre-release identifiers after `-` (`rc.1`).
    pub pre: Option<String>,
}

impl Version {
    /// A release version.
    #[must_use]
    pub fn new(major: u64, minor: u64, patch: u64) -> Self {
        Self {
            major,
            minor,
            patch,
            pre: None,
        }
    }

    /// Parses a version or a tag holding one: `1.2.3`, `v1.2.3`,
    /// `release-1.2`, `1.2.3-rc.1+build.5`. A missing minor or patch is 0.
    /// The text before the version (the tag's prefix) is ignored; see
    /// [`split_tag`] to keep it.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        split_tag(text).map(|(_, v)| v)
    }

    /// Whether this version is a pre-release (`-rc.1`).
    #[must_use]
    pub fn is_prerelease(&self) -> bool {
        self.pre.is_some()
    }

    /// The version after a `bump`. A pre-release of the version the bump
    /// leads to is released as is (`1.3.0-rc.1` + minor → `1.3.0`).
    #[must_use]
    pub fn bump(&self, bump: Bump) -> Self {
        let release = |major, minor, patch| Self::new(major, minor, patch);
        if self.pre.is_some() {
            let released = match bump {
                Bump::Major => self.minor == 0 && self.patch == 0,
                Bump::Minor => self.patch == 0,
                Bump::Patch => true,
            };
            if released {
                return release(self.major, self.minor, self.patch);
            }
        }
        match bump {
            Bump::Major => release(self.major + 1, 0, 0),
            Bump::Minor => release(self.major, self.minor + 1, 0),
            Bump::Patch => release(self.major, self.minor, self.patch + 1),
        }
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if let Some(pre) = &self.pre {
            write!(f, "-{pre}")?;
        }
        Ok(())
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (&self.pre, &other.pre) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => compare_pre(a, b),
            })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Semver precedence of two pre-releases: identifier by identifier,
/// numbers numerically and below words, a longer list above its prefix.
fn compare_pre(a: &str, b: &str) -> Ordering {
    let mut a = a.split('.');
    let mut b = b.split('.');
    loop {
        match (a.next(), b.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) => {
                let order = match (x.parse::<u64>(), y.parse::<u64>()) {
                    (Ok(x), Ok(y)) => x.cmp(&y),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    (Err(_), Err(_)) => x.cmp(y),
                };
                if order != Ordering::Equal {
                    return order;
                }
            }
        }
    }
}

static TAG_VERSION: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r"^(?P<prefix>.*?)(?P<major>\d+)(?:\.(?P<minor>\d+))?(?:\.(?P<patch>\d+))?(?:-(?P<pre>[0-9A-Za-z.-]+))?(?:\+[0-9A-Za-z.-]+)?$",
    )
    .ok()
});

/// Splits a tag into its prefix and version: `v1.2.3` → (`v`, 1.2.3),
/// `app-2.0` → (`app-`, 2.0.0), `release/v3` → (`release/v`, 3.0.0).
/// `None` when the tag holds no version, or when the version is glued to a
/// word (`build42`): the prefix must be empty, end with a separator, or be a
/// `v` standing alone.
#[must_use]
pub fn split_tag(tag: &str) -> Option<(&str, Version)> {
    let caps = TAG_VERSION.as_ref()?.captures(tag.trim())?;
    let prefix = caps.name("prefix").map_or("", |m| m.as_str());
    let word = prefix
        .strip_suffix(['v', 'V'])
        .unwrap_or(prefix)
        .ends_with(|c: char| c.is_alphanumeric());
    let separated = !prefix.ends_with(|c: char| c.is_alphanumeric() || c == '.');
    if !prefix.is_empty() && !separated && (word || !prefix.ends_with(['v', 'V'])) {
        return None;
    }
    let number = |name| caps.name(name).map_or(Some(0), |m| m.as_str().parse().ok());
    Some((
        prefix,
        Version {
            major: number("major")?,
            minor: number("minor")?,
            patch: number("patch")?,
            pre: caps.name("pre").map(|m| m.as_str().to_owned()),
        },
    ))
}

/// The tag format the repo's past `tags` follow: their most common prefix
/// before the version (`v{version}`, `{version}`, `app-{version}`), the
/// first seen on a tie. [`DEFAULT_TAG_FORMAT`] when no tag holds a version.
#[must_use]
pub fn detect_tag_format<S: AsRef<str>>(tags: &[S]) -> String {
    let mut counts: HashMap<&str, (usize, usize)> = HashMap::new();
    for (i, tag) in tags.iter().enumerate() {
        if let Some((prefix, _)) = split_tag(tag.as_ref()) {
            counts.entry(prefix).or_insert((0, i)).0 += 1;
        }
    }
    counts
        .into_iter()
        .max_by(|(_, (n, i)), (_, (m, j))| n.cmp(m).then(j.cmp(i)))
        .map_or_else(
            || DEFAULT_TAG_FORMAT.to_owned(),
            |(prefix, _)| format!("{prefix}{VERSION_PLACEHOLDER}"),
        )
}

/// The tag of `version` in `format` (`v{version}` → `v1.2.3`). A format
/// without the placeholder gets the version appended.
#[must_use]
pub fn tag_name(version: &Version, format: &str) -> String {
    if format.contains(VERSION_PLACEHOLDER) {
        format.replace(VERSION_PLACEHOLDER, &version.to_string())
    } else {
        format!("{format}{version}")
    }
}

/// The latest release among `tags` that follow `format`: the highest
/// version, pre-releases included. Returns the tag and its version.
#[must_use]
pub fn latest_release<'a, S: AsRef<str>>(
    tags: &'a [S],
    format: &str,
) -> Option<(&'a str, Version)> {
    let prefix = format
        .split_once(VERSION_PLACEHOLDER)
        .map_or(format, |(p, _)| p);
    tags.iter()
        .map(AsRef::as_ref)
        .filter_map(|t| {
            split_tag(t)
                .filter(|(p, _)| *p == prefix)
                .map(|(_, v)| (t, v))
        })
        .max_by(|(_, a), (_, b)| a.cmp(b))
}

/// A version bump.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Bump {
    /// `1.2.3` → `1.2.4`.
    Patch,
    /// `1.2.3` → `1.3.0`.
    Minor,
    /// `1.2.3` → `2.0.0`.
    Major,
}

/// The suggested next release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NextVersion {
    /// The version to release.
    pub version: Version,
    /// The bump that leads to it.
    pub bump: Bump,
    /// Whether it was read from Conventional Commits (else a patch).
    pub conventional: bool,
}

/// The version of a repo's first release.
pub const FIRST_VERSION: Version = Version {
    major: 0,
    minor: 1,
    patch: 0,
    pre: None,
};

/// Whether a commit message announces a breaking change: `!` in its
/// header, or a `BREAKING CHANGE:` / `BREAKING-CHANGE:` footer.
#[must_use]
pub fn is_breaking(message: &str) -> bool {
    parse_header(message).is_some_and(|h| h.breaking)
        || message
            .lines()
            .skip(1)
            .any(|l| l.starts_with("BREAKING CHANGE:") || l.starts_with("BREAKING-CHANGE:"))
}

/// The bump the commit `messages` since the latest tag call for, when the
/// repo follows Conventional Commits with these `types`: `!` or
/// `BREAKING CHANGE:` → major, `feat` → minor, anything else → patch.
/// `None` when the repo doesn't follow the convention.
#[must_use]
pub fn conventional_bump<S: AsRef<str>>(messages: &[S], types: &[String]) -> Option<Bump> {
    let subjects: Vec<&str> = messages
        .iter()
        .map(|m| m.as_ref().lines().next().unwrap_or_default())
        .collect();
    follows_convention(&subjects, types).then(|| commits_bump(messages))
}

/// The bump the commit `messages` of a Conventional Commits repo call for:
/// `!` or `BREAKING CHANGE:` → major, `feat` → minor, anything else →
/// patch.
#[must_use]
pub fn commits_bump<S: AsRef<str>>(messages: &[S]) -> Bump {
    messages
        .iter()
        .map(AsRef::as_ref)
        .filter(|m| !is_generated(m))
        .map(|m| {
            if is_breaking(m) {
                Bump::Major
            } else if parse_header(m).is_some_and(|h| h.kind == "feat") {
                Bump::Minor
            } else {
                Bump::Patch
            }
        })
        .max()
        .unwrap_or(Bump::Patch)
}

/// Suggests the next version after `latest` (`None`: no release yet, the
/// first one is [`FIRST_VERSION`]), from the commit `messages` since it.
/// Before 1.0, a bump goes one level lower (breaking → minor, feature →
/// patch), as is usual for 0.x versions.
#[must_use]
pub fn next_version<S: AsRef<str>>(
    latest: Option<&Version>,
    messages: &[S],
    types: &[String],
) -> NextVersion {
    let subjects: Vec<&str> = messages
        .iter()
        .map(|m| m.as_ref().lines().next().unwrap_or_default())
        .collect();
    suggest_version(latest, messages, follows_convention(&subjects, types))
}

/// [`next_version`] for a repo known to follow Conventional Commits or
/// not (`conventional`), told by more history than the commit `messages`
/// of the release: a release of one or two commits is too few to tell.
#[must_use]
pub fn suggest_version<S: AsRef<str>>(
    latest: Option<&Version>,
    messages: &[S],
    conventional: bool,
) -> NextVersion {
    let mut bump = if conventional {
        commits_bump(messages)
    } else {
        Bump::Patch
    };
    let Some(latest) = latest else {
        return NextVersion {
            version: FIRST_VERSION,
            bump,
            conventional,
        };
    };
    if latest.major == 0 {
        bump = match bump {
            Bump::Major => Bump::Minor,
            Bump::Minor | Bump::Patch => Bump::Patch,
        };
    }
    NextVersion {
        version: latest.bump(bump),
        bump,
        conventional,
    }
}

/// How the forge links issues, pull requests and comparisons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkStyle {
    /// GitHub, Gitea, Forgejo: `/issues/N`, `/compare/A...B`.
    GitHub,
    /// GitLab: `/-/issues/N`, `/-/compare/A...B`.
    GitLab,
}

/// Where the notes link to: the repo's web page and its forge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RepoLinks<'a> {
    /// The repo's web URL (`https://github.com/owner/repo`).
    pub url: &'a str,
    /// The forge's URL layout.
    pub style: LinkStyle,
}

impl RepoLinks<'_> {
    fn base(&self) -> &str {
        self.url.trim_end_matches('/')
    }

    fn issue(&self, number: &str) -> String {
        match self.style {
            LinkStyle::GitHub => format!("{}/issues/{number}", self.base()),
            LinkStyle::GitLab => format!("{}/-/issues/{number}", self.base()),
        }
    }

    fn compare(&self, from: &str, to: &str) -> String {
        match self.style {
            LinkStyle::GitHub => format!("{}/compare/{from}...{to}", self.base()),
            LinkStyle::GitLab => format!("{}/-/compare/{from}...{to}", self.base()),
        }
    }
}

/// What the release notes are built for.
#[derive(Clone, Copy, Debug, Default)]
pub struct NotesOptions<'a> {
    /// Group by Conventional Commits type (else a plain list).
    pub conventional: bool,
    /// Link `#123` references and the comparison.
    pub links: Option<RepoLinks<'a>>,
    /// The latest tag, start of the comparison.
    pub previous_tag: Option<&'a str>,
    /// The tag being released, end of the comparison.
    pub tag: &'a str,
    /// Text above the generated notes (`release_notes_template`).
    pub header: Option<&'a str>,
    /// Text below the generated notes.
    pub footer: Option<&'a str>,
}

/// The sections of conventional notes, in order: title and the types they
/// hold (breaking changes are picked out first, whatever their type).
const SECTIONS: &[(&str, &[&str])] = &[
    ("Features", &["feat"]),
    ("Fixes", &["fix"]),
    ("Performance", &["perf"]),
];

static ISSUE_REF: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(^|[^\w\[&/#])#(\d+)\b").ok());

/// `text` with its `#123` references turned into links.
fn link_refs(text: &str, links: Option<RepoLinks>) -> String {
    match (links, ISSUE_REF.as_ref()) {
        (Some(links), Some(re)) => re
            .replace_all(text, |c: &regex::Captures| {
                format!("{}[#{}]({})", &c[1], &c[2], links.issue(&c[2]))
            })
            .into_owned(),
        _ => text.to_owned(),
    }
}

/// The Markdown release notes of these commit `messages` (newest first):
///
/// * grouped into Breaking changes, Features, Fixes, Performance and Other
///   when `conventional`, a plain list of subjects otherwise,
/// * merges and other generated commits left out,
/// * `#123` linked and the comparison with the previous tag at the end
///   when the repo's links are known,
/// * between the optional header and footer.
#[must_use]
pub fn release_notes<S: AsRef<str>>(messages: &[S], options: &NotesOptions) -> String {
    let link = |text: &str| link_refs(text, options.links);
    let messages: Vec<&str> = messages
        .iter()
        .map(AsRef::as_ref)
        .filter(|m| !is_generated(m))
        .collect();
    let mut blocks: Vec<String> = Vec::new();
    if let Some(header) = options.header.map(str::trim).filter(|h| !h.is_empty()) {
        blocks.push(header.to_owned());
    }
    let section = |title: &str, items: &[String]| {
        let mut s = format!("## {title}\n");
        for item in items {
            s.push_str("\n- ");
            s.push_str(item);
        }
        s
    };
    if options.conventional {
        let mut breaking = Vec::new();
        let mut grouped: Vec<Vec<String>> = vec![Vec::new(); SECTIONS.len()];
        let mut other = Vec::new();
        for m in &messages {
            let subject = m.lines().next().unwrap_or_default().trim();
            let Some(h) = parse_header(m).filter(|h| !h.description.is_empty()) else {
                other.push(link(subject));
                continue;
            };
            let item = match h.scope {
                Some(scope) => link(&format!("**{scope}:** {}", h.description)),
                None => link(h.description),
            };
            if is_breaking(m) {
                breaking.push(item);
            } else if let Some(i) = SECTIONS.iter().position(|(_, t)| t.contains(&h.kind)) {
                grouped[i].push(item);
            } else {
                other.push(item);
            }
        }
        if !breaking.is_empty() {
            blocks.push(section("Breaking changes", &breaking));
        }
        for ((title, _), items) in SECTIONS.iter().zip(&grouped) {
            if !items.is_empty() {
                blocks.push(section(title, items));
            }
        }
        if !other.is_empty() {
            blocks.push(section("Other", &other));
        }
    } else if !messages.is_empty() {
        let mut list = String::new();
        for m in &messages {
            if !list.is_empty() {
                list.push('\n');
            }
            list.push_str("- ");
            list.push_str(&link(m.lines().next().unwrap_or_default().trim()));
        }
        blocks.push(list);
    }
    if let (Some(links), Some(previous)) = (options.links, options.previous_tag) {
        blocks.push(format!(
            "**Full changelog:** [{previous}...{tag}]({url})",
            tag = options.tag,
            url = links.compare(previous, options.tag),
        ));
    }
    if let Some(footer) = options.footer.map(str::trim).filter(|f| !f.is_empty()) {
        blocks.push(footer.to_owned());
    }
    let mut notes = blocks.join("\n\n");
    notes.push('\n');
    notes
}

/// The placeholder of the notes in `release_notes_template`.
pub const NOTES_PLACEHOLDER: &str = "{notes}";

/// The bump commit message when the project has none learned.
pub const DEFAULT_COMMIT_MESSAGE: &str = "Bump version to {version}";

/// The tag format of a repo: the project's `release_tag_format`, else the
/// one its past `tags` follow ([`detect_tag_format`]).
#[must_use]
pub fn tag_format<S: AsRef<str>>(settings: &ProjectSettings, tags: &[S]) -> String {
    settings
        .release_tag_format
        .clone()
        .unwrap_or_else(|| detect_tag_format(tags))
}

/// The header and footer of the project's `release_notes_template`: the
/// text before and after `{notes}` (all of it is a header without one).
#[must_use]
pub fn notes_frame(settings: &ProjectSettings) -> (Option<&str>, Option<&str>) {
    let Some(template) = settings.release_notes_template.as_deref() else {
        return (None, None);
    };
    let (header, footer) = template
        .split_once(NOTES_PLACEHOLDER)
        .unwrap_or((template, ""));
    let text = |s: &str| !s.trim().is_empty();
    (
        text(header).then_some(header),
        text(footer).then_some(footer),
    )
}

/// The message of the bump commit releasing `version`.
#[must_use]
pub fn commit_message(settings: &ProjectSettings, version: &Version) -> String {
    settings
        .release_commit_message
        .as_deref()
        .unwrap_or(DEFAULT_COMMIT_MESSAGE)
        .replace(VERSION_PLACEHOLDER, &version.to_string())
}

/// The forge release of `tag`: titled by the tag, a draft when the
/// project says so, a pre-release for a pre-release version.
#[must_use]
pub fn forge_release_draft(
    settings: &ProjectSettings,
    version: &Version,
    tag: &str,
    notes: &str,
) -> archipel_model::forge::ReleaseDraft {
    archipel_model::forge::ReleaseDraft {
        tag: tag.to_owned(),
        name: tag.to_owned(),
        notes: notes.to_owned(),
        draft: settings.release_draft,
        prerelease: version.is_prerelease(),
    }
}

/// `YYYY-MM-DD` of `time` (UTC), for `{date}` in bump rules.
#[must_use]
pub fn iso_date(time: archipel_model::Timestamp) -> String {
    jiff::Timestamp::from_second(time.0).map_or_else(
        |_| "1970-01-01".to_owned(),
        |t| t.to_zoned(jiff::tz::TimeZone::UTC).date().to_string(),
    )
}

/// The unreleased commits a `git describe --tags` output tells
/// (`v1.2.0-5-gabc1234`): the release tag and the count after it. `None`
/// when `HEAD` is the release itself or the tag is not a version.
#[must_use]
pub fn unreleased_since(describe: &str) -> Option<(&str, u32)> {
    let mut parts = describe.trim().rsplitn(3, '-');
    let hash = parts.next()?;
    let count = parts.next()?.parse().ok()?;
    let tag = parts.next()?;
    (hash.starts_with('g') && count > 0 && split_tag(tag).is_some()).then_some((tag, count))
}

#[cfg(test)]
mod tests;
