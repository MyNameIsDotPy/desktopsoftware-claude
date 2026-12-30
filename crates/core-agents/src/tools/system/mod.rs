// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Read-only tools over the app's own system features (task T1.7).
//!
//! | Tool | Arguments | Reuses |
//! |---|---|---|
//! | `system_overview` | none | `sysinfo`, `core-system` os, `core-metrics` disks, WMI GPUs |
//! | `system_startup_list` | `limit` | `core-system` [`StartupManager`](core_system::StartupManager) |
//! | `system_services_list` | `filter`, `limit` | `core-process` services |
//! | `system_processes_list` | `sortBy`, `limit` | `core-process` processes |
//! | `system_cleaner_scan` | `categories` | `core-cleaner` [`plan`](core_cleaner::plan) |
//! | `system_debloat_state` | `category`, `limit`, `includeDescriptions` | `core-debloat` catalog, in effect, installed apps |
//! | `system_disk_health` | none | `core-metrics` disks and SMART |
//!
//! Every tool here is [`Tier::Read`](crate::Tier::Read), needs no
//! administrator rights and no network, and never changes the system: it
//! only calls the listing and planning functions the app's pages call,
//! never `execute`, `apply`, `set_*` or `control`. The Windows calls sit
//! behind [`SystemSource`] so argument parsing, limits, sorting and
//! summaries are tested with a fake; [`LiveSource`] is the real one.
//!
//! Results are bounded: lists have a default and a maximum length, long
//! texts are cut, and every answer stays under [`MAX_OUTPUT`] (16 KB, ADR-015).
//!
//! The Change-tier tools over the same features (startup, services,
//! cleaner, debloat, power plans, restore points; task T4.5) are in
//! [`change`] and registered separately with [`register_changes`], since
//! they need the app's data folder ([`SystemChangeEnv`]).

use super::args;
pub mod change;
mod cleaner;
mod debloat;
mod disk_health;
mod format;
mod overview;
mod processes;
mod services;
pub mod source;
mod startup;

#[cfg(test)]
mod fake;

use std::sync::Arc;

use crate::registry::{RegistryError, ToolRegistry};
use crate::tool::{Tier, ToolSpec};

pub use change::{
    LiveActions, SystemActions, SystemChangeEnv, register_changes, register_changes_with,
};
pub use cleaner::CleanerScan;
pub use debloat::DebloatState;
pub use disk_health::DiskHealthTool;
pub use format::MAX_OUTPUT;
pub use overview::Overview;
pub use processes::ProcessesList;
pub use services::ServicesList;
pub use source::{LiveSource, OverviewData, ProcessSampler, SystemSource};
pub use startup::StartupList;

/// Registers the seven read-only system tools, reading the real system.
pub fn register(registry: &mut ToolRegistry) -> Result<(), RegistryError> {
    register_with(registry, Arc::new(LiveSource))
}

/// Registers the seven read-only system tools over `source` (a fake in
/// tests).
pub fn register_with(
    registry: &mut ToolRegistry,
    source: Arc<dyn SystemSource>,
) -> Result<(), RegistryError> {
    registry.register_tool(Arc::new(Overview::new(source.clone())))?;
    registry.register_tool(Arc::new(StartupList::new(source.clone())))?;
    registry.register_tool(Arc::new(ServicesList::new(source.clone())))?;
    registry.register_tool(Arc::new(ProcessesList::new(source.clone())))?;
    registry.register_tool(Arc::new(CleanerScan::new(source.clone())))?;
    registry.register_tool(Arc::new(DebloatState::new(source.clone())))?;
    registry.register_tool(Arc::new(DiskHealthTool::new(source)))?;
    Ok(())
}

/// The spec of a read-only system tool: Read tier, no admin, no network.
fn read_spec(name: &str, title: &str, description: &str, schema: serde_json::Value) -> ToolSpec {
    ToolSpec {
        name: name.to_owned(),
        title: title.to_owned(),
        description: description.to_owned(),
        input_schema: schema,
        tier: Tier::Read,
        needs_admin: false,
        network: false,
    }
}

/// The schema of a tool that takes no arguments.
fn no_args_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {},
        "additionalProperties": false
    })
}

/// A Read tool's answer from a summary and serialisable data.
fn done(
    summary: String,
    data: impl serde::Serialize,
) -> Result<crate::tool::ToolOutcome, crate::error::ToolError> {
    let data = serde_json::to_value(data).map_err(|error| {
        crate::error::ToolError::Failed(format!("Could not encode the result: {error}"))
    })?;
    Ok(crate::tool::ToolOutcome::Done(crate::tool::ToolResult {
        summary,
        data,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool::Risk;

    #[test]
    fn registers_seven_read_tools() {
        let mut registry = ToolRegistry::new();
        register_with(&mut registry, Arc::new(fake::Fake::default())).unwrap();
        let specs = registry.specs();
        let names: Vec<&str> = specs.iter().map(|spec| spec.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "system_cleaner_scan",
                "system_debloat_state",
                "system_disk_health",
                "system_overview",
                "system_processes_list",
                "system_services_list",
                "system_startup_list",
            ]
        );
        for spec in &specs {
            assert_eq!(spec.tier, Tier::Read, "{}", spec.name);
            assert!(!spec.needs_admin, "{}", spec.name);
            assert!(!spec.network, "{}", spec.name);
            assert_eq!(spec.risk(), Risk::Low);
            assert_eq!(spec.input_schema["type"], "object", "{}", spec.name);
            assert_eq!(
                spec.input_schema["additionalProperties"], false,
                "{}",
                spec.name
            );
            assert!(!spec.description.is_empty());
        }
        // Registering twice is refused, not silently doubled.
        assert!(register_with(&mut registry, Arc::new(fake::Fake::default())).is_err());
    }

    #[test]
    fn every_tool_answers_through_the_registry() {
        let mut registry = ToolRegistry::new();
        register_with(&mut registry, Arc::new(fake::Fake::default())).unwrap();
        let ctx = fake::ctx();
        for spec in registry.specs() {
            let outcome = registry
                .call(&spec.name, &ctx, serde_json::Value::Null)
                .unwrap_or_else(|error| panic!("{}: {error}", spec.name));
            let crate::tool::ToolOutcome::Done(result) = outcome else {
                panic!("{} returned a plan", spec.name);
            };
            assert!(!result.summary.is_empty());
            assert!(!result.summary.contains('\n'), "{}", spec.name);
            assert!(result.data.is_object(), "{}", spec.name);
            assert!(result.data.to_string().len() < MAX_OUTPUT, "{}", spec.name);
            // An unknown argument is refused with a readable sentence.
            let error = registry
                .call(&spec.name, &ctx, serde_json::json!({ "bogus": 1 }))
                .unwrap_err();
            assert!(error.to_string().contains("\"bogus\""), "{error}");
        }
    }
}
