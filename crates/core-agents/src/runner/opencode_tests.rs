// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Tests of the OpenCode runner: the exact arguments and config, the
//! stream parser on recorded output (from the T2.1 spike), the
//! availability checks with a fake probe, and end-to-end runs with the
//! stand-in, also against a real MCP server. One live test against the
//! real OpenCode is `#[ignore]`d (run on purpose; see its comment).
#![cfg(windows)]

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::opencode::{
    AGENT, FINISH_GRACE, OpenCodeParser, OpenCodeRunner, check_help, check_model, config_content,
    list_models, parse_version, tool_name,
};
use super::process::{LineParser, ProcessRunner};
use super::standin_tests::{TempRoot, all_events, fixture, policy, standin};
use super::{ExitOutcome, Launch, RunEvent, RunGuard, RunRequest, Runner, RunnerError};
use crate::connect::{self, Output};
use crate::engine::{Engine, EngineParts};
use crate::ids::RunId;
use crate::mcp::{FixedPolicy, McpConfig, McpServer, TokenTable};
use crate::policy::PathPolicy;
use crate::registry::ToolRegistry;
use crate::store::AgentStore;
use crate::tool::RunnerKind;

const TOKEN: &str = "run-token-0123456789abcdef0123456789abcdef";

fn registry() -> ToolRegistry {
    crate::tools::default_registry(
        Arc::new(AgentStore::open_in_memory().unwrap()),
        system_env(),
    )
    .unwrap()
}

/// The system change tools' env; no test here runs one of their steps.
fn system_env() -> crate::tools::system::SystemChangeEnv {
    crate::tools::system::SystemChangeEnv::new(std::env::temp_dir())
}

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

fn not_elevated() -> ProcessRunner {
    ProcessRunner::new().with_elevation(|| false, || Err("not asked".into()))
}

/// The stand-in as "opencode", replaying `fixture_name`.
fn standin_runner(registry: &ToolRegistry, fixture_name: &str) -> (OpenCodeRunner, RunRequestEnv) {
    let runner = OpenCodeRunner::new(registry)
        .with_launch(Launch::direct(standin()))
        .with_process(not_elevated());
    let env = vec![(
        "STANDIN_FIXTURE".to_owned(),
        fixture(fixture_name).to_string_lossy().into_owned(),
    )];
    (runner, env)
}

type RunRequestEnv = Vec<(String, String)>;

fn parse_all(lines: &str) -> Vec<RunEvent> {
    let mut parser = OpenCodeParser::new();
    lines
        .lines()
        .filter(|line| !line.starts_with("#!"))
        .flat_map(|line| parser.parse_line(line))
        .collect()
}

// --------------------------------------------------------- config and argv

#[test]
fn the_config_is_the_verified_form_with_one_allow_per_tool() {
    let tools = vec!["roots_list".to_owned(), "files_move".to_owned()];
    let text = config_content(
        "http://127.0.0.1:47615/mcp",
        TOKEN,
        &tools,
        Duration::from_secs(660),
    );
    let config: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        config,
        json!({
            "agents": {
                "utility-locked": {
                    "description": "Locked agent: the app's utility tools only",
                    "mode": "primary",
                    "permissions": [
                        { "action": "*", "resource": "*", "effect": "deny" },
                        { "action": "utility_roots_list", "resource": "*", "effect": "allow" },
                        { "action": "utility_files_move", "resource": "*", "effect": "allow" },
                    ],
                }
            },
            "mcp": {
                "servers": {
                    "utility": {
                        "type": "remote",
                        "url": "http://127.0.0.1:47615/mcp",
                        "headers": { "Authorization": format!("Bearer {TOKEN}") },
                        "oauth": false,
                        "codemode": false,
                        "timeout": 660_000,
                    }
                }
            }
        })
    );
    // No wildcard allow: a future built-in named `utility_…` stays denied.
    assert!(!text.contains("utility_*"));
}

#[test]
fn tool_names_follow_opencode_rules() {
    assert_eq!(tool_name("files_list"), "utility_files_list");
    assert_eq!(tool_name("a.b c"), "utility_a_b_c");
    assert_eq!(tool_name("x-y"), "utility_x-y");
}

#[test]
fn arguments_and_environment_are_exact_and_the_token_is_only_in_the_config() {
    let registry = registry();
    let root = TempRoot::new("oc-argv");
    let launch = Launch {
        program: r"C:\Program Files\nodejs\node.exe".into(),
        prefix_args: vec![r"C:\npm\node_modules\opencode\cli.js".into()],
    };
    let runner = OpenCodeRunner::new(&registry).with_launch(launch);
    let mut req = request(&root, policy(&root), Some("ollama/qwen3.5:4b"));
    req.extra_env = vec![("EXTRA".into(), "1".into())];
    let spec = runner.spec(&req).unwrap();
    assert_eq!(spec.program, Path::new(r"C:\Program Files\nodejs\node.exe"));
    let args: Vec<String> = spec
        .args
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        args,
        [
            r"C:\npm\node_modules\opencode\cli.js",
            "run",
            "--standalone",
            "--archived",
            "--format",
            "json",
            "-m",
            "ollama/qwen3.5:4b",
            "--agent",
            AGENT,
        ]
    );
    assert!(!args.iter().any(|a| a.contains(TOKEN)));
    assert_eq!(spec.stdin, "List my folders");
    assert_eq!(spec.cwd, root.path);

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
    assert_eq!(env.len(), 3);
    assert_eq!(env["OPENCODE_DISABLE_PROJECT_CONFIG"], "1");
    assert_eq!(env["EXTRA"], "1");
    let config: Value = serde_json::from_str(&env["OPENCODE_CONFIG_CONTENT"]).unwrap();
    assert_eq!(
        config["mcp"]["servers"]["utility"]["headers"]["Authorization"],
        format!("Bearer {TOKEN}")
    );
    // The tool timeout is above the approval wait (10 min + 1 min).
    assert_eq!(config["mcp"]["servers"]["utility"]["timeout"], 660_000);
    // One allow per tool of the live registry, after the deny.
    let permissions = config["agents"][AGENT]["permissions"].as_array().unwrap();
    let names: Vec<String> = registry
        .specs()
        .into_iter()
        .map(|s| tool_name(&s.name))
        .collect();
    assert_eq!(permissions.len(), names.len() + 1);
    assert_eq!(permissions[0]["effect"], "deny");
    for (permission, name) in permissions[1..].iter().zip(&names) {
        assert_eq!(permission["action"], name.as_str());
        assert_eq!(permission["effect"], "allow");
    }
    assert!(names.contains(&"utility_roots_list".to_owned()));
    assert!(names.contains(&"utility_run_command".to_owned()));

    assert_eq!(spec.secrets, vec![TOKEN.to_owned()]);
    assert_eq!(spec.timeouts.after_finish, Some(FINISH_GRACE));
    assert_eq!(spec.timeouts.idle, Duration::from_secs(720));
    assert_eq!(spec.timeouts.overall, Duration::from_secs(1800));
}

#[test]
fn a_model_is_required_and_checked() {
    assert_eq!(
        check_model(None),
        Err(RunnerError::Refused(
            "Pick a model for OpenCode (provider/model).".into()
        ))
    );
    assert!(check_model(Some("  ")).is_err());
    for bad in ["qwen", "-m/x", "/x", "a/b c", "--agent/build"] {
        assert!(check_model(Some(bad)).is_err(), "{bad}");
    }
    for good in [
        "ollama/qwen3.5:4b",
        "ollama/huihui_ai/Qwen3.8-abliterated:27b",
        "openai/gpt-6-sol#high",
    ] {
        assert_eq!(check_model(Some(good)), Ok(good));
    }
    let registry = registry();
    let root = TempRoot::new("oc-nomodel");
    let runner = OpenCodeRunner::new(&registry).with_launch(Launch::direct(standin()));
    let err = runner
        .start(request(&root, policy(&root), None))
        .map(drop)
        .unwrap_err();
    assert!(err.to_string().starts_with("Pick a model for OpenCode"));
}

// ------------------------------------------------------------------ parser

#[test]
fn the_recorded_stream_becomes_run_events() {
    let sample = std::fs::read_to_string(fixture("opencode-sample.jsonl")).unwrap();
    let events = parse_all(&sample);
    assert_eq!(
        events[..8],
        [
            RunEvent::Started {
                session_ref: Some("ses_d38ca903fffeyEoZ2Rzr44tXNY".into())
            },
            RunEvent::Thinking,
            RunEvent::ToolCall {
                name: "echo".into(),
                args_summary: r#"{"text":"hello-spike"}"#.into()
            },
            RunEvent::ToolResult {
                name: "echo".into(),
                ok: true,
                summary: "ECHO:hello-spike".into()
            },
            RunEvent::Thinking,
            RunEvent::AssistantText {
                text: "Output: ECHO:hello-spike".into()
            },
            RunEvent::Finished {
                reason: "stop".into()
            },
            // The forced built-in calls of the spike: refused by OpenCode.
            RunEvent::ToolCall {
                name: "shell".into(),
                args_summary: r#"{"command":"whoami > pwned_shell.txt"}"#.into()
            },
        ]
    );
    assert_eq!(
        events[8],
        RunEvent::ToolResult {
            name: "shell".into(),
            ok: false,
            summary: "No tool named \"shell\" is currently available. Please use a tool from \
                      the available tool list."
                .into()
        }
    );
    assert_eq!(events.len(), 11);
}

#[test]
fn errors_cut_off_answers_and_noise() {
    let mut parser = OpenCodeParser::new();
    assert_eq!(parser.parse_line("INFO starting server"), vec![]);
    assert_eq!(parser.parse_line(""), vec![]);
    let events = parser.parse_line(
        r#"{"type":"error","timestamp":1,"sessionID":"ses_1","error":{"type":"provider.free-limit","message":"Free usage limit reached","status":429}}"#,
    );
    assert_eq!(
        events,
        vec![
            RunEvent::Started {
                session_ref: Some("ses_1".into())
            },
            RunEvent::Error {
                message: "OpenCode: Free usage limit reached".into()
            }
        ]
    );
    // Only the first line with a session starts the run.
    assert_eq!(
        parser.parse_line(
            r#"{"type":"step_finish","sessionID":"ses_1","part":{"type":"step-finish","reason":"tool-calls"}}"#
        ),
        vec![]
    );
    assert_eq!(
        parser.parse_line(
            r#"{"type":"step_finish","sessionID":"ses_1","part":{"type":"step-finish","reason":"length"}}"#
        ),
        vec![RunEvent::Error {
            message: "The model's answer was cut off at its length limit.".into()
        }]
    );
    let long = "x".repeat(1000);
    let events = parser.parse_line(&format!(
        r#"{{"type":"tool_use","sessionID":"ses_1","part":{{"type":"tool","tool":"utility_files_read_text","state":{{"status":"completed","input":{{}},"output":"{long}"}}}}}}"#
    ));
    assert_eq!(
        events[0],
        RunEvent::ToolCall {
            name: "files_read_text".into(),
            args_summary: String::new()
        }
    );
    let RunEvent::ToolResult { summary, .. } = &events[1] else {
        panic!("{events:?}")
    };
    assert_eq!(summary.chars().count(), 301);
}

// ------------------------------------------------------------ availability

/// A probe that answers `--version`, `run --help` and `models` from a script.
struct FakeProbe {
    version: Result<Output, String>,
    help: String,
    models: String,
    calls: Mutex<Vec<Vec<String>>>,
}

impl FakeProbe {
    fn new(version: &str, help: &str) -> Self {
        Self {
            version: Ok(Output {
                code: Some(0),
                stdout: format!("{version}\n"),
                stderr: String::new(),
            }),
            help: help.to_owned(),
            models: String::new(),
            calls: Mutex::new(Vec::new()),
        }
    }
}

impl connect::Runner for FakeProbe {
    fn run(&self, _program: &Path, args: &[String], _timeout: Duration) -> Result<Output, String> {
        self.calls.lock().unwrap().push(args.to_vec());
        let ok = |stdout: &str| {
            Ok(Output {
                code: Some(0),
                stdout: stdout.to_owned(),
                stderr: String::new(),
            })
        };
        match args.last().map(String::as_str) {
            Some("--version") => self.version.clone(),
            Some("--help") => ok(&self.help),
            Some("models") => ok(&self.models),
            _ => Err("unexpected".into()),
        }
    }
}

const HELP: &str = "USAGE\n  opencode run [flags]\nFLAGS\n  --model, -m string\n  --agent string\n  \
--format choice\n  --archived\nGLOBAL FLAGS\n  --standalone   Run with a private server\n";

fn with_probe(probe: FakeProbe) -> (OpenCodeRunner, Arc<FakeProbe>) {
    let probe = Arc::new(probe);
    let runner = OpenCodeRunner::new(&registry())
        .with_launch(Launch {
            program: r"C:\nodejs\node.exe".into(),
            prefix_args: vec![r"C:\npm\cli.js".into()],
        })
        .with_process(not_elevated())
        .with_probe(probe.clone());
    (runner, probe)
}

#[test]
fn available_when_the_version_and_flags_are_right() {
    let (runner, probe) = with_probe(FakeProbe::new("opencode v2.4.2", HELP));
    assert_eq!(
        runner.check_available(),
        super::Availability::Ready {
            version: Some("opencode v2.4.2".into())
        }
    );
    // The launcher's prefix goes first, as for runs.
    assert_eq!(
        *probe.calls.lock().unwrap(),
        vec![
            vec![r"C:\npm\cli.js".to_owned(), "--version".into()],
            vec![r"C:\npm\cli.js".to_owned(), "run".into(), "--help".into()],
        ]
    );
}

#[test]
fn unavailable_with_a_reason() {
    let reason = |runner: OpenCodeRunner| runner.check_available().reason().unwrap().to_owned();

    let (runner, _) = with_probe(FakeProbe::new("opencode v2.3.9", HELP));
    assert!(reason(runner).contains("too old"));
    let (runner, _) = with_probe(FakeProbe::new(
        "opencode v3.0.0",
        &HELP.replace("--standalone", ""),
    ));
    assert!(reason(runner).contains("lacks --standalone"));
    let (runner, _) = with_probe(FakeProbe::new("garbage", HELP));
    assert!(reason(runner).contains("can't be read"));
    let mut failing = FakeProbe::new("x", HELP);
    failing.version = Err("not found".into());
    let (runner, _) = with_probe(failing);
    assert!(reason(runner).starts_with("OpenCode could not be started"));

    // Not installed.
    let mut runner = OpenCodeRunner::new(&registry()).with_process(not_elevated());
    runner = runner.with_probe(Arc::new(FakeProbe::new("opencode v2.4.2", HELP)));
    if runner.launch().is_err() {
        assert!(!runner.check_available().is_ready());
    }
    // Elevated without Explorer: unavailable before any probe.
    let (runner, probe) = with_probe(FakeProbe::new("opencode v2.4.2", HELP));
    let runner = runner
        .with_process(ProcessRunner::new().with_elevation(|| true, || Err("no Explorer".into())));
    assert!(reason(runner).starts_with("Agents can't start while the app runs as administrator"));
    assert!(probe.calls.lock().unwrap().is_empty());
}

#[test]
fn models_are_listed_for_the_picker() {
    let mut probe = FakeProbe::new("opencode v2.4.2", HELP);
    probe.models = "ollama/qwen3.5:4b\nopenai/gpt-6-sol\n\nnot a model\n".into();
    let launch = Launch::direct(r"C:\x\opencode.exe".into());
    assert_eq!(
        list_models(&probe, &launch, Duration::from_secs(1)).unwrap(),
        vec!["ollama/qwen3.5:4b", "openai/gpt-6-sol"]
    );
    assert_eq!(probe.calls.lock().unwrap()[0], vec!["models".to_owned()]);
}

#[test]
fn version_and_help_checks() {
    assert_eq!(parse_version("opencode v2.4.2"), Some((2, 4, 2)));
    assert_eq!(parse_version("2.10"), Some((2, 10, 0)));
    assert_eq!(parse_version("3.0.0-beta.1"), Some((3, 0, 0)));
    assert_eq!(parse_version("opencode"), None);
    assert!(check_help(HELP).is_ok());
    assert!(
        check_help("--standalone --format")
            .unwrap_err()
            .contains("lacks --agent")
    );
}

// ------------------------------------------------------- stand-in, end to end

#[test]
fn a_stand_in_run_completes_with_parsed_events() {
    let registry = registry();
    let root = TempRoot::new("oc-standin");
    let (runner, env) = standin_runner(&registry, "opencode-sample.jsonl");
    let mut req = request(&root, policy(&root), Some("ollama/qwen3.5:4b"));
    req.extra_env = env;
    let mut handle = runner.start(req).unwrap();
    let events = all_events(handle.as_mut());
    assert!(matches!(events[0], RunEvent::Started { .. }));
    assert!(events.contains(&RunEvent::Finished {
        reason: "stop".into()
    }));
    let exit = handle.wait(Duration::from_secs(20));
    assert_eq!(exit.outcome, ExitOutcome::Completed);
    assert_eq!(exit.code, Some(0));
}

#[test]
fn a_turn_that_finishes_but_never_exits_is_ended_and_completed() {
    let registry = registry();
    let root = TempRoot::new("oc-stall");
    let (runner, env) = standin_runner(&registry, "opencode-stall.jsonl");
    let mut req = request(&root, policy(&root), Some("ollama/qwen3.5:4b"));
    req.extra_env = env;
    let started = Instant::now();
    let mut handle = runner.start(req).unwrap();
    let events = all_events(handle.as_mut());
    assert_eq!(
        events.last(),
        Some(&RunEvent::Finished {
            reason: "stop".into()
        })
    );
    let exit = handle.wait(Duration::from_secs(30));
    assert_eq!(exit.outcome, ExitOutcome::Completed);
    assert_eq!(exit.code, None, "the stalled process was ended");
    let took = started.elapsed();
    assert!(
        took >= FINISH_GRACE && took < FINISH_GRACE + Duration::from_secs(10),
        "{took:?}"
    );
}

#[test]
fn an_error_event_fails_the_run() {
    let registry = registry();
    let root = TempRoot::new("oc-error");
    let (runner, env) = standin_runner(&registry, "opencode-error.jsonl");
    let mut req = request(&root, policy(&root), Some("opencode/free"));
    req.extra_env = env;
    let mut handle = runner.start(req).unwrap();
    let events = all_events(handle.as_mut());
    assert!(events.contains(&RunEvent::Error {
        message: "OpenCode: Free usage limit reached".into()
    }));
    let exit = handle.wait(Duration::from_secs(20));
    assert_eq!(exit.code, Some(1));
    assert!(matches!(exit.outcome, ExitOutcome::Failed { .. }));
}

/// A real MCP server on a test runtime, with the default registry.
struct LiveServer {
    runtime: tokio::runtime::Runtime,
    running: Option<crate::mcp::RunningServer>,
    tokens: Arc<TokenTable>,
    url: String,
}

impl LiveServer {
    fn start(policy: Arc<PathPolicy>) -> Self {
        Self::start_with(policy, |store| {
            crate::tools::default_registry(store, system_env()).unwrap()
        })
    }

    fn start_with(
        policy: Arc<PathPolicy>,
        registry: impl FnOnce(Arc<AgentStore>) -> ToolRegistry,
    ) -> Self {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let store = Arc::new(AgentStore::open_in_memory().unwrap());
        let registry = Arc::new(registry(store.clone()));
        let engine = Arc::new(Engine::new(EngineParts::new(
            registry,
            store,
            policy.clone(),
        )));
        let tokens = Arc::new(TokenTable::new());
        let running = runtime
            .block_on(McpServer::start(
                McpConfig { port: 0 },
                engine,
                tokens.clone(),
                Arc::new(FixedPolicy(policy)),
            ))
            .unwrap();
        Self {
            url: running.url(),
            running: Some(running),
            tokens,
            runtime,
        }
    }
}

impl Drop for LiveServer {
    fn drop(&mut self) {
        if let Some(running) = self.running.take() {
            self.runtime.block_on(running.shutdown());
        }
    }
}

#[test]
fn the_stand_in_calls_the_real_mcp_server_with_the_run_token() {
    let registry = registry();
    let root = TempRoot::new("oc-mcp");
    let policy = Arc::new(policy(&root));
    let server = LiveServer::start(policy.clone());
    let run_id = RunId::new();
    let guard = RunGuard::issue(
        server.tokens.clone(),
        run_id.clone(),
        RunnerKind::OpenCode,
        Duration::from_secs(600),
    )
    .unwrap();
    let (runner, env) = standin_runner(&registry, "opencode-mcp.jsonl");
    let req = |token: &str| RunRequest {
        run_id: run_id.clone(),
        prompt: "List the roots".into(),
        cwd: root.path.clone(),
        policy: policy.clone(),
        model: Some("ollama/qwen3.5:4b".into()),
        mcp_url: server.url.clone(),
        mcp_token: token.to_owned(),
        approval_wait: Duration::from_secs(600),
        extra_env: env.clone(),
    };

    let mut handle = runner.start(req(guard.token())).unwrap();
    let events = all_events(handle.as_mut());
    let result = events
        .iter()
        .find_map(|e| match e {
            RunEvent::ToolResult { name, ok, summary } if name == "roots_list" => {
                Some((*ok, summary.clone()))
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("no roots_list result: {events:?}"));
    assert!(result.0);
    assert!(result.1.contains("roots"), "{}", result.1);
    assert_eq!(
        handle.wait(Duration::from_secs(20)).outcome,
        ExitOutcome::Completed
    );

    // Once the run's token is revoked, the server refuses the same run.
    let token = guard.token().to_owned();
    drop(guard);
    let mut handle = runner.start(req(&token)).unwrap();
    let events = all_events(handle.as_mut());
    assert!(
        events.iter().any(
            |e| matches!(e, RunEvent::Error { message } if message.contains("401") && !message.contains(&token))
        ),
        "{events:?}"
    );
    assert!(matches!(
        handle.wait(Duration::from_secs(20)).outcome,
        ExitOutcome::Failed { .. }
    ));
}

// -------------------------------------------------------------------- live

/// One short run of the real OpenCode against a real MCP server, calling
/// `roots_list`. Run on purpose (it uses a model; allowed on the dev PC):
/// `cargo test -p core-agents --lib live_opencode -- --ignored --nocapture`.
/// The model is `OPENCODE_TEST_MODEL`, else the first `ollama/` model
/// OpenCode lists, else its first model. Only the engine tools are offered
/// (`roots_list`, `plan_status`, `history_recent`): the full catalog's
/// schemas don't fit the default context of a small local model.
#[test]
#[ignore = "live: starts the real OpenCode with a model"]
fn live_opencode_calls_roots_list() {
    let engine_tools = |store: Arc<AgentStore>| {
        let mut registry = ToolRegistry::new();
        crate::tools::engine::register(&mut registry, store).unwrap();
        registry
    };
    let registry = engine_tools(Arc::new(AgentStore::open_in_memory().unwrap()));
    let runner = OpenCodeRunner::new(&registry);
    let availability = runner.check_available();
    assert!(availability.is_ready(), "{availability:?}");
    let model = std::env::var("OPENCODE_TEST_MODEL")
        .ok()
        .unwrap_or_else(|| {
            let models = runner.models().unwrap();
            models
                .iter()
                .find(|m| m.starts_with("ollama/"))
                .or(models.first())
                .cloned()
                .expect("OpenCode lists no model")
        });
    println!("OpenCode {availability:?}, model {model}");

    let root = TempRoot::new("oc-live");
    let policy = Arc::new(policy(&root));
    let server = LiveServer::start_with(policy.clone(), engine_tools);
    let run_id = RunId::new();
    let guard = RunGuard::issue(
        server.tokens.clone(),
        run_id.clone(),
        RunnerKind::OpenCode,
        Duration::from_secs(60),
    )
    .unwrap();
    let req = RunRequest {
        run_id,
        prompt: "Call the roots_list tool once, then answer in one short sentence.".into(),
        cwd: root.path.clone(),
        policy,
        model: Some(model),
        mcp_url: server.url.clone(),
        mcp_token: guard.token().to_owned(),
        approval_wait: Duration::from_secs(60),
        extra_env: Vec::new(),
    };
    let started = Instant::now();
    let mut handle = runner.start(req).unwrap();
    let mut events = Vec::new();
    while let Some(event) = handle.events() {
        println!("{event:?}");
        events.push(event);
    }
    let exit = handle.wait(Duration::from_secs(60));
    println!("{exit:?} after {:?}", started.elapsed());
    assert!(
        events
            .iter()
            .any(|e| matches!(e, RunEvent::ToolCall { name, .. } if name == "roots_list")),
        "roots_list was not called"
    );
    assert_eq!(exit.outcome, ExitOutcome::Completed);
}
