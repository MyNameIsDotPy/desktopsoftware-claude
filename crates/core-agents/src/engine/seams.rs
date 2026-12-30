// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! What the engine tells the app: [`EngineEvents`] (for `agents://` events
//! and notifications) and [`AuditSink`] (for the audit log, ADR-011), each
//! with a no-op and a recording implementation, plus the [`Clock`].
//!
//! The app (task T1.10) implements both traits; the engine never depends on
//! Tauri or on the app's `AuditService`.

use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::ids::PlanId;
use crate::plan::Plan;
use crate::store::PlanState;
use crate::tool::Risk;

/// Milliseconds since the Unix epoch, injectable so tests control time.
pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// The real clock.
pub fn system_clock() -> Clock {
    Arc::new(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
            .unwrap_or(0)
    })
}

/// Things the engine reports as they happen. Every method has an empty
/// default, so an implementation overrides only what it shows.
pub trait EngineEvents: Send + Sync {
    /// A plan was stored and waits for the user.
    /// `interactive`: an agent's call is blocked waiting for the answer
    /// (false for queued, background plans).
    fn plan_submitted(&self, _plan: &Plan, _interactive: bool) {}
    /// A pending plan was approved, denied or expired.
    fn plan_decided(&self, _plan_id: &PlanId, _state: PlanState) {}
    /// A step is about to run (its journal row is written).
    fn step_started(&self, _plan_id: &PlanId, _index: u32) {}
    /// A step ran (`error: None`) or failed.
    fn step_finished(&self, _plan_id: &PlanId, _index: u32, _error: Option<&str>) {}
    /// A plan finished executing, as done or failed.
    fn plan_finished(&self, _plan_id: &PlanId, _state: PlanState) {}
    /// An undo of one step succeeded (`error: None`) or was refused.
    fn undo_finished(&self, _plan_id: &PlanId, _index: u32, _error: Option<&str>) {}
}

/// Events that go nowhere.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoEvents;

impl EngineEvents for NoEvents {}

/// One reported event, as [`RecordingEvents`] keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum EngineEvent {
    /// See [`EngineEvents::plan_submitted`].
    PlanSubmitted { plan_id: PlanId, interactive: bool },
    /// See [`EngineEvents::plan_decided`].
    PlanDecided { plan_id: PlanId, state: PlanState },
    /// See [`EngineEvents::step_started`].
    StepStarted { plan_id: PlanId, index: u32 },
    /// See [`EngineEvents::step_finished`].
    StepFinished {
        plan_id: PlanId,
        index: u32,
        error: Option<String>,
    },
    /// See [`EngineEvents::plan_finished`].
    PlanFinished { plan_id: PlanId, state: PlanState },
    /// See [`EngineEvents::undo_finished`].
    UndoFinished {
        plan_id: PlanId,
        index: u32,
        error: Option<String>,
    },
}

/// Keeps every event in order, for tests.
#[derive(Debug, Default)]
pub struct RecordingEvents {
    events: Mutex<Vec<EngineEvent>>,
}

impl RecordingEvents {
    /// A copy of the events so far.
    pub fn events(&self) -> Vec<EngineEvent> {
        self.events
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    fn push(&self, event: EngineEvent) {
        self.events
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(event);
    }
}

impl EngineEvents for RecordingEvents {
    fn plan_submitted(&self, plan: &Plan, interactive: bool) {
        self.push(EngineEvent::PlanSubmitted {
            plan_id: plan.id.clone(),
            interactive,
        });
    }
    fn plan_decided(&self, plan_id: &PlanId, state: PlanState) {
        self.push(EngineEvent::PlanDecided {
            plan_id: plan_id.clone(),
            state,
        });
    }
    fn step_started(&self, plan_id: &PlanId, index: u32) {
        self.push(EngineEvent::StepStarted {
            plan_id: plan_id.clone(),
            index,
        });
    }
    fn step_finished(&self, plan_id: &PlanId, index: u32, error: Option<&str>) {
        self.push(EngineEvent::StepFinished {
            plan_id: plan_id.clone(),
            index,
            error: error.map(str::to_string),
        });
    }
    fn plan_finished(&self, plan_id: &PlanId, state: PlanState) {
        self.push(EngineEvent::PlanFinished {
            plan_id: plan_id.clone(),
            state,
        });
    }
    fn undo_finished(&self, plan_id: &PlanId, index: u32, error: Option<&str>) {
        self.push(EngineEvent::UndoFinished {
            plan_id: plan_id.clone(),
            index,
            error: error.map(str::to_string),
        });
    }
}

/// How an audited action ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AuditOutcome {
    /// It happened.
    Success,
    /// It was attempted and failed.
    Failure,
    /// It was stopped.
    Cancelled,
    /// It was refused (by the user or the path policy).
    Denied,
}

/// Where audit records go (ADR-011). The app forwards them to its
/// `AuditService`.
pub trait AuditSink: Send + Sync {
    /// Records one action. `operation` is `agents.<tool>`; `actor` is
    /// `user`, `agent:<runner>:<run-id>` or `mcp:<client>`.
    fn record(
        &self,
        operation: &str,
        actor: &str,
        privilege_elevated: bool,
        outcome: AuditOutcome,
        risk: Risk,
        detail: String,
    );
}

/// An audit sink that drops everything.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoAudit;

impl AuditSink for NoAudit {
    fn record(&self, _: &str, _: &str, _: bool, _: AuditOutcome, _: Risk, _: String) {}
}

/// One audit record, as [`RecordingAudit`] keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditEntry {
    /// `agents.<tool>`.
    pub operation: String,
    /// Who did it.
    pub actor: String,
    /// Whether it ran with administrator rights.
    pub privilege_elevated: bool,
    /// How it ended.
    pub outcome: AuditOutcome,
    /// Its risk.
    pub risk: Risk,
    /// A readable detail.
    pub detail: String,
}

/// Keeps every audit record in order, for tests.
#[derive(Debug, Default)]
pub struct RecordingAudit {
    entries: Mutex<Vec<AuditEntry>>,
}

impl RecordingAudit {
    /// A copy of the records so far.
    pub fn entries(&self) -> Vec<AuditEntry> {
        self.entries
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }
}

impl AuditSink for RecordingAudit {
    fn record(
        &self,
        operation: &str,
        actor: &str,
        privilege_elevated: bool,
        outcome: AuditOutcome,
        risk: Risk,
        detail: String,
    ) {
        self.entries
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(AuditEntry {
                operation: operation.to_string(),
                actor: actor.to_string(),
                privilege_elevated,
                outcome,
                risk,
                detail,
            });
    }
}

/// The audit operation name for a plan made by `tool`.
pub(crate) fn operation(tool: &str) -> String {
    format!("agents.{tool}")
}
