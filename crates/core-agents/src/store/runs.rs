// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Runs, their messages, and tool calls.

use std::path::PathBuf;

use rusqlite::{OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use super::{AgentStore, StoreError, from_json, stored_enum, to_json};
use crate::ids::{PlanId, RunId};
use crate::tool::RunnerKind;

stored_enum!(
    /// Where a run is.
    RunState {
        /// The runner is working.
        Running => "running",
        /// It ended normally.
        Finished => "finished",
        /// It ended with an error.
        Failed => "failed",
        /// The user stopped it.
        Cancelled => "cancelled",
    }
);

stored_enum!(
    /// Who wrote a message.
    MessageRole {
        /// The user's prompt or reply.
        User => "user",
        /// The model.
        Assistant => "assistant",
        /// A tool's result, as the model saw it.
        Tool => "tool",
        /// The app (instructions, notices).
        System => "system",
    }
);

/// A run to store; it starts in [`RunState::Running`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewRun {
    /// The run's id.
    pub id: RunId,
    /// The runner driving it.
    pub runner: RunnerKind,
    /// Who started it (`user`, `task:<id>`, ...).
    pub started_by: String,
    /// A short title for the history.
    pub title: String,
    /// The prompt it started with.
    pub prompt: String,
    /// The folders the run may use.
    pub folders: Vec<PathBuf>,
    /// The model, when the runner names one.
    pub model: Option<String>,
    /// When it started.
    pub started_ms: i64,
}

/// A stored run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunRecord {
    /// The run's id.
    pub id: RunId,
    /// The runner driving it.
    pub runner: RunnerKind,
    /// Who started it.
    pub started_by: String,
    /// A short title.
    pub title: String,
    /// The prompt it started with.
    pub prompt: String,
    /// Where it is.
    pub state: RunState,
    /// When it started.
    pub started_ms: i64,
    /// When it ended, once it has.
    pub ended_ms: Option<i64>,
    /// The folders the run may use.
    pub folders: Vec<PathBuf>,
    /// The model, when the runner names one.
    pub model: Option<String>,
    /// The runner's own session id, to resume the conversation.
    pub session_ref: Option<String>,
}

/// One stored message of a run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageRecord {
    /// Row id.
    pub id: i64,
    /// The run.
    pub run_id: RunId,
    /// Position in the run, from 0.
    pub seq: i64,
    /// Who wrote it.
    pub role: MessageRole,
    /// The text.
    pub text: String,
    /// When it was written.
    pub at_ms: i64,
}

/// A tool call to record.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewToolCall {
    /// The run, or `None` for an external MCP client.
    pub run_id: Option<RunId>,
    /// The audit actor (`agent:<runner>:<run-id>`, `mcp:<client>`).
    pub actor: String,
    /// The tool's name.
    pub tool: String,
    /// The arguments it was called with.
    pub args: serde_json::Value,
    /// A short summary of what came of it.
    pub outcome: String,
    /// The plan it made, if any (must already be stored).
    pub plan_id: Option<PlanId>,
    /// When it was called.
    pub at_ms: i64,
    /// How long it took.
    pub duration_ms: i64,
    /// Whether it succeeded.
    pub ok: bool,
}

/// A recorded tool call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCallRecord {
    /// Row id.
    pub id: i64,
    /// What was recorded.
    #[serde(flatten)]
    pub call: NewToolCall,
}

const RUN_COLUMNS: &str = "id, runner, started_by, title, prompt, state, started_ms, ended_ms, folders, model, session_ref";

fn runner_to_text(runner: RunnerKind) -> Result<String, StoreError> {
    match serde_json::to_value(runner) {
        Ok(serde_json::Value::String(text)) => Ok(text),
        _ => Err(StoreError::Invalid(format!("the runner {runner:?}"))),
    }
}

fn runner_from_text(text: &str) -> Result<RunnerKind, StoreError> {
    serde_json::from_value(serde_json::Value::String(text.to_string()))
        .map_err(|_| StoreError::Corrupt(format!("\"{text}\" is not a known runner")))
}

fn run_id(text: &str) -> Result<RunId, StoreError> {
    RunId::parse(text).map_err(|err| StoreError::Corrupt(err.to_string()))
}

/// The raw columns of a run row, converted outside the SQLite callback.
type RawRun = (
    String,
    String,
    String,
    String,
    String,
    String,
    i64,
    Option<i64>,
    String,
    Option<String>,
    Option<String>,
);

fn raw_run(row: &Row<'_>) -> rusqlite::Result<RawRun> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
        row.get(7)?,
        row.get(8)?,
        row.get(9)?,
        row.get(10)?,
    ))
}

fn run_from_raw(raw: RawRun) -> Result<RunRecord, StoreError> {
    let (
        id,
        runner,
        started_by,
        title,
        prompt,
        state,
        started_ms,
        ended_ms,
        folders,
        model,
        session_ref,
    ) = raw;
    Ok(RunRecord {
        id: run_id(&id)?,
        runner: runner_from_text(&runner)?,
        started_by,
        title,
        prompt,
        state: RunState::parse(&state)?,
        started_ms,
        ended_ms,
        folders: from_json(&folders)?,
        model,
        session_ref,
    })
}

type RawCall = (
    i64,
    Option<String>,
    String,
    String,
    String,
    String,
    Option<String>,
    i64,
    i64,
    bool,
);

fn raw_call(row: &Row<'_>) -> rusqlite::Result<RawCall> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
        row.get(7)?,
        row.get(8)?,
        row.get(9)?,
    ))
}

fn call_from_raw(raw: RawCall) -> Result<ToolCallRecord, StoreError> {
    let (id, run, actor, tool, args, outcome, plan, at_ms, duration_ms, ok) = raw;
    Ok(ToolCallRecord {
        id,
        call: NewToolCall {
            run_id: run.as_deref().map(run_id).transpose()?,
            actor,
            tool,
            args: from_json(&args)?,
            outcome,
            plan_id: plan
                .as_deref()
                .map(|p| PlanId::parse(p).map_err(|err| StoreError::Corrupt(err.to_string())))
                .transpose()?,
            at_ms,
            duration_ms,
            ok,
        },
    })
}

const CALL_COLUMNS: &str =
    "id, run_id, actor, tool, args, outcome, plan_id, at_ms, duration_ms, ok";

impl AgentStore {
    /// Stores a new run, in [`RunState::Running`].
    pub fn insert_run(&self, run: &NewRun) -> Result<(), StoreError> {
        let folders = to_json(&run.folders)?;
        self.conn().execute(
            "INSERT INTO runs (id, runner, started_by, title, prompt, state, started_ms, folders, model)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                run.id.as_str(),
                runner_to_text(run.runner)?,
                run.started_by,
                run.title,
                run.prompt,
                RunState::Running.as_str(),
                run.started_ms,
                folders,
                run.model,
            ],
        )?;
        Ok(())
    }

    /// The run `id`, or `None` when there is no such run.
    pub fn get_run(&self, id: &RunId) -> Result<Option<RunRecord>, StoreError> {
        let raw = self
            .conn()
            .query_row(
                &format!("SELECT {RUN_COLUMNS} FROM runs WHERE id = ?1"),
                [id.as_str()],
                raw_run,
            )
            .optional()?;
        raw.map(run_from_raw).transpose()
    }

    /// The newest `limit` runs, newest first.
    pub fn list_runs(&self, limit: usize) -> Result<Vec<RunRecord>, StoreError> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {RUN_COLUMNS} FROM runs ORDER BY started_ms DESC, id LIMIT ?1"
        ))?;
        let raws = stmt
            .query_map([limit_param(limit)], raw_run)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        raws.into_iter().map(run_from_raw).collect()
    }

    /// Sets a run's state. Leaving [`RunState::Running`] records `at_ms` as
    /// its end.
    pub fn set_run_state(&self, id: &RunId, state: RunState, at_ms: i64) -> Result<(), StoreError> {
        let ended = (state != RunState::Running).then_some(at_ms);
        let changed = self.conn().execute(
            "UPDATE runs SET state = ?2, ended_ms = ?3 WHERE id = ?1",
            params![id.as_str(), state.as_str(), ended],
        )?;
        found(changed, || format!("The run {id}"))
    }

    /// Records the runner's own session id, to resume the conversation.
    pub fn set_run_session(&self, id: &RunId, session_ref: &str) -> Result<(), StoreError> {
        let changed = self.conn().execute(
            "UPDATE runs SET session_ref = ?2 WHERE id = ?1",
            params![id.as_str(), session_ref],
        )?;
        found(changed, || format!("The run {id}"))
    }

    /// Appends a message to a run, after its last one.
    pub fn append_message(
        &self,
        run: &RunId,
        role: MessageRole,
        text: &str,
        at_ms: i64,
    ) -> Result<MessageRecord, StoreError> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let seq: i64 = tx.query_row(
            "SELECT COALESCE(MAX(seq) + 1, 0) FROM messages WHERE run_id = ?1",
            [run.as_str()],
            |row| row.get(0),
        )?;
        tx.execute(
            "INSERT INTO messages (run_id, seq, role, text, at_ms) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![run.as_str(), seq, role.as_str(), text, at_ms],
        )?;
        let id = tx.last_insert_rowid();
        tx.commit()?;
        Ok(MessageRecord {
            id,
            run_id: run.clone(),
            seq,
            role,
            text: text.to_string(),
            at_ms,
        })
    }

    /// A run's messages, in order.
    pub fn list_messages(&self, run: &RunId) -> Result<Vec<MessageRecord>, StoreError> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, seq, role, text, at_ms FROM messages WHERE run_id = ?1 ORDER BY seq",
        )?;
        let raws = stmt
            .query_map([run.as_str()], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        raws.into_iter()
            .map(|(id, seq, role, text, at_ms)| {
                Ok(MessageRecord {
                    id,
                    run_id: run.clone(),
                    seq,
                    role: MessageRole::parse(&role)?,
                    text,
                    at_ms,
                })
            })
            .collect()
    }

    /// Records a tool call; returns its row id.
    pub fn record_tool_call(&self, call: &NewToolCall) -> Result<i64, StoreError> {
        let args = to_json(&call.args)?;
        let conn = self.conn();
        conn.execute(
            "INSERT INTO tool_calls (run_id, actor, tool, args, outcome, plan_id, at_ms, duration_ms, ok)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                call.run_id.as_ref().map(RunId::as_str),
                call.actor,
                call.tool,
                args,
                call.outcome,
                call.plan_id.as_ref().map(PlanId::as_str),
                call.at_ms,
                call.duration_ms,
                call.ok,
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// The tool calls of a run, oldest first.
    pub fn list_tool_calls(&self, run: &RunId) -> Result<Vec<ToolCallRecord>, StoreError> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {CALL_COLUMNS} FROM tool_calls WHERE run_id = ?1 ORDER BY at_ms, id"
        ))?;
        let raws = stmt
            .query_map([run.as_str()], raw_call)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        raws.into_iter().map(call_from_raw).collect()
    }

    /// The newest `limit` tool calls of every source, newest first.
    pub fn recent_tool_calls(&self, limit: usize) -> Result<Vec<ToolCallRecord>, StoreError> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {CALL_COLUMNS} FROM tool_calls ORDER BY at_ms DESC, id DESC LIMIT ?1"
        ))?;
        let raws = stmt
            .query_map([limit_param(limit)], raw_call)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        raws.into_iter().map(call_from_raw).collect()
    }
}

/// A `LIMIT` value; SQLite takes a signed 64-bit number.
pub(super) fn limit_param(limit: usize) -> i64 {
    i64::try_from(limit).unwrap_or(i64::MAX)
}

/// `Ok` when an update changed a row, `NotFound` otherwise.
pub(super) fn found(changed: usize, what: impl FnOnce() -> String) -> Result<(), StoreError> {
    if changed == 0 {
        Err(StoreError::NotFound(what()))
    } else {
        Ok(())
    }
}
