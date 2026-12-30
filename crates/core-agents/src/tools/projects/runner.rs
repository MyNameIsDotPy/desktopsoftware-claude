// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Running a program for the project tools: hidden window, no input, a
//! timeout, the cancel flag, and each output stream capped (the tail is
//! kept, where errors usually are).
//!
//! Every program the project tools start goes through [`CommandRunner`], so
//! unit tests use a fake and the exact command lines can be asserted.

use std::io::Read;
use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::error::ToolError;
use crate::tool::ToolCtx;

/// How often a running program is checked for exit, timeout and cancel.
const POLL: Duration = Duration::from_millis(50);

/// A program to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSpec {
    /// The program (`git`, `cargo`, `npm.cmd`), found on PATH.
    pub program: String,
    /// Its arguments, each passed as one argument (no shell).
    pub args: Vec<String>,
    /// The working folder.
    pub cwd: PathBuf,
    /// Environment variables to set.
    pub env: Vec<(String, String)>,
    /// Environment variables to remove.
    pub env_remove: Vec<String>,
    /// Stop (and end the process tree) after this long.
    pub timeout: Duration,
    /// Most bytes kept of each of stdout and stderr (the end is kept).
    pub max_output: usize,
}

impl CommandSpec {
    /// The command line as shown to the user: program and arguments, with
    /// arguments that hold spaces quoted.
    pub fn display(&self) -> String {
        let mut text = self.program.trim_end_matches(".cmd").to_owned();
        for arg in &self.args {
            text.push(' ');
            if arg.is_empty() || arg.contains(char::is_whitespace) {
                text.push('"');
                text.push_str(arg);
                text.push('"');
            } else {
                text.push_str(arg);
            }
        }
        text
    }
}

/// What a program did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CommandOutput {
    /// The exit code; `None` when it was stopped (timeout).
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    /// Whether the start of stdout was dropped to keep the cap.
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    /// Whether it was stopped at the timeout.
    pub timed_out: bool,
    pub duration_ms: u64,
}

impl CommandOutput {
    /// Whether it ran to the end with exit code 0.
    pub fn success(&self) -> bool {
        self.exit_code == Some(0) && !self.timed_out
    }
}

/// Starts programs. Implementations must not use a shell.
pub trait CommandRunner: Send + Sync {
    /// Runs `spec` to the end, the timeout or the cancel flag (then
    /// [`ToolError::Cancelled`]). A program that is not installed is
    /// [`ToolError::NotFound`].
    fn run(&self, ctx: &ToolCtx, spec: &CommandSpec) -> Result<CommandOutput, ToolError>;
}

/// The real runner.
#[derive(Debug, Clone, Copy, Default)]
pub struct LiveRunner;

/// Keeps the last `cap` bytes written to it.
#[derive(Debug)]
pub(super) struct Tail {
    buf: Vec<u8>,
    cap: usize,
    truncated: bool,
}

impl Tail {
    pub fn new(cap: usize) -> Self {
        Self {
            buf: Vec::new(),
            cap,
            truncated: false,
        }
    }

    pub fn push(&mut self, chunk: &[u8]) {
        self.buf.extend_from_slice(chunk);
        // Trim in batches, not on every chunk.
        if self.buf.len() > self.cap.saturating_mul(2).max(64 * 1024) {
            self.trim();
        }
    }

    fn trim(&mut self) {
        if self.buf.len() > self.cap {
            let cut = self.buf.len() - self.cap;
            self.buf.drain(..cut);
            self.truncated = true;
        }
    }

    /// The kept text (invalid UTF-8 replaced) and whether the start was cut.
    pub fn finish(mut self) -> (String, bool) {
        self.trim();
        (
            String::from_utf8_lossy(&self.buf).into_owned(),
            self.truncated,
        )
    }
}

fn reader(
    mut stream: impl Read + Send + 'static,
    tail: Arc<Mutex<Tail>>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut chunk = [0u8; 8192];
        while let Ok(read) = stream.read(&mut chunk) {
            if read == 0 {
                break;
            }
            if let Ok(mut tail) = tail.lock() {
                tail.push(&chunk[..read]);
            }
        }
    })
}

/// Ends `child` and every process it started (`cargo test` starts the test
/// programs).
fn kill_tree(child: &mut Child) {
    #[cfg(windows)]
    {
        let _ = core_system::os::hidden_command("taskkill")
            .args(["/PID", &child.id().to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

impl CommandRunner for LiveRunner {
    fn run(&self, ctx: &ToolCtx, spec: &CommandSpec) -> Result<CommandOutput, ToolError> {
        ctx.check_cancelled()?;
        let mut command = core_system::os::hidden_command(&spec.program);
        command
            .args(&spec.args)
            .current_dir(&spec.cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for name in &spec.env_remove {
            command.env_remove(name);
        }
        for (name, value) in &spec.env {
            command.env(name, value);
        }
        let started = Instant::now();
        let mut child = command.spawn().map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                ToolError::NotFound(format!(
                    "The program \"{}\"",
                    spec.program.trim_end_matches(".cmd")
                ))
            } else {
                ToolError::Failed(format!(
                    "Could not start {}: {error}",
                    spec.program.trim_end_matches(".cmd")
                ))
            }
        })?;
        let out = Arc::new(Mutex::new(Tail::new(spec.max_output)));
        let err = Arc::new(Mutex::new(Tail::new(spec.max_output)));
        let readers = [
            child.stdout.take().map(|s| reader(s, out.clone())),
            child.stderr.take().map(|s| reader(s, err.clone())),
        ];
        let mut timed_out = false;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) => {}
                Err(error) => {
                    kill_tree(&mut child);
                    return Err(ToolError::Failed(format!(
                        "Could not wait for {}: {error}",
                        spec.display()
                    )));
                }
            }
            if ctx.is_cancelled() {
                kill_tree(&mut child);
                return Err(ToolError::Cancelled);
            }
            if started.elapsed() >= spec.timeout {
                kill_tree(&mut child);
                timed_out = true;
                break None;
            }
            std::thread::sleep(POLL);
        };
        for handle in readers.into_iter().flatten() {
            let _ = handle.join();
        }
        let take = |tail: Arc<Mutex<Tail>>| {
            Arc::try_unwrap(tail)
                .ok()
                .and_then(|tail| tail.into_inner().ok())
                .map_or((String::new(), false), Tail::finish)
        };
        let (stdout, stdout_truncated) = take(out);
        let (stderr, stderr_truncated) = take(err);
        Ok(CommandOutput {
            exit_code: status.and_then(|status| status.code()),
            stdout,
            stderr,
            stdout_truncated,
            stderr_truncated,
            timed_out,
            duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_keeps_the_end() {
        let mut tail = Tail::new(4);
        tail.push(b"abc");
        tail.push(b"defgh");
        assert_eq!(tail.finish(), ("efgh".to_owned(), true));
        let mut tail = Tail::new(10);
        tail.push(b"short");
        assert_eq!(tail.finish(), ("short".to_owned(), false));
        let mut tail = Tail::new(3);
        for _ in 0..100_000 {
            tail.push(b"xy");
        }
        let (text, cut) = tail.finish();
        assert_eq!(text.len(), 3);
        assert!(cut);
    }

    #[test]
    fn display_quotes_arguments_with_spaces() {
        let spec = CommandSpec {
            program: "npm.cmd".into(),
            args: vec!["run".into(), "build all".into()],
            cwd: PathBuf::from("."),
            env: Vec::new(),
            env_remove: Vec::new(),
            timeout: Duration::from_secs(1),
            max_output: 10,
        };
        assert_eq!(spec.display(), "npm run \"build all\"");
    }

    #[test]
    fn a_missing_program_is_not_found() {
        let spec = CommandSpec {
            program: "surely-not-a-real-program-4f2a".into(),
            args: Vec::new(),
            cwd: std::env::temp_dir(),
            env: Vec::new(),
            env_remove: Vec::new(),
            timeout: Duration::from_secs(5),
            max_output: 1024,
        };
        let error = LiveRunner.run(&super::super::testutil::ctx_without_roots(), &spec);
        assert!(matches!(error, Err(ToolError::NotFound(_))), "{error:?}");
    }
}
