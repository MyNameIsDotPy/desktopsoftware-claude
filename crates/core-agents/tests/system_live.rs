// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Live tests of the read-only system tools against this PC.
//!
//! They only read (no state is changed) and check the shape of each answer,
//! never specific hardware. When the environment can't give the data (a
//! locked-down machine, no WMI), a test returns early instead of failing.
#![cfg(windows)]

use std::sync::Arc;

use core_agents::tools::system::MAX_OUTPUT;
use core_agents::{PathPolicy, Source, ToolCtx, ToolOutcome, ToolRegistry, ToolResult};
use serde_json::{Value, json};

fn registry() -> ToolRegistry {
    let mut registry = ToolRegistry::new();
    core_agents::tools::system::register(&mut registry).unwrap();
    registry
}

fn ctx() -> ToolCtx {
    ToolCtx::new(
        Source::External {
            client: "system-live-test".into(),
        },
        Arc::new(PathPolicy::default()),
        0,
    )
}

/// The tool's answer, or `None` when this PC can't give the data.
fn call(name: &str, args: Value) -> Option<ToolResult> {
    match registry().call(name, &ctx(), args.clone()) {
        Ok(ToolOutcome::Done(result)) => {
            assert!(!result.summary.is_empty(), "{name}: empty summary");
            assert!(!result.summary.contains('\n'), "{name}: multi-line summary");
            assert!(result.data.is_object(), "{name}: data is not an object");
            // ADR-015: the Ollama loop takes at most 16 KB per tool call.
            let size = result.data.to_string().len() + result.summary.len();
            assert!(size < MAX_OUTPUT, "{name} {args}: {size} bytes");
            // Shown with `--nocapture`, to read the summaries by eye.
            eprintln!("{name} ({size} bytes): {}", result.summary);
            Some(result)
        }
        Ok(ToolOutcome::Plan(_)) => panic!("{name} is read-only but planned"),
        Err(error) => {
            eprintln!("{name} unavailable here: {error}");
            None
        }
    }
}

#[test]
fn overview_describes_this_pc() {
    let Some(result) = call("system_overview", json!({})) else {
        return;
    };
    let data = &result.data;
    assert!(data["cpu"]["threads"].as_u64().unwrap() >= 1);
    let usage = data["cpu"]["usagePercent"].as_f64().unwrap();
    assert!((0.0..=100.0).contains(&usage));
    assert!(data["memory"]["totalBytes"].as_u64().unwrap() > 0);
    assert!(
        data["memory"]["usedBytes"].as_u64().unwrap()
            <= data["memory"]["totalBytes"].as_u64().unwrap()
    );
    // Either a list of GPUs or a reason, never both missing.
    assert!(data["gpus"].is_array() || data["gpusUnavailable"].is_string());
    for disk in data["disks"].as_array().unwrap() {
        assert!(disk["freeBytes"].as_u64().unwrap() <= disk["totalBytes"].as_u64().unwrap());
    }
    if let Some(build) = data["os"]["build"].as_u64() {
        assert!(build >= 10_000, "build {build}");
    }
}

#[test]
fn startup_entries_have_ids_and_locations() {
    let Some(result) = call("system_startup_list", Value::Null) else {
        return;
    };
    let entries = result.data["entries"].as_array().unwrap();
    assert!(result.data["total"].as_u64().unwrap() as usize >= entries.len());
    for entry in entries {
        assert!(!entry["id"].as_str().unwrap().is_empty());
        assert!(entry["location"].is_string());
        assert!(entry["enabled"].is_boolean());
        assert!(entry["needsAdminToChange"].is_boolean());
    }
}

#[test]
fn services_are_listed_filtered_and_limited() {
    let Some(result) = call("system_services_list", json!({ "limit": 5 })) else {
        return;
    };
    let services = result.data["services"].as_array().unwrap();
    assert!(services.len() <= 5);
    if result.data["total"].as_u64().unwrap() == 0 {
        return;
    }
    for service in services {
        assert!(!service["name"].as_str().unwrap().is_empty());
        assert!(service["state"].is_string());
        assert!(service["startType"].is_string());
    }
    // Every Windows PC has the Windows Event Log service.
    let Some(filtered) = call("system_services_list", json!({ "filter": "eventlog" })) else {
        return;
    };
    for service in filtered.data["services"].as_array().unwrap() {
        let text = format!("{} {}", service["name"], service["displayName"]).to_lowercase();
        assert!(text.contains("eventlog"), "{text}");
    }
}

#[test]
fn processes_have_cpu_and_memory() {
    let Some(result) = call(
        "system_processes_list",
        json!({ "sortBy": "memory", "limit": 10 }),
    ) else {
        return;
    };
    let processes = result.data["processes"].as_array().unwrap();
    assert!(processes.len() <= 10);
    let mut last = u64::MAX;
    for process in processes {
        let cpu = process["cpuPercent"].as_f64().unwrap();
        assert!((0.0..=100.0).contains(&cpu));
        let memory = process["memoryBytes"].as_u64().unwrap();
        assert!(memory <= last, "not sorted by memory");
        last = memory;
        assert!(process.get("exe").is_none());
    }
}

#[test]
fn cleaner_scan_is_a_dry_run() {
    // Two quick categories: a full scan walks every cache folder on the PC.
    let Some(result) = call(
        "system_cleaner_scan",
        json!({ "categories": ["user-temp", "thumbnail-cache"] }),
    ) else {
        return;
    };
    let categories = result.data["categories"].as_array().unwrap();
    assert_eq!(categories.len(), 2);
    let mut sum = 0;
    for category in categories {
        sum += category["bytes"].as_u64().unwrap();
        assert!(category["files"].is_u64());
        assert!(category["needsAdmin"].is_boolean());
        assert!(category["runningApps"].is_array());
    }
    assert_eq!(result.data["totalBytes"].as_u64().unwrap(), sum);
}

/// The largest answers each tool can give still fit in 16 KB (`call`
/// asserts the size); the default calls are checked by the other tests.
#[test]
fn largest_answers_fit_in_16_kb() {
    call("system_startup_list", json!({ "limit": 200 }));
    call("system_services_list", json!({ "limit": 200 }));
    call("system_processes_list", json!({ "limit": 200 }));
    call(
        "system_cleaner_scan",
        json!({ "categories": ["user-temp"] }),
    );
    let Some(all) = call(
        "system_debloat_state",
        json!({ "limit": 200, "includeDescriptions": true }),
    ) else {
        return;
    };
    for category in all.data["categories"].as_array().unwrap() {
        call(
            "system_debloat_state",
            json!({ "category": category, "limit": 200, "includeDescriptions": true }),
        );
    }
}

#[test]
fn debloat_state_marks_tweaks_and_apps() {
    let Some(result) = call("system_debloat_state", json!({})) else {
        return;
    };
    let tweaks = result.data["tweaks"].as_array().unwrap();
    assert!(!tweaks.is_empty(), "the catalog is built in");
    for tweak in tweaks {
        assert_ne!(tweak["kind"], "appx");
        assert!(tweak["inEffect"].is_boolean(), "{tweak}");
    }
    let apps = &result.data["removableAppsInstalled"];
    // Null only when Get-AppxPackage could not run.
    assert!(apps.is_array() || apps.is_null());
    for app in apps.as_array().into_iter().flatten() {
        assert!(!app["id"].as_str().unwrap().is_empty());
    }
}

#[test]
fn disk_health_never_reports_fake_zeros() {
    let Some(result) = call("system_disk_health", json!({})) else {
        return;
    };
    for disk in result.data["disks"].as_array().unwrap() {
        let status = disk["health"]["status"].as_str().unwrap();
        assert!(["good", "warning", "critical", "unknown"].contains(&status));
        if status == "unknown" {
            assert!(!disk["health"]["reason"].as_str().unwrap().is_empty());
        }
        for (key, value) in disk["smart"].as_object().unwrap() {
            assert!(
                value.is_number()
                    || value.is_boolean()
                    || value
                        .as_str()
                        .is_some_and(|text| text.starts_with("Unavailable (")),
                "{key}: {value}"
            );
        }
    }
}
