// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! The engine: one path for every tool call (ADR-003).
//!
//! [`Engine`] ties the [`ToolRegistry`], the [`AgentStore`], the
//! [`ApprovalQueue`] and the [`Executor`] together with the app's seams
//! ([`EngineEvents`], [`AuditSink`], [`ElevatedRunner`]):
//!
//! - a Read tool answers at once;
//! - a Change or Command tool plans; the draft is checked
//!   ([`ToolRegistry::check_draft`]), stored as a hashed [`Plan`], submitted
//!   to the queue and, once the user allows it, executed;
//! - every call is recorded in `tool_calls`.
//!
//! Plan states (store-enforced compare-and-set, see `store::plans`):
//!
//! ```text
//! Pending --approve--> Approved --execute--> Executing --> Done
//!    |                                           \------> Failed
//!    +--deny--> Denied
//!    +--expire--> Expired
//! ```
//!
//! Denied, Expired, Done and Failed are final. Undo does not change a plan's
//! state; it lives in the journal.

mod seams;

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

pub(crate) use seams::operation;
pub use seams::{
    AuditEntry, AuditOutcome, AuditSink, Clock, EngineEvent, EngineEvents, NoAudit, NoEvents,
    RecordingAudit, RecordingEvents, system_clock,
};

use crate::approval::{ApprovalQueue, QueueTiming, Submission, WaitMode};
use crate::error::ToolError;
use crate::exec::{ElevatedRunner, ExecutionReport, Executor, NoElevation, StepReport};
use crate::ids::{PlanId, RunId};
use crate::journal::{History, UndoReport};
use crate::plan::Plan;
use crate::policy::{FixedPolicy, PathPolicy, PolicySource};
use crate::registry::ToolRegistry;
use crate::store::{AgentStore, NewToolCall, PlanList, PlanRecord, PlanState};
use crate::tool::{Risk, Source, ToolCtx, ToolOutcome, ToolResult};

/// The actor of decisions and undos made in the app's own window.
pub const USER_ACTOR: &str = "user";

/// Everything an [`Engine`] is built from. [`EngineParts::new`] fills the
/// seams with their no-op stand-ins; replace what you need.
pub struct EngineParts {
    /// Tools and step handlers.
    pub registry: Arc<ToolRegistry>,
    /// The agents database.
    pub store: Arc<AgentStore>,
    /// Where the policy comes from for work the app starts itself (an
    /// approval nobody waits for, an execution, an undo). Asked at that
    /// moment, so a change of the agents' folders applies at once.
    pub policy: Arc<dyn PolicySource>,
    /// Where events go.
    pub events: Arc<dyn EngineEvents>,
    /// Where audit records go.
    pub audit: Arc<dyn AuditSink>,
    /// Runs administrator steps.
    pub elevated: Arc<dyn ElevatedRunner>,
    /// The time.
    pub clock: Clock,
    /// How waiting calls are timed.
    pub timing: QueueTiming,
}

impl EngineParts {
    /// Parts with a fixed `policy`, no events, no audit, no elevation and
    /// the real clock. Set [`EngineParts::policy`] to a [`PolicySource`]
    /// whose policy can change.
    pub fn new(
        registry: Arc<ToolRegistry>,
        store: Arc<AgentStore>,
        policy: Arc<PathPolicy>,
    ) -> Self {
        Self {
            registry,
            store,
            policy: Arc::new(FixedPolicy(policy)),
            events: Arc::new(NoEvents),
            audit: Arc::new(NoAudit),
            elevated: Arc::new(NoElevation),
            clock: system_clock(),
            timing: QueueTiming::default(),
        }
    }
}

/// What a plan-making tool call came to, as the agent is told.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanOutcome {
    /// The plan.
    pub plan_id: PlanId,
    /// Where it is now.
    pub state: PlanState,
    /// One sentence for the agent.
    pub summary: String,
    /// Every step and where it is.
    pub steps: Vec<StepReport>,
    /// What the executor stored, once it ran.
    pub result: Option<serde_json::Value>,
}

/// What a tool call produced.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "camelCase")]
pub enum CallOutcome {
    /// A Read tool's answer, or "nothing to do" from a Change or Command
    /// tool (no plan was made).
    Done(ToolResult),
    /// A Change or Command tool's plan, and what became of it.
    Plan(PlanOutcome),
}

/// What [`Engine::approve`] did.
#[derive(Debug, Clone, PartialEq)]
pub enum ApproveOutcome {
    /// A tool call was waiting for the decision; it runs the plan.
    HandedToWaiter(Box<PlanRecord>),
    /// Nobody was waiting, so the plan ran here.
    Executed(ExecutionReport),
}

/// The agent engine.
pub struct Engine {
    registry: Arc<ToolRegistry>,
    store: Arc<AgentStore>,
    policy: Arc<dyn PolicySource>,
    audit: Arc<dyn AuditSink>,
    clock: Clock,
    queue: ApprovalQueue,
    executor: Executor,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine")
            .field("registry", &self.registry)
            .finish_non_exhaustive()
    }
}

impl Engine {
    /// An engine from its parts.
    pub fn new(parts: EngineParts) -> Self {
        let queue = ApprovalQueue::new(
            parts.store.clone(),
            parts.events.clone(),
            parts.audit.clone(),
            parts.clock.clone(),
            parts.timing,
        );
        let executor = Executor::new(
            parts.registry.clone(),
            parts.store.clone(),
            parts.events,
            parts.audit.clone(),
            parts.elevated,
            parts.clock.clone(),
        );
        Self {
            registry: parts.registry,
            store: parts.store,
            policy: parts.policy,
            audit: parts.audit,
            clock: parts.clock,
            queue,
            executor,
        }
    }

    /// The approval queue.
    pub fn queue(&self) -> &ApprovalQueue {
        &self.queue
    }

    /// The executor.
    pub fn executor(&self) -> &Executor {
        &self.executor
    }

    /// The tools and step handlers (the MCP server lists tools from it).
    pub fn registry(&self) -> &Arc<ToolRegistry> {
        &self.registry
    }

    /// A context for work the app starts itself on behalf of `source`, with
    /// the policy in force now.
    fn app_ctx(&self, source: Source) -> ToolCtx {
        let policy = self.policy.snapshot(&source);
        ToolCtx::new(source, policy, (self.clock)())
    }

    /// Calls tool `name` for `ctx`. Read tools answer at once. Change and
    /// Command tools plan; the plan is stored, submitted in `mode` (with
    /// `progress` called while waiting) and executed once allowed. Every call
    /// is recorded.
    pub fn call_tool(
        &self,
        ctx: &ToolCtx,
        name: &str,
        args: serde_json::Value,
        mode: WaitMode,
        progress: &mut dyn FnMut(Duration),
    ) -> Result<CallOutcome, ToolError> {
        let started = Instant::now();
        let at_ms = (self.clock)();
        let result = self.call_inner(ctx, name, args.clone(), mode, progress);
        if let Err(ToolError::Policy(_)) = &result {
            let risk = self
                .registry
                .find(name)
                .map(|tool| Risk::from_tier(tool.spec().tier, tool.spec().needs_admin))
                .unwrap_or(Risk::Low);
            // The path stays out of the audit detail.
            self.audit.record(
                &operation(name),
                &ctx.source.actor(),
                false,
                AuditOutcome::Denied,
                risk,
                "The path policy refused the call.".into(),
            );
        }
        let (outcome, plan_id, ok) = match &result {
            Ok(CallOutcome::Done(done)) => (done.summary.clone(), None, true),
            Ok(CallOutcome::Plan(plan)) => (
                plan.summary.clone(),
                Some(plan.plan_id.clone()),
                plan.state != PlanState::Failed,
            ),
            Err(err) => (err.to_string(), None, false),
        };
        let run_id: Option<RunId> = match &ctx.source {
            Source::Run { run_id, .. } => Some(run_id.clone()),
            Source::External { .. } => None,
        };
        let call = NewToolCall {
            run_id,
            actor: ctx.source.actor(),
            tool: name.to_string(),
            args,
            outcome,
            plan_id,
            at_ms,
            duration_ms: i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX),
            ok,
        };
        if self.store.record_tool_call(&call).is_err() {
            // The call itself happened; losing its history row must not
            // hide its result from the agent.
            tracing::warn!(tool = name, "a tool call could not be recorded");
        }
        result
    }

    fn call_inner(
        &self,
        ctx: &ToolCtx,
        name: &str,
        args: serde_json::Value,
        mode: WaitMode,
        progress: &mut dyn FnMut(Duration),
    ) -> Result<CallOutcome, ToolError> {
        let draft = match self.registry.call(name, ctx, args.clone())? {
            ToolOutcome::Done(result) => return Ok(CallOutcome::Done(result)),
            ToolOutcome::Plan(draft) => draft,
        };
        // `ToolRegistry::call` has checked the draft against the tool's spec.
        let plan = Plan::new(draft, ctx.source.clone(), name, args, (self.clock)())?;
        let submission = self.queue.submit(plan, mode, &ctx.cancel, progress)?;
        let plan_id = submission.plan_id().clone();
        let (state, summary) = match &submission {
            Submission::Approved { .. } => {
                let report = self.executor.execute(ctx, &plan_id)?;
                let summary = match &report.error {
                    None => format!("Done: plan {plan_id} ran every step."),
                    Some(why) => format!("Plan {plan_id} stopped: {why}"),
                };
                return Ok(CallOutcome::Plan(PlanOutcome {
                    plan_id,
                    state: report.state,
                    summary,
                    steps: report.steps,
                    result: report.result,
                }));
            }
            Submission::Denied { reason, .. } => (
                PlanState::Denied,
                match reason {
                    Some(reason) => format!("The user denied plan {plan_id}: {reason}"),
                    None => format!("The user denied plan {plan_id}."),
                },
            ),
            Submission::Expired { .. } => (
                PlanState::Expired,
                format!("Plan {plan_id} expired before the user decided."),
            ),
            Submission::StillPending { .. } => (
                PlanState::Pending,
                format!(
                    "Waiting for the user; plan {plan_id} is in Pending; call plan_status to see when it is decided."
                ),
            ),
            Submission::Queued { .. } => (
                PlanState::Pending,
                format!("Queued as plan {plan_id} for the user to review."),
            ),
            Submission::Cancelled { .. } => (
                PlanState::Denied,
                format!("The run was stopped, so plan {plan_id} was denied."),
            ),
        };
        let record = self.executor.plan(&plan_id)?;
        // A stopped run's plan is denied unless the user decided at that very
        // moment; report what the store says.
        let state = match submission {
            Submission::Cancelled { .. } => record.state,
            _ => state,
        };
        Ok(CallOutcome::Plan(PlanOutcome {
            plan_id,
            state,
            summary,
            steps: self.executor.step_reports(&record)?,
            result: None,
        }))
    }

    /// Allows a pending plan as `by` (normally [`USER_ACTOR`]); `hash` is the
    /// hash of the plan the user was shown. If a tool call waits for it, that
    /// call runs it; otherwise it runs here.
    ///
    /// **For the user's UI only.** This must never be reachable from an agent
    /// (no MCP tool, no runner path may call it; task T1.9 enforces that MCP
    /// exposes no approve path): the user's decision is the safety control.
    pub fn approve(
        &self,
        plan_id: &PlanId,
        hash: &str,
        by: &str,
    ) -> Result<ApproveOutcome, ToolError> {
        let approval = self.queue.approve(plan_id, hash, by)?;
        if approval.claimed_by_waiter {
            return Ok(ApproveOutcome::HandedToWaiter(Box::new(approval.record)));
        }
        let ctx = self.app_ctx(approval.record.plan.source.clone());
        Ok(ApproveOutcome::Executed(
            self.executor.execute(&ctx, plan_id)?,
        ))
    }

    /// Refuses a pending plan as `by`.
    ///
    /// **For the user's UI only**; never reachable from an agent (see
    /// [`Engine::approve`]).
    pub fn deny(
        &self,
        plan_id: &PlanId,
        by: &str,
        reason: Option<&str>,
    ) -> Result<PlanRecord, ToolError> {
        self.queue.deny(plan_id, by, reason)
    }

    /// Runs an approved plan nobody ran yet (e.g. after the helper timed
    /// out), with the app's policy.
    pub fn execute(&self, plan_id: &PlanId) -> Result<ExecutionReport, ToolError> {
        let record = self.executor.plan(plan_id)?;
        let ctx = self.app_ctx(record.plan.source);
        self.executor.execute(&ctx, plan_id)
    }

    /// Undoes every undoable done step of a plan, last first, as `by`.
    ///
    /// **For the user's UI only**; never reachable from an agent (see
    /// [`Engine::approve`]).
    pub fn undo_plan(&self, plan_id: &PlanId, by: &str) -> Result<UndoReport, ToolError> {
        let record = self.executor.plan(plan_id)?;
        let ctx = self.app_ctx(record.plan.source);
        self.executor.undo_plan(&ctx, plan_id, by)
    }

    /// Undoes one step of a plan, as `by`.
    ///
    /// **For the user's UI only**; never reachable from an agent (see
    /// [`Engine::approve`]).
    pub fn undo_step(
        &self,
        plan_id: &PlanId,
        index: u32,
        by: &str,
    ) -> Result<UndoReport, ToolError> {
        let record = self.executor.plan(plan_id)?;
        let ctx = self.app_ctx(record.plan.source);
        self.executor.undo_step(&ctx, plan_id, index, by)
    }

    /// The newest `limit` plans with where each step is.
    pub fn history(&self, limit: usize) -> Result<History, ToolError> {
        self.executor.history(limit)
    }

    /// The plans waiting for the user.
    pub fn pending(&self) -> Result<PlanList, ToolError> {
        self.queue.pending()
    }

    /// Expires pending plans whose 24 hours are up.
    pub fn expire_due(&self) -> Result<Vec<PlanId>, ToolError> {
        self.queue.expire_due((self.clock)())
    }

    /// At start-up: plans a crash left Executing become Failed, their
    /// unfinished steps [`StepStatus::Unsure`](crate::exec::StepStatus::Unsure).
    pub fn recover_interrupted(&self) -> Result<Vec<PlanId>, ToolError> {
        self.executor.recover_interrupted()
    }

    /// The store, for the parts of the app that read history directly.
    pub fn store(&self) -> &Arc<AgentStore> {
        &self.store
    }
}

#[cfg(test)]
mod tests;
