// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! The app's own agent runner against a local Ollama server (ADR-015): the
//! HTTP client and the tool loop.
//!
//! - [`OllamaRunner`] is the [`Runner`](crate::runner::Runner): no process,
//!   the [`tool_loop`] runs on a worker thread and every tool call goes
//!   through the same [`Engine`](crate::engine::Engine) as MCP calls.
//!
//! - [`OllamaClient::new`] checks the address: `http://` on `127.0.0.1`,
//!   `localhost` or `[::1]` (any port) unless remote addresses are allowed.
//! - [`OllamaClient::list_models`] (`/api/tags`), [`OllamaClient::show`]
//!   (`/api/show`) and [`OllamaClient::tool_models`], the models whose
//!   capabilities include `tools`, cached for 60 s.
//! - [`OllamaClient::chat`] (`/api/chat`, streamed) returns a
//!   [`ChatStream`] of typed [`ChatChunk`]s, stopped by a cancel flag, an
//!   idle limit or an overall limit.
//! - [`tools_json`] turns the registry's [`ToolSpec`](crate::ToolSpec)s
//!   into the tool format Ollama expects.
//!
//! Every method blocks; see [`client`] for why the client is async
//! `reqwest` behind a blocking surface. Errors are readable sentences
//! ([`OllamaError`]).

pub mod address;
pub mod chat;
pub mod client;
pub mod error;
pub mod models;
pub mod prompt;
pub mod runner;
pub mod tool_json;
pub mod tool_loop;

#[cfg(test)]
mod loop_tests;
#[cfg(test)]
mod mock;
#[cfg(test)]
mod tests;

pub use address::{DEFAULT_ADDRESS, parse_address};
pub use chat::{
    ChatChunk, ChatLimits, ChatMessage, ChatOptions, ChatRequest, ChatStream, DoneInfo, Role,
    ToolCall,
};
pub use client::{OllamaClient, TOOL_MODELS_TTL};
pub use error::OllamaError;
pub use models::{ModelDetails, ModelInfo, ToolModel};
pub use runner::{OllamaHandle, OllamaRunner};
pub use tool_json::{tool_json, tools_json};
pub use tool_loop::{LoopSettings, TOOL_RESULT_MAX, ToolAnswer};
