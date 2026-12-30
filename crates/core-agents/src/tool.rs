// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! The [`Tool`] trait and what describes and surrounds a tool call.
//!
//! Tiers (ADR-003):
//!
//! - [`Tier::Read`] tools run at once and return [`ToolOutcome::Done`].
//! - [`Tier::Change`] and [`Tier::Command`] tools only **plan**: they return
//!   [`ToolOutcome::Plan`] with a [`PlanDraft`] and **must not change the
//!   system while planning** (no writes, moves, deletes, registry or service
//!   changes, no commands started). They may read, to build the preview and
//!   the [`Fingerprint`](crate::Fingerprint)s. The plan runs only after the
//!   user allows it, through the [`StepHandler`](crate::StepHandler)s.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

use crate::error::ToolError;
use crate::ids::RunId;
use crate::plan::PlanDraft;
use crate::policy::{PathPolicy, PolicyError, RootChecks};

/// How much a tool may do, which decides whether it needs approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Tier {
    /// Looks only; runs at once.
    Read,
    /// Changes files or system state; previewed plan, needs Allow, undoable
    /// where the operation allows.
    Change,
    /// Runs a command; always needs Allow, never undoable.
    Command,
}

/// How risky an action is, for the approval dialog and the audit log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Risk {
    /// Read-only.
    Low,
    /// A change the user approved.
    Medium,
    /// A command, or anything that needs administrator rights.
    High,
}

impl Risk {
    /// The risk of a tool of `tier` (ADR-011): Read is low, Change medium,
    /// Command or anything needing admin high.
    pub fn from_tier(tier: Tier, needs_admin: bool) -> Self {
        match (tier, needs_admin) {
            (_, true) | (Tier::Command, _) => Self::High,
            (Tier::Change, false) => Self::Medium,
            (Tier::Read, false) => Self::Low,
        }
    }
}

impl From<Tier> for Risk {
    fn from(tier: Tier) -> Self {
        Self::from_tier(tier, false)
    }
}

/// What a tool is, as listed to agents (MCP `tools/list`) and to the UI.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolSpec {
    /// Unique name, lower case with underscores (e.g. `files_move`).
    pub name: String,
    /// Short human title.
    pub title: String,
    /// What it does, for the model and the user.
    pub description: String,
    /// JSON Schema of the arguments.
    pub input_schema: serde_json::Value,
    /// Read, Change or Command.
    pub tier: Tier,
    /// May need administrator rights (runs in the elevated helper).
    pub needs_admin: bool,
    /// Uses the network (ADR-016).
    pub network: bool,
}

impl ToolSpec {
    /// The tool's risk, from its tier and `needs_admin`.
    pub fn risk(&self) -> Risk {
        Risk::from_tier(self.tier, self.needs_admin)
    }
}

/// Which runner program drives a run started by the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RunnerKind {
    /// Claude Code (`claude -p`).
    ClaudeCode,
    /// OpenCode (`opencode run`).
    OpenCode,
    /// The app's own loop against a local Ollama model.
    Ollama,
}

impl RunnerKind {
    /// The kebab-case name used in audit actors (`claude-code`, `opencode`,
    /// `ollama`). The serde wire form stays camelCase.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::OpenCode => "opencode",
            Self::Ollama => "ollama",
        }
    }
}

/// Who is calling a tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Source {
    /// An MCP client the user started in a terminal (Claude Code, OpenCode).
    External {
        /// The client's name as it introduced itself (untrusted text).
        client: String,
    },
    /// A run started by the app.
    Run {
        /// The run.
        run_id: RunId,
        /// The runner driving it.
        runner: RunnerKind,
    },
}

impl Source {
    /// The audit actor (ADR-011): `agent:<runner>:<run-id>` for runs,
    /// `mcp:<client-name>` for external clients.
    pub fn actor(&self) -> String {
        match self {
            Self::External { client } => format!("mcp:{client}"),
            Self::Run { run_id, runner } => format!("agent:{}:{run_id}", runner.as_str()),
        }
    }
}

/// Everything a tool call or a step gets besides its arguments.
#[derive(Debug, Clone)]
pub struct ToolCtx {
    /// Who is calling.
    pub source: Source,
    /// The path policy every path argument goes through.
    pub policy: Arc<PathPolicy>,
    /// Set when the run is stopped; long work checks it and returns
    /// [`ToolError::Cancelled`].
    pub cancel: Arc<AtomicBool>,
    /// The time of the call, in milliseconds since the Unix epoch.
    pub now_ms: i64,
    /// Roots whose final path [`check_write`](Self::check_write) already
    /// checked during this call (clones share it). The executor starts each
    /// plan execution with a fresh one ([`with_fresh_checks`](Self::with_fresh_checks)),
    /// so nothing is remembered from planning, which may be minutes earlier.
    pub root_checks: Arc<RootChecks>,
}

impl ToolCtx {
    /// A context for `source` with a fresh, unset cancel flag.
    pub fn new(source: Source, policy: Arc<PathPolicy>, now_ms: i64) -> Self {
        Self {
            source,
            policy,
            cancel: Arc::new(AtomicBool::new(false)),
            now_ms,
            root_checks: Arc::new(RootChecks::new()),
        }
    }

    /// The same context (source, policy, cancel flag) with an empty
    /// root-check cache, for a new plan execution.
    pub fn with_fresh_checks(&self) -> Self {
        Self {
            root_checks: Arc::new(RootChecks::new()),
            ..self.clone()
        }
    }

    /// Whether the run was stopped.
    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// `Err(ToolError::Cancelled)` if the run was stopped.
    pub fn check_cancelled(&self) -> Result<(), ToolError> {
        if self.is_cancelled() {
            Err(ToolError::Cancelled)
        } else {
            Ok(())
        }
    }

    /// Shortcut for [`PathPolicy::check_read`].
    pub fn check_read(&self, path: &std::path::Path) -> Result<PathBuf, PolicyError> {
        self.policy.check_read(path)
    }

    /// [`PathPolicy::check_write`], with the root's final-path check made
    /// once per root for this context ([`PathPolicy::check_write_cached`]).
    pub fn check_write(&self, path: &std::path::Path) -> Result<PathBuf, PolicyError> {
        self.policy.check_write_cached(path, &self.root_checks)
    }
}

/// The answer of a Read tool.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolResult {
    /// A short human summary (MCP text content).
    pub summary: String,
    /// The structured data (MCP `structuredContent`).
    pub data: serde_json::Value,
}

/// What a tool call produced.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "camelCase")]
pub enum ToolOutcome {
    /// A Read tool's answer, or a Change or Command tool saying there is
    /// nothing to do (ADR-005a); nothing was changed.
    Done(ToolResult),
    /// A Change or Command tool's proposal; nothing was changed yet.
    Plan(PlanDraft),
}

/// A tool agents can call.
///
/// Implementations live in their own modules (`tools/files`, ...) and are
/// registered in the [`ToolRegistry`](crate::ToolRegistry). `call` must
/// check every path argument with the [`ToolCtx`]'s policy. For
/// [`Tier::Change`] and [`Tier::Command`] tools, `call` only plans and
/// **must not change the system**; the changes are made by the
/// [`StepHandler`](crate::StepHandler)s once the user allows the plan.
pub trait Tool: Send + Sync {
    /// The tool's description; must not change after registration.
    fn spec(&self) -> &ToolSpec;

    /// Runs (Read) or plans (Change, Command) the call.
    fn call(&self, ctx: &ToolCtx, args: serde_json::Value) -> Result<ToolOutcome, ToolError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn risk_from_tier() {
        assert_eq!(Risk::from(Tier::Read), Risk::Low);
        assert_eq!(Risk::from(Tier::Change), Risk::Medium);
        assert_eq!(Risk::from(Tier::Command), Risk::High);
        assert_eq!(Risk::from_tier(Tier::Read, true), Risk::High);
        assert_eq!(Risk::from_tier(Tier::Change, true), Risk::High);
        assert_eq!(Risk::from_tier(Tier::Command, true), Risk::High);
    }

    #[test]
    fn source_wire_form_and_actor() {
        let run_id = RunId::new();
        let source = Source::Run {
            run_id: run_id.clone(),
            runner: RunnerKind::ClaudeCode,
        };
        let json = serde_json::to_value(&source).unwrap();
        assert_eq!(
            json,
            serde_json::json!({ "kind": "run", "runId": run_id.as_str(), "runner": "claudeCode" })
        );
        assert_eq!(source.actor(), format!("agent:claude-code:{run_id}"));
        assert_eq!(RunnerKind::ClaudeCode.as_str(), "claude-code");
        assert_eq!(RunnerKind::OpenCode.as_str(), "opencode");
        assert_eq!(RunnerKind::Ollama.as_str(), "ollama");
        let open = Source::Run {
            run_id: run_id.clone(),
            runner: RunnerKind::OpenCode,
        };
        assert_eq!(open.actor(), format!("agent:opencode:{run_id}"));
        let ext = Source::External {
            client: "claude-code".into(),
        };
        assert_eq!(ext.actor(), "mcp:claude-code");
    }

    #[test]
    fn cancel_flag() {
        let ctx = ToolCtx::new(
            Source::External { client: "t".into() },
            Arc::new(PathPolicy::default()),
            0,
        );
        assert!(ctx.check_cancelled().is_ok());
        ctx.cancel.store(true, Ordering::Relaxed);
        assert_eq!(ctx.check_cancelled(), Err(ToolError::Cancelled));
    }

    #[cfg(windows)]
    #[test]
    fn root_checks_last_one_context() {
        use crate::policy::{Access, Root};
        let dir = std::env::temp_dir().join(format!(
            "core-agents-rootchecks-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let dir = std::fs::canonicalize(&dir).unwrap();
        let dir = PathBuf::from(dir.to_string_lossy().trim_start_matches(r"\\?\"));
        let policy = PathPolicy::for_tests(vec![Root {
            path: dir.clone(),
            access: Access::ReadWrite,
        }])
        .unwrap();
        let ctx = ToolCtx::new(Source::External { client: "t".into() }, Arc::new(policy), 0);
        assert!(ctx.root_checks.is_empty());
        ctx.check_read(&dir.join("a.txt")).unwrap();
        assert!(ctx.root_checks.is_empty(), "reads do not check the root");
        ctx.check_write(&dir.join("a.txt")).unwrap();
        ctx.check_write(&dir.join("b.txt")).unwrap();
        assert_eq!(ctx.root_checks.len(), 1);
        assert!(ctx.root_checks.contains(&dir));
        // Clones share the cache; a fresh context for an execution does not.
        assert_eq!(ctx.clone().root_checks.len(), 1);
        let fresh = ctx.with_fresh_checks();
        assert!(fresh.root_checks.is_empty());
        assert!(Arc::ptr_eq(&fresh.cancel, &ctx.cancel));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
