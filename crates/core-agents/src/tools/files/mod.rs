// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! File and folder tools.
//!
//! Read tools ([`read`]) answer at once. Change tools ([`plan`], [`sort`])
//! only build a plan: they look at the file system but never change it
//! (ADR-003). The plan's steps are run, and undone, by the step handlers in
//! [`steps`], which check every path with the policy again, because the
//! policy (or the disk) may have changed since planning.
//!
//! Rules every tool follows:
//!
//! - every path goes through `ctx.check_read` or `ctx.check_write`;
//! - entries the policy refuses (secrets, links) are skipped and counted,
//!   never shown;
//! - OneDrive files may be listed, moved and renamed, but their content is
//!   never read unless it is on this PC (`content_is_local`), so nothing is
//!   ever downloaded; an item under a registered OneDrive folder
//!   ([`onedrive`]) never moves out of it;
//! - a folder may be moved or renamed as a whole with git internals,
//!   `.env*` files and links inside it, never with another always-denied
//!   location inside (`.ssh`, `AppData`, browser profiles, `*.kdbx`...);
//!   only the names inside are listed, nothing is read;
//! - nothing is overwritten: destinations get a free name at planning time
//!   and a move refuses at run time if the destination exists;
//! - moves stay on one drive: a move between drives would be a copy and a
//!   delete, which agents never do.

mod onedrive;
mod os;
pub mod plan;
pub mod read;
pub mod sort;
pub mod steps;

#[cfg(all(test, windows))]
mod tests;

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use serde::de::DeserializeOwned;

use crate::error::ToolError;
use crate::policy::{Attributes, System};
use crate::registry::{RegistryError, ToolRegistry};
use crate::tool::{Tier, ToolCtx, ToolSpec};

/// Where the tools read attributes (online-only, cloud) from; tests use
/// fake values, since cloud placeholders cannot be made in a test.
pub(crate) type Attrs = Arc<dyn Attributes + Send + Sync>;

/// The most steps one plan may have.
pub const MAX_STEPS: usize = 5000;

/// The most entries a walk visits before it stops (and says so).
const MAX_WALK_ENTRIES: u64 = 200_000;

/// Registers every file tool and step handler.
pub fn register(registry: &mut ToolRegistry) -> Result<(), RegistryError> {
    register_with(registry, Arc::new(System), Arc::new(onedrive::Registry))
}

/// What the move checks look at besides the policy: file attributes
/// (cloud placeholders) and the registered OneDrive folders.
#[derive(Clone)]
pub(crate) struct Env {
    pub(crate) attrs: Attrs,
    pub(crate) onedrive: onedrive::OneDrive,
}

pub(crate) fn register_with(
    registry: &mut ToolRegistry,
    attrs: Attrs,
    onedrive: onedrive::OneDrive,
) -> Result<(), RegistryError> {
    let env = Env {
        attrs: attrs.clone(),
        onedrive,
    };
    for tool in read::tools(&attrs) {
        registry.register_tool(tool)?;
    }
    for tool in plan::tools(&env) {
        registry.register_tool(tool)?;
    }
    registry.register_tool(Arc::new(sort::SortTool::new(env.clone())))?;
    for handler in steps::handlers(&env) {
        registry.register_step(handler)?;
    }
    Ok(())
}

/// A tool spec for this module.
fn spec(
    name: &str,
    title: &str,
    description: &str,
    tier: Tier,
    schema: serde_json::Value,
) -> ToolSpec {
    ToolSpec {
        name: name.to_string(),
        title: title.to_string(),
        description: description.to_string(),
        input_schema: schema,
        tier,
        needs_admin: false,
        network: false,
    }
}

/// Parses tool arguments, with serde's message as the reason.
fn parse<T: DeserializeOwned>(args: serde_json::Value) -> Result<T, ToolError> {
    serde_json::from_value(args).map_err(|err| ToolError::InvalidArgs(err.to_string()))
}

/// Metadata of a path without following links; `None` if it is missing.
fn meta(path: &Path) -> Result<Option<std::fs::Metadata>, ToolError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(ToolError::io(path, &err)),
    }
}

fn modified_ms(meta: &std::fs::Metadata) -> Option<i64> {
    let since = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    i64::try_from(since.as_millis()).ok()
}

/// The last component of a path, for messages.
fn name_of(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| path.display().to_string())
}

/// A lower-case key for comparing paths the way Windows does.
fn key(path: &Path) -> String {
    path.to_string_lossy().replace('/', "\\").to_lowercase()
}

fn same_path(a: &Path, b: &Path) -> bool {
    key(a) == key(b)
}

/// Whether `path` is `dir` or below it.
fn is_within(path: &Path, dir: &Path) -> bool {
    core_cleaner::paths::is_within(path, dir)
}

/// The drive of a path in lower case (`c:`).
fn drive_of(path: &Path) -> Option<String> {
    match path.components().next() {
        Some(Component::Prefix(prefix)) => {
            Some(prefix.as_os_str().to_string_lossy().to_lowercase())
        }
        _ => None,
    }
}

/// Whether the content of `path` is online only (OneDrive), from
/// attributes only. Unknown counts as online only (never read it).
fn online_only(attrs: &Attrs, path: &Path) -> bool {
    !matches!(attrs.info(path), Ok(Some(info)) if info.content_is_local())
}

/// `n thing` / `n things`.
fn count(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

/// `name (n).ext`, the way Windows names copies.
fn numbered(path: &Path, n: u32) -> PathBuf {
    let name = name_of(path);
    let (stem, ext) = match name.rfind('.') {
        Some(dot) if dot > 0 => (&name[..dot], &name[dot..]),
        _ => (name.as_str(), ""),
    };
    path.with_file_name(format!("{stem} ({n}){ext}"))
}

/// A destination that is free now and not claimed by an earlier step of
/// the same plan: `path`, else `name (2).ext`, `name (3).ext`...
fn free_name(path: &Path, claimed: &HashSet<String>) -> Result<PathBuf, ToolError> {
    let taken = |candidate: &Path| -> Result<bool, ToolError> {
        Ok(claimed.contains(&key(candidate)) || meta(candidate)?.is_some())
    };
    if !taken(path)? {
        return Ok(path.to_path_buf());
    }
    for n in 2..10_000 {
        let candidate = numbered(path, n);
        if !taken(&candidate)? {
            return Ok(candidate);
        }
    }
    Err(ToolError::Failed(format!(
        "There is no free name for {} in its folder.",
        name_of(path)
    )))
}

/// One entry found by [`walk`].
struct WalkEntry {
    /// The path, as the policy returned it.
    path: PathBuf,
    is_dir: bool,
    size: u64,
    modified_ms: Option<i64>,
}

/// What a walk skipped or stopped at.
#[derive(Debug, Default, Clone, Copy)]
struct WalkCounts {
    /// Entries the policy refused (secrets, links); their subtrees are not
    /// entered.
    denied: u64,
    /// Folders that could not be listed.
    unreadable: u64,
    /// Entries visited.
    visited: u64,
    /// Stopped at [`MAX_WALK_ENTRIES`].
    truncated: bool,
    /// Folders not entered because of the depth limit.
    depth_limited: bool,
}

/// Walks `start` (a folder already checked by the policy) depth-first.
/// Every entry is checked with `ctx.check_read`; refused entries are
/// counted and skipped. Folders for which `skip_dir` is true are reported
/// but not entered. `visit` returns false to stop. `max_depth` 1 lists only
/// the folder's own entries.
fn walk(
    ctx: &ToolCtx,
    start: &Path,
    max_depth: usize,
    skip_dir: &dyn Fn(&Path) -> bool,
    visit: &mut dyn FnMut(&WalkEntry) -> Result<bool, ToolError>,
) -> Result<WalkCounts, ToolError> {
    let mut counts = WalkCounts::default();
    let mut stack = vec![(start.to_path_buf(), 1usize)];
    while let Some((dir, depth)) = stack.pop() {
        ctx.check_cancelled()?;
        let Ok(read) = std::fs::read_dir(&dir) else {
            counts.unreadable += 1;
            continue;
        };
        let mut children = Vec::new();
        for item in read {
            let Ok(item) = item else {
                counts.unreadable += 1;
                continue;
            };
            counts.visited += 1;
            if counts.visited > MAX_WALK_ENTRIES {
                counts.truncated = true;
                return Ok(counts);
            }
            if counts.visited % 256 == 0 {
                ctx.check_cancelled()?;
            }
            let Ok(path) = ctx.check_read(&item.path()) else {
                counts.denied += 1;
                continue;
            };
            // From the directory listing: no file is opened.
            let Ok(meta) = item.metadata() else {
                counts.unreadable += 1;
                continue;
            };
            let entry = WalkEntry {
                is_dir: meta.is_dir(),
                size: if meta.is_dir() { 0 } else { meta.len() },
                modified_ms: modified_ms(&meta),
                path,
            };
            if !visit(&entry)? {
                return Ok(counts);
            }
            if entry.is_dir && !skip_dir(&entry.path) {
                if depth < max_depth {
                    children.push((entry.path, depth + 1));
                } else {
                    counts.depth_limited = true;
                }
            }
        }
        // Visit in name order (the stack pops the last pushed first).
        children.sort_by_key(|(path, _)| std::cmp::Reverse(key(path)));
        stack.extend(children);
    }
    Ok(counts)
}
