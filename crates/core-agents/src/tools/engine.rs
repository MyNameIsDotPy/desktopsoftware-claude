// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! The engine's own Read tools (docs/agents/tools.md, "Engine"):
//!
//! | Tool | Arguments | Answers |
//! |---|---|---|
//! | `roots_list` | none | the allowed folders and their access, from the caller's policy |
//! | `plan_status` | `planId` | a plan's state, summary, error, result and each step's status |
//! | `history_recent` | `limit` | recent plans: tool, summary, state, times, step descriptions and statuses |
//!
//! `plan_status` and `history_recent` answer only for plans made by the same
//! caller (the same audit actor, ADR-002 "As built"): another caller's plan id
//! is "not found", and another caller's plans are not listed.
//! `history_recent` returns descriptions, states and times only: never
//! arguments or file contents.

use std::sync::Arc;

use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::error::ToolError;
use crate::ids::PlanId;
use crate::policy::Access;
use crate::registry::{RegistryError, ToolRegistry};
use crate::store::{AgentStore, JournalEntry, JournalState, PlanRecord, PlanState};
use crate::tool::{Tier, Tool, ToolCtx, ToolOutcome, ToolResult, ToolSpec};

/// Default and largest `limit` of `history_recent`.
const HISTORY_DEFAULT: usize = 20;
const HISTORY_MAX: usize = 100;

/// Every plan state, for the history.
const ALL_STATES: [PlanState; 7] = [
    PlanState::Pending,
    PlanState::Approved,
    PlanState::Denied,
    PlanState::Expired,
    PlanState::Executing,
    PlanState::Done,
    PlanState::Failed,
];

/// Registers `roots_list`, `plan_status` and `history_recent`.
pub fn register(registry: &mut ToolRegistry, store: Arc<AgentStore>) -> Result<(), RegistryError> {
    registry.register_tool(Arc::new(RootsList::new()))?;
    registry.register_tool(Arc::new(PlanStatus::new(store.clone())))?;
    registry.register_tool(Arc::new(HistoryRecent::new(store)))?;
    Ok(())
}

fn read_spec(name: &str, title: &str, description: &str, schema: Value) -> ToolSpec {
    ToolSpec {
        name: name.into(),
        title: title.into(),
        description: description.into(),
        input_schema: schema,
        tier: Tier::Read,
        needs_admin: false,
        network: false,
    }
}

/// The named arguments, refusing any name not in `allowed`.
fn args(value: Value, allowed: &[&str]) -> Result<Map<String, Value>, ToolError> {
    let map = match value {
        Value::Null => Map::new(),
        Value::Object(map) => map,
        _ => {
            return Err(ToolError::InvalidArgs(
                "expected an object of named arguments.".into(),
            ));
        }
    };
    if let Some(name) = map.keys().find(|k| !allowed.contains(&k.as_str())) {
        let name: String = name.chars().take(40).collect();
        return Err(ToolError::InvalidArgs(if allowed.is_empty() {
            format!("unknown argument \"{name}\"; this tool takes no arguments.")
        } else {
            format!(
                "unknown argument \"{name}\"; this tool takes: {}.",
                allowed.join(", ")
            )
        }));
    }
    Ok(map)
}

fn done(summary: String, data: impl Serialize) -> Result<ToolOutcome, ToolError> {
    let data = serde_json::to_value(data)
        .map_err(|e| ToolError::Failed(format!("Could not encode the result: {e}.")))?;
    Ok(ToolOutcome::Done(ToolResult { summary, data }))
}

/// One step as the engine tools show it.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct StepView {
    index: u32,
    describe: String,
    status: &'static str,
}

/// Each step's status from the journal: notRun, running, unsure (started,
/// never finished), done, failed, undone.
fn step_views(record: &PlanRecord, rows: Vec<JournalEntry>) -> Vec<StepView> {
    let mut latest: Vec<Option<JournalEntry>> = vec![None; record.plan.steps.len()];
    for row in rows {
        if let Some(slot) = latest.get_mut(row.step_index as usize)
            && slot.as_ref().is_none_or(|old| old.id < row.id)
        {
            *slot = Some(row);
        }
    }
    record
        .plan
        .steps
        .iter()
        .zip(latest)
        .map(|(step, row)| StepView {
            index: step.index,
            describe: step.describe.clone(),
            status: match row.map(|r| r.state) {
                None => "notRun",
                Some(JournalState::Started) if record.state == PlanState::Executing => "running",
                Some(JournalState::Started) => "unsure",
                Some(JournalState::Done) => "done",
                Some(JournalState::Failed) => "failed",
                Some(JournalState::Undone) => "undone",
            },
        })
        .collect()
}

/// `roots_list`.
pub struct RootsList {
    spec: ToolSpec,
}

impl RootsList {
    fn new() -> Self {
        Self {
            spec: read_spec(
                "roots_list",
                "Allowed folders",
                "The folders agents may use, and whether each is read-only or read and write. \
                 Paths outside them are refused.",
                json!({ "type": "object", "properties": {}, "additionalProperties": false }),
            ),
        }
    }
}

impl Tool for RootsList {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn call(&self, ctx: &ToolCtx, value: Value) -> Result<ToolOutcome, ToolError> {
        args(value, &[])?;
        let roots: Vec<Value> = ctx
            .policy
            .roots()
            .iter()
            .map(|root| {
                json!({
                    "path": root.path,
                    "access": match root.access {
                        Access::Read => "read",
                        Access::ReadWrite => "readWrite",
                    },
                })
            })
            .collect();
        let summary = match roots.len() {
            0 => "No folders are allowed yet; the user adds them in the app.".to_string(),
            1 => "1 allowed folder.".to_string(),
            n => format!("{n} allowed folders."),
        };
        done(summary, json!({ "roots": roots }))
    }
}

/// `plan_status`.
pub struct PlanStatus {
    spec: ToolSpec,
    store: Arc<AgentStore>,
}

impl PlanStatus {
    fn new(store: Arc<AgentStore>) -> Self {
        Self {
            spec: read_spec(
                "plan_status",
                "Plan status",
                "The state of a plan you proposed (pending, approved, denied, expired, executing, \
                 done, failed), its result and each step's status.",
                json!({
                    "type": "object",
                    "properties": { "planId": { "type": "string", "description": "The plan id a change tool returned." } },
                    "required": ["planId"],
                    "additionalProperties": false
                }),
            ),
            store,
        }
    }
}

impl Tool for PlanStatus {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn call(&self, ctx: &ToolCtx, value: Value) -> Result<ToolOutcome, ToolError> {
        let map = args(value, &["planId"])?;
        let raw = map
            .get("planId")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("planId is required.".into()))?;
        let not_found = || ToolError::NotFound("The plan".into());
        let id = PlanId::parse(raw).map_err(|_| not_found())?;
        let record = self.store.get_plan(&id)?.ok_or_else(not_found)?;
        // Another caller's plan does not exist for this one.
        if record.plan.source.actor() != ctx.source.actor() {
            return Err(not_found());
        }
        let steps = step_views(&record, self.store.list_journal(&id)?);
        let summary = format!("Plan {id} is {}: {}", record.state, record.plan.summary);
        done(
            summary,
            json!({
                "planId": id,
                "state": record.state,
                "summary": record.plan.summary,
                "tool": record.plan.tool,
                "createdMs": record.plan.created_ms,
                "expiresMs": record.plan.expires_ms,
                "decidedMs": record.decided_ms,
                "error": record.error,
                "result": record.result,
                "steps": steps,
            }),
        )
    }
}

/// `history_recent`.
pub struct HistoryRecent {
    spec: ToolSpec,
    store: Arc<AgentStore>,
}

impl HistoryRecent {
    fn new(store: Arc<AgentStore>) -> Self {
        Self {
            spec: read_spec(
                "history_recent",
                "Recent agent work",
                "What you did lately: each of your own plans' tool, summary, state, times and \
                 step descriptions, newest first. Use it to avoid repeating work.",
                json!({
                    "type": "object",
                    "properties": { "limit": { "type": "integer", "minimum": 1, "maximum": HISTORY_MAX, "default": HISTORY_DEFAULT } },
                    "additionalProperties": false
                }),
            ),
            store,
        }
    }
}

impl Tool for HistoryRecent {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn call(&self, ctx: &ToolCtx, value: Value) -> Result<ToolOutcome, ToolError> {
        let map = args(value, &["limit"])?;
        let limit = match map.get("limit") {
            None | Some(Value::Null) => HISTORY_DEFAULT,
            Some(v) => v
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .filter(|n| (1..=HISTORY_MAX).contains(n))
                .ok_or_else(|| {
                    ToolError::InvalidArgs(format!(
                        "limit must be a whole number from 1 to {HISTORY_MAX}."
                    ))
                })?,
        };
        let list = self.store.list_plans(&ALL_STATES)?;
        let mut records = list.plans;
        // Only the caller's own plans, as plan_status.
        let actor = ctx.source.actor();
        records.retain(|record| record.plan.source.actor() == actor);
        records.sort_by(|a, b| {
            b.plan
                .created_ms
                .cmp(&a.plan.created_ms)
                .then_with(|| b.plan.id.cmp(&a.plan.id))
        });
        records.truncate(limit);
        let mut plans = Vec::with_capacity(records.len());
        for record in &records {
            let steps = step_views(record, self.store.list_journal(&record.plan.id)?);
            plans.push(json!({
                "planId": record.plan.id,
                "tool": record.plan.tool,
                "summary": record.plan.summary,
                "state": record.state,
                "createdMs": record.plan.created_ms,
                "updatedMs": record.updated_ms,
                "steps": steps,
            }));
        }
        let summary = match plans.len() {
            0 => "You have no plans yet.".to_string(),
            1 => "1 recent plan.".to_string(),
            n => format!("{n} recent plans, newest first."),
        };
        done(summary, json!({ "plans": plans }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::{Plan, PlanDraft, Step, Undoable};
    use crate::policy::PathPolicy;
    use crate::tool::{Risk, Source};

    fn source(client: &str) -> Source {
        Source::External {
            client: client.into(),
        }
    }

    fn ctx(client: &str) -> ToolCtx {
        ToolCtx::new(source(client), Arc::new(PathPolicy::default()), 0)
    }

    fn plan(client: &str, created_ms: i64) -> Plan {
        let draft = PlanDraft {
            summary: "Move one file".into(),
            steps: vec![Step {
                index: 0,
                kind: "files.move".into(),
                params: json!({ "secret": "content" }),
                describe: "Move a.txt".into(),
                risk: Risk::Medium,
                undoable: true,
            }],
            fingerprints: vec![],
            needs_admin: false,
            undoable: Undoable::Yes,
        };
        Plan::new(
            draft,
            source(client),
            "files_move",
            json!({ "arg": "value" }),
            created_ms,
        )
        .unwrap()
    }

    fn data(outcome: ToolOutcome) -> Value {
        match outcome {
            ToolOutcome::Done(result) => result.data,
            ToolOutcome::Plan(_) => panic!("a read tool planned"),
        }
    }

    #[test]
    fn registers_three_read_tools() {
        let mut registry = ToolRegistry::new();
        register(
            &mut registry,
            Arc::new(AgentStore::open_in_memory().unwrap()),
        )
        .unwrap();
        let names: Vec<String> = registry.specs().into_iter().map(|s| s.name).collect();
        assert_eq!(names, ["history_recent", "plan_status", "roots_list"]);
        assert!(registry.specs().iter().all(|s| s.tier == Tier::Read));
    }

    #[test]
    fn roots_list_shows_the_callers_policy() {
        let outcome = RootsList::new().call(&ctx("a"), Value::Null).unwrap();
        assert_eq!(data(outcome), json!({ "roots": [] }));
        assert!(RootsList::new().call(&ctx("a"), json!({ "x": 1 })).is_err());
    }

    #[test]
    fn plan_status_answers_only_the_plans_owner() {
        let store = Arc::new(AgentStore::open_in_memory().unwrap());
        let p = plan("a", 1_000);
        store.insert_plan(&p).unwrap();
        let tool = PlanStatus::new(store);
        let mine = data(tool.call(&ctx("a"), json!({ "planId": p.id })).unwrap());
        assert_eq!(mine["state"], "pending");
        assert_eq!(mine["steps"][0]["status"], "notRun");
        assert!(matches!(
            tool.call(&ctx("b"), json!({ "planId": p.id })),
            Err(ToolError::NotFound(_))
        ));
        assert!(matches!(
            tool.call(&ctx("a"), json!({ "planId": "nope" })),
            Err(ToolError::NotFound(_))
        ));
        assert!(tool.call(&ctx("a"), json!({})).is_err());
    }

    #[test]
    fn history_recent_shows_no_arguments_or_params() {
        let store = Arc::new(AgentStore::open_in_memory().unwrap());
        store.insert_plan(&plan("a", 1_000)).unwrap();
        store.insert_plan(&plan("b", 2_000)).unwrap();
        store.insert_plan(&plan("a", 3_000)).unwrap();
        let tool = HistoryRecent::new(store);
        // Only the caller's own plans (as plan_status).
        let all = data(tool.call(&ctx("a"), Value::Null).unwrap());
        assert_eq!(all["plans"].as_array().unwrap().len(), 2);
        assert_eq!(all["plans"][0]["createdMs"], 3_000);
        assert_eq!(all["plans"][1]["createdMs"], 1_000);
        let theirs = data(tool.call(&ctx("b"), Value::Null).unwrap());
        assert_eq!(theirs["plans"].as_array().unwrap().len(), 1);
        assert_eq!(theirs["plans"][0]["createdMs"], 2_000);
        let nobody = tool.call(&ctx("c"), Value::Null).unwrap();
        let ToolOutcome::Done(nobody) = nobody else {
            panic!("a read tool planned");
        };
        assert_eq!(nobody.summary, "You have no plans yet.");
        assert_eq!(nobody.data["plans"], json!([]));
        let text = all.to_string();
        assert!(
            !text.contains("content") && !text.contains("value"),
            "{text}"
        );
        let one = data(tool.call(&ctx("a"), json!({ "limit": 1 })).unwrap());
        assert_eq!(one["plans"].as_array().unwrap().len(), 1);
        assert!(tool.call(&ctx("a"), json!({ "limit": 0 })).is_err());
        assert!(tool.call(&ctx("a"), json!({ "limit": 101 })).is_err());
    }
}
