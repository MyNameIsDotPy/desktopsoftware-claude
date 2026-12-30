// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Plans with their state, and the undo journal of their steps.
//!
//! Which transitions a plan may make is decided by the approval queue and
//! the executor (task T1.4). The store guarantees two things underneath:
//! every transition is a compare-and-set (it happens only while the plan is
//! in one of the expected states), and a plan never leaves a final state.

use rusqlite::{OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use super::runs::found;
use super::{AgentStore, StoreError, from_json, stored_enum, to_json};
use crate::ids::PlanId;
use crate::plan::Plan;

stored_enum!(
    /// Where a plan is.
    PlanState {
        /// Waiting for the user.
        Pending => "pending",
        /// Allowed, not yet running.
        Approved => "approved",
        /// The user said no.
        Denied => "denied",
        /// Nobody decided in time.
        Expired => "expired",
        /// The executor is running its steps.
        Executing => "executing",
        /// Every step ran.
        Done => "done",
        /// A step failed; the executor stopped.
        Failed => "failed",
    }
);

impl PlanState {
    /// The states a plan never leaves; purge may remove these.
    pub const FINISHED: [PlanState; 4] = [Self::Denied, Self::Expired, Self::Done, Self::Failed];

    /// Whether the plan can no longer change.
    pub fn is_final(self) -> bool {
        Self::FINISHED.contains(&self)
    }

    /// Whether this is the result of a decision about a pending plan.
    fn is_decision(self) -> bool {
        matches!(self, Self::Approved | Self::Denied | Self::Expired)
    }
}

stored_enum!(
    /// Where a journal entry is (ADR-009).
    JournalState {
        /// Written before the step ran; a crash leaves it here ("unsure").
        Started => "started",
        /// The step ran.
        Done => "done",
        /// The step failed.
        Failed => "failed",
        /// The step was undone.
        Undone => "undone",
    }
);

/// A stored plan and where it is.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanRecord {
    /// The plan as the user approves it; its hash has been checked.
    pub plan: Plan,
    /// Where it is.
    pub state: PlanState,
    /// When it last changed state.
    pub updated_ms: i64,
    /// When it was approved, denied or expired.
    pub decided_ms: Option<i64>,
    /// Who decided (e.g. `user`).
    pub decided_by: Option<String>,
    /// What the executor reported.
    pub result: Option<serde_json::Value>,
    /// Why it failed.
    pub error: Option<String>,
}

/// What [`AgentStore::list_plans`] found.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanList {
    /// The plans that passed their hash check, oldest first.
    pub plans: Vec<PlanRecord>,
    /// Plans left out because they were changed outside the app (or their
    /// stored values cannot be read). They can never be approved or run.
    pub tampered: Vec<PlanId>,
    /// Rows left out whose id itself is not valid.
    pub unreadable: usize,
}

/// What a transition records besides the new state. `None` fields keep
/// their stored value.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanUpdate {
    /// When it happens.
    pub at_ms: i64,
    /// Who decided; stored with `decided_ms = at_ms` when the new state is
    /// approved, denied or expired.
    pub decided_by: Option<String>,
    /// The executor's result.
    pub result: Option<serde_json::Value>,
    /// Why it failed.
    pub error: Option<String>,
}

/// One journal entry: a step the executor ran (or began to run).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JournalEntry {
    /// Row id.
    pub id: i64,
    /// The plan.
    pub plan_id: PlanId,
    /// The step's index in the plan.
    pub step_index: u32,
    /// The step's kind (e.g. `files.move`).
    pub kind: String,
    /// Where it is.
    pub state: JournalState,
    /// What undo needs; its shape belongs to the kind's handler.
    pub data: serde_json::Value,
    /// When the step began.
    pub at_ms: i64,
    /// When it was undone.
    pub undone_ms: Option<i64>,
}

type RawPlan = (
    String,
    String,
    String,
    String,
    i64,
    Option<i64>,
    Option<String>,
    Option<String>,
    Option<String>,
);

const PLAN_COLUMNS: &str =
    "id, plan, hash, state, updated_ms, decided_ms, decided_by, result, error";

fn raw_plan(row: &Row<'_>) -> rusqlite::Result<RawPlan> {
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
    ))
}

/// Reads a plan row back, refusing one whose content no longer matches its
/// hash, its id or its hash column.
fn plan_from_raw(raw: RawPlan) -> Result<PlanRecord, StoreError> {
    let (id, plan, hash, state, updated_ms, decided_ms, decided_by, result, error) = raw;
    let id = PlanId::parse(&id).map_err(|err| StoreError::Corrupt(err.to_string()))?;
    // Unreadable plan JSON is a change made outside the app, too.
    let plan: Plan = serde_json::from_str(&plan).map_err(|_| StoreError::Tampered(id.clone()))?;
    if plan.id != id || plan.hash != hash || !plan.hash_matches() {
        return Err(StoreError::Tampered(id));
    }
    Ok(PlanRecord {
        plan,
        state: PlanState::parse(&state)?,
        updated_ms,
        decided_ms,
        decided_by,
        result: result.as_deref().map(from_json).transpose()?,
        error,
    })
}

type RawJournal = (i64, String, i64, String, String, String, i64, Option<i64>);

const JOURNAL_COLUMNS: &str = "id, plan_id, step_index, kind, state, data, at_ms, undone_ms";

fn raw_journal(row: &Row<'_>) -> rusqlite::Result<RawJournal> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
        row.get(7)?,
    ))
}

fn journal_from_raw(raw: RawJournal) -> Result<JournalEntry, StoreError> {
    let (id, plan_id, step_index, kind, state, data, at_ms, undone_ms) = raw;
    Ok(JournalEntry {
        id,
        plan_id: PlanId::parse(&plan_id).map_err(|err| StoreError::Corrupt(err.to_string()))?,
        step_index: u32::try_from(step_index)
            .map_err(|_| StoreError::Corrupt(format!("{step_index} is not a step index")))?,
        kind,
        state: JournalState::parse(&state)?,
        data: from_json(&data)?,
        at_ms,
        undone_ms,
    })
}

impl AgentStore {
    /// Stores a new plan as [`PlanState::Pending`]. Refuses a plan whose hash
    /// does not match its content.
    pub fn insert_plan(&self, plan: &Plan) -> Result<(), StoreError> {
        if !plan.hash_matches() {
            return Err(StoreError::Invalid(
                "the plan does not match its hash".into(),
            ));
        }
        let json = to_json(plan)?;
        self.conn().execute(
            "INSERT INTO plans (id, plan, hash, state, created_ms, updated_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
            params![
                plan.id.as_str(),
                json,
                plan.hash,
                PlanState::Pending.as_str(),
                plan.created_ms,
            ],
        )?;
        Ok(())
    }

    /// The plan `id`, or `None` when there is no such plan. A plan changed
    /// outside the app is an error ([`StoreError::Tampered`]).
    pub fn get_plan(&self, id: &PlanId) -> Result<Option<PlanRecord>, StoreError> {
        let raw = self
            .conn()
            .query_row(
                &format!("SELECT {PLAN_COLUMNS} FROM plans WHERE id = ?1"),
                [id.as_str()],
                raw_plan,
            )
            .optional()?;
        raw.map(plan_from_raw).transpose()
    }

    /// The plans in any of `states`, oldest first. A plan that cannot be
    /// trusted (changed outside the app, or unreadable) is left out and
    /// reported in [`PlanList::tampered`] or [`PlanList::unreadable`], so one
    /// bad row never hides the others; [`AgentStore::get_plan`] and
    /// [`AgentStore::transition_plan`] still refuse it.
    pub fn list_plans(&self, states: &[PlanState]) -> Result<PlanList, StoreError> {
        let mut list = PlanList::default();
        if states.is_empty() {
            return Ok(list);
        }
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {PLAN_COLUMNS} FROM plans WHERE state IN ({}) ORDER BY created_ms, id",
            placeholders(states.len())
        ))?;
        let words: Vec<&str> = states.iter().map(|s| s.as_str()).collect();
        let raws = stmt
            .query_map(rusqlite::params_from_iter(words), raw_plan)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for raw in raws {
            let id = PlanId::parse(&raw.0);
            match (plan_from_raw(raw), id) {
                (Ok(record), _) => list.plans.push(record),
                (Err(_), Ok(id)) => {
                    // The id only: the plan's content is not to be trusted.
                    tracing::warn!(plan = %id, "a stored plan failed its integrity check and was left out");
                    list.tampered.push(id);
                }
                (Err(_), Err(_)) => {
                    tracing::warn!("a stored plan with an invalid id was left out");
                    list.unreadable += 1;
                }
            }
        }
        Ok(list)
    }

    /// Moves plan `id` to `to`, but only while it is in one of `from`
    /// (compare-and-set, atomic). Refuses to leave a final state or to move
    /// to the same state. Returns the plan as it is afterwards.
    pub fn transition_plan(
        &self,
        id: &PlanId,
        from: &[PlanState],
        to: PlanState,
        update: &PlanUpdate,
    ) -> Result<PlanRecord, StoreError> {
        if let Some(&bad) = from.iter().find(|s| s.is_final() || **s == to) {
            return Err(StoreError::IllegalTransition { from: bad, to });
        }
        let result = update.result.as_ref().map(to_json).transpose()?;
        let decided = to.is_decision();
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let raw = tx
            .query_row(
                &format!("SELECT {PLAN_COLUMNS} FROM plans WHERE id = ?1"),
                [id.as_str()],
                raw_plan,
            )
            .optional()?
            .ok_or_else(|| StoreError::NotFound(format!("The plan {id}")))?;
        // Never move a plan that was changed outside the app.
        let current = plan_from_raw(raw)?;
        if !from.contains(&current.state) {
            return Err(StoreError::WrongState {
                id: id.clone(),
                actual: current.state,
                to,
            });
        }
        tx.execute(
            "UPDATE plans SET
                 state = ?2,
                 updated_ms = ?3,
                 decided_ms = CASE WHEN ?4 THEN ?3 ELSE decided_ms END,
                 decided_by = CASE WHEN ?4 THEN ?5 ELSE decided_by END,
                 result = COALESCE(?6, result),
                 error = COALESCE(?7, error)
             WHERE id = ?1 AND state = ?8",
            params![
                id.as_str(),
                to.as_str(),
                update.at_ms,
                decided,
                update.decided_by,
                result,
                update.error,
                current.state.as_str(),
            ],
        )?;
        tx.commit()?;
        Ok(PlanRecord {
            state: to,
            updated_ms: update.at_ms,
            decided_ms: if decided {
                Some(update.at_ms)
            } else {
                current.decided_ms
            },
            decided_by: if decided {
                update.decided_by.clone()
            } else {
                current.decided_by
            },
            result: update.result.clone().or(current.result),
            error: update.error.clone().or(current.error),
            plan: current.plan,
        })
    }

    /// Writes a journal entry for step `step_index` of a plan, as
    /// [`JournalState::Started`], before the step runs. Returns its row id.
    pub fn append_journal(
        &self,
        plan: &PlanId,
        step_index: u32,
        kind: &str,
        data: &serde_json::Value,
        at_ms: i64,
    ) -> Result<i64, StoreError> {
        let data = to_json(data)?;
        let conn = self.conn();
        conn.execute(
            "INSERT INTO journal (plan_id, step_index, kind, state, data, at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                plan.as_str(),
                step_index,
                kind,
                JournalState::Started.as_str(),
                data,
                at_ms
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Sets a journal entry's state, and its undo data when `data` is given.
    /// Moving to [`JournalState::Undone`] records `at_ms` as the undo time.
    pub fn update_journal(
        &self,
        id: i64,
        state: JournalState,
        data: Option<&serde_json::Value>,
        at_ms: i64,
    ) -> Result<(), StoreError> {
        let data = data.map(to_json).transpose()?;
        let undone = (state == JournalState::Undone).then_some(at_ms);
        let changed = self.conn().execute(
            "UPDATE journal SET state = ?2, data = COALESCE(?3, data), undone_ms = COALESCE(?4, undone_ms)
             WHERE id = ?1",
            params![id, state.as_str(), data, undone],
        )?;
        found(changed, || format!("The journal entry {id}"))
    }

    /// The journal of a plan, in step order.
    pub fn list_journal(&self, plan: &PlanId) -> Result<Vec<JournalEntry>, StoreError> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {JOURNAL_COLUMNS} FROM journal WHERE plan_id = ?1 ORDER BY step_index, id"
        ))?;
        let raws = stmt
            .query_map([plan.as_str()], raw_journal)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        raws.into_iter().map(journal_from_raw).collect()
    }
}

/// `?1, ?2, ...` for `count` parameters.
fn placeholders(count: usize) -> String {
    (1..=count)
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(", ")
}
