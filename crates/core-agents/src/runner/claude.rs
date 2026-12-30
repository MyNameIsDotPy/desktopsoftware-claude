// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! The Claude Code runner (T2.4), with the argument list of ADR-006
//! "Verified form" (Claude Code 2.1.330, from `--help` and the installed
//! files; **never run** by the app's tests or developers: no `claude -p`):
//!
//! `claude -p --output-format stream-json --verbose --strict-mcp-config
//! --mcp-config <inline JSON> --tools "" --allowedTools "mcp__utility__*"
//! --disallowedTools <built-ins> --permission-mode dontAsk [--model <m>]`,
//! the prompt on stdin, env `MCP_TOOL_TIMEOUT` = approval wait + 1 minute.
//!
//! - The inline config holds only the `utility` server, with the run's
//!   token, `alwaysLoad` (tools not deferred behind ToolSearch) and a
//!   `timeout` above the approval wait. The token is **only** in that
//!   argument. Arguments are visible to other processes of the same user;
//!   that is accepted, as for any CLI's MCP config, and the token dies with
//!   the run.
//! - `--tools ""` removes the built-in tools; `--disallowedTools` names
//!   them again as a second layer; `dontAsk` denies anything not allowed.
//! - The stream-json parser ([`ClaudeParser`]) is built from Claude Code's
//!   documented message types (`system`/`init`, `assistant`, `user`,
//!   `result`); the fixtures are written by hand from the documentation, not
//!   recorded from a live run. It fails closed: if `init` lists any tool
//!   that isn't one of the app's (`mcp__utility__…`) or the `utility` server
//!   isn't connected, the run is stopped at once.

use std::collections::HashMap;
use std::ffi::OsString;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use super::launch::{self, Launch};
use super::opencode::parse_version;
use super::probe::ProbeRunner;
use super::process::{LineParser, ProcessRunner, ProcessSpec, Timeouts};
use super::{Availability, RunEvent, RunHandle, RunRequest, Runner, RunnerError};
use crate::connect::{self, SERVER_NAME};
use crate::tool::RunnerKind;

/// The prefix of the app's tools in Claude Code.
pub const TOOL_PREFIX: &str = "mcp__utility__";
/// Built-in tools named in `--disallowedTools` (a second layer behind
/// `--tools ""`), from ADR-006 / spike T2.1.
pub const BUILT_INS: [&str; 28] = [
    "Bash",
    "PowerShell",
    "Read",
    "Write",
    "Edit",
    "Glob",
    "Grep",
    "NotebookEdit",
    "WebFetch",
    "WebSearch",
    "Task",
    "Agent",
    "TodoWrite",
    "TaskCreate",
    "TaskUpdate",
    "TaskGet",
    "TaskList",
    "TaskStop",
    "Skill",
    "REPL",
    "JavaScript",
    "AskUserQuestion",
    "ToolSearch",
    "SendUserMessage",
    "Monitor",
    "LSP",
    "EnterWorktree",
    "ExitWorktree",
];
/// The flags the lock-down needs, checked in `--help`.
pub const REQUIRED_FLAGS: [&str; 7] = [
    "--strict-mcp-config",
    "--mcp-config",
    "--tools",
    "--allowedTools",
    "--disallowedTools",
    "--permission-mode",
    "--output-format",
];
/// How long `--version` and `--help` may take.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(20);
/// How long Claude Code may keep running after its `result`.
pub const FINISH_GRACE: Duration = Duration::from_secs(10);
/// How much longer than the approval wait a tool call may take.
const TOOL_TIMEOUT_MARGIN: Duration = Duration::from_secs(60);

fn millis(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// The inline `--mcp-config`: the `utility` server only.
pub fn mcp_config(url: &str, token: &str, timeout: Duration) -> String {
    json!({
        "mcpServers": {
            SERVER_NAME: {
                "type": "http",
                "url": url,
                "headers": { "Authorization": connect::bearer(token) },
                "alwaysLoad": true,
                "timeout": millis(timeout),
            }
        }
    })
    .to_string()
}

/// The arguments after the program (and its launcher prefix).
pub fn args(mcp_config: &str, model: Option<&str>) -> Vec<OsString> {
    let mut args: Vec<OsString> = [
        "-p",
        "--output-format",
        "stream-json",
        "--verbose",
        "--strict-mcp-config",
        "--mcp-config",
        mcp_config,
        "--tools",
        "",
        "--allowedTools",
        "mcp__utility__*",
        "--disallowedTools",
        &BUILT_INS.join(","),
        "--permission-mode",
        "dontAsk",
    ]
    .map(OsString::from)
    .to_vec();
    if let Some(model) = model {
        args.push("--model".into());
        args.push(model.into());
    }
    args
}

/// The model, when one was picked: a name or alias, no spaces, not starting
/// with `-`.
pub fn check_model(model: Option<&str>) -> Result<Option<&str>, RunnerError> {
    let Some(model) = model.map(str::trim).filter(|m| !m.is_empty()) else {
        return Ok(None);
    };
    if model.starts_with('-') || model.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(RunnerError::Refused(format!(
            "\"{model}\" is not a Claude Code model name."
        )));
    }
    Ok(Some(model))
}

/// Whether `--help` lists every flag the lock-down needs.
pub fn check_help(help: &str) -> Result<(), String> {
    let missing: Vec<&str> = REQUIRED_FLAGS
        .iter()
        .copied()
        .filter(|flag| !help.contains(flag))
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "This Claude Code lacks {}, so the app can't lock it down to its own tools.",
            missing.join(", ")
        ))
    }
}

fn clip(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push('…');
    out
}

/// The app's name of a Claude Code tool (`mcp__utility__roots_list` →
/// `roots_list`).
fn short_name(name: &str) -> String {
    name.strip_prefix(TOOL_PREFIX).unwrap_or(name).to_owned()
}

/// The text of a `tool_result`'s `content` (a string or text blocks).
fn result_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Turns Claude Code's `stream-json` lines into [`RunEvent`]s.
#[derive(Debug, Default)]
pub struct ClaudeParser {
    started: bool,
    /// Tool names by `tool_use` id, for the results.
    tools: HashMap<String, String>,
    abort: Option<String>,
}

impl ClaudeParser {
    /// A parser for one run.
    pub fn new() -> Self {
        Self::default()
    }

    /// Checks `init`: only the app's tools, and the `utility` server
    /// connected. Fails closed.
    fn check_init(&mut self, value: &Value) -> Option<RunEvent> {
        let foreign: Vec<&str> = value["tools"]
            .as_array()
            .map(|tools| {
                tools
                    .iter()
                    .filter_map(Value::as_str)
                    .filter(|name| !name.starts_with(TOOL_PREFIX))
                    .collect()
            })
            .unwrap_or_default();
        if !foreign.is_empty() {
            let message = format!(
                "Claude Code offered tools the app can't allow ({}), so the run was stopped.",
                clip(&foreign.join(", "), 200)
            );
            self.abort = Some(message.clone());
            return Some(RunEvent::Error { message });
        }
        let status = value["mcp_servers"].as_array().and_then(|servers| {
            servers
                .iter()
                .find(|s| s["name"].as_str() == Some(SERVER_NAME))
                .map(|s| s["status"].as_str().unwrap_or("unknown").to_owned())
        });
        match status.as_deref() {
            Some("connected") => None,
            other => {
                let message = format!(
                    "The app's tools didn't connect to Claude Code ({}), so the run was stopped.",
                    other.unwrap_or("not listed")
                );
                self.abort = Some(message.clone());
                Some(RunEvent::Error { message })
            }
        }
    }
}

impl LineParser for ClaudeParser {
    fn parse_line(&mut self, line: &str) -> Vec<RunEvent> {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return Vec::new();
        };
        let mut events = Vec::new();
        match value["type"].as_str().unwrap_or_default() {
            "system" if value["subtype"].as_str() == Some("init") => {
                if !self.started {
                    self.started = true;
                    events.push(RunEvent::Started {
                        session_ref: value["session_id"].as_str().map(str::to_owned),
                    });
                }
                events.extend(self.check_init(&value));
            }
            "assistant" => {
                for block in value["message"]["content"].as_array().into_iter().flatten() {
                    match block["type"].as_str().unwrap_or_default() {
                        "text" => {
                            if let Some(text) =
                                block["text"].as_str().filter(|t| !t.trim().is_empty())
                            {
                                events.push(RunEvent::AssistantText {
                                    text: text.to_owned(),
                                });
                            }
                        }
                        "tool_use" => {
                            let name = short_name(block["name"].as_str().unwrap_or("tool"));
                            if let Some(id) = block["id"].as_str() {
                                self.tools.insert(id.to_owned(), name.clone());
                            }
                            let args_summary = match &block["input"] {
                                Value::Null => String::new(),
                                Value::Object(map) if map.is_empty() => String::new(),
                                other => clip(&other.to_string(), 200),
                            };
                            events.push(RunEvent::ToolCall { name, args_summary });
                        }
                        "thinking" | "redacted_thinking" => events.push(RunEvent::Thinking),
                        _ => {}
                    }
                }
            }
            "user" => {
                for block in value["message"]["content"].as_array().into_iter().flatten() {
                    if block["type"].as_str() != Some("tool_result") {
                        continue;
                    }
                    let id = block["tool_use_id"].as_str().unwrap_or_default();
                    let name = self
                        .tools
                        .get(id)
                        .cloned()
                        .unwrap_or_else(|| "tool".to_owned());
                    events.push(RunEvent::ToolResult {
                        name,
                        ok: !block["is_error"].as_bool().unwrap_or(false),
                        summary: clip(&result_text(&block["content"]), 300),
                    });
                }
            }
            "result" => {
                let subtype = value["subtype"].as_str().unwrap_or("unknown");
                let is_error = value["is_error"].as_bool().unwrap_or(false);
                if is_error || subtype != "success" {
                    let detail = value["result"]
                        .as_str()
                        .filter(|t| !t.trim().is_empty())
                        .map(|t| clip(t, 500))
                        .unwrap_or_else(|| subtype.replace('_', " "));
                    events.push(RunEvent::Error {
                        message: format!("Claude Code: {detail}"),
                    });
                } else {
                    events.push(RunEvent::Finished {
                        reason: subtype.to_owned(),
                    });
                }
            }
            _ => {}
        }
        events
    }

    fn abort_reason(&self) -> Option<String> {
        self.abort.clone()
    }
}

/// Finds Claude Code on `PATH` (native `claude.exe`, or an npm launcher
/// resolved to what it starts).
pub fn find_launch() -> Result<Launch, String> {
    let program = connect::find_program("claude")
        .ok_or_else(|| "Claude Code isn't installed (claude was not found on PATH).".to_owned())?;
    launch::resolve(&program, &|| connect::find_program("node"))
}

/// The Claude Code runner.
pub struct ClaudeRunner {
    launch: Result<Launch, String>,
    process: ProcessRunner,
    probe: Arc<dyn connect::Runner>,
    timeouts: Timeouts,
}

impl std::fmt::Debug for ClaudeRunner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClaudeRunner")
            .field("launch", &self.launch)
            .finish_non_exhaustive()
    }
}

impl Default for ClaudeRunner {
    fn default() -> Self {
        Self::new()
    }
}

impl ClaudeRunner {
    /// Claude Code from `PATH`.
    pub fn new() -> Self {
        Self {
            launch: find_launch(),
            process: ProcessRunner::new(),
            probe: Arc::new(ProbeRunner::default()),
            timeouts: Timeouts::default(),
        }
    }

    /// Uses this program instead of the one on `PATH` (tests: the stand-in).
    pub fn with_launch(mut self, launch: Launch) -> Self {
        self.launch = Ok(launch);
        self
    }

    /// Uses this process runner (tests: elevation, environment).
    pub fn with_process(mut self, process: ProcessRunner) -> Self {
        self.process = process;
        self
    }

    /// Uses this runner for `--version` and `--help`.
    pub fn with_probe(mut self, probe: Arc<dyn connect::Runner>) -> Self {
        self.probe = probe;
        self
    }

    /// Uses these time limits (the approval wait and [`FINISH_GRACE`] are
    /// still applied).
    pub fn with_timeouts(mut self, timeouts: Timeouts) -> Self {
        self.timeouts = timeouts;
        self
    }

    /// The program Claude Code is started as.
    pub fn launch(&self) -> Result<&Launch, String> {
        self.launch.as_ref().map_err(Clone::clone)
    }

    /// What [`start`](Runner::start) runs for `req` (without starting it).
    pub fn spec(&self, req: &RunRequest) -> Result<ProcessSpec, RunnerError> {
        let launch = self.launch().map_err(RunnerError::Unavailable)?;
        let model = check_model(req.model.as_deref())?;
        let tool_timeout = req.approval_wait.saturating_add(TOOL_TIMEOUT_MARGIN);
        let config = mcp_config(&req.mcp_url, &req.mcp_token, tool_timeout);
        let mut env = vec![(
            OsString::from("MCP_TOOL_TIMEOUT"),
            OsString::from(millis(tool_timeout).to_string()),
        )];
        env.extend(
            req.extra_env
                .iter()
                .map(|(n, v)| (OsString::from(n), OsString::from(v))),
        );
        Ok(ProcessSpec {
            program: launch.program.clone(),
            args: launch.args(args(&config, model)),
            cwd: req.cwd.clone(),
            env,
            stdin: req.prompt.clone(),
            parser: Box::new(ClaudeParser::new()),
            timeouts: Timeouts {
                after_finish: Some(FINISH_GRACE),
                ..self.timeouts.with_approval_wait(req.approval_wait)
            },
            secrets: vec![req.mcp_token.clone()],
        })
    }

    fn availability(&self) -> Result<Option<String>, String> {
        let launch = self.launch()?;
        let probe_args = |args: &[&str]| -> Vec<String> {
            launch
                .args(args.iter().map(OsString::from))
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect()
        };
        let version = self
            .probe
            .run(&launch.program, &probe_args(&["--version"]), PROBE_TIMEOUT)
            .map_err(|why| format!("Claude Code could not be started: {why}"))?;
        if !version.success() {
            return Err(format!("Claude Code didn't start: {}", version.reason()));
        }
        let text = version.stdout.trim().to_owned();
        if parse_version(&text).is_none() {
            return Err(format!(
                "Claude Code's version \"{}\" can't be read.",
                clip(&text, 60)
            ));
        }
        let help = self
            .probe
            .run(&launch.program, &probe_args(&["--help"]), PROBE_TIMEOUT)
            .map_err(|why| format!("Claude Code could not be started: {why}"))?;
        check_help(&format!("{}\n{}", help.stdout, help.stderr))?;
        Ok(Some(clip(&text, 60)))
    }
}

impl Runner for ClaudeRunner {
    fn kind(&self) -> RunnerKind {
        RunnerKind::ClaudeCode
    }

    fn check_available(&self) -> Availability {
        if let Availability::Unavailable { reason } = self.process.availability() {
            return Availability::Unavailable { reason };
        }
        match self.availability() {
            Ok(version) => Availability::Ready { version },
            Err(reason) => Availability::Unavailable { reason },
        }
    }

    fn start(&self, req: RunRequest) -> Result<Box<dyn RunHandle>, RunnerError> {
        let spec = self.spec(&req)?;
        Ok(Box::new(self.process.start(&req.policy, spec)?))
    }
}
