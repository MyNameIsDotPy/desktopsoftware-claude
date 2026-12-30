// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Schema migrations through `PRAGMA user_version`.
//!
//! [`MIGRATIONS`] is an ordered list: entry `n` brings a database from
//! version `n` to `n + 1`. Each step runs in its own transaction together
//! with the version bump, so a failed step leaves the database at the
//! version before it. Steps are only ever appended, never edited.

use rusqlite::Connection;

use super::StoreError;

/// Schema v1. Times are milliseconds since the Unix epoch; JSON columns are
/// UTF-8 text.
const V1: &str = "
-- One agent run started by the app (a conversation with a runner).
-- state: running | finished | failed | cancelled.
CREATE TABLE runs (
    id          TEXT PRIMARY KEY,          -- RunId
    runner      TEXT NOT NULL,             -- RunnerKind (camelCase)
    started_by  TEXT NOT NULL,             -- who started it: 'user', 'task:<id>', ...
    title       TEXT NOT NULL,
    prompt      TEXT NOT NULL,
    state       TEXT NOT NULL,
    started_ms  INTEGER NOT NULL,
    ended_ms    INTEGER,
    folders     TEXT NOT NULL,             -- JSON array of the folders the run may use
    model       TEXT,
    session_ref TEXT                       -- the runner's own session id, to resume
);
CREATE INDEX runs_by_started ON runs (started_ms);

-- The conversation of a run, in order. role: user | assistant | tool | system.
CREATE TABLE messages (
    id     INTEGER PRIMARY KEY,
    run_id TEXT NOT NULL REFERENCES runs (id) ON DELETE CASCADE,
    seq    INTEGER NOT NULL,
    role   TEXT NOT NULL,
    text   TEXT NOT NULL,
    at_ms  INTEGER NOT NULL,
    UNIQUE (run_id, seq)
);

-- Every plan a Change or Command tool made, as the user approves it.
-- plan is the full Plan JSON; hash repeats Plan.hash for a quick check.
-- state: pending | approved | denied | expired | executing | done | failed.
CREATE TABLE plans (
    id          TEXT PRIMARY KEY,          -- PlanId
    plan        TEXT NOT NULL,
    hash        TEXT NOT NULL,
    state       TEXT NOT NULL,
    created_ms  INTEGER NOT NULL,
    updated_ms  INTEGER NOT NULL,          -- last state change (purge age)
    decided_ms  INTEGER,
    decided_by  TEXT,
    result      TEXT,                      -- JSON, set by the executor
    error       TEXT
);
CREATE INDEX plans_by_state ON plans (state, created_ms);

-- Every tool call, from a run or an external MCP client (run_id NULL).
CREATE TABLE tool_calls (
    id          INTEGER PRIMARY KEY,
    run_id      TEXT REFERENCES runs (id) ON DELETE CASCADE,
    actor       TEXT NOT NULL,             -- audit actor (ADR-011)
    tool        TEXT NOT NULL,
    args        TEXT NOT NULL,             -- JSON
    outcome     TEXT NOT NULL,             -- short summary
    plan_id     TEXT REFERENCES plans (id) ON DELETE SET NULL,
    at_ms       INTEGER NOT NULL,
    duration_ms INTEGER NOT NULL,
    ok          INTEGER NOT NULL           -- 0 or 1
);
CREATE INDEX tool_calls_by_run ON tool_calls (run_id, at_ms);
CREATE INDEX tool_calls_by_time ON tool_calls (at_ms);

-- The undo journal (ADR-009): one row per executed step, written before the
-- step runs. state: started | done | failed | undone. data: JSON undo data.
CREATE TABLE journal (
    id         INTEGER PRIMARY KEY,
    plan_id    TEXT NOT NULL REFERENCES plans (id) ON DELETE CASCADE,
    step_index INTEGER NOT NULL,
    kind       TEXT NOT NULL,
    state      TEXT NOT NULL,
    data       TEXT NOT NULL,
    at_ms      INTEGER NOT NULL,
    undone_ms  INTEGER
);
CREATE INDEX journal_by_plan ON journal (plan_id, step_index);

-- Saved tasks (M4). Never purged.
CREATE TABLE tasks (
    id          TEXT PRIMARY KEY,
    name        TEXT NOT NULL,
    definition  TEXT NOT NULL,             -- JSON
    created_ms  INTEGER NOT NULL,
    updated_ms  INTEGER NOT NULL,
    last_run_ms INTEGER
);
";

/// Every schema step, in order.
pub(super) const MIGRATIONS: &[&str] = &[V1];

/// The schema version this code creates and understands.
pub const SCHEMA_VERSION: i64 = MIGRATIONS.len() as i64;

/// Brings `conn` up to `migrations.len()`; refuses a newer database.
pub(super) fn migrate(conn: &mut Connection, migrations: &[&str]) -> Result<(), StoreError> {
    let known = migrations.len() as i64;
    let found: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if found < 0 {
        return Err(StoreError::Corrupt(format!(
            "the schema version {found} is not one the app writes"
        )));
    }
    if found > known {
        return Err(StoreError::TooNew { found, known });
    }
    for (index, step) in migrations.iter().enumerate().skip(found as usize) {
        let tx = conn.transaction()?;
        tx.execute_batch(step)?;
        tx.pragma_update(None, "user_version", index as i64 + 1)?;
        tx.commit()?;
    }
    Ok(())
}
