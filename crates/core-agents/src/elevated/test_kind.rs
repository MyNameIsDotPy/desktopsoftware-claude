// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! The test-only admin tool `test_admin_echo` and its step kind
//! `test.admin_echo`: exercises the whole elevated path without doing any
//! administrator work. Its step returns its text and whether it ran
//! elevated; undoing it checks the journal names the same text.
//!
//! Compiled only in unit tests and with the `test-helper` feature (the
//! manual run of `scripts/test-agent-elevated.ps1`); release builds have
//! neither the tool nor the kind, and the allowlist accepts the kind only
//! under the same condition.

use std::sync::Arc;

use serde_json::{Value, json};

use super::allowlist::TEST_ADMIN_KIND;
use crate::error::ToolError;
use crate::plan::{PlanDraft, Step, Undoable};
use crate::registry::{RegistryError, ToolRegistry};
use crate::step::StepHandler;
use crate::tool::{Risk, Tier, Tool, ToolCtx, ToolOutcome, ToolSpec};

/// The tool's name.
pub const TOOL: &str = "test_admin_echo";

/// Adds the tool and its step handler to `registry`.
pub fn register(registry: &mut ToolRegistry) -> Result<(), RegistryError> {
    registry.register_tool(Arc::new(EchoTool::new()))?;
    registry.register_step(Arc::new(EchoStep))
}

/// The plan of the tool for `text`.
pub fn draft(text: &str) -> PlanDraft {
    PlanDraft {
        summary: format!("Echo \"{text}\" with administrator rights"),
        steps: vec![step(0, text)],
        fingerprints: vec![],
        needs_admin: true,
        undoable: Undoable::Yes,
    }
}

fn step(index: u32, text: &str) -> Step {
    Step {
        index,
        kind: TEST_ADMIN_KIND.into(),
        params: json!({ "text": text }),
        describe: format!("Echo \"{text}\" as administrator"),
        risk: Risk::High,
        undoable: true,
    }
}

struct EchoTool {
    spec: ToolSpec,
}

impl EchoTool {
    fn new() -> Self {
        Self {
            spec: ToolSpec {
                name: TOOL.into(),
                title: "Echo as administrator (test)".into(),
                description: "Test tool: echoes a text from the elevated helper.".into(),
                input_schema: json!({
                    "type": "object",
                    "properties": { "text": { "type": "string" } },
                    "required": ["text"]
                }),
                tier: Tier::Change,
                needs_admin: true,
                network: false,
            },
        }
    }
}

impl Tool for EchoTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn call(&self, _ctx: &ToolCtx, args: Value) -> Result<ToolOutcome, ToolError> {
        let text = args
            .get("text")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("text is missing".into()))?;
        Ok(ToolOutcome::Plan(draft(text)))
    }
}

struct EchoStep;

fn text_of(step: &Step) -> Result<&str, ToolError> {
    step.params
        .get("text")
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::InvalidArgs("text is missing".into()))
}

impl StepHandler for EchoStep {
    fn kind(&self) -> &'static str {
        TEST_ADMIN_KIND
    }

    /// True unless the step says `"admin": false` (used by tests to check
    /// that the helper refuses steps that need no administrator rights).
    fn needs_admin(&self, step: &Step) -> bool {
        step.params.get("admin").and_then(Value::as_bool) != Some(false)
    }

    fn run(&self, _ctx: &ToolCtx, step: &Step) -> Result<Value, ToolError> {
        let text = text_of(step)?;
        if text == "fail" {
            return Err(ToolError::Failed("The echo was asked to fail.".into()));
        }
        Ok(json!({
            "echo": text,
            "elevated": core_system::elevation::is_elevated(),
            "pid": std::process::id(),
        }))
    }

    fn undo(&self, _ctx: &ToolCtx, step: &Step, journal: &Value) -> Result<(), ToolError> {
        let text = text_of(step)?;
        if journal.get("echo").and_then(Value::as_str) != Some(text) {
            return Err(ToolError::Failed(
                "The echo is no longer as the step left it.".into(),
            ));
        }
        Ok(())
    }
}
