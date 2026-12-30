// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Running one PowerShell command: `powershell.exe -NoProfile
//! -NonInteractive -ExecutionPolicy Bypass -Command -` from
//! `%SystemRoot%`, no console window, the command on stdin (never on the
//! command line, never `-EncodedCommand`), the app's own secrets taken out
//! of the environment, and the whole process tree in a Job Object with
//! `KILL_ON_JOB_CLOSE`: on timeout, cancel, or when PowerShell exits, every
//! process the command started ends too.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::script;
use crate::error::ToolError;
use crate::tool::ToolCtx;

/// How often the process is checked for exit, timeout and cancel.
const POLL: Duration = Duration::from_millis(50);

/// One command to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellSpec {
    /// The PowerShell text, exactly as approved.
    pub command: String,
    /// The working folder (already checked by the policy).
    pub cwd: PathBuf,
    /// Stop (and end the process tree) after this long.
    pub timeout: Duration,
    /// Most bytes kept of each of stdout and stderr (the end is kept).
    pub max_output: usize,
}

/// What the command did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ShellOutput {
    /// PowerShell's exit code; `None` when it was stopped at the timeout.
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

/// Runs commands; tests use a fake to see what would run.
pub trait ShellRunner: Send + Sync {
    /// Runs `spec` to the end, the timeout, or the cancel flag (then
    /// [`ToolError::Cancelled`], with the process tree ended).
    fn run(&self, ctx: &ToolCtx, spec: &ShellSpec) -> Result<ShellOutput, ToolError>;
}

/// The real runner.
#[derive(Debug, Clone, Copy, Default)]
pub struct LiveShell;

/// Whether an environment variable of the app's own must not reach the
/// command: anything named `UTILITY_*` holding a token, secret, key or
/// password, and `WAIOU_*` the same way. Today the app passes its MCP
/// tokens in runner arguments, not the environment; this keeps any future
/// one out.
pub(super) fn is_own_secret(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    (upper.starts_with("UTILITY_") || upper.starts_with("WAIOU_"))
        && ["TOKEN", "SECRET", "KEY", "PASSWORD", "BEARER"]
            .iter()
            .any(|word| upper.contains(word))
}

/// `powershell.exe` from the Windows folder, never from PATH or the
/// working folder.
fn powershell() -> PathBuf {
    let root = std::env::var_os("SystemRoot")
        .or_else(|| std::env::var_os("windir"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    root.join(r"System32\WindowsPowerShell\v1.0\powershell.exe")
}

/// The arguments: fixed, never holding any of the command.
pub(super) const ARGS: [&str; 6] = [
    "-NoProfile",
    "-NonInteractive",
    "-ExecutionPolicy",
    "Bypass",
    "-Command",
    "-",
];

/// Keeps the last `cap` bytes written to it.
struct Tail {
    buf: Vec<u8>,
    cap: usize,
    truncated: bool,
}

impl Tail {
    fn new(cap: usize) -> Self {
        Self {
            buf: Vec::new(),
            cap,
            truncated: false,
        }
    }

    fn push(&mut self, chunk: &[u8]) {
        self.buf.extend_from_slice(chunk);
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

    fn finish(mut self) -> (String, bool) {
        self.trim();
        // A cut inside a UTF-8 sequence leaves a replacement character.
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

fn take(tail: Arc<Mutex<Tail>>) -> (String, bool) {
    Arc::try_unwrap(tail)
        .ok()
        .and_then(|tail| tail.into_inner().ok())
        .map_or((String::new(), false), Tail::finish)
}

#[cfg(windows)]
mod job {
    use std::os::windows::io::AsRawHandle;

    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject,
    };
    use windows::core::PCWSTR;

    /// A Job Object that ends every process in it when it is closed.
    pub(super) struct Job(HANDLE);

    // SAFETY: a job handle may be used and closed from any thread.
    unsafe impl Send for Job {}

    impl Job {
        pub(super) fn new() -> Result<Self, String> {
            // SAFETY: no attributes, no name; the handle is owned by Job.
            let handle = unsafe { CreateJobObjectW(None, PCWSTR::null()) }
                .map_err(|err| err.message().to_string())?;
            let job = Job(handle);
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            // SAFETY: `info` is a valid JOBOBJECT_EXTENDED_LIMIT_INFORMATION
            // of the size given.
            unsafe {
                SetInformationJobObject(
                    job.0,
                    JobObjectExtendedLimitInformation,
                    std::ptr::from_ref(&info).cast(),
                    u32::try_from(std::mem::size_of_val(&info)).unwrap_or(u32::MAX),
                )
            }
            .map_err(|err| err.message().to_string())?;
            Ok(job)
        }

        pub(super) fn assign(&self, child: &std::process::Child) -> Result<(), String> {
            // SAFETY: both handles are open for the duration of the call.
            unsafe { AssignProcessToJobObject(self.0, HANDLE(child.as_raw_handle())) }
                .map_err(|err| err.message().to_string())
        }

        /// Ends every process in the job now.
        pub(super) fn kill(&self) {
            // SAFETY: the handle is open.
            let _ = unsafe { TerminateJobObject(self.0, 1) };
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            // KILL_ON_JOB_CLOSE: anything still running in the job ends.
            // SAFETY: the handle came from CreateJobObjectW.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

impl ShellRunner for LiveShell {
    #[cfg(not(windows))]
    fn run(&self, _ctx: &ToolCtx, _spec: &ShellSpec) -> Result<ShellOutput, ToolError> {
        Err(ToolError::Failed(
            "run_command is only available on Windows.".to_owned(),
        ))
    }

    #[cfg(windows)]
    fn run(&self, ctx: &ToolCtx, spec: &ShellSpec) -> Result<ShellOutput, ToolError> {
        ctx.check_cancelled()?;
        let job = job::Job::new().map_err(|why| {
            ToolError::Failed(format!("Could not prepare to run the command: {why}"))
        })?;
        let mut command = core_system::os::hidden_command(powershell());
        command
            .args(ARGS)
            .current_dir(&spec.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (name, _) in std::env::vars_os() {
            if is_own_secret(&name.to_string_lossy()) {
                command.env_remove(name);
            }
        }
        let started = Instant::now();
        let mut child = command
            .spawn()
            .map_err(|error| ToolError::Failed(format!("Could not start PowerShell: {error}")))?;
        // Into the job before PowerShell gets the command, so everything
        // the command starts is in it too.
        if let Err(why) = job.assign(&child) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(ToolError::Failed(format!(
                "Could not start the command safely ({why}); nothing ran."
            )));
        }
        let out = Arc::new(Mutex::new(Tail::new(spec.max_output)));
        let err = Arc::new(Mutex::new(Tail::new(spec.max_output)));
        let readers = [
            child.stdout.take().map(|s| reader(s, out.clone())),
            child.stderr.take().map(|s| reader(s, err.clone())),
        ];
        if let Some(mut stdin) = child.stdin.take() {
            let mut line = script::stdin_line(&spec.command);
            line.push('\n');
            // A command that exits without reading stdin is not an error.
            let _ = stdin.write_all(line.as_bytes());
            // Dropped here: end of input.
        }
        let mut timed_out = false;
        let mut cancelled = false;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) => {}
                Err(error) => {
                    job.kill();
                    let _ = child.wait();
                    return Err(ToolError::Failed(format!(
                        "Could not wait for the command: {error}"
                    )));
                }
            }
            if ctx.is_cancelled() {
                cancelled = true;
                break None;
            }
            if started.elapsed() >= spec.timeout {
                timed_out = true;
                break None;
            }
            std::thread::sleep(POLL);
        };
        // Whatever is left (the whole tree on timeout or cancel, background
        // children otherwise) ends now, so the output pipes close.
        job.kill();
        let _ = child.wait();
        drop(job);
        for handle in readers.into_iter().flatten() {
            let _ = handle.join();
        }
        if cancelled {
            return Err(ToolError::Cancelled);
        }
        let (stdout, stdout_truncated) = take(out);
        let (stderr, stderr_truncated) = take(err);
        Ok(ShellOutput {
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
    fn own_secrets_are_kept_out_of_the_environment() {
        for name in [
            "UTILITY_MCP_TOKEN",
            "utility_token",
            "UTILITY_API_KEY",
            "WAIOU_SECRET",
        ] {
            assert!(is_own_secret(name), "{name}");
        }
        for name in ["PATH", "UTILITY_LOG", "USERPROFILE", "GITHUB_TOKEN"] {
            assert!(!is_own_secret(name), "{name}");
        }
    }

    #[test]
    fn arguments_are_fixed_and_never_encoded() {
        let args = ARGS;
        assert_eq!(
            args,
            [
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                "-"
            ]
        );
        assert!(
            !args
                .iter()
                .any(|a| a.to_ascii_lowercase().starts_with("-enc"))
        );
        assert!(powershell().ends_with(r"WindowsPowerShell\v1.0\powershell.exe"));
    }

    #[test]
    fn tail_keeps_the_end() {
        let mut tail = Tail::new(4);
        tail.push(b"abc");
        tail.push(b"defgh");
        assert_eq!(tail.finish(), ("efgh".to_owned(), true));
    }
}
