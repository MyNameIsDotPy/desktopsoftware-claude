// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Tests of [`Agents`] with an in-memory store, a no-op step handler and
//! recording events and audit: nothing touches the user's folders.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use core_agents::engine::{RecordingAudit, RecordingEvents};
use core_agents::store::{NewRun, PlanState, RunState};
use core_agents::{
    AgentStore, Plan, PlanId, RunId, RunnerKind, Step, StepHandler, ToolCtx, ToolError,
    ToolRegistry,
};
use serde_json::json;

use super::events::tests::{Recorder, plan};
use super::ipc::{ApproveView, PlanView};
use super::policy::AppPolicy;
use super::tokens::AgentTokens;
use super::*;

/// The policy the last step ran or was undone with.
type Seen = Arc<std::sync::Mutex<Option<Arc<PathPolicy>>>>;

/// A step kind that changes nothing; it notes the policy it was given.
struct Noop(Seen);

impl StepHandler for Noop {
    fn kind(&self) -> &'static str {
        "files.move"
    }
    fn needs_admin(&self, _: &Step) -> bool {
        false
    }
    fn run(&self, ctx: &ToolCtx, _: &Step) -> Result<serde_json::Value, ToolError> {
        *self.0.lock().unwrap() = Some(ctx.policy.clone());
        Ok(json!({}))
    }
    fn undo(&self, ctx: &ToolCtx, _: &Step, _: &serde_json::Value) -> Result<(), ToolError> {
        *self.0.lock().unwrap() = Some(ctx.policy.clone());
        Ok(())
    }
}

struct Fixture {
    agents: Agents,
    store: Arc<AgentStore>,
    audit: Arc<RecordingAudit>,
    events: Arc<RecordingEvents>,
    now: Arc<AtomicI64>,
    seen: Seen,
}

fn fixture_with(store: Arc<AgentStore>) -> Fixture {
    let mut registry = ToolRegistry::new();
    let seen = Seen::default();
    registry
        .register_step(Arc::new(Noop(seen.clone())))
        .unwrap();
    let (policy, _) = AppPolicy::load(Some(&[]), Vec::new()).unwrap();
    let audit = Arc::new(RecordingAudit::default());
    let events = Arc::new(RecordingEvents::default());
    let now = Arc::new(AtomicI64::new(2_000));
    let clock_now = now.clone();
    let agents = Agents::from_parts(Parts {
        store: store.clone(),
        registry,
        policy,
        events: events.clone(),
        emit: Arc::new(Recorder::default()),
        audit: audit.clone(),
        elevated: Arc::new(core_agents::exec::NoElevation),
        tokens: AgentTokens::new(Some("c".repeat(64)), Arc::new(|| Duration::from_secs(600))),
        token_path: std::env::temp_dir().join("app-agents-never-written.token"),
        token_error: None,
        clock: Arc::new(move || clock_now.load(Ordering::SeqCst)),
    });
    Fixture {
        agents,
        store,
        audit,
        events,
        now,
        seen,
    }
}

fn fixture() -> Fixture {
    fixture_with(Arc::new(AgentStore::open_in_memory().unwrap()))
}

fn pending_plan(store: &AgentStore) -> Plan {
    let plan = plan();
    store.insert_plan(&plan).unwrap();
    plan
}

#[test]
fn approve_without_a_waiter_runs_the_plan_as_the_user() {
    let f = fixture();
    let plan = pending_plan(&f.store);
    let outcome = f.agents.approve(&plan.id, &plan.hash).unwrap();
    let view = ApproveView::from(outcome);
    let ApproveView::Executed { report } = &view else {
        panic!("expected it to run here: {view:?}");
    };
    assert_eq!(report.state, PlanState::Done);
    let record = f.agents.plan(&plan.id).unwrap();
    assert_eq!(record.state, PlanState::Done);
    assert_eq!(record.decided_by.as_deref(), Some("user"));
    let json = serde_json::to_value(&view).unwrap();
    assert_eq!(json["kind"], "executed");
    assert_eq!(json["report"]["state"], "done");
    assert!(!f.audit.entries().is_empty());
    f.agents.shutdown_upkeep_for_tests();
}

#[test]
fn approve_needs_the_shown_hash() {
    let f = fixture();
    let plan = pending_plan(&f.store);
    assert!(f.agents.approve(&plan.id, &"0".repeat(64)).is_err());
    assert_eq!(f.agents.plan(&plan.id).unwrap().state, PlanState::Pending);
    f.agents.shutdown_upkeep_for_tests();
}

#[test]
fn deny_and_pending_views() {
    let f = fixture();
    let plan = pending_plan(&f.store);
    let pending = f.agents.pending().unwrap();
    assert_eq!(pending.plans.len(), 1);
    let record = f.agents.deny(&plan.id, Some("not now")).unwrap();
    assert_eq!(record.state, PlanState::Denied);
    assert!(f.agents.pending().unwrap().plans.is_empty());
    assert!(f.events.events().iter().any(|e| matches!(
        e,
        core_agents::engine::EngineEvent::PlanDecided {
            state: PlanState::Denied,
            ..
        }
    )));
    f.agents.shutdown_upkeep_for_tests();
}

#[test]
fn plan_view_has_what_the_dialog_shows() {
    let f = fixture();
    let plan = pending_plan(&f.store);
    let record = f.agents.plan(&plan.id).unwrap();
    let reports = f.agents.engine().executor().step_reports(&record).unwrap();
    let view = super::ipc::view_of(&f.agents, &record, &reports);
    let json = serde_json::to_value(&view).unwrap();
    assert_eq!(json["planId"], plan.id.as_str());
    // The fixture registers no tools: an unknown tool counts as a command.
    assert_eq!(json["tier"], "command");
    // Stored straight into the store: nobody waits for it.
    assert_eq!(json["interactive"], false);
    assert_eq!(json["state"], "pending");
    assert_eq!(json["actor"], "mcp:mcp");
    assert_eq!(json["source"], json!({"kind": "external", "client": "mcp"}));
    assert_eq!(json["needsAdmin"], false);
    assert_eq!(json["risk"], "medium");
    assert_eq!(json["undoable"], "yes");
    assert_eq!(json["hash"], plan.hash.as_str());
    assert_eq!(
        json["steps"][0],
        json!({
            "index": 0,
            "kind": "files.move",
            "describe": "Move a.png into Images",
            "risk": "medium",
            "undoable": true,
            "status": "notRun",
            "error": null,
            "command": null,
        })
    );
    // No raw arguments or step parameters.
    assert!(json.get("args").is_none());
    assert!(json["steps"][0].get("params").is_none());
    f.agents.shutdown_upkeep_for_tests();
}

#[test]
fn undo_after_approval() {
    let f = fixture();
    let plan = pending_plan(&f.store);
    f.agents.approve(&plan.id, &plan.hash).unwrap();
    let report = f.agents.undo_plan(&plan.id).unwrap();
    assert_eq!(report.undone, vec![0]);
    assert!(f.agents.undo_step(&plan.id, 0).is_err(), "already undone");
    f.agents.shutdown_upkeep_for_tests();
}

/// The policy the last step saw is the one in force right now.
fn saw_the_current_policy(f: &Fixture) -> bool {
    let seen = f.seen.lock().unwrap().clone().expect("a step ran");
    Arc::ptr_eq(&seen, &f.agents.policy().current())
}

#[test]
fn approve_and_undo_use_the_policy_in_force_after_the_folders_change() {
    let f = fixture();
    let plan = pending_plan(&f.store);
    // The folders change after the engine was built (as agents_roots_set
    // does): the approval runs with the new policy.
    f.agents
        .policy()
        .replace(PathPolicy::new(Vec::new(), Vec::new()).unwrap(), Vec::new());
    f.agents.approve(&plan.id, &plan.hash).unwrap();
    assert!(saw_the_current_policy(&f));
    // And again before the undo.
    f.agents
        .policy()
        .replace(PathPolicy::new(Vec::new(), Vec::new()).unwrap(), Vec::new());
    f.agents.undo_step(&plan.id, 0).unwrap();
    assert!(saw_the_current_policy(&f));
    f.agents.shutdown_upkeep_for_tests();
}

#[test]
fn unknown_plans_are_not_found() {
    let f = fixture();
    let id = PlanId::new();
    let error = f.agents.plan(&id).unwrap_err().to_string();
    assert!(error.contains("was not found"), "{error}");
    f.agents.shutdown_upkeep_for_tests();
}

#[test]
fn start_up_marks_unfinished_runs_failed() {
    let store = Arc::new(AgentStore::open_in_memory().unwrap());
    let run = RunId::new();
    store
        .insert_run(&NewRun {
            id: run.clone(),
            runner: RunnerKind::Ollama,
            started_by: "user".into(),
            title: "t".into(),
            prompt: "p".into(),
            folders: Vec::new(),
            model: None,
            started_ms: 1,
        })
        .unwrap();
    let f = fixture_with(store);
    assert_eq!(
        f.store.get_run(&run).unwrap().unwrap().state,
        RunState::Failed
    );
    f.agents.shutdown_upkeep_for_tests();
}

#[test]
fn upkeep_expires_due_plans() {
    let f = fixture();
    let plan = pending_plan(&f.store);
    f.now.store(plan.expires_ms + 1, Ordering::SeqCst);
    let mut last = None;
    upkeep_once(f.agents.engine(), &f.store, plan.expires_ms + 1, &mut last);
    assert_eq!(last, Some(plan.expires_ms + 1));
    assert_eq!(f.agents.plan(&plan.id).unwrap().state, PlanState::Expired);
    f.agents.shutdown_upkeep_for_tests();
}

#[test]
fn connection_info_and_rotation() {
    let folder = std::env::temp_dir().join(format!("app-agents-rotate-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    let mut f = fixture();
    f.agents.token_path = folder.join(tokens::TOKEN_FILE);
    let (url, token) = f.agents.connection().unwrap();
    assert_eq!(url, None, "the server is not running");
    assert_eq!(token, "c".repeat(64));
    f.agents.rotate_token().unwrap();
    let (_, rotated) = f.agents.connection().unwrap();
    assert_ne!(rotated, token);
    assert_eq!(
        tokens::load_or_create(&f.agents.token_path).unwrap(),
        rotated
    );
    use core_agents::mcp::TokenAuth;
    assert!(f.agents.tokens().resolve(&token).is_none());
    assert!(f.agents.tokens().resolve(&rotated).is_some());
    f.agents.shutdown_upkeep_for_tests();
    std::fs::remove_dir_all(folder).unwrap();
}

#[test]
fn the_registry_has_the_app_tools() {
    let store = Arc::new(AgentStore::open_in_memory().unwrap());
    let registry = registry(store, &std::env::temp_dir(), None).unwrap();
    let names: Vec<String> = registry.specs().into_iter().map(|s| s.name).collect();
    for name in [
        "roots_list",
        "files_list",
        "system_overview",
        "projects_find",
    ] {
        assert!(names.iter().any(|n| n == name), "{name} in {names:?}");
    }
}

/// A record of `plan` as pending, without a store.
fn pending_record(plan: Plan) -> core_agents::store::PlanRecord {
    core_agents::store::PlanRecord {
        plan,
        state: PlanState::Pending,
        updated_ms: 0,
        decided_ms: None,
        decided_by: None,
        result: None,
        error: None,
    }
}

#[test]
fn a_tool_the_app_no_longer_has_counts_as_a_command() {
    let view = PlanView::of(&pending_record(plan()), &[], &ToolRegistry::new(), true);
    assert_eq!(view.tier, core_agents::Tier::Command);
    assert!(view.interactive);
    assert!(view.steps.iter().all(|s| s.command.is_none()));
    // With the app's tools, `files_move` is a change and its steps run no
    // command.
    let store = Arc::new(AgentStore::open_in_memory().unwrap());
    let registry = registry(store, &std::env::temp_dir(), None).unwrap();
    let view = PlanView::of(&pending_record(plan()), &[], &registry, false);
    assert_eq!(view.tier, core_agents::Tier::Change);
    assert!(view.steps.iter().all(|s| s.command.is_none()));
}

#[test]
fn a_project_check_shows_its_exact_command() {
    let dir = std::env::temp_dir().join(format!("app-agents-check-{}", std::process::id()));
    let step = Step {
        index: 0,
        kind: "projects.run_check".into(),
        params: json!({
            "path": dir,
            "program": "cargo",
            "args": ["test", "--workspace"],
            "commandLine": "cargo test --workspace",
            "timeoutSecs": 600,
        }),
        describe: "Run `cargo test --workspace`.".into(),
        risk: core_agents::Risk::High,
        undoable: false,
    };
    let draft = core_agents::PlanDraft {
        summary: "Run the tests".into(),
        steps: vec![step],
        fingerprints: vec![],
        needs_admin: false,
        undoable: core_agents::Undoable::No,
    };
    let plan = Plan::new(
        draft,
        core_agents::Source::External {
            client: "mcp".into(),
        },
        "projects_run_check",
        json!({}),
        1_000,
    )
    .unwrap();
    let store = Arc::new(AgentStore::open_in_memory().unwrap());
    let registry = registry(store, &std::env::temp_dir(), None).unwrap();
    let view = PlanView::of(&pending_record(plan), &[], &registry, false);
    assert_eq!(view.tier, core_agents::Tier::Command);
    let command = view.steps[0].command.as_ref().unwrap();
    assert_eq!(command.text, "cargo test --workspace");
    assert_eq!(command.cwd, dir.display().to_string());
    let json = serde_json::to_value(&view).unwrap();
    assert_eq!(json["tier"], "command");
    assert_eq!(json["interactive"], false);
    assert_eq!(
        json["steps"][0]["command"]["text"],
        "cargo test --workspace"
    );
}
