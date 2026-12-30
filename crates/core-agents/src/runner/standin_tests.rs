// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Tests of [`ProcessRunner`] with the stand-in CLI (T2.6,
//! `tests/standins/standin.rs`), never a real runner. They live in the
//! library (not `tests/`) for `PathPolicy::for_tests`: temp folders are
//! under `AppData`, which a real policy refuses as a root.
//!
//! The stand-in is built by Cargo whenever integration tests are selected
//! (`cargo test --workspace`, `cargo test -p core-agents`); a filtered
//! `--lib` run needs `cargo build -p core-agents --bin core-agents-standin`
//! first.
#![cfg(windows)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;

use super::process::{ELEVATED_UNAVAILABLE, ProcessRunner, ProcessSpec, STDERR_TAIL, Timeouts};
use super::{ExitOutcome, RunEvent, RunHandle, RunnerError, drain_into_store};
use crate::ids::RunId;
use crate::policy::{Access, PathPolicy, Root};
use crate::store::{AgentStore, NewRun, RunState};
use crate::tool::RunnerKind;

// ------------------------------------------------------------------ helpers

pub(super) struct TempRoot {
    pub(super) path: PathBuf,
}

impl TempRoot {
    pub(super) fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "core-agents-runner-{name}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&path).unwrap();
        let path = std::fs::canonicalize(&path).unwrap();
        let path = PathBuf::from(path.to_string_lossy().trim_start_matches(r"\\?\"));
        Self { path }
    }

    pub(super) fn join(&self, rest: &str) -> PathBuf {
        self.path.join(rest)
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

pub(super) fn policy(root: &TempRoot) -> PathPolicy {
    PathPolicy::for_tests(vec![Root {
        path: root.path.clone(),
        access: Access::Read,
    }])
    .unwrap()
}

/// `target/<profile>/core-agents-standin.exe`: in a folder above this test
/// program (`deps/` or the build folder), else in the workspace's
/// `target/debug`.
pub(super) fn standin() -> PathBuf {
    const NAME: &str = "core-agents-standin.exe";
    let exe = std::env::current_exe().unwrap();
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\target\debug");
    exe.ancestors()
        .skip(1)
        .map(|dir| dir.join(NAME))
        .chain([workspace.join(NAME)])
        .find(|path| path.is_file())
        .unwrap_or_else(|| {
            panic!(
                "{NAME} is missing: run `cargo build -p core-agents --bin core-agents-standin` \
                 (cargo test --workspace builds it)"
            )
        })
}

pub(super) fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(r"tests\standins\fixtures")
        .join(name)
}

/// The parser of the stand-in's fixture format.
fn fixture_parser(line: &str) -> Vec<RunEvent> {
    let Ok(value) = serde_json::from_str::<Value>(line) else {
        return vec![RunEvent::Error {
            message: format!("unreadable line: {line}"),
        }];
    };
    let text = |key: &str| value[key].as_str().unwrap_or_default().to_owned();
    match value["type"].as_str().unwrap_or_default() {
        "start" => vec![RunEvent::Started {
            session_ref: Some(text("session")),
        }],
        "thinking" => vec![RunEvent::Thinking],
        "tool" => vec![RunEvent::ToolCall {
            name: text("name"),
            args_summary: text("args"),
        }],
        "result" => vec![RunEvent::ToolResult {
            name: text("name"),
            ok: value["ok"].as_bool().unwrap_or(false),
            summary: text("summary"),
        }],
        "text" => vec![RunEvent::AssistantText { text: text("text") }],
        "finish" => vec![RunEvent::Finished {
            reason: text("reason"),
        }],
        _ => Vec::new(),
    }
}

/// A runner that is not elevated, inheriting `base` as its environment.
fn runner() -> ProcessRunner {
    ProcessRunner::new().with_elevation(|| false, || Err("not asked".into()))
}

fn spec(cwd: &Path, fixture_path: &Path, extra: &[(&str, &str)]) -> ProcessSpec {
    let mut env = vec![(
        OsString::from("STANDIN_FIXTURE"),
        fixture_path.as_os_str().to_owned(),
    )];
    env.extend(
        extra
            .iter()
            .map(|(n, v)| (OsString::from(n), OsString::from(v))),
    );
    ProcessSpec {
        program: standin(),
        args: Vec::new(),
        cwd: cwd.to_path_buf(),
        env,
        stdin: "the prompt".into(),
        parser: Box::new(fixture_parser),
        timeouts: Timeouts {
            overall: Duration::from_secs(60),
            idle: Duration::from_secs(30),
            after_finish: None,
        },
        secrets: Vec::new(),
    }
}

pub(super) fn all_events(handle: &mut dyn RunHandle) -> Vec<RunEvent> {
    std::iter::from_fn(|| handle.events()).collect()
}

/// Whether process `pid` ends within `timeout`.
pub(super) fn gone_within(pid: u32, timeout: Duration) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };
    unsafe {
        let process = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if process.is_null() {
            return true;
        }
        let ms = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX);
        let ended = WaitForSingleObject(process, ms) == WAIT_OBJECT_0;
        CloseHandle(process);
        ended
    }
}

/// Waits for the stand-in's child to write its process id.
fn read_pid(path: &Path) -> u32 {
    let started = Instant::now();
    loop {
        if let Some(pid) = std::fs::read_to_string(path)
            .ok()
            .and_then(|text| text.trim().parse().ok())
        {
            return pid;
        }
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "the stand-in's child never started"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

// -------------------------------------------------------------------- tests

#[test]
fn events_are_parsed_and_the_run_completes() {
    let root = TempRoot::new("basic");
    let mut handle = runner()
        .start(
            &policy(&root),
            spec(&root.path, &fixture("basic.jsonl"), &[]),
        )
        .unwrap();
    let events = all_events(&mut handle);
    assert_eq!(
        events,
        vec![
            RunEvent::Started {
                session_ref: Some("ses_standin_1".into())
            },
            RunEvent::Thinking,
            RunEvent::ToolCall {
                name: "files_list".into(),
                args_summary: "Downloads".into()
            },
            RunEvent::ToolResult {
                name: "files_list".into(),
                ok: true,
                summary: "3 entries".into()
            },
            RunEvent::AssistantText {
                text: "Downloads has 3 files.".into()
            },
            RunEvent::Finished {
                reason: "stop".into()
            },
        ]
    );
    let exit = Box::new(handle).wait(Duration::from_secs(20));
    assert_eq!(exit.outcome, ExitOutcome::Completed);
    assert_eq!(exit.code, Some(0));
}

/// Reads the stand-in's dump into (kind, value) pairs.
pub(super) fn read_dump(path: &Path) -> Vec<(String, String)> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}

#[test]
fn arguments_stdin_folder_and_environment_reach_the_runner() {
    let root = TempRoot::new("dump");
    let work = root.join("work folder");
    std::fs::create_dir_all(&work).unwrap();
    let dump = root.join("dump.txt");
    let token = "tok-0123456789abcdef";
    let base = vec![
        (
            OsString::from("SystemRoot"),
            std::env::var_os("SystemRoot").unwrap(),
        ),
        (OsString::from("PATH"), std::env::var_os("PATH").unwrap()),
        (OsString::from("UTILITY_MCP_TOKEN"), OsString::from(token)),
        (OsString::from("WAIOU_SECRET"), OsString::from("s3cret")),
        (OsString::from("KEEP_ME"), OsString::from("kept")),
    ];
    let mut spec = spec(
        &work,
        &fixture("basic.jsonl"),
        &[
            ("STANDIN_DUMP", &dump.to_string_lossy()),
            ("MCP_TOOL_TIMEOUT", "720000"),
        ],
    );
    let config = format!(
        r#"{{"mcpServers":{{"utility":{{"type":"http","url":"http://127.0.0.1:47615/mcp","headers":{{"Authorization":"Bearer {token}"}}}}}}}}"#
    );
    spec.args = vec![
        "-p".into(),
        "--mcp-config".into(),
        config.clone().into(),
        "two words".into(),
        r"C:\ends with\".into(),
        String::new().into(),
    ];
    spec.stdin = "Sort my Downloads\nline two: é ü 日本".into();
    spec.secrets = vec![token.into()];
    let mut handle = runner()
        .with_base_env(base)
        .start(&policy(&root), spec)
        .unwrap();
    let _ = all_events(&mut handle);
    assert_eq!(
        Box::new(handle).wait(Duration::from_secs(20)).outcome,
        ExitOutcome::Completed
    );

    let dump = read_dump(&dump);
    let values = |kind: &str| -> Vec<String> {
        dump.iter()
            .filter(|(k, _)| k == kind)
            .map(|(_, v)| v.clone())
            .collect()
    };
    assert_eq!(
        values("arg"),
        vec![
            "-p".to_owned(),
            "--mcp-config".into(),
            config,
            "two words".into(),
            r"C:\\ends with\\".into(), // the dump escapes backslashes
            String::new(),
        ]
    );
    assert_eq!(
        values("stdin"),
        vec!["Sort my Downloads\\nline two: é ü 日本"]
    );
    assert_eq!(
        values("cwd"),
        vec![work.to_string_lossy().replace('\\', "\\\\")]
    );
    let env = values("env");
    assert!(env.iter().any(|e| e == "KEEP_ME=kept"), "{env:?}");
    assert!(
        env.iter().any(|e| e == "MCP_TOOL_TIMEOUT=720000"),
        "{env:?}"
    );
    // The app's secrets are not inherited, and the run's token is only
    // where the runner put it (the argument), never in the environment.
    assert!(!env.iter().any(|e| e.contains(token)), "{env:?}");
    assert!(!env.iter().any(|e| e.contains("s3cret")), "{env:?}");
    assert!(!env.iter().any(|e| e.starts_with("UTILITY_MCP_TOKEN=")));
}

#[test]
fn cancel_kills_the_whole_tree() {
    let root = TempRoot::new("cancel");
    let pid_file = root.join("child.pid");
    let mut handle = runner()
        .start(
            &policy(&root),
            spec(
                &root.path,
                &fixture("spawn-hang.jsonl"),
                &[("STANDIN_PID_FILE", &pid_file.to_string_lossy())],
            ),
        )
        .unwrap();
    assert!(matches!(handle.events(), Some(RunEvent::Started { .. })));
    assert_eq!(
        handle.events(),
        Some(RunEvent::AssistantText {
            text: "child started".into()
        })
    );
    let child = read_pid(&pid_file);
    let canceller = handle.canceller();
    let started = Instant::now();
    canceller.cancel();
    let rest = all_events(&mut handle);
    assert_eq!(
        rest,
        vec![RunEvent::Error {
            message: "The run was stopped.".into()
        }]
    );
    let exit = Box::new(handle).wait(Duration::from_secs(20));
    assert_eq!(exit.outcome, ExitOutcome::Cancelled);
    assert_eq!(exit.code, None);
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(
        gone_within(child, Duration::from_secs(10)),
        "the grandchild survived the cancel"
    );
}

#[test]
fn a_quiet_run_stops_at_the_idle_limit() {
    let root = TempRoot::new("idle");
    let mut spec = spec(&root.path, &fixture("idle.jsonl"), &[]);
    spec.timeouts = Timeouts {
        overall: Duration::from_secs(60),
        idle: Duration::from_millis(600),
        after_finish: None,
    };
    let started = Instant::now();
    let mut handle = runner().start(&policy(&root), spec).unwrap();
    let events = all_events(&mut handle);
    assert!(matches!(events[0], RunEvent::Started { .. }));
    assert!(matches!(
        events.last(),
        Some(RunEvent::Error { message }) if message.contains("printed nothing")
    ));
    let exit = Box::new(handle).wait(Duration::from_secs(20));
    assert_eq!(exit.outcome, ExitOutcome::TimedOut { idle: true });
    assert!(started.elapsed() < Duration::from_secs(15));
}

#[test]
fn a_chatty_run_stops_at_the_overall_limit() {
    let root = TempRoot::new("overall");
    let mut spec = spec(&root.path, &fixture("ticking.jsonl"), &[]);
    spec.timeouts = Timeouts {
        overall: Duration::from_millis(1200),
        idle: Duration::from_millis(800),
        after_finish: None,
    };
    let started = Instant::now();
    let mut handle = runner().start(&policy(&root), spec).unwrap();
    let events = all_events(&mut handle);
    assert!(matches!(
        events.last(),
        Some(RunEvent::Error { message }) if message.contains("took longer than")
    ));
    let exit = Box::new(handle).wait(Duration::from_secs(20));
    // Ticks kept it from going idle; the overall limit stopped it.
    assert_eq!(exit.outcome, ExitOutcome::TimedOut { idle: false });
    assert!(started.elapsed() < Duration::from_secs(15));
}

#[test]
fn the_stderr_tail_and_the_exit_code_are_kept() {
    let root = TempRoot::new("stderr");
    let mut handle = runner()
        .start(
            &policy(&root),
            spec(&root.path, &fixture("stderr-fail.jsonl"), &[]),
        )
        .unwrap();
    let events = all_events(&mut handle);
    assert_eq!(
        events.last(),
        Some(&RunEvent::Error {
            message: "The runner stopped with exit code 3: fatal: unknown flag --bogus".into()
        })
    );
    let exit = Box::new(handle).wait(Duration::from_secs(20));
    assert_eq!(exit.code, Some(3));
    assert!(matches!(exit.outcome, ExitOutcome::Failed { .. }));
    assert!(exit.stderr_tail.len() <= STDERR_TAIL);
    assert!(exit.stderr_tail.len() > STDERR_TAIL - 100);
    assert!(
        exit.stderr_tail
            .trim_end()
            .ends_with("fatal: unknown flag --bogus")
    );
}

#[test]
fn secrets_are_removed_from_stderr() {
    let root = TempRoot::new("redact");
    let fixture_path = root.join("leak.jsonl");
    std::fs::write(
        &fixture_path,
        "#!stderr auth failed for Bearer tok-SECRET-1\n#!exit 2\n",
    )
    .unwrap();
    let mut spec = spec(&root.path, &fixture_path, &[]);
    spec.secrets = vec!["tok-SECRET-1".into()];
    let mut handle = runner().start(&policy(&root), spec).unwrap();
    let events = all_events(&mut handle);
    let exit = Box::new(handle).wait(Duration::from_secs(20));
    assert!(!exit.stderr_tail.contains("tok-SECRET-1"));
    assert!(exit.stderr_tail.contains("Bearer [redacted]"));
    assert!(!format!("{events:?}").contains("tok-SECRET-1"));
}

#[test]
fn exit_zero_without_finishing_is_a_failure() {
    let root = TempRoot::new("nofinish");
    let mut handle = runner()
        .start(
            &policy(&root),
            spec(&root.path, &fixture("no-finish.jsonl"), &[]),
        )
        .unwrap();
    let events = all_events(&mut handle);
    assert_eq!(
        events.last(),
        Some(&RunEvent::Error {
            message: "The runner ended without finishing its answer.".into()
        })
    );
    let exit = Box::new(handle).wait(Duration::from_secs(20));
    assert_eq!(exit.code, Some(0));
    assert!(matches!(exit.outcome, ExitOutcome::Failed { .. }));
}

#[test]
fn a_working_folder_outside_the_roots_is_refused() {
    let root = TempRoot::new("roots");
    let other = TempRoot::new("elsewhere");
    let refused = |cwd: &Path| {
        runner()
            .start(&policy(&root), spec(cwd, &fixture("basic.jsonl"), &[]))
            .map(drop)
            .unwrap_err()
    };
    let err = refused(&other.path);
    assert!(
        matches!(&err, RunnerError::Refused(m) if m.starts_with("The working folder is refused")),
        "{err}"
    );
    std::fs::create_dir_all(root.join(r"proj\.ssh")).unwrap();
    assert!(matches!(
        refused(&root.join(r"proj\.ssh")),
        RunnerError::Refused(_)
    ));
    assert!(matches!(
        refused(&root.join(r"proj\..\..")),
        RunnerError::Refused(_)
    ));
    let err = refused(&root.join("missing"));
    assert!(
        matches!(&err, RunnerError::Refused(m) if m.contains("doesn't exist")),
        "{err}"
    );
}

#[test]
fn elevated_without_an_explorer_parent_is_unavailable() {
    let root = TempRoot::new("elevated");
    let runner = ProcessRunner::new()
        .with_elevation(|| true, || Err("Windows Explorer isn't running".into()));
    let err = runner
        .start(
            &policy(&root),
            spec(&root.path, &fixture("basic.jsonl"), &[]),
        )
        .map(drop)
        .unwrap_err();
    assert_eq!(
        err,
        RunnerError::Unavailable(format!(
            "{ELEVATED_UNAVAILABLE}: Windows Explorer isn't running."
        ))
    );
}

#[test]
fn shedding_rights_starts_the_runner_under_explorer_with_pipes_and_job() {
    // The path an elevated app takes, run here with ordinary rights (which
    // Explorer also accepts). Skipped without a usable Explorer (CI).
    if let Err(why) = core_system::user_process::check_explorer_parent() {
        eprintln!("skipped: {why}");
        return;
    }
    let root = TempRoot::new("explorer");
    let runner = ProcessRunner::new()
        .with_elevation(|| true, core_system::user_process::check_explorer_parent);
    let mut handle = runner
        .start(
            &policy(&root),
            spec(&root.path, &fixture("basic.jsonl"), &[]),
        )
        .unwrap();
    assert_eq!(all_events(&mut handle).len(), 6);
    assert_eq!(
        Box::new(handle).wait(Duration::from_secs(20)).outcome,
        ExitOutcome::Completed
    );

    // The tree is still in the job: cancel ends the grandchild too.
    let pid_file = root.join("child.pid");
    let mut handle = runner
        .start(
            &policy(&root),
            spec(
                &root.path,
                &fixture("spawn-hang.jsonl"),
                &[("STANDIN_PID_FILE", &pid_file.to_string_lossy())],
            ),
        )
        .unwrap();
    let child = read_pid(&pid_file);
    handle.cancel();
    let _ = all_events(&mut handle);
    assert_eq!(
        Box::new(handle).wait(Duration::from_secs(20)).outcome,
        ExitOutcome::Cancelled
    );
    assert!(gone_within(child, Duration::from_secs(10)));
}

/// The real thing, run on purpose from an elevated prompt by
/// `scripts/test-runner-deelevated.ps1`: the runner and what it starts
/// have ordinary rights, and cancel still ends the tree.
#[test]
#[ignore = "needs an elevated prompt on a desktop; run by scripts/test-runner-deelevated.ps1"]
fn deelevated_runner_from_an_elevated_app() {
    use core_system::user_process::{sheds_rights, unexpectedly_elevated};
    assert!(
        sheds_rights(),
        "run this test from an elevated prompt (UAC on)"
    );
    let root = TempRoot::new("deelevated");
    let runner = ProcessRunner::new(); // the real elevation checks
    assert!(
        runner.availability().is_ready(),
        "{:?}",
        runner.availability()
    );
    let pid_file = root.join("child.pid");
    let mut handle = runner
        .start(
            &policy(&root),
            spec(
                &root.path,
                &fixture("spawn-hang.jsonl"),
                &[("STANDIN_PID_FILE", &pid_file.to_string_lossy())],
            ),
        )
        .unwrap();
    assert!(matches!(handle.events(), Some(RunEvent::Started { .. })));
    let runner_pid = handle.pid().unwrap();
    let child = read_pid(&pid_file);
    assert!(!unexpectedly_elevated(runner_pid), "the runner is elevated");
    assert!(
        !unexpectedly_elevated(child),
        "the runner's child is elevated"
    );
    handle.cancel();
    let _ = all_events(&mut handle);
    assert_eq!(
        Box::new(handle).wait(Duration::from_secs(20)).outcome,
        ExitOutcome::Cancelled
    );
    assert!(gone_within(child, Duration::from_secs(10)));
    println!("de-elevated runner: ordinary rights, pipes work, tree killed on cancel");
}

#[test]
fn a_stand_in_run_is_drained_into_the_store() {
    let root = TempRoot::new("store");
    let store = AgentStore::open_in_memory().unwrap();
    let run = NewRun {
        id: RunId::new(),
        runner: RunnerKind::OpenCode,
        started_by: "user".into(),
        title: "Count Downloads".into(),
        prompt: "the prompt".into(),
        folders: vec![root.path.clone()],
        model: None,
        started_ms: 1,
    };
    let handle = runner()
        .start(
            &policy(&root),
            spec(&root.path, &fixture("basic.jsonl"), &[]),
        )
        .unwrap();
    let mut seen = Vec::new();
    let (state, exit) = drain_into_store(
        &store,
        &run,
        Box::new(handle),
        Duration::from_secs(20),
        || 2,
        |event| seen.push(event.clone()),
    )
    .unwrap();
    assert_eq!(state, RunState::Finished);
    assert_eq!(exit.outcome, ExitOutcome::Completed);
    assert_eq!(seen.len(), 6);
    let stored = store.get_run(&run.id).unwrap().unwrap();
    assert_eq!(stored.session_ref.as_deref(), Some("ses_standin_1"));
    let texts: Vec<String> = store
        .list_messages(&run.id)
        .unwrap()
        .into_iter()
        .map(|m| m.text)
        .collect();
    assert_eq!(texts, vec!["the prompt", "Downloads has 3 files."]);
}

#[test]
fn an_arc_policy_from_a_request_works_too() {
    // RunRequest carries an Arc<PathPolicy>; ProcessRunner takes a borrow.
    let root = TempRoot::new("arc");
    let shared = Arc::new(policy(&root));
    assert!(ProcessRunner::check_cwd(&shared, &root.path).is_ok());
}
