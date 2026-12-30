// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! [`ProcessRunner`]: starting a runner CLI and turning its output into
//! [`RunEvent`]s (ADR-012).
//!
//! A CLI runner (T2.4, T2.5) builds a [`ProcessSpec`] (program, argument
//! vector, its own environment variables, the text for stdin, a
//! [`LineParser`]) and calls [`ProcessRunner::start`], which:
//!
//! - checks the working folder with the policy (`check_read`);
//! - builds the environment: this process's, minus the app's own secrets
//!   ([`is_own_secret`]), plus the spec's variables. The MCP token is never
//!   added here: only the runner's inline config carries it;
//! - starts the program through [`core_system::user_process::spawn_piped`]:
//!   piped stdio, no console window, the whole tree in a Job Object with
//!   `KILL_ON_JOB_CLOSE`, created suspended and resumed only once in the
//!   job, and, when the app is elevated, as a child of Explorer with the
//!   user's ordinary rights;
//! - writes stdin on its own thread, reads stdout line by line on another
//!   (each line through the parser, events into a channel), keeps the last
//!   16 KB of stderr;
//! - stops the tree on cancel, at the overall timeout (default 30 min) and
//!   at the idle timeout (no output for 10 min, and always longer than the
//!   approval wait, during which a CLI prints nothing).

use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use core_system::user_process::{self, PipedChild, PipedCommand};

use super::{Availability, Canceller, ExitOutcome, RunEvent, RunExit, RunHandle, RunnerError};
use crate::policy::PathPolicy;

/// How often the supervisor checks for exit, cancel and the time limits.
const POLL: Duration = Duration::from_millis(50);
/// Most bytes of stderr kept (the end).
pub const STDERR_TAIL: usize = 16 * 1024;
/// Longest stdout line passed to the parser; the rest of a longer line is
/// dropped (a runaway line can't exhaust memory).
pub const MAX_LINE: usize = 4 * 1024 * 1024;
/// How long the output is still read after the process tree has ended.
const DRAIN: Duration = Duration::from_secs(2);
/// How much longer than the approval wait the idle limit is at least.
const IDLE_MARGIN: Duration = Duration::from_secs(120);

/// The sentence used when the app is elevated and can't start runners
/// de-elevated (ADR-012's fallback).
pub const ELEVATED_UNAVAILABLE: &str = "Agents can't start while the app runs as administrator";

/// Turns one line of a runner's stdout into events (none, one or more).
/// One parser per run, so it may keep state between lines.
pub trait LineParser: Send {
    /// The events of `line` (without its line break).
    fn parse_line(&mut self, line: &str) -> Vec<RunEvent>;

    /// Checked after each line: a reason to stop the run at once (e.g. the
    /// runner reports tools its lock-down should have removed). The tree is
    /// ended and the run fails with this sentence.
    fn abort_reason(&self) -> Option<String> {
        None
    }
}

impl<F: FnMut(&str) -> Vec<RunEvent> + Send> LineParser for F {
    fn parse_line(&mut self, line: &str) -> Vec<RunEvent> {
        self(line)
    }
}

/// Time limits of a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timeouts {
    /// The longest a run may take.
    pub overall: Duration,
    /// The longest it may print nothing (stdout or stderr).
    pub idle: Duration,
    /// How long the program may keep running after its parser reported
    /// [`RunEvent::Finished`]; then its tree is ended and the run still
    /// counts as completed. `None`: no limit (OpenCode sometimes doesn't
    /// exit after its last step, ADR-006).
    pub after_finish: Option<Duration>,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            overall: Duration::from_secs(30 * 60),
            idle: Duration::from_secs(10 * 60),
            after_finish: None,
        }
    }
}

impl Timeouts {
    /// These limits, with the idle limit raised above `approval_wait`: while
    /// a change waits for the user, the CLI prints nothing, and the run
    /// must not be stopped for that.
    pub fn with_approval_wait(self, approval_wait: Duration) -> Self {
        Self {
            idle: self.idle.max(approval_wait.saturating_add(IDLE_MARGIN)),
            ..self
        }
    }
}

/// One program to run, as a CLI runner configures it.
pub struct ProcessSpec {
    /// The program (absolute path to an `.exe`).
    pub program: PathBuf,
    /// The arguments, exactly (quoted for Windows when started).
    pub args: Vec<OsString>,
    /// The working folder; checked with the policy at start.
    pub cwd: PathBuf,
    /// Variables the runner sets itself (added to the inherited ones).
    pub env: Vec<(OsString, OsString)>,
    /// Written to stdin, then stdin is closed.
    pub stdin: String,
    /// Turns stdout lines into events.
    pub parser: Box<dyn LineParser>,
    /// Time limits.
    pub timeouts: Timeouts,
    /// Texts that must not appear in the stderr tail or in error messages
    /// (the run's MCP token); each is replaced with `[redacted]`.
    pub secrets: Vec<String>,
}

impl std::fmt::Debug for ProcessSpec {
    // Arguments may hold the inline config with the token: not shown.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProcessSpec")
            .field("program", &self.program)
            .field("args", &format_args!("<{} arguments>", self.args.len()))
            .field("cwd", &self.cwd)
            .field("env", &self.env.iter().map(|(n, _)| n).collect::<Vec<_>>())
            .field("timeouts", &self.timeouts)
            .finish_non_exhaustive()
    }
}

/// Whether an environment variable of the app's own must not reach a
/// runner: anything named `UTILITY_*` or `WAIOU_*` holding a token, secret,
/// key or password (the same rule as `run_command`).
pub fn is_own_secret(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    (upper.starts_with("UTILITY_") || upper.starts_with("WAIOU_"))
        && ["TOKEN", "SECRET", "KEY", "PASSWORD", "BEARER"]
            .iter()
            .any(|word| upper.contains(word))
}

/// The child's environment: `base` without the app's secrets, then
/// `extra` (replacing a variable of the same name, ignoring case).
pub fn child_env(
    base: &[(OsString, OsString)],
    extra: &[(OsString, OsString)],
) -> Vec<(OsString, OsString)> {
    let key = |name: &OsString| name.to_string_lossy().to_ascii_uppercase();
    let mut env: Vec<(OsString, OsString)> = base
        .iter()
        .filter(|(name, _)| !is_own_secret(&name.to_string_lossy()))
        .filter(|(name, _)| !extra.iter().any(|(e, _)| key(e) == key(name)))
        .cloned()
        .collect();
    env.extend(extra.iter().cloned());
    env
}

/// Replaces every secret in `text` with `[redacted]`.
pub fn redact(text: &str, secrets: &[String]) -> String {
    secrets
        .iter()
        .filter(|s| !s.is_empty())
        .fold(text.to_owned(), |text, secret| {
            text.replace(secret.as_str(), "[redacted]")
        })
}

/// Whether runners are started as children of Explorer, from whether the
/// app has rights to shed and whether Explorer can be the parent. `Err` is
/// the reason runners are unavailable (ADR-012's fallback).
pub fn spawn_mode(
    sheds_rights: bool,
    explorer_parent: impl FnOnce() -> Result<(), String>,
) -> Result<bool, String> {
    if !sheds_rights {
        return Ok(false);
    }
    match explorer_parent() {
        Ok(()) => Ok(true),
        Err(why) => Err(format!("{ELEVATED_UNAVAILABLE}: {why}.")),
    }
}

/// Starts runner programs (see the module documentation).
#[derive(Clone)]
pub struct ProcessRunner {
    base_env: Vec<(OsString, OsString)>,
    sheds_rights: fn() -> bool,
    explorer_parent: fn() -> Result<(), String>,
}

impl std::fmt::Debug for ProcessRunner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProcessRunner").finish_non_exhaustive()
    }
}

impl Default for ProcessRunner {
    fn default() -> Self {
        Self::new()
    }
}

impl ProcessRunner {
    /// Inherits this process's environment (read now) and its real
    /// elevation.
    pub fn new() -> Self {
        Self {
            base_env: std::env::vars_os().collect(),
            sheds_rights: user_process::sheds_rights,
            explorer_parent: user_process::check_explorer_parent,
        }
    }

    /// Uses `base` as the inherited environment instead (tests).
    pub fn with_base_env(mut self, base: Vec<(OsString, OsString)>) -> Self {
        self.base_env = base;
        self
    }

    /// Uses these checks for "the app is elevated" and "Explorer can be the
    /// parent" (tests; CI runs elevated).
    pub fn with_elevation(
        mut self,
        sheds_rights: fn() -> bool,
        explorer_parent: fn() -> Result<(), String>,
    ) -> Self {
        self.sheds_rights = sheds_rights;
        self.explorer_parent = explorer_parent;
        self
    }

    /// Whether runs can start as far as rights go: part of every CLI
    /// runner's `check_available`.
    pub fn availability(&self) -> Availability {
        match spawn_mode((self.sheds_rights)(), self.explorer_parent) {
            Ok(_) => Availability::Ready { version: None },
            Err(reason) => Availability::Unavailable { reason },
        }
    }

    /// Checks the working folder with the policy (read access is enough:
    /// the runner changes nothing itself).
    pub fn check_cwd(policy: &PathPolicy, cwd: &Path) -> Result<PathBuf, RunnerError> {
        let checked = policy
            .check_read(cwd)
            .map_err(|err| RunnerError::Refused(format!("The working folder is refused: {err}")))?;
        if !checked.is_dir() {
            return Err(RunnerError::Refused(format!(
                "The working folder {} doesn't exist.",
                checked.display()
            )));
        }
        Ok(checked)
    }

    /// Starts `spec` (see the module documentation).
    pub fn start(
        &self,
        policy: &PathPolicy,
        spec: ProcessSpec,
    ) -> Result<ProcessHandle, RunnerError> {
        let cwd = Self::check_cwd(policy, &spec.cwd)?;
        let from_explorer = spawn_mode((self.sheds_rights)(), self.explorer_parent)
            .map_err(RunnerError::Unavailable)?;
        let env = child_env(&self.base_env, &spec.env);
        let mut child = user_process::spawn_piped(&PipedCommand {
            program: &spec.program,
            args: &spec.args,
            cwd: &cwd,
            env: &env,
            from_explorer,
        })
        .map_err(|why| RunnerError::Start(redact(&why, &spec.secrets)))?;
        Ok(ProcessHandle::supervise(&mut child, spec).attach(child))
    }
}

// ------------------------------------------------------------------ handle

/// What the readers tell the supervisor.
enum Msg {
    Event(RunEvent),
    Abort(String),
    StdoutClosed,
}

/// Why the supervisor stopped the tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    Exited(u32),
    Cancelled,
    Overall,
    Idle,
    WaitTimeout,
    /// Still running [`Timeouts::after_finish`] after it finished.
    StalledAfterFinish,
    /// The parser asked to stop ([`LineParser::abort_reason`]).
    Aborted,
}

/// The shared end result, filled once by the supervisor.
type Done = Arc<(Mutex<Option<RunExit>>, Condvar)>;

/// A run started by [`ProcessRunner`].
pub struct ProcessHandle {
    events: Receiver<RunEvent>,
    cancel: Canceller,
    wait_timeout: Canceller,
    done: Done,
    supervisor: Option<JoinHandle<()>>,
    /// Filled by [`attach`](Self::attach); the supervisor holds its own
    /// reference.
    child: Option<Arc<PipedChild>>,
}

impl std::fmt::Debug for ProcessHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProcessHandle").finish_non_exhaustive()
    }
}

/// Keeps the last `cap` bytes written to it.
struct Tail {
    buf: Vec<u8>,
    cap: usize,
}

impl Tail {
    fn push(&mut self, chunk: &[u8]) {
        self.buf.extend_from_slice(chunk);
        if self.buf.len() > self.cap.saturating_mul(2) {
            let cut = self.buf.len() - self.cap;
            self.buf.drain(..cut);
        }
    }

    fn text(&self) -> String {
        let start = self.buf.len().saturating_sub(self.cap);
        String::from_utf8_lossy(&self.buf[start..]).into_owned()
    }
}

/// Milliseconds since `start`, for the shared "last output" clock.
fn since(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// Reads one line of at most [`MAX_LINE`] bytes (the rest of a longer line
/// is dropped); `None` at the end.
fn read_line_capped(
    reader: &mut impl BufRead,
    line: &mut Vec<u8>,
    on_data: &impl Fn(),
) -> Option<()> {
    line.clear();
    let mut any = false;
    loop {
        let (used, done) = {
            let buf = reader.fill_buf().ok()?;
            if buf.is_empty() {
                return any.then_some(());
            }
            any = true;
            on_data();
            match buf.iter().position(|&b| b == b'\n') {
                Some(at) => {
                    let room = MAX_LINE.saturating_sub(line.len());
                    line.extend_from_slice(&buf[..at.min(room)]);
                    (at + 1, true)
                }
                None => {
                    let room = MAX_LINE.saturating_sub(line.len());
                    line.extend_from_slice(&buf[..buf.len().min(room)]);
                    (buf.len(), false)
                }
            }
        };
        reader.consume(used);
        if done {
            return Some(());
        }
    }
}

fn stdout_reader(
    stdout: std::fs::File,
    mut parser: Box<dyn LineParser>,
    tx: Sender<Msg>,
    start: Instant,
    last_output: Arc<AtomicU64>,
) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let mut reader = BufReader::with_capacity(64 * 1024, stdout);
        let mut line = Vec::new();
        let touch = || last_output.store(since(start), Ordering::SeqCst);
        while read_line_capped(&mut reader, &mut line, &touch).is_some() {
            let text = String::from_utf8_lossy(&line);
            let text = text.trim_end_matches('\r');
            if text.trim().is_empty() {
                continue;
            }
            for event in parser.parse_line(text) {
                if tx.send(Msg::Event(event)).is_err() {
                    return;
                }
            }
            if let Some(reason) = parser.abort_reason() {
                let _ = tx.send(Msg::Abort(reason));
                return;
            }
        }
        let _ = tx.send(Msg::StdoutClosed);
    })
}

fn stderr_reader(
    mut stderr: std::fs::File,
    tail: Arc<Mutex<Tail>>,
    start: Instant,
    last_output: Arc<AtomicU64>,
) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let mut chunk = [0u8; 8192];
        while let Ok(read) = stderr.read(&mut chunk) {
            if read == 0 {
                break;
            }
            last_output.store(since(start), Ordering::SeqCst);
            if let Ok(mut tail) = tail.lock() {
                tail.push(&chunk[..read]);
            }
        }
    })
}

/// The last non-empty line of `text`, at most 300 characters.
fn last_line(text: &str) -> Option<String> {
    let line = text.lines().rev().find(|l| !l.trim().is_empty())?.trim();
    Some(line.chars().take(300).collect())
}

/// How the run ended, from why it stopped and what it said.
fn outcome(stop: Stop, finished: bool, stderr_tail: &str) -> ExitOutcome {
    match stop {
        Stop::Cancelled => ExitOutcome::Cancelled,
        Stop::Overall | Stop::WaitTimeout => ExitOutcome::TimedOut { idle: false },
        Stop::Idle => ExitOutcome::TimedOut { idle: true },
        Stop::Exited(0) if finished => ExitOutcome::Completed,
        Stop::StalledAfterFinish => ExitOutcome::Completed,
        Stop::Aborted => ExitOutcome::Failed {
            message: "The run was stopped.".to_owned(),
        },
        Stop::Exited(0) => ExitOutcome::Failed {
            message: "The runner ended without finishing its answer.".to_owned(),
        },
        Stop::Exited(code) => ExitOutcome::Failed {
            message: match last_line(stderr_tail) {
                Some(line) => format!("The runner stopped with exit code {code}: {line}"),
                None => format!("The runner stopped with exit code {code}."),
            },
        },
    }
}

/// The closing error event of a run that did not complete.
fn closing_error(outcome: &ExitOutcome, timeouts: Timeouts) -> Option<RunEvent> {
    let minutes = |d: Duration| d.as_secs().div_ceil(60).max(1);
    let message = match outcome {
        ExitOutcome::Completed => return None,
        ExitOutcome::Cancelled => "The run was stopped.".to_owned(),
        ExitOutcome::TimedOut { idle: true } => format!(
            "The run was stopped: the runner printed nothing for {} minutes.",
            minutes(timeouts.idle)
        ),
        ExitOutcome::TimedOut { idle: false } => format!(
            "The run was stopped: it took longer than {} minutes.",
            minutes(timeouts.overall)
        ),
        ExitOutcome::Failed { message } => message.clone(),
    };
    Some(RunEvent::Error { message })
}

impl ProcessHandle {
    /// Starts the threads around `child` and returns the handle (without
    /// the child; see [`attach`](Self::attach)).
    fn supervise(child: &mut PipedChild, spec: ProcessSpec) -> Supervising {
        let start = Instant::now();
        let last_output = Arc::new(AtomicU64::new(0));
        let (internal_tx, internal_rx) = mpsc::channel();
        let (public_tx, public_rx) = mpsc::channel();
        let stderr_tail = Arc::new(Mutex::new(Tail {
            buf: Vec::new(),
            cap: STDERR_TAIL,
        }));

        if let Some(mut stdin) = child.take_stdin() {
            let text = spec.stdin;
            std::thread::spawn(move || {
                // A program that exits without reading stdin is not an error.
                let _ = stdin.write_all(text.as_bytes());
                // Dropped: end of input.
            });
        }
        let stdout = child
            .take_stdout()
            .map(|out| stdout_reader(out, spec.parser, internal_tx, start, last_output.clone()));
        let stderr = child
            .take_stderr()
            .map(|err| stderr_reader(err, stderr_tail.clone(), start, last_output.clone()));

        Supervising {
            state: SupervisorState {
                start,
                last_output,
                internal_rx,
                public_tx,
                stderr_tail,
                stdout,
                stderr,
                timeouts: spec.timeouts,
                secrets: spec.secrets,
            },
            public_rx,
        }
    }
}

/// A handle being put together: the threads run, the supervisor starts
/// once the child is attached.
struct Supervising {
    state: SupervisorState,
    public_rx: Receiver<RunEvent>,
}

impl Supervising {
    fn attach(self, child: PipedChild) -> ProcessHandle {
        let child = Arc::new(child);
        let cancel = Canceller::new();
        let wait_timeout = Canceller::new();
        let done: Done = Arc::new((Mutex::new(None), Condvar::new()));
        let supervisor = {
            let child = child.clone();
            let cancel = cancel.clone();
            let wait_timeout = wait_timeout.clone();
            let done = done.clone();
            let state = self.state;
            std::thread::spawn(move || state.run(&child, &cancel, &wait_timeout, &done))
        };
        ProcessHandle {
            events: self.public_rx,
            cancel,
            wait_timeout,
            done,
            supervisor: Some(supervisor),
            child: Some(child),
        }
    }
}

/// Everything the supervisor thread owns.
struct SupervisorState {
    start: Instant,
    last_output: Arc<AtomicU64>,
    internal_rx: Receiver<Msg>,
    public_tx: Sender<RunEvent>,
    stderr_tail: Arc<Mutex<Tail>>,
    stdout: Option<JoinHandle<()>>,
    stderr: Option<JoinHandle<()>>,
    timeouts: Timeouts,
    secrets: Vec<String>,
}

impl SupervisorState {
    /// Forwards one reader message; `true` when stdout closed (or the
    /// parser asked to stop, kept in `abort`).
    fn forward(
        &self,
        msg: Msg,
        finished: &mut Option<Instant>,
        abort: &mut Option<String>,
    ) -> bool {
        match msg {
            Msg::Event(event) => {
                if matches!(event, RunEvent::Finished { .. }) && finished.is_none() {
                    *finished = Some(Instant::now());
                }
                let event = match event {
                    RunEvent::Error { message } => RunEvent::Error {
                        message: redact(&message, &self.secrets),
                    },
                    other => other,
                };
                let _ = self.public_tx.send(event);
                false
            }
            Msg::Abort(reason) => {
                *abort = Some(redact(&reason, &self.secrets));
                true
            }
            Msg::StdoutClosed => true,
        }
    }

    fn run(self, child: &PipedChild, cancel: &Canceller, wait_timeout: &Canceller, done: &Done) {
        let mut finished: Option<Instant> = None;
        let mut abort: Option<String> = None;
        let mut stdout_closed = false;
        let stop = loop {
            if !stdout_closed {
                match self.internal_rx.recv_timeout(POLL) {
                    Ok(msg) => stdout_closed = self.forward(msg, &mut finished, &mut abort),
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => stdout_closed = true,
                }
            } else {
                std::thread::sleep(POLL);
            }
            if abort.is_some() {
                break Stop::Aborted;
            }
            if let Some(code) = child.wait(0) {
                break Stop::Exited(code);
            }
            if wait_timeout.is_cancelled() {
                break Stop::WaitTimeout;
            }
            if cancel.is_cancelled() {
                break Stop::Cancelled;
            }
            let elapsed = self.start.elapsed();
            if elapsed >= self.timeouts.overall {
                break Stop::Overall;
            }
            let quiet = elapsed.saturating_sub(Duration::from_millis(
                self.last_output.load(Ordering::SeqCst),
            ));
            if quiet >= self.timeouts.idle {
                break Stop::Idle;
            }
            if let (Some(at), Some(grace)) = (finished, self.timeouts.after_finish)
                && at.elapsed() >= grace
            {
                break Stop::StalledAfterFinish;
            }
        };
        // The whole tree on a stop; whatever the runner left behind
        // otherwise. Either way the pipes close.
        child.kill_tree();
        let _ = child.wait(5_000);

        // The rest of the output, for a short while.
        let deadline = Instant::now() + DRAIN;
        while !stdout_closed {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.internal_rx.recv_timeout(left) {
                Ok(msg) => stdout_closed = self.forward(msg, &mut finished, &mut abort),
                Err(_) => break,
            }
        }
        for reader in [self.stdout, self.stderr].into_iter().flatten() {
            while !reader.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            if reader.is_finished() {
                let _ = reader.join();
            }
            // Otherwise left behind: something outside the tree still
            // holds the pipe; the thread ends when it lets go.
        }
        let stderr_tail = self
            .stderr_tail
            .lock()
            .map(|tail| redact(&tail.text(), &self.secrets))
            .unwrap_or_default();

        let outcome = match (stop, abort) {
            (Stop::Aborted, Some(message)) => ExitOutcome::Failed { message },
            _ => outcome(stop, finished.is_some(), &stderr_tail),
        };
        if let Some(event) = closing_error(&outcome, self.timeouts) {
            let _ = self.public_tx.send(event);
        }
        let exit = RunExit {
            outcome,
            code: match stop {
                Stop::Exited(code) => Some(code),
                _ => None,
            },
            stderr_tail,
            duration_ms: since(self.start),
        };
        let (slot, ready) = &**done;
        if let Ok(mut slot) = slot.lock() {
            *slot = Some(exit);
        }
        ready.notify_all();
        // `public_tx` drops here: `events()` returns `None` after the last.
    }
}

impl ProcessHandle {
    /// The runner's process id (for diagnostics).
    pub fn pid(&self) -> Option<u32> {
        self.child.as_ref().map(|child| child.pid())
    }

    /// Waits for the supervisor's result up to `timeout`.
    fn result_within(&self, timeout: Duration) -> Option<RunExit> {
        let (slot, ready) = &*self.done;
        let guard = slot.lock().ok()?;
        let (guard, _) = ready
            .wait_timeout_while(guard, timeout, |exit| exit.is_none())
            .ok()?;
        guard.clone()
    }
}

impl RunHandle for ProcessHandle {
    fn events(&mut self) -> Option<RunEvent> {
        self.events.recv().ok()
    }

    fn cancel(&self) {
        self.cancel.cancel();
    }

    fn canceller(&self) -> Canceller {
        self.cancel.clone()
    }

    fn wait(mut self: Box<Self>, timeout: Duration) -> RunExit {
        let exit = self.result_within(timeout).or_else(|| {
            self.wait_timeout.cancel();
            self.result_within(Duration::from_secs(15))
        });
        if let Some(supervisor) = self.supervisor.take()
            && supervisor.is_finished()
        {
            let _ = supervisor.join();
        }
        exit.unwrap_or_else(|| {
            // The supervisor is stuck; end the tree from here.
            if let Some(child) = &self.child {
                child.kill_tree();
            }
            RunExit {
                outcome: ExitOutcome::Failed {
                    message: "The runner did not stop in time.".to_owned(),
                },
                code: None,
                stderr_tail: String::new(),
                duration_ms: 0,
            }
        })
    }
}

impl Drop for ProcessHandle {
    fn drop(&mut self) {
        // Dropping a handle stops the run; the job ends the tree once the
        // supervisor lets go of the child too.
        self.cancel.cancel();
        if let Some(child) = &self.child {
            child.kill_tree();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(pairs: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
        pairs
            .iter()
            .map(|(n, v)| (OsString::from(n), OsString::from(v)))
            .collect()
    }

    #[test]
    fn own_secrets_are_kept_out_of_the_environment() {
        for name in [
            "UTILITY_MCP_TOKEN",
            "utility_token",
            "UTILITY_API_KEY",
            "WAIOU_SECRET",
            "UTILITY_BEARER",
        ] {
            assert!(is_own_secret(name), "{name}");
        }
        for name in ["PATH", "UTILITY_LOG", "USERPROFILE", "ANTHROPIC_API_KEY"] {
            assert!(!is_own_secret(name), "{name}");
        }
    }

    #[test]
    fn child_env_drops_secrets_and_lets_the_runner_override() {
        let base = os(&[
            ("PATH", r"C:\bin"),
            ("UTILITY_MCP_TOKEN", "tok"),
            ("mcp_tool_timeout", "1"),
        ]);
        let extra = os(&[("MCP_TOOL_TIMEOUT", "720000")]);
        let env = child_env(&base, &extra);
        assert_eq!(
            env,
            os(&[("PATH", r"C:\bin"), ("MCP_TOOL_TIMEOUT", "720000")])
        );
    }

    #[test]
    fn idle_limit_stays_above_the_approval_wait() {
        let default = Timeouts::default();
        assert_eq!(default.overall, Duration::from_secs(1800));
        assert_eq!(default.idle, Duration::from_secs(600));
        let raised = default.with_approval_wait(Duration::from_secs(600));
        assert_eq!(raised.idle, Duration::from_secs(720));
        assert_eq!(raised.overall, default.overall);
        let short = default.with_approval_wait(Duration::from_secs(60));
        assert_eq!(short.idle, Duration::from_secs(600));
    }

    #[test]
    fn spawn_mode_decides_how_to_start() {
        // Not elevated: an ordinary child, Explorer is not asked.
        assert_eq!(
            spawn_mode(false, || panic!("Explorer must not be asked")),
            Ok(false)
        );
        // Elevated: a child of Explorer.
        assert_eq!(spawn_mode(true, || Ok(())), Ok(true));
        // Elevated and Explorer can't be the parent: unavailable, with why.
        assert_eq!(
            spawn_mode(true, || Err("Windows Explorer isn't running".into())),
            Err("Agents can't start while the app runs as administrator: \
                 Windows Explorer isn't running."
                .to_owned())
        );
    }

    #[test]
    fn availability_follows_the_spawn_mode() {
        let runner = ProcessRunner::new().with_elevation(|| false, || Err("x".into()));
        assert!(runner.availability().is_ready());
        let runner = ProcessRunner::new().with_elevation(|| true, || Ok(()));
        assert!(runner.availability().is_ready());
        let runner =
            ProcessRunner::new().with_elevation(|| true, || Err("Explorer is elevated".into()));
        let availability = runner.availability();
        assert!(
            availability
                .reason()
                .unwrap()
                .starts_with(ELEVATED_UNAVAILABLE)
        );
    }

    #[test]
    fn redact_removes_every_secret() {
        let secrets = vec!["tok-1".to_owned(), String::new()];
        assert_eq!(
            redact("Bearer tok-1 and tok-1", &secrets),
            "Bearer [redacted] and [redacted]"
        );
    }

    #[test]
    fn lines_are_capped() {
        let mut input = vec![b'a'; MAX_LINE + 10];
        input.extend_from_slice(b"\nshort\r\nlast");
        let mut reader = BufReader::with_capacity(1024, &input[..]);
        let mut line = Vec::new();
        let noop = || {};
        assert!(read_line_capped(&mut reader, &mut line, &noop).is_some());
        assert_eq!(line.len(), MAX_LINE);
        assert!(read_line_capped(&mut reader, &mut line, &noop).is_some());
        assert_eq!(line, b"short\r");
        assert!(read_line_capped(&mut reader, &mut line, &noop).is_some());
        assert_eq!(line, b"last");
        assert!(read_line_capped(&mut reader, &mut line, &noop).is_none());
    }

    #[test]
    fn outcomes_and_closing_errors() {
        let t = Timeouts {
            overall: Duration::from_secs(1800),
            idle: Duration::from_secs(720),
            after_finish: None,
        };
        assert_eq!(
            outcome(Stop::StalledAfterFinish, true, ""),
            ExitOutcome::Completed
        );
        assert_eq!(outcome(Stop::Exited(0), true, ""), ExitOutcome::Completed);
        assert_eq!(closing_error(&ExitOutcome::Completed, t), None);
        assert_eq!(
            outcome(Stop::Exited(0), false, ""),
            ExitOutcome::Failed {
                message: "The runner ended without finishing its answer.".into()
            }
        );
        assert_eq!(
            outcome(Stop::Exited(3), true, "warn\nboom: bad flag\n\n"),
            ExitOutcome::Failed {
                message: "The runner stopped with exit code 3: boom: bad flag".into()
            }
        );
        assert_eq!(outcome(Stop::Cancelled, true, ""), ExitOutcome::Cancelled);
        let idle = outcome(Stop::Idle, false, "");
        assert_eq!(idle, ExitOutcome::TimedOut { idle: true });
        assert_eq!(
            closing_error(&idle, t),
            Some(RunEvent::Error {
                message: "The run was stopped: the runner printed nothing for 12 minutes.".into()
            })
        );
        assert_eq!(
            closing_error(&outcome(Stop::Overall, false, ""), t),
            Some(RunEvent::Error {
                message: "The run was stopped: it took longer than 30 minutes.".into()
            })
        );
    }

    #[test]
    fn spec_debug_hides_arguments() {
        let spec = ProcessSpec {
            program: PathBuf::from(r"C:\x\claude.exe"),
            args: vec!["--mcp-config".into(), "{\"token\":\"tok-1\"}".into()],
            cwd: PathBuf::from(r"C:\x"),
            env: os(&[("MCP_TOOL_TIMEOUT", "1")]),
            stdin: "prompt".into(),
            parser: Box::new(|_: &str| Vec::new()),
            timeouts: Timeouts::default(),
            secrets: vec!["tok-1".into()],
        };
        let text = format!("{spec:?}");
        assert!(
            !text.contains("tok-1") && !text.contains("prompt"),
            "{text}"
        );
    }
}
