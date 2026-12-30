// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! `system_startup_list`: the programs that start with Windows.

use std::sync::Arc;

use core_model::StartupLocation;
use serde::Serialize;

use super::args::Args;
use super::format::{LIST_BUDGET, cut, plural, take_within};
use super::source::SystemSource;
use super::{done, read_spec};
use crate::error::ToolError;
use crate::tool::{Tool, ToolCtx, ToolOutcome, ToolSpec};

/// Entries listed when `limit` is not given.
const DEFAULT_LIMIT: usize = 50;
/// Most entries listed.
const MAX_LIMIT: usize = 200;
/// Longest command kept.
const MAX_COMMAND: usize = 300;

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
                 and the Startup folder), sorted by name: id, name, command, where it is \
                 registered, whether it is enabled, and whether changing it needs administrator \
                 rights. Long lists are cut to keep the answer under 16 KB (`truncated`).",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "limit": {
                            "type": "integer",
                            "minimum": 1,
                            "maximum": MAX_LIMIT,
                            "default": DEFAULT_LIMIT,
                            "description": "Most entries to return."
                        }
                    },
                    "additionalProperties": false
                }),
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
        let args = Args::parse(args, &["limit"])?;
        let limit = args.limit("limit", DEFAULT_LIMIT, MAX_LIMIT)?;
        ctx.check_cancelled()?;
        let mut all = self.source.startup_entries().map_err(ToolError::Failed)?;
        all.sort_by_key(|entry| entry.name.to_lowercase());
        let enabled = all.iter().filter(|entry| entry.enabled).count();
        let admin = all.iter().filter(|entry| entry.requires_admin).count();
        let entries = take_within(
            all.iter().map(|entry| Entry {
                // Ids are what a later change tool takes; never cut them.
                id: entry.id.clone(),
                name: cut(&entry.name, 120),
                command: cut(&entry.command, MAX_COMMAND),
                location: entry.location,
                enabled: entry.enabled,
                needs_admin_to_change: entry.requires_admin,
            }),
            limit,
            LIST_BUDGET,
        );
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
        if entries.len() < all.len() {
            summary.push_str(&format!("; showing the first {}", entries.len()));
        }
        summary.push('.');
        let data = Data {
            truncated: entries.len() < all.len(),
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
    use super::super::format::MAX_OUTPUT;
    use super::*;
    use core_model::StartupEntry;
    use serde_json::json;

    fn call(fake: Fake, args: serde_json::Value) -> Result<crate::ToolResult, ToolError> {
        match StartupList::new(Arc::new(fake)).call(&fake::ctx(), args)? {
            ToolOutcome::Done(result) => Ok(result),
            ToolOutcome::Plan(_) => panic!("a read tool planned"),
        }
    }

    fn many(command: &str) -> Fake {
        let entries = (0..250)
            .map(|i| StartupEntry {
                id: format!("hkcu-run:{i:03}"),
                name: format!("{i:03}"),
                command: command.to_owned(),
                location: StartupLocation::UserStartupFolder,
                enabled: true,
                requires_admin: false,
            })
            .collect();
        Fake {
            startup: Ok(entries),
            ..Fake::default()
        }
    }

    #[test]
    fn lists_entries_sorted_with_admin_need() {
        let result = call(Fake::default(), serde_json::Value::Null).unwrap();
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
    fn limit_cuts_the_list() {
        let result = call(many("x.exe"), json!({})).unwrap();
        assert_eq!(
            result.data["entries"].as_array().unwrap().len(),
            DEFAULT_LIMIT
        );
        assert_eq!(result.data["total"], 250);
        assert_eq!(result.data["truncated"], true);
        assert!(
            result.summary.ends_with("showing the first 50."),
            "{}",
            result.summary
        );
        let result = call(many("x.exe"), json!({ "limit": 3 })).unwrap();
        assert_eq!(result.data["entries"].as_array().unwrap().len(), 3);
        for bad in [json!({ "limit": 0 }), json!({ "limit": 201 })] {
            assert!(matches!(
                call(many("x.exe"), bad),
                Err(ToolError::InvalidArgs(_))
            ));
        }
    }

    #[test]
    fn long_commands_stay_under_16_kb() {
        let result = call(many(&"x".repeat(5_000)), json!({ "limit": MAX_LIMIT })).unwrap();
        let entries = result.data["entries"].as_array().unwrap();
        assert!(entries.len() < MAX_LIMIT);
        assert!(entries[0]["command"].as_str().unwrap().len() <= MAX_COMMAND);
        assert_eq!(result.data["truncated"], true);
        assert!(result.data.to_string().len() < MAX_OUTPUT);
    }

    #[test]
    fn failure_is_a_sentence() {
        let error = call(
            Fake {
                startup: Err("Could not list the startup entries: registry error".to_owned()),
                ..Fake::default()
            },
            json!({}),
        )
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "Could not list the startup entries: registry error"
        );
    }
}
