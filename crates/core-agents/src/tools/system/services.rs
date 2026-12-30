// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! `system_services_list`: Windows services with state and start type.

use std::sync::Arc;

use core_process::services::{ServiceState, StartType};
use serde::Serialize;

use super::args::Args;
use super::format::{LIST_BUDGET, cut, plural, take_within};
use super::source::SystemSource;
use super::{done, read_spec};
use crate::error::ToolError;
use crate::tool::{Tool, ToolCtx, ToolOutcome, ToolSpec};

/// Services listed when `limit` is not given.
const DEFAULT_LIMIT: usize = 25;
/// Most services listed (fewer when they don't fit in 16 KB).
const MAX_LIMIT: usize = 200;
/// Longest filter accepted.
const MAX_FILTER: usize = 100;
/// Longest description kept.
const MAX_DESCRIPTION: usize = 120;

/// `system_services_list`.
pub struct ServicesList {
    spec: ToolSpec,
    source: Arc<dyn SystemSource>,
}

impl ServicesList {
    /// The tool over `source`.
    pub fn new(source: Arc<dyn SystemSource>) -> Self {
        Self {
            spec: read_spec(
                "system_services_list",
                "Windows services",
                "Windows services with their state (running, stopped...) and start type \
                 (automatic, manual, disabled...), sorted by display name. `filter` keeps the \
                 services whose name or display name contains it (any case). Long lists are \
                 cut to keep the answer under 16 KB (`truncated`); use `filter` to narrow.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "filter": {
                            "type": "string",
                            "minLength": 1,
                            "maxLength": MAX_FILTER,
                            "description": "Keep services whose name or display name contains this text (case-insensitive)."
                        },
                        "limit": {
                            "type": "integer",
                            "minimum": 1,
                            "maximum": MAX_LIMIT,
                            "default": DEFAULT_LIMIT,
                            "description": "Most services to return."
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
    services: Vec<Service>,
    /// Services on this PC.
    total: usize,
    /// Services matching the filter (all of them without one).
    matched: usize,
    truncated: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Service {
    name: String,
    display_name: String,
    description: String,
    state: ServiceState,
    start_type: StartType,
    pid: Option<u32>,
    can_stop: bool,
    /// Windows depends on it; the app refuses to change it.
    protected: bool,
}

impl Tool for ServicesList {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn call(&self, ctx: &ToolCtx, args: serde_json::Value) -> Result<ToolOutcome, ToolError> {
        let args = Args::parse(args, &["filter", "limit"])?;
        let filter = args.text("filter", MAX_FILTER)?;
        let limit = args.limit("limit", DEFAULT_LIMIT, MAX_LIMIT)?;
        ctx.check_cancelled()?;
        let all = self.source.services().map_err(|error| {
            ToolError::Failed(format!("Could not list the Windows services: {error}"))
        })?;
        let needle = filter.as_deref().map(str::to_lowercase);
        let mut matched: Vec<_> = all
            .iter()
            .filter(|service| {
                needle.as_deref().is_none_or(|needle| {
                    service.name.to_lowercase().contains(needle)
                        || service.display_name.to_lowercase().contains(needle)
                })
            })
            .collect();
        matched.sort_by_key(|service| (service.display_name.to_lowercase(), service.name.clone()));
        let running = matched
            .iter()
            .filter(|service| service.state == ServiceState::Running)
            .count();
        let services = take_within(
            matched.iter().map(|service| Service {
                // The name is what a later change tool takes; never cut it.
                name: service.name.clone(),
                display_name: cut(&service.display_name, 120),
                description: cut(&service.description, MAX_DESCRIPTION),
                state: service.state,
                start_type: service.start_type,
                pid: service.pid,
                can_stop: service.can_stop,
                protected: service.protected,
            }),
            limit,
            LIST_BUDGET,
        );
        let what = match &filter {
            Some(filter) => format!(
                "{} of {} match \"{}\"",
                plural(matched.len(), "service", "services"),
                all.len(),
                cut(filter, 40)
            ),
            None => plural(matched.len(), "service", "services"),
        };
        let mut summary = format!("{what}, {running} running");
        if services.len() < matched.len() {
            summary.push_str(&format!("; showing the first {}", services.len()));
        }
        summary.push('.');
        let data = Data {
            truncated: services.len() < matched.len(),
            total: all.len(),
            matched: matched.len(),
            services,
        };
        done(summary, data)
    }
}

#[cfg(test)]
mod tests {
    use super::super::fake::{self, Fake};
    use super::*;
    use serde_json::json;

    fn call(fake: Fake, args: serde_json::Value) -> Result<crate::ToolResult, ToolError> {
        match ServicesList::new(Arc::new(fake)).call(&fake::ctx(), args)? {
            ToolOutcome::Done(result) => Ok(result),
            ToolOutcome::Plan(_) => panic!("a read tool planned"),
        }
    }

    #[test]
    fn sorted_by_display_name_with_states() {
        let result = call(Fake::default(), json!({})).unwrap();
        assert_eq!(result.summary, "3 services, 2 running.");
        let services = result.data["services"].as_array().unwrap();
        let names: Vec<&str> = services
            .iter()
            .map(|s| s["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["Spooler", "XblGameSave", "XboxNetApiSvc"]);
        assert_eq!(services[0]["state"], "running");
        assert_eq!(services[0]["startType"], "manual");
        assert_eq!(services[0]["displayName"], "Print Spooler");
        assert_eq!(services[0]["canStop"], true);
    }

    #[test]
    fn filter_is_case_insensitive_on_both_names() {
        let result = call(Fake::default(), json!({ "filter": "XBOX" })).unwrap();
        assert_eq!(result.summary, "2 services of 3 match \"XBOX\", 1 running.");
        assert_eq!(result.data["matched"], 2);
        assert_eq!(result.data["total"], 3);
        let result = call(Fake::default(), json!({ "filter": "spool" })).unwrap();
        assert_eq!(result.data["services"][0]["name"], "Spooler");
        let result = call(Fake::default(), json!({ "filter": "nothing-like-it" })).unwrap();
        assert_eq!(result.data["services"].as_array().unwrap().len(), 0);
    }

    #[test]
    fn limit_cuts_the_list() {
        let result = call(Fake::default(), json!({ "limit": 1 })).unwrap();
        assert_eq!(result.data["services"].as_array().unwrap().len(), 1);
        assert_eq!(result.data["truncated"], true);
        assert_eq!(
            result.summary,
            "3 services, 2 running; showing the first 1."
        );
    }

    #[test]
    fn bad_arguments_are_refused() {
        for args in [
            json!({ "limit": 0 }),
            json!({ "limit": 201 }),
            json!({ "filter": "" }),
            json!({ "filter": 3 }),
            json!({ "filter": "x".repeat(101) }),
            json!({ "state": "running" }),
            json!("xbox"),
        ] {
            let error = call(Fake::default(), args.clone()).unwrap_err();
            assert!(
                matches!(error, ToolError::InvalidArgs(_)),
                "{args}: {error}"
            );
        }
    }

    #[test]
    fn failure_is_a_sentence() {
        let error = call(
            Fake {
                services: Err("Access is denied.".to_owned()),
                ..Fake::default()
            },
            json!({}),
        )
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "Could not list the Windows services: Access is denied."
        );
    }
}
