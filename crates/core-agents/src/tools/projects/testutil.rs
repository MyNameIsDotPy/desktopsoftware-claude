// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Test helpers: temp roots the tests create and remove, a context whose
//! policy allows only that root, fake programs, and fixture git repos.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use super::runner::{CommandOutput, CommandRunner, CommandSpec};
use crate::error::ToolError;
use crate::policy::{Access, PathPolicy, Root};
use crate::tool::{Source, ToolCtx};

/// A temp folder, removed on drop.
pub struct TempRoot {
    pub path: PathBuf,
}

impl TempRoot {
    pub fn new(name: &str) -> Self {
        let raw = std::env::temp_dir().join(format!(
            "core-agents-projects-{name}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&raw).unwrap();
        // The long name, without the `\\?\` prefix the policy refuses
        // (the temp folder may be given as an 8.3 short name).
        let canonical = std::fs::canonicalize(&raw).unwrap();
        let text = canonical.to_string_lossy();
        let path = PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(&text));
        Self { path }
    }

    pub fn join(&self, rest: &str) -> PathBuf {
        self.path.join(rest)
    }

    /// Writes `text` to `rest`, creating folders.
    pub fn write(&self, rest: &str, text: &str) -> PathBuf {
        let path = self.join(rest);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        path
    }

    pub fn mkdir(&self, rest: &str) -> PathBuf {
        let path = self.join(rest);
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    /// A context whose policy has this folder as its only root.
    pub fn ctx(&self, access: Access) -> ToolCtx {
        let policy = PathPolicy::for_tests(vec![Root {
            path: self.path.clone(),
            access,
        }])
        .unwrap();
        ToolCtx::new(
            Source::External {
                client: "test".into(),
            },
            Arc::new(policy),
            0,
        )
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// A context with no roots: every path is refused.
pub fn ctx_without_roots() -> ToolCtx {
    ToolCtx::new(
        Source::External {
            client: "test".into(),
        },
        Arc::new(PathPolicy::default()),
        0,
    )
}

/// A fake runner: records every command and answers from `answer`.
pub struct FakeRunner {
    pub calls: Mutex<Vec<CommandSpec>>,
    #[allow(clippy::type_complexity)]
    pub answer: Box<dyn Fn(&CommandSpec) -> Result<CommandOutput, ToolError> + Send + Sync>,
}

impl FakeRunner {
    pub fn new(
        answer: impl Fn(&CommandSpec) -> Result<CommandOutput, ToolError> + Send + Sync + 'static,
    ) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            answer: Box::new(answer),
        }
    }

    /// Answers every command with exit code 0 and `stdout`.
    pub fn ok(stdout: &'static str) -> Self {
        Self::new(move |_| Ok(output(0, stdout)))
    }

    pub fn calls(&self) -> Vec<CommandSpec> {
        self.calls.lock().unwrap().clone()
    }
}

pub fn output(code: i32, stdout: &str) -> CommandOutput {
    CommandOutput {
        exit_code: Some(code),
        stdout: stdout.to_owned(),
        ..CommandOutput::default()
    }
}

impl CommandRunner for FakeRunner {
    fn run(&self, ctx: &ToolCtx, spec: &CommandSpec) -> Result<CommandOutput, ToolError> {
        ctx.check_cancelled()?;
        self.calls.lock().unwrap().push(spec.clone());
        (self.answer)(spec)
    }
}

/// Whether `git` can be run here (fixture tests return early without it).
pub fn has_git() -> bool {
    std::process::Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success())
}

/// Runs git in `dir` to build a fixture (test setup only, never the tools'
/// own path), with a fixed identity and no global config.
pub fn git(dir: &Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
            "-c",
            "core.autocrlf=false",
        ])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}
