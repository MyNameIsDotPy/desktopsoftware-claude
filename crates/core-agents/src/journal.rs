// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! The undo journal, read back: the history view and undo (ADR-009).
//!
//! The executor writes one journal row per step, `started` before the step
//! runs and `done` or `failed` after. Here those rows become each step's
//! [`StepStatus`]; a row still `started` while its plan is not running here
//! is [`StepStatus::Unsure`]: the app stopped in the middle, and the user
//! checks by hand. Unsure steps are never undone automatically.
//!
//! Undo runs a step's [`StepHandler::undo`](crate::StepHandler::undo) with
//! its journal data. The handler checks the target is still as the step left
//! it and refuses otherwise; a refused undo leaves the row `done` and
//! returns the handler's reason. A successful one marks the row `undone`.
//! A plan is undone in reverse step order and stops at the first refusal.

use serde::{Deserialize, Serialize};

use crate::engine::{AuditOutcome, operation};
use crate::error::ToolError;
use crate::exec::{Executor, LazySession, StepReport, StepStatus};
use crate::ids::PlanId;
use crate::store::{JournalEntry, JournalState, PlanRecord, PlanState};
use crate::tool::ToolCtx;

/// One plan in the history, with where each step is.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryEntry {
    /// The plan and its state.
    pub record: PlanRecord,
    /// Every step of the plan.
    pub steps: Vec<StepReport>,
}

/// What [`Executor::history`] found.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct History {
    /// Plans, newest first.
    pub entries: Vec<HistoryEntry>,
    /// Plans left out because they were changed outside the app.
    pub tampered: Vec<PlanId>,
    /// Rows left out whose id is not valid.
    pub unreadable: usize,
}

/// What an undo did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UndoReport {
    /// The steps undone, in the order they were undone.
    pub undone: Vec<u32>,
    /// Done steps that cannot be undone, left as they are.
    pub skipped: Vec<u32>,
}

const ALL_STATES: [PlanState; 7] = [
    PlanState::Pending,
    PlanState::Approved,
    PlanState::Denied,
    PlanState::Expired,
    PlanState::Executing,
    PlanState::Done,
    PlanState::Failed,
];

/// The newest journal row of each step index.
fn latest_rows(rows: Vec<JournalEntry>, steps: usize) -> Vec<Option<JournalEntry>> {
    let mut latest: Vec<Option<JournalEntry>> = vec![None; steps];
    for row in rows {
        if let Some(slot) = latest.get_mut(row.step_index as usize)
            && slot.as_ref().is_none_or(|old| old.id < row.id)
        {
            *slot = Some(row);
        }
    }
    latest
}

impl Executor {
    /// Where each step of `record` is, from the journal.
    pub fn step_reports(&self, record: &PlanRecord) -> Result<Vec<StepReport>, ToolError> {
        let plan = &record.plan;
        let rows = latest_rows(self.store.list_journal(&plan.id)?, plan.steps.len());
        let running_here = record.state == PlanState::Executing && self.is_busy(&plan.id);
        Ok(plan
            .steps
            .iter()
            .zip(rows)
            .map(|(step, row)| {
                let (status, error) = match row {
                    None => (StepStatus::NotRun, None),
                    Some(row) => match row.state {
                        JournalState::Started if running_here => (StepStatus::Running, None),
                        JournalState::Started => (StepStatus::Unsure, None),
                        JournalState::Done => (StepStatus::Done, None),
                        JournalState::Undone => (StepStatus::Undone, None),
                        JournalState::Failed => (
                            StepStatus::Failed,
                            row.data
                                .get("error")
                                .and_then(|e| e.as_str())
                                .map(str::to_string),
                        ),
                    },
                };
                StepReport {
                    index: step.index,
                    describe: step.describe.clone(),
                    undoable: step.undoable,
                    status,
                    error,
                }
            })
            .collect())
    }

    /// The newest `limit` plans with their steps, newest first. Plans changed
    /// outside the app are named in [`History::tampered`], not shown.
    pub fn history(&self, limit: usize) -> Result<History, ToolError> {
        let list = self.store.list_plans(&ALL_STATES)?;
        let mut records = list.plans;
        records.sort_by(|a, b| {
            b.plan
                .created_ms
                .cmp(&a.plan.created_ms)
                .then_with(|| b.plan.id.cmp(&a.plan.id))
        });
        records.truncate(limit);
        let entries = records
            .into_iter()
            .map(|record| {
                let steps = self.step_reports(&record)?;
                Ok(HistoryEntry { record, steps })
            })
            .collect::<Result<Vec<_>, ToolError>>()?;
        Ok(History {
            entries,
            tampered: list.tampered,
            unreadable: list.unreadable,
        })
    }

    /// The finished plan `plan_id`, ready to be undone.
    fn undoable_plan(&self, plan_id: &PlanId) -> Result<PlanRecord, ToolError> {
        let record = self.plan(plan_id)?;
        if !matches!(record.state, PlanState::Done | PlanState::Failed) {
            return Err(ToolError::Failed(format!(
                "The plan is {}; only a plan that has run can be undone.",
                record.state
            )));
        }
        Ok(record)
    }

    /// Undoes one step of a plan that ran, as user `by`.
    pub fn undo_step(
        &self,
        ctx: &ToolCtx,
        plan_id: &PlanId,
        index: u32,
        by: &str,
    ) -> Result<UndoReport, ToolError> {
        let _busy = self.claim(plan_id)?;
        let record = self.undoable_plan(plan_id)?;
        let rows = latest_rows(self.store.list_journal(plan_id)?, record.plan.steps.len());
        let row = rows
            .get(index as usize)
            .ok_or_else(|| ToolError::NotFound(format!("Step {} of the plan", index + 1)))?;
        let mut elevated = LazySession::new(self.elevated.as_ref(), &record.plan);
        self.undo_one(ctx, &record, index, row.as_ref(), by, &mut elevated)?;
        Ok(UndoReport {
            undone: vec![index],
            skipped: Vec::new(),
        })
    }

    /// Undoes every done, undoable step of a plan that ran, last step
    /// first, as user `by`. Stops at the first refusal; the steps undone
    /// before it stay undone and are named in the error.
    pub fn undo_plan(
        &self,
        ctx: &ToolCtx,
        plan_id: &PlanId,
        by: &str,
    ) -> Result<UndoReport, ToolError> {
        let _busy = self.claim(plan_id)?;
        let record = self.undoable_plan(plan_id)?;
        let rows = latest_rows(self.store.list_journal(plan_id)?, record.plan.steps.len());
        let mut report = UndoReport::default();
        // One administrator prompt for the whole undo, and only if needed.
        let mut elevated = LazySession::new(self.elevated.as_ref(), &record.plan);
        for (step, row) in record.plan.steps.iter().zip(&rows).rev() {
            let Some(row) = row else { continue };
            if row.state != JournalState::Done {
                continue;
            }
            if !step.undoable {
                report.skipped.push(step.index);
                continue;
            }
            if let Err(err) = self.undo_one(ctx, &record, step.index, Some(row), by, &mut elevated)
            {
                return Err(if report.undone.is_empty() {
                    err
                } else {
                    ToolError::Failed(format!(
                        "{} steps were undone, then: {err}",
                        report.undone.len()
                    ))
                });
            }
            report.undone.push(step.index);
        }
        if report.undone.is_empty() && report.skipped.is_empty() {
            return Err(ToolError::Failed(
                "Nothing in this plan can be undone.".into(),
            ));
        }
        Ok(report)
    }

    /// Undoes step `index` from its newest journal row.
    fn undo_one(
        &self,
        ctx: &ToolCtx,
        record: &PlanRecord,
        index: u32,
        row: Option<&JournalEntry>,
        by: &str,
        elevated: &mut LazySession<'_>,
    ) -> Result<(), ToolError> {
        let plan = &record.plan;
        let step = plan
            .steps
            .get(index as usize)
            .ok_or_else(|| ToolError::NotFound(format!("Step {} of the plan", index + 1)))?;
        let number = index + 1;
        if !step.undoable {
            return Err(ToolError::Failed(format!(
                "Step {number} cannot be undone."
            )));
        }
        let row = match row {
            Some(row) if row.state == JournalState::Done => row,
            Some(row) if row.state == JournalState::Undone => {
                return Err(ToolError::Failed(format!(
                    "Step {number} was already undone."
                )));
            }
            Some(row) if row.state == JournalState::Started => {
                return Err(ToolError::Failed(format!(
                    "Step {number} may not have finished; check it by hand: {}",
                    step.describe
                )));
            }
            _ => {
                return Err(ToolError::Failed(format!(
                    "Step {number} did not run, so there is nothing to undo."
                )));
            }
        };
        let handler = self.registry.step_handler(&step.kind).ok_or_else(|| {
            ToolError::Failed(format!(
                "No handler undoes steps of kind \"{}\".",
                step.kind
            ))
        })?;
        let admin = handler.needs_admin(step);
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if admin {
                elevated.get()?.undo_step(step, &row.data)
            } else {
                handler.undo(ctx, step, &row.data)
            }
        }))
        .unwrap_or_else(|_| {
            Err(ToolError::Failed(
                "The undo stopped unexpectedly; check what the step touched.".into(),
            ))
        });
        let result = match outcome {
            Ok(()) => self
                .store
                .update_journal(row.id, JournalState::Undone, None, (self.clock)())
                .map_err(ToolError::from),
            // The row stays done: the step's change is still there.
            Err(err) => Err(ToolError::Failed(format!(
                "Step {number} could not be undone: {err}"
            ))),
        };
        let error = result.as_ref().err().map(ToString::to_string);
        self.audit.record(
            &operation(&plan.tool),
            by,
            admin,
            if result.is_ok() {
                AuditOutcome::Success
            } else {
                AuditOutcome::Failure
            },
            step.risk,
            match &error {
                None => format!("Undid step {number} of plan {}: {}", plan.id, step.describe),
                Some(why) => format!("Undo of step {number} of plan {} refused: {why}", plan.id),
            },
        );
        self.events.undo_finished(&plan.id, index, error.as_deref());
        result
    }
}
