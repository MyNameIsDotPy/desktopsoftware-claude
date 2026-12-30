// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Tests of the Ollama tool loop: a scripted fake model (the mock server
//! answering `/api/chat` with prepared replies), the real registry and
//! engine, and a temp folder as the only allowed folder. Plus one live test
//! (ignored) against the local Ollama.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::chat::{ChatMessage, Role};
use super::mock::{MockServer, Piece, Recorded, Reply, text};
use super::tool_loop::{TRIMMED, cap, trim};
use super::*;
use crate::engine::{Engine, EngineParts};
use crate::ids::RunId;
use crate::policy::{Access, PathPolicy, Root};
use crate::runner::{ExitOutcome, RunEvent, RunExit, RunHandle, RunRequest, Runner, RunnerError};
use crate::store::{AgentStore, NewRun, PlanState};
use crate::tool::RunnerKind;

const MODEL: &str = "fake:8b";

// ------------------------------------------------------------- fixtures

struct TempRoot(PathBuf);

impl TempRoot {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "core-agents-ollama-loop-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&path).unwrap();
        let path = std::fs::canonicalize(&path).unwrap();
        Self(PathBuf::from(
            path.to_string_lossy().trim_start_matches(r"\\?\"),
        ))
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn line(value: Value) -> String {
    format!("{value}\n")
}

fn done() -> String {
    line(json!({"model": MODEL, "done": true, "done_reason": "stop", "eval_count": 3}))
}

/// A turn that answers `words` and stops.
fn say(words: &str) -> Reply {
    Reply::Stream(vec![
        text(&line(
            json!({"message": {"role": "assistant", "content": words}, "done": false}),
        )),
        text(&done()),
    ])
}

/// A turn that calls `name` with `arguments`.
fn call(name: &str, arguments: Value) -> Reply {
    Reply::Stream(vec![
        text(&line(
            json!({"message": {"role": "assistant", "content": "",
            "tool_calls": [{"function": {"name": name, "arguments": arguments}}]}, "done": false}),
        )),
        text(&done()),
    ])
}

/// The fake model: `/api/show` says `fake:8b` can call tools and
/// `plain:1b` can't; `/api/chat` answers with `script` in order, then with
/// `fallback()`.
fn fake_model(script: Vec<Reply>, fallback: fn() -> Reply) -> MockServer {
    let script = Mutex::new(VecDeque::from(script));
    MockServer::start(move |req: &Recorded| match req.path.as_str() {
        "/api/tags" => Reply::Json(
            200,
            json!({"models": [{"name": MODEL, "size": 1, "modified_at": ""}]}).to_string(),
        ),
        "/api/show" => match req.body["model"].as_str() {
            Some(MODEL) => Reply::Json(
                200,
                json!({"capabilities": ["completion", "tools"],
                       "model_info": {"fake.context_length": 40960}, "template": "x"})
                .to_string(),
            ),
            Some("plain:1b") => {
                Reply::Json(200, json!({"capabilities": ["completion"]}).to_string())
            }
            _ => Reply::Json(404, r#"{"error":"model not found"}"#.into()),
        },
        "/api/chat" => script.lock().unwrap().pop_front().unwrap_or_else(fallback),
        _ => Reply::Json(404, "{}".into()),
    })
}

struct Fixture {
    root: TempRoot,
    store: Arc<AgentStore>,
    engine: Arc<Engine>,
    policy: Arc<PathPolicy>,
    server: MockServer,
    runner: OllamaRunner,
}

impl Fixture {
    fn new(script: Vec<Reply>) -> Self {
        Self::with(script, || say("Done."), LoopSettings::default())
    }

    fn with(script: Vec<Reply>, fallback: fn() -> Reply, settings: LoopSettings) -> Self {
        let root = TempRoot::new();
        let store = Arc::new(AgentStore::open_in_memory().unwrap());
        let policy = Arc::new(
            PathPolicy::for_tests(vec![Root {
                path: root.0.clone(),
                access: Access::ReadWrite,
            }])
            .unwrap(),
        );
        let env = crate::tools::system::SystemChangeEnv::new(std::env::temp_dir());
        let registry = Arc::new(crate::default_registry(store.clone(), env).unwrap());
        let engine = Arc::new(Engine::new(EngineParts::new(
            registry,
            store.clone(),
            policy.clone(),
        )));
        let server = fake_model(script, fallback);
        let client = Arc::new(OllamaClient::new(&server.address, false).unwrap());
        let runner = OllamaRunner::new(engine.clone(), client).with_settings(settings);
        Self {
            root,
            store,
            engine,
            policy,
            server,
            runner,
        }
    }

    fn request(&self, prompt: &str) -> RunRequest {
        let run_id = RunId::new();
        self.store
            .insert_run(&NewRun {
                id: run_id.clone(),
                runner: RunnerKind::Ollama,
                started_by: "user".into(),
                title: "Test".into(),
                prompt: prompt.into(),
                folders: vec![self.root.0.clone()],
                model: Some(MODEL.into()),
                started_ms: 1,
            })
            .unwrap();
        RunRequest {
            run_id,
            prompt: prompt.into(),
            cwd: self.root.0.clone(),
            policy: self.policy.clone(),
            model: Some(MODEL.into()),
            mcp_url: String::new(),
            mcp_token: String::new(),
            approval_wait: Duration::from_secs(30),
            extra_env: Vec::new(),
        }
    }

    fn start(&self, prompt: &str) -> Box<dyn RunHandle> {
        self.runner.start(self.request(prompt)).unwrap()
    }

    /// The bodies of every `/api/chat` request, in order.
    fn chats(&self) -> Vec<Value> {
        self.server
            .requests()
            .into_iter()
            .filter(|r| r.path == "/api/chat")
            .map(|r| r.body)
            .collect()
    }

    /// Waits for a pending plan and returns it.
    fn pending_plan(&self) -> crate::store::PlanRecord {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(plan) = self.engine.pending().unwrap().plans.into_iter().next() {
                return plan;
            }
            assert!(Instant::now() < until, "no plan became pending");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// Every event, then the exit.
fn finish(mut handle: Box<dyn RunHandle>) -> (Vec<RunEvent>, RunExit) {
    let mut events = Vec::new();
    while let Some(event) = handle.events() {
        events.push(event);
    }
    (events, handle.wait(Duration::from_secs(10)))
}

/// Events until (and including) the first one `stop` accepts.
fn until(handle: &mut Box<dyn RunHandle>, stop: impl Fn(&RunEvent) -> bool) -> Vec<RunEvent> {
    let mut events = Vec::new();
    while let Some(event) = handle.events() {
        let last = stop(&event);
        events.push(event);
        if last {
            return events;
        }
    }
    panic!("the run ended first: {events:?}");
}

/// The last message of a chat request body.
fn last_message(body: &Value) -> &Value {
    body["messages"].as_array().unwrap().last().unwrap()
}

fn tool_results(events: &[RunEvent]) -> Vec<(String, bool)> {
    events
        .iter()
        .filter_map(|e| match e {
            RunEvent::ToolResult { name, ok, .. } => Some((name.clone(), *ok)),
            _ => None,
        })
        .collect()
}

// ------------------------------------------------------------- the loop

#[test]
fn a_read_tool_result_is_fed_back_and_the_model_answers() {
    let f = Fixture::new(vec![
        call("roots_list", json!({})),
        say("You may use one folder."),
    ]);
    let (events, exit) = finish(f.start("Which folders can you use?"));
    assert_eq!(exit.outcome, ExitOutcome::Completed);
    assert_eq!(
        events,
        vec![
            RunEvent::Started { session_ref: None },
            RunEvent::ToolCall {
                name: "roots_list".into(),
                args_summary: String::new()
            },
            RunEvent::ToolResult {
                name: "roots_list".into(),
                ok: true,
                summary: match &events[2] {
                    RunEvent::ToolResult { summary, .. } => summary.clone(),
                    _ => String::new(),
                },
            },
            RunEvent::AssistantText {
                text: "You may use one folder.".into()
            },
            RunEvent::Finished {
                reason: "stop".into()
            },
        ]
    );

    let chats = f.chats();
    assert_eq!(chats.len(), 2);
    // The first request: system prompt, the user's request, every tool.
    let first = &chats[0];
    assert_eq!(first["model"], MODEL);
    assert_eq!(first["stream"], true);
    assert_eq!(first["messages"][0]["role"], "system");
    assert!(
        first["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("roots_list")
    );
    assert_eq!(
        first["messages"][1],
        json!({"role": "user", "content": "Which folders can you use?"})
    );
    let specs = f.engine.registry().specs();
    assert_eq!(first["tools"].as_array().unwrap().len(), specs.len());
    assert_eq!(first["options"]["num_ctx"], 32768, "min(model 40960, 32 K)");
    // The second: the tool call and its result, as an MCP client sees it.
    let second = &chats[1];
    assert_eq!(second["messages"][2]["role"], "assistant");
    assert_eq!(
        second["messages"][2]["tool_calls"][0]["function"]["name"],
        "roots_list"
    );
    let result = last_message(second);
    assert_eq!(result["role"], "tool");
    assert_eq!(result["tool_name"], "roots_list");
    let content = result["content"].as_str().unwrap();
    let root = f.root.0.to_string_lossy().replace('\\', "\\\\");
    assert!(content.contains(&root), "{content}");

    // The engine recorded the call under the run, as for MCP.
    let run_id = f.store.list_runs(10).unwrap()[0].id.clone();
    let calls = f.store.list_tool_calls(&run_id).unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].call.tool, "roots_list");
    assert!(calls[0].call.actor.starts_with("agent:ollama:"));
}

#[test]
fn a_change_waits_for_approval_then_runs_and_the_result_is_fed_back() {
    let (f, target) = mkdir_fixture();
    let mut handle = f.start("Make a folder called Sorted");
    until(&mut handle, |e| matches!(e, RunEvent::ToolCall { .. }));
    let plan = f.pending_plan();
    assert!(
        !target.exists(),
        "nothing changes before the user allows it"
    );
    f.engine
        .approve(&plan.plan.id, &plan.plan.hash, "user")
        .unwrap();
    let (events, exit) = finish(handle);
    assert_eq!(exit.outcome, ExitOutcome::Completed);
    assert_eq!(tool_results(&events), [("files_mkdir".to_string(), true)]);
    assert!(target.is_dir());
    let result = last_message(&f.chats()[1]).clone();
    let content = result["content"].as_str().unwrap();
    assert!(content.starts_with("Done: plan "), "{content}");
    assert!(content.contains("\"state\":\"done\""), "{content}");
}

/// A fixture whose script makes a folder in its own temp root.
fn mkdir_fixture() -> (Fixture, PathBuf) {
    let f = Fixture::new(Vec::new());
    let target = f.root.0.join("Sorted");
    let server = fake_model(
        vec![
            call("files_mkdir", json!({ "paths": [target.clone()] })),
            say("Understood."),
        ],
        || say("Done."),
    );
    let client = Arc::new(OllamaClient::new(&server.address, false).unwrap());
    let runner = OllamaRunner::new(f.engine.clone(), client);
    (
        Fixture {
            server,
            runner,
            ..f
        },
        target,
    )
}

#[test]
fn a_denied_change_is_reported_to_the_model() {
    let (f, target) = mkdir_fixture();
    let mut handle = f.start("Make a folder called Sorted");
    until(&mut handle, |e| matches!(e, RunEvent::ToolCall { .. }));
    let plan = f.pending_plan();
    f.engine
        .deny(&plan.plan.id, "user", Some("not now"))
        .unwrap();
    let (events, exit) = finish(handle);
    assert_eq!(exit.outcome, ExitOutcome::Completed);
    assert_eq!(tool_results(&events), [("files_mkdir".to_string(), true)]);
    assert!(!target.exists());
    let content = last_message(&f.chats()[1])["content"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        content.starts_with(&format!("The user denied plan {}: not now", plan.plan.id)),
        "{content}"
    );
}

#[test]
fn cancel_while_a_change_waits_denies_it() {
    let (f, target) = mkdir_fixture();
    let mut handle = f.start("Make a folder called Sorted");
    until(&mut handle, |e| matches!(e, RunEvent::ToolCall { .. }));
    let plan = f.pending_plan();
    let started = Instant::now();
    handle.cancel();
    let (events, exit) = finish(handle);
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(exit.outcome, ExitOutcome::Cancelled);
    assert_eq!(
        events.last(),
        Some(&RunEvent::Error {
            message: "The run was stopped.".into()
        })
    );
    let after = f.engine.executor().plan(&plan.plan.id).unwrap();
    assert_eq!(after.state, PlanState::Denied);
    assert!(!target.exists());
    assert_eq!(f.chats().len(), 1, "the model isn't asked again");
}

#[test]
fn cancel_during_the_stream_stops_it() {
    let f = Fixture::new(vec![Reply::Stream(vec![
        text(&line(
            json!({"message": {"role": "assistant", "content": "", "thinking": "Hmm"}, "done": false}),
        )),
        Piece::Wait(Duration::from_secs(5)),
        text(&done()),
    ])]);
    let mut handle = f.start("Hello");
    until(&mut handle, |e| matches!(e, RunEvent::Thinking));
    let started = Instant::now();
    handle.cancel();
    let (events, exit) = finish(handle);
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(exit.outcome, ExitOutcome::Cancelled);
    assert!(matches!(events.last(), Some(RunEvent::Error { .. })));
}

#[test]
fn the_thirty_step_limit_stops_the_run() {
    let f = Fixture::with(
        Vec::new(),
        || call("roots_list", json!({})),
        LoopSettings::default(),
    );
    let (events, exit) = finish(f.start("Loop forever"));
    assert_eq!(tool_results(&events).len(), 30);
    let message = "The model used its limit of 30 tool calls without finishing, so the run \
                   was stopped.";
    assert_eq!(
        exit.outcome,
        ExitOutcome::Failed {
            message: message.into()
        }
    );
    assert_eq!(
        events.last(),
        Some(&RunEvent::Error {
            message: message.into()
        })
    );
    assert_eq!(f.chats().len(), 31);
}

#[test]
fn an_unknown_tool_is_an_error_result_not_a_crash() {
    let f = Fixture::new(vec![
        call("delete_everything", json!({})),
        say("That tool doesn't exist."),
    ]);
    let (events, exit) = finish(f.start("Hi"));
    assert_eq!(exit.outcome, ExitOutcome::Completed);
    assert_eq!(
        tool_results(&events),
        [("delete_everything".to_string(), false)]
    );
    let content = last_message(&f.chats()[1])["content"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(content.starts_with("Error: "), "{content}");
    assert!(content.contains("delete_everything"), "{content}");
}

#[test]
fn malformed_arguments_are_error_results() {
    let f = Fixture::new(vec![
        // A string that isn't JSON: not an object.
        call("roots_list", json!("not json")),
        // An object the tool's schema refuses.
        call("roots_list", json!({"unexpected": 1})),
        say("Sorry."),
    ]);
    let (events, exit) = finish(f.start("Hi"));
    assert_eq!(exit.outcome, ExitOutcome::Completed);
    assert_eq!(
        tool_results(&events),
        [
            ("roots_list".to_string(), false),
            ("roots_list".to_string(), false)
        ]
    );
    let chats = f.chats();
    let first = last_message(&chats[1])["content"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        first.starts_with("Error: The arguments are not valid: they must be a JSON object"),
        "{first}"
    );
    let second = last_message(&chats[2])["content"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        second.starts_with("Error: The arguments are not valid"),
        "{second}"
    );
}

#[test]
fn a_model_error_ends_the_run_with_a_readable_reason() {
    let f = Fixture::new(vec![Reply::Json(
        500,
        r#"{"error":"out of memory"}"#.into(),
    )]);
    let (events, exit) = finish(f.start("Hi"));
    let message = "Ollama couldn't do this: out of memory (HTTP 500).";
    assert_eq!(
        exit.outcome,
        ExitOutcome::Failed {
            message: message.into()
        }
    );
    assert_eq!(
        events.last(),
        Some(&RunEvent::Error {
            message: message.into()
        })
    );
}

#[test]
fn a_run_drains_into_the_store() {
    let f = Fixture::new(vec![say("Hello there.")]);
    let req = f.request("Say hello");
    let run = f.store.list_runs(1).unwrap().remove(0);
    let handle = f.runner.start(req).unwrap();
    // `drain_into_store` inserts the run itself; use a fresh store row.
    let fresh = NewRun {
        id: RunId::new(),
        runner: RunnerKind::Ollama,
        started_by: "user".into(),
        title: run.title,
        prompt: "Say hello".into(),
        folders: Vec::new(),
        model: Some(MODEL.into()),
        started_ms: 1,
    };
    let (state, exit) = crate::runner::drain_into_store(
        &f.store,
        &fresh,
        handle,
        Duration::from_secs(10),
        || 2,
        |_| {},
    )
    .unwrap();
    assert_eq!(exit.outcome, ExitOutcome::Completed);
    assert_eq!(state, crate::store::RunState::Finished);
}

// ------------------------------------------------------------- start

#[test]
fn start_needs_a_tool_model() {
    let f = Fixture::new(Vec::new());
    let mut req = f.request("Hi");
    req.model = None;
    assert_eq!(
        f.runner.start(req.clone()).err().unwrap(),
        RunnerError::Refused("Pick an Ollama model for this run.".into())
    );
    req.model = Some("plain:1b".into());
    let error = f.runner.start(req.clone()).err().unwrap();
    assert_eq!(
        error.to_string(),
        "The model \"plain:1b\" can't call tools, so it can't run agents. Pick a model that can."
    );
    req.model = Some("missing:1b".into());
    assert!(matches!(
        f.runner.start(req.clone()),
        Err(RunnerError::Unavailable(m)) if m.contains("missing:1b")
    ));
    req.cwd = std::env::temp_dir();
    req.model = Some(MODEL.into());
    assert!(matches!(f.runner.start(req), Err(RunnerError::Refused(_))));
}

#[test]
fn check_available_needs_a_running_ollama_with_a_tool_model() {
    let f = Fixture::new(Vec::new());
    assert!(f.runner.check_available().is_ready());

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let down = OllamaRunner::new(
        f.engine.clone(),
        Arc::new(OllamaClient::new(&address, false).unwrap()),
    );
    let reason = down.check_available().reason().unwrap().to_owned();
    assert!(reason.starts_with("Ollama isn't running at"), "{reason}");

    let none = MockServer::start(|req| match req.path.as_str() {
        "/api/tags" => Reply::Json(200, r#"{"models":[{"name":"plain:1b"}]}"#.into()),
        _ => Reply::Json(200, r#"{"capabilities":["completion"]}"#.into()),
    });
    let none = OllamaRunner::new(
        f.engine.clone(),
        Arc::new(OllamaClient::new(&none.address, false).unwrap()),
    );
    assert!(
        none.check_available()
            .reason()
            .unwrap()
            .contains("none of its models can call tools")
    );
}

// ------------------------------------------------------------- pieces

#[test]
fn the_tool_answer_is_what_an_mcp_client_gets() {
    use crate::engine::CallOutcome;
    use crate::error::ToolError;
    use crate::tool::ToolResult;

    let outcomes = vec![
        Ok(CallOutcome::Done(ToolResult {
            summary: "2 files".into(),
            data: json!({"files": ["a", "b"]}),
        })),
        Ok(CallOutcome::Done(ToolResult {
            summary: "a list".into(),
            data: json!([1, 2]),
        })),
        Err(ToolError::NotFound("The tool x".into())),
    ];
    for outcome in outcomes {
        let mine = ToolAnswer::from_outcome(outcome.clone());
        let mcp = crate::mcp::call_result(outcome);
        assert_eq!(mine.ok, mcp.is_error != Some(true));
        let mcp_text = mcp.content[0].as_text().unwrap().text.clone();
        assert_eq!(mine.text, mcp_text);
        assert_eq!(mine.structured, mcp.structured_content);
    }
    let answer = ToolAnswer::from_outcome(Ok(CallOutcome::Done(ToolResult {
        summary: "2 files".into(),
        data: json!({"files": ["a", "b"]}),
    })));
    assert_eq!(
        answer.model_text(TOOL_RESULT_MAX),
        "2 files\n\n{\"files\":[\"a\",\"b\"]}"
    );
}

#[test]
fn tool_answers_are_capped_at_16_kb_with_a_note() {
    let big = "é".repeat(20_000); // 40,000 bytes
    let capped = cap(big.clone(), TOOL_RESULT_MAX);
    assert!(capped.len() <= TOOL_RESULT_MAX, "{}", capped.len());
    assert!(
        capped.ends_with("of 40000 bytes are shown.]"),
        "{}",
        &capped[capped.len() - 60..]
    );
    assert!(capped.starts_with("éé"));
    assert_eq!(cap("short".into(), TOOL_RESULT_MAX), "short");

    let answer = ToolAnswer {
        ok: true,
        text: "big".into(),
        structured: Some(json!({"text": "x".repeat(50_000)})),
    };
    let text = answer.model_text(TOOL_RESULT_MAX);
    assert!(text.len() <= TOOL_RESULT_MAX);
    assert!(text.contains("[Output truncated: the first "));
}

#[test]
fn trimming_drops_the_oldest_tool_outputs_and_keeps_system_and_user() {
    let big = "x".repeat(3_000);
    let mut messages = vec![
        ChatMessage::system("system prompt"),
        ChatMessage::user("the user's request"),
        ChatMessage::assistant("", vec![]),
        ChatMessage::tool("a", big.clone()),
        ChatMessage::assistant("", vec![]),
        ChatMessage::tool("b", big.clone()),
        ChatMessage::assistant("", vec![]),
        ChatMessage::tool("c", big.clone()),
    ];
    // ~3 K tokens of tool output; a 1,500-token budget needs two trimmed.
    let trimmed = trim(&mut messages, 0, 1_500);
    assert_eq!(trimmed, 2);
    assert_eq!(messages[0].content, "system prompt");
    assert_eq!(messages[1].content, "the user's request");
    assert_eq!(messages[3].content, TRIMMED);
    assert_eq!(messages[5].content, TRIMMED);
    assert_eq!(messages[7].content, big, "the newest round stays");
    assert_eq!(messages[7].role, Role::Tool);

    // Within budget: nothing is trimmed.
    let mut small = vec![
        ChatMessage::system("s"),
        ChatMessage::user("u"),
        ChatMessage::assistant("", vec![]),
        ChatMessage::tool("a", "short"),
        ChatMessage::assistant("", vec![]),
    ];
    assert_eq!(trim(&mut small, 0, 1_000), 0);
    assert_eq!(small[3].content, "short");

    // Even an impossible budget never touches system or user.
    let mut tight = messages.clone();
    trim(&mut tight, 1_000_000, 10);
    assert_eq!(tight[0].content, "system prompt");
    assert_eq!(tight[1].content, "the user's request");
}

#[test]
fn trimming_happens_in_the_loop_when_the_context_fills() {
    // A window smaller than the registry's tool list (about 16 KB of JSON,
    // over 5,000 estimated tokens), so every older output gets trimmed.
    let settings = LoopSettings {
        max_context: 6_000,
        ..LoopSettings::default()
    };
    let f = Fixture::with(
        vec![
            call("roots_list", json!({})),
            call("roots_list", json!({})),
            call("roots_list", json!({})),
            say("Done."),
        ],
        || say("Done."),
        settings,
    );
    let (_, exit) = finish(f.start("Hi"));
    assert_eq!(exit.outcome, ExitOutcome::Completed);
    let chats = f.chats();
    assert_eq!(chats[0]["options"]["num_ctx"], 6_000);
    let last = chats.last().unwrap()["messages"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(last[0]["role"], "system");
    assert_eq!(last[1]["content"], "Hi");
    let tool_contents: Vec<&str> = last
        .iter()
        .filter(|m| m["role"] == "tool")
        .map(|m| m["content"].as_str().unwrap())
        .collect();
    assert_eq!(tool_contents.len(), 3);
    assert_eq!(tool_contents[..2], [TRIMMED, TRIMMED]);
    assert_ne!(tool_contents[2], TRIMMED, "the newest round stays");
}

// ------------------------------------------------------------- live

/// Against the local Ollama: `cargo test -p core-agents
/// runner::ollama::loop_tests::live -- --ignored --nocapture`. Model:
/// `OLLAMA_LIVE_MODEL` or the 27B Qwen. Slow.
#[test]
#[ignore = "needs a running local Ollama with a tools model (slow)"]
fn live_roots_list_run() {
    let model = std::env::var("OLLAMA_LIVE_MODEL")
        .unwrap_or_else(|_| "huihui_ai/Qwen3.8-abliterated:27b".into());
    let f = Fixture::new(Vec::new());
    let client = Arc::new(OllamaClient::new(DEFAULT_ADDRESS, false).unwrap());
    let runner = OllamaRunner::new(f.engine.clone(), client).with_settings(LoopSettings {
        think: Some(false),
        max_context: 16 * 1024,
        ..LoopSettings::default()
    });
    assert!(runner.check_available().is_ready());
    let mut req =
        f.request("Which folders am I allowed to use? Check, then answer in one sentence.");
    req.model = Some(model);
    let started = Instant::now();
    let (events, exit) = finish(runner.start(req).unwrap());
    for event in &events {
        println!("{event:?}");
    }
    println!("exit {:?} after {:?}", exit.outcome, started.elapsed());
    assert_eq!(exit.outcome, ExitOutcome::Completed);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, RunEvent::ToolCall { name, .. } if name == "roots_list"))
    );
}
