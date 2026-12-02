//! Version bump rules learned from a past bump commit (issue #142).
//!
//! A bump commit (the *release template*, e.g. "Bump version to 0.14.0")
//! is diffed against its parent; each changed line becomes a
//! [`BumpRule`]: the file, the whole line with placeholders
//! (`version = "{version}"`) and the line above it as an anchor
//! (`name = "archipel-*"`), never a line number. Line numbers drift; the
//! anchor keeps a third-party crate at the same version untouched while
//! crates added after the template are still covered.
//!
//! Pure functions: the release flow reads the diffs and files through the
//! git ports and writes the result back.

use std::sync::LazyLock;

use archipel_model::diff::{FileDiff, LineOrigin};
use archipel_model::release::{BumpKind, BumpRule};
use archipel_ops::FileEdit;
use regex::Regex;

use super::Version;

/// What [`learn_bump_rules`] found in a template.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Learned {
    /// The rules, one per file and line pattern.
    pub rules: Vec<BumpRule>,
    /// The changes that fit no rule, shown for the user to decide.
    pub unmatched: Vec<Unmatched>,
}

/// A change of the template that fits no rule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unmatched {
    /// The file.
    pub file: String,
    /// The lines removed.
    pub removed: Vec<String>,
    /// The lines added.
    pub added: Vec<String>,
}

/// The values a bump writes.
#[derive(Clone, Copy, Debug)]
pub struct BumpContext<'a> {
    /// The version released last (what the files hold).
    pub old: &'a Version,
    /// The version being released.
    pub new: &'a Version,
    /// The release date, `YYYY-MM-DD`.
    pub date: &'a str,
    /// The release notes, for `{notes}` in a block.
    pub notes: &'a str,
}

/// A file after [`apply_bump_rules`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Applied {
    /// The new content.
    pub content: String,
    /// Lines rewritten plus blocks inserted.
    pub changes: usize,
    /// The lines changed, in file order: the bump's diff.
    pub lines: Vec<ChangedLine>,
}

/// A line a bump rewrites or inserts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangedLine {
    /// Line number in the bumped file (1-based).
    pub line: usize,
    /// The line it replaces; `None` for an inserted line.
    pub old: Option<String>,
    /// The line written.
    pub new: String,
}

/// A copy of the old version left in a file no rule covers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Leftover {
    /// 1-based line number.
    pub line: usize,
    /// The line, trimmed.
    pub text: String,
}

/// A placeholder of a pattern.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Placeholder {
    Version,
    Major,
    Minor,
    Patch,
    Counter,
    Date,
    Notes,
}

const PLACEHOLDERS: &[(&str, Placeholder)] = &[
    ("{version}", Placeholder::Version),
    ("{major}", Placeholder::Major),
    ("{minor}", Placeholder::Minor),
    ("{patch}", Placeholder::Patch),
    ("{counter}", Placeholder::Counter),
    ("{date}", Placeholder::Date),
    ("{notes}", Placeholder::Notes),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Token<'a> {
    Literal(&'a str),
    Placeholder(Placeholder),
}

/// Splits a pattern into literal text and the known placeholders; any
/// other `{…}` is literal.
fn tokens(pattern: &str) -> Vec<Token<'_>> {
    let mut out = Vec::new();
    let mut literal_start = 0;
    let mut i = 0;
    while i < pattern.len() {
        let found = PLACEHOLDERS
            .iter()
            .find(|(name, _)| pattern[i..].starts_with(name));
        if let Some((name, placeholder)) = found {
            if literal_start < i {
                out.push(Token::Literal(&pattern[literal_start..i]));
            }
            out.push(Token::Placeholder(*placeholder));
            i += name.len();
            literal_start = i;
        } else {
            i += pattern[i..].chars().next().map_or(1, char::len_utf8);
        }
    }
    if literal_start < pattern.len() {
        out.push(Token::Literal(&pattern[literal_start..]));
    }
    out
}

pub(super) fn has_version(pattern: &str) -> bool {
    tokens(pattern).iter().any(|t| {
        matches!(
            t,
            Token::Placeholder(
                Placeholder::Version | Placeholder::Major | Placeholder::Minor | Placeholder::Patch
            )
        )
    })
}

/// The value of a version placeholder.
fn version_part(placeholder: Placeholder, version: &Version) -> Option<String> {
    match placeholder {
        Placeholder::Version => Some(version.to_string()),
        Placeholder::Major => Some(version.major.to_string()),
        Placeholder::Minor => Some(version.minor.to_string()),
        Placeholder::Patch => Some(version.patch.to_string()),
        _ => None,
    }
}

/// The forms a version is written in, most specific first, with the
/// pattern text replacing each.
pub(super) fn version_forms(version: &Version) -> Vec<(String, &'static str)> {
    let mut forms = vec![(version.to_string(), "{version}")];
    if version.pre.is_none() {
        forms.push((
            format!("{}_{}_{}", version.major, version.minor, version.patch),
            "{major}_{minor}_{patch}",
        ));
        forms.push((
            format!("{}.{}", version.major, version.minor),
            "{major}.{minor}",
        ));
    }
    forms
}

/// The byte offsets of `needle` in `hay` that stand alone: not glued to a
/// longer number (`10.13.1`, `0.13.10`, `0.13.1.2`).
pub(super) fn bounded_matches(hay: &str, needle: &str) -> Vec<usize> {
    let bytes = hay.as_bytes();
    let digit_at = |i: usize| bytes.get(i).is_some_and(u8::is_ascii_digit);
    hay.match_indices(needle)
        .map(|(i, _)| i)
        .filter(|&i| {
            let end = i + needle.len();
            let before = i > 0 && (digit_at(i - 1) || bytes[i - 1] == b'.');
            let after =
                digit_at(end) || (matches!(bytes.get(end), Some(b'.' | b'_')) && digit_at(end + 1));
            !before && !after
        })
        .collect()
}

fn replace_bounded(hay: &str, needle: &str, with: &str) -> String {
    let mut out = String::with_capacity(hay.len());
    let mut last = 0;
    for i in bounded_matches(hay, needle) {
        if i < last {
            continue;
        }
        out.push_str(&hay[last..i]);
        out.push_str(with);
        last = i + needle.len();
    }
    out.push_str(&hay[last..]);
    out
}

/// `line` with every form of `version` replaced by its placeholders.
pub(super) fn substitute_version(line: &str, version: &Version) -> String {
    version_forms(version)
        .iter()
        .fold(line.to_owned(), |l, (form, with)| {
            replace_bounded(&l, form, with)
        })
}

static DATE: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"\b\d{4}-\d{2}-\d{2}\b").ok());

pub(super) fn substitute_date(line: &str) -> String {
    DATE.as_ref().map_or_else(
        || line.to_owned(),
        |re| re.replace_all(line, "{date}").into_owned(),
    )
}

/// The two lines with the one number that went up by one replaced by
/// `{counter}`, when that is their only difference.
fn substitute_counter(old: &str, new: &str) -> Option<String> {
    fn runs(s: &str) -> Vec<&str> {
        let mut out = Vec::new();
        let mut start = 0;
        let mut digit = None;
        for (i, c) in s.char_indices() {
            let d = c.is_ascii_digit();
            if digit.is_some_and(|prev| prev != d) {
                out.push(&s[start..i]);
                start = i;
            }
            digit = Some(d);
        }
        if start < s.len() {
            out.push(&s[start..]);
        }
        out
    }
    let (a, b) = (runs(old), runs(new));
    if a.len() != b.len() {
        return None;
    }
    let mut counter = None;
    for (i, (x, y)) in a.iter().zip(&b).enumerate() {
        if x == y {
            continue;
        }
        let (x, y) = (x.parse::<u64>().ok()?, y.parse::<u64>().ok()?);
        if counter.is_some() || x.checked_add(1)? != y {
            return None;
        }
        counter = Some(i);
    }
    let i = counter?;
    Some(
        a.iter()
            .enumerate()
            .map(|(j, s)| if j == i { "{counter}" } else { s })
            .collect(),
    )
}

/// The pattern turning `old_line` (holding `old`) into `new_line`
/// (holding `new`), or `None` when the change is something else.
fn learn_line(old_line: &str, new_line: &str, old: &Version, new: &Version) -> Option<String> {
    let (o, n) = (
        substitute_version(old_line, old),
        substitute_version(new_line, new),
    );
    if o == n {
        return (o != old_line).then_some(o);
    }
    let (od, nd) = (substitute_date(&o), substitute_date(&n));
    if od == nd {
        return Some(od);
    }
    substitute_counter(&od, &nd).or_else(|| substitute_counter(&o, &n))
}

/// The anchor of a line whose nearest non-blank line above is `above`:
/// that line trimmed, its versions turned into `*`.
pub(super) fn anchor_of(above: &str, old: &Version) -> String {
    let trimmed = above.trim();
    version_forms(old)
        .iter()
        .fold(trimmed.to_owned(), |l, (form, _)| {
            replace_bounded(&l, form, "*")
        })
}

/// The block pattern of inserted `lines` holding `new`: the lines up to the
/// one with the version kept (versions and dates as placeholders), the rest
/// up to the trailing blank lines turned into `{notes}`.
fn learn_block(lines: &[String], new: &Version) -> Option<String> {
    let lines: Vec<String> = lines
        .iter()
        .map(|l| substitute_date(&substitute_version(l, new)))
        .collect();
    let heading = lines.iter().position(|l| has_version(l))?;
    let mut body_start = heading + 1;
    while lines.get(body_start).is_some_and(|l| l.trim().is_empty()) {
        body_start += 1;
    }
    let mut body_end = lines.len();
    while body_end > body_start && lines[body_end - 1].trim().is_empty() {
        body_end -= 1;
    }
    let mut out: Vec<&str> = lines[..body_start].iter().map(String::as_str).collect();
    if body_start < body_end {
        out.push("{notes}");
    }
    out.extend(lines[body_end..].iter().map(String::as_str));
    Some(out.join("\n"))
}

/// Learns the bump rules of a template commit's `diff`, which turned the
/// version `old` into `new` (the two tags around it).
///
/// Changed lines whose patterns are the same in one file make one rule;
/// their anchors are merged (`name = "archipel-app"`, `name =
/// "archipel-ui"` → `name = "archipel-*"`). Inserted blocks holding the
/// version become [`BumpKind::Block`] rules.
#[must_use]
pub fn learn_bump_rules(diff: &[FileDiff], old: &Version, new: &Version) -> Learned {
    let mut learned = Learned::default();
    for file in diff.iter().filter(|f| !f.binary) {
        let Some(path) = file.new_path.as_ref().or(file.old_path.as_ref()) else {
            continue;
        };
        // (pattern, kind) → anchors (`None`: anywhere).
        let mut found: Vec<(String, BumpKind, Option<Vec<String>>)> = Vec::new();
        let mut add = |pattern: String, kind: BumpKind, anchor: Option<String>| {
            let at = found
                .iter()
                .position(|(p, k, _)| *p == pattern && *k == kind);
            let i = at.unwrap_or_else(|| {
                found.push((pattern, kind, Some(Vec::new())));
                found.len() - 1
            });
            let entry = &mut found[i];
            match (anchor, &mut entry.2) {
                (Some(a), Some(list)) => list.push(a),
                _ => entry.2 = None,
            }
        };
        for hunk in &file.hunks {
            let mut above: Option<String> = None;
            let mut lines = hunk.lines.iter().peekable();
            while let Some(line) = lines.next() {
                if line.origin == LineOrigin::Context {
                    if !line.content.trim().is_empty() {
                        above = Some(anchor_of(&line.content, old));
                    }
                    continue;
                }
                let mut removed = Vec::new();
                let mut added = Vec::new();
                let mut push = |l: &archipel_model::diff::DiffLine| match l.origin {
                    LineOrigin::Removed => removed.push(l.content.clone()),
                    LineOrigin::Added => added.push(l.content.clone()),
                    LineOrigin::Context => {}
                };
                push(line);
                while let Some(next) = lines.next_if(|l| l.origin != LineOrigin::Context) {
                    push(next);
                }
                // Every line of the run is anchored on the context line above
                // it (the changed lines between are skipped when applying).
                // No line above (top of the file): the change applies anywhere.
                if removed.is_empty() {
                    if let Some(block) = learn_block(&added, new) {
                        add(block, BumpKind::Block, above.clone());
                    } else {
                        learned.unmatched.push(Unmatched {
                            file: path.clone(),
                            removed: Vec::new(),
                            added,
                        });
                    }
                    continue;
                }
                let mut left = Unmatched {
                    file: path.clone(),
                    removed: Vec::new(),
                    added: Vec::new(),
                };
                for i in 0..removed.len().max(added.len()) {
                    match (removed.get(i), added.get(i)) {
                        (Some(r), Some(a)) => {
                            if let Some(pattern) = learn_line(r, a, old, new) {
                                add(pattern, BumpKind::Line, above.clone());
                            } else {
                                left.removed.push(r.clone());
                                left.added.push(a.clone());
                            }
                        }
                        (Some(r), None) => left.removed.push(r.clone()),
                        (None, Some(a)) => left.added.push(a.clone()),
                        (None, None) => {}
                    }
                }
                if !left.removed.is_empty() || !left.added.is_empty() {
                    learned.unmatched.push(left);
                }
            }
        }
        learned
            .rules
            .extend(found.into_iter().map(|(pattern, kind, anchors)| {
                BumpRule {
                    file: path.clone(),
                    kind,
                    pattern,
                    anchors: anchors
                        .map(|a| a.into_iter().filter(|a| !a.is_empty()).collect())
                        .map(generalize_anchors)
                        .unwrap_or_default(),
                }
            }));
    }
    learned
}

/// The prefix of `s` up to its last namespace separator (`-`, `_`, `/`,
/// `.`, `:`, `@` right after a letter or digit): `name = "archipel-a` →
/// `name = "archipel-`. Empty when there is none.
fn namespace_prefix(s: &str) -> &str {
    let mut end = 0;
    let mut prev_alnum = false;
    for (i, c) in s.char_indices() {
        if prev_alnum && matches!(c, '-' | '_' | '/' | '.' | ':' | '@') {
            end = i + c.len_utf8();
        }
        prev_alnum = c.is_alphanumeric();
    }
    &s[..end]
}

fn common_prefix<'a>(a: &'a str, b: &str) -> &'a str {
    let len = a
        .char_indices()
        .zip(b.chars())
        .take_while(|((_, x), y)| x == y)
        .last()
        .map_or(0, |((i, c), _)| i + c.len_utf8());
    &a[..len]
}

fn common_suffix<'a>(a: &'a str, b: &str) -> &'a str {
    let len: usize = a
        .chars()
        .rev()
        .zip(b.chars().rev())
        .take_while(|(x, y)| x == y)
        .map(|(c, _)| c.len_utf8())
        .sum();
    &a[a.len() - len..]
}

/// Merges anchors sharing a namespace into one glob: `name =
/// "archipel-app"` and `name = "archipel-ui"` → `name = "archipel-*"`.
/// Anchors without a shared namespace stay as they are.
pub(super) fn generalize_anchors(mut anchors: Vec<String>) -> Vec<String> {
    fn flush(group: &mut Vec<String>, prefix: &str, out: &mut Vec<String>) {
        if group.len() > 1 {
            let suffix = group
                .iter()
                .map(|a| &a[prefix.len()..])
                .reduce(common_suffix)
                .unwrap_or_default()
                .to_owned();
            out.push(format!("{prefix}*{suffix}"));
            group.clear();
        } else {
            out.append(group);
        }
    }
    anchors.sort();
    anchors.dedup();
    let mut out = Vec::new();
    let mut group: Vec<String> = Vec::new();
    let mut prefix = String::new();
    for anchor in anchors {
        if let Some(first) = group.first() {
            let base = if group.len() == 1 { first } else { &prefix };
            let shared = namespace_prefix(common_prefix(base, &anchor)).to_owned();
            if !shared.is_empty() {
                prefix = shared;
                group.push(anchor);
                continue;
            }
            flush(&mut group, &prefix, &mut out);
        }
        group.push(anchor);
    }
    flush(&mut group, &prefix, &mut out);
    out
}

/// Whether `text` matches `glob`, where `*` matches anything.
fn glob_match(glob: &str, text: &str) -> bool {
    let parts: Vec<&str> = glob.split('*').collect();
    let [first, middle @ .., last] = parts.as_slice() else {
        return glob == text;
    };
    let Some(mut rest) = text.strip_prefix(first) else {
        return false;
    };
    for part in middle {
        match rest.find(part) {
            Some(i) => rest = &rest[i + part.len()..],
            None => return false,
        }
    }
    rest.len() >= last.len() && rest.ends_with(last)
}

/// The rules of a release learned from all its commits (`diffs`, newest
/// first), which turned `old` into `new`: a bump split over several commits
/// is covered. Each file is taken from the newest commit writing the
/// version in it; a commit writing no version teaches nothing. Returns the
/// rules merged and the indices of the commits they come from.
#[must_use]
pub fn learn_from_commits<'a>(
    diffs: impl IntoIterator<Item = &'a [FileDiff]>,
    old: &Version,
    new: &Version,
) -> (Learned, Vec<usize>) {
    let mut out = Learned::default();
    let mut used = Vec::new();
    let mut files: Vec<String> = Vec::new();
    for (i, diff) in diffs.into_iter().enumerate() {
        let learned = learn_bump_rules(diff, old, new);
        let writes: Vec<&String> = learned
            .rules
            .iter()
            .filter(|r| has_version(&r.pattern) && !files.contains(&r.file))
            .map(|r| &r.file)
            .collect();
        if writes.is_empty() {
            continue;
        }
        let mine: Vec<String> = writes.into_iter().cloned().collect();
        out.rules
            .extend(learned.rules.into_iter().filter(|r| mine.contains(&r.file)));
        out.unmatched.extend(
            learned
                .unmatched
                .into_iter()
                .filter(|u| !files.contains(&u.file)),
        );
        for f in mine {
            if !files.contains(&f) {
                files.push(f);
            }
        }
        used.push(i);
    }
    (out, used)
}

/// The commit message pattern of a template's `message`, which released
/// `new`: `Bump version to 0.14.0` → `Bump version to {version}`.
#[must_use]
pub fn message_template(message: &str, new: &Version) -> String {
    substitute_version(message.trim(), new)
}

/// `pattern` with its placeholders filled for the release; `{counter}`
/// becomes `counter` + 1 (left as is when `None`).
#[must_use]
pub fn render(pattern: &str, cx: &BumpContext, counter: Option<u64>) -> String {
    tokens(pattern)
        .into_iter()
        .map(|t| match t {
            Token::Literal(s) => s.to_owned(),
            Token::Placeholder(Placeholder::Counter) => {
                counter.map_or_else(|| "{counter}".to_owned(), |c| (c + 1).to_string())
            }
            Token::Placeholder(Placeholder::Date) => cx.date.to_owned(),
            Token::Placeholder(Placeholder::Notes) => cx.notes.trim().to_owned(),
            Token::Placeholder(p) => version_part(p, cx.new).unwrap_or_default(),
        })
        .collect()
}

/// The regex matching a whole line of `pattern` holding `old`, capturing
/// the `{counter}`.
fn line_regex(pattern: &str, old: &Version) -> Option<Regex> {
    let mut re = String::from("^");
    for t in tokens(pattern) {
        match t {
            Token::Literal(s) => re.push_str(&regex::escape(s)),
            Token::Placeholder(Placeholder::Counter) => re.push_str(r"(\d+)"),
            Token::Placeholder(Placeholder::Date) => re.push_str(r"\d{4}-\d{2}-\d{2}"),
            Token::Placeholder(Placeholder::Notes) => re.push_str(".*"),
            Token::Placeholder(p) => {
                re.push_str(&regex::escape(&version_part(p, old).unwrap_or_default()));
            }
        }
    }
    re.push('$');
    Regex::new(&re).ok()
}

/// Whether line `i` of `lines` passes `anchors`: its nearest line above
/// that is neither blank nor rewritten by a rule (`rewritten`) matches one
/// of them (always, without anchors).
fn anchored(lines: &[&str], rewritten: &[bool], i: usize, anchors: &[String]) -> bool {
    anchors.is_empty()
        || (0..i)
            .rev()
            .find(|&j| !rewritten[j] && !lines[j].trim().is_empty())
            .is_some_and(|j| anchors.iter().any(|a| glob_match(a, lines[j].trim())))
}

/// Applies the `rules` of the file at `path` to its `content`: each line
/// matching a line rule (and its anchors) is rewritten, each block is
/// inserted after its anchor and the blank lines below it (unless the
/// block is already there). Line endings are kept.
#[must_use]
pub fn apply_bump_rules(
    path: &str,
    content: &str,
    rules: &[BumpRule],
    cx: &BumpContext,
) -> Applied {
    let newline = if content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let original: Vec<&str> = content.lines().collect();
    let mut lines: Vec<String> = original.iter().map(|&l| l.to_owned()).collect();
    let mut changes = 0;
    // (0-based line in the bumped file, old line, new line).
    let mut diff: Vec<(usize, Option<String>, String)> = Vec::new();
    let rules: Vec<&BumpRule> = rules.iter().filter(|r| r.file == path).collect();
    let line_rules: Vec<(&BumpRule, Regex)> = rules
        .iter()
        .filter(|r| r.kind == BumpKind::Line)
        .filter_map(|r| line_regex(&r.pattern, cx.old).map(|re| (*r, re)))
        .collect();
    let rewritten: Vec<bool> = original
        .iter()
        .map(|l| line_rules.iter().any(|(_, re)| re.is_match(l)))
        .collect();
    for (i, line) in original.iter().enumerate() {
        for (rule, re) in &line_rules {
            let Some(caps) = re.captures(line) else {
                continue;
            };
            if !anchored(&original, &rewritten, i, &rule.anchors) {
                continue;
            }
            let counter = caps.get(1).and_then(|m| m.as_str().parse().ok());
            let rendered = render(&rule.pattern, cx, counter);
            if rendered != *line {
                diff.push((i, Some((*line).to_owned()), rendered.clone()));
                lines[i] = rendered;
                changes += 1;
            }
            break;
        }
    }
    for rule in rules.iter().filter(|r| r.kind == BumpKind::Block) {
        let block = render(&rule.pattern, cx, None);
        let block: Vec<&str> = block.split('\n').collect();
        let first = block.iter().find(|l| !l.trim().is_empty());
        if first.is_some_and(|f| lines.iter().any(|l| l == f)) {
            continue;
        }
        let at = if rule.anchors.is_empty() {
            Some(0)
        } else {
            lines
                .iter()
                .position(|l| rule.anchors.iter().any(|a| glob_match(a, l.trim())))
                .map(|i| {
                    let mut j = i + 1;
                    while lines.get(j).is_some_and(|l| l.trim().is_empty()) {
                        j += 1;
                    }
                    j
                })
        };
        if let Some(at) = at {
            for c in diff.iter_mut().filter(|c| c.0 >= at) {
                c.0 += block.len();
            }
            diff.extend(
                block
                    .iter()
                    .enumerate()
                    .map(|(k, &l)| (at + k, None, l.to_owned())),
            );
            lines.splice(at..at, block.iter().map(|&l| l.to_owned()));
            changes += 1;
        }
    }
    let mut out = lines.join(newline);
    if content.ends_with('\n') {
        out.push_str(newline);
    }
    diff.sort_by_key(|c| c.0);
    Applied {
        content: out,
        changes,
        lines: diff
            .into_iter()
            .map(|(i, old, new)| ChangedLine {
                line: i + 1,
                old,
                new,
            })
            .collect(),
    }
}

/// The lines of the file at `path` still holding the `old` version after
/// the bump, when no rule covers that file: copies the template didn't
/// touch. Files the rules cover are left out, their anchors skipping other
/// packages at that version on purpose.
#[must_use]
pub fn leftover_versions(
    path: &str,
    content: &str,
    rules: &[BumpRule],
    old: &Version,
) -> Vec<Leftover> {
    if rules.iter().any(|r| r.file == path) {
        return Vec::new();
    }
    let needle = old.to_string();
    content
        .lines()
        .enumerate()
        .filter(|(_, l)| !bounded_matches(l, &needle).is_empty())
        .map(|(i, l)| Leftover {
            line: i + 1,
            text: l.trim().to_owned(),
        })
        .collect()
}

#[cfg(test)]
mod tests;

/// The file edits of a version bump ([`bump_edits`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BumpEdits {
    /// The files the rules change.
    pub edits: Vec<FileEdit>,
    /// The lines each edit changes (same order as `edits`): the diff.
    pub lines: Vec<Vec<ChangedLine>>,
    /// Files with rules that changed nothing (already bumped, or the
    /// rules no longer match): worth a warning.
    pub unchanged: Vec<String>,
    /// Files with rules that cannot be read (missing, not UTF-8).
    pub unreadable: Vec<String>,
}

/// Applies the bump `rules` to the files they name, read with `read`
/// (`None`: missing): the edits of the bump commit, each file once.
#[must_use]
pub fn bump_edits(
    rules: &[BumpRule],
    cx: &BumpContext,
    mut read: impl FnMut(&str) -> Option<Vec<u8>>,
) -> BumpEdits {
    let mut files: Vec<&str> = Vec::new();
    for rule in rules {
        if !files.contains(&rule.file.as_str()) {
            files.push(&rule.file);
        }
    }
    let mut out = BumpEdits::default();
    for file in files {
        let Some(bytes) = read(file) else {
            out.unreadable.push(file.to_owned());
            continue;
        };
        let Ok(text) = std::str::from_utf8(&bytes) else {
            out.unreadable.push(file.to_owned());
            continue;
        };
        let applied = apply_bump_rules(file, text, rules, cx);
        if applied.changes == 0 || applied.content == text {
            out.unchanged.push(file.to_owned());
        } else {
            out.lines.push(applied.lines);
            out.edits.push(FileEdit {
                path: file.to_owned(),
                contents: applied.content.into_bytes(),
                expected: bytes,
            });
        }
    }
    out
}

/// A version number in text (`1.2.3`, `1.2.3-rc.1`).
static VERSION_TEXT: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"\d+\.\d+\.\d+(?:-[0-9A-Za-z.]+)?").ok());

/// The versions written in `text`, not part of a longer number.
fn versions_in(text: &str) -> Vec<Version> {
    let Some(re) = VERSION_TEXT.as_ref() else {
        return Vec::new();
    };
    re.find_iter(text)
        .filter(|m| {
            let before = text[..m.start()].chars().next_back();
            let after = text[m.end()..].chars().next();
            !before.is_some_and(|c| c.is_ascii_digit() || c == '.')
                && !after.is_some_and(|c| c.is_ascii_digit())
        })
        .filter_map(|m| Version::parse(m.as_str()))
        .collect()
}

/// The release a bump commit made, from its `diff` and `message`: the
/// version its removed lines hold the most (the old one) and the higher
/// version its added lines hold the most (the new one), the message's own
/// version first. `None` when the commit changes no version.
#[must_use]
pub fn template_versions(diff: &[FileDiff], message: &str) -> Option<(Version, Version)> {
    let mut removed: Vec<(Version, usize)> = Vec::new();
    let mut added: Vec<(Version, usize)> = Vec::new();
    let count =
        |list: &mut Vec<(Version, usize)>, v: Version| match list.iter_mut().find(|(x, _)| *x == v)
        {
            Some((_, n)) => *n += 1,
            None => list.push((v, 1)),
        };
    for line in diff.iter().flat_map(|f| &f.hunks).flat_map(|h| &h.lines) {
        let list = match line.origin {
            LineOrigin::Removed => &mut removed,
            LineOrigin::Added => &mut added,
            LineOrigin::Context => continue,
        };
        for v in versions_in(&line.content) {
            count(list, v);
        }
    }
    let most = |list: &[(Version, usize)], keep: &dyn Fn(&Version) -> bool| {
        list.iter()
            .filter(|(v, _)| keep(v))
            .max_by_key(|(_, n)| *n)
            .map(|(v, _)| v.clone())
    };
    let in_added = |v: &Version| added.iter().any(|(x, _)| x == v);
    let in_removed = |v: &Version| removed.iter().any(|(x, _)| x == v);
    let old = most(&removed, &|v| !in_added(v))?;
    let new = versions_in(message)
        .into_iter()
        .find(|v| in_added(v) && *v > old)
        .or_else(|| most(&added, &|v| !in_removed(v) && *v > old))?;
    Some((old, new))
}

/// The lines still holding the `old` version after the bump, among the
/// `hits` of a search for it (`(path, line, text)`), in files no rule
/// covers: copies the rules miss. At most `limit`.
#[must_use]
pub fn leftover_hits(
    hits: &[(String, usize, String)],
    rules: &[BumpRule],
    old: &Version,
    limit: usize,
) -> Vec<(String, Leftover)> {
    let needle = old.to_string();
    hits.iter()
        .filter(|(path, _, _)| !rules.iter().any(|r| r.file == *path))
        .filter(|(_, _, text)| !bounded_matches(text, &needle).is_empty())
        .take(limit)
        .map(|(path, line, text)| {
            (
                path.clone(),
                Leftover {
                    line: *line,
                    text: text.trim().to_owned(),
                },
            )
        })
        .collect()
}
