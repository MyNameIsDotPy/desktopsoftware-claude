// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Tests of `run_command`: planning and the handler with a fake runner, and
//! harmless real PowerShell commands in temp folders.

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::Ordering;

use serde_json::json;

use super::*;
use crate::policy::{Access, PathPolicy, PolicyError, Root};
use crate::tool::Source;

struct TempRoot {
    path: PathBuf,
}

impl TempRoot {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "core-agents-shell-{name}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&path).unwrap();
        let path = std::fs::canonicalize(&path).unwrap();
        let path = PathBuf::from(path.to_string_lossy().trim_start_matches(r"\\?\"));
        Self { path }
    }

    fn join(&self, rest: &str) -> PathBuf {
        self.path.join(rest)
    }

    fn ctx(&self, access: Access) -> ToolCtx {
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

/// Records what it was asked to run; answers with `output`.
struct FakeShell {
    calls: Mutex<Vec<ShellSpec>>,
    output: ShellOutput,
}

impl FakeShell {
    fn new(output: ShellOutput) -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::new(Vec::new()),
            output,
        })
    }

    fn calls(&self) -> Vec<ShellSpec> {
        self.calls.lock().unwrap().clone()
    }
}

impl ShellRunner for FakeShell {
    fn run(&self, _ctx: &ToolCtx, spec: &ShellSpec) -> Result<ShellOutput, ToolError> {
        self.calls.lock().unwrap().push(spec.clone());
        Ok(self.output.clone())
    }
}

fn plan(ctx: &ToolCtx, args: Value) -> Result<PlanDraft, ToolError> {
    match RunCommand::new().call(ctx, args)? {
        ToolOutcome::Plan(draft) => Ok(draft),
        ToolOutcome::Done(_) => panic!("a command tool answered without a plan"),
    }
}

fn params(draft: &PlanDraft) -> Params {
    serde_json::from_value(draft.steps[0].params.clone()).unwrap()
}

fn live(elevated: fn() -> bool) -> RunCommandHandler {
    RunCommandHandler {
        runner: Arc::new(LiveShell),
        elevated,
    }
}

/// Runs `command` for real in `root` with `timeout` seconds; the journal.
fn run_live(root: &TempRoot, command: &str, timeout: u64) -> Result<Value, ToolError> {
    let ctx = root.ctx(Access::Read);
    let draft = plan(
        &ctx,
        json!({ "command": command, "cwd": root.path, "timeoutSeconds": timeout }),
    )?;
    live(|| false).run(&ctx, &draft.steps[0])
}

/// Whether process `pid` is still running.
#[cfg(windows)]
fn alive(pid: u32) -> bool {
    use windows::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    // SAFETY: the handle is closed below; `code` is a valid out pointer.
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut code = 0u32;
        let ok = GetExitCodeProcess(handle, &mut code).is_ok();
        let _ = CloseHandle(handle);
        ok && code == STILL_ACTIVE.0 as u32
    }
}

/// The pid a command wrote to `child.pid` in `root`, waiting a little.
fn child_pid(root: &TempRoot) -> u32 {
    for _ in 0..100 {
        if let Ok(text) = std::fs::read_to_string(root.join("child.pid"))
            && let Ok(pid) = text.trim().parse()
        {
            return pid;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("the command never wrote child.pid");
}

/// Starts a hidden child PowerShell that sleeps 60 s, writes its pid, then
/// sleeps 30 s itself.
const SLEEP_WITH_CHILD: &str = "$c = [Diagnostics.Process]::Start('powershell.exe', \
     '-NoProfile -NonInteractive -WindowStyle Hidden -Command Start-Sleep 60'); \
     Set-Content -Path child.pid -Value $c.Id; Start-Sleep 30";

// ------------------------------------------------------------- planning

#[test]
fn the_step_carries_the_exact_text() {
    let root = TempRoot::new("exact");
    let ctx = root.ctx(Access::Read);
    let command = "Get-ChildItem -Force | Where-Object { $_.Name -like \"*.txt\" }\r\n\
                   Write-Output 'it''s `ok` ñ 日本 😀'\n\n# done\t";
    let draft = plan(&ctx, json!({ "command": command, "cwd": root.path })).unwrap();
    let p = params(&draft);
    assert_eq!(p.command, command, "no rewriting");
    assert_eq!(p.cwd, root.path);
    assert_eq!(p.timeout_seconds, 120);
    let step = &draft.steps[0];
    assert_eq!(step.kind, STEP_KIND);
    assert_eq!(step.risk, Risk::High);
    assert!(!step.undoable);
    assert!(step.describe.ends_with(command), "{}", step.describe);
    assert!(step.describe.contains("2 minutes"), "{}", step.describe);
    assert!(step.describe.contains("network"), "{}", step.describe);
    assert_eq!(draft.undoable, Undoable::No);
    assert!(!draft.needs_admin);
    assert!(draft.summary.starts_with("Run a PowerShell command in "));
    // The transport line rebuilds exactly this text.
    assert_eq!(script::rebuilt(&script::stdin_line(command)), command);
}

#[test]
fn the_command_confirmation_shows_the_input_text_byte_for_byte() {
    let root = TempRoot::new("confirm");
    let ctx = root.ctx(Access::Read);
    // Quotes of every kind, CRLF and LF, a blank line, tabs, a trailing
    // space, non-ASCII and an astral character, and a long text (the
    // step's sentence shortens it; the confirmation must not).
    let command = format!(
        "Write-Output \"double\" 'single' `backtick`\r\n\
         \tif ($true) {{ 'ñ 日本 😀 é' }}\n\n# done \n{}",
        "x".repeat(500)
    );
    let draft = plan(&ctx, json!({ "command": command, "cwd": root.path })).unwrap();
    let handler = live(|| false);
    let view = handler.command_text(&draft.steps[0]).unwrap();
    assert_eq!(view.text.as_bytes(), command.as_bytes());
    assert_eq!(view.cwd, root.path.display().to_string());
    // The same string the transport line rebuilds and runs.
    assert_eq!(script::rebuilt(&script::stdin_line(&view.text)), command);
    // An invalid step shows nothing (the dialog then refuses to run it).
    let mut broken = draft.steps[0].clone();
    broken.params = json!({ "cmd": "x" });
    assert!(handler.command_text(&broken).is_none());
}

#[test]
fn long_commands_are_shortened_for_display_only() {
    let root = TempRoot::new("long");
    let ctx = root.ctx(Access::Read);
    let command = format!("Write-Output '{}'", "é".repeat(400));
    let draft = plan(
        &ctx,
        json!({ "command": command, "cwd": root.path, "timeoutSeconds": 90 }),
    )
    .unwrap();
    let describe = &draft.steps[0].describe;
    assert!(describe.ends_with('…'), "{describe}");
    assert!(describe.contains("90 seconds"), "{describe}");
    assert_eq!(shown(&command).chars().count(), 301);
    assert_eq!(params(&draft).command, command);
    assert_eq!(params(&draft).timeout_seconds, 90);
}

#[test]
fn bad_arguments_are_refused() {
    let root = TempRoot::new("args");
    let ctx = root.ctx(Access::Read);
    let cwd = root.path.clone();
    for (args, what) in [
        (json!({ "command": "", "cwd": cwd }), "may not be empty"),
        (
            json!({ "command": " \n\t", "cwd": cwd }),
            "may not be empty",
        ),
        (
            json!({ "command": "a".repeat(8001), "cwd": cwd }),
            "at most 8000",
        ),
        (json!({ "command": "a\0b", "cwd": cwd }), "NUL"),
        (
            json!({ "command": "dir", "cwd": cwd, "timeoutSeconds": 0 }),
            "from 1 to 1800",
        ),
        (
            json!({ "command": "dir", "cwd": cwd, "timeoutSeconds": 1801 }),
            "from 1 to 1800",
        ),
        (
            json!({ "command": "dir", "cwd": cwd, "shell": "cmd" }),
            "unknown field",
        ),
        (json!({ "command": "dir" }), "cwd"),
        (
            json!({ "command": "dir", "cwd": root.join("missing") }),
            "missing",
        ),
    ] {
        let error = plan(&ctx, args.clone()).unwrap_err();
        assert!(error.to_string().contains(what), "{args}: {error}");
    }
    // 8000 characters (not bytes) are fine.
    assert!(plan(&ctx, json!({ "command": "日".repeat(8000), "cwd": cwd })).is_ok());
}

#[test]
fn the_working_folder_must_be_inside_a_root() {
    let root = TempRoot::new("cwd");
    let other = TempRoot::new("cwd-other");
    let ctx = root.ctx(Access::Read);
    for cwd in [other.path.clone(), PathBuf::from(r"C:\Windows")] {
        let error = plan(&ctx, json!({ "command": "dir", "cwd": cwd })).unwrap_err();
        assert!(matches!(error, ToolError::Policy(_)), "{error}");
    }
    let error = plan(&ctx, json!({ "command": "dir", "cwd": root.join(r"..\x") })).unwrap_err();
    assert!(matches!(
        error,
        ToolError::Policy(PolicyError::Invalid { .. })
    ));
    // A Read root is enough: the user approves the exact text.
    assert!(plan(&ctx, json!({ "command": "dir", "cwd": root.path })).is_ok());
}

#[test]
fn planning_starts_no_process_and_passes_the_registry_checks() {
    let root = TempRoot::new("registry");
    let runner = FakeShell::new(ShellOutput::default());
    let mut registry = ToolRegistry::new();
    register_with(&mut registry, runner.clone(), || false).unwrap();
    let spec = registry.find("run_command").unwrap().spec().clone();
    assert_eq!(spec.tier, Tier::Command);
    assert!(!spec.needs_admin && !spec.network);
    assert!(spec.description.contains("network"));
    let outcome = registry
        .call(
            "run_command",
            &root.ctx(Access::Read),
            json!({ "command": "Remove-Item * -Recurse", "cwd": root.path }),
        )
        .unwrap();
    assert!(matches!(outcome, ToolOutcome::Plan(_)));
    assert!(runner.calls().is_empty(), "planning ran a command");
}

// ------------------------------------------------------------- handler

#[test]
fn the_handler_runs_exactly_the_approved_text_and_rechecks() {
    let root = TempRoot::new("handler");
    let other = TempRoot::new("handler-other");
    let ctx = root.ctx(Access::Read);
    let command = "Write-Output \"hi\"\n'two'";
    let draft = plan(
        &ctx,
        json!({ "command": command, "cwd": root.path, "timeoutSeconds": 5 }),
    )
    .unwrap();
    let runner = FakeShell::new(ShellOutput {
        exit_code: Some(4),
        stdout: "hi\n".into(),
        stderr: "warn\n".into(),
        ..ShellOutput::default()
    });
    let handler = RunCommandHandler {
        runner: runner.clone(),
        elevated: || false,
    };
    let journal = handler.run(&ctx, &draft.steps[0]).unwrap();
    let calls = runner.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].command, command);
    assert_eq!(calls[0].cwd, root.path);
    assert_eq!(calls[0].timeout, Duration::from_secs(5));
    assert_eq!(calls[0].max_output, 64 * 1024);
    assert_eq!(journal["exitCode"], 4);
    assert_eq!(journal["success"], false);
    assert_eq!(journal["command"], command);
    assert!(handler.undo(&ctx, &draft.steps[0], &journal).is_err());
    assert!(!handler.needs_admin(&draft.steps[0]));
    let shown = handler.agent_result(&draft.steps[0], &journal).unwrap();
    assert!(shown.get("command").is_none());
    assert_eq!(shown["stdout"], "hi\n");

    // Tampered steps and a policy that changed are refused at run time.
    let tampered = |change: &dyn Fn(&mut Params)| {
        let mut step = draft.steps[0].clone();
        let mut p = params(&draft);
        change(&mut p);
        step.params = serde_json::to_value(p).unwrap();
        handler.run(&ctx, &step)
    };
    assert!(matches!(
        tampered(&|p| p.cwd = other.path.clone()),
        Err(ToolError::Policy(_))
    ));
    assert!(tampered(&|p| p.timeout_seconds = 1801).is_err());
    assert!(tampered(&|p| p.command = "a\0b".into()).is_err());
    let no_roots = ToolCtx::new(
        Source::External { client: "t".into() },
        Arc::new(PathPolicy::default()),
        0,
    );
    assert!(matches!(
        handler.run(&no_roots, &draft.steps[0]),
        Err(ToolError::Policy(_))
    ));
    assert_eq!(runner.calls().len(), 1, "nothing else ran");
}

#[test]
fn never_elevated() {
    let root = TempRoot::new("elevated");
    let ctx = root.ctx(Access::Read);
    let draft = plan(&ctx, json!({ "command": "whoami", "cwd": root.path })).unwrap();
    let runner = FakeShell::new(ShellOutput::default());
    let handler = RunCommandHandler {
        runner: runner.clone(),
        elevated: || true,
    };
    let error = handler.run(&ctx, &draft.steps[0]).unwrap_err();
    assert!(error.to_string().contains("administrator"), "{error}");
    assert!(runner.calls().is_empty());
}

#[test]
fn the_agent_gets_8_kb_and_the_journal_keeps_64_kb() {
    use crate::approval::WaitMode;
    use crate::engine::{ApproveOutcome, CallOutcome, Engine, EngineParts, USER_ACTOR};
    use crate::store::AgentStore;

    let root = TempRoot::new("engine");
    let runner = FakeShell::new(ShellOutput {
        exit_code: Some(0),
        stdout: "o".repeat(64 * 1024),
        stderr: "e".repeat(100),
        stdout_truncated: true,
        ..ShellOutput::default()
    });
    let mut registry = ToolRegistry::new();
    register_with(&mut registry, runner, || false).unwrap();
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
            "run_command",
            json!({ "command": "big-output", "cwd": root.path }),
            WaitMode::Queue,
            &mut |_| {},
        )
        .unwrap()
    else {
        panic!("expected a plan");
    };
    let record = store.get_plan(&planned.plan_id).unwrap().unwrap();
    assert_eq!(params_of(&record.plan.steps[0]).command, "big-output");
    let ApproveOutcome::Executed(report) = engine
        .approve(&planned.plan_id, &record.plan.hash, USER_ACTOR)
        .unwrap()
    else {
        panic!("nobody waits, so it runs here");
    };
    let shown = &report.result.as_ref().unwrap()["outputs"][0]["output"];
    assert_eq!(shown["stdout"].as_str().unwrap().len(), 8 * 1024);
    assert_eq!(shown["stdoutTruncated"], true);
    assert_eq!(shown["exitCode"], 0);
    let journal = store.list_journal(&planned.plan_id).unwrap();
    assert_eq!(journal[0].data["stdout"].as_str().unwrap().len(), 64 * 1024);
}

fn params_of(step: &Step) -> Params {
    serde_json::from_value(step.params.clone()).unwrap()
}

// ------------------------------------------------------------- real runs

#[cfg(windows)]
#[test]
fn echo_cwd_unicode_and_multiline() {
    let root = TempRoot::new("echo");
    let journal = run_live(
        &root,
        "Write-Output 'hello'\nif ($true) {\n\n  (Get-Location).Path\n}\n'ñ 日本 it''s'",
        60,
    )
    .unwrap();
    let stdout = journal["stdout"].as_str().unwrap();
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(
        lines,
        ["hello", root.path.to_str().unwrap(), "ñ 日本 it's"],
        "{journal}"
    );
    assert_eq!(journal["exitCode"], 0, "{journal}");
    assert_eq!(journal["success"], true);
    assert_eq!(journal["timedOut"], false);
}

#[cfg(windows)]
#[test]
fn exit_codes_come_back() {
    let root = TempRoot::new("exit");
    for (command, code) in [
        ("exit 7", 7),
        ("cmd /c exit 5", 5),
        ("throw 'boom'", 1),
        // A non-terminating error shows in stderr but does not change the
        // exit code (see script.rs).
        ("Write-Error 'bad'", 0),
        ("'fine'", 0),
    ] {
        let journal = run_live(&root, command, 60).unwrap();
        assert_eq!(journal["exitCode"], code, "{command}: {journal}");
        assert_eq!(journal["success"], code == 0, "{command}");
    }
    let journal = run_live(&root, "[Console]::Error.WriteLine('to stderr'); exit 2", 60).unwrap();
    assert_eq!(journal["stderr"].as_str().unwrap().trim(), "to stderr");
}

#[cfg(windows)]
#[test]
fn a_timeout_ends_the_whole_process_tree() {
    let root = TempRoot::new("timeout");
    let started = std::time::Instant::now();
    let journal = run_live(&root, SLEEP_WITH_CHILD, 3).unwrap();
    assert!(started.elapsed() < Duration::from_secs(20), "{journal}");
    assert_eq!(journal["timedOut"], true, "{journal}");
    assert_eq!(journal["success"], false);
    assert_eq!(journal["exitCode"], Value::Null);
    let pid = child_pid(&root);
    assert!(!alive(pid), "the child {pid} outlived the timeout");
}

#[cfg(windows)]
#[test]
fn cancel_stops_a_running_command_and_its_children() {
    let root = TempRoot::new("cancel");
    let ctx = root.ctx(Access::Read);
    let draft = plan(
        &ctx,
        json!({ "command": SLEEP_WITH_CHILD, "cwd": root.path, "timeoutSeconds": 120 }),
    )
    .unwrap();
    let flag = ctx.cancel.clone();
    let path = root.path.clone();
    let canceller = std::thread::spawn(move || {
        for _ in 0..200 {
            if path.join("child.pid").exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        flag.store(true, Ordering::SeqCst);
    });
    let started = std::time::Instant::now();
    let result = live(|| false).run(&ctx, &draft.steps[0]);
    canceller.join().unwrap();
    assert_eq!(result, Err(ToolError::Cancelled));
    assert!(started.elapsed() < Duration::from_secs(20));
    let pid = child_pid(&root);
    assert!(!alive(pid), "the child {pid} outlived the cancel");
}

#[cfg(windows)]
#[test]
fn output_is_capped_at_64_kb_per_stream() {
    let root = TempRoot::new("caps");
    let journal = run_live(
        &root,
        "[Console]::Out.Write('a' * 50000 + 'b' * 50000); [Console]::Error.Write('e' * 70000)",
        60,
    )
    .unwrap();
    let stdout = journal["stdout"].as_str().unwrap();
    assert_eq!(stdout.len(), 64 * 1024, "{}", &stdout[..40]);
    assert!(stdout.ends_with('b'));
    assert_eq!(journal["stdoutTruncated"], true);
    assert_eq!(journal["stderr"].as_str().unwrap().len(), 64 * 1024);
    assert_eq!(journal["stderrTruncated"], true);
    let handler = live(|| false);
    let step = Step {
        index: 0,
        kind: STEP_KIND.into(),
        params: Value::Null,
        describe: String::new(),
        risk: Risk::High,
        undoable: false,
    };
    let shown = handler.agent_result(&step, &journal).unwrap();
    assert_eq!(shown["stdout"].as_str().unwrap().len(), 8 * 1024);
}

#[cfg(windows)]
#[test]
fn the_command_is_not_on_the_process_command_line() {
    let root = TempRoot::new("cmdline");
    let marker = format!("marker-{}", uuid::Uuid::new_v4().simple());
    // The command reads its own process's command line.
    let journal = run_live(
        &root,
        &format!(
            "$own = (Get-CimInstance Win32_Process -Filter \"ProcessId=$PID\").CommandLine; \
             if ($own -like '*{marker}*') {{ 'leaked' }} else {{ 'clean' }}; \
             $own -like '*-Command -*'"
        ),
        120,
    )
    .unwrap();
    let stdout = journal["stdout"].as_str().unwrap();
    assert!(stdout.contains("clean"), "{journal}");
    assert!(!stdout.contains("leaked"), "{journal}");
    assert!(stdout.contains("True"), "{journal}");
}
