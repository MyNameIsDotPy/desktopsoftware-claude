// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Step handlers: the code that performs and undoes one kind of step.
//!
//! Each tool module implements [`StepHandler`] for the step kinds its plans
//! use (e.g. `"files.move"`) and registers it. The executor (task T1.4) runs
//! the steps of an **approved** plan through them: it re-checks the policy
//! and fingerprints, writes the journal entry as `started`, calls
//! [`StepHandler::run`], stores the returned journal data and marks it
//! `done` (ADR-009). This is the only place where agents change the system.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::error::ToolError;
use crate::plan::Step;
use crate::registry::RegistryError;
use crate::tool::ToolCtx;

/// Performs and undoes the steps of one kind.
pub trait StepHandler: Send + Sync {
    /// The step kind handled, `<module>.<operation>` (e.g. `"files.move"`).
    fn kind(&self) -> &'static str;

    /// Whether this step needs administrator rights (then it runs in the
    /// elevated helper).
    fn needs_admin(&self, step: &Step) -> bool;

    /// Performs the step of an approved plan. Returns the journal data
    /// needed to undo it (e.g. where the file went).
    fn run(&self, ctx: &ToolCtx, step: &Step) -> Result<serde_json::Value, ToolError>;

    /// Undoes a step that [`run`](Self::run) performed, from its journal
    /// data. Must refuse if the target is no longer as the step left it.
    fn undo(
        &self,
        ctx: &ToolCtx,
        step: &Step,
        journal: &serde_json::Value,
    ) -> Result<(), ToolError>;

    /// What the agent is told of a step that ran, from its journal data, or
    /// `None` for nothing beyond the step's status (the default). Kept
    /// small (ADR-005a): the journal keeps the full data for the History
    /// page, the agent gets e.g. only the end of a command's output.
    fn agent_result(
        &self,
        _step: &Step,
        _journal: &serde_json::Value,
    ) -> Option<serde_json::Value> {
        None
    }

    /// For a step that runs a command: the exact command text that
    /// [`run`](Self::run) will start and its working folder, derived from
    /// the same parameters `run` uses. The approval dialog shows it verbatim
    /// in its command confirmation. `None` (the default) for every step
    /// that runs no command.
    fn command_text(&self, _step: &Step) -> Option<CommandView> {
        None
    }
}

/// The command a step runs, as the user confirms it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandView {
    /// The exact command line.
    pub text: String,
    /// The folder it runs in.
    pub cwd: String,
}

/// Whether `kind` is a valid step kind: lower-case ASCII letters, digits and
/// `_`, in at least two dot-separated parts (`files.move`).
pub fn is_valid_kind(kind: &str) -> bool {
    let parts: Vec<&str> = kind.split('.').collect();
    parts.len() >= 2
        && parts.iter().all(|p| {
            p.starts_with(|c: char| c.is_ascii_lowercase())
                && p.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        })
}

/// The step handlers, by kind.
#[derive(Default, Clone)]
pub struct StepHandlers {
    by_kind: BTreeMap<&'static str, Arc<dyn StepHandler>>,
}

impl StepHandlers {
    /// No handlers.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a handler; refuses an invalid kind or one already registered.
    pub fn register(&mut self, handler: Arc<dyn StepHandler>) -> Result<(), RegistryError> {
        let kind = handler.kind();
        if !is_valid_kind(kind) {
            return Err(RegistryError::InvalidStepKind(kind.to_string()));
        }
        if self.by_kind.contains_key(kind) {
            return Err(RegistryError::DuplicateStepKind(kind.to_string()));
        }
        self.by_kind.insert(kind, handler);
        Ok(())
    }

    /// The handler for `kind`.
    pub fn get(&self, kind: &str) -> Option<Arc<dyn StepHandler>> {
        self.by_kind.get(kind).cloned()
    }

    /// The registered kinds, sorted.
    pub fn kinds(&self) -> Vec<&'static str> {
        self.by_kind.keys().copied().collect()
    }
}

impl std::fmt::Debug for StepHandlers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StepHandlers")
            .field("kinds", &self.kinds())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kind_format() {
        assert!(is_valid_kind("files.move"));
        assert!(is_valid_kind("system.service_set"));
        assert!(!is_valid_kind("files"));
        assert!(!is_valid_kind("Files.move"));
        assert!(!is_valid_kind("files..move"));
        assert!(!is_valid_kind(".move"));
        assert!(!is_valid_kind("files.1move"));
        assert!(!is_valid_kind(""));
    }
}
