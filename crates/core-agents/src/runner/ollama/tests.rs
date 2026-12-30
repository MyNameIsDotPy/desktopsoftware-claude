// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Tests of the Ollama client against the mock server in `mock.rs`, plus
//! one live test (ignored) against the local Ollama.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::chat::parse_line;
use super::mock::{MockServer, Piece, Reply, text};
use super::*;
use crate::AgentStore;

const TAGS: &str = r#"{"models":[
  {"name":"qwen3:8b","model":"qwen3:8b","modified_at":"2026-12-01T10:00:00Z","size":5200000000,
   "digest":"abc","details":{"format":"gguf","family":"qwen3","families":["qwen3"],
   "parameter_size":"8.2B","quantization_level":"Q4_K_M","new_field":1},"capabilities":["tools"]},
  {"name":"gemma:2b","model":"gemma:2b","modified_at":"2026-11-01T10:00:00Z","size":1700000000,
   "details":{"family":"gemma","parameter_size":"","quantization_level":"Q4_0"}},
  {"name":"gone:1b","model":"gone:1b","modified_at":"","size":1}
]}"#;

fn show_body(capabilities: &[&str], template: &str) -> String {
    json!({
        "modelfile": "FROM x",
        "template": template,
        "details": {"family": "qwen3"},
        "model_info": {"general.architecture": "qwen3", "qwen3.context_length": 40960,
                       "qwen3.embedding_length": 4096},
        "capabilities": capabilities,
        "unknown": {"nested": true}
    })
    .to_string()
}

/// A server with three models: one with tools, one without, one that
/// vanished (404 on show).
fn models_server() -> MockServer {
    MockServer::start(|req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/tags") => Reply::Json(200, TAGS.into()),
        ("POST", "/api/show") => match req.body["model"].as_str() {
            Some("qwen3:8b") => Reply::Json(
                200,
                show_body(&["completion", "tools", "thinking"], "{{ .Prompt }}"),
            ),
            Some("gemma:2b") => Reply::Json(200, show_body(&["completion"], "")),
            _ => Reply::Json(404, r#"{"error":"model 'gone:1b' not found"}"#.into()),
        },
        _ => Reply::Json(404, "404 page not found".into()),
    })
}

fn client(server: &MockServer) -> OllamaClient {
    OllamaClient::new(&server.address, false).unwrap()
}

fn line(value: Value) -> String {
    format!("{value}\n")
}

fn content_line(text: &str) -> String {
    line(
        json!({"model": "m", "created_at": "t", "message": {"role": "assistant", "content": text}, "done": false}),
    )
}

fn done_line() -> String {
    line(
        json!({"model": "m", "done": true, "done_reason": "stop", "total_duration": 1234,
                "prompt_eval_count": 12, "eval_count": 7, "eval_duration": 99}),
    )
}

fn collect(stream: ChatStream) -> Vec<Result<ChatChunk, OllamaError>> {
    stream.collect()
}

fn no_cancel() -> Arc<AtomicBool> {
    Arc::new(AtomicBool::new(false))
}

fn simple_request() -> ChatRequest {
    ChatRequest {
        model: "qwen3:8b".into(),
        messages: vec![ChatMessage::user("hi")],
        ..ChatRequest::default()
    }
}

fn free_port_address() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    address
}

// ---------- address ----------

#[test]
fn loopback_addresses_are_accepted() {
    for address in [
        "http://127.0.0.1:11434",
        "http://127.0.0.1:11434/",
        "http://localhost:8080",
        "http://LOCALHOST:1",
        "http://[::1]:11434",
        "  http://127.0.0.1  ",
    ] {
        let url = parse_address(address, false)
            .unwrap_or_else(|e| panic!("{address} should be accepted: {e}"));
        assert!(url.as_str().ends_with('/'));
    }
    assert_eq!(
        OllamaClient::new(DEFAULT_ADDRESS, false).unwrap().address(),
        "http://127.0.0.1:11434"
    );
}

#[test]
fn remote_addresses_are_refused_by_default() {
    for address in [
        "http://192.168.1.5:11434",
        "http://127.0.0.2:11434",
        "http://example.com:11434",
        "http://0.0.0.0:11434",
        "http://[::2]:11434",
    ] {
        let error = parse_address(address, false).unwrap_err();
        assert!(
            matches!(error, OllamaError::RemoteNotAllowed(_)),
            "{address}: {error:?}"
        );
        assert!(error.to_string().contains("isn't on this PC"), "{error}");
    }
}

#[test]
fn malformed_addresses_are_refused_with_a_reason() {
    for (address, reason) in [
        ("", "empty"),
        ("127.0.0.1:11434", "must start with http://"),
        ("https://127.0.0.1:11434", "must start with http://"),
        ("ftp://127.0.0.1:11434", "must start with http://"),
        ("http://user:pw@127.0.0.1:11434", "user name or password"),
        ("http://127.0.0.1:11434/api", "without a path"),
        ("http://127.0.0.1:11434/?x=1", "? or #"),
        ("http://", "isn't a web address"),
    ] {
        let error = parse_address(address, false).unwrap_err();
        assert!(
            matches!(error, OllamaError::InvalidAddress { .. }),
            "{address}: {error:?}"
        );
        assert!(error.to_string().contains(reason), "{address}: {error}");
        assert!(error.to_string().ends_with('.'), "{error}");
    }
}

#[test]
fn allow_remote_accepts_other_hosts_and_https_only() {
    assert!(parse_address("http://192.168.1.5:11434", true).is_ok());
    assert!(parse_address("https://ollama.example.com", true).is_ok());
    assert!(parse_address("https://127.0.0.1:11434", true).is_ok());
    assert!(matches!(
        parse_address("ftp://192.168.1.5", true),
        Err(OllamaError::InvalidAddress { .. })
    ));
    assert!(OllamaClient::new("http://10.0.0.1:11434", false).is_err());
}

// ---------- tags / show ----------

#[test]
fn list_models_reads_tags() {
    let server = models_server();
    let models = client(&server).list_models().unwrap();
    assert_eq!(models.len(), 3);
    assert_eq!(
        models[0],
        ModelInfo {
            name: "qwen3:8b".into(),
            size: 5_200_000_000,
            modified: "2026-12-01T10:00:00Z".into(),
            family: Some("qwen3".into()),
            parameter_size: Some("8.2B".into()),
            quantization: Some("Q4_K_M".into()),
        }
    );
    assert_eq!(models[1].parameter_size, None, "empty text becomes None");
    assert_eq!(models[2].family, None, "missing details are fine");
    let request = &server.requests()[0];
    assert_eq!(request.method, "GET");
    let agent = request.header("user-agent").unwrap();
    assert!(agent.starts_with("windows-all-in-one-utility/"), "{agent}");
    assert!(agent.contains("ollama client"));
}

#[test]
fn show_reads_capabilities_context_and_template() {
    let server = models_server();
    let client = client(&server);
    let qwen = client.show("qwen3:8b").unwrap();
    assert_eq!(qwen.capabilities, ["completion", "tools", "thinking"]);
    assert!(qwen.supports_tools());
    assert_eq!(qwen.context_length, Some(40960));
    assert!(qwen.has_template);
    assert_eq!(server.requests()[0].body, json!({"model": "qwen3:8b"}));

    let gemma = client.show("gemma:2b").unwrap();
    assert!(!gemma.supports_tools());
    assert!(!gemma.has_template);
    assert_eq!(gemma.capabilities, ["completion"]);
}

#[test]
fn show_of_a_missing_model_names_it() {
    let server = models_server();
    let error = client(&server).show("gone:1b").unwrap_err();
    assert_eq!(error, OllamaError::ModelNotFound("gone:1b".into()));
    assert_eq!(
        error.to_string(),
        "The model \"gone:1b\" isn't installed in Ollama. Pull it with `ollama pull gone:1b` and try again."
    );
}

#[test]
fn tool_models_keeps_only_tool_models_and_caches() {
    let server = models_server();
    let client = client(&server);
    let models = client.tool_models().unwrap();
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].info.name, "qwen3:8b");
    assert_eq!(models[0].details.context_length, Some(40960));
    assert_eq!(server.count("/api/show"), 3, "one show per model");

    // Within the TTL: no new requests.
    assert_eq!(client.tool_models().unwrap(), models);
    assert_eq!(server.count("/api/tags"), 1);
    assert_eq!(server.count("/api/show"), 3);

    // Cleared: asked again.
    client.clear_cache();
    client.tool_models().unwrap();
    assert_eq!(server.count("/api/tags"), 2);
    assert_eq!(server.count("/api/show"), 6);
}

#[test]
fn tool_models_cache_expires() {
    let server = models_server();
    let client = client(&server).with_cache_ttl(Duration::ZERO);
    client.tool_models().unwrap();
    client.tool_models().unwrap();
    assert_eq!(server.count("/api/tags"), 2);
}

#[test]
fn server_down_is_a_readable_error() {
    let address = free_port_address();
    let client = OllamaClient::new(&address, false).unwrap();
    let error = client.list_models().unwrap_err();
    assert_eq!(error, OllamaError::NotRunning(address.clone()));
    assert_eq!(
        error.to_string(),
        format!("Ollama isn't running at {address}. Start Ollama and try again.")
    );
    assert!(matches!(
        client.chat(&simple_request(), no_cancel(), ChatLimits::default()),
        Err(OllamaError::NotRunning(_))
    ));
    assert!(matches!(
        client.tool_models(),
        Err(OllamaError::NotRunning(_))
    ));
}

#[test]
fn http_errors_carry_the_server_message() {
    let server = MockServer::start(|_| {
        Reply::Json(400, r#"{"error":"qwen3:8b does not support tools"}"#.into())
    });
    let error = client(&server)
        .chat(&simple_request(), no_cancel(), ChatLimits::default())
        .err()
        .unwrap();
    assert_eq!(
        error.to_string(),
        "Ollama couldn't do this: qwen3:8b does not support tools (HTTP 400)."
    );
}

#[test]
fn calling_from_async_code_is_refused_not_a_panic() {
    let server = models_server();
    let client = client(&server);
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let result = rt.block_on(async { client.list_models() });
    assert!(matches!(result, Err(OllamaError::Connection { .. })));
    // Dropping the client inside async code is fine too.
    rt.block_on(async move { drop(client) });
}

// ---------- chat ----------

fn tool_call_line() -> String {
    line(
        json!({"model": "m", "message": {"role": "assistant", "content": "",
        "tool_calls": [{"id": "call_1", "function": {"index": 0, "name": "files_list",
            "arguments": {"path": "C:\\Users\\x\\Downloads", "limit": 5}}}]},
        "done": false}),
    )
}

#[test]
fn chat_streams_text_then_a_tool_call_then_done() {
    let thinking = line(
        json!({"message": {"role": "assistant", "content": "", "thinking": "Let me"}, "done": false}),
    );
    let pieces = vec![
        text(&thinking),
        text(&content_line("Hello")),
        text(&content_line(" world")),
        text(&tool_call_line()),
        text(done_line().trim_end()), // last line without newline
    ];
    let server = MockServer::start(move |_| Reply::Stream(pieces.clone()));
    let specs = vec![crate::ToolSpec {
        name: "files_list".into(),
        title: "List".into(),
        description: "Lists a folder.".into(),
        input_schema: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
        tier: crate::Tier::Read,
        needs_admin: false,
        network: false,
    }];
    let request = ChatRequest {
        model: "qwen3:8b".into(),
        messages: vec![
            ChatMessage::system("Be brief."),
            ChatMessage::user("List my downloads"),
            ChatMessage::assistant(
                "",
                vec![ToolCall {
                    name: "roots_list".into(),
                    arguments: json!({}),
                }],
            ),
            ChatMessage::tool("roots_list", "[\"Downloads\"]"),
        ],
        tools: tools_json(&specs),
        options: ChatOptions {
            num_ctx: Some(8192),
            temperature: Some(0.5),
        },
        think: Some(true),
    };
    let chunks: Vec<ChatChunk> = collect(
        client(&server)
            .chat(&request, no_cancel(), ChatLimits::default())
            .unwrap(),
    )
    .into_iter()
    .map(Result::unwrap)
    .collect();
    assert_eq!(
        chunks,
        vec![
            ChatChunk::Thinking("Let me".into()),
            ChatChunk::Content("Hello".into()),
            ChatChunk::Content(" world".into()),
            ChatChunk::ToolCalls(vec![ToolCall {
                name: "files_list".into(),
                arguments: json!({"path": "C:\\Users\\x\\Downloads", "limit": 5}),
            }]),
            ChatChunk::Done(DoneInfo {
                done_reason: Some("stop".into()),
                prompt_eval_count: Some(12),
                eval_count: Some(7),
                total_duration_ns: Some(1234),
            }),
        ]
    );

    let sent = &server.requests()[0];
    assert_eq!(sent.path, "/api/chat");
    assert_eq!(
        sent.body,
        json!({
            "model": "qwen3:8b",
            "stream": true,
            "messages": [
                {"role": "system", "content": "Be brief."},
                {"role": "user", "content": "List my downloads"},
                {"role": "assistant", "content": "",
                 "tool_calls": [{"function": {"name": "roots_list", "arguments": {}}}]},
                {"role": "tool", "content": "[\"Downloads\"]", "tool_name": "roots_list"}
            ],
            "tools": [{"type": "function", "function": {"name": "files_list",
                "description": "Lists a folder.",
                "parameters": {"type": "object", "properties": {"path": {"type": "string"}}}}}],
            "options": {"num_ctx": 8192, "temperature": 0.5},
            "think": true
        })
    );
}

#[test]
fn minimal_chat_body_leaves_optional_fields_out() {
    let body = simple_request().to_body();
    assert_eq!(
        body,
        json!({"model": "qwen3:8b", "stream": true,
               "messages": [{"role": "user", "content": "hi"}]})
    );
}

#[test]
fn chat_handles_lines_split_across_reads() {
    let full = format!(
        "{}{}{}",
        content_line("Hel"),
        content_line("lo"),
        done_line()
    );
    let bytes = full.into_bytes();
    let server = MockServer::start(move |_| {
        // Cut into 7-byte pieces with a pause, so reads end mid-line.
        let mut pieces = Vec::new();
        for part in bytes.chunks(7) {
            pieces.push(Piece::Bytes(part.to_vec()));
            pieces.push(Piece::Wait(Duration::from_millis(2)));
        }
        Reply::Stream(pieces)
    });
    let chunks: Vec<ChatChunk> = collect(
        client(&server)
            .chat(&simple_request(), no_cancel(), ChatLimits::default())
            .unwrap(),
    )
    .into_iter()
    .map(Result::unwrap)
    .collect();
    assert_eq!(chunks.len(), 3);
    assert_eq!(chunks[0], ChatChunk::Content("Hel".into()));
    assert_eq!(chunks[1], ChatChunk::Content("lo".into()));
    assert!(matches!(chunks[2], ChatChunk::Done(_)));
}

#[test]
fn chat_with_a_missing_model_names_it() {
    let server =
        MockServer::start(|_| Reply::Json(404, r#"{"error":"model 'nope:1b' not found"}"#.into()));
    let request = ChatRequest {
        model: "nope:1b".into(),
        ..simple_request()
    };
    let error = client(&server)
        .chat(&request, no_cancel(), ChatLimits::default())
        .err()
        .unwrap();
    assert_eq!(error, OllamaError::ModelNotFound("nope:1b".into()));
}

#[test]
fn an_error_line_mid_stream_ends_the_stream() {
    let server = MockServer::start(|_| {
        Reply::Stream(vec![
            text(&content_line("Hi")),
            text("{\"error\":\"model runner has unexpectedly stopped\"}\n"),
            text(&done_line()),
        ])
    });
    let items = collect(
        client(&server)
            .chat(&simple_request(), no_cancel(), ChatLimits::default())
            .unwrap(),
    );
    assert_eq!(items.len(), 2);
    assert_eq!(items[0], Ok(ChatChunk::Content("Hi".into())));
    assert_eq!(
        items[1],
        Err(OllamaError::Server(
            "model runner has unexpectedly stopped".into()
        ))
    );
}

#[test]
fn a_stream_without_done_is_an_error() {
    let server = MockServer::start(|_| Reply::Stream(vec![text(&content_line("Hi"))]));
    let items = collect(
        client(&server)
            .chat(&simple_request(), no_cancel(), ChatLimits::default())
            .unwrap(),
    );
    assert_eq!(items.len(), 2);
    assert!(matches!(items[1], Err(OllamaError::BadResponse(_))));
}

#[test]
fn cancel_mid_stream_stops_promptly() {
    let server = MockServer::start(|_| {
        Reply::Stream(vec![
            text(&content_line("first")),
            Piece::Wait(Duration::from_secs(3)),
            text(&content_line("never")),
            text(&done_line()),
        ])
    });
    let cancel = no_cancel();
    let mut stream = client(&server)
        .chat(
            &simple_request(),
            Arc::clone(&cancel),
            ChatLimits::default(),
        )
        .unwrap();
    assert_eq!(stream.next(), Some(Ok(ChatChunk::Content("first".into()))));
    let flag = Arc::clone(&cancel);
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(150));
        flag.store(true, Ordering::Relaxed);
    });
    let started = Instant::now();
    assert_eq!(stream.next(), Some(Err(OllamaError::Cancelled)));
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(stream.next(), None);
}

#[test]
fn cancel_while_waiting_for_the_first_byte() {
    let server = MockServer::start(|_| {
        Reply::Delayed(
            Duration::from_secs(3),
            Box::new(Reply::Stream(vec![text(&done_line())])),
        )
    });
    let cancel = no_cancel();
    let flag = Arc::clone(&cancel);
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(150));
        flag.store(true, Ordering::Relaxed);
    });
    let started = Instant::now();
    let error = client(&server)
        .chat(&simple_request(), cancel, ChatLimits::default())
        .err()
        .unwrap();
    assert_eq!(error, OllamaError::Cancelled);
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[test]
fn idle_timeout_stops_a_silent_stream() {
    let server = MockServer::start(|_| {
        Reply::Stream(vec![
            text(&content_line("first")),
            Piece::Wait(Duration::from_secs(3)),
            text(&done_line()),
        ])
    });
    let limits = ChatLimits {
        overall: Duration::from_secs(60),
        first_chunk: Duration::from_secs(10),
        idle: Duration::from_millis(300),
    };
    let items = collect(
        client(&server)
            .chat(&simple_request(), no_cancel(), limits)
            .unwrap(),
    );
    assert_eq!(items.len(), 2);
    let error = items[1].clone().unwrap_err();
    assert_eq!(error, OllamaError::Idle(limits.idle));
    assert!(error.to_string().starts_with("Ollama sent nothing for"));
}

#[test]
fn idle_timeout_before_the_first_byte() {
    let server = MockServer::start(|_| {
        Reply::Delayed(
            Duration::from_secs(3),
            Box::new(Reply::Stream(vec![text(&done_line())])),
        )
    });
    let limits = ChatLimits {
        overall: Duration::from_secs(60),
        first_chunk: Duration::from_millis(300),
        idle: Duration::from_secs(10),
    };
    let error = client(&server)
        .chat(&simple_request(), no_cancel(), limits)
        .err()
        .unwrap();
    assert_eq!(error, OllamaError::Idle(limits.first_chunk));
}

#[test]
fn overall_timeout_stops_a_slow_stream() {
    let server = MockServer::start(|_| {
        let mut pieces = Vec::new();
        for _ in 0..30 {
            pieces.push(text(&content_line("x")));
            pieces.push(Piece::Wait(Duration::from_millis(100)));
        }
        pieces.push(text(&done_line()));
        Reply::Stream(pieces)
    });
    let limits = ChatLimits {
        overall: Duration::from_millis(500),
        first_chunk: Duration::from_secs(10),
        idle: Duration::from_secs(10),
    };
    let items = collect(
        client(&server)
            .chat(&simple_request(), no_cancel(), limits)
            .unwrap(),
    );
    assert_eq!(
        items.last().unwrap().clone().unwrap_err(),
        OllamaError::Timeout(limits.overall)
    );
    assert!(items.len() < 20);
}

#[test]
fn parse_line_tolerates_unknown_fields_and_odd_arguments() {
    assert_eq!(parse_line(b"").unwrap(), vec![]);
    assert_eq!(parse_line(b"  \r").unwrap(), vec![]);
    let chunks = parse_line(
        br#"{"future":1,"message":{"role":"assistant","content":"","images":null,
            "tool_calls":[{"function":{"name":"a","arguments":"{\"x\":1}"}},
                          {"function":{"name":"b"}},{"function":{"name":"","arguments":{}}},
                          {"other":true}]},"done":false}"#,
    )
    .unwrap();
    assert_eq!(
        chunks,
        vec![ChatChunk::ToolCalls(vec![
            ToolCall {
                name: "a".into(),
                arguments: json!({"x": 1}),
            },
            ToolCall {
                name: "b".into(),
                arguments: json!({}),
            },
        ])]
    );
    assert!(matches!(
        parse_line(b"not json"),
        Err(OllamaError::BadResponse(_))
    ));
}

// ---------- tool specs ----------

#[test]
fn every_registry_tool_converts_unchanged() {
    let store = Arc::new(AgentStore::open_in_memory().unwrap());
    let env = crate::tools::system::SystemChangeEnv::new(std::env::temp_dir());
    let specs = crate::default_registry(store, env).unwrap().specs();
    assert!(!specs.is_empty());
    let tools = tools_json(&specs);
    assert_eq!(tools.len(), specs.len());
    for (spec, tool) in specs.iter().zip(&tools) {
        assert_eq!(tool["type"], "function");
        let function = tool["function"].as_object().unwrap();
        assert_eq!(function.len(), 3, "{}", spec.name);
        assert_eq!(function["name"], spec.name.as_str());
        assert_eq!(function["description"], spec.description.as_str());
        assert_eq!(function["parameters"], spec.input_schema);
        assert_eq!(function["parameters"]["type"], "object", "{}", spec.name);
    }
}

// ---------- live ----------

/// Against the local Ollama: `cargo test -p core-agents runner::ollama::tests::live
/// -- --ignored --nocapture`. Model: `OLLAMA_LIVE_MODEL` or the 27B Qwen.
#[test]
#[ignore = "needs a running local Ollama with a tools model"]
fn live_local_ollama() {
    let model = std::env::var("OLLAMA_LIVE_MODEL")
        .unwrap_or_else(|_| "huihui_ai/Qwen3.8-abliterated:27b".into());
    let client = OllamaClient::new(DEFAULT_ADDRESS, false).unwrap();
    let models = client.list_models().unwrap();
    println!(
        "models: {:?}",
        models.iter().map(|m| &m.name).collect::<Vec<_>>()
    );
    assert!(models.iter().any(|m| m.name == model));
    let details = client.show(&model).unwrap();
    println!(
        "show: capabilities {:?}, context {:?}, template {}",
        details.capabilities, details.context_length, details.has_template
    );
    assert!(details.supports_tools());
    let tool_models = client.tool_models().unwrap();
    println!("tool models: {}", tool_models.len());

    let request = ChatRequest {
        model: model.clone(),
        messages: vec![ChatMessage::user("Reply with the single word: ok")],
        options: ChatOptions {
            num_ctx: Some(2048),
            temperature: Some(0.0),
        },
        think: Some(false),
        ..ChatRequest::default()
    };
    let started = Instant::now();
    let mut reply = String::new();
    let mut done = None;
    for chunk in client
        .chat(&request, no_cancel(), ChatLimits::default())
        .unwrap()
    {
        match chunk.unwrap() {
            ChatChunk::Content(text) => reply.push_str(&text),
            ChatChunk::Done(info) => done = Some(info),
            _ => {}
        }
    }
    println!(
        "chat: {reply:?} in {:?}, done {:?}",
        started.elapsed(),
        done
    );
    assert!(done.is_some());
    assert!(!reply.trim().is_empty());
}
