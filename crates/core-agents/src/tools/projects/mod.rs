// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Project tools (task T1.6): find projects under a root, read their git
//! state and manifests, look up newer dependency versions, and run their
//! own checks.
//!
//! | Tool | Tier | Arguments |
//! |---|---|---|
//! | `projects_find` | Read | `folder`, `maxDepth` |
//! | `projects_git_status` | Read | `path` |
//! | `projects_summary` | Read | `path` |
//! | `projects_outdated` | Read, network | `path` |
//! | `projects_run_check` | Command | `path`, `check`, `tool`, `timeoutMinutes` |
//!
//! Every path argument goes through [`ToolCtx::check_read`] (and again in
//! the step handler). Files are read only when their content is on this PC
//! ([`content_is_local`](crate::policy::content_is_local)) and up to a size
//! cap. Programs (git, npm, cargo) start through a [`CommandRunner`]: hidden
//! window, no shell, no input, a timeout and capped output. git runs only
//! the read-only queries of [`git::GitQuery`]. `projects_run_check` only
//! plans; the command runs once the user allows the exact command line,
//! through the `projects.run_check` step handler.

// The system tools' strict argument parser, compiled here a second time so
// this task stays inside its own files; moving it to `tools/args.rs` would
// share one copy (left to the tech lead, it touches `tools/system`).
#[allow(dead_code, clippy::duplicate_mod)]
#[path = "../system/args.rs"]
mod args;
mod find;
mod git;
mod manifest;
mod outdated;
mod run_check;
pub mod runner;
mod summary;

#[cfg(test)]
mod testutil;

use std::path::PathBuf;
use std::sync::Arc;

use crate::error::ToolError;
use crate::registry::{RegistryError, ToolRegistry};
use crate::tool::{Tier, ToolCtx, ToolOutcome, ToolResult, ToolSpec};

pub use find::FindProjects;
pub use git::GitStatus;
pub use outdated::{CRATES_INDEX, Outdated};
pub use run_check::{RunCheck, RunCheckHandler, STEP_KIND};
pub use runner::{CommandOutput, CommandRunner, CommandSpec, LiveRunner};
pub use summary::Summary;

/// The most bytes of JSON one tool call returns (ADR-015).
pub const MAX_OUTPUT: usize = 16 * 1024;
/// Bytes of JSON a list may use, leaving room for the rest under
/// [`MAX_OUTPUT`].
const LIST_BUDGET: usize = 12 * 1024;
/// Longest path argument accepted.
const MAX_PATH_ARG: usize = 4096;

/// Registers the five project tools and the `projects.run_check` step
/// handler, using the real programs and crates.io.
pub fn register(registry: &mut ToolRegistry) -> Result<(), RegistryError> {
    register_with(registry, Arc::new(LiveRunner), CRATES_INDEX)
}

/// Registers the project tools with `runner` starting programs and
/// `crates_index` as the crates.io sparse index URL (a local server in
/// tests).
pub fn register_with(
    registry: &mut ToolRegistry,
    runner: Arc<dyn CommandRunner>,
    crates_index: &str,
) -> Result<(), RegistryError> {
    registry.register_tool(Arc::new(FindProjects::new()))?;
    registry.register_tool(Arc::new(GitStatus::new(runner.clone())))?;
    registry.register_tool(Arc::new(Summary::new()))?;
    registry.register_tool(Arc::new(Outdated::new(runner.clone(), crates_index)))?;
    registry.register_tool(Arc::new(RunCheck::new()))?;
    registry.register_step(Arc::new(RunCheckHandler::new(runner)))?;
    Ok(())
}

/// A tool spec without admin rights.
fn spec(
    name: &str,
    title: &str,
    description: &str,
    schema: serde_json::Value,
    tier: Tier,
    network: bool,
) -> ToolSpec {
    ToolSpec {
        name: name.to_owned(),
        title: title.to_owned(),
        description: description.to_owned(),
        input_schema: schema,
        tier,
        needs_admin: false,
        network,
    }
}

/// The spec of a Read tool.
fn read_spec(
    name: &str,
    title: &str,
    description: &str,
    schema: serde_json::Value,
    network: bool,
) -> ToolSpec {
    spec(name, title, description, schema, Tier::Read, network)
}

/// The schema of a tool that takes one `path`.
fn path_schema(description: &str) -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "path": {
                "type": "string",
                "minLength": 1,
                "maxLength": MAX_PATH_ARG,
                "description": description
            }
        },
        "required": ["path"],
        "additionalProperties": false
    })
}

/// The `name` argument as a folder agents may read: checked by the policy
/// and existing. Returns the normalised path to use.
fn checked_dir_arg(ctx: &ToolCtx, args: &args::Args, name: &str) -> Result<PathBuf, ToolError> {
    let raw = args
        .text(name, MAX_PATH_ARG)?
        .ok_or_else(|| ToolError::InvalidArgs(format!("\"{name}\" is required.")))?;
    let path = ctx.check_read(std::path::Path::new(&raw))?;
    match std::fs::metadata(&path) {
        Ok(meta) if meta.is_dir() => Ok(path),
        Ok(_) => Err(ToolError::InvalidArgs(format!(
            "\"{name}\" must be a folder, but {} is a file.",
            path.display()
        ))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(ToolError::NotFound(
            format!("The folder {}", path.display()),
        )),
        Err(error) => Err(ToolError::io(&path, &error)),
    }
}

/// The `path` argument as a folder agents may read.
fn checked_dir(ctx: &ToolCtx, args: &args::Args) -> Result<PathBuf, ToolError> {
    checked_dir_arg(ctx, args, "path")
}

/// A Read tool's answer.
fn done(summary: String, data: impl serde::Serialize) -> Result<ToolOutcome, ToolError> {
    let data = serde_json::to_value(data)
        .map_err(|error| ToolError::Failed(format!("Could not encode the result: {error}")))?;
    Ok(ToolOutcome::Done(ToolResult { summary, data }))
}

/// `text` cut to at most `max` characters, with `...` when cut.
fn cut(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let kept: String = text.chars().take(max.saturating_sub(3)).collect();
    format!("{}...", kept.trim_end())
}

/// The first items, at most `limit` and at most `budget` bytes of JSON.
fn take_within<T: serde::Serialize>(
    items: impl IntoIterator<Item = T>,
    limit: usize,
    budget: usize,
) -> Vec<T> {
    let mut used = 0;
    let mut kept = Vec::new();
    for item in items.into_iter().take(limit) {
        let size = serde_json::to_vec(&item).map_or(budget, |json| json.len()) + 1;
        if used + size > budget {
            break;
        }
        used += size;
        kept.push(item);
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::testutil::FakeRunner;
    use super::*;
    use crate::tool::Risk;

    #[test]
    fn registers_five_tools_and_the_step_handler() {
        let mut registry = ToolRegistry::new();
        register_with(
            &mut registry,
            Arc::new(FakeRunner::ok("")),
            "http://127.0.0.1:1",
        )
        .unwrap();
        let specs = registry.specs();
        let names: Vec<&str> = specs.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "projects_find",
                "projects_git_status",
                "projects_outdated",
                "projects_run_check",
                "projects_summary",
            ]
        );
        for spec in &specs {
            assert!(!spec.needs_admin, "{}", spec.name);
            assert_eq!(spec.input_schema["additionalProperties"], false);
            let (tier, network) = match spec.name.as_str() {
                "projects_outdated" => (Tier::Read, true),
                "projects_run_check" => (Tier::Command, false),
                _ => (Tier::Read, false),
            };
            assert_eq!((spec.tier, spec.network), (tier, network), "{}", spec.name);
        }
        assert_eq!(
            registry.find("projects_run_check").unwrap().spec().risk(),
            Risk::High
        );
        assert!(registry.step_handler(STEP_KIND).is_some());
    }

    #[test]
    fn cut_and_budget() {
        assert_eq!(cut("abcdefghij", 6), "abc...");
        let items: Vec<String> = (0..100).map(|i| format!("{i:08}")).collect();
        assert_eq!(take_within(items.clone(), 3, 1000).len(), 3);
        assert_eq!(take_within(items, 100, 33).len(), 3);
    }
}
