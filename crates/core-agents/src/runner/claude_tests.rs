// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Tests of the Claude Code runner: the exact argument list (ADR-006), the
//! stream-json parser on fixtures **written by hand from Claude Code's
//! documentation, not recorded from a live run**, the fail-closed checks of
//! `init`, availability with a fake probe, and end-to-end runs with the
//! stand-in (also against a real MCP server).
//!
//! **No live Claude Code run, ever** (`claude -p`): the only test that
//! starts the real `claude` is `#[ignore]`d and runs `--version` and
//! `--help` alone.
#![cfg(windows)]

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use super::claude::{
    BUILT_INS, ClaudeParser, ClaudeRunner, FINISH_GRACE, check_help, check_model, mcp_config,
};
use super::opencode_tests::{FakeProbe, LiveServer, not_elevated};
use super::process::{LineParser, ProcessRunner};
use super::standin_tests::{TempRoot, all_events, fixture, policy, standin};
use super::{Availability, ExitOutcome, Launch, RunEvent, RunGuard, RunRequest, Runner};
use crate::ids::RunId;
use crate::policy::PathPolicy;
use crate::tool::RunnerKind;

const TOKEN: &str = "run-token-claude-0123456789abcdef0123456789";

fn request(root: &TempRoot, policy: PathPolicy, model: Option<&str>) -> RunRequest {
    RunRequest {
        run_id: RunId::new(),
        prompt: "List my folders".into(),
        cwd: root.path.clone(),
        policy: Arc::new(policy),
        model: model.map(str::to_owned),
        mcp_url: "http://127.0.0.1:47615/mcp".into(),
        mcp_token: TOKEN.into(),
        approval_wait: Duration::from_secs(600),
        extra_env: Vec::new(),
    }
}

fn standin_runner(fixture_name: &str) -> (ClaudeRunner, Vec<(String, String)>) {
    let runner = ClaudeRunner::new()
        .with_launch(Launch::direct(standin()))
        .with_process(not_elevated());
    let env = vec![(
        "STANDIN_FIXTURE".to_owned(),
        fixture(fixture_name).to_string_lossy().into_owned(),
    )];
    (runner, env)
}

fn parse_file(name: &str) -> (Vec<RunEvent>, Option<String>) {
    let text = std::fs::read_to_string(fixture(name)).unwrap();
    let mut parser = ClaudeParser::new();
    let mut events = Vec::new();
    for line in text.lines().filter(|l| !l.starts_with("#!")) {
        events.extend(parser.parse_line(line));
        if parser.abort_reason().is_some() {
            break;
        }
    }
    (events, parser.abort_reason())
}

// --------------------------------------------------------- argv and config

#[test]
fn arguments_are_the_verified_form_and_the_token_is_only_in_the_mcp_config() {
    let root = TempRoot::new("cc-argv");
    let runner = ClaudeRunner::new().with_launch(Launch::direct(r"C:\x\claude.exe".into()));
    let spec = runner.spec(&request(&root, policy(&root), None)).unwrap();
    let args: Vec<String> = spec
        .args
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let config = mcp_config(
        "http://127.0.0.1:47615/mcp",
        TOKEN,
        Duration::from_secs(660),
    );
    assert_eq!(
        args,
        [
            "-p",
            "--output-format",
            "stream-json",
            "--verbose",
            "--strict-mcp-config",
            "--mcp-config",
            config.as_str(),
            "--tools",
            "",
            "--allowedTools",
            "mcp__utility__*",
            "--disallowedTools",
            &BUILT_INS.join(","),
            "--permission-mode",
            "dontAsk",
        ]
    );
    // The token is in the --mcp-config argument and nowhere else.
    let with_token: Vec<usize> = args
        .iter()
        .enumerate()
        .filter(|(_, a)| a.contains(TOKEN))
        .map(|(i, _)| i)
        .collect();
    assert_eq!(with_token, vec![6]);
    assert!(
        !spec
            .env
            .iter()
            .any(|(_, v)| v.to_string_lossy().contains(TOKEN))
    );
    assert_eq!(spec.stdin, "List my folders");
    assert_eq!(spec.secrets, vec![TOKEN.to_owned()]);
    assert_eq!(spec.timeouts.after_finish, Some(FINISH_GRACE));
    assert_eq!(spec.timeouts.idle, Duration::from_secs(720));

    let env: HashMap<String, String> = spec
        .env
        .iter()
        .map(|(n, v)| {
            (
                n.to_string_lossy().into_owned(),
                v.to_string_lossy().into_owned(),
            )
        })
        .collect();
    // Approval wait (10 min) + 1 min, in milliseconds.
    assert_eq!(env["MCP_TOOL_TIMEOUT"], "660000");
    assert_eq!(env.len(), 1);
}

#[test]
fn the_inline_config_holds_only_the_utility_server() {
    let config: Value = serde_json::from_str(&mcp_config(
        "http://127.0.0.1:1/mcp",
        TOKEN,
        Duration::from_secs(660),
    ))
    .unwrap();
    assert_eq!(
        config,
        json!({
            "mcpServers": {
                "utility": {
                    "type": "http",
                    "url": "http://127.0.0.1:1/mcp",
                    "headers": { "Authorization": format!("Bearer {TOKEN}") },
                    "alwaysLoad": true,
                    "timeout": 660_000,
                }
            }
        })
    );
}

#[test]
fn a_picked_model_is_passed_and_checked() {
    let root = TempRoot::new("cc-model");
    let runner = ClaudeRunner::new().with_launch(Launch::direct(r"C:\x\claude.exe".into()));
    let spec = runner
        .spec(&request(&root, policy(&root), Some("sonnet")))
        .unwrap();
    let tail: Vec<String> = spec.args[spec.args.len() - 2..]
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert_eq!(tail, ["--model", "sonnet"]);
    assert_eq!(check_model(None), Ok(None));
    assert_eq!(check_model(Some(" ")), Ok(None));
    assert!(check_model(Some("--tools")).is_err());
    assert!(check_model(Some("a b")).is_err());
}

#[test]
fn a_node_launcher_goes_before_the_arguments() {
    let root = TempRoot::new("cc-node");
    let runner = ClaudeRunner::new().with_launch(Launch {
        program: r"C:\nodejs\node.exe".into(),
        prefix_args: vec![r"C:\npm\node_modules\@anthropic-ai\claude-code\cli.js".into()],
    });
    let spec = runner.spec(&request(&root, policy(&root), None)).unwrap();
    assert_eq!(spec.program, Path::new(r"C:\nodejs\node.exe"));
    assert_eq!(
        spec.args[0].to_string_lossy(),
        r"C:\npm\node_modules\@anthropic-ai\claude-code\cli.js"
    );
    assert_eq!(spec.args[1], "-p");
}

// ------------------------------------------------------------------ parser

#[test]
fn the_documented_stream_becomes_run_events() {
    let (events, abort) = parse_file("claude-docs-basic.jsonl");
    assert_eq!(abort, None);
    assert_eq!(
        events,
        vec![
            RunEvent::Started {
                session_ref: Some("5f0c6a52-2c7e-4b7e-9d2a-1d4f3c9e8b10".into())
            },
            RunEvent::Thinking,
            RunEvent::ToolCall {
                name: "roots_list".into(),
                args_summary: String::new()
            },
            RunEvent::ToolResult {
                name: "roots_list".into(),
                ok: true,
                summary: "1 allowed folder.".into()
            },
            RunEvent::ToolCall {
                name: "files_list".into(),
                args_summary: r#"{"path":"C:\\Users\\x\\Downloads"}"#.into()
            },
            RunEvent::ToolResult {
                name: "files_list".into(),
                ok: false,
                summary: "The path is outside the allowed folders.".into()
            },
            RunEvent::AssistantText {
                text: "You have one allowed folder.".into()
            },
            RunEvent::Finished {
                reason: "success".into()
            },
        ]
    );
}

#[test]
fn an_error_result_is_an_error() {
    let (events, _) = parse_file("claude-docs-error.jsonl");
    assert_eq!(
        events.last(),
        Some(&RunEvent::Error {
            message: "Claude Code: error during execution".into()
        })
    );
    let mut parser = ClaudeParser::new();
    assert_eq!(
        parser.parse_line(r#"{"type":"result","subtype":"error_max_turns","is_error":true,"result":"Too many turns."}"#),
        vec![RunEvent::Error {
            message: "Claude Code: Too many turns.".into()
        }]
    );
    assert_eq!(parser.parse_line("not json"), vec![]);
    assert_eq!(
        parser.parse_line(r#"{"type":"stream_event","event":{}}"#),
        vec![]
    );
}

#[test]
fn init_with_foreign_tools_or_no_server_fails_closed() {
    let (events, abort) = parse_file("claude-docs-unlocked.jsonl");
    let reason = abort.expect("must abort");
    assert!(reason.contains("Bash, Read"), "{reason}");
    assert!(matches!(&events[1], RunEvent::Error { message } if *message == reason));

    let (_, abort) = parse_file("claude-docs-not-connected.jsonl");
    assert!(abort.unwrap().contains("didn't connect"));
}

// ------------------------------------------------------------ availability

const HELP: &str = "Usage: claude [options] [command] [prompt]\n  -p, --print\n  \
--output-format <format>\n  --strict-mcp-config\n  --mcp-config <configs...>\n  \
--tools <tools...>\n  --allowedTools, --allowed-tools <tools...>\n  \
--disallowedTools, --disallowed-tools <tools...>\n  --permission-mode <mode>\n";

fn with_probe(probe: FakeProbe) -> (ClaudeRunner, Arc<FakeProbe>) {
    let probe = Arc::new(probe);
    let runner = ClaudeRunner::new()
        .with_launch(Launch::direct(r"C:\x\claude.exe".into()))
        .with_process(not_elevated())
        .with_probe(probe.clone());
    (runner, probe)
}

#[test]
fn available_after_version_and_help_only() {
    let (runner, probe) = with_probe(FakeProbe::new("2.1.330 (Claude Code)", HELP));
    assert_eq!(
        runner.check_available(),
        Availability::Ready {
            version: Some("2.1.330 (Claude Code)".into())
        }
    );
    // Only --version and --help: never a prompt, never -p.
    assert_eq!(
        *probe.calls.lock().unwrap(),
        vec![vec!["--version".to_owned()], vec!["--help".to_owned()]]
    );
}

#[test]
fn unavailable_with_a_reason() {
    for flag in ["--strict-mcp-config", "--tools <", "--permission-mode"] {
        let (runner, _) = with_probe(FakeProbe::new("2.1.330", &HELP.replace(flag, "")));
        let reason = runner.check_available().reason().unwrap().to_owned();
        assert!(reason.contains("can't lock it down"), "{flag}: {reason}");
    }
    let (runner, _) = with_probe(FakeProbe::new("Claude Code", HELP));
    assert!(
        runner
            .check_available()
            .reason()
            .unwrap()
            .contains("can't be read")
    );
    let (runner, probe) = with_probe(FakeProbe::new("2.1.330", HELP));
    let runner = runner
        .with_process(ProcessRunner::new().with_elevation(|| true, || Err("no Explorer".into())));
    assert!(
        runner
            .check_available()
            .reason()
            .unwrap()
            .starts_with("Agents can't start while the app runs as administrator")
    );
    assert!(probe.calls.lock().unwrap().is_empty());
}

#[test]
fn help_check() {
    assert!(check_help(HELP).is_ok());
    assert!(
        check_help("--tools")
            .unwrap_err()
            .contains("--strict-mcp-config")
    );
}

// ------------------------------------------------------- stand-in, end to end

#[test]
fn a_stand_in_run_completes() {
    let root = TempRoot::new("cc-standin");
    let (runner, env) = standin_runner("claude-docs-basic.jsonl");
    let mut req = request(&root, policy(&root), None);
    req.extra_env = env;
    let mut handle = runner.start(req).unwrap();
    let events = all_events(handle.as_mut());
    assert_eq!(events.len(), 8);
    let exit = handle.wait(Duration::from_secs(20));
    assert_eq!(exit.outcome, ExitOutcome::Completed);
    assert_eq!(exit.code, Some(0));
}

#[test]
fn an_unlocked_claude_is_stopped_at_once() {
    let root = TempRoot::new("cc-unlocked");
    let (runner, env) = standin_runner("claude-docs-unlocked.jsonl");
    let mut req = request(&root, policy(&root), None);
    req.extra_env = env;
    let started = std::time::Instant::now();
    let mut handle = runner.start(req).unwrap();
    let _ = all_events(handle.as_mut());
    let exit = handle.wait(Duration::from_secs(20));
    let ExitOutcome::Failed { message } = exit.outcome else {
        panic!("{exit:?}")
    };
    assert!(message.contains("can't allow (Bash, Read)"), "{message}");
    // The stand-in hangs after init: it was ended, not waited for.
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[test]
fn an_error_result_fails_the_run() {
    let root = TempRoot::new("cc-error");
    let (runner, env) = standin_runner("claude-docs-error.jsonl");
    let mut req = request(&root, policy(&root), None);
    req.extra_env = env;
    let mut handle = runner.start(req).unwrap();
    let _ = all_events(handle.as_mut());
    let exit = handle.wait(Duration::from_secs(20));
    assert_eq!(exit.code, Some(1));
    assert!(matches!(exit.outcome, ExitOutcome::Failed { .. }));
}

#[test]
fn the_stand_in_calls_the_real_mcp_server_with_the_token_from_mcp_config() {
    let root = TempRoot::new("cc-mcp");
    let policy = Arc::new(policy(&root));
    let server = LiveServer::start(policy.clone());
    let run_id = RunId::new();
    let guard = RunGuard::issue(
        server.tokens.clone(),
        run_id.clone(),
        RunnerKind::ClaudeCode,
        Duration::from_secs(600),
    )
    .unwrap();
    let (runner, env) = standin_runner("claude-docs-mcp.jsonl");
    let req = RunRequest {
        run_id,
        prompt: "List the roots".into(),
        cwd: root.path.clone(),
        policy,
        model: None,
        mcp_url: server.url.clone(),
        mcp_token: guard.token().to_owned(),
        approval_wait: Duration::from_secs(600),
        extra_env: env,
    };
    let mut handle = runner.start(req).unwrap();
    let events = all_events(handle.as_mut());
    let result = events.iter().find_map(|e| match e {
        RunEvent::ToolResult { name, ok, summary } if name == "roots_list" => {
            Some((*ok, summary.clone()))
        }
        _ => None,
    });
    let (ok, summary) = result.unwrap_or_else(|| panic!("{events:?}"));
    assert!(ok);
    assert!(summary.contains("roots"), "{summary}");
    assert_eq!(
        handle.wait(Duration::from_secs(20)).outcome,
        ExitOutcome::Completed
    );
}

/// Runs only `claude --version` and `claude --help` on this PC (never a
/// prompt): `cargo test -p core-agents --lib live_claude -- --ignored`.
#[test]
#[ignore = "starts the real claude, --version and --help only"]
fn live_claude_availability_probe_only() {
    let runner = ClaudeRunner::new();
    let availability = runner.check_available();
    println!("{availability:?}");
    assert!(availability.is_ready(), "{availability:?}");
}
