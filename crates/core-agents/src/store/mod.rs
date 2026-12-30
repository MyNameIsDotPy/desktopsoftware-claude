// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! `AgentStore`: everything the agent engine keeps, in one SQLite database
//! (`agents.sqlite3` in the app data folder; ADR-010).
//!
//! It holds runs and their messages, every tool call, the plans the user
//! approves (with their state), the undo journal of executed steps, and
//! saved tasks. No SQL lives outside this module: the engine uses the typed
//! methods below.
//!
//! - One connection behind a [`Mutex`], so the store is `Send + Sync` and the
//!   engine shares it through an `Arc`. Each method holds the lock for its
//!   whole statement or transaction, so compare-and-set updates are atomic.
//! - WAL journal, `busy_timeout` 5000 ms, foreign keys on.
//! - Schema versions through `PRAGMA user_version` (`migrate.rs`); a database
//!   from a newer app is refused, never guessed at.
//! - A stored plan is checked against its hash whenever it is loaded; a
//!   mismatch is an error, never a plan that runs. Lists leave such a plan
//!   out and name it, so it cannot hide the others.
//! - [`AgentStore::purge`] removes data older than 30 days, but never plans
//!   that wait for or are in execution, and never saved tasks.

mod migrate;
mod plans;
mod runs;
mod tasks;

use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::error::ToolError;
use crate::ids::PlanId;

pub use migrate::SCHEMA_VERSION;
pub use plans::{JournalEntry, JournalState, PlanList, PlanRecord, PlanState, PlanUpdate};
pub use runs::{
    MessageRecord, MessageRole, NewRun, NewToolCall, RunRecord, RunState, ToolCallRecord,
};
pub use tasks::TaskRecord;

/// How long runs, messages, tool calls and finished plans are kept: 30
/// days, in milliseconds.
pub const RETENTION_MS: i64 = 30 * 24 * 60 * 60 * 1000;

/// Why the agents database could not do what was asked.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// SQLite itself failed (locked, disk full, corrupt file, ...).
    #[error("The agents database could not be used: {0}.")]
    Sqlite(#[from] rusqlite::Error),
    /// The folder for the database could not be created.
    #[error("The folder for the agents database could not be created: {0}.")]
    Io(#[from] std::io::Error),
    /// The database was made by a newer version of the app.
    #[error(
        "The agents database was made by a newer version of the app (schema {found}, this version knows up to {known}). Update the app to use it."
    )]
    TooNew {
        /// The database's `user_version`.
        found: i64,
        /// The newest version this code knows.
        known: i64,
    },
    /// The run, plan, journal entry or task does not exist.
    #[error("{0} was not found.")]
    NotFound(String),
    /// A compare-and-set transition found the plan in another state.
    #[error("The plan is {actual}, so it cannot become {to}.")]
    WrongState {
        /// The plan.
        id: PlanId,
        /// Its state now.
        actual: PlanState,
        /// The state it was to move to.
        to: PlanState,
    },
    /// A transition no plan may make (out of a final state, or to itself).
    #[error("A plan cannot go from {from} to {to}.")]
    IllegalTransition {
        /// The state the plan is in.
        from: PlanState,
        /// The state it was to move to.
        to: PlanState,
    },
    /// The stored plan no longer matches its hash.
    #[error("The stored plan was changed outside the app.")]
    Tampered(PlanId),
    /// A stored value could not be read back (bad JSON, unknown state).
    #[error("The agents database holds a value it cannot read: {0}.")]
    Corrupt(String),
    /// A value could not be stored (e.g. a path that is not valid Unicode).
    #[error("The value cannot be stored: {0}.")]
    Invalid(String),
}

impl From<StoreError> for ToolError {
    fn from(err: StoreError) -> Self {
        match err {
            StoreError::NotFound(what) => ToolError::NotFound(what),
            other => ToolError::Failed(other.to_string()),
        }
    }
}

/// What [`AgentStore::purge`] removed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PurgeCounts {
    /// Runs removed.
    pub runs: usize,
    /// Messages removed (of the removed runs).
    pub messages: usize,
    /// Tool calls removed.
    pub tool_calls: usize,
    /// Finished plans removed.
    pub plans: usize,
    /// Journal entries removed (of the removed plans).
    pub journal: usize,
}

/// The agent engine's database. Cheap to share through an `Arc`.
#[derive(Debug)]
pub struct AgentStore {
    conn: Mutex<Connection>,
}

impl AgentStore {
    /// Opens (or creates) the database at `path` and brings its schema up to
    /// date. Refuses a database made by a newer version of the app.
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        Self::from_connection(Connection::open(path)?, migrate::MIGRATIONS)
    }

    /// A fresh in-memory store, for tests.
    pub fn open_in_memory() -> Result<Self, StoreError> {
        Self::from_connection(Connection::open_in_memory()?, migrate::MIGRATIONS)
    }

    fn from_connection(mut conn: Connection, migrations: &[&str]) -> Result<Self, StoreError> {
        // An in-memory database answers "memory"; that is fine.
        let _mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))?;
        conn.pragma_update(None, "busy_timeout", 5000)?;
        conn.pragma_update(None, "foreign_keys", true)?;
        migrate::migrate(&mut conn, migrations)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// The connection. A panic in another thread leaves SQLite consistent
    /// (an open transaction is rolled back on drop), so a poisoned lock is
    /// still usable.
    fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Removes what is older than [`RETENTION_MS`] at `now_ms`: runs (by
    /// their end, or start while unfinished) with their messages and tool
    /// calls, other tool calls, and finished plans (denied, expired, done,
    /// failed; by their last change) with their journal. Pending, approved
    /// and executing plans and saved tasks are never removed.
    pub fn purge(&self, now_ms: i64) -> Result<PurgeCounts, StoreError> {
        let cutoff = now_ms.saturating_sub(RETENTION_MS);
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let old_runs = "SELECT id FROM runs WHERE COALESCE(ended_ms, started_ms) < ?1";
        let messages = tx.execute(
            &format!("DELETE FROM messages WHERE run_id IN ({old_runs})"),
            [cutoff],
        )?;
        let tool_calls = tx.execute(
            &format!("DELETE FROM tool_calls WHERE at_ms < ?1 OR run_id IN ({old_runs})"),
            [cutoff],
        )?;
        let runs = tx.execute(
            "DELETE FROM runs WHERE COALESCE(ended_ms, started_ms) < ?1",
            [cutoff],
        )?;
        let old_plans = format!(
            "SELECT id FROM plans WHERE updated_ms < ?1 AND state IN ({})",
            PlanState::FINISHED
                .iter()
                .map(|s| format!("'{}'", s.as_str()))
                .collect::<Vec<_>>()
                .join(",")
        );
        let journal = tx.execute(
            &format!("DELETE FROM journal WHERE plan_id IN ({old_plans})"),
            [cutoff],
        )?;
        let plans = tx.execute(
            &format!("DELETE FROM plans WHERE id IN ({old_plans})"),
            [cutoff],
        )?;
        tx.commit()?;
        Ok(PurgeCounts {
            runs,
            messages,
            tool_calls,
            plans,
            journal,
        })
    }
}

/// Defines a fieldless enum stored as a lower-case word.
macro_rules! stored_enum {
    ($(#[$doc:meta])* $name:ident { $($(#[$vdoc:meta])* $variant:ident => $text:literal),+ $(,)? }) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        pub enum $name {
            $($(#[$vdoc])* $variant),+
        }

        impl $name {
            /// The word stored in the database.
            pub fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $text),+
                }
            }

            /// The value for a stored word.
            pub fn parse(text: &str) -> Result<Self, $crate::store::StoreError> {
                match text {
                    $($text => Ok(Self::$variant),)+
                    other => Err($crate::store::StoreError::Corrupt(format!(
                        "\"{other}\" is not a known {}",
                        stringify!($name)
                    ))),
                }
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}
pub(crate) use stored_enum;

/// JSON text for a column.
fn to_json<T: Serialize>(value: &T) -> Result<String, StoreError> {
    serde_json::to_string(value).map_err(|err| StoreError::Invalid(err.to_string()))
}

/// A JSON column read back.
fn from_json<T: serde::de::DeserializeOwned>(text: &str) -> Result<T, StoreError> {
    serde_json::from_str(text).map_err(|err| StoreError::Corrupt(err.to_string()))
}

#[cfg(test)]
mod tests;
