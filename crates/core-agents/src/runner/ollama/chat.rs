// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! `/api/chat`: the request, the typed stream chunks and the NDJSON stream
//! reader.
//!
//! Ollama streams one JSON object per line. Each line may carry a content
//! delta, a thinking delta and tool calls; the last one has `done: true`
//! with the reason and the token counts. [`ChatStream`] turns that into
//! [`ChatChunk`]s, tolerating unknown fields, lines split across network
//! reads and a last line without a newline. Between reads it checks the
//! cancel flag, the idle limit and the overall limit; dropping the stream
//! (or hitting any of those) closes the connection, which makes Ollama stop
//! generating.

use std::collections::VecDeque;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::client::Runtime;
use super::error::{OllamaError, SERVER_TEXT_MAX, cut};

/// Longest single NDJSON line accepted (a guard against a stream without
/// newlines growing without bound).
pub const LINE_MAX: usize = 1024 * 1024;

/// How often the cancel flag is checked while waiting for data.
const CANCEL_POLL: Duration = Duration::from_millis(50);

/// Who wrote a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Instructions for the model.
    System,
    /// The user.
    User,
    /// The model.
    Assistant,
    /// A tool's result.
    Tool,
}

/// A tool call the model made.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    /// The tool's name (untrusted: the caller looks it up in the registry).
    pub name: String,
    /// The arguments, normally a JSON object (untrusted). When the model
    /// sent them as a string that parses as JSON, the parsed value.
    pub arguments: Value,
}

/// One message of the conversation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatMessage {
    /// Who wrote it.
    pub role: Role,
    /// The text.
    pub content: String,
    /// The tool calls of an assistant message.
    pub tool_calls: Vec<ToolCall>,
    /// The tool a `tool` message answers.
    pub tool_name: Option<String>,
}

impl ChatMessage {
    fn with(role: Role, content: impl Into<String>) -> Self {
        Self {
            role,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_name: None,
        }
    }

    /// A system message.
    pub fn system(content: impl Into<String>) -> Self {
        Self::with(Role::System, content)
    }

    /// A user message.
    pub fn user(content: impl Into<String>) -> Self {
        Self::with(Role::User, content)
    }

    /// An assistant message with its text and tool calls.
    pub fn assistant(content: impl Into<String>, tool_calls: Vec<ToolCall>) -> Self {
        Self {
            tool_calls,
            ..Self::with(Role::Assistant, content)
        }
    }

    /// A tool's result for the model.
    pub fn tool(tool_name: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            tool_name: Some(tool_name.into()),
            ..Self::with(Role::Tool, content)
        }
    }

    fn to_wire(&self) -> Value {
        let mut msg = Map::new();
        msg.insert("role".into(), json!(self.role));
        msg.insert("content".into(), json!(self.content));
        if !self.tool_calls.is_empty() {
            let calls: Vec<Value> = self
                .tool_calls
                .iter()
                .map(|c| json!({"function": {"name": c.name, "arguments": c.arguments}}))
                .collect();
            msg.insert("tool_calls".into(), Value::Array(calls));
        }
        if let Some(name) = &self.tool_name {
            msg.insert("tool_name".into(), json!(name));
        }
        Value::Object(msg)
    }
}

/// Model options sent in `options`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct ChatOptions {
    /// Context window in tokens (`num_ctx`); Ollama's default when `None`.
    pub num_ctx: Option<u32>,
    /// Sampling temperature; the model's default when `None`.
    pub temperature: Option<f32>,
}

/// A `/api/chat` request. `stream` is always `true`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ChatRequest {
    /// The model's name.
    pub model: String,
    /// The conversation so far.
    pub messages: Vec<ChatMessage>,
    /// Tools in Ollama's format ([`tools_json`](super::tools_json)).
    pub tools: Vec<Value>,
    /// Model options.
    pub options: ChatOptions,
    /// Ask a thinking model to think (`true`) or not (`false`); left out
    /// when `None`.
    pub think: Option<bool>,
}

impl ChatRequest {
    /// The JSON body.
    pub fn to_body(&self) -> Value {
        let mut body = Map::new();
        body.insert("model".into(), json!(self.model));
        body.insert("stream".into(), json!(true));
        body.insert(
            "messages".into(),
            Value::Array(self.messages.iter().map(ChatMessage::to_wire).collect()),
        );
        if !self.tools.is_empty() {
            body.insert("tools".into(), Value::Array(self.tools.clone()));
        }
        let mut options = Map::new();
        if let Some(n) = self.options.num_ctx {
            options.insert("num_ctx".into(), json!(n));
        }
        if let Some(t) = self.options.temperature {
            options.insert("temperature".into(), json!(t));
        }
        if !options.is_empty() {
            body.insert("options".into(), Value::Object(options));
        }
        if let Some(think) = self.think {
            body.insert("think".into(), json!(think));
        }
        Value::Object(body)
    }
}

/// Time limits for one chat request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChatLimits {
    /// The whole request, from sending to the last chunk.
    pub overall: Duration,
    /// Longest wait for the first bytes, which come only after Ollama has
    /// loaded the model (a cold 27B model took about 70 s; larger ones take
    /// longer).
    pub first_chunk: Duration,
    /// Longest wait for the next bytes after the first.
    pub idle: Duration,
}

impl Default for ChatLimits {
    /// 15 minutes overall; 5 minutes for the first chunk (ADR-015a), then
    /// 2 minutes idle.
    fn default() -> Self {
        Self {
            overall: Duration::from_secs(15 * 60),
            first_chunk: Duration::from_secs(300),
            idle: Duration::from_secs(120),
        }
    }
}

/// How a reply ended, from the last line.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DoneInfo {
    /// `stop`, `length`, `load`, ... as Ollama reports it.
    pub done_reason: Option<String>,
    /// Tokens in the prompt.
    pub prompt_eval_count: Option<u64>,
    /// Tokens generated.
    pub eval_count: Option<u64>,
    /// Total time in nanoseconds.
    pub total_duration_ns: Option<u64>,
}

/// One piece of the streamed reply.
#[derive(Debug, Clone, PartialEq)]
pub enum ChatChunk {
    /// More reply text.
    Content(String),
    /// More thinking text (thinking models with `think`).
    Thinking(String),
    /// Tool calls the model made.
    ToolCalls(Vec<ToolCall>),
    /// The reply is complete; always the last chunk.
    Done(DoneInfo),
}

#[derive(Deserialize)]
struct LineWire {
    #[serde(default)]
    message: Option<MessageWire>,
    #[serde(default)]
    done: bool,
    #[serde(default)]
    done_reason: Option<String>,
    #[serde(default)]
    prompt_eval_count: Option<u64>,
    #[serde(default)]
    eval_count: Option<u64>,
    #[serde(default)]
    total_duration: Option<u64>,
    #[serde(default)]
    error: Option<Value>,
}

#[derive(Deserialize)]
struct MessageWire {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    thinking: Option<String>,
    #[serde(default)]
    tool_calls: Option<Vec<ToolCallWire>>,
}

#[derive(Deserialize)]
struct ToolCallWire {
    #[serde(default)]
    function: Option<FunctionWire>,
}

#[derive(Deserialize)]
struct FunctionWire {
    #[serde(default)]
    name: String,
    #[serde(default)]
    arguments: Value,
}

/// The text of an `error` value from Ollama.
pub(crate) fn error_text(value: &Value) -> String {
    match value {
        Value::String(s) => cut(s, SERVER_TEXT_MAX),
        other => cut(&other.to_string(), SERVER_TEXT_MAX),
    }
}

/// Parses one NDJSON line into chunks, always in this order: thinking,
/// content, tool calls, done.
pub(crate) fn parse_line(line: &[u8]) -> Result<Vec<ChatChunk>, OllamaError> {
    let text = std::str::from_utf8(line)
        .map_err(|_| OllamaError::BadResponse("a line isn't UTF-8 text.".into()))?
        .trim();
    if text.is_empty() {
        return Ok(Vec::new());
    }
    let wire: LineWire = serde_json::from_str(text)
        .map_err(|e| OllamaError::BadResponse(format!("a line isn't valid JSON ({e}).")))?;
    if let Some(error) = &wire.error {
        return Err(OllamaError::Server(error_text(error)));
    }
    let mut chunks = Vec::new();
    if let Some(message) = wire.message {
        if let Some(thinking) = message.thinking.filter(|t| !t.is_empty()) {
            chunks.push(ChatChunk::Thinking(thinking));
        }
        if let Some(content) = message.content.filter(|c| !c.is_empty()) {
            chunks.push(ChatChunk::Content(content));
        }
        let calls: Vec<ToolCall> = message
            .tool_calls
            .unwrap_or_default()
            .into_iter()
            .filter_map(|c| c.function)
            .filter(|f| !f.name.is_empty())
            .map(|f| ToolCall {
                name: f.name,
                arguments: match f.arguments {
                    Value::String(s) => serde_json::from_str(&s).unwrap_or(Value::String(s)),
                    Value::Null => Value::Object(Map::new()),
                    other => other,
                },
            })
            .collect();
        if !calls.is_empty() {
            chunks.push(ChatChunk::ToolCalls(calls));
        }
    }
    if wire.done {
        chunks.push(ChatChunk::Done(DoneInfo {
            done_reason: wire.done_reason,
            prompt_eval_count: wire.prompt_eval_count,
            eval_count: wire.eval_count,
            total_duration_ns: wire.total_duration,
        }));
    }
    Ok(chunks)
}

/// Why a guarded wait ended early.
pub(crate) enum Stop {
    Cancelled,
    /// No bytes for this long.
    Idle(Duration),
    Overall,
}

/// Runs `fut` until it finishes, the cancel flag is set, `idle` passes
/// (from now) or `overall_until` passes.
pub(crate) async fn guarded<F: Future>(
    fut: F,
    cancel: &AtomicBool,
    idle: Duration,
    overall_until: Instant,
) -> Result<F::Output, Stop> {
    let idle_limit = idle;
    let idle = tokio::time::sleep_until((Instant::now() + idle).into());
    let overall = tokio::time::sleep_until(overall_until.into());
    tokio::pin!(fut, idle, overall);
    let mut tick = tokio::time::interval(CANCEL_POLL);
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(Stop::Cancelled);
        }
        tokio::select! {
            out = &mut fut => return Ok(out),
            _ = &mut overall => return Err(Stop::Overall),
            _ = &mut idle => return Err(Stop::Idle(idle_limit)),
            _ = tick.tick() => {}
        }
    }
}

impl Stop {
    pub(crate) fn into_error(self, limits: &ChatLimits) -> OllamaError {
        match self {
            Self::Cancelled => OllamaError::Cancelled,
            Self::Idle(waited) => OllamaError::Idle(waited),
            Self::Overall => OllamaError::Timeout(limits.overall),
        }
    }
}

/// The streamed reply of a chat request: an iterator of [`ChatChunk`]s
/// ending with [`ChatChunk::Done`], or with one error after which it yields
/// nothing more.
///
/// Each `next()` blocks until a chunk arrives (or a limit or the cancel
/// flag stops it); call it from a plain thread, not from async code.
pub struct ChatStream {
    pub(crate) rt: Arc<Runtime>,
    pub(crate) response: Option<reqwest::Response>,
    pub(crate) address: String,
    pub(crate) cancel: Arc<AtomicBool>,
    pub(crate) limits: ChatLimits,
    pub(crate) overall_until: Instant,
    pub(crate) buf: Vec<u8>,
    pub(crate) pending: VecDeque<ChatChunk>,
    pub(crate) eof: bool,
    pub(crate) got_data: bool,
    pub(crate) done: bool,
    pub(crate) finished: bool,
}

impl ChatStream {
    /// Stops the stream with `error`: the connection is closed at once.
    fn fail(&mut self, error: OllamaError) -> Option<Result<ChatChunk, OllamaError>> {
        self.finished = true;
        self.response = None;
        self.pending.clear();
        Some(Err(error))
    }

    /// Parses one complete line into `pending`.
    fn take_line(&mut self, line: &[u8]) -> Result<(), OllamaError> {
        for chunk in parse_line(line)? {
            if matches!(chunk, ChatChunk::Done(_)) {
                self.done = true;
            }
            if !self.done || matches!(chunk, ChatChunk::Done(_)) {
                self.pending.push_back(chunk);
            }
        }
        Ok(())
    }
}

impl Iterator for ChatStream {
    type Item = Result<ChatChunk, OllamaError>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(chunk) = self.pending.pop_front() {
                if matches!(chunk, ChatChunk::Done(_)) {
                    self.finished = true;
                    self.response = None;
                }
                return Some(Ok(chunk));
            }
            if self.finished {
                return None;
            }
            if self.cancel.load(Ordering::Relaxed) {
                return self.fail(OllamaError::Cancelled);
            }
            if let Some(pos) = self.buf.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = self.buf.drain(..=pos).collect();
                if let Err(error) = self.take_line(&line) {
                    return self.fail(error);
                }
                continue;
            }
            if self.eof {
                let rest = std::mem::take(&mut self.buf);
                if let Err(error) = self.take_line(&rest) {
                    return self.fail(error);
                }
                if self.pending.is_empty() {
                    return self.fail(OllamaError::BadResponse(
                        "the reply stopped before it was complete.".into(),
                    ));
                }
                continue;
            }
            if self.buf.len() > LINE_MAX {
                return self.fail(OllamaError::BadResponse(
                    "a line of the reply is too long.".into(),
                ));
            }
            let Some(response) = self.response.as_mut() else {
                return self.fail(OllamaError::BadResponse("the reply has no body.".into()));
            };
            let idle = if self.got_data {
                self.limits.idle
            } else {
                self.limits.first_chunk
            };
            let read = guarded(response.chunk(), &self.cancel, idle, self.overall_until);
            let outcome = match self.rt.block_on(read) {
                Ok(outcome) => outcome,
                Err(error) => return self.fail(error),
            };
            match outcome {
                Ok(Ok(Some(bytes))) => {
                    self.got_data |= !bytes.is_empty();
                    self.buf.extend_from_slice(&bytes);
                }
                Ok(Ok(None)) => self.eof = true,
                Ok(Err(error)) => {
                    let error = super::client::map_reqwest(&error, &self.address);
                    return self.fail(error);
                }
                Err(stop) => {
                    let error = stop.into_error(&self.limits);
                    return self.fail(error);
                }
            }
        }
    }
}
