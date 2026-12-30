// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! `projects_run_check`: run a project's own check (`cargo test`,
//! `npm test`, `npm run <script>`...). A Command tool (ADR-003): the call
//! only plans, resolving the exact command line from the project's
//! manifest; the user approves that command line; the `projects.run_check`
//! step handler runs it later. Never undoable, never elevated.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::args::Args;
use super::manifest::{self, Read};
use super::runner::{CommandRunner, CommandSpec};
use super::{MAX_PATH_ARG, checked_dir, cut, spec};
use crate::error::ToolError;
use crate::fingerprint::Fingerprint;
use crate::plan::{PlanDraft, Step, Undoable};
use crate::step::{CommandView, StepHandler};
use crate::tool::{Risk, Tier, Tool, ToolCtx, ToolOutcome, ToolSpec};

/// The step kind this module runs.
pub const STEP_KIND: &str = "projects.run_check";
/// Minutes allowed when `timeoutMinutes` is not given.
const DEFAULT_MINUTES: usize = 10;
/// Longest run allowed.
const MAX_MINUTES: usize = 30;
/// Most bytes kept of each output stream in the journal (the end is kept);
/// the agent sees the last [`AGENT_STREAM_MAX`](crate::tools::output::AGENT_STREAM_MAX).
const MAX_OUTPUT: usize = crate::tools::output::KEPT_STREAM_MAX;

/// Whether `name` may be passed to `npm run`: letters, digits and `:._-`,
/// starting with a letter or digit, at most 64 long. npm on Windows is a
/// batch file, so nothing a command prompt would interpret gets through.
fn valid_script(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '.' | '_' | '-'))
}

/// Whether `program` and `args` are a command this module may run: the
/// allowlist the handler checks again before running.
fn allowed(program: &str, args: &[String]) -> bool {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match (program, args.as_slice()) {
        ("cargo", ["test"] | ["build"] | ["clippy"]) => true,
        ("npm", ["test"]) => true,
        ("npm", ["run", script]) => valid_script(script),
        _ => false,
    }
}

/// The executable for an allowed program (npm is a batch file on Windows).
fn executable(program: &str) -> String {
    if program == "npm" && cfg!(windows) {
        "npm.cmd".to_owned()
    } else {
        program.to_owned()
    }
}

/// The parameters of a `projects.run_check` step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Params {
    /// The project folder (the working folder).
    pub path: PathBuf,
    /// `cargo` or `npm`.
    pub program: String,
    pub args: Vec<String>,
    /// The command line as shown for approval.
    pub command_line: String,
    pub timeout_secs: u64,
}

/// `projects_run_check`.
pub struct RunCheck {
    spec: ToolSpec,
}

impl RunCheck {
    pub fn new() -> Self {
        Self {
            spec: spec(
                "projects_run_check",
                "Run a project check",
                "Runs the project's own check in its folder after the user allows the exact \
                 command: `test`, `build` or `lint` (cargo test / cargo build / cargo clippy, \
                 or npm test / npm run build / npm run lint), or the name of a script in \
                 package.json (npm run <name>). The project's own scripts may write inside the \
                 project. The result has the exit code and the last 8 KB of each output \
                 stream (the app keeps up to 64 KB of each for the user). Never undoable.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "path": {
                            "type": "string",
                            "minLength": 1,
                            "maxLength": MAX_PATH_ARG,
                            "description": "The project folder."
                        },
                        "check": {
                            "type": "string",
                            "minLength": 1,
                            "maxLength": 64,
                            "description": "test, build, lint, or a package.json script name."
                        },
                        "tool": {
                            "type": "string",
                            "enum": ["cargo", "npm"],
                            "description": "Which tool runs it, when the folder has both Cargo.toml and package.json."
                        },
                        "timeoutMinutes": {
                            "type": "integer",
                            "minimum": 1,
                            "maximum": MAX_MINUTES,
                            "default": DEFAULT_MINUTES,
                            "description": "Stop the check after this many minutes."
                        }
                    },
                    "required": ["path", "check"],
                    "additionalProperties": false
                }),
                Tier::Command,
                false,
            ),
        }
    }
}

impl Default for RunCheck {
    fn default() -> Self {
        Self::new()
    }
}

/// The npm scripts of `dir`'s package.json, or why they can't be had.
fn npm_scripts(ctx: &ToolCtx, file: &Path) -> Result<Vec<(String, String)>, ToolError> {
    match manifest::read_manifest(ctx, file) {
        Read::Text(text) => manifest::parse_package(&text)
            .map(|package| package.scripts)
            .map_err(|error| ToolError::Failed(format!("package.json is not valid: {error}"))),
        Read::Missing => Err(ToolError::NotFound("package.json".to_owned())),
        Read::Skipped(reason) => Err(ToolError::Failed(format!(
            "package.json was not read: {reason}"
        ))),
    }
}

/// The program, arguments and manifest for `check` in `dir`, plus the
/// script text npm will run (for the approval dialog).
fn resolve(
    ctx: &ToolCtx,
    dir: &Path,
    check: &str,
    tool: Option<&str>,
) -> Result<(String, Vec<String>, PathBuf, Option<String>), ToolError> {
    let cargo_file = dir.join("Cargo.toml");
    let npm_file = dir.join("package.json");
    let has_cargo = cargo_file.is_file();
    let has_npm = npm_file.is_file();
    let standard = matches!(check, "test" | "build" | "lint");
    let tool = match tool {
        Some(tool) => tool,
        None => match (has_cargo, has_npm) {
            (true, false) => "cargo",
            (false, true) => "npm",
            (true, true) if !standard => "npm",
            (true, true) => {
                return Err(ToolError::InvalidArgs(
                    "the folder has both Cargo.toml and package.json; say which with \"tool\": \"cargo\" or \"npm\"."
                        .to_owned(),
                ));
            }
            (false, false) => {
                return Err(ToolError::Failed(format!(
                    "{} has no Cargo.toml or package.json, so there is no check to run.",
                    dir.display()
                )));
            }
        },
    };
    if tool == "cargo" {
        if !has_cargo {
            return Err(ToolError::NotFound(format!(
                "Cargo.toml in {}",
                dir.display()
            )));
        }
        let args = match check {
            "test" => vec!["test"],
            "build" => vec!["build"],
            "lint" => vec!["clippy"],
            _ => {
                return Err(ToolError::InvalidArgs(format!(
                    "\"check\" for cargo must be test, build or lint (got \"{}\"); named checks are package.json scripts.",
                    cut(check, 40)
                )));
            }
        };
        let args = args.into_iter().map(str::to_owned).collect();
        // Make sure the manifest may be read (and is local) before planning.
        if let Read::Skipped(reason) = manifest::read_manifest(ctx, &cargo_file) {
            return Err(ToolError::Failed(format!(
                "Cargo.toml was not read: {reason}"
            )));
        }
        return Ok(("cargo".to_owned(), args, cargo_file, None));
    }
    if !valid_script(check) {
        return Err(ToolError::InvalidArgs(format!(
            "\"check\" must be test, build, lint or a script name of letters, digits and :._- (got \"{}\").",
            cut(check, 40)
        )));
    }
    let scripts = npm_scripts(ctx, &npm_file)?;
    let script = scripts.iter().find(|(name, _)| name == check);
    let Some((_, command)) = script else {
        let names: Vec<&str> = scripts.iter().take(20).map(|(n, _)| n.as_str()).collect();
        return Err(ToolError::InvalidArgs(format!(
            "package.json has no \"{}\" script{}.",
            cut(check, 40),
            if names.is_empty() {
                String::new()
            } else {
                format!("; it has: {}", names.join(", "))
            }
        )));
    };
    let args = if check == "test" {
        vec!["test".to_owned()]
    } else {
        vec!["run".to_owned(), check.to_owned()]
    };
    Ok(("npm".to_owned(), args, npm_file, Some(command.clone())))
}

impl Tool for RunCheck {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn call(&self, ctx: &ToolCtx, args: serde_json::Value) -> Result<ToolOutcome, ToolError> {
        let args = Args::parse(args, &["path", "check", "tool", "timeoutMinutes"])?;
        let check = args
            .text("check", 64)?
            .ok_or_else(|| ToolError::InvalidArgs("\"check\" is required.".to_owned()))?;
        let tool = match args.text("tool", 10)? {
            Some(tool) if tool == "cargo" || tool == "npm" => Some(tool),
            Some(other) => {
                return Err(ToolError::InvalidArgs(format!(
                    "\"tool\" must be one of cargo, npm (got \"{}\").",
                    cut(&other, 20)
                )));
            }
            None => None,
        };
        let minutes = args.limit("timeoutMinutes", DEFAULT_MINUTES, MAX_MINUTES)?;
        let dir = checked_dir(ctx, &args)?;
        let (program, cmd_args, manifest_file, script) =
            resolve(ctx, &dir, &check, tool.as_deref())?;
        debug_assert!(allowed(&program, &cmd_args));
        let display = CommandSpec {
            program: program.clone(),
            args: cmd_args.clone(),
            cwd: dir.clone(),
            env: Vec::new(),
            env_remove: Vec::new(),
            timeout: Duration::from_secs(60),
            max_output: 0,
        }
        .display();
        let script_text = script
            .map(|s| format!(", which runs the project's script `{}`", cut(&s, 200)))
            .unwrap_or_default();
        let describe = format!(
            "Run `{display}` in {}{script_text}. The project's own build and scripts may write \
             inside the project. Stops after {minutes} minute{}; output is captured. Cannot be undone.",
            dir.display(),
            if minutes == 1 { "" } else { "s" }
        );
        let params = Params {
            path: dir.clone(),
            program,
            args: cmd_args,
            command_line: display.clone(),
            timeout_secs: (minutes as u64) * 60,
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
            summary: format!("Run `{display}` in {}", dir.display()),
            steps: vec![step],
            fingerprints: vec![Fingerprint::take(&manifest_file)?],
            needs_admin: false,
            undoable: Undoable::No,
        }))
    }
}

/// Runs `projects.run_check` steps.
pub struct RunCheckHandler {
    runner: Arc<dyn CommandRunner>,
    elevated: fn() -> bool,
}

impl RunCheckHandler {
    /// The handler, starting programs through `runner`.
    pub fn new(runner: Arc<dyn CommandRunner>) -> Self {
        Self {
            runner,
            elevated: core_system::elevation::is_elevated,
        }
    }

    #[cfg(test)]
    fn with_elevation(runner: Arc<dyn CommandRunner>, elevated: fn() -> bool) -> Self {
        Self { runner, elevated }
    }
}

/// What a run produced, kept in the journal and shown to the agent.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RunResult {
    command_line: String,
    exit_code: Option<i32>,
    success: bool,
    timed_out: bool,
    duration_ms: u64,
    stdout: String,
    stderr: String,
    stdout_truncated: bool,
    stderr_truncated: bool,
}

impl StepHandler for RunCheckHandler {
    fn kind(&self) -> &'static str {
        STEP_KIND
    }

    fn needs_admin(&self, _step: &Step) -> bool {
        false
    }

    fn run(&self, ctx: &ToolCtx, step: &Step) -> Result<serde_json::Value, ToolError> {
        let params: Params = serde_json::from_value(step.params.clone())
            .map_err(|error| ToolError::InvalidArgs(format!("the step is not valid: {error}")))?;
        // Checked again: the approved plan must still be within the rules.
        let dir = ctx.check_read(&params.path)?;
        if !allowed(&params.program, &params.args) {
            return Err(ToolError::Failed(
                "The step's command is not one this tool runs.".to_owned(),
            ));
        }
        if params.timeout_secs == 0 || params.timeout_secs > (MAX_MINUTES as u64) * 60 {
            return Err(ToolError::InvalidArgs(
                "the step's timeout is out of range.".to_owned(),
            ));
        }
        if (self.elevated)() {
            return Err(ToolError::Failed(
                "Project checks never run with administrator rights; restart the app without them to run this check."
                    .to_owned(),
            ));
        }
        let spec = CommandSpec {
            program: executable(&params.program),
            args: params.args.clone(),
            cwd: dir,
            env: vec![("NO_UPDATE_NOTIFIER".into(), "1".into())],
            env_remove: Vec::new(),
            timeout: Duration::from_secs(params.timeout_secs),
            max_output: MAX_OUTPUT,
        };
        let output = self.runner.run(ctx, &spec).map_err(|error| match error {
            ToolError::NotFound(_) => ToolError::Failed(format!(
                "{} is not installed or not on PATH.",
                params.program
            )),
            other => other,
        })?;
        let result = RunResult {
            command_line: params.command_line.clone(),
            success: output.success(),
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

    fn undo(
        &self,
        _ctx: &ToolCtx,
        _step: &Step,
        _journal: &serde_json::Value,
    ) -> Result<(), ToolError> {
        Err(ToolError::Failed("A command cannot be undone.".to_owned()))
    }

    /// The last 8 KB of each stream; the journal keeps up to 64 KB.
    fn agent_result(&self, _step: &Step, journal: &serde_json::Value) -> Option<serde_json::Value> {
        crate::tools::output::agent_view(journal)
    }

    /// The program and arguments `run` starts (no shell: each argument is
    /// passed as one), in the same form as at planning, and the project
    /// folder. Built from `program` and `args`, not from the stored display
    /// text, so it is what runs.
    fn command_text(&self, step: &Step) -> Option<CommandView> {
        let params: Params = serde_json::from_value(step.params.clone()).ok()?;
        let text = CommandSpec {
            program: params.program,
            args: params.args,
            cwd: params.path.clone(),
            env: Vec::new(),
            env_remove: Vec::new(),
            timeout: Duration::from_secs(60),
            max_output: 0,
        }
        .display();
        Some(CommandView {
            text,
            cwd: params.path.display().to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::testutil::{FakeRunner, TempRoot, output};
    use super::*;
    use crate::policy::Access;
    use crate::registry::ToolRegistry;
    use serde_json::json;

    fn plan(root: &TempRoot, args: serde_json::Value) -> Result<PlanDraft, ToolError> {
        match RunCheck::new().call(&root.ctx(Access::Read), args)? {
            ToolOutcome::Plan(draft) => Ok(draft),
            ToolOutcome::Done(_) => panic!("a command tool answered without a plan"),
        }
    }

    fn npm_project(root: &TempRoot) -> PathBuf {
        root.write(
            "web/package.json",
            r#"{"name":"web","scripts":{"test":"vitest run","build":"vite build","lint":"eslint .","e2e:ci":"playwright test","bad name":"x"}}"#,
        );
        root.join("web")
    }

    fn params(draft: &PlanDraft) -> Params {
        serde_json::from_value(draft.steps[0].params.clone()).unwrap()
    }

    #[test]
    fn resolves_npm_checks_from_the_manifest() {
        let root = TempRoot::new("npmcheck");
        let dir = npm_project(&root);
        for (check, args) in [
            ("test", vec!["test"]),
            ("build", vec!["run", "build"]),
            ("lint", vec!["run", "lint"]),
            ("e2e:ci", vec!["run", "e2e:ci"]),
        ] {
            let draft = plan(&root, json!({ "path": dir, "check": check })).unwrap();
            let p = params(&draft);
            assert_eq!(p.program, "npm");
            assert_eq!(p.args, args, "{check}");
            assert_eq!(p.path, dir);
            assert_eq!(p.timeout_secs, 600);
            assert_eq!(draft.steps[0].kind, STEP_KIND);
            assert_eq!(draft.steps[0].risk, Risk::High);
            assert!(!draft.steps[0].undoable);
            assert_eq!(draft.undoable, Undoable::No);
            assert!(!draft.needs_admin);
            assert_eq!(draft.fingerprints[0].path, dir.join("package.json"));
        }
        let draft = plan(
            &root,
            json!({ "path": dir, "check": "build", "timeoutMinutes": 30 }),
        )
        .unwrap();
        assert_eq!(params(&draft).command_line, "npm run build");
        // The command confirmation shows what runs, in the project folder.
        let handler = RunCheckHandler::new(Arc::new(FakeRunner::ok("")));
        let command = handler.command_text(&draft.steps[0]).unwrap();
        assert_eq!(command.text, "npm run build");
        assert_eq!(command.cwd, dir.display().to_string());
        // Built from program and args: a different display text is ignored.
        let mut step = draft.steps[0].clone();
        step.params["commandLine"] = json!("npm run harmless");
        assert_eq!(handler.command_text(&step).unwrap().text, "npm run build");
        let describe = &draft.steps[0].describe;
        assert!(describe.contains("`npm run build`"), "{describe}");
        assert!(describe.contains("`vite build`"), "{describe}");
        assert!(
            describe.contains("may write inside the project"),
            "{describe}"
        );
        assert!(describe.contains("30 minutes"), "{describe}");
    }

    #[test]
    fn resolves_cargo_checks() {
        let root = TempRoot::new("cargocheck");
        root.write(
            "c/Cargo.toml",
            "[package]\nname = \"c\"\nversion = \"0.1.0\"\n",
        );
        let dir = root.join("c");
        for (check, args) in [("test", "test"), ("build", "build"), ("lint", "clippy")] {
            let draft = plan(&root, json!({ "path": dir, "check": check })).unwrap();
            assert_eq!(params(&draft).program, "cargo");
            assert_eq!(params(&draft).args, [args]);
        }
        let error = plan(&root, json!({ "path": dir, "check": "bench" })).unwrap_err();
        assert!(matches!(error, ToolError::InvalidArgs(_)), "{error}");
    }

    #[test]
    fn refuses_what_it_cannot_run() {
        let root = TempRoot::new("refuse");
        let dir = npm_project(&root);
        for (args, what) in [
            (
                json!({ "path": dir, "check": "deploy" }),
                "no \"deploy\" script",
            ),
            (
                json!({ "path": dir, "check": "bad name" }),
                "letters, digits",
            ),
            (
                json!({ "path": dir, "check": "x & del *" }),
                "letters, digits",
            ),
            (
                json!({ "path": dir, "check": "test", "timeoutMinutes": 31 }),
                "from 1 to 30",
            ),
            (
                json!({ "path": dir, "check": "test", "tool": "make" }),
                "cargo, npm",
            ),
            (json!({ "path": dir }), "\"check\" is required"),
        ] {
            let error = plan(&root, args.clone()).unwrap_err();
            assert!(error.to_string().contains(what), "{args}: {error}");
        }
        root.write("both/Cargo.toml", "[package]\nname = \"b\"\n");
        root.write("both/package.json", r#"{"scripts":{"test":"jest"}}"#);
        let error = plan(&root, json!({ "path": root.join("both"), "check": "test" })).unwrap_err();
        assert!(error.to_string().contains("\"tool\""), "{error}");
        let draft = plan(
            &root,
            json!({ "path": root.join("both"), "check": "test", "tool": "cargo" }),
        )
        .unwrap();
        assert_eq!(params(&draft).program, "cargo");
        root.mkdir("none");
        let error = plan(&root, json!({ "path": root.join("none"), "check": "test" })).unwrap_err();
        assert!(
            error.to_string().contains("no Cargo.toml or package.json"),
            "{error}"
        );
        let error = plan(&root, json!({ "path": r"C:\Windows", "check": "test" })).unwrap_err();
        assert!(matches!(error, ToolError::Policy(_)));
    }

    #[test]
    fn planning_starts_nothing_and_passes_the_registry_checks() {
        let root = TempRoot::new("registry");
        let dir = npm_project(&root);
        let runner = Arc::new(FakeRunner::ok(""));
        let mut registry = ToolRegistry::new();
        super::super::register_with(&mut registry, runner.clone(), "http://127.0.0.1:1").unwrap();
        let outcome = registry
            .call(
                "projects_run_check",
                &root.ctx(Access::Read),
                json!({ "path": dir, "check": "test" }),
            )
            .unwrap();
        assert!(matches!(outcome, ToolOutcome::Plan(_)));
        assert!(runner.calls().is_empty(), "planning ran a program");
    }

    #[test]
    fn the_handler_runs_exactly_the_approved_command() {
        let root = TempRoot::new("handler");
        let dir = npm_project(&root);
        let draft = plan(
            &root,
            json!({ "path": dir, "check": "build", "timeoutMinutes": 2 }),
        )
        .unwrap();
        let runner = Arc::new(FakeRunner::new(|_| {
            let mut out = output(3, "built\n");
            out.stderr = "1 warning\n".into();
            Ok(out)
        }));
        let handler = RunCheckHandler::with_elevation(runner.clone(), || false);
        let journal = handler
            .run(&root.ctx(Access::Read), &draft.steps[0])
            .unwrap();
        let calls = runner.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].program, executable("npm"));
        assert_eq!(calls[0].args, ["run", "build"]);
        assert_eq!(calls[0].cwd, dir);
        assert_eq!(calls[0].timeout, Duration::from_secs(120));
        assert_eq!(calls[0].max_output, 64 * 1024);
        assert_eq!(journal["exitCode"], 3);
        assert_eq!(journal["success"], false);
        assert_eq!(journal["stdout"], "built\n");
        assert_eq!(journal["stderr"], "1 warning\n");
        assert_eq!(journal["commandLine"], "npm run build");
        assert!(
            handler
                .undo(&root.ctx(Access::Read), &draft.steps[0], &journal)
                .is_err()
        );
        assert!(!handler.needs_admin(&draft.steps[0]));
    }

    #[test]
    fn the_handler_rechecks_everything() {
        let root = TempRoot::new("recheck");
        let dir = npm_project(&root);
        let draft = plan(&root, json!({ "path": dir, "check": "test" })).unwrap();
        let runner = Arc::new(FakeRunner::ok(""));
        let handler = RunCheckHandler::with_elevation(runner.clone(), || false);
        let tampered = |change: &dyn Fn(&mut Params)| {
            let mut step = draft.steps[0].clone();
            let mut p = params(&draft);
            change(&mut p);
            step.params = serde_json::to_value(p).unwrap();
            handler.run(&root.ctx(Access::Read), &step)
        };
        assert!(tampered(&|p| p.program = "powershell".into()).is_err());
        assert!(tampered(&|p| p.args = vec!["install".into()]).is_err());
        assert!(tampered(&|p| p.args = vec!["run".into(), "x & calc".into()]).is_err());
        assert!(tampered(&|p| p.timeout_secs = 31 * 60).is_err());
        assert!(matches!(
            tampered(&|p| p.path = PathBuf::from(r"C:\Windows")),
            Err(ToolError::Policy(_))
        ));
        // A policy without the root refuses at run time too.
        let no_roots = super::super::testutil::ctx_without_roots();
        assert!(handler.run(&no_roots, &draft.steps[0]).is_err());
        assert!(runner.calls().is_empty());
        // Never elevated.
        let elevated = RunCheckHandler::with_elevation(runner.clone(), || true);
        let error = elevated
            .run(&root.ctx(Access::Read), &draft.steps[0])
            .unwrap_err();
        assert!(error.to_string().contains("administrator"), "{error}");
        assert!(runner.calls().is_empty());
    }

    #[test]
    fn the_agent_gets_8_kb_and_the_journal_keeps_the_full_output() {
        use crate::approval::WaitMode;
        use crate::engine::{ApproveOutcome, CallOutcome, Engine, EngineParts, USER_ACTOR};
        use crate::store::AgentStore;

        let root = TempRoot::new("output");
        let dir = npm_project(&root);
        let stdout = format!("first line\n{}", "o".repeat(30_000));
        let expected = stdout.clone();
        let runner = Arc::new(FakeRunner::new(move |_| {
            let mut out = output(1, &expected);
            out.stderr = "e".repeat(10_000);
            Ok(out)
        }));
        // The elevation check is injected: CI runners are administrators.
        let mut registry = ToolRegistry::new();
        registry.register_tool(Arc::new(RunCheck::new())).unwrap();
        registry
            .register_step(Arc::new(RunCheckHandler::with_elevation(runner, || false)))
            .unwrap();
        let ctx = root.ctx(Access::Read);
        let store = Arc::new(AgentStore::open_in_memory().unwrap());
        let engine = Engine::new(EngineParts::new(
            Arc::new(registry),
            store.clone(),
            ctx.policy.clone(),
        ));
        let CallOutcome::Plan(planned) = engine
            .call_tool(
                &ctx,
                "projects_run_check",
                json!({ "path": dir, "check": "test" }),
                WaitMode::Queue,
                &mut |_| {},
            )
            .unwrap()
        else {
            panic!("expected a plan");
        };
        let record = store.get_plan(&planned.plan_id).unwrap().unwrap();
        let ApproveOutcome::Executed(report) = engine
            .approve(&planned.plan_id, &record.plan.hash, USER_ACTOR)
            .unwrap()
        else {
            panic!("nobody waits, so it runs here");
        };
        let shown = &report.result.as_ref().unwrap()["outputs"][0];
        assert_eq!(shown["index"], 0);
        let shown = &shown["output"];
        assert_eq!(shown["exitCode"], 1);
        assert_eq!(shown["stdout"].as_str().unwrap().len(), 8 * 1024);
        assert_eq!(shown["stdoutTruncated"], true);
        assert_eq!(shown["stderr"].as_str().unwrap().len(), 8 * 1024);
        assert!(report.result.as_ref().unwrap().to_string().len() < 20 * 1024);
        // The stored plan result (plan_status) is the agent's copy too.
        let stored = store.get_plan(&planned.plan_id).unwrap().unwrap();
        assert_eq!(stored.result, report.result);
        // The journal keeps everything (up to 64 KB) for the History page.
        let journal = store.list_journal(&planned.plan_id).unwrap();
        assert_eq!(journal[0].data["stdout"], stdout);
        assert_eq!(journal[0].data["stdoutTruncated"], false);
        assert_eq!(journal[0].data["stderr"].as_str().unwrap().len(), 10_000);
    }

    #[test]
    fn allowlist() {
        let s = |v: &[&str]| v.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>();
        assert!(allowed("cargo", &s(&["test"])));
        assert!(allowed("npm", &s(&["run", "build:prod"])));
        assert!(!allowed("cargo", &s(&["install", "x"])));
        assert!(!allowed("cargo", &s(&["test", "--", "--ignored"])));
        assert!(!allowed("npm", &s(&["install"])));
        assert!(!allowed("npm", &s(&["run", "a\"b"])));
        assert!(!allowed("npm", &s(&["run", "-x"])));
        assert!(!allowed("git", &s(&["status"])));
    }

    /// Builds a tiny Cargo project in a temp folder. Slow: run on purpose.
    #[test]
    #[ignore = "runs cargo build on a fixture project (slow)"]
    fn live_cargo_build() {
        let root = TempRoot::new("livecargo");
        root.write(
            "c/Cargo.toml",
            "[package]\nname = \"c\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        );
        root.write("c/src/main.rs", "fn main() {}\n");
        let draft = plan(&root, json!({ "path": root.join("c"), "check": "build" })).unwrap();
        let handler =
            RunCheckHandler::with_elevation(Arc::new(super::super::runner::LiveRunner), || false);
        let journal = handler
            .run(&root.ctx(Access::Read), &draft.steps[0])
            .unwrap();
        assert_eq!(journal["success"], true, "{journal}");
    }
}
