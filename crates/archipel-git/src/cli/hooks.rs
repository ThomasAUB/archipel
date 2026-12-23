//! Follows the hooks of a running Git command.
//!
//! Git writes when each hook starts and ends to a trace file
//! (`GIT_TRACE2_EVENT`, git 2.22 and later); what the hooks print comes
//! through its stderr. An older git reports no hook.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use archipel_model::hooks::{HookProgress, HookRun, HookState, HookStep};

use crate::parse::hooks::{HookEvent, parse_step, parse_trace, process_of, strip_ansi};

/// Output lines kept, the last ones.
const OUTPUT_LINES: usize = 500;
/// How many times, a second apart, removing a trace still open is tried.
const REMOVE_TRIES: u32 = 30;

/// The hooks of one Git command.
pub(super) struct HookTracker {
    /// Where Git writes its events; removed with the tracker.
    trace: PathBuf,
    /// How much of the trace was read.
    read: u64,
    /// The last line of the trace, while not complete.
    trace_line: Vec<u8>,
    /// The Git process followed: the first to write. The hooks may run Git
    /// too, tracing to the same file.
    sid: Option<String>,
    /// The hook each child process of Git runs (its place in the progress).
    children: HashMap<u64, usize>,
    /// The last line printed, while not complete.
    line: Vec<u8>,
    progress: HookProgress,
    changed: bool,
}

impl HookTracker {
    /// A tracker with its trace file created, or `None` when it cannot be:
    /// the command then runs without telling about its hooks.
    pub fn new() -> Option<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let trace = std::env::temp_dir().join(format!(
            "archipel-hooks-{}-{}-{:x}.json",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos()),
        ));
        // A new file only: never one put there by someone else.
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&trace)
            .inspect_err(|e| tracing::debug!(error = %e, "hooks not followed"))
            .ok()?;
        Some(Self {
            trace,
            read: 0,
            trace_line: Vec::new(),
            sid: None,
            children: HashMap::new(),
            line: Vec::new(),
            progress: HookProgress::default(),
            changed: false,
        })
    }

    /// The value of `GIT_TRACE2_EVENT` for the command.
    pub fn trace(&self) -> &Path {
        &self.trace
    }

    /// Whether a hook is running.
    pub fn running(&self) -> bool {
        self.progress.running()
    }

    /// The Git process followed, once it wrote to the trace.
    pub fn git_process(&mut self) -> Option<u32> {
        self.poll();
        process_of(self.sid.as_deref()?)
    }

    /// The progress, when it changed since the last call.
    pub fn take_change(&mut self) -> Option<HookProgress> {
        std::mem::take(&mut self.changed).then(|| self.progress.clone())
    }

    /// The command ended: reads what is left.
    pub fn end(&mut self) {
        self.poll();
        let rest = std::mem::take(&mut self.line);
        if !rest.is_empty() {
            self.print(&rest);
        }
        if !self.progress.hooks.is_empty() {
            self.progress.ended = true;
            self.changed = true;
        }
    }

    /// Reads what Git added to the trace.
    pub fn poll(&mut self) {
        let mut added = Vec::new();
        let read = File::open(&self.trace).and_then(|mut f| {
            f.seek(SeekFrom::Start(self.read))?;
            f.read_to_end(&mut added)
        });
        // A failed read is tried again at the next poll.
        let Ok(n) = read else { return };
        self.read += n as u64;
        self.trace_line.extend(added);
        for line in complete_lines(&mut self.trace_line) {
            self.traced(&String::from_utf8_lossy(&line));
        }
    }

    fn traced(&mut self, line: &str) {
        let Some((sid, event)) = parse_trace(line) else {
            return;
        };
        if *self.sid.get_or_insert_with(|| sid.clone()) != sid {
            return;
        }
        match event {
            Some(HookEvent::Started { child, name }) => {
                self.children.insert(child, self.progress.hooks.len());
                self.progress.hooks.push(HookRun {
                    name,
                    state: HookState::Running,
                    steps: Vec::new(),
                });
                self.changed = true;
            }
            Some(HookEvent::Exited { child, code }) => {
                let hook = self
                    .children
                    .remove(&child)
                    .and_then(|i| self.progress.hooks.get_mut(i));
                if let Some(hook) = hook {
                    let state = if code == 0 {
                        HookState::Passed
                    } else {
                        HookState::Failed
                    };
                    hook.state = state;
                    // A step without result: the hook stopped in it.
                    for step in &mut hook.steps {
                        if step.state == HookState::Running {
                            step.state = state;
                        }
                    }
                    self.changed = true;
                }
            }
            None => {}
        }
    }

    /// Takes what the command wrote on stderr, as it comes.
    pub fn printed(&mut self, bytes: &[u8]) {
        // Read first: a hook is traced before it can print.
        self.poll();
        self.line.extend_from_slice(bytes);
        for line in complete_lines(&mut self.line) {
            self.print(&line);
        }
        // A check is announced by a line completed with its result.
        let partial = strip_ansi(&String::from_utf8_lossy(&self.line));
        if let Some((name, HookState::Running)) = parse_step(&partial) {
            self.step(name, HookState::Running);
        }
    }

    fn print(&mut self, line: &[u8]) {
        // Printed by Git itself, before any hook.
        if self.progress.hooks.is_empty() {
            return;
        }
        let line = strip_ansi(&String::from_utf8_lossy(line));
        // A progress bar rewrites its line: only its last state counts.
        let line = line.trim_end();
        let line = line.rsplit('\r').next().unwrap_or(line);
        match parse_step(line) {
            Some((name, state)) if state != HookState::Running => self.step(name, state),
            _ => {
                let output = &mut self.progress.output;
                if line.is_empty() && output.last().is_none_or(String::is_empty) {
                    return;
                }
                output.push(line.to_owned());
                let extra = output.len().saturating_sub(OUTPUT_LINES);
                output.drain(..extra);
                self.changed = true;
            }
        }
    }

    /// Sets the state of the step `name` of the last hook, a new one unless
    /// it is running.
    fn step(&mut self, name: &str, state: HookState) {
        let Some(hook) = self.progress.hooks.last_mut() else {
            return;
        };
        let running = hook
            .steps
            .iter_mut()
            .find(|s| s.state == HookState::Running && s.name == name);
        match running {
            Some(step) if step.state == state => return,
            Some(step) => step.state = state,
            None => hook.steps.push(HookStep {
                name: name.to_owned(),
                state,
            }),
        }
        self.changed = true;
    }
}

impl Drop for HookTracker {
    fn drop(&mut self) {
        if std::fs::remove_file(&self.trace).is_ok() {
            return;
        }
        // Windows keeps it while a process has it open (a hook left to end,
        // the maintenance git runs after a commit): tried again for a while.
        let trace = std::mem::take(&mut self.trace);
        std::thread::spawn(move || {
            for _ in 0..REMOVE_TRIES {
                std::thread::sleep(Duration::from_secs(1));
                if std::fs::remove_file(&trace).is_ok() {
                    return;
                }
            }
        });
    }
}

/// Takes the complete lines out of `buffer`, without their line feed.
fn complete_lines(buffer: &mut Vec<u8>) -> Vec<Vec<u8>> {
    let Some(end) = buffer.iter().rposition(|b| *b == b'\n') else {
        return Vec::new();
    };
    let rest = buffer.split_off(end + 1);
    let mut complete = std::mem::replace(buffer, rest);
    complete.pop();
    complete
        .split(|b| *b == b'\n')
        .map(<[u8]>::to_vec)
        .collect()
}
