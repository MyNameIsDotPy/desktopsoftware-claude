// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! `run_command` (task T1.8, docs/agents/tools.md "Shell"): one PowerShell
//! command in a working folder inside a root.
//!
//! A Command tool (ADR-003): the call only plans. The `shell.run` step
//! carries the exact command text, the working folder and the timeout; the
//! user approves that text, shown verbatim (the approval dialog shows the
//! first 300 characters in the step's description, the full text is in its
//! parameters); nothing is rewritten. Planning starts no process.
//!
//! The step handler runs it only if the app is not elevated (ADR-007: never
//! elevated), after checking the folder again, through [`ShellRunner`]:
//! `powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass
//! -Command -` with the command on stdin, no window, the whole process
//! tree in a Job Object ended on timeout or cancel. The journal keeps up to
//! 64 KB of each output stream; the agent sees the last 8 KB of each
//! (ADR-005a). Never undoable.

mod process;
mod script;

#[cfg(all(test, windows))]
mod tests;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub use process::{LiveShell, ShellOutput, ShellRunner, ShellSpec};

use crate::error::ToolError;
use crate::plan::{PlanDraft, Step, Undoable};
use crate::registry::{RegistryError, ToolRegistry};
use crate::step::{CommandView, StepHandler};
use crate::tool::{Risk, Tier, Tool, ToolCtx, ToolOutcome, ToolSpec};
use crate::tools::output::{KEPT_STREAM_MAX, agent_view};

/// The step kind this module runs.
pub const STEP_KIND: &str = "shell.run";
/// Longest command, in characters.
pub const MAX_COMMAND_CHARS: usize = 8000;
/// Seconds allowed when `timeoutSeconds` is not given.
pub const DEFAULT_TIMEOUT_SECS: u64 = 120;
/// Longest run allowed: 30 minutes.
pub const MAX_TIMEOUT_SECS: u64 = 1800;
/// Characters of the command shown in the step's description.
const SHOWN_CHARS: usize = 300;
/// Longest working-folder argument accepted.
const MAX_PATH_ARG: usize = 4096;

/// Registers `run_command` and the `shell.run` step handler.
pub fn register(registry: &mut ToolRegistry) -> Result<(), RegistryError> {
    register_with(
        registry,
        Arc::new(LiveShell),
        core_system::elevation::is_elevated,
    )
}

/// Registers with `runner` starting the commands and `elevated` telling
/// whether the app runs with administrator rights.
pub fn register_with(
    registry: &mut ToolRegistry,
    runner: Arc<dyn ShellRunner>,
    elevated: fn() -> bool,
) -> Result<(), RegistryError> {
    registry.register_tool(Arc::new(RunCommand::new()))?;
    registry.register_step(Arc::new(RunCommandHandler { runner, elevated }))?;
    Ok(())
}

/// The parameters of a `shell.run` step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Params {
    /// The PowerShell text, exactly as the agent gave it.
    pub command: String,
    /// The working folder.
    pub cwd: PathBuf,
    /// Stop after this many seconds.
    pub timeout_seconds: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Args {
    command: String,
    cwd: PathBuf,
    timeout_seconds: Option<u64>,
}

/// Refuses an empty, blank or too long command, or one holding NUL.
fn check_command(command: &str) -> Result<(), ToolError> {
    if command.trim().is_empty() {
        return Err(ToolError::InvalidArgs(
            "\"command\" may not be empty.".into(),
        ));
    }
    if command.chars().count() > MAX_COMMAND_CHARS {
        return Err(ToolError::InvalidArgs(format!(
            "\"command\" may be at most {MAX_COMMAND_CHARS} characters."
        )));
    }
    if command.contains('\0') {
        return Err(ToolError::InvalidArgs(
            "\"command\" may not contain NUL characters.".into(),
        ));
    }
    Ok(())
}

fn check_timeout(seconds: u64) -> Result<(), ToolError> {
    if (1..=MAX_TIMEOUT_SECS).contains(&seconds) {
        Ok(())
    } else {
        Err(ToolError::InvalidArgs(format!(
            "\"timeoutSeconds\" must be from 1 to {MAX_TIMEOUT_SECS}."
        )))
    }
}

/// The working folder, checked by the policy (read access is enough: the
/// user approves the exact text) and existing.
fn checked_cwd(ctx: &ToolCtx, cwd: &std::path::Path) -> Result<PathBuf, ToolError> {
    if cwd.as_os_str().len() > MAX_PATH_ARG {
        return Err(ToolError::InvalidArgs("\"cwd\" is too long.".into()));
    }
    let dir = ctx.check_read(cwd)?;
    match std::fs::metadata(&dir) {
        Ok(meta) if meta.is_dir() => Ok(dir),
        Ok(_) => Err(ToolError::InvalidArgs(format!(
            "{} is not a folder.",
            dir.display()
        ))),
        Err(_) => Err(ToolError::NotFound(format!("The folder {}", dir.display()))),
    }
}

/// The command as shown: the first 300 characters, then "…".
pub fn shown(command: &str) -> String {
    if command.chars().count() <= SHOWN_CHARS {
        command.to_owned()
    } else {
        let mut text: String = command.chars().take(SHOWN_CHARS).collect();
        text.push('…');
        text
    }
}

/// "2 minutes", "90 seconds".
fn duration_text(seconds: u64) -> String {
    match seconds {
        1 => "1 second".to_owned(),
        s if s % 60 == 0 && s / 60 == 1 => "1 minute".to_owned(),
        s if s % 60 == 0 => format!("{} minutes", s / 60),
        s => format!("{s} seconds"),
    }
}

/// `run_command`.
pub struct RunCommand {
    spec: ToolSpec,
}

impl RunCommand {
    /// The tool.
    pub fn new() -> Self {
        Self {
            spec: ToolSpec {
                name: "run_command".into(),
                title: "Run a PowerShell command".into(),
                description: format!(
                    "Runs one Windows PowerShell command (powershell.exe -NoProfile \
                     -NonInteractive) in a working folder inside an allowed folder, after the \
                     user allows the exact text. The command can do anything the user's \
                     account can, including using the network; it never runs with \
                     administrator rights. Stops after timeoutSeconds (default \
                     {DEFAULT_TIMEOUT_SECS}, at most {MAX_TIMEOUT_SECS}). The result has the \
                     exit code, whether it timed out, and the last 8 KB of stdout and stderr. \
                     Never undoable."
                ),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "command": {
                            "type": "string",
                            "minLength": 1,
                            "maxLength": MAX_COMMAND_CHARS,
                            "description": "The PowerShell text, shown to the user exactly as given."
                        },
                        "cwd": {
                            "type": "string",
                            "minLength": 1,
                            "maxLength": MAX_PATH_ARG,
                            "description": "The working folder: a full path inside an allowed folder."
                        },
                        "timeoutSeconds": {
                            "type": "integer",
                            "minimum": 1,
                            "maximum": MAX_TIMEOUT_SECS,
                            "default": DEFAULT_TIMEOUT_SECS,
                            "description": "Stop the command (and everything it started) after this many seconds."
                        }
                    },
                    "required": ["command", "cwd"],
                    "additionalProperties": false
                }),
                tier: Tier::Command,
                needs_admin: false,
                network: false,
            },
        }
    }
}

impl Default for RunCommand {
    fn default() -> Self {
        Self::new()
    }
}

impl Tool for RunCommand {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn call(&self, ctx: &ToolCtx, args: Value) -> Result<ToolOutcome, ToolError> {
        let args: Args = serde_json::from_value(args)
            .map_err(|error| ToolError::InvalidArgs(error.to_string()))?;
        check_command(&args.command)?;
        let timeout = args.timeout_seconds.unwrap_or(DEFAULT_TIMEOUT_SECS);
        check_timeout(timeout)?;
        let cwd = checked_cwd(ctx, &args.cwd)?;
        let describe = format!(
            "Run this PowerShell command in {} (stops after {}; it can change anything your \
             account can and may use the network; never with administrator rights; cannot be \
             undone):\n{}",
            cwd.display(),
            duration_text(timeout),
            shown(&args.command)
        );
        let params = Params {
            command: args.command,
            cwd: cwd.clone(),
            timeout_seconds: timeout,
        };
        let step = Step {
            index: 0,
            kind: STEP_KIND.to_owned(),
            params: serde_json::to_value(&params).map_err(|error| {
                ToolError::Failed(format!("Could not encode the step: {error}"))
            })?,
            describe,
            risk: Risk::High,
            undoable: false,
        };
        Ok(ToolOutcome::Plan(PlanDraft {
            summary: format!("Run a PowerShell command in {}", cwd.display()),
            steps: vec![step],
            fingerprints: Vec::new(),
            needs_admin: false,
            undoable: Undoable::No,
        }))
    }
}

/// Runs `shell.run` steps.
pub struct RunCommandHandler {
    runner: Arc<dyn ShellRunner>,
    elevated: fn() -> bool,
}

/// What a run produced, kept in the journal.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RunResult {
    command: String,
    cwd: PathBuf,
    exit_code: Option<i32>,
    success: bool,
    timed_out: bool,
    duration_ms: u64,
    stdout: String,
    stderr: String,
    stdout_truncated: bool,
    stderr_truncated: bool,
}

impl StepHandler for RunCommandHandler {
    fn kind(&self) -> &'static str {
        STEP_KIND
    }

    fn needs_admin(&self, _step: &Step) -> bool {
        false
    }

    fn run(&self, ctx: &ToolCtx, step: &Step) -> Result<Value, ToolError> {
        let params: Params = serde_json::from_value(step.params.clone())
            .map_err(|error| ToolError::InvalidArgs(format!("the step is not valid: {error}")))?;
        // Checked again: the approved plan must still be within the rules.
        check_command(&params.command)?;
        check_timeout(params.timeout_seconds)?;
        if (self.elevated)() {
            return Err(ToolError::Failed(
                "Commands never run with administrator rights; restart the app without them to \
                 run this command."
                    .to_owned(),
            ));
        }
        let cwd = checked_cwd(ctx, &params.cwd)?;
        let spec = ShellSpec {
            command: params.command.clone(),
            cwd: cwd.clone(),
            timeout: Duration::from_secs(params.timeout_seconds),
            max_output: KEPT_STREAM_MAX,
        };
        let output = self.runner.run(ctx, &spec)?;
        let result = RunResult {
            command: params.command,
            cwd,
            success: output.exit_code == Some(0) && !output.timed_out,
            exit_code: output.exit_code,
            timed_out: output.timed_out,
            duration_ms: output.duration_ms,
            stdout: output.stdout,
            stderr: output.stderr,
            stdout_truncated: output.stdout_truncated,
            stderr_truncated: output.stderr_truncated,
        };
        serde_json::to_value(result)
            .map_err(|error| ToolError::Failed(format!("Could not encode the result: {error}")))
    }

    fn undo(&self, _ctx: &ToolCtx, _step: &Step, _journal: &Value) -> Result<(), ToolError> {
        Err(ToolError::Failed("A command cannot be undone.".to_owned()))
    }

    /// The approved text exactly as `run` runs it (the string
    /// `script::stdin_line` rebuilds character for character), and the
    /// working folder. Never shortened or reformatted, unlike
    /// [`shown`] in the step's sentence.
    fn command_text(&self, step: &Step) -> Option<CommandView> {
        let params: Params = serde_json::from_value(step.params.clone()).ok()?;
        Some(CommandView {
            text: params.command,
            cwd: params.cwd.display().to_string(),
        })
    }

    /// The last 8 KB of each stream, without the command text the agent
    /// already has; the journal keeps up to 64 KB of each.
    fn agent_result(&self, _step: &Step, journal: &Value) -> Option<Value> {
        let mut view = agent_view(journal)?;
        if let Some(map) = view.as_object_mut() {
            map.remove("command");
        }
        Some(view)
    }
}
