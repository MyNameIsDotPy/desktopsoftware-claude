// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! The Ollama tool loop (ADR-015, task T3.2).
//!
//! System prompt + the user's request -> `/api/chat` with every registry
//! tool -> for each tool call the model makes: run it through the **same
//! engine** as every other caller ([`Engine::call_tool`], source
//! `Run { run_id, runner: Ollama }`, interactive wait), feed the answer back
//! as a `tool` message -> ask again, until the model answers without tool
//! calls.
//!
//! - **What the model sees of a tool call** is what an MCP client gets: the
//!   summary text and the structured content (see [`ToolAnswer`]), cut to
//!   [`TOOL_RESULT_MAX`] bytes with a note.
//! - **At most [`LoopSettings::max_steps`] tool calls** (30) per run; then
//!   the run stops with a readable reason.
//! - **Context trimming:** before each request, when the estimated tokens
//!   pass 80 % of the context window, the oldest tool outputs are replaced
//!   with [`TRIMMED`]. The system prompt, the user's request and the newest
//!   round of tool outputs are never trimmed.
//! - **Cancel** at any point: the HTTP stream stops, and a change waiting
//!   for the user is denied by the engine, because the tool call's context
//!   carries the run's cancel flag.
//! - **Events:** one `AssistantText` per model turn (not per token, so the
//!   store keeps one message per turn), one `Thinking` per turn that
//!   thinks, `ToolCall` and `ToolResult` per call, `Finished` at the end.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::{Value, json};

use super::chat::{ChatChunk, ChatLimits, ChatMessage, ChatOptions, ChatRequest, Role, ToolCall};
use super::client::OllamaClient;
use super::error::{OllamaError, cut};
use super::prompt::system_prompt;
use super::tool_json::tools_json;
use crate::approval::WaitMode;
use crate::engine::{CallOutcome, Engine};
use crate::error::ToolError;
use crate::ids::RunId;
use crate::policy::PathPolicy;
use crate::runner::RunEvent;
use crate::store::PlanState;
use crate::tool::{RunnerKind, Source, ToolCtx};

/// Most bytes of one tool answer the model is shown (ADR-005a).
pub const TOOL_RESULT_MAX: usize = 16 * 1024;

/// What replaces a tool output dropped to fit the context window.
pub const TRIMMED: &str = "[older tool output removed]";

/// The context window used when the model doesn't say.
const DEFAULT_CONTEXT: u64 = 8192;

/// Bytes per token for the estimate: low on purpose, so the estimate is
/// high and the window isn't overrun.
const BYTES_PER_TOKEN: usize = 3;

/// Part of the window the request may use; the rest is for the answer.
const PROMPT_SHARE_PERCENT: usize = 80;

/// Longest text in a `ToolCall` or `ToolResult` event.
const EVENT_TEXT_MAX: usize = 200;

/// How the loop runs; [`Default`] is what the app uses.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LoopSettings {
    /// Most tool calls per run (ADR-015: 30).
    pub max_steps: usize,
    /// Time limits of each `/api/chat` request.
    pub limits: ChatLimits,
    /// Largest context window asked for (`num_ctx`), whatever the model
    /// supports: a bigger window costs memory on the user's GPU.
    pub max_context: u32,
    /// Sampling temperature; the model's default when `None`.
    pub temperature: Option<f32>,
    /// Ask a thinking model to think; left to the model when `None`.
    pub think: Option<bool>,
}

impl Default for LoopSettings {
    fn default() -> Self {
        Self {
            max_steps: 30,
            limits: ChatLimits::default(),
            max_context: 32 * 1024,
            temperature: None,
            think: None,
        }
    }
}

/// Everything one run of the loop needs.
pub(crate) struct LoopInput<'a> {
    pub engine: &'a Engine,
    pub client: &'a OllamaClient,
    pub settings: LoopSettings,
    pub run_id: RunId,
    pub model: String,
    /// The model's longest context, from `/api/show`.
    pub context_length: Option<u64>,
    pub prompt: String,
    pub cwd: PathBuf,
    pub policy: Arc<PathPolicy>,
    pub approval_wait: Duration,
    pub cancel: Arc<AtomicBool>,
    pub now_ms: fn() -> i64,
}

/// How the loop ended, when not with a final answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LoopEnd {
    /// The model answered without tool calls; Ollama's `done_reason`.
    Finished(String),
    /// The run's cancel flag was set.
    Cancelled,
    /// A time limit; `idle` as in `ExitOutcome::TimedOut`.
    TimedOut { idle: bool, message: String },
    /// Anything else, as a sentence for the user.
    Failed(String),
}

impl From<OllamaError> for LoopEnd {
    fn from(error: OllamaError) -> Self {
        match error {
            OllamaError::Cancelled => Self::Cancelled,
            OllamaError::Idle(_) => Self::TimedOut {
                idle: true,
                message: error.to_string(),
            },
            OllamaError::Timeout(_) => Self::TimedOut {
                idle: false,
                message: error.to_string(),
            },
            other => Self::Failed(other.to_string()),
        }
    }
}

/// A tool call's answer as an MCP client gets it (`mcp::handler`
/// `call_result`): whether it is an error, the text content and the
/// structured content.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolAnswer {
    /// `false` where MCP sets `isError`.
    pub ok: bool,
    /// The text content (the summary, or the error sentence).
    pub text: String,
    /// The structured content, always an object.
    pub structured: Option<Value>,
}

/// `structuredContent` must be an object (as in `mcp::handler`).
fn as_object(value: Value) -> Value {
    match value {
        Value::Object(_) => value,
        other => json!({ "result": other }),
    }
}

impl ToolAnswer {
    /// The answer to a finished engine call, built exactly as the MCP
    /// server builds its result.
    pub fn from_outcome(outcome: Result<CallOutcome, ToolError>) -> Self {
        match outcome {
            Ok(CallOutcome::Done(done)) => Self {
                ok: true,
                text: done.summary,
                structured: Some(as_object(done.data)),
            },
            Ok(CallOutcome::Plan(plan)) => Self {
                ok: plan.state != PlanState::Failed,
                text: plan.summary.clone(),
                structured: serde_json::to_value(&plan).ok().map(as_object),
            },
            Err(error) => Self::error(error.to_string()),
        }
    }

    fn error(text: String) -> Self {
        Self {
            ok: false,
            text,
            structured: None,
        }
    }

    /// The `tool` message for the model: the text, then the structured
    /// content as JSON; errors start with `Error: `. At most `max` bytes.
    pub fn model_text(&self, max: usize) -> String {
        let mut text = if self.ok {
            self.text.clone()
        } else {
            format!("Error: {}", self.text)
        };
        if let Some(structured) = &self.structured {
            text.push_str("\n\n");
            text.push_str(&structured.to_string());
        }
        cap(text, max)
    }
}

/// `text` cut to at most `max` bytes (with a note saying so).
pub fn cap(text: String, max: usize) -> String {
    if text.len() <= max {
        return text;
    }
    let note = |shown: usize| {
        format!(
            "\n[Output truncated: the first {shown} of {} bytes are shown.]",
            text.len()
        )
    };
    let mut end = max.saturating_sub(note(max).len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{}", &text[..end], note(end))
}

/// The estimated tokens of a request.
fn estimate_tokens(messages: &[ChatMessage], tools_bytes: usize) -> usize {
    let bytes: usize = messages
        .iter()
        .map(|m| {
            m.content.len()
                + m.tool_calls
                    .iter()
                    .map(|c| c.name.len() + c.arguments.to_string().len())
                    .sum::<usize>()
                + 16
        })
        .sum();
    (bytes + tools_bytes) / BYTES_PER_TOKEN
}

/// Replaces the oldest tool outputs with [`TRIMMED`] until the estimate
/// is within `budget` tokens, or nothing more may be trimmed. Never the
/// system prompt or the user's request (they aren't tool messages), nor
/// the tool outputs after the last assistant message (the round the model
/// is about to read). Returns how many outputs were trimmed.
pub(crate) fn trim(messages: &mut [ChatMessage], tools_bytes: usize, budget: usize) -> usize {
    let newest_round = messages
        .iter()
        .rposition(|m| m.role == Role::Assistant)
        .unwrap_or(0);
    let mut trimmed = 0;
    for index in 0..newest_round {
        if estimate_tokens(messages, tools_bytes) <= budget {
            break;
        }
        let message = &mut messages[index];
        if message.role == Role::Tool && message.content != TRIMMED {
            message.content = TRIMMED.to_owned();
            trimmed += 1;
        }
    }
    trimmed
}

/// A short, readable summary of a tool call's arguments for the events.
fn args_summary(arguments: &Value) -> String {
    match arguments {
        Value::Object(map) if map.is_empty() => String::new(),
        other => cut(&other.to_string(), EVENT_TEXT_MAX),
    }
}

/// Runs one tool call through the engine (or refuses arguments that
/// aren't an object, as an MCP client couldn't even send them).
fn call_tool(input: &LoopInput<'_>, call: &ToolCall) -> ToolAnswer {
    let args = match &call.arguments {
        Value::Object(_) => call.arguments.clone(),
        _ => {
            return ToolAnswer::error(format!(
                "The arguments are not valid: they must be a JSON object, as the tool's \
                 schema describes (tool {}).",
                cut(&call.name, 100)
            ));
        }
    };
    let mut ctx = ToolCtx::new(
        Source::Run {
            run_id: input.run_id.clone(),
            runner: RunnerKind::Ollama,
        },
        input.policy.clone(),
        (input.now_ms)(),
    );
    ctx.cancel = input.cancel.clone();
    let mode = WaitMode::Interactive {
        wait: input.approval_wait,
    };
    ToolAnswer::from_outcome(
        input
            .engine
            .call_tool(&ctx, &call.name, args, mode, &mut |_| {}),
    )
}

/// One model turn: its text, its tool calls and Ollama's `done_reason`.
struct Turn {
    text: String,
    calls: Vec<ToolCall>,
    done_reason: Option<String>,
}

fn ask(
    input: &LoopInput<'_>,
    request: &ChatRequest,
    emit: &mut dyn FnMut(RunEvent),
) -> Result<Turn, LoopEnd> {
    let stream = input
        .client
        .chat(request, input.cancel.clone(), input.settings.limits)?;
    let mut turn = Turn {
        text: String::new(),
        calls: Vec::new(),
        done_reason: None,
    };
    let mut thinking = false;
    for chunk in stream {
        match chunk? {
            ChatChunk::Content(text) => turn.text.push_str(&text),
            ChatChunk::Thinking(_) => {
                if !thinking {
                    thinking = true;
                    emit(RunEvent::Thinking);
                }
            }
            ChatChunk::ToolCalls(calls) => turn.calls.extend(calls),
            ChatChunk::Done(info) => turn.done_reason = info.done_reason,
        }
    }
    Ok(turn)
}

/// Runs the loop, sending events to `emit`; says how it ended.
pub(crate) fn run_loop(input: &LoopInput<'_>, emit: &mut dyn FnMut(RunEvent)) -> LoopEnd {
    let cancelled = || input.cancel.load(Ordering::SeqCst);
    let tools = tools_json(&input.engine.registry().specs());
    let tools_bytes = tools.iter().map(|t| t.to_string().len()).sum();
    let context = input
        .context_length
        .unwrap_or(DEFAULT_CONTEXT)
        .min(u64::from(input.settings.max_context));
    let num_ctx = u32::try_from(context).unwrap_or(input.settings.max_context);
    let budget = usize::try_from(context).unwrap_or(usize::MAX) / 100 * PROMPT_SHARE_PERCENT;
    let mut messages = vec![
        ChatMessage::system(system_prompt(&input.cwd)),
        ChatMessage::user(input.prompt.clone()),
    ];
    let mut steps = 0;
    loop {
        if cancelled() {
            return LoopEnd::Cancelled;
        }
        trim(&mut messages, tools_bytes, budget);
        let request = ChatRequest {
            model: input.model.clone(),
            messages: messages.clone(),
            tools: tools.clone(),
            options: ChatOptions {
                num_ctx: Some(num_ctx),
                temperature: input.settings.temperature,
            },
            think: input.settings.think,
        };
        let turn = match ask(input, &request, emit) {
            Ok(turn) => turn,
            Err(end) => return end,
        };
        if !turn.text.trim().is_empty() {
            emit(RunEvent::AssistantText {
                text: turn.text.clone(),
            });
        }
        messages.push(ChatMessage::assistant(turn.text, turn.calls.clone()));
        if turn.calls.is_empty() {
            let reason = turn.done_reason.unwrap_or_else(|| "stop".into());
            emit(RunEvent::Finished {
                reason: reason.clone(),
            });
            return LoopEnd::Finished(reason);
        }
        for call in turn.calls {
            if cancelled() {
                return LoopEnd::Cancelled;
            }
            if steps >= input.settings.max_steps {
                return LoopEnd::Failed(format!(
                    "The model used its limit of {} tool calls without finishing, so the run \
                     was stopped.",
                    input.settings.max_steps
                ));
            }
            steps += 1;
            emit(RunEvent::ToolCall {
                name: cut(&call.name, EVENT_TEXT_MAX),
                args_summary: args_summary(&call.arguments),
            });
            let answer = call_tool(input, &call);
            emit(RunEvent::ToolResult {
                name: cut(&call.name, EVENT_TEXT_MAX),
                ok: answer.ok,
                summary: cut(&answer.text, EVENT_TEXT_MAX),
            });
            messages.push(ChatMessage::tool(
                call.name.clone(),
                answer.model_text(TOOL_RESULT_MAX),
            ));
        }
    }
}
