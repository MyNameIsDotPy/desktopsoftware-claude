// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Runners: the programs that drive a run started by the app (T2.2).
//!
//! A [`Runner`] (Claude Code, OpenCode; T2.4/T2.5) checks whether it can
//! run ([`Runner::check_available`]) and starts a run
//! ([`Runner::start`]), which gives a [`RunHandle`]: a blocking stream of
//! normalised [`RunEvent`]s, a way to cancel, and the [`RunExit`] at the
//! end. The UI and the store only ever see [`RunEvent`]s, whichever
//! program produced them.
//!
//! - [`process`]: [`ProcessRunner`], which CLI runners configure (program,
//!   arguments, environment, stdin, a line parser): pipes, no console
//!   window, the process tree in a Job Object, de-elevated when the app is
//!   elevated (ADR-012), overall and idle timeouts, the stderr tail.
//! - [`ollama`]: the app's own tool loop against a local Ollama server
//!   (ADR-015): the HTTP client and [`OllamaRunner`](ollama::OllamaRunner).
//! - [`guard`]: [`RunGuard`], the run's MCP token, issued on start and
//!   revoked on drop.
//! - [`record`]: [`RunRecorder`] and [`drain_into_store`], which write a
//!   run's events into the [`AgentStore`](crate::AgentStore).
//!
//! Everything here is synchronous: the app calls it from a blocking thread.

pub mod claude;
#[cfg(test)]
mod claude_tests;
pub mod guard;
pub mod launch;
pub mod ollama;
pub mod opencode;
#[cfg(test)]
mod opencode_tests;
pub mod probe;
pub mod process;
pub mod record;
#[cfg(test)]
mod standin_tests;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::ids::RunId;
use crate::policy::PathPolicy;
use crate::tool::RunnerKind;

pub use claude::ClaudeRunner;
pub use guard::RunGuard;
pub use launch::Launch;
pub use opencode::OpenCodeRunner;
pub use probe::ProbeRunner;
pub use process::{LineParser, ProcessHandle, ProcessRunner, ProcessSpec, Timeouts};
pub use record::{RunRecorder, drain_into_store};

/// Whether a runner can start runs on this PC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Availability {
    /// Installed, and its lock-down (ADR-006) could be verified.
    Ready {
        /// The program's version, when it says.
        version: Option<String>,
    },
    /// Not usable now; `reason` is a sentence for the user.
    Unavailable {
        /// Why (not installed, too old, lock-down not verifiable, the app
        /// runs as administrator and can't start it de-elevated...).
        reason: String,
    },
}

impl Availability {
    /// Whether runs can start.
    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Ready { .. })
    }

    /// Why not, when not.
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Ready { .. } => None,
            Self::Unavailable { reason } => Some(reason),
        }
    }
}

/// What a run needs to start.
#[derive(Clone)]
pub struct RunRequest {
    /// The run.
    pub run_id: RunId,
    /// The user's prompt (goes on stdin, never on the command line).
    pub prompt: String,
    /// The working folder; it must pass `policy.check_read`.
    pub cwd: PathBuf,
    /// The policy the working folder is checked against.
    pub policy: Arc<PathPolicy>,
    /// The model, when the user picked one.
    pub model: Option<String>,
    /// The app's MCP endpoint (`http://127.0.0.1:<port>/mcp`).
    pub mcp_url: String,
    /// The run's own MCP token ([`RunGuard::token`]). A runner puts it only
    /// into the inline config it builds, never into the inherited
    /// environment.
    pub mcp_token: String,
    /// How long a change tool waits for the user (ADR-005); the runner's
    /// tool timeout and the idle timeout are set above it.
    pub approval_wait: Duration,
    /// More environment variables for the runner (set as given).
    pub extra_env: Vec<(String, String)>,
}

impl std::fmt::Debug for RunRequest {
    // The prompt and the token never go to logs.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunRequest")
            .field("run_id", &self.run_id)
            .field("prompt", &format_args!("<{} chars>", self.prompt.len()))
            .field("cwd", &self.cwd)
            .field("model", &self.model)
            .field("mcp_url", &self.mcp_url)
            .field("mcp_token", &"<redacted>")
            .field("approval_wait", &self.approval_wait)
            .field(
                "extra_env",
                &self.extra_env.iter().map(|(n, _)| n).collect::<Vec<_>>(),
            )
            .finish()
    }
}

/// One thing that happened in a run, the same for every runner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum RunEvent {
    /// The runner started; its own session id, to resume the conversation.
    Started {
        /// The runner's session id, when it has one.
        session_ref: Option<String>,
    },
    /// Text of the model's answer.
    AssistantText {
        /// The text.
        text: String,
    },
    /// The model called a tool.
    ToolCall {
        /// The tool's name.
        name: String,
        /// A short, readable summary of the arguments.
        args_summary: String,
    },
    /// A tool answered.
    ToolResult {
        /// The tool's name.
        name: String,
        /// Whether it succeeded.
        ok: bool,
        /// A short summary of the answer.
        summary: String,
    },
    /// The model is thinking (no text is kept).
    Thinking,
    /// Something went wrong; a sentence for the user.
    Error {
        /// What.
        message: String,
    },
    /// The runner says the answer is complete.
    Finished {
        /// The runner's reason (`stop`, `end_turn`, ...).
        reason: String,
    },
}

/// How a run ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ExitOutcome {
    /// The runner finished its answer and exited with code 0.
    Completed,
    /// The user (or the app) stopped it.
    Cancelled,
    /// Stopped at a time limit.
    TimedOut {
        /// `true`: no output for the idle limit; `false`: the overall limit.
        idle: bool,
    },
    /// It ended with an error.
    Failed {
        /// A sentence for the user.
        message: String,
    },
}

/// What a run came to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunExit {
    /// How it ended.
    pub outcome: ExitOutcome,
    /// The program's exit code; `None` when it was stopped.
    pub code: Option<u32>,
    /// The last 16 KB of its stderr, secrets removed.
    pub stderr_tail: String,
    /// How long it ran.
    pub duration_ms: u64,
}

/// Why a run could not start.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RunnerError {
    /// The runner can't be used now (the reason is a sentence).
    #[error("{0}")]
    Unavailable(String),
    /// The request was refused (working folder outside the allowed
    /// folders, ...).
    #[error("{0}")]
    Refused(String),
    /// The program could not be started.
    #[error("The runner could not be started: {0}")]
    Start(String),
}

/// Stops a run from any thread; clones share the flag.
#[derive(Debug, Clone, Default)]
pub struct Canceller(Arc<AtomicBool>);

impl Canceller {
    /// A new, unset flag.
    pub fn new() -> Self {
        Self::default()
    }

    /// Asks the run to stop (its process tree is killed).
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    /// Whether [`cancel`](Self::cancel) was called.
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// A started run.
pub trait RunHandle: Send {
    /// The next event, blocking; `None` once the run has ended and every
    /// event was given. The last events of a run that did not complete
    /// include an [`RunEvent::Error`] saying why.
    fn events(&mut self) -> Option<RunEvent>;

    /// Stops the run (kills its process tree).
    fn cancel(&self);

    /// A [`Canceller`] for another thread, while this one reads events.
    fn canceller(&self) -> Canceller;

    /// Waits up to `timeout` for the run to end (stopping it after that)
    /// and says how it ended.
    fn wait(self: Box<Self>, timeout: Duration) -> RunExit;
}

/// A program that drives runs (ADR-006: locked down to the app's tools).
pub trait Runner: Send + Sync {
    /// Which runner this is.
    fn kind(&self) -> RunnerKind;

    /// Installed? Which version? Can its lock-down be verified? Can it
    /// start with ordinary rights? A readable reason when not.
    fn check_available(&self) -> Availability;

    /// Starts a run. `req.cwd` must pass `req.policy.check_read`.
    fn start(&self, req: RunRequest) -> Result<Box<dyn RunHandle>, RunnerError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn availability_says_why() {
        let ready = Availability::Ready {
            version: Some("2.4.2".into()),
        };
        assert!(ready.is_ready());
        assert_eq!(ready.reason(), None);
        let not = Availability::Unavailable {
            reason: "OpenCode isn't installed.".into(),
        };
        assert!(!not.is_ready());
        assert_eq!(not.reason(), Some("OpenCode isn't installed."));
    }

    #[test]
    fn events_have_a_stable_wire_form() {
        let event = RunEvent::ToolCall {
            name: "files_list".into(),
            args_summary: "Downloads".into(),
        };
        assert_eq!(
            serde_json::to_value(&event).unwrap(),
            serde_json::json!({"kind": "toolCall", "name": "files_list", "argsSummary": "Downloads"})
        );
        assert_eq!(
            serde_json::to_value(RunEvent::Started { session_ref: None }).unwrap(),
            serde_json::json!({"kind": "started", "sessionRef": null})
        );
    }

    #[test]
    fn request_debug_hides_the_prompt_and_the_token() {
        let req = RunRequest {
            run_id: RunId::new(),
            prompt: "my private prompt".into(),
            cwd: PathBuf::from(r"C:\x"),
            policy: Arc::new(PathPolicy::default()),
            model: None,
            mcp_url: "http://127.0.0.1:47615/mcp".into(),
            mcp_token: "tok-secret".into(),
            approval_wait: Duration::from_secs(600),
            extra_env: vec![("MCP_TOOL_TIMEOUT".into(), "secret-value".into())],
        };
        let text = format!("{req:?}");
        assert!(!text.contains("private"), "{text}");
        assert!(!text.contains("tok-secret"), "{text}");
        assert!(!text.contains("secret-value"), "{text}");
        assert!(text.contains("MCP_TOOL_TIMEOUT"), "{text}");
    }

    #[test]
    fn canceller_clones_share_the_flag() {
        let a = Canceller::new();
        let b = a.clone();
        assert!(!b.is_cancelled());
        a.cancel();
        assert!(b.is_cancelled());
    }
}
