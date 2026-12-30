// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! The installed models (`/api/tags`) and one model's details
//! (`/api/show`).
//!
//! Parsing is lenient: unknown fields are ignored and missing optional
//! fields stay `None`, so newer Ollama versions keep working.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One installed model, from `/api/tags`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelInfo {
    /// The name to use in requests, e.g. `qwen3:8b`.
    pub name: String,
    /// Size on disk in bytes.
    pub size: u64,
    /// When it was last pulled or changed, as Ollama reports it (RFC 3339).
    pub modified: String,
    /// Model family, e.g. `qwen3`.
    pub family: Option<String>,
    /// Parameter count as text, e.g. `8.2B`.
    pub parameter_size: Option<String>,
    /// Quantisation, e.g. `Q4_K_M`.
    pub quantization: Option<String>,
}

/// What `/api/show` says about one model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelDetails {
    /// The model's name, as asked for.
    pub name: String,
    /// The capabilities exactly as Ollama lists them (`completion`,
    /// `tools`, `thinking`, `vision`, ...).
    pub capabilities: Vec<String>,
    /// The longest context the model supports, from `model_info`
    /// (`<arch>.context_length`).
    pub context_length: Option<u64>,
    /// Whether the model has a prompt template.
    pub has_template: bool,
}

impl ModelDetails {
    /// Whether the model can call tools (its capabilities contain
    /// `"tools"`). Only such models can drive the tool loop (ADR-015).
    pub fn supports_tools(&self) -> bool {
        self.capabilities.iter().any(|c| c == "tools")
    }
}

/// A model that can call tools, with its details.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolModel {
    /// From `/api/tags`.
    pub info: ModelInfo,
    /// From `/api/show`.
    pub details: ModelDetails,
}

#[derive(Deserialize)]
struct TagsWire {
    #[serde(default)]
    models: Vec<TagWire>,
}

#[derive(Deserialize)]
struct TagWire {
    #[serde(default)]
    name: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    modified_at: String,
    #[serde(default)]
    details: DetailsWire,
}

#[derive(Default, Deserialize)]
struct DetailsWire {
    family: Option<String>,
    parameter_size: Option<String>,
    quantization_level: Option<String>,
}

#[derive(Deserialize)]
struct ShowWire {
    #[serde(default)]
    capabilities: Vec<String>,
    #[serde(default)]
    model_info: serde_json::Map<String, Value>,
    #[serde(default)]
    template: Option<String>,
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|v| !v.trim().is_empty())
}

/// Parses a `/api/tags` body.
pub(crate) fn parse_tags(body: &[u8]) -> Result<Vec<ModelInfo>, String> {
    let wire: TagsWire = serde_json::from_slice(body).map_err(|e| e.to_string())?;
    Ok(wire
        .models
        .into_iter()
        .filter_map(|m| {
            let name = if m.name.is_empty() { m.model } else { m.name };
            (!name.is_empty()).then(|| ModelInfo {
                name,
                size: m.size,
                modified: m.modified_at,
                family: non_empty(m.details.family),
                parameter_size: non_empty(m.details.parameter_size),
                quantization: non_empty(m.details.quantization_level),
            })
        })
        .collect())
}

/// Parses a `/api/show` body for `name`.
pub(crate) fn parse_show(name: &str, body: &[u8]) -> Result<ModelDetails, String> {
    let wire: ShowWire = serde_json::from_slice(body).map_err(|e| e.to_string())?;
    let context_length = wire
        .model_info
        .iter()
        .filter(|(key, _)| key.ends_with(".context_length"))
        .find_map(|(_, value)| value.as_u64());
    Ok(ModelDetails {
        name: name.to_owned(),
        capabilities: wire.capabilities,
        context_length,
        has_template: wire.template.is_some_and(|t| !t.trim().is_empty()),
    })
}
