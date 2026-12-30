// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! The approval queue: plans wait here for the user (ADR-004, ADR-005).
//!
//! [`ApprovalQueue::submit`] stores a plan as Pending. In
//! [`WaitMode::Interactive`] the caller (a tool call) blocks until the user
//! decides, the wait passes, or the run is cancelled, with a progress call
//! every 15 s so the MCP client does not time out. In [`WaitMode::Queue`]
//! (background runs) it returns at once.
//!
//! Decisions go through the store's compare-and-set transitions, so a plan
//! is decided once, whatever races. [`ApprovalQueue::approve`] checks that
//! the hash the user was shown is the stored one. A woken waiter is handed
//! the decision under the waiter lock, so exactly one side, the waiter or
//! the approver, goes on to execute an approved plan (see
//! [`Approval::claimed_by_waiter`]).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::engine::{AuditOutcome, AuditSink, Clock, EngineEvents, operation};
use crate::error::ToolError;
use crate::ids::PlanId;
use crate::plan::Plan;
use crate::store::{AgentStore, PlanList, PlanRecord, PlanState, PlanUpdate, StoreError};

/// How often a waiting call reports progress (ADR-005).
pub const PROGRESS_EVERY: Duration = Duration::from_secs(15);

/// How often a waiting call looks at its run's cancel flag.
pub const CANCEL_POLL: Duration = Duration::from_millis(100);

/// The actor recorded for decisions the engine makes itself (expiry).
pub const SYSTEM_ACTOR: &str = "system";

/// The reason a plan is denied when the run waiting for it is stopped.
pub const RUN_STOPPED: &str = "The run that asked for it was stopped.";

/// How long a submitting call waits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitMode {
    /// Block until the user decides, at most `wait`.
    Interactive {
        /// The longest wait (`approvalWaitMinutes`, default 10 minutes).
        wait: Duration,
    },
    /// Return at once; the plan waits in Pending (background runs).
    Queue,
}

/// What came of a submitted plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Submission {
    /// The user allowed it; the caller executes it.
    Approved { plan_id: PlanId },
    /// The user said no.
    Denied {
        plan_id: PlanId,
        reason: Option<String>,
    },
    /// Nobody decided before it expired.
    Expired { plan_id: PlanId },
    /// The wait passed; the plan stays Pending for the user.
    StillPending { plan_id: PlanId },
    /// Queue mode: stored as Pending, nobody waits.
    Queued { plan_id: PlanId },
    /// The run was stopped while waiting; the plan was denied with
    /// [`RUN_STOPPED`] (unless the user decided at the same moment).
    Cancelled { plan_id: PlanId },
}

impl Submission {
    /// The plan concerned.
    pub fn plan_id(&self) -> &PlanId {
        match self {
            Self::Approved { plan_id }
            | Self::Denied { plan_id, .. }
            | Self::Expired { plan_id }
            | Self::StillPending { plan_id }
            | Self::Queued { plan_id }
            | Self::Cancelled { plan_id } => plan_id,
        }
    }
}

/// The result of [`ApprovalQueue::approve`].
#[derive(Debug, Clone, PartialEq)]
pub struct Approval {
    /// The plan, now Approved.
    pub record: PlanRecord,
    /// A tool call was waiting and was handed the decision: it executes the
    /// plan. When `false`, nobody waits and the approver must execute it.
    pub claimed_by_waiter: bool,
}

/// How a waiting call is timed; tests shorten it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueueTiming {
    /// Interval between progress calls.
    pub progress_every: Duration,
    /// Interval between looks at the cancel flag.
    pub cancel_poll: Duration,
}

impl Default for QueueTiming {
    fn default() -> Self {
        Self {
            progress_every: PROGRESS_EVERY,
            cancel_poll: CANCEL_POLL,
        }
    }
}

/// Why a plan could not be denied.
enum DenyError {
    /// It was already decided (lost a race).
    Decided(ToolError),
    /// Anything else.
    Other(ToolError),
}

/// A decision handed to a waiting call.
#[derive(Debug, Clone)]
enum Decision {
    Approved,
    Denied(Option<String>),
    Expired,
}

/// Pending plans and the calls waiting for them.
pub struct ApprovalQueue {
    store: Arc<AgentStore>,
    events: Arc<dyn EngineEvents>,
    audit: Arc<dyn AuditSink>,
    clock: Clock,
    timing: QueueTiming,
    /// Waiting calls by plan; `Some` once decided.
    waiters: Mutex<HashMap<PlanId, Option<Decision>>>,
    woken: Condvar,
}

impl std::fmt::Debug for ApprovalQueue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApprovalQueue")
            .field("timing", &self.timing)
            .finish_non_exhaustive()
    }
}

impl ApprovalQueue {
    /// A queue on `store`.
    pub fn new(
        store: Arc<AgentStore>,
        events: Arc<dyn EngineEvents>,
        audit: Arc<dyn AuditSink>,
        clock: Clock,
        timing: QueueTiming,
    ) -> Self {
        Self {
            store,
            events,
            audit,
            clock,
            timing,
            waiters: Mutex::new(HashMap::new()),
            woken: Condvar::new(),
        }
    }

    fn waiters(&self) -> MutexGuard<'_, HashMap<PlanId, Option<Decision>>> {
        self.waiters.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Stores `plan` as Pending and, in interactive mode, waits for the
    /// decision. `progress` is called with the time waited every
    /// [`QueueTiming::progress_every`]; `cancel` is the run's flag.
    pub fn submit(
        &self,
        plan: Plan,
        mode: WaitMode,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(Duration),
    ) -> Result<Submission, ToolError> {
        let plan_id = plan.id.clone();
        if let WaitMode::Interactive { .. } = mode {
            // Registered before the plan is visible, so an instant decision
            // finds the waiter.
            self.waiters().insert(plan_id.clone(), None);
        }
        if let Err(err) = self.store.insert_plan(&plan) {
            self.waiters().remove(&plan_id);
            return Err(err.into());
        }
        self.events
            .plan_submitted(&plan, matches!(mode, WaitMode::Interactive { .. }));
        let wait = match mode {
            WaitMode::Queue => return Ok(Submission::Queued { plan_id }),
            WaitMode::Interactive { wait } => wait,
        };

        let started = Instant::now();
        let mut next_progress = self.timing.progress_every;
        loop {
            let mut waiters = self.waiters();
            if let Some(Some(decision)) = waiters.get(&plan_id) {
                let decision = decision.clone();
                waiters.remove(&plan_id);
                return Ok(match decision {
                    Decision::Approved => Submission::Approved { plan_id },
                    Decision::Denied(reason) => Submission::Denied { plan_id, reason },
                    Decision::Expired => Submission::Expired { plan_id },
                });
            }
            let elapsed = started.elapsed();
            if cancel.load(Ordering::Relaxed) {
                waiters.remove(&plan_id);
                drop(waiters);
                // The agent that would use the result is gone: approving the
                // stale request later would be a trap. Lost to a decision made
                // at the same moment, the decision stands.
                match self.decide_denied(
                    &plan_id,
                    &plan.source.actor(),
                    Some(RUN_STOPPED),
                    AuditOutcome::Cancelled,
                ) {
                    Ok(_) | Err(DenyError::Decided(_)) => {}
                    Err(DenyError::Other(err)) => return Err(err),
                }
                return Ok(Submission::Cancelled { plan_id });
            }
            if elapsed >= wait {
                waiters.remove(&plan_id);
                return Ok(Submission::StillPending { plan_id });
            }
            if elapsed >= next_progress {
                drop(waiters);
                progress(elapsed);
                next_progress += self.timing.progress_every;
                continue;
            }
            let nap = (wait - elapsed)
                .min(next_progress - elapsed)
                .min(self.timing.cancel_poll);
            let _ = self
                .woken
                .wait_timeout(waiters, nap)
                .unwrap_or_else(|p| p.into_inner());
        }
    }

    /// Whether an agent's call is blocked waiting for the user's answer on
    /// `plan_id` right now (an interactive submission whose wait has not
    /// passed). False for queued plans, and once the wait passed or the
    /// plan was decided.
    pub fn is_interactive(&self, plan_id: &PlanId) -> bool {
        matches!(self.waiters().get(plan_id), Some(None))
    }

    /// Hands `decision` to the call waiting for `plan_id`, if any.
    fn hand_to_waiter(&self, plan_id: &PlanId, decision: Decision) -> bool {
        let mut waiters = self.waiters();
        let claimed = match waiters.get_mut(plan_id) {
            Some(slot @ None) => {
                *slot = Some(decision);
                true
            }
            _ => false,
        };
        drop(waiters);
        self.woken.notify_all();
        claimed
    }

    /// The pending plan `plan_id`, expiring it first if its time is up.
    fn pending_plan(&self, plan_id: &PlanId) -> Result<PlanRecord, ToolError> {
        let record = self
            .store
            .get_plan(plan_id)?
            .ok_or_else(|| ToolError::NotFound(format!("The plan {plan_id}")))?;
        if record.state != PlanState::Pending {
            return Err(ToolError::Failed(format!(
                "The plan is {}, so it can no longer be decided.",
                record.state
            )));
        }
        if record.plan.is_expired((self.clock)()) {
            self.expire(&record)?;
            return Err(ToolError::Failed(
                "The plan expired before it was decided; ask the agent to plan again.".into(),
            ));
        }
        Ok(record)
    }

    /// Allows the pending plan `plan_id` as user `by`. `hash` must be the
    /// hash of the plan the user was shown (ADR-004); otherwise nothing is
    /// approved. For the user's UI only, like [`ApprovalQueue::deny`]: never
    /// reachable from an agent.
    pub fn approve(&self, plan_id: &PlanId, hash: &str, by: &str) -> Result<Approval, ToolError> {
        let record = self.pending_plan(plan_id)?;
        if record.plan.hash != hash {
            return Err(ToolError::Failed(
                "The plan is not the one you were shown; review it again before allowing it."
                    .into(),
            ));
        }
        let update = PlanUpdate {
            at_ms: (self.clock)(),
            decided_by: Some(by.to_string()),
            ..PlanUpdate::default()
        };
        let record = self
            .store
            .transition_plan(plan_id, &[PlanState::Pending], PlanState::Approved, &update)
            .map_err(decided_elsewhere)?;
        self.audit.record(
            &operation(&record.plan.tool),
            by,
            false,
            AuditOutcome::Success,
            record.plan.risk(),
            format!("Allowed plan {plan_id}: {}", record.plan.summary),
        );
        self.events.plan_decided(plan_id, PlanState::Approved);
        let claimed_by_waiter = self.hand_to_waiter(plan_id, Decision::Approved);
        Ok(Approval {
            record,
            claimed_by_waiter,
        })
    }

    /// Refuses the pending plan `plan_id` as user `by`.
    pub fn deny(
        &self,
        plan_id: &PlanId,
        by: &str,
        reason: Option<&str>,
    ) -> Result<PlanRecord, ToolError> {
        self.decide_denied(plan_id, by, reason, AuditOutcome::Denied)
            .map_err(|err| match err {
                DenyError::Decided(err) | DenyError::Other(err) => err,
            })
    }

    /// Moves a pending plan to Denied, audits it with `outcome` and wakes
    /// its waiter.
    fn decide_denied(
        &self,
        plan_id: &PlanId,
        by: &str,
        reason: Option<&str>,
        outcome: AuditOutcome,
    ) -> Result<PlanRecord, DenyError> {
        let update = PlanUpdate {
            at_ms: (self.clock)(),
            decided_by: Some(by.to_string()),
            result: Some(serde_json::json!({ "reason": reason })),
            ..PlanUpdate::default()
        };
        let record = self
            .store
            .transition_plan(plan_id, &[PlanState::Pending], PlanState::Denied, &update)
            .map_err(|err| match err {
                StoreError::WrongState { .. } => DenyError::Decided(decided_elsewhere(err)),
                StoreError::NotFound(what) => DenyError::Other(ToolError::NotFound(what)),
                other => DenyError::Other(other.into()),
            })?;
        let detail = match reason {
            Some(reason) => format!("Denied plan {plan_id}: {} ({reason})", record.plan.summary),
            None => format!("Denied plan {plan_id}: {}", record.plan.summary),
        };
        self.audit.record(
            &operation(&record.plan.tool),
            by,
            false,
            outcome,
            record.plan.risk(),
            detail,
        );
        self.events.plan_decided(plan_id, PlanState::Denied);
        self.hand_to_waiter(plan_id, Decision::Denied(reason.map(str::to_string)));
        Ok(record)
    }

    fn expire(&self, record: &PlanRecord) -> Result<bool, ToolError> {
        let update = PlanUpdate {
            at_ms: (self.clock)(),
            decided_by: Some(SYSTEM_ACTOR.into()),
            ..PlanUpdate::default()
        };
        match self.store.transition_plan(
            &record.plan.id,
            &[PlanState::Pending],
            PlanState::Expired,
            &update,
        ) {
            Ok(_) => {
                self.events
                    .plan_decided(&record.plan.id, PlanState::Expired);
                self.hand_to_waiter(&record.plan.id, Decision::Expired);
                Ok(true)
            }
            // Decided in the meantime: nothing to expire.
            Err(StoreError::WrongState { .. }) => Ok(false),
            Err(err) => Err(err.into()),
        }
    }

    /// Moves every pending plan whose time is up at `now_ms` to Expired;
    /// returns their ids.
    pub fn expire_due(&self, now_ms: i64) -> Result<Vec<PlanId>, ToolError> {
        let mut expired = Vec::new();
        for record in self.store.list_plans(&[PlanState::Pending])?.plans {
            if record.plan.is_expired(now_ms) && self.expire(&record)? {
                expired.push(record.plan.id);
            }
        }
        Ok(expired)
    }

    /// The plans waiting for the user, oldest first, with the ids of any
    /// that were changed outside the app.
    pub fn pending(&self) -> Result<PlanList, ToolError> {
        Ok(self.store.list_plans(&[PlanState::Pending])?)
    }
}

/// A lost compare-and-set race, as a readable error.
fn decided_elsewhere(err: StoreError) -> ToolError {
    match err {
        StoreError::WrongState { actual, .. } => ToolError::Failed(format!(
            "The plan is {actual}, so it can no longer be decided."
        )),
        other => other.into(),
    }
}
