// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Tests of the agent store: migrations, round trips, compare-and-set,
//! integrity, purge and shared use from threads.

use std::path::PathBuf;
use std::sync::Arc;

use rusqlite::Connection;
use serde_json::json;

use super::migrate::MIGRATIONS;
use super::*;
use crate::ids::RunId;
use crate::plan::{Plan, PlanDraft, Step, Undoable};
use crate::tool::{Risk, RunnerKind, Source};

const DAY: i64 = 24 * 60 * 60 * 1000;

/// A database file in a fresh folder of the system temp dir, removed on drop.
struct TempDb(PathBuf);

impl TempDb {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("core-agents-store-{}", uuid::Uuid::new_v4()));
        Self(dir.join("agents.sqlite3"))
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        if let Some(dir) = self.0.parent() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

fn store() -> AgentStore {
    AgentStore::open_in_memory().unwrap()
}

fn new_run(started_ms: i64) -> NewRun {
    NewRun {
        id: RunId::new(),
        runner: RunnerKind::ClaudeCode,
        started_by: "user".into(),
        title: "Tidy Downloads".into(),
        prompt: "Sort my downloads".into(),
        folders: vec![PathBuf::from(r"C:\scratch\downloads")],
        model: Some("sonnet".into()),
        started_ms,
    }
}

fn plan(created_ms: i64) -> Plan {
    let draft = PlanDraft {
        summary: "Move one file".into(),
        steps: vec![Step {
            index: 0,
            kind: "files.move".into(),
            params: json!({ "from": "a.txt", "to": "b.txt" }),
            describe: "Move a.txt to b.txt".into(),
            risk: Risk::Medium,
            undoable: true,
        }],
        fingerprints: vec![],
        needs_admin: false,
        undoable: Undoable::Yes,
    };
    let source = Source::External {
        client: "test".into(),
    };
    Plan::new(draft, source, "files_move", json!({ "a": 1 }), created_ms).unwrap()
}

fn at(at_ms: i64) -> PlanUpdate {
    PlanUpdate {
        at_ms,
        ..PlanUpdate::default()
    }
}

fn user_version(conn: &Connection) -> i64 {
    conn.query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap()
}

#[test]
fn migrates_an_empty_database_to_the_current_version() {
    let db = TempDb::new();
    let store = AgentStore::open(&db.0).unwrap();
    {
        let conn = store.conn();
        assert_eq!(user_version(&conn), SCHEMA_VERSION);
        let mode: String = conn
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
        let keys: bool = conn
            .query_row("PRAGMA foreign_keys", [], |row| row.get(0))
            .unwrap();
        assert!(keys);
        let timeout: i64 = conn
            .query_row("PRAGMA busy_timeout", [], |row| row.get(0))
            .unwrap();
        assert_eq!(timeout, 5000);
    }
    drop(store);
    // Opening again leaves the schema as it is.
    let again = AgentStore::open(&db.0).unwrap();
    assert_eq!(user_version(&again.conn()), SCHEMA_VERSION);
}

#[test]
fn refuses_a_database_from_a_newer_app() {
    let db = TempDb::new();
    std::fs::create_dir_all(db.0.parent().unwrap()).unwrap();
    {
        let conn = Connection::open(&db.0).unwrap();
        conn.pragma_update(None, "user_version", 99).unwrap();
    }
    let err = AgentStore::open(&db.0).unwrap_err();
    assert!(matches!(err, StoreError::TooNew { found: 99, known } if known == SCHEMA_VERSION));
    assert!(
        err.to_string().contains("newer version of the app"),
        "{err}"
    );
}

#[test]
fn a_later_migration_upgrades_an_existing_database_and_keeps_its_data() {
    const V2: &str = "ALTER TABLE runs ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0;";
    let db = TempDb::new();
    let run = new_run(1_000);
    {
        let store = AgentStore::open(&db.0).unwrap();
        store.insert_run(&run).unwrap();
    }
    let both = [MIGRATIONS[0], V2];
    let upgraded = AgentStore::from_connection(Connection::open(&db.0).unwrap(), &both).unwrap();
    {
        let conn = upgraded.conn();
        assert_eq!(user_version(&conn), 2);
        let pinned: i64 = conn
            .query_row(
                "SELECT pinned FROM runs WHERE id = ?1",
                [run.id.as_str()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(pinned, 0);
    }
    assert_eq!(upgraded.get_run(&run.id).unwrap().unwrap().title, run.title);
    drop(upgraded);
    // The v1 code now refuses the v2 database.
    assert!(matches!(
        AgentStore::open(&db.0),
        Err(StoreError::TooNew { found: 2, .. })
    ));
}

#[test]
fn a_failing_migration_leaves_the_previous_version() {
    let db = TempDb::new();
    drop(AgentStore::open(&db.0).unwrap());
    let broken = [MIGRATIONS[0], "CREATE TABLE extra (x); THIS IS NOT SQL;"];
    assert!(AgentStore::from_connection(Connection::open(&db.0).unwrap(), &broken).is_err());
    let conn = Connection::open(&db.0).unwrap();
    assert_eq!(user_version(&conn), 1);
    let extra: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name = 'extra'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(extra, 0);
}

#[test]
fn runs_and_messages_round_trip() {
    let store = store();
    let run = new_run(1_000);
    store.insert_run(&run).unwrap();
    let stored = store.get_run(&run.id).unwrap().unwrap();
    assert_eq!(stored.state, RunState::Running);
    assert_eq!(stored.folders, run.folders);
    assert_eq!(stored.runner, RunnerKind::ClaudeCode);
    assert_eq!(stored.ended_ms, None);

    store.set_run_session(&run.id, "session-1").unwrap();
    store
        .set_run_state(&run.id, RunState::Finished, 5_000)
        .unwrap();
    let stored = store.get_run(&run.id).unwrap().unwrap();
    assert_eq!(
        (stored.state, stored.ended_ms),
        (RunState::Finished, Some(5_000))
    );
    assert_eq!(stored.session_ref.as_deref(), Some("session-1"));
    assert!(store.get_run(&RunId::new()).unwrap().is_none());
    assert!(matches!(
        store.set_run_state(&RunId::new(), RunState::Failed, 1),
        Err(StoreError::NotFound(_))
    ));

    let later = new_run(2_000);
    store.insert_run(&later).unwrap();
    let ids: Vec<_> = store
        .list_runs(10)
        .unwrap()
        .into_iter()
        .map(|r| r.id)
        .collect();
    assert_eq!(ids, vec![later.id.clone(), run.id.clone()]);
    assert_eq!(store.list_runs(1).unwrap().len(), 1);

    let first = store
        .append_message(&run.id, MessageRole::User, "Hi", 1_100)
        .unwrap();
    let second = store
        .append_message(&run.id, MessageRole::Assistant, "Hello", 1_200)
        .unwrap();
    assert_eq!((first.seq, second.seq), (0, 1));
    assert_eq!(store.list_messages(&run.id).unwrap(), vec![first, second]);
    assert!(store.list_messages(&later.id).unwrap().is_empty());
}

#[test]
fn tool_calls_round_trip_with_and_without_a_run() {
    let store = store();
    let run = new_run(1_000);
    store.insert_run(&run).unwrap();
    let p = plan(1_000);
    store.insert_plan(&p).unwrap();
    let from_run = NewToolCall {
        run_id: Some(run.id.clone()),
        actor: format!("agent:claude-code:{}", run.id),
        tool: "files_move".into(),
        args: json!({ "from": "a" }),
        outcome: "Planned 1 move".into(),
        plan_id: Some(p.id.clone()),
        at_ms: 1_500,
        duration_ms: 12,
        ok: true,
    };
    let external = NewToolCall {
        run_id: None,
        actor: "mcp:claude-code".into(),
        tool: "files_list".into(),
        args: json!({}),
        outcome: "The folder could not be read.".into(),
        plan_id: None,
        at_ms: 1_600,
        duration_ms: 3,
        ok: false,
    };
    let a = store.record_tool_call(&from_run).unwrap();
    let b = store.record_tool_call(&external).unwrap();
    let of_run = store.list_tool_calls(&run.id).unwrap();
    assert_eq!(of_run.len(), 1);
    assert_eq!(of_run[0].id, a);
    assert_eq!(of_run[0].call, from_run);
    let recent = store.recent_tool_calls(10).unwrap();
    assert_eq!(recent.iter().map(|c| c.id).collect::<Vec<_>>(), vec![b, a]);
    assert_eq!(recent[0].call, external);
}

#[test]
fn plans_round_trip_and_list_by_state() {
    let store = store();
    let first = plan(1_000);
    let second = plan(2_000);
    store.insert_plan(&first).unwrap();
    store.insert_plan(&second).unwrap();
    let stored = store.get_plan(&first.id).unwrap().unwrap();
    assert_eq!(stored.plan, first);
    assert_eq!(stored.state, PlanState::Pending);
    assert!(
        store
            .get_plan(&crate::ids::PlanId::new())
            .unwrap()
            .is_none()
    );

    store
        .transition_plan(
            &second.id,
            &[PlanState::Pending],
            PlanState::Approved,
            &at(3_000),
        )
        .unwrap();
    let pending = store.list_plans(&[PlanState::Pending]).unwrap();
    assert_eq!(
        pending.plans.iter().map(|p| &p.plan.id).collect::<Vec<_>>(),
        vec![&first.id]
    );
    assert!(pending.tampered.is_empty());
    let both = store
        .list_plans(&[PlanState::Pending, PlanState::Approved])
        .unwrap();
    assert_eq!(both.plans.len(), 2);
    assert_eq!(store.list_plans(&[]).unwrap(), PlanList::default());

    // A plan that does not match its hash is never stored.
    let mut forged = plan(1_000);
    forged.summary = "Something else".into();
    assert!(matches!(
        store.insert_plan(&forged),
        Err(StoreError::Invalid(_))
    ));
}

#[test]
fn transitions_are_compare_and_set() {
    let store = store();
    let p = plan(1_000);
    store.insert_plan(&p).unwrap();
    let approve = PlanUpdate {
        at_ms: 2_000,
        decided_by: Some("user".into()),
        ..PlanUpdate::default()
    };
    let approved = store
        .transition_plan(&p.id, &[PlanState::Pending], PlanState::Approved, &approve)
        .unwrap();
    assert_eq!(approved.state, PlanState::Approved);
    assert_eq!(approved.decided_ms, Some(2_000));
    assert_eq!(approved.decided_by.as_deref(), Some("user"));

    // A second approval (or a late deny) finds it no longer pending.
    let err = store
        .transition_plan(&p.id, &[PlanState::Pending], PlanState::Denied, &at(2_100))
        .unwrap_err();
    assert!(matches!(
        err,
        StoreError::WrongState {
            actual: PlanState::Approved,
            to: PlanState::Denied,
            ..
        }
    ));
    assert_eq!(
        err.to_string(),
        "The plan is approved, so it cannot become denied."
    );
    assert_eq!(
        store.get_plan(&p.id).unwrap().unwrap().state,
        PlanState::Approved
    );

    store
        .transition_plan(
            &p.id,
            &[PlanState::Approved],
            PlanState::Executing,
            &at(3_000),
        )
        .unwrap();
    let done = PlanUpdate {
        at_ms: 4_000,
        result: Some(json!({ "moved": 1 })),
        ..PlanUpdate::default()
    };
    let finished = store
        .transition_plan(&p.id, &[PlanState::Executing], PlanState::Done, &done)
        .unwrap();
    assert_eq!(finished.result, Some(json!({ "moved": 1 })));
    // The decision stays as it was.
    assert_eq!(finished.decided_ms, Some(2_000));
    assert_eq!(store.get_plan(&p.id).unwrap().unwrap(), finished);

    // Final states are never left, and a plan never moves to its own state.
    assert!(matches!(
        store.transition_plan(&p.id, &[PlanState::Done], PlanState::Executing, &at(5_000)),
        Err(StoreError::IllegalTransition {
            from: PlanState::Done,
            ..
        })
    ));
    assert!(matches!(
        store.transition_plan(&p.id, &[PlanState::Pending], PlanState::Pending, &at(5_000)),
        Err(StoreError::IllegalTransition { .. })
    ));
    assert!(matches!(
        store.transition_plan(
            &crate::ids::PlanId::new(),
            &[PlanState::Pending],
            PlanState::Approved,
            &at(1)
        ),
        Err(StoreError::NotFound(_))
    ));
}

#[test]
fn a_plan_changed_outside_the_app_is_refused() {
    let store = store();
    let p = plan(1_000);
    store.insert_plan(&p).unwrap();
    let mut changed = p.clone();
    changed.steps[0].params = json!({ "from": "a.txt", "to": r"C:\Windows\b.txt" });
    store
        .conn()
        .execute(
            "UPDATE plans SET plan = ?2 WHERE id = ?1",
            rusqlite::params![p.id.as_str(), serde_json::to_string(&changed).unwrap()],
        )
        .unwrap();
    let err = store.get_plan(&p.id).unwrap_err();
    assert!(matches!(err, StoreError::Tampered(ref id) if *id == p.id));
    assert_eq!(
        err.to_string(),
        "The stored plan was changed outside the app."
    );
    // Nor can it be approved.
    assert!(matches!(
        store.transition_plan(
            &p.id,
            &[PlanState::Pending],
            PlanState::Approved,
            &at(2_000)
        ),
        Err(StoreError::Tampered(_))
    ));

    // Unreadable JSON and a swapped hash column are refused the same way.
    store
        .conn()
        .execute("UPDATE plans SET plan = '{' WHERE id = ?1", [p.id.as_str()])
        .unwrap();
    assert!(matches!(
        store.get_plan(&p.id),
        Err(StoreError::Tampered(_))
    ));
    let q = plan(1_000);
    store.insert_plan(&q).unwrap();
    store
        .conn()
        .execute(
            "UPDATE plans SET hash = ?2 WHERE id = ?1",
            [q.id.as_str(), &"0".repeat(64)],
        )
        .unwrap();
    assert!(matches!(
        store.get_plan(&q.id),
        Err(StoreError::Tampered(_))
    ));
}

#[test]
fn a_tampered_plan_never_hides_the_other_pending_plans() {
    let store = store();
    let good_before = plan(1_000);
    let bad = plan(2_000);
    let good_after = plan(3_000);
    let unreadable = plan(4_000);
    for p in [&good_before, &bad, &good_after, &unreadable] {
        store.insert_plan(p).unwrap();
    }
    let mut changed = bad.clone();
    changed.summary = "Delete everything".into();
    store
        .conn()
        .execute(
            "UPDATE plans SET plan = ?2 WHERE id = ?1",
            rusqlite::params![bad.id.as_str(), serde_json::to_string(&changed).unwrap()],
        )
        .unwrap();
    // A row whose own id is not an id at all.
    store
        .conn()
        .execute(
            "UPDATE plans SET id = 'not-an-id' WHERE id = ?1",
            [unreadable.id.as_str()],
        )
        .unwrap();

    let list = store.list_plans(&[PlanState::Pending]).unwrap();
    assert_eq!(
        list.plans.iter().map(|p| &p.plan.id).collect::<Vec<_>>(),
        vec![&good_before.id, &good_after.id]
    );
    assert_eq!(list.tampered, vec![bad.id.clone()]);
    assert_eq!(list.unreadable, 1);

    // The tampered plan itself is still refused everywhere else.
    assert!(matches!(
        store.get_plan(&bad.id),
        Err(StoreError::Tampered(_))
    ));
    assert!(matches!(
        store.transition_plan(
            &bad.id,
            &[PlanState::Pending],
            PlanState::Approved,
            &at(5_000)
        ),
        Err(StoreError::Tampered(_))
    ));
    assert_eq!(
        store.get_plan(&good_after.id).unwrap().unwrap().state,
        PlanState::Pending
    );
}

#[test]
fn journal_round_trips_by_plan() {
    let store = store();
    let p = plan(1_000);
    store.insert_plan(&p).unwrap();
    let second = store
        .append_journal(&p.id, 1, "files.move", &json!({}), 2_100)
        .unwrap();
    let first = store
        .append_journal(&p.id, 0, "files.move", &json!({ "from": "a" }), 2_000)
        .unwrap();
    store
        .update_journal(
            first,
            JournalState::Done,
            Some(&json!({ "from": "a", "to": "b" })),
            2_050,
        )
        .unwrap();
    store
        .update_journal(second, JournalState::Failed, None, 2_150)
        .unwrap();
    store
        .update_journal(first, JournalState::Undone, None, 9_000)
        .unwrap();
    let entries = store.list_journal(&p.id).unwrap();
    assert_eq!(
        entries.iter().map(|e| e.id).collect::<Vec<_>>(),
        vec![first, second]
    );
    assert_eq!(entries[0].state, JournalState::Undone);
    assert_eq!(entries[0].data, json!({ "from": "a", "to": "b" }));
    assert_eq!(entries[0].undone_ms, Some(9_000));
    assert_eq!(entries[1].state, JournalState::Failed);
    assert_eq!(entries[1].undone_ms, None);
    assert!(matches!(
        store.update_journal(999, JournalState::Done, None, 1),
        Err(StoreError::NotFound(_))
    ));
}

#[test]
fn tasks_crud() {
    let store = store();
    let task = TaskRecord {
        id: "tidy-downloads".into(),
        name: "Tidy Downloads".into(),
        definition: json!({ "prompt": "Sort" }),
        created_ms: 1,
        updated_ms: 1,
        last_run_ms: None,
    };
    store.insert_task(&task).unwrap();
    assert!(store.insert_task(&task).is_err());
    assert_eq!(store.get_task(&task.id).unwrap(), Some(task.clone()));
    store
        .update_task(
            &task.id,
            "Downloads",
            &json!({ "prompt": "Sort by type" }),
            5,
        )
        .unwrap();
    store.set_task_last_run(&task.id, 7).unwrap();
    let changed = store.get_task(&task.id).unwrap().unwrap();
    assert_eq!(changed.name, "Downloads");
    assert_eq!((changed.updated_ms, changed.last_run_ms), (5, Some(7)));
    assert_eq!(store.list_tasks().unwrap(), vec![changed]);
    assert!(store.delete_task(&task.id).unwrap());
    assert!(!store.delete_task(&task.id).unwrap());
    assert!(matches!(
        store.set_task_last_run(&task.id, 8),
        Err(StoreError::NotFound(_))
    ));
    let bad = TaskRecord {
        id: " ".into(),
        ..task
    };
    assert!(matches!(
        store.insert_task(&bad),
        Err(StoreError::Invalid(_))
    ));
}

#[test]
fn purge_removes_old_finished_data_and_keeps_the_rest() {
    let store = store();
    let now = 100 * DAY;
    let old = now - 31 * DAY;
    let recent = now - DAY;

    let old_run = new_run(old);
    store.insert_run(&old_run).unwrap();
    store
        .set_run_state(&old_run.id, RunState::Finished, old + 1)
        .unwrap();
    store
        .append_message(&old_run.id, MessageRole::User, "old", old)
        .unwrap();
    let new_run_ = new_run(recent);
    store.insert_run(&new_run_).unwrap();
    store
        .append_message(&new_run_.id, MessageRole::User, "new", recent)
        .unwrap();
    let call = |run_id: Option<RunId>, at_ms| NewToolCall {
        run_id,
        actor: "mcp:test".into(),
        tool: "files_list".into(),
        args: json!({}),
        outcome: String::new(),
        plan_id: None,
        at_ms,
        duration_ms: 1,
        ok: true,
    };
    store
        .record_tool_call(&call(Some(old_run.id.clone()), old))
        .unwrap();
    store.record_tool_call(&call(None, old)).unwrap();
    store.record_tool_call(&call(None, recent)).unwrap();

    // Old plans in every state; only the finished ones may go.
    let mut kept = Vec::new();
    let mut removed = Vec::new();
    for state in [
        PlanState::Pending,
        PlanState::Approved,
        PlanState::Executing,
        PlanState::Denied,
        PlanState::Expired,
        PlanState::Done,
        PlanState::Failed,
    ] {
        let p = plan(old);
        store.insert_plan(&p).unwrap();
        store
            .append_journal(&p.id, 0, "files.move", &json!({}), old)
            .unwrap();
        let steps: &[PlanState] = match state {
            PlanState::Pending => &[],
            PlanState::Approved | PlanState::Denied | PlanState::Expired => &[state],
            PlanState::Executing => &[PlanState::Approved, PlanState::Executing],
            PlanState::Done | PlanState::Failed => {
                &[PlanState::Approved, PlanState::Executing, state]
            }
        };
        let mut from = PlanState::Pending;
        for &to in steps {
            store.transition_plan(&p.id, &[from], to, &at(old)).unwrap();
            from = to;
        }
        if state.is_final() {
            removed.push(p.id);
        } else {
            kept.push(p.id);
        }
    }
    // A plan that finished recently stays.
    let fresh = plan(old);
    store.insert_plan(&fresh).unwrap();
    store
        .transition_plan(
            &fresh.id,
            &[PlanState::Pending],
            PlanState::Denied,
            &at(recent),
        )
        .unwrap();
    kept.push(fresh.id);

    let task = TaskRecord {
        id: "t".into(),
        name: "Old task".into(),
        definition: json!({}),
        created_ms: 0,
        updated_ms: 0,
        last_run_ms: Some(0),
    };
    store.insert_task(&task).unwrap();

    let counts = store.purge(now).unwrap();
    assert_eq!(
        counts,
        PurgeCounts {
            runs: 1,
            messages: 1,
            tool_calls: 2,
            plans: 4,
            journal: 4,
        }
    );
    assert!(store.get_run(&old_run.id).unwrap().is_none());
    assert!(store.get_run(&new_run_.id).unwrap().is_some());
    assert_eq!(store.list_messages(&new_run_.id).unwrap().len(), 1);
    assert_eq!(store.recent_tool_calls(10).unwrap().len(), 1);
    for id in &kept {
        assert!(store.get_plan(id).unwrap().is_some());
    }
    for id in &removed {
        assert!(store.get_plan(id).unwrap().is_none());
        assert!(store.list_journal(id).unwrap().is_empty());
    }
    assert_eq!(store.list_journal(&kept[0]).unwrap().len(), 1);
    assert_eq!(store.get_task("t").unwrap(), Some(task));
    // Nothing more to remove.
    assert_eq!(store.purge(now).unwrap(), PurgeCounts::default());
}

#[test]
fn two_threads_share_the_store() {
    let store = Arc::new(store());
    let run = new_run(1);
    store.insert_run(&run).unwrap();
    let p = plan(1);
    store.insert_plan(&p).unwrap();
    let workers: Vec<_> = (0..2)
        .map(|worker| {
            let store = Arc::clone(&store);
            let run_id = run.id.clone();
            let plan_id = p.id.clone();
            std::thread::spawn(move || {
                let mut won = 0;
                for i in 0..50 {
                    store
                        .append_message(&run_id, MessageRole::Tool, &format!("{worker}-{i}"), i)
                        .unwrap();
                    if store
                        .transition_plan(
                            &plan_id,
                            &[PlanState::Pending],
                            PlanState::Approved,
                            &at(i),
                        )
                        .is_ok()
                    {
                        won += 1;
                    }
                }
                won
            })
        })
        .collect();
    let wins: i32 = workers.into_iter().map(|w| w.join().unwrap()).sum();
    // Exactly one approval wins the race.
    assert_eq!(wins, 1);
    let messages = store.list_messages(&run.id).unwrap();
    assert_eq!(messages.len(), 100);
    assert!(messages.iter().enumerate().all(|(i, m)| m.seq == i as i64));
}

#[test]
fn store_errors_become_tool_errors() {
    let missing: ToolError = StoreError::NotFound("The plan x".into()).into();
    assert_eq!(missing, ToolError::NotFound("The plan x".into()));
    let tampered: ToolError = StoreError::Tampered(crate::ids::PlanId::new()).into();
    assert_eq!(
        tampered,
        ToolError::Failed("The stored plan was changed outside the app.".into())
    );
}
