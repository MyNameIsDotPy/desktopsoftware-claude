// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! The OpenCode runner (T2.5), exactly as ADR-006 "Verified form" says
//! (OpenCode 2.4.2):
//!
//! - `opencode run --standalone --archived --format json -m <provider/model>
//!   --agent utility-locked`, the prompt on stdin. `-m` is required: without
//!   it the default free model can hit its limit;
//! - env `OPENCODE_CONFIG_CONTENT`: the generated agent `utility-locked`
//!   (deny `*`, then one explicit allow per tool of the live registry,
//!   `utility_<name>`, so a future built-in called `utility_…` can't slip
//!   in; the last matching rule wins) and the `utility` remote server with
//!   the run's token, `"oauth":false,"codemode":false`. The run's token is
//!   only there, never in the arguments;
//! - env `OPENCODE_DISABLE_PROJECT_CONFIG=1`; the user's global config is
//!   loaded (product decision);
//! - the JSON-lines stream (`step_start`, `tool_use`, `text`,
//!   `step_finish`, `error`) becomes [`RunEvent`]s ([`OpenCodeParser`]). The
//!   turn ends at the `step_finish` with reason `stop`; a process still
//!   running [`FINISH_GRACE`] later is ended (2 of about 10 spike runs
//!   stalled there) and the run still counts as completed.
//!
//! One addition to the verified form: the server entry also sets
//! `"timeout"` (ms) above the approval wait. OpenCode's own default for MCP
//! requests is 5 seconds, which would end every change tool that waits for
//! the user (ADR-005).

use std::ffi::OsString;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use super::launch::{self, Launch};
use super::probe::ProbeRunner;
use super::process::{LineParser, ProcessRunner, ProcessSpec, Timeouts};
use super::{Availability, RunEvent, RunHandle, RunRequest, Runner, RunnerError};
use crate::connect::{self, SERVER_NAME};
use crate::registry::ToolRegistry;
use crate::tool::RunnerKind;

/// The generated agent's name.
pub const AGENT: &str = "utility-locked";
/// The oldest OpenCode whose lock-down was verified.
pub const MIN_VERSION: (u64, u64) = (2, 4);
/// How long OpenCode may keep running after its last step.
pub const FINISH_GRACE: Duration = Duration::from_secs(5);
/// How long `opencode models` may take.
pub const MODELS_TIMEOUT: Duration = Duration::from_secs(30);
/// How long `--version` and `run --help` may take.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(15);
/// How much longer than the approval wait a tool call may take.
const TOOL_TIMEOUT_MARGIN: Duration = Duration::from_secs(60);
/// The flags the lock-down needs, checked in `run --help`.
pub const REQUIRED_FLAGS: [&str; 3] = ["--standalone", "--agent", "--format"];

/// The permission (and tool) name OpenCode gives the registry tool `name`
/// of the `utility` server: `utility_<name>`, characters outside
/// `[A-Za-z0-9_-]` as `_`.
pub fn tool_name(name: &str) -> String {
    let clean: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("{SERVER_NAME}_{clean}")
}

/// The content of `OPENCODE_CONFIG_CONTENT`: the locked agent and the
/// `utility` server. `tools` are registry tool names.
pub fn config_content(url: &str, token: &str, tools: &[String], timeout: Duration) -> String {
    let mut permissions = vec![json!({ "action": "*", "resource": "*", "effect": "deny" })];
    permissions.extend(
        tools
            .iter()
            .map(|name| json!({ "action": tool_name(name), "resource": "*", "effect": "allow" })),
    );
    let config = json!({
        "agents": {
            AGENT: {
                "description": "Locked agent: the app's utility tools only",
                "mode": "primary",
                "permissions": permissions,
            }
        },
        "mcp": {
            "servers": {
                SERVER_NAME: {
                    "type": "remote",
                    "url": url,
                    "headers": { "Authorization": connect::bearer(token) },
                    "oauth": false,
                    "codemode": false,
                    "timeout": u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
                }
            }
        }
    });
    config.to_string()
}

/// The arguments after the program (and its launcher prefix).
pub fn args(model: &str) -> Vec<OsString> {
    [
        "run",
        "--standalone",
        "--archived",
        "--format",
        "json",
        "-m",
        model,
        "--agent",
        AGENT,
    ]
    .map(OsString::from)
    .to_vec()
}

/// The model the user picked, checked: required, `provider/model[#variant]`,
/// no spaces, not starting with `-`.
pub fn check_model(model: Option<&str>) -> Result<&str, RunnerError> {
    let model = model
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .ok_or_else(|| {
            RunnerError::Refused("Pick a model for OpenCode (provider/model).".to_owned())
        })?;
    let valid = model.contains('/')
        && !model.starts_with('-')
        && !model.starts_with('/')
        && !model.chars().any(|c| c.is_whitespace() || c.is_control());
    if !valid {
        return Err(RunnerError::Refused(format!(
            "\"{model}\" is not an OpenCode model; pick one as provider/model."
        )));
    }
    Ok(model)
}

/// `(major, minor, patch)` from `opencode --version` (`opencode v2.4.2`).
pub fn parse_version(text: &str) -> Option<(u64, u64, u64)> {
    text.split_whitespace().find_map(|word| {
        let word = word.trim_start_matches(['v', 'V']);
        let mut parts = word.split(['.', '-', '+']);
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next()?.parse().ok()?;
        let patch = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
        Some((major, minor, patch))
    })
}

/// Whether `run --help` lists every flag the lock-down needs.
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
            "This OpenCode lacks {} in `run`, so the app can't lock it down to its own tools.",
            missing.join(", ")
        ))
    }
}

/// The models OpenCode offers (`opencode models`), one `provider/model`
/// per line, for the model picker.
pub fn list_models(
    probe: &dyn connect::Runner,
    launch: &Launch,
    timeout: Duration,
) -> Result<Vec<String>, String> {
    let args: Vec<String> = launch
        .args([OsString::from("models")])
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let output = probe.run(&launch.program, &args, timeout)?;
    if !output.success() {
        return Err(format!(
            "OpenCode could not list its models: {}",
            output.reason()
        ));
    }
    Ok(output
        .stdout
        .lines()
        .map(str::trim)
        .filter(|line| check_model(Some(line)).is_ok())
        .map(str::to_owned)
        .collect())
}

/// At most `max` characters of `text`, with `…` when cut.
fn clip(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push('…');
    out
}

/// Turns OpenCode's `--format json` lines into [`RunEvent`]s.
#[derive(Debug, Default)]
pub struct OpenCodeParser {
    started: bool,
}

impl OpenCodeParser {
    /// A parser for one run.
    pub fn new() -> Self {
        Self::default()
    }
}

impl LineParser for OpenCodeParser {
    fn parse_line(&mut self, line: &str) -> Vec<RunEvent> {
        // Anything that isn't a JSON object (a log line) is skipped.
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return Vec::new();
        };
        let mut events = Vec::new();
        if !self.started
            && let Some(session) = value["sessionID"].as_str()
        {
            self.started = true;
            events.push(RunEvent::Started {
                session_ref: Some(session.to_owned()),
            });
        }
        let part = &value["part"];
        match value["type"].as_str().unwrap_or_default() {
            "step_start" => events.push(RunEvent::Thinking),
            "text" => {
                if let Some(text) = part["text"].as_str().filter(|t| !t.trim().is_empty()) {
                    events.push(RunEvent::AssistantText {
                        text: text.to_owned(),
                    });
                }
            }
            "tool_use" => {
                let tool = part["tool"].as_str().unwrap_or("tool");
                let name = tool
                    .strip_prefix(&format!("{SERVER_NAME}_"))
                    .unwrap_or(tool)
                    .to_owned();
                let state = &part["state"];
                let input = &state["input"];
                let args_summary = match input {
                    Value::Null => String::new(),
                    Value::Object(map) if map.is_empty() => String::new(),
                    other => clip(&other.to_string(), 200),
                };
                events.push(RunEvent::ToolCall {
                    name: name.clone(),
                    args_summary,
                });
                let ok = state["status"].as_str() == Some("completed");
                let summary = if ok {
                    state["output"].as_str().unwrap_or_default()
                } else {
                    state["error"].as_str().unwrap_or("The tool call failed.")
                };
                events.push(RunEvent::ToolResult {
                    name,
                    ok,
                    summary: clip(summary, 300),
                });
            }
            "step_finish" => match part["reason"].as_str().unwrap_or_default() {
                "stop" => events.push(RunEvent::Finished {
                    reason: "stop".to_owned(),
                }),
                "length" => events.push(RunEvent::Error {
                    message: "The model's answer was cut off at its length limit.".to_owned(),
                }),
                _ => {}
            },
            "error" => {
                let error = &value["error"];
                let message = error["message"]
                    .as_str()
                    .or_else(|| error.as_str())
                    .unwrap_or("OpenCode reported an error.");
                events.push(RunEvent::Error {
                    message: format!("OpenCode: {}", clip(message, 500)),
                });
            }
            _ => {}
        }
        events
    }
}

/// Finds OpenCode on `PATH` and resolves its npm launcher.
pub fn find_launch() -> Result<Launch, String> {
    let program = connect::find_program("opencode")
        .ok_or_else(|| "OpenCode isn't installed (opencode was not found on PATH).".to_owned())?;
    launch::resolve(&program, &|| connect::find_program("node"))
}

/// The OpenCode runner.
pub struct OpenCodeRunner {
    launch: Result<Launch, String>,
    tools: Vec<String>,
    process: ProcessRunner,
    probe: Arc<dyn connect::Runner>,
    timeouts: Timeouts,
}

impl std::fmt::Debug for OpenCodeRunner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenCodeRunner")
            .field("launch", &self.launch)
            .field("tools", &self.tools.len())
            .finish_non_exhaustive()
    }
}

impl OpenCodeRunner {
    /// OpenCode from `PATH`, allowed exactly the tools of `registry`.
    pub fn new(registry: &ToolRegistry) -> Self {
        Self {
            launch: find_launch(),
            tools: registry.specs().into_iter().map(|spec| spec.name).collect(),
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

    /// Uses this runner for `--version`, `run --help` and `models`.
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

    /// The program OpenCode is started as.
    pub fn launch(&self) -> Result<&Launch, String> {
        self.launch.as_ref().map_err(Clone::clone)
    }

    /// The models OpenCode offers, for the picker.
    pub fn models(&self) -> Result<Vec<String>, String> {
        list_models(self.probe.as_ref(), self.launch()?, MODELS_TIMEOUT)
    }

    /// What [`start`](Runner::start) runs for `req` (without starting it).
    pub fn spec(&self, req: &RunRequest) -> Result<ProcessSpec, RunnerError> {
        let launch = self.launch().map_err(RunnerError::Unavailable)?;
        let model = check_model(req.model.as_deref())?;
        let tool_timeout = req.approval_wait.saturating_add(TOOL_TIMEOUT_MARGIN);
        let config = config_content(&req.mcp_url, &req.mcp_token, &self.tools, tool_timeout);
        let mut env = vec![
            (
                OsString::from("OPENCODE_CONFIG_CONTENT"),
                OsString::from(config),
            ),
            (
                OsString::from("OPENCODE_DISABLE_PROJECT_CONFIG"),
                OsString::from("1"),
            ),
        ];
        env.extend(
            req.extra_env
                .iter()
                .map(|(n, v)| (OsString::from(n), OsString::from(v))),
        );
        Ok(ProcessSpec {
            program: launch.program.clone(),
            args: launch.args(args(model)),
            cwd: req.cwd.clone(),
            env,
            stdin: req.prompt.clone(),
            parser: Box::new(OpenCodeParser::new()),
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
            .map_err(|why| format!("OpenCode could not be started: {why}"))?;
        if !version.success() {
            return Err(format!("OpenCode didn't start: {}", version.reason()));
        }
        let text = version.stdout.trim().to_owned();
        let (major, minor, _) = parse_version(&text)
            .ok_or_else(|| format!("OpenCode's version \"{}\" can't be read.", clip(&text, 60)))?;
        if (major, minor) < MIN_VERSION {
            return Err(format!(
                "OpenCode {major}.{minor} is too old; the app needs {}.{} or newer to lock it down.",
                MIN_VERSION.0, MIN_VERSION.1
            ));
        }
        let help = self
            .probe
            .run(
                &launch.program,
                &probe_args(&["run", "--help"]),
                PROBE_TIMEOUT,
            )
            .map_err(|why| format!("OpenCode could not be started: {why}"))?;
        check_help(&format!("{}\n{}", help.stdout, help.stderr))?;
        Ok(Some(clip(&text, 60)))
    }
}

impl Runner for OpenCodeRunner {
    fn kind(&self) -> RunnerKind {
        RunnerKind::OpenCode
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
