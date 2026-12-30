// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! The HTTP client for a local Ollama server (ADR-015), used by the app's
//! own tool loop.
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
pub mod tool_json;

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
pub use tool_json::{tool_json, tools_json};
