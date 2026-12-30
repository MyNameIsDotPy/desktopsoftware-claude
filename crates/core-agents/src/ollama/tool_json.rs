// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! The registry's [`ToolSpec`]s in the function format Ollama's `/api/chat`
//! expects in `tools`:
//!
//! ```json
//! {"type": "function", "function": {"name": "...", "description": "...", "parameters": {...}}}
//! ```
//!
//! The name and the JSON Schema pass through unchanged, so a tool call the
//! model makes names the same tool with the same arguments as over MCP.

use serde_json::{Value, json};

use crate::tool::ToolSpec;

/// One tool in Ollama's format.
pub fn tool_json(spec: &ToolSpec) -> Value {
    json!({
        "type": "function",
        "function": {
            "name": spec.name,
            "description": spec.description,
            "parameters": spec.input_schema,
        }
    })
}

/// Every tool in Ollama's format, in the given order.
pub fn tools_json(specs: &[ToolSpec]) -> Vec<Value> {
    specs.iter().map(tool_json).collect()
}
