// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Saved tasks (milestone M4): a name and a JSON definition. Only storage
//! for now; what a definition holds is decided with M4. Never purged.

use rusqlite::{OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use super::runs::found;
use super::{AgentStore, StoreError, from_json, to_json};

/// Longest task id accepted.
pub const MAX_TASK_ID: usize = 128;

/// A saved task.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskRecord {
    /// The task's id (chosen by the caller, unique).
    pub id: String,
    /// Its name.
    pub name: String,
    /// What it does; the shape is decided with M4.
    pub definition: serde_json::Value,
    /// When it was saved first.
    pub created_ms: i64,
    /// When it was last changed.
    pub updated_ms: i64,
    /// When it last ran.
    pub last_run_ms: Option<i64>,
}

type RawTask = (String, String, String, i64, i64, Option<i64>);

const TASK_COLUMNS: &str = "id, name, definition, created_ms, updated_ms, last_run_ms";

fn raw_task(row: &Row<'_>) -> rusqlite::Result<RawTask> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
    ))
}

fn task_from_raw(raw: RawTask) -> Result<TaskRecord, StoreError> {
    let (id, name, definition, created_ms, updated_ms, last_run_ms) = raw;
    Ok(TaskRecord {
        id,
        name,
        definition: from_json(&definition)?,
        created_ms,
        updated_ms,
        last_run_ms,
    })
}

fn check_id(id: &str) -> Result<(), StoreError> {
    if id.trim().is_empty() || id.len() > MAX_TASK_ID || id.chars().any(char::is_control) {
        return Err(StoreError::Invalid(format!(
            "a task id must be 1 to {MAX_TASK_ID} characters without control characters"
        )));
    }
    Ok(())
}

impl AgentStore {
    /// Saves a new task. Fails when a task with its id exists.
    pub fn insert_task(&self, task: &TaskRecord) -> Result<(), StoreError> {
        check_id(&task.id)?;
        let definition = to_json(&task.definition)?;
        self.conn().execute(
            "INSERT INTO tasks (id, name, definition, created_ms, updated_ms, last_run_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                task.id,
                task.name,
                definition,
                task.created_ms,
                task.updated_ms,
                task.last_run_ms
            ],
        )?;
        Ok(())
    }

    /// The task `id`, or `None`.
    pub fn get_task(&self, id: &str) -> Result<Option<TaskRecord>, StoreError> {
        let raw = self
            .conn()
            .query_row(
                &format!("SELECT {TASK_COLUMNS} FROM tasks WHERE id = ?1"),
                [id],
                raw_task,
            )
            .optional()?;
        raw.map(task_from_raw).transpose()
    }

    /// Every saved task, by name.
    pub fn list_tasks(&self) -> Result<Vec<TaskRecord>, StoreError> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {TASK_COLUMNS} FROM tasks ORDER BY name, id"
        ))?;
        let raws = stmt
            .query_map([], raw_task)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        raws.into_iter().map(task_from_raw).collect()
    }

    /// Changes a task's name and definition.
    pub fn update_task(
        &self,
        id: &str,
        name: &str,
        definition: &serde_json::Value,
        updated_ms: i64,
    ) -> Result<(), StoreError> {
        let definition = to_json(definition)?;
        let changed = self.conn().execute(
            "UPDATE tasks SET name = ?2, definition = ?3, updated_ms = ?4 WHERE id = ?1",
            params![id, name, definition, updated_ms],
        )?;
        found(changed, || format!("The task \"{id}\""))
    }

    /// Records when a task last ran.
    pub fn set_task_last_run(&self, id: &str, at_ms: i64) -> Result<(), StoreError> {
        let changed = self.conn().execute(
            "UPDATE tasks SET last_run_ms = ?2 WHERE id = ?1",
            params![id, at_ms],
        )?;
        found(changed, || format!("The task \"{id}\""))
    }

    /// Deletes a task; `false` when there was none.
    pub fn delete_task(&self, id: &str) -> Result<bool, StoreError> {
        Ok(self
            .conn()
            .execute("DELETE FROM tasks WHERE id = ?1", [id])?
            > 0)
    }
}
