// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Connecting Claude Code and OpenCode to the app's MCP server (task T1.12,
//! ADR-006 "Verified form").
//!
//! - **Claude Code** is configured through its own CLI:
//!   `claude mcp add --transport http --scope user utility <url> --header
//!   "Authorization: Bearer <token>"` and `claude mcp remove --scope user
//!   utility`. [`claude`] builds those argument lists (each argument is one
//!   argv element; no shell is ever used) and reads `claude mcp get
//!   utility`. `claude -p` is never run here.
//! - **OpenCode** is configured by editing its JSON config
//!   ([`opencode`]): `mcp.servers.utility` is set or removed, everything else
//!   is kept, a backup is made once, and a file that doesn't parse is left
//!   alone.
//!
//! Programs are found on `PATH` without a shell ([`find_program`]) and run
//! through [`Runner`], so tests use a fake and assert the exact argv.

pub mod claude;
pub mod opencode;

#[cfg(test)]
mod tests;

use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// The name of the app's server in the clients' configs.
pub const SERVER_NAME: &str = "utility";

/// How long `--version` may take.
pub const VERSION_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a `claude mcp ...` command may take.
pub const CONFIG_TIMEOUT: Duration = Duration::from_secs(30);

/// A client program that can be connected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ClientKind {
    /// Claude Code (`claude`).
    ClaudeCode,
    /// OpenCode (`opencode`).
    OpenCode,
}

impl ClientKind {
    /// Every client.
    pub const ALL: [ClientKind; 2] = [Self::ClaudeCode, Self::OpenCode];

    /// The client name used in tokens and audit actors (`mcp:<name>`).
    pub fn name(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::OpenCode => "opencode",
        }
    }

    /// The program looked for on `PATH`.
    pub fn program(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude",
            Self::OpenCode => "opencode",
        }
    }

    /// The name shown to the user.
    pub fn title(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::OpenCode => "OpenCode",
        }
    }

    /// The client of a wire name (`claudeCode`, `openCode`) or a token
    /// name (`claude-code`, `opencode`).
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "claudeCode" | "claude-code" => Some(Self::ClaudeCode),
            "openCode" | "opencode" => Some(Self::OpenCode),
            _ => None,
        }
    }
}

/// The extensions tried on Windows, in order, when `PATHEXT` is not set.
const DEFAULT_PATHEXT: &str = ".COM;.EXE;.BAT;.CMD";

/// Finds `program` in the folders of `path` (the `PATH` value), trying each
/// extension of `pathext` (the `PATHEXT` value) as Windows does; `exists`
/// says whether a file is there. Returns the absolute path.
pub fn find_program_in(
    program: &str,
    path: &OsString,
    pathext: Option<&str>,
    exists: &dyn Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let extensions: Vec<String> = if cfg!(windows) {
        pathext
            .unwrap_or(DEFAULT_PATHEXT)
            .split(';')
            .map(str::trim)
            .filter(|ext| ext.starts_with('.') && ext.len() > 1)
            .map(str::to_ascii_lowercase)
            .collect()
    } else {
        vec![String::new()]
    };
    std::env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .flat_map(|dir| {
            extensions
                .iter()
                .map(move |ext| dir.join(format!("{program}{ext}")))
        })
        .find(|candidate| exists(candidate))
}

/// Finds `program` on this process's `PATH`.
pub fn find_program(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let pathext = std::env::var("PATHEXT").ok();
    find_program_in(program, &path, pathext.as_deref(), &|p| p.is_file())
}

/// What a program printed.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Output {
    /// The exit code; `None` when it was stopped at the timeout.
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    /// Whether it ended with exit code 0.
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }

    /// The first line of stderr, else of stdout, for an error message.
    /// **May contain secrets** for commands that print headers; callers
    /// only use it for commands that don't.
    pub fn reason(&self) -> String {
        let text = if self.stderr.trim().is_empty() {
            &self.stdout
        } else {
            &self.stderr
        };
        let line = text.lines().map(str::trim).find(|l| !l.is_empty());
        match (line, self.code) {
            (Some(line), _) => line.chars().take(300).collect(),
            (None, None) => "it did not finish in time".into(),
            (None, Some(code)) => format!("it ended with exit code {code}"),
        }
    }
}

/// Starts programs: hidden window, no input, a timeout. Never a shell.
pub trait Runner: Send + Sync {
    /// Runs `program` with `args` (each one argv element).
    fn run(&self, program: &Path, args: &[String], timeout: Duration) -> Result<Output, String>;
}

/// The real runner.
#[derive(Debug, Clone, Copy, Default)]
pub struct LiveRunner;

/// The most bytes read from each output stream.
const MAX_OUTPUT: u64 = 256 * 1024;

impl Runner for LiveRunner {
    fn run(&self, program: &Path, args: &[String], timeout: Duration) -> Result<Output, String> {
        let name = program
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut child = core_system::os::hidden_command(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| format!("{name} could not be started: {error}"))?;
        let read = |stream: Option<Box<dyn Read + Send>>| {
            std::thread::spawn(move || {
                let mut text = Vec::new();
                if let Some(stream) = stream {
                    let _ = stream.take(MAX_OUTPUT).read_to_end(&mut text);
                }
                String::from_utf8_lossy(&text).into_owned()
            })
        };
        let stdout = read(
            child
                .stdout
                .take()
                .map(|s| Box::new(s) as Box<dyn Read + Send>),
        );
        let stderr = read(
            child
                .stderr
                .take()
                .map(|s| Box::new(s) as Box<dyn Read + Send>),
        );
        let started = Instant::now();
        let code = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status.code(),
                Ok(None) if started.elapsed() >= timeout => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(30)),
                Err(error) => return Err(format!("{name} could not be watched: {error}")),
            }
        };
        Ok(Output {
            code,
            stdout: stdout.join().unwrap_or_default(),
            stderr: stderr.join().unwrap_or_default(),
        })
    }
}

/// The version a program prints for `--version`: its first non-empty line.
pub fn version(runner: &dyn Runner, program: &Path) -> Option<String> {
    let output = runner
        .run(program, &["--version".to_string()], VERSION_TIMEOUT)
        .ok()?;
    if !output.success() {
        return None;
    }
    output
        .stdout
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.chars().take(80).collect())
}

/// The `Authorization` header value for `token`.
pub fn bearer(token: &str) -> String {
    format!("Bearer {token}")
}
