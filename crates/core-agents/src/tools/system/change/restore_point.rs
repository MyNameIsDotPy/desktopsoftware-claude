// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! `system_restore_point` and its step `system.restore_point`: create a
//! System Restore point (`restore_point::create`), as the Debloat page does
//! before a batch of changes. Needs administrator rights. Not undoable: a
//! restore point is a safety net, not a change to take back.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::json;

use super::super::args::Args;
use super::{Planned, SystemActions, change_spec, finish, kinds, params, record};
use crate::error::ToolError;
use crate::plan::Step;
use crate::step::StepHandler;
use crate::tool::{Tool, ToolCtx, ToolOutcome, ToolSpec};

/// Longest description accepted (Windows keeps up to 255 characters).
const MAX_DESCRIPTION: usize = 100;

fn check_description(text: &str) -> Result<(), ToolError> {
    if text.chars().any(char::is_control) {
        return Err(ToolError::InvalidArgs(
            "\"description\" must be one line of text.".into(),
        ));
    }
    Ok(())
}

/// `system_restore_point`.
pub struct RestorePointTool {
    spec: ToolSpec,
}

impl RestorePointTool {
    /// The tool.
    pub fn new() -> Self {
        Self {
            spec: change_spec(
                "system_restore_point",
                "Create a restore point",
                "Proposes to create a System Restore point with a description, as a safety net \
                 before other changes. Needs administrator rights (one Windows prompt when the \
                 user allows the plan) and System Protection turned on; Windows skips it if \
                 another point was made in the last 24 hours. It is not undone (it changes \
                 nothing to take back). Nothing happens until the user allows the plan.",
                true,
                json!({
                    "type": "object",
                    "properties": {
                        "description": {
                            "type": "string",
                            "minLength": 1,
                            "maxLength": MAX_DESCRIPTION,
                            "description": "What the restore point is for, shown in System Restore."
                        }
                    },
                    "required": ["description"],
                    "additionalProperties": false
                }),
            ),
        }
    }
}

impl Default for RestorePointTool {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RestorePointParams {
    description: String,
}

impl Tool for RestorePointTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn call(&self, ctx: &ToolCtx, args: serde_json::Value) -> Result<ToolOutcome, ToolError> {
        let parsed = Args::parse(args, &["description"])?;
        let description = parsed
            .text("description", MAX_DESCRIPTION)?
            .ok_or_else(|| ToolError::InvalidArgs("\"description\" is required.".into()))?;
        check_description(&description)?;
        ctx.check_cancelled()?;
        let describe = format!(
            "Create a restore point \"{description}\" (needs administrator rights; a safety net, not undone)"
        );
        let step = Planned::new(
            kinds::RESTORE_POINT,
            RestorePointParams {
                description: description.clone(),
            },
            describe,
            true,
            false,
        )?;
        finish(
            format!("Create a restore point \"{description}\""),
            vec![step],
            String::new(),
            json!({}),
        )
    }
}

/// Runs `system.restore_point` steps.
pub struct RestorePointHandler {
    actions: Arc<dyn SystemActions>,
}

impl RestorePointHandler {
    /// The handler over `actions`.
    pub fn new(actions: Arc<dyn SystemActions>) -> Self {
        Self { actions }
    }
}

impl StepHandler for RestorePointHandler {
    fn kind(&self) -> &'static str {
        kinds::RESTORE_POINT
    }

    fn needs_admin(&self, _step: &Step) -> bool {
        true
    }

    fn run(&self, ctx: &ToolCtx, step: &Step) -> Result<serde_json::Value, ToolError> {
        ctx.check_cancelled()?;
        let p: RestorePointParams = params(step)?;
        let description = p.description.trim();
        if description.is_empty() || description.chars().count() > MAX_DESCRIPTION {
            return Err(ToolError::InvalidArgs(
                "The restore point description is not valid.".into(),
            ));
        }
        check_description(description)?;
        self.actions
            .restore_point_create(description)
            .map_err(ToolError::Failed)?;
        record(json!({ "description": description }))
    }

    fn undo(
        &self,
        _ctx: &ToolCtx,
        _step: &Step,
        _journal: &serde_json::Value,
    ) -> Result<(), ToolError> {
        Err(ToolError::Failed(
            "A restore point is a safety net, not a change, so it is not undone; remove it in \
             System Protection if you must."
                .into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::super::fake::{Fake, ctx, needs_admin, plan, registry, run, undo};
    use super::*;
    use crate::plan::Undoable;
    use crate::tool::Risk;

    #[test]
    fn plan_needs_admin_and_is_not_undoable() {
        let (registry, fake, _dir) = registry(Fake::default());
        let draft = plan(
            &registry,
            "system_restore_point",
            json!({ "description": "Before agent changes" }),
        );
        assert!(fake.changes().is_empty());
        let step = &draft.steps[0];
        assert!(draft.needs_admin);
        assert!(needs_admin(&registry, step));
        assert!(!step.undoable);
        assert_eq!(step.risk, Risk::High);
        assert_eq!(draft.undoable, Undoable::No);
        let data = run(&registry, step).unwrap();
        assert_eq!(fake.changes(), ["restore point Before agent changes"]);
        assert!(undo(&registry, step, &data).is_err());
        assert_eq!(fake.changes().len(), 1);
    }

    #[test]
    fn bad_descriptions_are_refused() {
        let (registry, fake, _dir) = registry(Fake::default());
        for args in [
            json!({}),
            json!({ "description": "" }),
            json!({ "description": "two\nlines" }),
            json!({ "description": "x".repeat(101) }),
        ] {
            assert!(registry.call("system_restore_point", &ctx(), args).is_err());
        }
        assert!(fake.changes().is_empty());
    }
}
