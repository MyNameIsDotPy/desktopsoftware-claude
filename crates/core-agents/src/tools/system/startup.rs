// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! `system_startup_list`: the programs that start with Windows.

use std::sync::Arc;

use core_model::StartupLocation;
use serde::Serialize;

use super::args::Args;
use super::format::{cut, plural};
use super::source::SystemSource;
use super::{done, no_args_schema, read_spec};
use crate::error::ToolError;
use crate::tool::{Tool, ToolCtx, ToolOutcome, ToolSpec};

/// Most entries listed.
const MAX_ENTRIES: usize = 200;
/// Longest command kept.
const MAX_COMMAND: usize = 500;

/// `system_startup_list`.
pub struct StartupList {
    spec: ToolSpec,
    source: Arc<dyn SystemSource>,
}

impl StartupList {
    /// The tool over `source`.
    pub fn new(source: Arc<dyn SystemSource>) -> Self {
        Self {
            spec: read_spec(
                "system_startup_list",
                "Startup programs",
                "The programs that start with Windows (the Run keys of the user and the machine, \
                 and the Startup folder): id, name, command, where it is registered, whether it \
                 is enabled, and whether changing it needs administrator rights.",
                no_args_schema(),
            ),
            source,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Data {
    entries: Vec<Entry>,
    total: usize,
    enabled: usize,
    truncated: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    id: String,
    name: String,
    command: String,
    location: StartupLocation,
    enabled: bool,
    /// Enabling or disabling it needs administrator rights.
    needs_admin_to_change: bool,
}

impl Tool for StartupList {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn call(&self, ctx: &ToolCtx, args: serde_json::Value) -> Result<ToolOutcome, ToolError> {
        Args::parse(args, &[])?;
        ctx.check_cancelled()?;
        let mut all = self.source.startup_entries().map_err(ToolError::Failed)?;
        all.sort_by_key(|entry| entry.name.to_lowercase());
        let enabled = all.iter().filter(|entry| entry.enabled).count();
        let admin = all.iter().filter(|entry| entry.requires_admin).count();
        let entries: Vec<Entry> = all
            .iter()
            .take(MAX_ENTRIES)
            .map(|entry| Entry {
                // Ids are what a later change tool takes; never cut them.
                id: entry.id.clone(),
                name: cut(&entry.name, 120),
                command: cut(&entry.command, MAX_COMMAND),
                location: entry.location,
                enabled: entry.enabled,
                needs_admin_to_change: entry.requires_admin,
            })
            .collect();
        let mut summary = format!(
            "{}, {enabled} enabled",
            plural(all.len(), "startup entry", "startup entries")
        );
        if admin > 0 {
            summary.push_str(&format!(
                "; {admin} need{} administrator rights to change",
                if admin == 1 { "s" } else { "" }
            ));
        }
        if all.len() > MAX_ENTRIES {
            summary.push_str(&format!("; showing the first {MAX_ENTRIES}"));
        }
        summary.push('.');
        let data = Data {
            truncated: all.len() > entries.len(),
            total: all.len(),
            enabled,
            entries,
        };
        done(summary, data)
    }
}

#[cfg(test)]
mod tests {
    use super::super::fake::{self, Fake};
    use super::*;
    use core_model::StartupEntry;

    fn call(fake: Fake) -> Result<crate::ToolResult, ToolError> {
        match StartupList::new(Arc::new(fake)).call(&fake::ctx(), serde_json::Value::Null)? {
            ToolOutcome::Done(result) => Ok(result),
            ToolOutcome::Plan(_) => panic!("a read tool planned"),
        }
    }

    #[test]
    fn lists_entries_sorted_with_admin_need() {
        let result = call(Fake::default()).unwrap();
        assert_eq!(
            result.summary,
            "2 startup entries, 1 enabled; 1 needs administrator rights to change."
        );
        let entries = result.data["entries"].as_array().unwrap();
        assert_eq!(entries[0]["id"], "hkcu-run:Chat");
        assert_eq!(entries[0]["location"], "currentUserRun");
        assert_eq!(entries[0]["needsAdminToChange"], false);
        assert_eq!(entries[1]["location"], "machineRun");
        assert_eq!(entries[1]["needsAdminToChange"], true);
        assert_eq!(entries[1]["enabled"], false);
        assert_eq!(result.data["truncated"], false);
    }

    #[test]
    fn long_lists_and_commands_are_cut() {
        let entries = (0..250)
            .map(|i| StartupEntry {
                id: format!("hkcu-run:{i:03}"),
                name: format!("{i:03}"),
                command: "x".repeat(5_000),
                location: StartupLocation::UserStartupFolder,
                enabled: true,
                requires_admin: false,
            })
            .collect();
        let result = call(Fake {
            startup: Ok(entries),
            ..Fake::default()
        })
        .unwrap();
        assert_eq!(
            result.data["entries"].as_array().unwrap().len(),
            MAX_ENTRIES
        );
        assert_eq!(result.data["total"], 250);
        assert_eq!(result.data["truncated"], true);
        assert!(result.data["entries"][0]["command"].as_str().unwrap().len() <= MAX_COMMAND);
        assert!(
            result.summary.ends_with("showing the first 200."),
            "{}",
            result.summary
        );
    }

    #[test]
    fn failure_is_a_sentence() {
        let error = call(Fake {
            startup: Err("Could not list the startup entries: registry error".to_owned()),
            ..Fake::default()
        })
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "Could not list the startup entries: registry error"
        );
    }
}
