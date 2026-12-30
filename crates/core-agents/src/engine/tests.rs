// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Tests of the engine, the approval queue, the executor and the journal,
//! with fake tools and step handlers that write only to a fresh temp folder.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use super::*;
use crate::approval::{QueueTiming, RUN_STOPPED, WaitMode};
use crate::exec::{ElevatedRunner, ElevatedSession, NO_ELEVATION, RECOVERY_ACTOR, StepStatus};
use crate::fingerprint::Fingerprint;
use crate::plan::{PLAN_TTL_MS, PlanDraft, Step, Undoable};
use crate::step::StepHandler;
use crate::store::{JournalState, PlanUpdate};
use crate::tool::{Tier, Tool, ToolSpec};

const T0: i64 = 1_000_000;

/// A fresh folder under the system temp dir, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "core-agents-engine-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

type Log = Arc<Mutex<Vec<String>>>;

fn push(log: &Log, entry: String) {
    log.lock().unwrap().push(entry);
}

/// `test.write`: creates `path` with `text`; undo removes it if unchanged.
/// `test.fail`: always fails. `test.admin`: like write, needs admin.
struct FakeStep {
    kind: &'static str,
    log: Log,
}

impl FakeStep {
    fn write(&self, step: &Step) -> Result<Value, ToolError> {
        let path = PathBuf::from(step.params["path"].as_str().unwrap());
        let text = step.params["text"].as_str().unwrap();
        if path.exists() {
            return Err(ToolError::Failed(format!(
                "{} already exists.",
                path.display()
            )));
        }
        std::fs::write(&path, text).map_err(|e| ToolError::io(&path, &e))?;
        push(&self.log, format!("run {}", name_of(&path)));
        Ok(json!({ "path": path, "text": text }))
    }
}

fn name_of(path: &Path) -> String {
    path.file_name().unwrap().to_string_lossy().into_owned()
}

impl StepHandler for FakeStep {
    fn kind(&self) -> &'static str {
        self.kind
    }
    fn needs_admin(&self, _step: &Step) -> bool {
        self.kind == "test.admin"
    }
    fn run(&self, _ctx: &ToolCtx, step: &Step) -> Result<Value, ToolError> {
        if self.kind == "test.fail" {
            push(&self.log, "run fail".into());
            return Err(ToolError::Failed("The fake step failed.".into()));
        }
        self.write(step)
    }
    fn undo(&self, _ctx: &ToolCtx, _step: &Step, journal: &Value) -> Result<(), ToolError> {
        undo_write(&self.log, journal)
    }
}

/// Removes the file a write step made, if it is still as written.
fn undo_write(log: &Log, journal: &Value) -> Result<(), ToolError> {
    let path = PathBuf::from(journal["path"].as_str().unwrap());
    let now = std::fs::read_to_string(&path).unwrap_or_default();
    if now != journal["text"].as_str().unwrap() {
        return Err(ToolError::Failed(format!(
            "{} was changed since the step ran.",
            name_of(&path)
        )));
    }
    std::fs::remove_file(&path).map_err(|e| ToolError::io(&path, &e))?;
    push(log, format!("undo {}", name_of(&path)));
    Ok(())
}

/// A Change tool whose args list the steps: `[{kind, path, text}]`.
struct PlanTool {
    spec: ToolSpec,
}

impl Tool for PlanTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }
    fn call(&self, _ctx: &ToolCtx, args: Value) -> Result<ToolOutcome, ToolError> {
        let mut steps = Vec::new();
        let mut fingerprints = Vec::new();
        for (i, s) in args["steps"].as_array().unwrap().iter().enumerate() {
            let kind = s["kind"].as_str().unwrap().to_string();
            let path = PathBuf::from(s["path"].as_str().unwrap());
            fingerprints.push(Fingerprint::take(&path)?);
            let admin = kind == "test.admin";
            steps.push(Step {
                index: i as u32,
                kind,
                params: json!({ "path": path, "text": s["text"] }),
                describe: format!("Write {}", name_of(&path)),
                risk: if admin { Risk::High } else { Risk::Medium },
                undoable: s.get("undoable").and_then(Value::as_bool).unwrap_or(true),
            });
        }
        let needs_admin = steps.iter().any(|s| s.kind == "test.admin");
        let undoable = Undoable::from_steps(&steps);
        Ok(ToolOutcome::Plan(PlanDraft {
            summary: format!("Write {} files", steps.len()),
            steps,
            fingerprints,
            needs_admin,
            undoable,
        }))
    }
}

/// A Read tool; with `{"refuse": path}` it asks the (fail-closed) policy.
struct ReadTool {
    spec: ToolSpec,
}

impl Tool for ReadTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }
    fn call(&self, ctx: &ToolCtx, args: Value) -> Result<ToolOutcome, ToolError> {
        if let Some(path) = args.get("refuse").and_then(Value::as_str) {
            ctx.check_read(Path::new(path))?;
        }
        Ok(ToolOutcome::Done(ToolResult {
            summary: "3 files".into(),
            data: json!({ "count": 3 }),
        }))
    }
}

fn spec(name: &str, tier: Tier, needs_admin: bool) -> ToolSpec {
    ToolSpec {
        name: name.into(),
        title: name.into(),
        description: "test".into(),
        input_schema: json!({ "type": "object" }),
        tier,
        needs_admin,
        network: false,
    }
}

/// A stand-in for the elevated helper: counts sessions, runs admin steps
/// in-process, and can refuse to open (a declined prompt).
struct FakeElevated {
    log: Log,
    opens: AtomicUsize,
    closes: Arc<AtomicUsize>,
    refuse: bool,
}

impl FakeElevated {
    fn new(log: &Log, refuse: bool) -> Arc<Self> {
        Arc::new(Self {
            log: log.clone(),
            opens: AtomicUsize::new(0),
            closes: Arc::new(AtomicUsize::new(0)),
            refuse,
        })
    }
}

struct FakeSession {
    step: FakeStep,
    closes: Arc<AtomicUsize>,
}

impl Drop for FakeSession {
    fn drop(&mut self) {
        self.closes.fetch_add(1, Ordering::SeqCst);
    }
}

impl ElevatedRunner for FakeElevated {
    fn open(&self, _plan: &Plan) -> Result<Box<dyn ElevatedSession>, ToolError> {
        if self.refuse {
            return Err(ToolError::Failed(
                "The administrator prompt was declined.".into(),
            ));
        }
        self.opens.fetch_add(1, Ordering::SeqCst);
        push(&self.log, "open".into());
        Ok(Box::new(FakeSession {
            step: FakeStep {
                kind: "test.admin",
                log: self.log.clone(),
            },
            closes: self.closes.clone(),
        }))
    }
}

impl ElevatedSession for FakeSession {
    fn run_step(&mut self, step: &Step) -> Result<Value, ToolError> {
        push(&self.step.log, "elevated".into());
        self.step.write(step)
    }
    fn undo_step(&mut self, _step: &Step, journal: &Value) -> Result<(), ToolError> {
        push(&self.step.log, "elevated".into());
        undo_write(&self.step.log, journal)
    }
}

struct Harness {
    engine: Arc<Engine>,
    events: Arc<RecordingEvents>,
    audit: Arc<RecordingAudit>,
    log: Log,
    now: Arc<AtomicI64>,
    dir: TempDir,
    elevated: Option<Arc<FakeElevated>>,
}

fn harness() -> Harness {
    harness_with(None)
}

fn harness_with(elevated: Option<bool>) -> Harness {
    let log: Log = Arc::default();
    let mut registry = ToolRegistry::new();
    for kind in ["test.write", "test.fail", "test.admin"] {
        registry
            .register_step(Arc::new(FakeStep {
                kind,
                log: log.clone(),
            }))
            .unwrap();
    }
    registry
        .register_tool(Arc::new(PlanTool {
            spec: spec("test_change", Tier::Change, false),
        }))
        .unwrap();
    registry
        .register_tool(Arc::new(PlanTool {
            spec: spec("test_admin", Tier::Change, true),
        }))
        .unwrap();
    registry
        .register_tool(Arc::new(ReadTool {
            spec: spec("test_read", Tier::Read, false),
        }))
        .unwrap();
    let events = Arc::new(RecordingEvents::default());
    let audit = Arc::new(RecordingAudit::default());
    let now = Arc::new(AtomicI64::new(T0));
    let mut parts = EngineParts::new(
        Arc::new(registry),
        Arc::new(AgentStore::open_in_memory().unwrap()),
        Arc::new(PathPolicy::default()),
    );
    parts.events = events.clone();
    parts.audit = audit.clone();
    let clock_now = now.clone();
    parts.clock = Arc::new(move || clock_now.load(Ordering::SeqCst));
    parts.timing = QueueTiming {
        progress_every: Duration::from_millis(30),
        cancel_poll: Duration::from_millis(5),
    };
    // `Some(refuse)`: a fake helper that opens (or declines) sessions.
    let elevated = elevated.map(|refuse| FakeElevated::new(&log, refuse));
    if let Some(fake) = &elevated {
        parts.elevated = fake.clone();
    }
    Harness {
        engine: Arc::new(Engine::new(parts)),
        events,
        audit,
        log,
        now,
        dir: TempDir::new(),
        elevated,
    }
}

impl Harness {
    fn path(&self, name: &str) -> PathBuf {
        self.dir.0.join(name)
    }

    fn args(&self, steps: &[(&str, &str)]) -> Value {
        let steps: Vec<Value> = steps
            .iter()
            .map(|(kind, name)| {
                json!({ "kind": format!("test.{kind}"), "path": self.path(name), "text": name })
            })
            .collect();
        json!({ "steps": steps })
    }

    fn ctx(&self) -> ToolCtx {
        ToolCtx::new(
            Source::External {
                client: "test".into(),
            },
            Arc::new(PathPolicy::default()),
            T0,
        )
    }

    /// Calls `tool` in queue mode and returns the queued plan.
    fn queue(&self, tool: &str, steps: &[(&str, &str)]) -> PlanRecord {
        let outcome = self
            .engine
            .call_tool(
                &self.ctx(),
                tool,
                self.args(steps),
                WaitMode::Queue,
                &mut |_| {},
            )
            .unwrap();
        let CallOutcome::Plan(plan) = outcome else {
            panic!("expected a plan")
        };
        assert_eq!(plan.state, PlanState::Pending);
        self.record(&plan.plan_id)
    }

    fn record(&self, id: &PlanId) -> PlanRecord {
        self.engine.store().get_plan(id).unwrap().unwrap()
    }

    fn approve(&self, record: &PlanRecord) -> ExecutionReport {
        match self
            .engine
            .approve(&record.plan.id, &record.plan.hash, USER_ACTOR)
            .unwrap()
        {
            ApproveOutcome::Executed(report) => report,
            other => panic!("expected execution, got {other:?}"),
        }
    }

    fn journal(&self, id: &PlanId) -> Vec<JournalState> {
        self.engine
            .store()
            .list_journal(id)
            .unwrap()
            .into_iter()
            .map(|row| row.state)
            .collect()
    }

    fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }

    /// Waits until `count` plans are pending; returns them.
    fn wait_for_pending(&self, count: usize) -> Vec<PlanRecord> {
        for _ in 0..500 {
            let pending = self.engine.pending().unwrap().plans;
            if pending.len() >= count {
                return pending;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the plans never became pending");
    }

    /// Calls `steps` interactively on another thread.
    fn call_in_thread(
        &self,
        steps: &[(&str, &str)],
        wait: Duration,
        ctx: ToolCtx,
    ) -> std::thread::JoinHandle<Result<CallOutcome, ToolError>> {
        let engine = self.engine.clone();
        let args = self.args(steps);
        std::thread::spawn(move || {
            engine.call_tool(
                &ctx,
                "test_change",
                args,
                WaitMode::Interactive { wait },
                &mut |_| {},
            )
        })
    }
}

fn plan_outcome(result: Result<CallOutcome, ToolError>) -> PlanOutcome {
    match result.unwrap() {
        CallOutcome::Plan(plan) => plan,
        other => panic!("expected a plan, got {other:?}"),
    }
}

fn statuses(report: &[StepReport]) -> Vec<StepStatus> {
    report.iter().map(|s| s.status).collect()
}

#[test]
fn a_read_tool_answers_at_once_and_is_recorded() {
    let h = harness();
    let outcome = h
        .engine
        .call_tool(
            &h.ctx(),
            "test_read",
            json!({}),
            WaitMode::Queue,
            &mut |_| {},
        )
        .unwrap();
    assert!(matches!(outcome, CallOutcome::Done(ref r) if r.summary == "3 files"));
    let calls = h.engine.store().recent_tool_calls(10).unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].call.actor, "mcp:test");
    assert!(calls[0].call.ok);
    assert!(h.engine.pending().unwrap().plans.is_empty());
}

#[test]
fn a_policy_refusal_is_audited_as_denied_without_the_path() {
    let h = harness();
    let err = h
        .engine
        .call_tool(
            &h.ctx(),
            "test_read",
            json!({ "refuse": r"C:\Users\me\.ssh\id_rsa" }),
            WaitMode::Queue,
            &mut |_| {},
        )
        .unwrap_err();
    assert!(matches!(err, ToolError::Policy(_)));
    let audit = h.audit.entries();
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0].outcome, AuditOutcome::Denied);
    assert_eq!(audit[0].operation, "agents.test_read");
    assert!(!audit[0].detail.contains(".ssh"));
    let calls = h.engine.store().recent_tool_calls(10).unwrap();
    assert!(!calls[0].call.ok);
}

#[test]
fn queue_mode_returns_at_once_and_approve_executes() {
    let h = harness();
    let record = h.queue("test_change", &[("write", "a.txt"), ("write", "b.txt")]);
    assert!(h.log().is_empty(), "nothing runs before approval");
    assert!(!h.path("a.txt").exists());
    // Nobody waits for a queued plan.
    assert!(!h.engine.queue().is_interactive(&record.plan.id));
    assert!(h.events.events().contains(&EngineEvent::PlanSubmitted {
        plan_id: record.plan.id.clone(),
        interactive: false
    }));

    let report = h.approve(&record);
    assert_eq!(report.state, PlanState::Done);
    assert_eq!(
        statuses(&report.steps),
        [StepStatus::Done, StepStatus::Done]
    );
    assert_eq!(std::fs::read_to_string(h.path("b.txt")).unwrap(), "b.txt");
    assert_eq!(h.log(), ["run a.txt", "run b.txt"]);
    assert_eq!(
        h.journal(&record.plan.id),
        [JournalState::Done, JournalState::Done]
    );
    let stored = h.record(&record.plan.id);
    assert_eq!(stored.state, PlanState::Done);
    assert_eq!(stored.decided_by.as_deref(), Some(USER_ACTOR));
    let calls = h.engine.store().recent_tool_calls(10).unwrap();
    assert_eq!(calls[0].call.plan_id.as_ref(), Some(&record.plan.id));
    // A plan runs once.
    assert!(h.engine.execute(&record.plan.id).is_err());
}

#[test]
fn an_interactive_call_waits_runs_and_reports_events_and_audit_in_order() {
    let h = harness();
    let waiting = h.call_in_thread(&[("write", "a.txt")], Duration::from_secs(10), h.ctx());
    let pending = h.wait_for_pending(1);
    let id = pending[0].plan.id.clone();
    // The call blocks on it.
    assert!(h.engine.queue().is_interactive(&id));
    let outcome = h
        .engine
        .approve(&id, &pending[0].plan.hash, USER_ACTOR)
        .unwrap();
    assert!(matches!(outcome, ApproveOutcome::HandedToWaiter(_)));
    // Decided: nobody waits for the user any more.
    assert!(!h.engine.queue().is_interactive(&id));
    let plan = plan_outcome(waiting.join().unwrap());
    assert_eq!(plan.state, PlanState::Done);
    assert!(plan.summary.starts_with("Done"), "{}", plan.summary);
    assert!(h.path("a.txt").exists());

    assert_eq!(
        h.events.events(),
        [
            EngineEvent::PlanSubmitted {
                plan_id: id.clone(),
                interactive: true
            },
            EngineEvent::PlanDecided {
                plan_id: id.clone(),
                state: PlanState::Approved
            },
            EngineEvent::StepStarted {
                plan_id: id.clone(),
                index: 0
            },
            EngineEvent::StepFinished {
                plan_id: id.clone(),
                index: 0,
                error: None
            },
            EngineEvent::PlanFinished {
                plan_id: id.clone(),
                state: PlanState::Done
            },
        ]
    );
    let audit = h.audit.entries();
    assert_eq!(audit.len(), 2);
    assert_eq!(
        (audit[0].actor.as_str(), audit[0].outcome),
        ("user", AuditOutcome::Success)
    );
    assert_eq!(
        (audit[1].actor.as_str(), audit[1].outcome),
        ("mcp:test", AuditOutcome::Success)
    );
    assert_eq!(audit[1].operation, "agents.test_change");
    assert_eq!(audit[1].risk, Risk::Medium);
}

#[test]
fn a_denied_plan_never_runs() {
    let h = harness();
    let waiting = h.call_in_thread(&[("write", "a.txt")], Duration::from_secs(10), h.ctx());
    let id = h.wait_for_pending(1)[0].plan.id.clone();
    h.engine
        .deny(&id, USER_ACTOR, Some("Not those files"))
        .unwrap();
    let plan = plan_outcome(waiting.join().unwrap());
    assert_eq!(plan.state, PlanState::Denied);
    assert!(plan.summary.contains("Not those files"), "{}", plan.summary);
    assert!(h.log().is_empty());
    assert!(h.journal(&id).is_empty());
    assert_eq!(h.audit.entries()[0].outcome, AuditOutcome::Denied);
    // Decided once.
    let record = h.record(&id);
    assert!(
        h.engine
            .approve(&id, &record.plan.hash, USER_ACTOR)
            .is_err()
    );
}

#[test]
fn approving_with_another_hash_is_refused() {
    let h = harness();
    let record = h.queue("test_change", &[("write", "a.txt")]);
    let err = h
        .engine
        .approve(&record.plan.id, &"0".repeat(64), USER_ACTOR)
        .unwrap_err();
    assert!(
        err.to_string().contains("not the one you were shown"),
        "{err}"
    );
    assert_eq!(h.record(&record.plan.id).state, PlanState::Pending);
    assert!(h.log().is_empty());
}

#[test]
fn a_timed_out_wait_leaves_the_plan_pending_and_it_can_still_run() {
    let h = harness();
    let mut ticks = Vec::new();
    let outcome = h
        .engine
        .call_tool(
            &h.ctx(),
            "test_change",
            h.args(&[("write", "a.txt")]),
            WaitMode::Interactive {
                wait: Duration::from_millis(120),
            },
            &mut |waited| ticks.push(waited),
        )
        .unwrap();
    let CallOutcome::Plan(plan) = outcome else {
        panic!()
    };
    assert_eq!(plan.state, PlanState::Pending);
    assert!(plan.summary.contains("plan_status"), "{}", plan.summary);
    assert!(ticks.len() >= 2, "progress every interval: {ticks:?}");
    assert!(ticks.windows(2).all(|w| w[0] < w[1]));

    // Nobody waits now: the approval is not claimed, and execute runs it.
    let record = h.record(&plan.plan_id);
    let approval = h
        .engine
        .queue()
        .approve(&plan.plan_id, &record.plan.hash, USER_ACTOR)
        .unwrap();
    assert!(!approval.claimed_by_waiter);
    let report = h.engine.execute(&plan.plan_id).unwrap();
    assert_eq!(report.state, PlanState::Done);
    assert!(h.path("a.txt").exists());
}

#[test]
fn expire_due_expires_old_pending_plans_only() {
    let h = harness();
    let old = h.queue("test_change", &[("write", "a.txt")]);
    h.now.store(T0 + 1_000, Ordering::SeqCst);
    let newer = h.queue("test_change", &[("write", "b.txt")]);
    h.now.store(T0 + PLAN_TTL_MS, Ordering::SeqCst);
    assert_eq!(h.engine.expire_due().unwrap(), vec![old.plan.id.clone()]);
    assert_eq!(h.record(&old.plan.id).state, PlanState::Expired);
    assert_eq!(h.record(&newer.plan.id).state, PlanState::Pending);
    assert!(
        h.engine
            .approve(&old.plan.id, &old.plan.hash, USER_ACTOR)
            .is_err()
    );
    // Approving a plan whose time is up expires it instead.
    h.now.store(T0 + 1_000 + PLAN_TTL_MS, Ordering::SeqCst);
    let err = h
        .engine
        .approve(&newer.plan.id, &newer.plan.hash, USER_ACTOR)
        .unwrap_err();
    assert!(err.to_string().contains("expired"), "{err}");
    assert_eq!(h.record(&newer.plan.id).state, PlanState::Expired);
    assert!(h.log().is_empty());
}

#[test]
fn a_path_changed_after_approval_stops_the_plan_before_it_runs() {
    let h = harness();
    let record = h.queue("test_change", &[("write", "a.txt"), ("write", "b.txt")]);
    h.engine
        .queue()
        .approve(&record.plan.id, &record.plan.hash, USER_ACTOR)
        .unwrap();
    // Someone else creates the file between approval and execution.
    std::fs::write(h.path("a.txt"), "theirs").unwrap();
    let report = h.engine.execute(&record.plan.id).unwrap();
    assert_eq!(report.state, PlanState::Failed);
    let error = report.error.unwrap();
    assert!(
        error.starts_with("This changed since you approved it: "),
        "{error}"
    );
    assert!(error.contains("a.txt"));
    assert!(h.log().is_empty());
    assert!(h.journal(&record.plan.id).is_empty());
    assert_eq!(std::fs::read_to_string(h.path("a.txt")).unwrap(), "theirs");
    assert_eq!(
        h.audit.entries().last().unwrap().outcome,
        AuditOutcome::Failure
    );
}

#[test]
fn a_later_step_is_checked_against_its_own_fingerprint() {
    let h = harness();
    let record = h.queue("test_change", &[("write", "a.txt"), ("write", "b.txt")]);
    h.engine
        .queue()
        .approve(&record.plan.id, &record.plan.hash, USER_ACTOR)
        .unwrap();
    std::fs::write(h.path("b.txt"), "theirs").unwrap();
    let report = h.engine.execute(&record.plan.id).unwrap();
    // Step 1 ran (its path was as approved), step 2 was stopped.
    assert_eq!(
        statuses(&report.steps),
        [StepStatus::Done, StepStatus::NotRun]
    );
    assert!(report.error.unwrap().contains("b.txt"));
    assert_eq!(h.journal(&record.plan.id), [JournalState::Done]);
}

#[test]
fn a_failing_step_stops_the_plan_and_keeps_what_ran() {
    let h = harness();
    let record = h.queue(
        "test_change",
        &[("write", "a.txt"), ("fail", "x.txt"), ("write", "c.txt")],
    );
    let report = h.approve(&record);
    assert_eq!(report.state, PlanState::Failed);
    assert_eq!(
        statuses(&report.steps),
        [StepStatus::Done, StepStatus::Failed, StepStatus::NotRun]
    );
    assert_eq!(
        report.steps[1].error.as_deref(),
        Some("The fake step failed.")
    );
    assert_eq!(h.log(), ["run a.txt", "run fail"]);
    assert!(!h.path("c.txt").exists());
    assert_eq!(
        h.journal(&record.plan.id),
        [JournalState::Done, JournalState::Failed]
    );
    let history = h.engine.history(10).unwrap();
    assert_eq!(
        statuses(&history.entries[0].steps),
        [StepStatus::Done, StepStatus::Failed, StepStatus::NotRun]
    );
    assert_eq!(history.entries[0].record.state, PlanState::Failed);
    // What ran can still be undone.
    let undo = h.engine.undo_plan(&record.plan.id, USER_ACTOR).unwrap();
    assert_eq!(undo.undone, [0]);
    assert!(!h.path("a.txt").exists());
}

#[test]
fn a_step_started_before_a_crash_shows_as_unsure_and_is_never_undone() {
    let h = harness();
    let record = h.queue("test_change", &[("write", "a.txt"), ("write", "b.txt")]);
    let id = record.plan.id.clone();
    let store = h.engine.store();
    h.engine
        .queue()
        .approve(&id, &record.plan.hash, USER_ACTOR)
        .unwrap();
    // What a crash in the middle of step 1 leaves behind.
    let at = |at_ms| PlanUpdate {
        at_ms,
        ..PlanUpdate::default()
    };
    store
        .transition_plan(&id, &[PlanState::Approved], PlanState::Executing, &at(T0))
        .unwrap();
    store
        .append_journal(&id, 0, "test.write", &Value::Null, T0)
        .unwrap();

    let history = h.engine.history(10).unwrap();
    assert_eq!(
        statuses(&history.entries[0].steps),
        [StepStatus::Unsure, StepStatus::NotRun]
    );
    assert_eq!(history.entries[0].steps[0].describe, "Write a.txt");

    assert_eq!(h.engine.recover_interrupted().unwrap(), vec![id.clone()]);
    let audit = h.audit.entries();
    let recovery = audit.last().unwrap();
    assert_eq!(recovery.actor, RECOVERY_ACTOR);
    assert_eq!(recovery.outcome, AuditOutcome::Failure);
    assert_eq!(recovery.operation, "agents.test_change");
    assert!(
        recovery.detail.ends_with("check step 1: Write a.txt."),
        "{}",
        recovery.detail
    );
    // Only the step descriptions name what was touched.
    assert!(!recovery.detail.contains(&*h.dir.0.to_string_lossy()));
    // Nothing more to recover.
    assert!(h.engine.recover_interrupted().unwrap().is_empty());
    let after = h.engine.history(10).unwrap();
    assert_eq!(after.entries[0].record.state, PlanState::Failed);
    assert_eq!(after.entries[0].steps[0].status, StepStatus::Unsure);
    let err = h.engine.undo_step(&id, 0, USER_ACTOR).unwrap_err();
    assert!(err.to_string().contains("check it by hand"), "{err}");
    assert!(h.engine.undo_plan(&id, USER_ACTOR).is_err());
    assert_eq!(h.journal(&id), [JournalState::Started]);
}

#[test]
fn undo_plan_runs_in_reverse_order() {
    let h = harness();
    let record = h.queue(
        "test_change",
        &[("write", "a.txt"), ("write", "b.txt"), ("write", "c.txt")],
    );
    h.approve(&record);
    let report = h.engine.undo_plan(&record.plan.id, USER_ACTOR).unwrap();
    assert_eq!(report.undone, [2, 1, 0]);
    assert_eq!(h.log()[3..], ["undo c.txt", "undo b.txt", "undo a.txt"]);
    assert!(!h.path("a.txt").exists());
    assert_eq!(h.journal(&record.plan.id), [JournalState::Undone; 3]);
    let history = h.engine.history(1).unwrap();
    assert_eq!(statuses(&history.entries[0].steps), [StepStatus::Undone; 3]);
    // Undo does not change the plan's state.
    assert_eq!(history.entries[0].record.state, PlanState::Done);
    // Nothing is left to undo.
    assert!(h.engine.undo_step(&record.plan.id, 0, USER_ACTOR).is_err());
    let undo_events = h
        .events
        .events()
        .into_iter()
        .filter(|e| matches!(e, EngineEvent::UndoFinished { .. }))
        .count();
    assert_eq!(undo_events, 3);
    assert_eq!(
        h.audit
            .entries()
            .iter()
            .filter(|a| a.detail.starts_with("Undid"))
            .count(),
        3
    );
}

#[test]
fn a_step_that_cannot_be_undone_is_skipped_or_refused() {
    let h = harness();
    let args = json!({ "steps": [
        { "kind": "test.write", "path": h.path("a.txt"), "text": "a" },
        { "kind": "test.write", "path": h.path("b.txt"), "text": "b", "undoable": false },
    ]});
    let CallOutcome::Plan(plan) = h
        .engine
        .call_tool(&h.ctx(), "test_change", args, WaitMode::Queue, &mut |_| {})
        .unwrap()
    else {
        panic!()
    };
    h.approve(&h.record(&plan.plan_id));
    let err = h
        .engine
        .undo_step(&plan.plan_id, 1, USER_ACTOR)
        .unwrap_err();
    assert_eq!(err.to_string(), "Step 2 cannot be undone.");
    let report = h.engine.undo_plan(&plan.plan_id, USER_ACTOR).unwrap();
    assert_eq!((report.undone, report.skipped), (vec![0], vec![1]));
    assert!(h.path("b.txt").exists());
}

#[test]
fn a_refused_undo_leaves_the_step_done() {
    let h = harness();
    let record = h.queue("test_change", &[("write", "a.txt"), ("write", "b.txt")]);
    h.approve(&record);
    std::fs::write(h.path("a.txt"), "edited by the user").unwrap();

    let err = h
        .engine
        .undo_step(&record.plan.id, 0, USER_ACTOR)
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "Step 1 could not be undone: a.txt was changed since the step ran."
    );
    assert_eq!(
        h.journal(&record.plan.id),
        [JournalState::Done, JournalState::Done]
    );
    assert!(h.path("a.txt").exists());
    assert_eq!(
        h.audit.entries().last().unwrap().outcome,
        AuditOutcome::Failure
    );

    // The whole plan: step 2 is undone first, then step 1 refuses.
    let err = h.engine.undo_plan(&record.plan.id, USER_ACTOR).unwrap_err();
    assert!(
        err.to_string()
            .starts_with("1 steps were undone, then: Step 1"),
        "{err}"
    );
    assert_eq!(
        h.journal(&record.plan.id),
        [JournalState::Done, JournalState::Undone]
    );
}

#[test]
fn an_admin_step_fails_readably_without_the_elevated_helper() {
    let h = harness();
    let record = h.queue("test_admin", &[("admin", "a.txt")]);
    assert!(record.plan.needs_admin);
    let report = h.approve(&record);
    assert_eq!(report.state, PlanState::Failed);
    assert_eq!(report.error.as_deref(), Some(NO_ELEVATION));
    assert!(!h.path("a.txt").exists());
    assert_eq!(h.journal(&record.plan.id), [JournalState::Failed]);
    let audit = h.audit.entries();
    assert!(audit.last().unwrap().privilege_elevated);
    assert_eq!(audit.last().unwrap().risk, Risk::High);
}

#[test]
fn admin_steps_share_one_elevated_session_and_others_run_in_process() {
    let h = harness_with(Some(false));
    let record = h.queue(
        "test_admin",
        &[("admin", "a.txt"), ("write", "b.txt"), ("admin", "c.txt")],
    );
    let report = h.approve(&record);
    assert_eq!(report.state, PlanState::Done);
    assert_eq!(
        h.log(),
        [
            "open",
            "elevated",
            "run a.txt",
            "run b.txt",
            "elevated",
            "run c.txt"
        ]
    );
    let fake = h.elevated.as_ref().unwrap();
    assert_eq!(fake.opens.load(Ordering::SeqCst), 1);
    assert_eq!(
        fake.closes.load(Ordering::SeqCst),
        1,
        "closed when the plan ended"
    );

    // Undoing the plan opens one more session, for the admin steps only.
    let undo = h.engine.undo_plan(&record.plan.id, USER_ACTOR).unwrap();
    assert_eq!(undo.undone, [2, 1, 0]);
    assert_eq!(fake.opens.load(Ordering::SeqCst), 2);
    assert_eq!(fake.closes.load(Ordering::SeqCst), 2);
    assert_eq!(
        h.log()[6..],
        [
            "open",
            "elevated",
            "undo c.txt",
            "undo b.txt",
            "elevated",
            "undo a.txt"
        ]
    );
}

#[test]
fn a_plan_without_admin_steps_opens_no_session() {
    let h = harness_with(Some(false));
    let record = h.queue("test_change", &[("write", "a.txt"), ("write", "b.txt")]);
    assert_eq!(h.approve(&record).state, PlanState::Done);
    assert_eq!(h.elevated.as_ref().unwrap().opens.load(Ordering::SeqCst), 0);
    h.engine.undo_plan(&record.plan.id, USER_ACTOR).unwrap();
    assert_eq!(h.elevated.as_ref().unwrap().opens.load(Ordering::SeqCst), 0);
}

#[test]
fn a_declined_session_fails_the_plan_at_that_step() {
    let h = harness_with(Some(true));
    let record = h.queue(
        "test_admin",
        &[("write", "a.txt"), ("admin", "b.txt"), ("admin", "c.txt")],
    );
    let report = h.approve(&record);
    assert_eq!(report.state, PlanState::Failed);
    assert_eq!(
        statuses(&report.steps),
        [StepStatus::Done, StepStatus::Failed, StepStatus::NotRun]
    );
    assert_eq!(
        report.error.as_deref(),
        Some("The administrator prompt was declined.")
    );
    assert_eq!(h.log(), ["run a.txt"]);
    assert!(h.path("a.txt").exists());
    assert_eq!(
        h.journal(&record.plan.id),
        [JournalState::Done, JournalState::Failed]
    );
}

#[test]
fn stopping_a_waiting_run_denies_its_plan() {
    let h = harness();
    let ctx = h.ctx();
    let cancel = ctx.cancel.clone();
    let waiting = h.call_in_thread(&[("write", "a.txt")], Duration::from_secs(10), ctx);
    let id = h.wait_for_pending(1)[0].plan.id.clone();
    cancel.store(true, Ordering::SeqCst);
    let plan = plan_outcome(waiting.join().unwrap());
    assert_eq!(plan.state, PlanState::Denied);
    assert!(plan.summary.contains("stopped"), "{}", plan.summary);

    let record = h.record(&id);
    assert_eq!(record.state, PlanState::Denied);
    assert_eq!(record.decided_by.as_deref(), Some("mcp:test"));
    assert_eq!(record.result, Some(json!({ "reason": RUN_STOPPED })));
    let audit = h.audit.entries();
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0].outcome, AuditOutcome::Cancelled);
    assert_eq!(audit[0].actor, "mcp:test");
    assert!(audit[0].detail.contains(RUN_STOPPED));
    // The stale request can no longer be allowed.
    assert!(
        h.engine
            .approve(&id, &record.plan.hash, USER_ACTOR)
            .is_err()
    );
    assert!(h.log().is_empty());
}

#[test]
fn stopping_a_run_leaves_its_queued_plans_waiting() {
    let h = harness();
    let ctx = h.ctx();
    let outcome = h
        .engine
        .call_tool(
            &ctx,
            "test_change",
            h.args(&[("write", "a.txt")]),
            WaitMode::Queue,
            &mut |_| {},
        )
        .unwrap();
    let CallOutcome::Plan(plan) = outcome else {
        panic!()
    };
    ctx.cancel.store(true, Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(30));
    let record = h.record(&plan.plan_id);
    assert_eq!(record.state, PlanState::Pending);
    assert!(h.audit.entries().is_empty());
    // It can still be allowed later.
    assert_eq!(h.approve(&record).state, PlanState::Done);
}

#[test]
fn a_cancelled_run_stops_between_steps() {
    let h = harness();
    let record = h.queue("test_change", &[("write", "a.txt")]);
    h.engine
        .queue()
        .approve(&record.plan.id, &record.plan.hash, USER_ACTOR)
        .unwrap();
    let ctx = h.ctx();
    ctx.cancel.store(true, Ordering::SeqCst);
    let report = h.engine.executor().execute(&ctx, &record.plan.id).unwrap();
    assert_eq!(report.state, PlanState::Failed);
    assert_eq!(report.error.as_deref(), Some("The action was cancelled."));
    assert!(h.log().is_empty());
    assert_eq!(
        h.audit.entries().last().unwrap().outcome,
        AuditOutcome::Cancelled
    );
}

#[test]
fn two_waiting_calls_are_decided_independently() {
    let h = harness();
    let first = h.call_in_thread(&[("write", "a.txt")], Duration::from_secs(10), h.ctx());
    let second = h.call_in_thread(&[("write", "b.txt")], Duration::from_secs(10), h.ctx());
    let pending = h.wait_for_pending(2);
    let names: Vec<String> = pending
        .iter()
        .map(|p| p.plan.steps[0].describe.clone())
        .collect();
    let a = &pending[names.iter().position(|n| n == "Write a.txt").unwrap()];
    let b = &pending[names.iter().position(|n| n == "Write b.txt").unwrap()];
    h.engine.deny(&b.plan.id, USER_ACTOR, None).unwrap();
    h.engine
        .approve(&a.plan.id, &a.plan.hash, USER_ACTOR)
        .unwrap();
    let first = plan_outcome(first.join().unwrap());
    let second = plan_outcome(second.join().unwrap());
    assert_eq!(
        (first.state, second.state),
        (PlanState::Done, PlanState::Denied)
    );
    assert!(h.path("a.txt").exists());
    assert!(!h.path("b.txt").exists());
}

#[test]
fn an_unknown_step_kind_fails_the_plan() {
    let h = harness();
    // Stored directly: the registry would refuse such a draft.
    let mut draft_steps = h.queue("test_change", &[("write", "a.txt")]).plan.steps;
    draft_steps[0].kind = "test.gone".into();
    let draft = PlanDraft {
        summary: "Gone".into(),
        steps: draft_steps,
        fingerprints: vec![],
        needs_admin: false,
        undoable: Undoable::Yes,
    };
    let plan = Plan::new(
        draft,
        Source::External { client: "t".into() },
        "test_change",
        json!({}),
        T0,
    )
    .unwrap();
    h.engine.store().insert_plan(&plan).unwrap();
    let record = h.record(&plan.id);
    let report = h.approve(&record);
    assert_eq!(report.state, PlanState::Failed);
    assert!(report.error.unwrap().contains("test.gone"));
    assert!(h.journal(&plan.id).is_empty());
}

// ------------------------------------------------- the policy in force

/// A policy source whose policy the test changes, as the user changes the
/// agents' folders in Settings.
struct Switchable(Mutex<Arc<PathPolicy>>);

impl Switchable {
    fn set(&self, policy: PathPolicy) {
        *self.0.lock().unwrap() = Arc::new(policy);
    }
}

impl PolicySource for Switchable {
    fn snapshot(&self, _source: &Source) -> Arc<PathPolicy> {
        self.0.lock().unwrap().clone()
    }
}

/// `test.write` that checks its path with the step's policy, as real
/// handlers do, when it runs and when it is undone.
struct CheckedWrite;

impl StepHandler for CheckedWrite {
    fn kind(&self) -> &'static str {
        "test.write"
    }
    fn needs_admin(&self, _step: &Step) -> bool {
        false
    }
    fn run(&self, ctx: &ToolCtx, step: &Step) -> Result<Value, ToolError> {
        let path = ctx.check_write(Path::new(step.params["path"].as_str().unwrap()))?;
        std::fs::write(&path, "x").map_err(|e| ToolError::io(&path, &e))?;
        Ok(json!({ "path": path }))
    }
    fn undo(&self, ctx: &ToolCtx, _step: &Step, journal: &Value) -> Result<(), ToolError> {
        let path = ctx.check_write(Path::new(journal["path"].as_str().unwrap()))?;
        std::fs::remove_file(&path).map_err(|e| ToolError::io(&path, &e))
    }
}

/// An engine whose policy comes from `source`, and a folder for it.
fn policy_engine() -> (Engine, Arc<Switchable>, TempDir) {
    let dir = TempDir::new();
    let mut registry = ToolRegistry::new();
    registry.register_step(Arc::new(CheckedWrite)).unwrap();
    registry
        .register_tool(Arc::new(PlanTool {
            spec: spec("test_change", Tier::Change, false),
        }))
        .unwrap();
    let source = Arc::new(Switchable(Mutex::new(Arc::new(root_policy(&dir.0)))));
    let mut parts = EngineParts::new(
        Arc::new(registry),
        Arc::new(AgentStore::open_in_memory().unwrap()),
        Arc::new(PathPolicy::default()),
    );
    parts.policy = source.clone();
    (Engine::new(parts), source, dir)
}

/// `dir` as the only (read-write) root.
fn root_policy(dir: &Path) -> PathPolicy {
    PathPolicy::for_tests(vec![crate::policy::Root {
        path: dir.to_path_buf(),
        access: crate::policy::Access::ReadWrite,
    }])
    .unwrap()
}

/// Queues a plan writing `dir\a.txt`.
fn queue_write(engine: &Engine, dir: &Path) -> PlanRecord {
    let ctx = ToolCtx::new(
        Source::External {
            client: "test".into(),
        },
        Arc::new(PathPolicy::default()),
        T0,
    );
    let args =
        json!({ "steps": [{ "kind": "test.write", "path": dir.join("a.txt"), "text": "a" }] });
    let CallOutcome::Plan(plan) = engine
        .call_tool(&ctx, "test_change", args, WaitMode::Queue, &mut |_| {})
        .unwrap()
    else {
        panic!("expected a plan")
    };
    engine.store().get_plan(&plan.plan_id).unwrap().unwrap()
}

#[test]
fn approve_uses_the_policy_in_force_when_the_user_allows() {
    let (engine, source, dir) = policy_engine();
    let record = queue_write(&engine, &dir.0);
    // The user removes the folder from the agents' folders, then allows.
    source.set(PathPolicy::for_tests(vec![]).unwrap());
    let ApproveOutcome::Executed(report) = engine
        .approve(&record.plan.id, &record.plan.hash, USER_ACTOR)
        .unwrap()
    else {
        panic!("nobody waits: it runs here")
    };
    assert_eq!(report.state, PlanState::Failed);
    let error = report.error.unwrap();
    assert!(
        error.contains("outside the folders agents may use"),
        "{error}"
    );
    assert!(!dir.0.join("a.txt").exists());

    // Put back, a new plan runs.
    source.set(root_policy(&dir.0));
    let record = queue_write(&engine, &dir.0);
    let ApproveOutcome::Executed(report) = engine
        .approve(&record.plan.id, &record.plan.hash, USER_ACTOR)
        .unwrap()
    else {
        panic!("nobody waits: it runs here")
    };
    assert_eq!(report.state, PlanState::Done);
    assert!(dir.0.join("a.txt").exists());
}

#[test]
fn undo_uses_the_policy_in_force_when_the_user_undoes() {
    let (engine, source, dir) = policy_engine();
    let record = queue_write(&engine, &dir.0);
    engine
        .approve(&record.plan.id, &record.plan.hash, USER_ACTOR)
        .unwrap();
    assert!(dir.0.join("a.txt").exists());

    source.set(PathPolicy::for_tests(vec![]).unwrap());
    let error = engine
        .undo_step(&record.plan.id, 0, USER_ACTOR)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("outside the folders agents may use"),
        "{error}"
    );
    let error = engine
        .undo_plan(&record.plan.id, USER_ACTOR)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("outside the folders agents may use"),
        "{error}"
    );
    assert!(dir.0.join("a.txt").exists(), "nothing was undone");

    source.set(root_policy(&dir.0));
    let report = engine.undo_plan(&record.plan.id, USER_ACTOR).unwrap();
    assert_eq!(report.undone, vec![0]);
    assert!(!dir.0.join("a.txt").exists());
}
