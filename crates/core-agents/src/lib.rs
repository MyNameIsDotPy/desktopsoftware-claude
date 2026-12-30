// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! The agent automation engine, without Tauri.
//!
//! AI agents (Claude Code, OpenCode, the app's Ollama loop, or an external
//! MCP client) call the app's tools. Whatever the source, every call takes
//! the same path:
//!
//! **policy check -> plan -> approval -> execute -> journal (undo) -> audit**
//!
//! This crate holds the types that path is built from:
//!
//! - [`tool`]: [`Tool`], [`Tier`], [`Risk`], [`ToolSpec`], [`Source`],
//!   [`ToolCtx`], [`ToolOutcome`].
//! - [`plan`]: [`Step`], [`PlanDraft`], [`Plan`] (immutable, hashed,
//!   expires after 24 h).
//! - [`fingerprint`]: [`Fingerprint`] of what a plan touches, re-checked
//!   before each step runs.
//! - [`step`]: [`StepHandler`], implemented by each tool module for its own
//!   step kinds, and [`StepHandlers`].
//! - [`registry`]: [`ToolRegistry`], the list of tools and step handlers.
//! - [`policy`]: [`PathPolicy`], the allowed folders and the always-denied
//!   list every path argument is checked against.
//! - [`store`]: [`AgentStore`], the SQLite database of runs, tool calls,
//!   plans, the undo journal and saved tasks.
//! - [`error`]: [`ToolError`], the readable error every tool returns.
//! - [`elevated`]: the one-time elevated helper that runs a plan's
//!   administrator steps (ADR-007).
//! - [`ollama`]: the HTTP client for a local Ollama server (ADR-015).
//!
//! A `Read` tool answers at once. A `Change` or `Command` tool only *plans*:
//! it returns a [`PlanDraft`] and must not change the system while doing so.
//! The approved plan is run later, step by step, by the executor through the
//! [`StepHandler`] registered for each step's kind.
//!
//! Tool modules are independent: a new tool defines its own step kinds
//! (e.g. `"files.move"`) and typed parameters, and registers them; nothing
//! shared has to be edited. See `docs/agents/architecture.md`.

pub mod approval;
pub mod connect;
pub mod elevated;
pub mod engine;
pub mod error;
pub mod exec;
pub mod fingerprint;
pub mod ids;
pub mod journal;
pub mod mcp;
pub mod ollama;
pub mod plan;
pub mod policy;
pub mod registry;
pub mod runner;
pub mod step;
pub mod store;
pub mod tool;
pub mod tools;

pub use error::ToolError;
pub use fingerprint::Fingerprint;
pub use ids::{IdError, PlanId, RunId};
pub use plan::{PLAN_TTL_MS, Plan, PlanDraft, Step, Undoable};
pub use policy::{
    Access, DeniedList, FixedPolicy, PathPolicy, PolicyError, PolicySettings, PolicySource, Root,
    RootChecks, SkippedRoot, content_is_local,
};
pub use registry::{RegistryError, ToolRegistry};
pub use step::{CommandView, StepHandler, StepHandlers};
pub use store::{AgentStore, StoreError};
pub use tool::{Risk, RunnerKind, Source, Tier, Tool, ToolCtx, ToolOutcome, ToolResult, ToolSpec};
pub use tools::default_registry;
