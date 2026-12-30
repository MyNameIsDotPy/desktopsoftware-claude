// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! The executor: runs the steps of an approved plan (ADR-004, ADR-009).
//!
//! [`Executor::execute`] moves the plan from Approved to Executing (a
//! compare-and-set, so a plan runs once), then for each step in order:
//!
//! 1. stops cleanly if the run was cancelled;
//! 2. re-checks the fingerprints of the paths the step uses ("This changed
//!    since you approved it: `<path>`");
//! 3. finds the step's [`StepHandler`](crate::StepHandler) (an unknown kind fails);
//! 4. writes the journal row `started` **before** the step runs;
//! 5. runs it: in the plan's [`ElevatedSession`] when the handler says it
//!    needs administrator rights (opened on the first such step, one prompt
//!    per plan, closed when the plan ends), else in-process;
//! 6. marks the row `done` with the returned undo data, or `failed`.
//!
//! The first failure stops the plan (Failed); later steps never run, the
//! steps done so far stay done (and undoable). When every step ran the plan
//! is Done. The audit record and `plan_finished` follow either way.
//!
//! Fingerprints: a plan carries one list for all its steps. A fingerprint is
//! checked right before the first step whose parameters name its path
//! (earlier steps of the same plan may legitimately change it afterwards);
//! a fingerprint no step names is checked before the first step.
//!
//! Path policy: each [`StepHandler`](crate::StepHandler) re-checks its own
//! paths with `ctx.check_read` / `ctx.check_write` when it runs, since only
//! the handler knows which parameters are paths and how it uses them.

use std::collections::HashSet;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use serde::{Deserialize, Serialize};

use crate::engine::{AuditOutcome, AuditSink, Clock, EngineEvents, operation};
use crate::error::ToolError;
use crate::fingerprint::Fingerprint;
use crate::ids::PlanId;
use crate::plan::{Plan, Step};
use crate::registry::ToolRegistry;
use crate::store::{AgentStore, JournalState, PlanRecord, PlanState, PlanUpdate, StoreError};
use crate::tool::ToolCtx;

/// Starts the elevated helper for one plan (ADR-007, task T1.14): one
/// administrator prompt per plan, not per step.
///
/// The executor opens a session lazily, on the first step of a plan that
/// needs administrator rights, reuses it for that plan's later admin steps
/// and drops it when the plan ends. Steps that do not need administrator
/// rights never go to the helper (least privilege). The executor writes
/// every journal row itself; a session only performs (or undoes) steps.
pub trait ElevatedRunner: Send + Sync {
    /// Starts the helper for `plan` (this is where the user sees the
    /// administrator prompt). A refused prompt or a missing helper is a
    /// readable error; the plan then fails at the step that needed it.
    fn open(&self, plan: &Plan) -> Result<Box<dyn ElevatedSession>, ToolError>;
}

/// The elevated helper, open for one plan. Dropping it closes the helper.
pub trait ElevatedSession {
    /// Performs one step of the plan with administrator rights; returns its
    /// undo data.
    fn run_step(&mut self, step: &Step) -> Result<serde_json::Value, ToolError>;

    /// Undoes one step of the plan with administrator rights, from its
    /// journal data. Must refuse if the target is no longer as the step
    /// left it.
    fn undo_step(&mut self, step: &Step, journal: &serde_json::Value) -> Result<(), ToolError>;
}

/// The audit actor of [`Executor::recover_interrupted`].
pub const RECOVERY_ACTOR: &str = "app";

/// The stand-in until the elevated helper exists: opening a session fails
/// with a readable reason.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoElevation;

/// The message of [`NoElevation`].
pub const NO_ELEVATION: &str =
    "This step needs administrator rights, and the elevated helper is not available yet.";

impl ElevatedRunner for NoElevation {
    fn open(&self, _: &Plan) -> Result<Box<dyn ElevatedSession>, ToolError> {
        Err(ToolError::Failed(NO_ELEVATION.into()))
    }
}

/// The plan's elevated session, opened on first use.
pub(crate) struct LazySession<'a> {
    runner: &'a dyn ElevatedRunner,
    plan: &'a Plan,
    session: Option<Box<dyn ElevatedSession>>,
}

impl<'a> LazySession<'a> {
    pub(crate) fn new(runner: &'a dyn ElevatedRunner, plan: &'a Plan) -> Self {
        Self {
            runner,
            plan,
            session: None,
        }
    }

    /// The open session, opening it now if this is the first admin step.
    pub(crate) fn get(&mut self) -> Result<&mut dyn ElevatedSession, ToolError> {
        if self.session.is_none() {
            self.session = Some(self.runner.open(self.plan)?);
        }
        match self.session.as_deref_mut() {
            Some(session) => Ok(session),
            None => Err(ToolError::Failed(NO_ELEVATION.into())),
        }
    }
}

/// Where one step of a plan is, for reports and the history.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StepStatus {
    /// Not run (the plan stopped earlier, or has not run yet).
    NotRun,
    /// Running now.
    Running,
    /// Started, but the app stopped before it finished: check it by hand.
    /// Never undone automatically.
    Unsure,
    /// Ran.
    Done,
    /// Failed.
    Failed,
    /// Ran and was undone.
    Undone,
}

/// One step in a report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StepReport {
    /// The step's index.
    pub index: u32,
    /// What it does.
    pub describe: String,
    /// Whether it can be undone.
    pub undoable: bool,
    /// Where it is.
    pub status: StepStatus,
    /// Why it failed.
    pub error: Option<String>,
}

/// What an execution did.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionReport {
    /// The plan.
    pub plan_id: PlanId,
    /// Done or Failed.
    pub state: PlanState,
    /// Every step of the plan.
    pub steps: Vec<StepReport>,
    /// Why the plan stopped.
    pub error: Option<String>,
    /// What was stored as the plan's result.
    pub result: Option<serde_json::Value>,
}

/// Runs approved plans and undoes their steps.
pub struct Executor {
    pub(crate) registry: Arc<ToolRegistry>,
    pub(crate) store: Arc<AgentStore>,
    pub(crate) events: Arc<dyn EngineEvents>,
    pub(crate) audit: Arc<dyn AuditSink>,
    pub(crate) elevated: Arc<dyn ElevatedRunner>,
    pub(crate) clock: Clock,
    /// Plans being executed or undone in this process right now.
    busy: Mutex<HashSet<PlanId>>,
}

impl std::fmt::Debug for Executor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Executor").finish_non_exhaustive()
    }
}

/// Marks a plan busy while it lives.
pub(crate) struct BusyGuard<'a> {
    set: &'a Mutex<HashSet<PlanId>>,
    id: PlanId,
}

impl Drop for BusyGuard<'_> {
    fn drop(&mut self) {
        lock(self.set).remove(&self.id);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|p| p.into_inner())
}

impl Executor {
    /// An executor running steps through `registry`'s handlers.
    pub fn new(
        registry: Arc<ToolRegistry>,
        store: Arc<AgentStore>,
        events: Arc<dyn EngineEvents>,
        audit: Arc<dyn AuditSink>,
        elevated: Arc<dyn ElevatedRunner>,
        clock: Clock,
    ) -> Self {
        Self {
            registry,
            store,
            events,
            audit,
            elevated,
            clock,
            busy: Mutex::new(HashSet::new()),
        }
    }

    /// Marks `id` busy, or says it already is.
    pub(crate) fn claim(&self, id: &PlanId) -> Result<BusyGuard<'_>, ToolError> {
        if !lock(&self.busy).insert(id.clone()) {
            return Err(ToolError::Failed(
                "The plan is already being run or undone.".into(),
            ));
        }
        Ok(BusyGuard {
            set: &self.busy,
            id: id.clone(),
        })
    }

    /// Whether `id` is being executed or undone in this process.
    pub(crate) fn is_busy(&self, id: &PlanId) -> bool {
        lock(&self.busy).contains(id)
    }

    /// Runs the approved plan `plan_id` with `ctx` (the run's policy and
    /// cancel flag). `Err` only when it could not start (not approved, not
    /// found, changed outside the app); a failing step gives a report with
    /// state Failed.
    pub fn execute(&self, ctx: &ToolCtx, plan_id: &PlanId) -> Result<ExecutionReport, ToolError> {
        let _busy = self.claim(plan_id)?;
        // Roots are re-checked once per execution, never trusted from
        // planning (the user may have taken minutes to decide).
        let ctx = &ctx.with_fresh_checks();
        let update = PlanUpdate {
            at_ms: (self.clock)(),
            ..PlanUpdate::default()
        };
        let record = self
            .store
            .transition_plan(
                plan_id,
                &[PlanState::Approved],
                PlanState::Executing,
                &update,
            )
            .map_err(|err| match err {
                StoreError::WrongState { actual, .. } => ToolError::Failed(format!(
                    "The plan is {actual}; only an approved plan can run."
                )),
                other => other.into(),
            })?;
        let plan = &record.plan;
        let mut steps: Vec<StepReport> = plan
            .steps
            .iter()
            .map(|s| StepReport {
                index: s.index,
                describe: s.describe.clone(),
                undoable: s.undoable,
                status: StepStatus::NotRun,
                error: None,
            })
            .collect();

        let checks = fingerprint_schedule(plan);
        // Opened on the first admin step, closed when it drops below.
        let mut elevated = LazySession::new(self.elevated.as_ref(), plan);
        let mut failure: Option<ToolError> = None;
        // What the handlers let the agent see of their steps (ADR-005a).
        let mut outputs: Vec<serde_json::Value> = Vec::new();
        for (i, step) in plan.steps.iter().enumerate() {
            if ctx.is_cancelled() {
                failure = Some(ToolError::Cancelled);
                break;
            }
            if let Some(changed) = checks[i].iter().find(|fp| !fp.matches_now()) {
                failure = Some(ToolError::Failed(format!(
                    "This changed since you approved it: {}",
                    changed.path.display()
                )));
                break;
            }
            match self.run_step(ctx, plan, step, &mut elevated) {
                Ok(output) => {
                    steps[i].status = StepStatus::Done;
                    if let Some(output) = output {
                        outputs.push(serde_json::json!({ "index": step.index, "output": output }));
                    }
                }
                Err(err) => {
                    steps[i].status = StepStatus::Failed;
                    steps[i].error = Some(err.to_string());
                    failure = Some(err);
                    break;
                }
            }
        }
        // The helper closes before the plan is reported finished.
        drop(elevated);

        let ran = steps
            .iter()
            .filter(|s| s.status == StepStatus::Done)
            .count();
        let mut result = serde_json::json!({ "stepsDone": ran, "steps": plan.steps.len() });
        if !outputs.is_empty() {
            result["outputs"] = serde_json::Value::Array(outputs);
        }
        let (state, error, outcome) = match &failure {
            None => (PlanState::Done, None, AuditOutcome::Success),
            Some(ToolError::Cancelled) => (
                PlanState::Failed,
                Some(ToolError::Cancelled.to_string()),
                AuditOutcome::Cancelled,
            ),
            Some(err) => (
                PlanState::Failed,
                Some(err.to_string()),
                AuditOutcome::Failure,
            ),
        };
        let update = PlanUpdate {
            at_ms: (self.clock)(),
            result: Some(result.clone()),
            error: error.clone(),
            ..PlanUpdate::default()
        };
        self.store
            .transition_plan(plan_id, &[PlanState::Executing], state, &update)?;
        let detail = match &error {
            None => format!("Ran plan {plan_id}: {} ({ran} steps)", plan.summary),
            Some(why) => format!(
                "Plan {plan_id} stopped after {ran} of {} steps: {why}",
                plan.steps.len()
            ),
        };
        self.audit.record(
            &operation(&plan.tool),
            &plan.source.actor(),
            plan.needs_admin,
            outcome,
            plan.risk(),
            detail,
        );
        self.events.plan_finished(plan_id, state);
        Ok(ExecutionReport {
            plan_id: plan_id.clone(),
            state,
            steps,
            error,
            result: Some(result),
        })
    }

    /// Journals and runs one step: in the plan's elevated session if the
    /// handler says it needs administrator rights, in-process otherwise.
    /// Returns what the agent may see of it
    /// ([`StepHandler::agent_result`](crate::StepHandler::agent_result)).
    fn run_step(
        &self,
        ctx: &ToolCtx,
        plan: &Plan,
        step: &Step,
        elevated: &mut LazySession<'_>,
    ) -> Result<Option<serde_json::Value>, ToolError> {
        let handler = self.registry.step_handler(&step.kind).ok_or_else(|| {
            ToolError::Failed(format!("No handler runs steps of kind \"{}\".", step.kind))
        })?;
        let admin = handler.needs_admin(step);
        // Manifest first (ADR-009): the row exists before anything changes.
        let row = self.store.append_journal(
            &plan.id,
            step.index,
            &step.kind,
            &serde_json::Value::Null,
            (self.clock)(),
        )?;
        self.events.step_started(&plan.id, step.index);
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            if admin {
                elevated.get()?.run_step(step)
            } else {
                handler.run(ctx, step)
            }
        }))
        .unwrap_or_else(|_| {
            Err(ToolError::Failed(
                "The step stopped unexpectedly; check what it touched.".into(),
            ))
        });
        let now = (self.clock)();
        match outcome {
            Ok(data) => {
                self.store
                    .update_journal(row, JournalState::Done, Some(&data), now)?;
                self.events.step_finished(&plan.id, step.index, None);
                // The step is done; a handler that fails to summarise it
                // only loses the summary.
                Ok(
                    catch_unwind(AssertUnwindSafe(|| handler.agent_result(step, &data)))
                        .ok()
                        .flatten(),
                )
            }
            Err(err) => {
                let message = err.to_string();
                self.store.update_journal(
                    row,
                    JournalState::Failed,
                    Some(&serde_json::json!({ "error": message })),
                    now,
                )?;
                self.events
                    .step_finished(&plan.id, step.index, Some(&message));
                Err(err)
            }
        }
    }

    /// Marks plans left Executing by a crash as Failed. Call once at start-up,
    /// before anything executes. Their `started` journal rows stay as they
    /// are and show as [`StepStatus::Unsure`]; nothing is undone.
    pub fn recover_interrupted(&self) -> Result<Vec<PlanId>, ToolError> {
        let mut recovered = Vec::new();
        for record in self.store.list_plans(&[PlanState::Executing])?.plans {
            if self.is_busy(&record.plan.id) {
                continue;
            }
            let update = PlanUpdate {
                at_ms: (self.clock)(),
                error: Some(
                    "The app stopped while this plan ran; check the steps marked unsure.".into(),
                ),
                ..PlanUpdate::default()
            };
            let Ok(failed) = self.store.transition_plan(
                &record.plan.id,
                &[PlanState::Executing],
                PlanState::Failed,
                &update,
            ) else {
                continue;
            };
            let plan = &failed.plan;
            let unsure: Vec<String> = self
                .step_reports(&failed)
                .unwrap_or_default()
                .into_iter()
                .filter(|s| s.status == StepStatus::Unsure)
                .map(|s| format!("step {}: {}", s.index + 1, s.describe))
                .collect();
            let detail = if unsure.is_empty() {
                format!(
                    "The app stopped while plan {} ran; no step was in progress.",
                    plan.id
                )
            } else {
                format!(
                    "The app stopped while plan {} ran; check {}.",
                    plan.id,
                    unsure.join("; ")
                )
            };
            self.audit.record(
                &operation(&plan.tool),
                RECOVERY_ACTOR,
                plan.needs_admin,
                AuditOutcome::Failure,
                plan.risk(),
                detail,
            );
            self.events.plan_finished(&plan.id, PlanState::Failed);
            recovered.push(failed.plan.id);
        }
        Ok(recovered)
    }

    /// The record of `plan_id`, or a readable not-found error.
    pub(crate) fn plan(&self, plan_id: &PlanId) -> Result<PlanRecord, ToolError> {
        self.store
            .get_plan(plan_id)?
            .ok_or_else(|| ToolError::NotFound(format!("The plan {plan_id}")))
    }
}

/// For each step, the fingerprints to check right before it (see the module
/// docs).
pub(crate) fn fingerprint_schedule(plan: &Plan) -> Vec<Vec<&Fingerprint>> {
    let named: Vec<Vec<PathBuf>> = plan.steps.iter().map(|s| paths_in(&s.params)).collect();
    let mut schedule: Vec<Vec<&Fingerprint>> = vec![Vec::new(); plan.steps.len()];
    for fp in &plan.fingerprints {
        let first = named
            .iter()
            .position(|paths| paths.iter().any(|p| same_path(p, &fp.path)))
            .unwrap_or(0);
        if let Some(slot) = schedule.get_mut(first) {
            slot.push(fp);
        }
    }
    schedule
}

/// Every string in `value`, as a path.
fn paths_in(value: &serde_json::Value) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![value];
    while let Some(v) = stack.pop() {
        match v {
            serde_json::Value::String(s) => out.push(PathBuf::from(s)),
            serde_json::Value::Array(items) => stack.extend(items),
            serde_json::Value::Object(map) => stack.extend(map.values()),
            _ => {}
        }
    }
    out
}

/// Path equality as Windows sees it: component-wise, ignoring case.
fn same_path(a: &Path, b: &Path) -> bool {
    let a: Vec<String> = a
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
        .collect();
    let b: Vec<String> = b
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
        .collect();
    a == b
}
