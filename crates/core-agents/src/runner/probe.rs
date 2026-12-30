// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! [`ProbeRunner`]: runs a runner CLI's short commands (`--version`,
//! `run --help`, `models`) the same way runs are started: no console
//! window, the tree in a Job Object, the app's secrets out of the
//! environment, and de-elevated when the app is elevated (ADR-012), since
//! these programs live where the user can change them.
//!
//! It implements [`connect::Runner`](crate::connect::Runner), so runner
//! code and its tests use the same seam as the connect module.

use std::ffi::OsString;
use std::io::Read;
use std::path::Path;
use std::time::{Duration, Instant};

use core_system::user_process::{self, PipedCommand};

use super::process::{child_env, spawn_mode};
use crate::connect::{Output, Runner};

/// The most bytes read from each output stream.
const MAX_OUTPUT: u64 = 256 * 1024;

/// Runs short commands of runner programs (see the module documentation).
#[derive(Clone)]
pub struct ProbeRunner {
    sheds_rights: fn() -> bool,
    explorer_parent: fn() -> Result<(), String>,
}

impl std::fmt::Debug for ProbeRunner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProbeRunner").finish_non_exhaustive()
    }
}

impl Default for ProbeRunner {
    fn default() -> Self {
        Self {
            sheds_rights: user_process::sheds_rights,
            explorer_parent: user_process::check_explorer_parent,
        }
    }
}

impl ProbeRunner {
    /// With these elevation checks (tests).
    pub fn with_elevation(
        sheds_rights: fn() -> bool,
        explorer_parent: fn() -> Result<(), String>,
    ) -> Self {
        Self {
            sheds_rights,
            explorer_parent,
        }
    }
}

impl Runner for ProbeRunner {
    fn run(&self, program: &Path, args: &[String], timeout: Duration) -> Result<Output, String> {
        let from_explorer = spawn_mode((self.sheds_rights)(), self.explorer_parent)?;
        let base: Vec<(OsString, OsString)> = std::env::vars_os().collect();
        let env = child_env(&base, &[]);
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        let cwd = std::env::temp_dir();
        let name = program
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut child = user_process::spawn_piped(&PipedCommand {
            program,
            args: &args,
            cwd: &cwd,
            env: &env,
            from_explorer,
        })
        .map_err(|why| format!("{name} could not be started: {why}"))?;
        drop(child.take_stdin()); // no input
        let read = |stream: Option<std::fs::File>| {
            std::thread::spawn(move || {
                let mut text = Vec::new();
                if let Some(stream) = stream {
                    let _ = stream.take(MAX_OUTPUT).read_to_end(&mut text);
                }
                String::from_utf8_lossy(&text).into_owned()
            })
        };
        let stdout = read(child.take_stdout());
        let stderr = read(child.take_stderr());
        let started = Instant::now();
        let code = loop {
            if let Some(code) = child.wait(30) {
                break Some(code);
            }
            if started.elapsed() >= timeout {
                break None;
            }
        };
        // Leftovers (or the whole tree on timeout) end, so the pipes close.
        child.kill_tree();
        let _ = child.wait(5_000);
        Ok(Output {
            code: code.map(|c| c as i32),
            stdout: stdout.join().unwrap_or_default(),
            stderr: stderr.join().unwrap_or_default(),
        })
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn runs_a_command_and_reads_its_output() {
        let cmd = std::path::PathBuf::from(std::env::var("SystemRoot").unwrap())
            .join(r"System32\cmd.exe");
        let probe = ProbeRunner::with_elevation(|| false, || Err("not asked".into()));
        let out = probe
            .run(
                &cmd,
                &["/d".into(), "/c".into(), "echo hello& exit 4".into()],
                Duration::from_secs(20),
            )
            .unwrap();
        assert_eq!(out.code, Some(4));
        assert_eq!(out.stdout.trim(), "hello");
    }

    #[test]
    fn a_slow_command_stops_at_the_timeout() {
        let ping = std::path::PathBuf::from(std::env::var("SystemRoot").unwrap())
            .join(r"System32\PING.EXE");
        let probe = ProbeRunner::with_elevation(|| false, || Err("not asked".into()));
        let started = Instant::now();
        let out = probe
            .run(
                &ping,
                &["-n".into(), "30".into(), "127.0.0.1".into()],
                Duration::from_millis(500),
            )
            .unwrap();
        assert_eq!(out.code, None);
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn elevated_without_explorer_refuses() {
        let probe = ProbeRunner::with_elevation(|| true, || Err("no Explorer".into()));
        let err = probe
            .run(Path::new(r"C:\x.exe"), &[], Duration::from_secs(1))
            .unwrap_err();
        assert!(err.starts_with("Agents can't start"), "{err}");
    }
}
