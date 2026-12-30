// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! The MCP protocol side: `tools/list` and `tools/call` over the engine's
//! registry, and nothing else beyond the protocol basics.
//!
//! A call runs [`Engine::call_tool`] on a blocking thread with the caller's
//! source, wait mode and policy snapshot. Its cancel flag is set when the
//! client disconnects, sends `notifications/cancelled`, the server shuts
//! down, or its token is revoked (checked every 250 ms while it runs). While a change waits for the user, the engine's progress ticks
//! (every 15 s, ADR-005) become `notifications/progress` when the client
//! sent a progress token.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    ListToolsResult, PaginatedRequestParams, ProgressNotificationParam, ServerCapabilities,
    ServerConfig, Tool, ToolAnnotations,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler};
use serde_json::{Map, Value};

use super::PolicySource;
use super::http::Caller;
use crate::engine::{CallOutcome, Engine};
use crate::error::ToolError;
use crate::store::PlanState;
use crate::tool::{Tier, ToolCtx, ToolSpec};

/// How often a call in flight checks that its token is still valid.
const REVOKE_POLL: Duration = Duration::from_millis(250);

/// Added to the description of every Change and Command tool.
pub const CHANGE_SUFFIX: &str =
    "Changes need the user's approval in the app; the call waits for the decision.";

/// What the server tells clients about itself.
const INSTRUCTIONS: &str = "Tools of Windows All-in-One Utility. Read tools answer at once. \
Change and command tools only propose a plan: the user allows or denies it in the app, and \
the call waits for that decision (or returns a plan id to check with plan_status). \
Paths must be inside the folders roots_list shows.";

/// The MCP annotations for a tool of `spec` (hints for the client).
pub fn annotations_for(spec: &ToolSpec) -> ToolAnnotations {
    let annotations = ToolAnnotations::with_title(spec.title.clone());
    let annotations = match spec.tier {
        Tier::Read => annotations.read_only(true),
        Tier::Change => annotations
            .read_only(false)
            .destructive(true)
            .idempotent(false),
        Tier::Command => annotations
            .read_only(false)
            .destructive(true)
            .idempotent(false)
            .open_world(true),
    };
    match (spec.tier, spec.network) {
        (Tier::Command, _) | (_, true) => annotations.open_world(true),
        _ => annotations.open_world(false),
    }
}

/// The MCP form of `spec`.
fn tool_for(spec: &ToolSpec) -> Tool {
    let schema = match &spec.input_schema {
        Value::Object(map) => map.clone(),
        _ => {
            let mut map = Map::new();
            map.insert("type".into(), Value::String("object".into()));
            map
        }
    };
    let description = match spec.tier {
        Tier::Read => spec.description.clone(),
        Tier::Change | Tier::Command => format!("{} {CHANGE_SUFFIX}", spec.description),
    };
    Tool::new(spec.name.clone(), description, Arc::new(schema))
        .with_title(spec.title.clone())
        .with_annotations(annotations_for(spec))
}

/// The protocol handler; one per session, cheap to clone.
#[derive(Clone)]
pub(crate) struct McpHandler {
    engine: Arc<Engine>,
    policy: Arc<dyn PolicySource>,
}

impl McpHandler {
    pub(crate) fn new(engine: Arc<Engine>, policy: Arc<dyn PolicySource>) -> Self {
        Self { engine, policy }
    }
}

/// The caller the guards attached to this request.
fn caller(ctx: &RequestContext<RoleServer>) -> Result<Caller, ErrorData> {
    ctx.extensions
        .get::<axum::http::request::Parts>()
        .and_then(|parts| parts.extensions.get::<Caller>())
        .cloned()
        .ok_or_else(|| ErrorData::invalid_request("The request is not authorised.", None))
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// `structuredContent` must be an object.
fn as_object(value: Value) -> Value {
    match value {
        Value::Object(_) => value,
        other => serde_json::json!({ "result": other }),
    }
}

/// The MCP result of a finished call.
pub(crate) fn call_result(outcome: Result<CallOutcome, ToolError>) -> CallToolResult {
    match outcome {
        Ok(CallOutcome::Done(done)) => {
            let mut result = CallToolResult::success(vec![ContentBlock::text(done.summary)]);
            result.structured_content = Some(as_object(done.data));
            result
        }
        Ok(CallOutcome::Plan(plan)) => {
            let failed = plan.state == PlanState::Failed;
            let content = vec![ContentBlock::text(plan.summary.clone())];
            let mut result = if failed {
                CallToolResult::error(content)
            } else {
                CallToolResult::success(content)
            };
            result.structured_content = serde_json::to_value(&plan).ok().map(as_object);
            result
        }
        // A readable sentence, never a debug string.
        Err(error) => CallToolResult::error(vec![ContentBlock::text(error.to_string())]),
    }
}

impl ServerHandler for McpHandler {
    fn get_info(&self) -> ServerConfig {
        let mut info = ServerConfig::new(ServerCapabilities::builder().enable_tools().build());
        info.server_info =
            Implementation::new("windows-all-in-one-utility", env!("CARGO_PKG_VERSION"));
        info.instructions = Some(INSTRUCTIONS.into());
        info
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        caller(&ctx)?;
        let tools = self
            .engine
            .registry()
            .specs()
            .iter()
            .map(tool_for)
            .collect();
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let caller = caller(&ctx)?;
        let name = request.name.to_string();
        let args = Value::Object(request.arguments.unwrap_or_default());
        let source = caller.session.source.clone();
        let actor = source.actor();
        let mut tool_ctx = ToolCtx::new(source.clone(), self.policy.snapshot(&source), now_ms());
        // One flag for every way the call can be stopped.
        tool_ctx.cancel = caller.cancel.clone();

        let finished = tokio_util::sync::CancellationToken::new();
        let cancel = caller.cancel.clone();
        let stopped = ctx.ct.clone();
        let watch_done = finished.clone();
        let token = caller.token.clone();
        tokio::spawn(async move {
            let mut poll = tokio::time::interval(REVOKE_POLL);
            loop {
                tokio::select! {
                    _ = stopped.cancelled() => {
                        cancel.store(true, Ordering::SeqCst);
                        break;
                    }
                    _ = watch_done.cancelled() => break,
                    // A revoked token cancels its calls in flight; a waiting
                    // change is then denied (ADR-002 "As built").
                    _ = poll.tick() => if token.revoked() {
                        cancel.store(true, Ordering::SeqCst);
                        break;
                    }
                }
            }
        });
        let _finished = finished.drop_guard();

        let (ticks, mut ticked) = tokio::sync::mpsc::unbounded_channel::<Duration>();
        if let Some(token) = ctx.meta.get_progress_token() {
            let peer = ctx.peer.clone();
            tokio::spawn(async move {
                while let Some(waited) = ticked.recv().await {
                    let note = ProgressNotificationParam::new(token.clone(), waited.as_secs_f64())
                        .with_message("Waiting for the user to allow or deny the plan in the app.");
                    if peer.notify_progress(note).await.is_err() {
                        break;
                    }
                }
            });
        }

        let engine = self.engine.clone();
        let mode = caller.session.mode;
        let tool = name.clone();
        let outcome = tokio::task::spawn_blocking(move || {
            engine.call_tool(&tool_ctx, &tool, args, mode, &mut |waited| {
                let _ = ticks.send(waited);
            })
        })
        .await
        .unwrap_or_else(|_| {
            Err(ToolError::Failed(
                "The tool stopped unexpectedly; nothing more is known.".into(),
            ))
        });

        // Tool name, caller and outcome only: no arguments, no tokens.
        let label = match &outcome {
            Ok(CallOutcome::Done(_)) => "done".to_string(),
            Ok(CallOutcome::Plan(plan)) => format!("plan {}", plan.state),
            Err(_) => "error".to_string(),
        };
        tracing::info!(tool = %name, source = %actor, outcome = %label, "MCP tool call");
        Ok(call_result(outcome).into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(tier: Tier, network: bool) -> ToolSpec {
        ToolSpec {
            name: "t".into(),
            title: "T".into(),
            description: "Does t.".into(),
            input_schema: serde_json::json!({ "type": "object" }),
            tier,
            needs_admin: false,
            network,
        }
    }

    #[test]
    fn annotations_follow_the_tier() {
        let read = annotations_for(&spec(Tier::Read, false));
        assert_eq!(read.read_only_hint, Some(true));
        assert_eq!(read.open_world_hint, Some(false));
        let change = annotations_for(&spec(Tier::Change, false));
        assert_eq!(change.destructive_hint, Some(true));
        assert_eq!(change.idempotent_hint, Some(false));
        assert_eq!(change.open_world_hint, Some(false));
        let command = annotations_for(&spec(Tier::Command, false));
        assert_eq!(command.destructive_hint, Some(true));
        assert_eq!(command.open_world_hint, Some(true));
        let network = annotations_for(&spec(Tier::Read, true));
        assert_eq!(network.open_world_hint, Some(true));
    }

    #[test]
    fn change_tools_say_they_wait_for_approval() {
        assert_eq!(
            tool_for(&spec(Tier::Change, false)).description.as_deref(),
            Some(format!("Does t. {CHANGE_SUFFIX}").as_str())
        );
        assert_eq!(
            tool_for(&spec(Tier::Read, false)).description.as_deref(),
            Some("Does t.")
        );
    }
}
