//! Commit message helpers: ticket prefixes and templates (spec §4), and
//! the Conventional Commits helper of the staging panel (spec §5).
//!
//! Extension points: [`TicketPrefixExtractor`] and [`MessageTemplate`]; the
//! project settings choose the built-ins, a fork can add its own.

use std::fmt;

use archipel_model::project::{ConventionalCommits, MessageTemplateDef, ProjectSettings};
use regex::Regex;

/// Finds the ticket reference to prefix commit messages with.
pub trait TicketPrefixExtractor: Send + Sync {
    /// The ticket for a commit on `branch` (`None` when there is none).
    fn ticket(&self, branch: Option<&str>) -> Option<String>;
}

/// Always the same ticket (project setting `ticket_prefix`).
pub struct FixedTicket(pub String);

impl TicketPrefixExtractor for FixedTicket {
    fn ticket(&self, _branch: Option<&str>) -> Option<String> {
        Some(self.0.clone())
    }
}

/// The first match of a regex in the branch name (`ticket_from_branch`),
/// e.g. `[A-Z]+-\d+` turns `feature/JIRA-123-login` into `JIRA-123`.
pub struct BranchTicket(Regex);

impl BranchTicket {
    /// Compiles the pattern.
    pub fn new(pattern: &str) -> Result<Self, regex::Error> {
        Regex::new(pattern).map(Self)
    }
}

impl TicketPrefixExtractor for BranchTicket {
    fn ticket(&self, branch: Option<&str>) -> Option<String> {
        let branch = branch?;
        let m = self.0.captures(branch)?;
        // Prefer the first capture group when the pattern has one.
        m.get(1).or_else(|| m.get(0)).map(|g| g.as_str().to_owned())
    }
}

/// Builds the extractor configured in the project settings, if any. An
/// invalid regex is logged and ignored.
#[must_use]
pub fn extractor_for(settings: &ProjectSettings) -> Option<Box<dyn TicketPrefixExtractor>> {
    if let Some(pattern) = &settings.ticket_from_branch {
        match BranchTicket::new(pattern) {
            Ok(t) => return Some(Box::new(t)),
            Err(e) => tracing::warn!(error = %e, "invalid ticket_from_branch pattern"),
        }
    }
    settings
        .ticket_prefix
        .clone()
        .map(|p| Box::new(FixedTicket(p)) as Box<dyn TicketPrefixExtractor>)
}

/// Prefixes `message` with `ticket` unless it already starts with it. A
/// Conventional Commits header stays first: the ticket goes after it
/// (`feat(ui): JIRA-1 add chips`).
#[must_use]
pub fn with_ticket(message: &str, ticket: Option<&str>) -> String {
    let Some(t) = ticket.filter(|t| !t.is_empty()) else {
        return message.to_owned();
    };
    let message = message.trim_start();
    if let Some(h) = parse_header(message) {
        if h.description.starts_with(t) {
            return message.to_owned();
        }
        return format!("{}{t} {}", h.prefix(), &message[h.prefix_len..]);
    }
    if message.starts_with(t) {
        message.to_owned()
    } else {
        format!("{t} {message}")
    }
}

/// The emoji of each Conventional Commits type, after
/// <https://gist.github.com/parmentf/359667bf23e08a1bd8241fbf47ecdef0>
/// (`revert`, missing there, takes gitmoji's).
pub const TYPE_EMOJI: &[(&str, &str)] = &[
    ("feat", "✨"),
    ("fix", "🐛"),
    ("docs", "📚"),
    ("style", "💎"),
    ("refactor", "🔨"),
    ("perf", "🚀"),
    ("test", "🚨"),
    ("build", "📦"),
    ("ci", "👷"),
    ("chore", "🔧"),
    ("revert", "⏪"),
];

/// The emoji of the Conventional Commits type `kind` (`None` for a type
/// without one, like a project's own `deps`).
#[must_use]
pub fn type_emoji(kind: &str) -> Option<&'static str> {
    TYPE_EMOJI
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(kind))
        .map(|&(_, e)| e)
}

/// Adds the emoji of the type after `message`'s Conventional Commits
/// header (`feat(ui): ✨ add chips`), so the header still parses. Left as
/// is: a message without header or description, a type without emoji, and
/// a description already starting with an emoji of [`TYPE_EMOJI`].
#[must_use]
pub fn with_emoji(message: &str) -> String {
    let Some(h) = parse_header(message) else {
        return message.to_owned();
    };
    let Some(emoji) = type_emoji(h.kind) else {
        return message.to_owned();
    };
    let has_one = TYPE_EMOJI.iter().any(|(_, e)| h.description.starts_with(e));
    if h.description.is_empty() || has_one {
        return message.to_owned();
    }
    format!("{}{emoji} {}", h.prefix(), &message[h.prefix_len..])
}

/// Adds (`on`) or removes the emoji of the type after `message`'s
/// Conventional Commits header, replacing one of another type: what the
/// type chips do as they set the type. A message without header is
/// returned as is; one whose type has no emoji only loses its emoji.
#[must_use]
pub fn set_emoji(message: &str, on: bool) -> String {
    let Some(h) = parse_header(message) else {
        return message.to_owned();
    };
    let rest = without_emoji(&message[h.prefix_len..]);
    match type_emoji(h.kind).filter(|_| on) {
        Some(emoji) => format!("{}{emoji} {rest}", h.prefix()),
        None => format!("{}{rest}", h.prefix()),
    }
}

/// `text` without a leading emoji of [`TYPE_EMOJI`] and the spaces after.
fn without_emoji(text: &str) -> &str {
    TYPE_EMOJI
        .iter()
        .find_map(|(_, e)| text.strip_prefix(e))
        .map_or(text, |t| t.trim_start_matches(' '))
}

/// A commit message template.
pub trait MessageTemplate: Send + Sync {
    /// Template name shown in the picker.
    fn name(&self) -> &str;
    /// The message for a commit on `branch` with `ticket`.
    fn render(&self, branch: Option<&str>, ticket: Option<&str>) -> String;
}

/// A template from the project file: `{ticket}` and `{branch}` placeholders.
pub struct TextTemplate(pub MessageTemplateDef);

impl MessageTemplate for TextTemplate {
    fn name(&self) -> &str {
        &self.0.name
    }
    fn render(&self, branch: Option<&str>, ticket: Option<&str>) -> String {
        self.0
            .body
            .replace("{ticket}", ticket.unwrap_or_default())
            .replace("{branch}", branch.unwrap_or_default())
    }
}

/// The templates of a project.
#[must_use]
pub fn templates_for(settings: &ProjectSettings) -> Vec<Box<dyn MessageTemplate>> {
    settings
        .message_templates
        .iter()
        .cloned()
        .map(|t| Box::new(TextTemplate(t)) as Box<dyn MessageTemplate>)
        .collect()
}

/// The Conventional Commits types offered when the project names none.
pub const DEFAULT_TYPES: &[&str] = &[
    "feat", "fix", "refactor", "docs", "test", "chore", "perf", "build", "ci", "style", "revert",
];

/// Longest subject line the lint accepts, in characters.
pub const MAX_SUBJECT: usize = 72;

/// The Conventional Commits types of a project (`conventional_types`, else
/// [`DEFAULT_TYPES`]).
#[must_use]
pub fn conventional_types(settings: &ProjectSettings) -> Vec<String> {
    if settings.conventional_types.is_empty() {
        DEFAULT_TYPES.iter().map(|&t| t.to_owned()).collect()
    } else {
        settings.conventional_types.clone()
    }
}

/// Parses the Conventional Commits types typed by the user: words split on
/// commas or spaces, duplicates dropped, in order. Empty: the default list.
///
/// # Errors
/// A word that cannot be a type (letters, digits, `-` and `_`, starting
/// with a letter, as [`parse_header`] reads them).
pub fn parse_types(text: &str) -> Result<Vec<String>, String> {
    let mut types: Vec<String> = Vec::new();
    for word in text
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|w| !w.is_empty())
    {
        let valid = word.starts_with(|c: char| c.is_ascii_alphabetic())
            && word
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if !valid {
            return Err(format!(
                "“{word}” is not a commit type (letters, digits, - and _)"
            ));
        }
        if !types.iter().any(|t| t == word) {
            types.push(word.to_owned());
        }
    }
    Ok(types)
}

/// Whether the Conventional Commits helper shows, for a repo whose recent
/// commits follow the convention (`detected`) or not.
#[must_use]
pub fn conventional_enabled(mode: ConventionalCommits, detected: bool) -> bool {
    match mode {
        ConventionalCommits::Auto => detected,
        ConventionalCommits::On => true,
        ConventionalCommits::Off => false,
    }
}

/// The `type(scope)!: description` header of a commit message's subject.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header<'a> {
    /// The type (`feat`).
    pub kind: &'a str,
    /// The scope, without its parentheses.
    pub scope: Option<&'a str>,
    /// The `!` marking a breaking change.
    pub breaking: bool,
    /// Whether a space follows the colon.
    pub spaced: bool,
    /// The rest of the subject line.
    pub description: &'a str,
    /// Byte length of `type(scope)!: `, the spaces after the colon included.
    pub prefix_len: usize,
}

impl Header<'_> {
    /// The header without its description (`feat(ui)!: `).
    #[must_use]
    pub fn prefix(&self) -> String {
        format_prefix(self.kind, self.scope, self.breaking)
    }
}

fn format_prefix(kind: &str, scope: Option<&str>, breaking: bool) -> String {
    let scope = scope.map(|s| format!("({s})")).unwrap_or_default();
    let bang = if breaking { "!" } else { "" };
    format!("{kind}{scope}{bang}: ")
}

/// Parses the Conventional Commits header of `message`'s subject line, as
/// typed so far: `feat:` already counts, the description may be empty.
#[must_use]
pub fn parse_header(message: &str) -> Option<Header<'_>> {
    let subject = message.lines().next().unwrap_or_default();
    let kind_len = subject
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
        .unwrap_or(subject.len());
    let kind = &subject[..kind_len];
    if !kind.starts_with(|c: char| c.is_ascii_alphabetic()) {
        return None;
    }
    let mut rest = &subject[kind_len..];
    let mut scope = None;
    if let Some(inner) = rest.strip_prefix('(') {
        let end = inner.find([')', '('])?;
        if !inner[end..].starts_with(')') {
            return None;
        }
        scope = Some(&inner[..end]);
        rest = &inner[end + 1..];
    }
    let breaking = rest.starts_with('!');
    if breaking {
        rest = &rest[1..];
    }
    let rest = rest.strip_prefix(':')?;
    let description = rest.trim_start_matches(' ');
    Some(Header {
        kind,
        scope,
        breaking,
        spaced: description.len() < rest.len(),
        description: description.trim_end(),
        prefix_len: subject.len() - description.len(),
    })
}

/// `message` with `header` replaced by `type(scope)!: ` built from these.
fn rebuild(
    message: &str,
    header: &Header,
    kind: &str,
    scope: Option<&str>,
    breaking: bool,
) -> String {
    format!(
        "{}{}",
        format_prefix(kind, scope, breaking),
        &message[header.prefix_len..]
    )
}

/// Sets the type of `message`'s header to `kind`, adding a `kind: ` header
/// when it has none. The scope, `!` and the rest of the message are kept.
#[must_use]
pub fn set_type(message: &str, kind: &str) -> String {
    match parse_header(message) {
        Some(h) => rebuild(message, &h, kind, h.scope, h.breaking),
        None => format!("{kind}: {}", message.trim_start()),
    }
}

/// Removes `message`'s header (type, scope and `!`), keeping the rest.
#[must_use]
pub fn clear_type(message: &str) -> String {
    match parse_header(message) {
        Some(h) => message[h.prefix_len..].to_owned(),
        None => message.to_owned(),
    }
}

/// Sets (or, with `None`, removes) the scope of `message`'s header; a
/// message without header is returned as is.
#[must_use]
pub fn set_scope(message: &str, scope: Option<&str>) -> String {
    match parse_header(message) {
        Some(h) => rebuild(
            message,
            &h,
            h.kind,
            scope.filter(|s| !s.is_empty()),
            h.breaking,
        ),
        None => message.to_owned(),
    }
}

/// Adds or removes the `!` of a breaking change in `message`'s header; a
/// message without header is returned as is.
#[must_use]
pub fn toggle_breaking(message: &str) -> String {
    match parse_header(message) {
        Some(h) => rebuild(message, &h, h.kind, h.scope, !h.breaking),
        None => message.to_owned(),
    }
}

/// A Conventional Commits rule a message breaks. A warning only: it never
/// prevents the commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Lint {
    /// The subject is not `type(scope)!: description`.
    NoHeader,
    /// The type is not one of the project's.
    UnknownType(String),
    /// Nothing after `type: `.
    NoDescription,
    /// The subject is longer than [`MAX_SUBJECT`] characters (its length).
    LongSubject(usize),
    /// The body starts right after the subject.
    NoBlankLine,
    /// The description starts with a capital letter.
    Capitalized,
    /// The description ends with a period.
    TrailingPeriod,
}

impl fmt::Display for Lint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoHeader => f.write_str("subject should be `type(scope): description`"),
            Self::UnknownType(t) => write!(f, "unknown type `{t}`"),
            Self::NoDescription => f.write_str("add a description after the type"),
            Self::LongSubject(n) => write!(f, "subject is {n} characters (max {MAX_SUBJECT})"),
            Self::NoBlankLine => f.write_str("leave a blank line after the subject"),
            Self::Capitalized => f.write_str("start the description in lowercase"),
            Self::TrailingPeriod => f.write_str("no period at the end of the subject"),
        }
    }
}

/// The Conventional Commits rules `message` breaks, given the project's
/// `types`. An empty message breaks none. A description starting with an
/// all-caps word (`JIRA-1`, `API`) is not counted as capitalized.
#[must_use]
pub fn lint(message: &str, types: &[String]) -> Vec<Lint> {
    let mut out = Vec::new();
    if message.trim().is_empty() {
        return out;
    }
    let mut lines = message.lines();
    let subject = lines.next().unwrap_or_default().trim_end();
    match parse_header(message) {
        Some(h) if h.spaced || h.description.is_empty() => {
            if !types.iter().any(|t| t == h.kind) {
                out.push(Lint::UnknownType(h.kind.to_owned()));
            }
            let d = without_emoji(h.description);
            if d.is_empty() {
                out.push(Lint::NoDescription);
            } else {
                let first = d.split_whitespace().next().unwrap_or_default();
                if d.starts_with(char::is_uppercase) && first.chars().any(char::is_lowercase) {
                    out.push(Lint::Capitalized);
                }
                if d.ends_with('.') && !d.ends_with("..") {
                    out.push(Lint::TrailingPeriod);
                }
            }
        }
        _ => out.push(Lint::NoHeader),
    }
    let len = subject.chars().count();
    if len > MAX_SUBJECT {
        out.push(Lint::LongSubject(len));
    }
    if lines.next().is_some_and(|l| !l.trim().is_empty()) {
        out.push(Lint::NoBlankLine);
    }
    out
}

/// Subjects git writes itself, left out when judging the convention.
pub(crate) fn is_generated(subject: &str) -> bool {
    ["Merge ", "Revert \"", "fixup! ", "squash! ", "amend! "]
        .iter()
        .any(|p| subject.starts_with(p))
}

/// How many of the latest commits in a row must follow the convention for
/// a repo to count as following it, whatever its older history.
const CONVENTION_STREAK: usize = 3;

/// Whether these recent commit `subjects` (newest first) follow the
/// convention with one of `types`: the latest [`CONVENTION_STREAK`] do (a
/// repo that just adopted it), or most of them do. Merges and other
/// subjects git writes are left out; fewer than 3 commits left are not
/// enough to tell.
#[must_use]
pub fn follows_convention<S: AsRef<str>>(subjects: &[S], types: &[String]) -> bool {
    let (mut total, mut conventional, mut streak) = (0usize, 0usize, 0usize);
    for s in subjects
        .iter()
        .map(AsRef::as_ref)
        .filter(|s| !is_generated(s))
    {
        let follows =
            parse_header(s).is_some_and(|h| h.spaced && types.iter().any(|t| t == h.kind));
        if follows {
            conventional += 1;
            if streak == total {
                streak += 1;
            }
        }
        total += 1;
    }
    streak >= CONVENTION_STREAK || (total >= 3 && conventional * 2 > total)
}

/// The scopes used in the recent history and the files each commit using
/// one changed, to suggest the scopes that went with the files of a new
/// commit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScopeHistory {
    /// The scopes, the most used first, then the most recent; spelled as
    /// in their most recent use (`UI` and `ui` are one scope).
    scopes: Vec<String>,
    /// Each commit with a scope: the scope's index in `scopes` and the
    /// files it changed.
    uses: Vec<(usize, Vec<String>)>,
}

impl ScopeHistory {
    /// Learns from `commits`, newest first: their subject and the files
    /// they changed.
    #[must_use]
    pub fn new<S: AsRef<str>>(commits: &[(S, Vec<String>)]) -> Self {
        // (spelling, uses, newest use)
        let mut found: Vec<(&str, usize, usize)> = Vec::new();
        let mut uses = Vec::new();
        for (i, (subject, paths)) in commits.iter().enumerate() {
            let Some(scope) = parse_header(subject.as_ref())
                .and_then(|h| h.scope)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let at = found
                .iter()
                .position(|(s, ..)| s.eq_ignore_ascii_case(scope))
                .unwrap_or_else(|| {
                    found.push((scope, 0, i));
                    found.len() - 1
                });
            found[at].1 += 1;
            uses.push((at, paths.clone()));
        }
        let mut order: Vec<usize> = (0..found.len()).collect();
        order.sort_by(|&a, &b| {
            found[b]
                .1
                .cmp(&found[a].1)
                .then(found[a].2.cmp(&found[b].2))
        });
        let mut rank = vec![0; found.len()];
        for (r, &i) in order.iter().enumerate() {
            rank[i] = r;
        }
        Self {
            scopes: order.iter().map(|&i| found[i].0.to_owned()).collect(),
            uses: uses.into_iter().map(|(i, p)| (rank[i], p)).collect(),
        }
    }

    /// The scopes, the most used first, then the most recent.
    #[must_use]
    pub fn scopes(&self) -> &[String] {
        &self.scopes
    }

    /// How much each scope went with the `changed` files: per commit using
    /// it, 2 when it changed one of them, else 1 when it changed a file of
    /// the same module (see [`area`]), else 0.
    fn affinity(&self, changed: &[String]) -> Vec<usize> {
        let areas: Vec<&str> = changed.iter().filter_map(|p| area(p)).collect();
        let mut score = vec![0; self.scopes.len()];
        for (scope, paths) in &self.uses {
            if paths.iter().any(|p| changed.contains(p)) {
                score[*scope] += 2;
            } else if paths
                .iter()
                .filter_map(|p| area(p))
                .any(|a| areas.contains(&a))
            {
                score[*scope] += 1;
            }
        }
        score
    }
}

/// Folders that group modules rather than name one.
const CONTAINERS: &[&str] = &[
    "crates",
    "packages",
    "libs",
    "lib",
    "src",
    "modules",
    "pkg",
    "internal",
    "cmd",
    "apps",
    "components",
    "source",
    "sources",
];

fn is_container(dir: &str) -> bool {
    CONTAINERS.contains(&dir.to_ascii_lowercase().as_str())
}

/// The module a file belongs to: its path up to its first folder that is
/// not a mere container (`crates/archipel-ui` for
/// `crates/archipel-ui/src/x.rs`); `None` for a file at the root.
fn area(path: &str) -> Option<&str> {
    let mut end = 0;
    let mut parts = path.split('/').peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            break; // the file name
        }
        end += part.len();
        if !part.is_empty() && !is_container(part) {
            return Some(&path[..end]);
        }
        end += 1;
    }
    None
}

/// Files at the root of a repo naming its dependencies.
const DEPENDENCY_FILES: &[&str] = &[
    "cargo.toml",
    "cargo.lock",
    "package.json",
    "package-lock.json",
    "npm-shrinkwrap.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "bun.lockb",
    "go.mod",
    "go.sum",
    "pyproject.toml",
    "poetry.lock",
    "uv.lock",
    "pipfile",
    "pipfile.lock",
    "gemfile",
    "gemfile.lock",
    "composer.json",
    "composer.lock",
    "flake.lock",
    "vcpkg.json",
    "conanfile.txt",
    "conanfile.py",
];

/// Files at the root of a repo that build it.
const BUILD_FILES: &[&str] = &[
    "build.rs",
    "makefile",
    "cmakelists.txt",
    "justfile",
    "dockerfile",
    "build.gradle",
    "build.gradle.kts",
    "settings.gradle",
    "settings.gradle.kts",
    "pom.xml",
    "meson.build",
    "rust-toolchain",
    "rust-toolchain.toml",
];

/// The scope a file at the root of a repo suggests: `deps` for a manifest
/// or lock file, `build` for a build file, `docs` for a Markdown or text
/// file (`README.md`, `CHANGELOG`, …).
fn root_scope(file: &str) -> Option<&'static str> {
    let lower = file.to_ascii_lowercase();
    if DEPENDENCY_FILES.contains(&lower.as_str()) || lower.starts_with("requirements") {
        return Some("deps");
    }
    if BUILD_FILES.contains(&lower.as_str()) {
        return Some("build");
    }
    let stem = lower.split('.').next().unwrap_or_default();
    let doc = [".md", ".rst", ".adoc", ".txt"]
        .iter()
        .any(|e| lower.ends_with(e))
        || ["readme", "changelog", "contributing", "license", "authors"].contains(&stem);
    doc.then_some("docs")
}

/// `scope` as spelled in `known`, when it is there in another case.
fn spelled(scope: &str, known: &[String]) -> String {
    known
        .iter()
        .find(|k| k.eq_ignore_ascii_case(scope))
        .cloned()
        .unwrap_or_else(|| scope.to_owned())
}

/// The scope a changed file suggests: a scope of `known` (used in the
/// history) naming one of its folders or its file name, else its first
/// folder that is not a mere container (`crates/`, `src/`, …), without the
/// repo name prefix (`crates/archipel-ui/src/x.rs` in `archipel`: `ui`). A
/// file of `.github/` suggests `ci`; a file at the root, `deps`, `build`
/// or `docs` as [`root_scope`] says, else nothing.
fn path_scope(path: &str, repo_name: &str, known: &[String]) -> Option<String> {
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    let (file, dirs) = parts.split_last()?;
    let stem = file.split('.').next().unwrap_or(file);
    if let Some(k) = dirs
        .iter()
        .chain(std::iter::once(&stem))
        .find_map(|p| known.iter().find(|k| k.eq_ignore_ascii_case(p)))
    {
        return Some(k.clone());
    }
    if matches!(dirs.first(), Some(&(".github" | ".gitlab" | ".circleci"))) {
        return Some(spelled("ci", known));
    }
    if dirs.is_empty() {
        return root_scope(file).map(|s| spelled(s, known));
    }
    let dir = dirs
        .iter()
        .find(|d| !d.starts_with('.') && !is_container(d))?;
    let lower = dir.to_ascii_lowercase();
    let repo = repo_name.to_ascii_lowercase();
    let scope = lower
        .strip_prefix(&repo)
        .and_then(|r| r.strip_prefix(['-', '_', '.']))
        .filter(|r| !r.is_empty())
        .unwrap_or(&lower);
    Some(spelled(scope, known))
}

/// File stems that name a module's entry point rather than what it does:
/// the folder names it instead.
const ENTRY_STEMS: &[&str] = &["mod", "lib", "main", "index", "__init__", "init"];

/// The scope the name of the file at `path` suggests: its stem
/// (`message` for `src/message.rs`), or its folder's name for an entry
/// point (`repo_view` for `src/repo_view/mod.rs`); `None` when there is
/// none (`.gitignore`, a root `mod.rs`) or a root file has its own
/// (`Cargo.lock`, see [`root_scope`]).
fn file_scope(path: &str) -> Option<&str> {
    let mut parts = path.rsplit('/').filter(|p| !p.is_empty()).peekable();
    let file = parts.next()?;
    if parts.peek().is_none() && root_scope(file).is_some() {
        return None;
    }
    let stem = file.split('.').next().filter(|s| !s.is_empty())?;
    if ENTRY_STEMS.contains(&stem.to_ascii_lowercase().as_str()) {
        return parts
            .next()
            .filter(|d| !d.starts_with('.') && !is_container(d));
    }
    Some(stem)
}

/// Up to `limit` scopes to offer for a commit of the `changed` paths (the
/// staged ones, else all the changes) of type `kind` in the repo
/// `repo_name`: those of the changed files (most files first), with the
/// name of the `most_changed` file (the one with the most changed lines,
/// see [`file_scope`]) second, then those of the `history` that went with
/// these files (see [`ScopeHistory::affinity`]), the closest first. The
/// history's other scopes are offered only when nothing else is, the most
/// used first. A scope repeating the type (`docs(docs)`) is left out;
/// scopes differing only in case are one.
#[must_use]
pub fn suggest_scopes(
    changed: &[String],
    most_changed: Option<&str>,
    kind: &str,
    repo_name: &str,
    history: &ScopeHistory,
    limit: usize,
) -> Vec<String> {
    let known = history.scopes();
    let mut out: Vec<String> = Vec::new();
    let push = |out: &mut Vec<String>, s: &str| {
        if !s.eq_ignore_ascii_case(kind) && !out.iter().any(|o| o.eq_ignore_ascii_case(s)) {
            out.push(s.to_owned());
        }
    };
    let mut counts: Vec<(String, usize)> = Vec::new();
    for p in changed {
        if let Some(s) = path_scope(p, repo_name, known) {
            match counts.iter_mut().find(|(c, _)| c.eq_ignore_ascii_case(&s)) {
                Some((_, n)) => *n += 1,
                None => counts.push((s, 1)),
            }
        }
    }
    counts.sort_by_key(|a| std::cmp::Reverse(a.1)); // stable: first seen first on ties
    for (s, _) in &counts {
        push(&mut out, s);
    }
    if let Some(s) = most_changed.and_then(file_scope).map(|s| spelled(s, known))
        && !s.eq_ignore_ascii_case(kind)
        && !out.iter().any(|o| o.eq_ignore_ascii_case(&s))
    {
        out.insert(out.len().min(1), s);
    }
    let affinity = history.affinity(changed);
    let mut related: Vec<usize> = (0..known.len()).filter(|&i| affinity[i] > 0).collect();
    related.sort_by_key(|&i| std::cmp::Reverse(affinity[i])); // stable: most used first on ties
    for i in related {
        push(&mut out, &known[i]);
    }
    if out.is_empty() {
        for k in known {
            push(&mut out, k);
        }
    }
    out.truncate(limit);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticket_from_branch_and_fixed() {
        let t = BranchTicket::new(r"[A-Z]+-\d+").unwrap();
        assert_eq!(
            t.ticket(Some("feature/JIRA-123-login")).as_deref(),
            Some("JIRA-123")
        );
        assert_eq!(t.ticket(Some("main")), None);
        let g = BranchTicket::new(r"^\w+/(\d+)").unwrap();
        assert_eq!(g.ticket(Some("fix/42-crash")).as_deref(), Some("42"));
        assert_eq!(
            FixedTicket("OPS-1".into()).ticket(None).as_deref(),
            Some("OPS-1")
        );
    }

    #[test]
    fn the_emoji_goes_after_the_header() {
        assert_eq!(with_emoji("feat(ui): add chips"), "feat(ui): ✨ add chips");
        assert_eq!(
            with_emoji(
                "fix!: crash

body"
            ),
            "fix!: 🐛 crash

body"
        );
        assert_eq!(with_emoji("ci:spaces"), "ci: 👷 spaces");
        // Already there, or nothing to add it to.
        assert_eq!(with_emoji("feat: ✨ add"), "feat: ✨ add");
        assert_eq!(with_emoji("fix: ✨ odd but kept"), "fix: ✨ odd but kept");
        assert_eq!(with_emoji("feat: "), "feat: ");
        assert_eq!(with_emoji("deps: bump"), "deps: bump");
        assert_eq!(with_emoji("Add chips"), "Add chips");
        // A ticket stays after the emoji; the header still parses.
        let m = with_emoji(&with_ticket("feat: add", Some("JIRA-1")));
        assert_eq!(m, "feat: ✨ JIRA-1 add");
        assert_eq!(parse_header(&m).map(|h| h.kind), Some("feat"));
        for t in DEFAULT_TYPES {
            assert!(type_emoji(t).is_some(), "{t} has no emoji");
        }
    }

    #[test]
    fn the_chips_set_the_emoji_of_the_type() {
        assert_eq!(set_emoji("feat: ", true), "feat: ✨ ");
        assert_eq!(set_emoji("feat(ui): add", true), "feat(ui): ✨ add");
        // Another type's emoji is replaced, the type's own kept once.
        assert_eq!(set_emoji("fix: ✨ add", true), "fix: 🐛 add");
        assert_eq!(set_emoji("fix: 🐛 add", true), "fix: 🐛 add");
        assert_eq!(set_emoji("deps: ✨ bump", true), "deps: bump");
        assert_eq!(
            set_emoji(
                "feat: ✨ add

body",
                false
            ),
            "feat: add

body"
        );
        assert_eq!(set_emoji("Add chips", true), "Add chips");
        // The emoji is not the description, nor its first letter.
        let types = vec!["feat".to_owned()];
        assert_eq!(lint("feat: ✨ ", &types), vec![Lint::NoDescription]);
        assert_eq!(lint("feat: ✨ Add it", &types), vec![Lint::Capitalized]);
        assert!(lint("feat: ✨ add it", &types).is_empty());
    }

    #[test]
    fn settings_pick_extractor() {
        let mut s = ProjectSettings {
            ticket_prefix: Some("X-1".into()),
            ..Default::default()
        };
        assert_eq!(
            extractor_for(&s).unwrap().ticket(Some("a")).as_deref(),
            Some("X-1")
        );
        s.ticket_from_branch = Some(r"[A-Z]+-\d+".into());
        assert_eq!(
            extractor_for(&s).unwrap().ticket(Some("AB-7")).as_deref(),
            Some("AB-7")
        );
        s.ticket_from_branch = Some("(".into());
        assert_eq!(
            extractor_for(&s).unwrap().ticket(Some("AB-7")).as_deref(),
            Some("X-1")
        );
    }

    #[test]
    fn prefixing_is_idempotent() {
        assert_eq!(with_ticket("fix crash", Some("JIRA-1")), "JIRA-1 fix crash");
        assert_eq!(
            with_ticket("JIRA-1 fix crash", Some("JIRA-1")),
            "JIRA-1 fix crash"
        );
        assert_eq!(with_ticket("fix", None), "fix");
    }

    #[test]
    fn the_ticket_goes_after_a_conventional_header() {
        assert_eq!(
            with_ticket("feat(ui): add chips", Some("JIRA-1")),
            "feat(ui): JIRA-1 add chips"
        );
        assert_eq!(
            with_ticket("feat(ui): JIRA-1 add chips", Some("JIRA-1")),
            "feat(ui): JIRA-1 add chips"
        );
        assert_eq!(with_ticket("fix!:crash", Some("T-2")), "fix!: T-2 crash");
    }

    fn types() -> Vec<String> {
        DEFAULT_TYPES.iter().map(|&t| t.to_owned()).collect()
    }

    #[test]
    fn headers_parse() {
        let h = parse_header("feat(ui)!: add chips\n\nbody").unwrap();
        assert_eq!(
            (h.kind, h.scope, h.breaking, h.spaced, h.description),
            ("feat", Some("ui"), true, true, "add chips")
        );
        assert_eq!(h.prefix_len, "feat(ui)!: ".len());
        assert_eq!(parse_header("fix:").unwrap().description, "");
        assert!(!parse_header("fix:x").unwrap().spaced);
        assert_eq!(parse_header("Merge branch 'a': x"), None);
        assert_eq!(parse_header("add chips"), None);
        assert_eq!(parse_header("feat(ui: x"), None);
        assert_eq!(parse_header("(ui): x"), None);
        assert_eq!(parse_header(""), None);
    }

    #[test]
    fn chips_set_the_type_and_keep_the_rest() {
        assert_eq!(set_type("add chips", "feat"), "feat: add chips");
        assert_eq!(set_type("", "feat"), "feat: ");
        assert_eq!(
            set_type("fix(ui)!: add chips\n\nbody", "feat"),
            "feat(ui)!: add chips\n\nbody"
        );
        assert_eq!(
            set_type("JIRA-1 add chips", "feat"),
            "feat: JIRA-1 add chips"
        );
        assert_eq!(clear_type("feat(ui): add chips\nx"), "add chips\nx");
        assert_eq!(clear_type("add chips"), "add chips");
    }

    #[test]
    fn scope_and_breaking_edit_the_header() {
        assert_eq!(set_scope("feat: x", Some("ui")), "feat(ui): x");
        assert_eq!(set_scope("feat(app)!: x", Some("ui")), "feat(ui)!: x");
        assert_eq!(set_scope("feat(ui): x", None), "feat: x");
        assert_eq!(set_scope("add x", Some("ui")), "add x");
        assert_eq!(toggle_breaking("feat(ui): x"), "feat(ui)!: x");
        assert_eq!(toggle_breaking("feat!: x"), "feat: x");
        assert_eq!(toggle_breaking("add x"), "add x");
    }

    #[test]
    fn lint_warns() {
        let t = types();
        assert!(lint("", &t).is_empty());
        assert!(lint("feat(ui): add chips\n\nbody", &t).is_empty());
        assert_eq!(lint("add chips", &t), vec![Lint::NoHeader]);
        assert_eq!(lint("feat:add", &t), vec![Lint::NoHeader]);
        assert_eq!(lint("wip: x", &t), vec![Lint::UnknownType("wip".into())]);
        assert_eq!(lint("feat: ", &t), vec![Lint::NoDescription]);
        assert_eq!(
            lint("feat: Add chips.\nbody", &t),
            vec![Lint::Capitalized, Lint::TrailingPeriod, Lint::NoBlankLine]
        );
        assert!(lint("feat: JIRA-1 add chips", &t).is_empty());
        assert!(lint("feat: API keys...", &t).is_empty());
        let long = format!("feat: {}", "a".repeat(70));
        assert_eq!(lint(&long, &t), vec![Lint::LongSubject(76)]);
        let custom = vec!["deps".to_owned()];
        assert_eq!(lint("deps: bump", &custom), vec![]);
    }

    #[test]
    fn the_convention_is_detected_from_most_commits() {
        let t = types();
        let yes = [
            "feat: a",
            "Merge branch 'x'",
            "fix(ui): b",
            "add c",
            "docs: d",
        ];
        assert!(follows_convention(&yes, &t));
        let no = ["feat: a", "add b", "Fix c", "docs: d"];
        assert!(!follows_convention(&no, &t));
        assert!(!follows_convention(&["feat: a", "fix: b"], &t));
    }

    #[test]
    fn the_convention_is_detected_from_the_latest_commits_in_a_row() {
        let t = types();
        let mut adopted = vec!["feat: a", "Merge branch 'x'", "fix(ui): b", "docs: c"];
        adopted.extend(["add d"; 20]);
        assert!(follows_convention(&adopted, &t));
        let mut broken = vec!["feat: a", "fix(ui): b", "add c", "docs: d"];
        broken.extend(["add e"; 20]);
        assert!(!follows_convention(&broken, &t));
    }

    #[test]
    fn scopes_come_from_the_history_and_the_staged_paths() {
        let history = ScopeHistory::new(&[
            (
                "feat(ui): a",
                vec!["crates/archipel-ui/src/a.rs".to_owned()],
            ),
            (
                "fix(app): b",
                vec!["crates/archipel-app/src/b.rs".to_owned()],
            ),
            ("fix(UI): c", vec!["crates/archipel-ui/src/c.rs".to_owned()]),
            ("docs: d", vec!["docs/SPEC.md".to_owned()]),
        ]);
        assert_eq!(history.scopes(), ["ui", "app"]);
        let staged = vec![
            "crates/archipel-graph/src/a.rs".to_owned(),
            "crates/archipel-graph/src/b.rs".to_owned(),
            "crates/archipel-ui/src/staging.rs".to_owned(),
            ".github/workflows/ci.yml".to_owned(),
            "README.md".to_owned(),
            "docs/SPEC.md".to_owned(),
        ];
        // `app` went with none of these files: not offered.
        assert_eq!(
            suggest_scopes(&staged, None, "feat", "archipel", &history, 6),
            vec!["graph", "docs", "ui", "ci"]
        );
        assert_eq!(
            suggest_scopes(&staged, None, "feat", "archipel", &history, 2),
            vec!["graph", "docs"]
        );
        // A scope repeating the type is left out.
        assert_eq!(
            suggest_scopes(&staged, None, "docs", "archipel", &history, 6),
            vec!["graph", "ui", "ci"]
        );
        // Nothing changed: the history, most used first.
        assert_eq!(
            suggest_scopes(&[], None, "feat", "archipel", &history, 6),
            vec!["ui", "app"]
        );
    }

    #[test]
    fn history_scopes_that_went_with_the_files_come_first() {
        let history = ScopeHistory::new(&[
            (
                "feat(lint): a",
                vec!["crates/x-app/src/message.rs".to_owned()],
            ),
            (
                "fix(chips): b",
                vec!["crates/x-ui/src/conventional.rs".to_owned()],
            ),
            (
                "fix(chips): c",
                vec!["crates/x-ui/src/conventional.rs".to_owned()],
            ),
            (
                "feat(graph): d",
                vec!["crates/x-ui/src/graph.rs".to_owned()],
            ),
            (
                "feat(graph): e",
                vec!["crates/x-ui/src/graph.rs".to_owned()],
            ),
            (
                "feat(graph): f",
                vec!["crates/x-ui/src/graph.rs".to_owned()],
            ),
            ("feat(deps): g", vec!["Cargo.lock".to_owned()]),
        ]);
        let staged = vec!["crates/x-ui/src/conventional.rs".to_owned()];
        // `chips` changed this very file, `graph` only its crate; `lint` and
        // `deps` neither.
        assert_eq!(
            suggest_scopes(&staged, None, "feat", "x", &history, 6),
            vec!["ui", "chips", "graph"]
        );
        // A history scope is kept in its own case.
        let history = ScopeHistory::new(&[("fix(UI): a", Vec::<String>::new())]);
        assert_eq!(
            suggest_scopes(&staged, None, "feat", "x", &history, 6),
            vec!["UI"]
        );
    }

    #[test]
    fn the_most_changed_file_names_a_scope() {
        let history = ScopeHistory::default();
        let staged = vec![
            "crates/x-ui/src/conventional.rs".to_owned(),
            "crates/x-ui/src/staging.rs".to_owned(),
            "crates/x-app/src/message.rs".to_owned(),
        ];
        let scopes = |most: &str| suggest_scopes(&staged, Some(most), "feat", "x", &history, 6);
        // Second, after the scope of the most files.
        assert_eq!(
            scopes("crates/x-app/src/message.rs"),
            vec!["ui", "message", "app"]
        );
        assert_eq!(
            scopes("crates/x-ui/src/staging.rs"),
            vec!["ui", "staging", "app"]
        );
        // An entry point is named by its folder; a scope already offered
        // is not repeated.
        assert_eq!(
            scopes("crates/x-ui/src/repo_view/mod.rs"),
            vec!["ui", "repo_view", "app"]
        );
        assert_eq!(scopes("crates/x-ui/src/lib.rs"), vec!["ui", "app"]);
        assert_eq!(scopes("crates/x-app/src/ui.rs"), vec!["ui", "app"]);
        // Nor one repeating the type, nor a root file's own.
        assert_eq!(scopes("src/feat.rs"), vec!["ui", "app"]);
        assert_eq!(scopes("Cargo.lock"), vec!["ui", "app"]);
        assert_eq!(scopes(".gitignore"), vec!["ui", "app"]);
        assert_eq!(
            suggest_scopes(&[], Some("src/message.rs"), "feat", "x", &history, 6),
            vec!["message"]
        );
    }

    #[test]
    fn root_files_suggest_deps_build_or_docs() {
        let history = ScopeHistory::default();
        let scopes = |files: &[&str]| {
            let files: Vec<String> = files.iter().map(|&f| f.to_owned()).collect();
            suggest_scopes(&files, None, "chore", "x", &history, 6)
        };
        assert_eq!(scopes(&["Cargo.lock", "Cargo.toml"]), vec!["deps"]);
        assert_eq!(scopes(&["requirements-dev.txt"]), vec!["deps"]);
        assert_eq!(scopes(&["Makefile", "CMakeLists.txt"]), vec!["build"]);
        assert_eq!(scopes(&["README.md", "LICENSE"]), vec!["docs"]);
        assert!(scopes(&[".gitignore"]).is_empty());
        assert_eq!(area("crates/x-ui/src/a.rs"), Some("crates/x-ui"));
        assert_eq!(area("src/a.rs"), None);
        assert_eq!(area("Cargo.lock"), None);
    }

    #[test]
    fn settings_pick_the_types() {
        let mut s = ProjectSettings::default();
        assert_eq!(conventional_types(&s).len(), DEFAULT_TYPES.len());
        s.conventional_types = vec!["deps".into()];
        assert_eq!(conventional_types(&s), vec!["deps"]);
        assert!(conventional_enabled(ConventionalCommits::Auto, true));
        assert!(!conventional_enabled(ConventionalCommits::Auto, false));
        assert!(conventional_enabled(ConventionalCommits::On, false));
        assert!(!conventional_enabled(ConventionalCommits::Off, true));
    }

    #[test]
    fn typed_types_are_split_and_checked() {
        assert_eq!(
            parse_types(" feat, fix deps,,feat ").unwrap(),
            vec!["feat", "fix", "deps"]
        );
        assert!(parse_types("  ").unwrap().is_empty());
        for bad in ["feat:", "2fix", "(ui)", "fix!"] {
            assert!(parse_types(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn templates_render_placeholders() {
        let t = TextTemplate(MessageTemplateDef {
            name: "feat".into(),
            body: "{ticket}: feat on {branch}".into(),
        });
        assert_eq!(t.render(Some("dev"), Some("T-1")), "T-1: feat on dev");
    }
}
