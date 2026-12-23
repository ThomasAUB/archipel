//! Parsers of what tells how the hooks of a Git command go: the trace2
//! events of Git and the lines of the pre-commit framework.

use archipel_model::hooks::HookState;

/// Shortest line pre-commit writes for a check still running: it pads them
/// to 80 columns, the result included.
const MIN_STEP_WIDTH: usize = 70;

/// A hook starting or ending, as Git traces it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HookEvent {
    /// Git started a hook.
    Started {
        /// Number of the child process, unique in its Git process.
        child: u64,
        /// Name of the hook.
        name: String,
    },
    /// A child process of Git ended (a hook or not).
    Exited {
        /// Number of the child process.
        child: u64,
        /// Its exit code.
        code: i64,
    },
}

/// Parses one line of `GIT_TRACE2_EVENT`: the id of the Git process that
/// wrote it, and what it says about hooks.
#[must_use]
pub fn parse_trace(line: &str) -> Option<(String, Option<HookEvent>)> {
    let json: serde_json::Value = serde_json::from_str(line).ok()?;
    let sid = json["sid"].as_str()?.to_owned();
    let child = json["child_id"].as_u64();
    let event = match (json["event"].as_str(), child) {
        (Some("child_start"), Some(child)) if json["child_class"] == "hook" => {
            json["hook_name"].as_str().map(|name| HookEvent::Started {
                child,
                name: name.to_owned(),
            })
        }
        (Some("child_exit"), Some(child)) => Some(HookEvent::Exited {
            child,
            code: json["code"].as_i64().unwrap_or(-1),
        }),
        _ => None,
    };
    Some((sid, event))
}

/// The process id in the id Git traces itself with
/// (`20261223T152813.818076Z-H78b61bd0-P00007420`, hexadecimal; that of a
/// Git started by another one follows its parent's after a `/`).
#[must_use]
pub fn process_of(sid: &str) -> Option<u32> {
    let (_, pid) = sid.rsplit('/').next()?.rsplit_once("-P")?;
    u32::from_str_radix(pid, 16).ok()
}

/// Parses a line of the pre-commit framework, complete or not:
/// `trim trailing whitespace......Passed`, without its result while the
/// check runs. The name and where it stands.
#[must_use]
pub fn parse_step(line: &str) -> Option<(&str, HookState)> {
    let line = line.trim();
    if line.chars().count() < MIN_STEP_WIDTH {
        return None;
    }
    let (rest, state) = [
        ("Passed", HookState::Passed),
        ("Failed", HookState::Failed),
        ("Skipped", HookState::Skipped),
    ]
    .into_iter()
    .find_map(|(word, state)| Some((line.strip_suffix(word)?, state)))
    .unwrap_or((line, HookState::Running));
    // Why it was skipped: `...(no files to check)Skipped`.
    let rest = match rest.strip_suffix(')').and_then(|r| r.rsplit_once('(')) {
        Some((before, _)) if state == HookState::Skipped => before,
        _ => rest,
    };
    let name = rest.trim_end_matches('.');
    (!name.is_empty() && rest.len() - name.len() >= 3).then_some((name, state))
}

/// `line` without its terminal colors and styles (`ESC [ … letter`).
#[must_use]
pub fn strip_ansi(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
        } else if chars.next() == Some('[') {
            // The sequence ends with its first letter.
            let _ = chars.find(char::is_ascii_alphabetic);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn padded(name: &str, end: &str) -> String {
        format!("{name}{}{end}", ".".repeat(79 - name.len() - end.len()))
    }

    #[test]
    fn steps_of_pre_commit() {
        for (end, state) in [
            ("Passed", HookState::Passed),
            ("Failed", HookState::Failed),
            ("(no files to check)Skipped", HookState::Skipped),
            ("Skipped", HookState::Skipped),
        ] {
            assert_eq!(
                parse_step(&padded("cargo fmt (all)", end)),
                Some(("cargo fmt (all)", state)),
                "{end}"
            );
        }
        // Still running: the result is not written yet.
        let running = format!("slow check{}", ".".repeat(63));
        assert_eq!(
            parse_step(&running),
            Some(("slow check", HookState::Running))
        );
    }

    #[test]
    fn other_lines_are_no_steps() {
        assert_eq!(parse_step("- hook id: fmt"), None);
        assert_eq!(parse_step("Installing..."), None);
        assert_eq!(parse_step(&".".repeat(79)), None);
        assert_eq!(parse_step(&"a long line of text ".repeat(5)), None);
    }

    #[test]
    fn hooks_in_the_trace() {
        let start = r#"{"event":"child_start","sid":"S1","child_id":0,"child_class":"hook","hook_name":"pre-commit","argv":["x"]}"#;
        assert_eq!(
            parse_trace(start),
            Some((
                "S1".into(),
                Some(HookEvent::Started {
                    child: 0,
                    name: "pre-commit".into()
                })
            ))
        );
        let exit = r#"{"event":"child_exit","sid":"S1","child_id":0,"pid":1,"code":1}"#;
        assert_eq!(
            parse_trace(exit),
            Some(("S1".into(), Some(HookEvent::Exited { child: 0, code: 1 })))
        );
        let other = r#"{"event":"child_start","sid":"S1/S2","child_id":0,"child_class":"?"}"#;
        assert_eq!(parse_trace(other), Some(("S1/S2".into(), None)));
        assert_eq!(parse_trace("not json"), None);
    }

    #[test]
    fn process_in_the_trace_id() {
        let sid = "20261223T152813.818076Z-H78b61bd0-P00007420";
        assert_eq!(process_of(sid), Some(0x7420));
        assert_eq!(process_of(&format!("{sid}/x-H1-P0000000a")), Some(10));
        assert_eq!(process_of("S1"), None);
    }

    #[test]
    fn colors_are_removed() {
        assert_eq!(strip_ansi("\u{1b}[42mPassed\u{1b}[m!"), "Passed!");
        assert_eq!(strip_ansi("plain"), "plain");
    }
}
