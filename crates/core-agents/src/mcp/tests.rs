// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! End-to-end tests of the MCP server over real HTTP on a free loopback
//! port, with a minimal JSON-RPC client, fake tools that write only to a
//! fresh temp folder, and the in-memory store.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use reqwest::StatusCode;
use serde_json::{Value, json};

use super::*;
use crate::approval::{QueueTiming, RUN_STOPPED, WaitMode};
use crate::engine::{ApproveOutcome, EngineParts, USER_ACTOR};
use crate::error::ToolError;
use crate::plan::{PlanDraft, Step, Undoable};
use crate::policy::PathPolicy;
use crate::registry::ToolRegistry;
use crate::step::StepHandler;
use crate::store::{AgentStore, PlanState};
use crate::tool::Source;
use crate::tool::{Risk, Tier, Tool, ToolCtx, ToolOutcome, ToolResult, ToolSpec};

const PROTOCOL: &str = "2025-06-18";

/// A fresh folder under the system temp dir, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let dir =
            std::env::temp_dir().join(format!("core-agents-mcp-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `test.write`: creates `path`.
struct WriteStep;

impl StepHandler for WriteStep {
    fn kind(&self) -> &'static str {
        "test.write"
    }
    fn needs_admin(&self, _step: &Step) -> bool {
        false
    }
    fn run(&self, _ctx: &ToolCtx, step: &Step) -> Result<Value, ToolError> {
        let path = PathBuf::from(step.params["path"].as_str().unwrap_or_default());
        std::fs::write(&path, "x").map_err(|e| ToolError::io(&path, &e))?;
        Ok(json!({ "path": path }))
    }
    fn undo(&self, _ctx: &ToolCtx, _step: &Step, _journal: &Value) -> Result<(), ToolError> {
        Ok(())
    }
}

/// `test_write`: a Change tool planning one `test.write` step for `path`.
struct WriteTool(ToolSpec);

impl Tool for WriteTool {
    fn spec(&self) -> &ToolSpec {
        &self.0
    }
    fn call(&self, _ctx: &ToolCtx, args: Value) -> Result<ToolOutcome, ToolError> {
        // "Nothing to do" (ADR-005a): an answer, no plan.
        if args["nothing"] == true {
            return Ok(ToolOutcome::Done(ToolResult {
                summary: "Nothing to write.".into(),
                data: json!({ "nothingToDo": true }),
            }));
        }
        let path = args["path"]
            .as_str()
            .ok_or_else(|| ToolError::InvalidArgs("path is required.".into()))?;
        Ok(ToolOutcome::Plan(PlanDraft {
            summary: "Write one file".into(),
            steps: vec![Step {
                index: 0,
                kind: "test.write".into(),
                params: json!({ "path": path }),
                describe: "Write the file".into(),
                risk: Risk::Medium,
                undoable: true,
            }],
            fingerprints: vec![],
            needs_admin: false,
            undoable: Undoable::Yes,
        }))
    }
}

/// `test_echo`: a Read tool.
struct EchoTool(ToolSpec);

impl Tool for EchoTool {
    fn spec(&self) -> &ToolSpec {
        &self.0
    }
    fn call(&self, _ctx: &ToolCtx, _args: Value) -> Result<ToolOutcome, ToolError> {
        Ok(ToolOutcome::Done(ToolResult {
            summary: "Echo.".into(),
            data: json!({ "echo": true }),
        }))
    }
}

fn spec(name: &str, tier: Tier, network: bool) -> ToolSpec {
    ToolSpec {
        name: name.into(),
        title: name.into(),
        description: format!("The {name} tool."),
        input_schema: json!({ "type": "object" }),
        tier,
        needs_admin: false,
        network,
    }
}

const QUEUE: &str = "queue-token-0123456789";
const SHORT: &str = "short-token-0123456789";
const LONG: &str = "long-token-0123456789";

struct Server {
    running: Option<RunningServer>,
    engine: Arc<Engine>,
    tokens: Arc<TokenTable>,
    url: String,
    port: u16,
    dir: TempDir,
    http: reqwest::Client,
}

fn session(client: &str, mode: WaitMode) -> Session {
    Session {
        source: Source::External {
            client: client.into(),
        },
        mode,
    }
}

async fn server() -> Server {
    let store = Arc::new(AgentStore::open_in_memory().unwrap());
    let mut registry = ToolRegistry::new();
    registry.register_step(Arc::new(WriteStep)).unwrap();
    registry
        .register_tool(Arc::new(WriteTool(spec("test_write", Tier::Change, false))))
        .unwrap();
    registry
        .register_tool(Arc::new(EchoTool(spec("test_echo", Tier::Read, true))))
        .unwrap();
    crate::tools::engine::register(&mut registry, store.clone()).unwrap();
    let policy = Arc::new(PathPolicy::default());
    let mut parts = EngineParts::new(Arc::new(registry), store, policy.clone());
    parts.timing = QueueTiming {
        progress_every: Duration::from_millis(40),
        cancel_poll: Duration::from_millis(5),
    };
    let engine = Arc::new(Engine::new(parts));
    let tokens = Arc::new(TokenTable::new());
    tokens.insert(QUEUE, session("queue", WaitMode::Queue));
    tokens.insert(
        SHORT,
        session(
            "short",
            WaitMode::Interactive {
                wait: Duration::from_millis(150),
            },
        ),
    );
    tokens.insert(
        LONG,
        session(
            "long",
            WaitMode::Interactive {
                wait: Duration::from_secs(20),
            },
        ),
    );
    let running = McpServer::start(
        McpConfig { port: 0 },
        engine.clone(),
        tokens.clone(),
        Arc::new(FixedPolicy(policy)),
    )
    .await
    .unwrap();
    Server {
        url: running.url(),
        port: running.addr().port(),
        running: Some(running),
        engine,
        tokens,
        dir: TempDir::new(),
        http: reqwest::Client::new(),
    }
}

/// Every JSON-RPC message in a JSON or SSE response body.
fn messages(body: &str) -> Vec<Value> {
    if let Ok(single) = serde_json::from_str::<Value>(body) {
        return vec![single];
    }
    body.lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .filter_map(|data| serde_json::from_str(data.trim()).ok())
        .collect()
}

/// An MCP client session: one token, one `Mcp-Session-Id`.
struct Client<'a> {
    server: &'a Server,
    token: &'static str,
    session: Option<String>,
    next: u64,
}

impl<'a> Client<'a> {
    fn request(&self, body: &Value) -> reqwest::RequestBuilder {
        let mut request = self
            .server
            .http
            .post(&self.server.url)
            .bearer_auth(self.token)
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", PROTOCOL)
            .json(body);
        if let Some(id) = &self.session {
            request = request.header("Mcp-Session-Id", id);
        }
        request
    }

    async fn connect(server: &'a Server, token: &'static str) -> Client<'a> {
        let mut client = Client {
            server,
            token,
            session: None,
            next: 1,
        };
        let init = json!({
            "jsonrpc": "2.0", "id": 0, "method": "initialize",
            "params": { "protocolVersion": PROTOCOL, "capabilities": {},
                        "clientInfo": { "name": "test-client", "version": "1" } }
        });
        let response = client.request(&init).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        client.session = response
            .headers()
            .get("mcp-session-id")
            .map(|v| v.to_str().unwrap().to_string());
        let body = response.text().await.unwrap();
        let reply = messages(&body).into_iter().find(|m| m["id"] == 0).unwrap();
        assert!(
            reply["result"]["capabilities"]["tools"].is_object(),
            "{reply}"
        );
        let initialized = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
        let status = client.request(&initialized).send().await.unwrap().status();
        assert!(status.is_success(), "{status}");
        client
    }

    /// Sends `method` and returns every message of the reply stream.
    async fn call_all(&mut self, method: &str, params: Value) -> (Value, Vec<Value>) {
        let id = self.next;
        self.next += 1;
        let body = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let response = self.request(&body).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{method}");
        let all = messages(&response.text().await.unwrap());
        let reply = all
            .iter()
            .find(|m| m["id"] == id)
            .cloned()
            .unwrap_or_else(|| panic!("no reply to {method}: {all:?}"));
        (reply, all)
    }

    async fn call(&mut self, method: &str, params: Value) -> Value {
        self.call_all(method, params).await.0
    }

    async fn tool(&mut self, name: &str, arguments: Value) -> Value {
        let reply = self
            .call(
                "tools/call",
                json!({ "name": name, "arguments": arguments }),
            )
            .await;
        reply["result"].clone()
    }
}

impl Server {
    /// A raw POST with the given headers (for the guard tests).
    async fn raw(&self, headers: &[(&str, &str)], body: String) -> StatusCode {
        let mut request = self
            .http
            .post(&self.url)
            .header("Accept", "application/json, text/event-stream")
            .body(body);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        request.send().await.unwrap().status()
    }

    async fn wait_for_pending(&self) -> crate::store::PlanRecord {
        for _ in 0..400 {
            if let Some(plan) = self.engine.pending().unwrap().plans.into_iter().next() {
                return plan;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("no plan became pending");
    }

    async fn approve_in_background(&self, plan: &crate::store::PlanRecord) -> ApproveOutcome {
        let engine = self.engine.clone();
        let (id, hash) = (plan.plan.id.clone(), plan.plan.hash.clone());
        tokio::task::spawn_blocking(move || engine.approve(&id, &hash, USER_ACTOR).unwrap())
            .await
            .unwrap()
    }

    fn file(&self, name: &str) -> PathBuf {
        self.dir.0.join(name)
    }

    async fn stop(mut self) {
        if let Some(running) = self.running.take() {
            running.shutdown().await;
        }
    }
}

const PING: &str = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;

#[tokio::test(flavor = "multi_thread")]
async fn binds_loopback_only_and_moves_past_a_taken_port() {
    let s = server().await;
    let addr = s.running.as_ref().unwrap().addr();
    assert_eq!(addr.ip(), std::net::IpAddr::from([127, 0, 0, 1]));
    assert_ne!(addr.port(), 0);

    // A taken port: the server takes one of the next ones and says which.
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let busy = taken.local_addr().unwrap().port();
    let next = McpServer::start(
        McpConfig { port: busy },
        s.engine.clone(),
        s.tokens.clone(),
        Arc::new(FixedPolicy(Arc::new(PathPolicy::default()))),
    )
    .await
    .unwrap();
    let port = next.addr().port();
    assert!(
        port > busy && port <= busy.saturating_add(PORT_ATTEMPTS),
        "{port}"
    );
    assert!(next.addr().ip().is_loopback());
    next.shutdown().await;
    drop(taken);
    s.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn lists_tools_with_annotations_and_the_approval_note() {
    let s = server().await;
    let mut c = Client::connect(&s, QUEUE).await;
    let reply = c.call("tools/list", json!({})).await;
    let tools = reply["result"]["tools"].as_array().unwrap().clone();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        [
            "history_recent",
            "plan_status",
            "roots_list",
            "test_echo",
            "test_write"
        ]
    );
    let by_name = |n: &str| tools.iter().find(|t| t["name"] == n).unwrap().clone();
    let write = by_name("test_write");
    assert_eq!(write["annotations"]["destructiveHint"], true);
    assert_eq!(write["annotations"]["idempotentHint"], false);
    assert!(
        write["description"]
            .as_str()
            .unwrap()
            .ends_with(CHANGE_SUFFIX)
    );
    assert_eq!(write["inputSchema"]["type"], "object");
    let echo = by_name("test_echo");
    assert_eq!(echo["annotations"]["readOnlyHint"], true);
    assert_eq!(echo["annotations"]["openWorldHint"], true);
    assert_eq!(echo["description"], "The test_echo tool.");
    // Nothing that decides or reverses plans.
    for name in names {
        for word in ["approve", "allow", "deny", "undo", "decide"] {
            assert!(!name.contains(word), "{name}");
        }
    }
    s.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_read_tool_answers_with_text_and_structured_content() {
    let s = server().await;
    let mut c = Client::connect(&s, QUEUE).await;
    let result = c.tool("test_echo", json!({})).await;
    assert_eq!(result["content"][0]["type"], "text");
    assert_eq!(result["content"][0]["text"], "Echo.");
    assert_eq!(result["structuredContent"], json!({ "echo": true }));
    assert_ne!(result["isError"], true);
    let roots = c.tool("roots_list", json!({})).await;
    assert_eq!(roots["structuredContent"], json!({ "roots": [] }));
    // A tool error is a result with isError, as a sentence.
    let bad = c.tool("test_write", json!({})).await;
    assert_eq!(bad["isError"], true);
    assert_eq!(
        bad["content"][0]["text"],
        "The arguments are not valid: path is required."
    );
    let missing = c.tool("approve_plan", json!({})).await;
    assert_eq!(missing["isError"], true);
    s.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_in_queue_mode_returns_at_once_with_its_plan_id() {
    let s = server().await;
    let mut c = Client::connect(&s, QUEUE).await;
    let path = s.file("a.txt");
    let result = c.tool("test_write", json!({ "path": path })).await;
    let outcome = &result["structuredContent"];
    assert_eq!(outcome["state"], "pending");
    let plan_id = outcome["planId"].as_str().unwrap().to_string();
    assert!(
        result["content"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("Queued as plan")
    );
    assert!(!path.exists());
    // The agent can follow it with plan_status.
    let status = c.tool("plan_status", json!({ "planId": plan_id })).await;
    assert_eq!(status["structuredContent"]["state"], "pending");
    s.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_short_wait_leaves_the_plan_pending_and_a_later_approval_runs_it() {
    let s = server().await;
    let mut c = Client::connect(&s, SHORT).await;
    let path = s.file("b.txt");
    let result = c.tool("test_write", json!({ "path": path })).await;
    assert_eq!(result["structuredContent"]["state"], "pending");
    assert!(
        result["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("plan_status")
    );
    let plan = s.wait_for_pending().await;
    let outcome = s.approve_in_background(&plan).await;
    assert!(matches!(outcome, ApproveOutcome::Executed(ref r) if r.state == PlanState::Done));
    assert!(path.exists());
    s.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_waiting_call_reports_progress_and_returns_the_executed_result() {
    let s = server().await;
    let path = s.file("c.txt");
    let (reply, all) = {
        let mut c = Client::connect(&s, LONG).await;
        let call = c.call_all(
            "tools/call",
            json!({ "name": "test_write", "arguments": { "path": path },
                    "_meta": { "progressToken": "tok-1" } }),
        );
        let approve = async {
            let plan = s.wait_for_pending().await;
            // Let a few progress ticks go out first.
            tokio::time::sleep(Duration::from_millis(200)).await;
            s.approve_in_background(&plan).await
        };
        let ((reply, all), approved) = tokio::join!(call, approve);
        assert!(matches!(approved, ApproveOutcome::HandedToWaiter(_)));
        (reply, all)
    };
    let result = &reply["result"];
    assert_eq!(result["structuredContent"]["state"], "done", "{result}");
    assert_eq!(result["structuredContent"]["steps"][0]["status"], "done");
    assert!(path.exists());
    let progress: Vec<&Value> = all
        .iter()
        .filter(|m| m["method"] == "notifications/progress")
        .collect();
    assert!(progress.len() >= 2, "{all:?}");
    assert!(
        progress
            .iter()
            .all(|m| m["params"]["progressToken"] == "tok-1")
    );
    s.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn tokens_are_required_and_revocable() {
    let s = server().await;
    let json = ("Content-Type", "application/json");
    assert_eq!(s.raw(&[json], PING.into()).await, StatusCode::UNAUTHORIZED);
    let wrong = "Bearer queue-token-0123456788";
    assert_eq!(
        s.raw(&[json, ("Authorization", wrong)], PING.into()).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        s.raw(&[json, ("Authorization", "Basic abc")], PING.into())
            .await,
        StatusCode::UNAUTHORIZED
    );

    let mut c = Client::connect(&s, SHORT).await;
    assert!(c.call("ping", json!({})).await["result"].is_object());
    assert!(s.tokens.revoke(SHORT));
    let id_body = json!({ "jsonrpc": "2.0", "id": 9, "method": "ping" });
    let status = c.request(&id_body).send().await.unwrap().status();
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    s.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn foreign_origins_and_hosts_are_refused() {
    let s = server().await;
    let auth = format!("Bearer {QUEUE}");
    let json = ("Content-Type", "application/json");
    let base = [json, ("Authorization", auth.as_str())];
    let with = |extra: (&'static str, String)| {
        let mut headers: Vec<(&str, String)> =
            base.iter().map(|(k, v)| (*k, v.to_string())).collect();
        headers.push(extra);
        headers
    };
    for (name, value) in [
        ("Origin", "http://evil.example".to_string()),
        ("Origin", format!("https://127.0.0.1:{}", s.port)),
        ("Origin", format!("http://127.0.0.1:{}", s.port + 1)),
        ("Host", format!("evil.example:{}", s.port)),
        ("Host", "127.0.0.1".to_string()),
    ] {
        let headers = with((name, value.clone()));
        let refs: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (*k, v.as_str())).collect();
        assert_eq!(
            s.raw(&refs, PING.into()).await,
            StatusCode::FORBIDDEN,
            "{name}: {value}"
        );
    }
    // The allowed origin passes the guard (and gets a protocol answer).
    let ok = with(("Origin", format!("http://localhost:{}", s.port)));
    let refs: Vec<(&str, &str)> = ok.iter().map(|(k, v)| (*k, v.as_str())).collect();
    assert_ne!(s.raw(&refs, PING.into()).await, StatusCode::FORBIDDEN);
    s.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn large_or_non_json_bodies_are_refused() {
    let s = server().await;
    let auth = format!("Bearer {QUEUE}");
    // Raw HTTP, so the answer is read even though the server never reads the
    // body (a client still writing it could see the connection reset).
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", s.port))
        .await
        .unwrap();
    let head = format!(
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: {auth}\r\n\
         Content-Type: application/json\r\nAccept: application/json, text/event-stream\r\n\
         Content-Length: {}\r\n\r\n{{",
        s.port,
        MAX_BODY_BYTES + 1
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    let mut reply = vec![0u8; 64];
    let read = stream.read(&mut reply).await.unwrap();
    let status_line = String::from_utf8_lossy(&reply[..read]).to_string();
    assert!(status_line.starts_with("HTTP/1.1 413"), "{status_line}");
    let status = s
        .raw(
            &[("Content-Type", "text/plain"), ("Authorization", &auth)],
            PING.into(),
        )
        .await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    s.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_that_disconnects_cancels_its_wait_and_the_plan_is_denied() {
    let s = server().await;
    let c = Client::connect(&s, LONG).await;
    let body = json!({
        "jsonrpc": "2.0", "id": 5, "method": "tools/call",
        "params": { "name": "test_write", "arguments": { "path": s.file("d.txt") },
                    "_meta": { "progressToken": 7 } }
    });
    let request = c.request(&body);
    let call = tokio::spawn(async move {
        let response = request.send().await.unwrap();
        // Read a little of the stream, then hang up.
        let _ = response.bytes().await;
    });
    let plan = s.wait_for_pending().await;
    call.abort();
    let _ = call.await;
    let mut state = PlanState::Pending;
    for _ in 0..300 {
        state = s
            .engine
            .store()
            .get_plan(&plan.plan.id)
            .unwrap()
            .unwrap()
            .state;
        if state != PlanState::Pending {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(state, PlanState::Denied);
    let record = s.engine.store().get_plan(&plan.plan.id).unwrap().unwrap();
    assert_eq!(record.result, Some(json!({ "reason": RUN_STOPPED })));
    assert!(!s.file("d.txt").exists());
    s.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_mcp_endpoint_and_protocol_basics_are_served() {
    let s = server().await;
    // HTTP: every other path is 404, whatever the method.
    let base = format!("http://127.0.0.1:{}", s.port);
    let mut served = Vec::new();
    for path in [
        "/",
        "/mcp",
        "/mcp/",
        "/approve",
        "/mcp/approve",
        "/plans",
        "/api",
        "/undo",
    ] {
        for method in ["GET", "POST", "PUT", "PATCH", "DELETE"] {
            let status = s
                .http
                .request(method.parse().unwrap(), format!("{base}{path}"))
                .bearer_auth(QUEUE)
                .header("Content-Type", "application/json")
                .header("Accept", "application/json, text/event-stream")
                .body(PING)
                .send()
                .await
                .unwrap()
                .status();
            if status != StatusCode::NOT_FOUND && status != StatusCode::METHOD_NOT_ALLOWED {
                served.push(format!("{method} {path}"));
            }
        }
    }
    // GET (event stream) and DELETE (end session) are part of Streamable
    // HTTP; without a session they are refused, but the route exists.
    assert_eq!(served, ["GET /mcp", "POST /mcp", "DELETE /mcp"]);

    // JSON-RPC: only the protocol basics and the two tool methods answer.
    let mut c = Client::connect(&s, QUEUE).await;
    let mut answered = Vec::new();
    for method in [
        "ping",
        "tools/list",
        "tools/call",
        "approve",
        "deny",
        "undo",
        "plans/approve",
        "plan/approve",
        "plans/list",
        "resources/list",
        "resources/read",
        "resources/templates/list",
        "prompts/list",
        "prompts/get",
        "completion/complete",
        "logging/setLevel",
        "tasks/list",
        "tasks/get",
        "sampling/createMessage",
        "roots/list",
        "elicitation/create",
    ] {
        let params = if method == "tools/call" {
            json!({ "name": "test_echo", "arguments": {} })
        } else {
            json!({})
        };
        let reply = c.call(method, params).await;
        if reply.get("result").is_some() {
            answered.push(method);
        } else {
            assert!(reply["error"]["code"].is_i64(), "{method}: {reply}");
        }
    }
    assert_eq!(answered, ["ping", "tools/list", "tools/call"]);
    s.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_tool_with_nothing_to_do_answers_without_a_plan() {
    let s = server().await;
    let mut c = Client::connect(&s, LONG).await;
    let result = c.tool("test_write", json!({ "nothing": true })).await;
    assert_ne!(result["isError"], true, "{result}");
    assert_eq!(result["content"][0]["text"], "Nothing to write.");
    assert_eq!(result["structuredContent"], json!({ "nothingToDo": true }));
    assert!(s.engine.pending().unwrap().plans.is_empty());
    let history = c.tool("history_recent", json!({})).await;
    assert_eq!(history["structuredContent"]["plans"], json!([]));
    s.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn revoking_a_token_cancels_its_waiting_call_and_denies_the_plan() {
    let s = server().await;
    let c = Client::connect(&s, LONG).await;
    let body = json!({
        "jsonrpc": "2.0", "id": 21, "method": "tools/call",
        "params": { "name": "test_write", "arguments": { "path": s.file("r.txt") } }
    });
    let request = c.request(&body);
    let call = tokio::spawn(async move {
        let response = request.send().await.unwrap();
        response.text().await.unwrap_or_default()
    });
    let plan = s.wait_for_pending().await;
    let started = std::time::Instant::now();
    assert!(s.tokens.revoke(LONG));
    // The call returns long before its 20 s wait is up.
    let body = tokio::time::timeout(Duration::from_secs(5), call)
        .await
        .expect("the call ended after the token was revoked")
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
    let reply = messages(&body).into_iter().find(|m| m["id"] == 21).unwrap();
    let outcome = &reply["result"]["structuredContent"];
    assert_eq!(outcome["state"], "denied", "{reply}");
    let record = s.engine.store().get_plan(&plan.plan.id).unwrap().unwrap();
    assert_eq!(record.state, PlanState::Denied);
    assert_eq!(record.result, Some(json!({ "reason": RUN_STOPPED })));
    assert!(!s.file("r.txt").exists());
    s.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn history_recent_shows_only_the_callers_plans() {
    let s = server().await;
    let mut queue = Client::connect(&s, QUEUE).await;
    let mine = queue
        .tool("test_write", json!({ "path": s.file("q.txt") }))
        .await;
    let plan_id = mine["structuredContent"]["planId"].clone();
    // A plan of another caller, made directly through the engine.
    let other = crate::tool::ToolCtx::new(
        Source::External {
            client: "other".into(),
        },
        Arc::new(PathPolicy::default()),
        0,
    );
    s.engine
        .call_tool(
            &other,
            "test_write",
            json!({ "path": s.file("o.txt") }),
            WaitMode::Queue,
            &mut |_| {},
        )
        .unwrap();
    let history = queue.tool("history_recent", json!({})).await;
    let plans = history["structuredContent"]["plans"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(plans.len(), 1, "{plans:?}");
    assert_eq!(plans[0]["planId"], plan_id);
    let mut short = Client::connect(&s, SHORT).await;
    let theirs = short.tool("history_recent", json!({})).await;
    assert_eq!(theirs["structuredContent"]["plans"], json!([]));
    s.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_notification_stops_a_waiting_call() {
    let s = server().await;
    let c = Client::connect(&s, LONG).await;
    let body = json!({
        "jsonrpc": "2.0", "id": 11, "method": "tools/call",
        "params": { "name": "test_write", "arguments": { "path": s.file("e.txt") } }
    });
    let request = c.request(&body);
    let call = tokio::spawn(async move {
        let response = request.send().await.unwrap();
        let _ = response.text().await;
    });
    let plan = s.wait_for_pending().await;
    let cancelled = json!({
        "jsonrpc": "2.0", "method": "notifications/cancelled",
        "params": { "requestId": 11, "reason": "The user pressed Esc." }
    });
    let status = c.request(&cancelled).send().await.unwrap().status();
    assert!(status.is_success(), "{status}");
    let mut state = PlanState::Pending;
    for _ in 0..300 {
        state = s
            .engine
            .store()
            .get_plan(&plan.plan.id)
            .unwrap()
            .unwrap()
            .state;
        if state != PlanState::Pending {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(state, PlanState::Denied);
    assert!(!s.file("e.txt").exists());
    call.abort();
    s.stop().await;
}
