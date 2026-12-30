// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! `system_disk_health`: the SMART summary of each volume, as the Disks
//! page shows it ([`core_metrics::providers::smart::enrich`]).
//!
//! A reading the drive did not give is never a zero: it is the text
//! [`NEEDS_ADMIN`] when administrator rights would give it, else
//! [`NOT_REPORTED`].

use std::sync::Arc;

use core_model::{DiskHealth, DiskInfo, DiskKind, DiskSmart};
use serde::Serialize;
use serde_json::{Map, Value};

use super::args::Args;
use super::format::{LIST_BUDGET, cut, plural, take_within};
use super::source::SystemSource;
use super::{done, no_args_schema, read_spec};
use crate::error::ToolError;
use crate::tool::{Tool, ToolCtx, ToolOutcome, ToolSpec};

/// Most volumes listed.
const MAX_DISKS: usize = 32;
/// A reading only administrator rights give.
pub const NEEDS_ADMIN: &str = "Unavailable (needs administrator)";
/// A reading this drive does not give.
pub const NOT_REPORTED: &str = "Unavailable (not reported by this drive)";

/// `system_disk_health`.
pub struct DiskHealthTool {
    spec: ToolSpec,
    source: Arc<dyn SystemSource>,
}

impl DiskHealthTool {
    /// The tool over `source`.
    pub fn new(source: Arc<dyn SystemSource>) -> Self {
        Self {
            spec: read_spec(
                "system_disk_health",
                "Disk health",
                "The health of each volume's drive from SMART: a verdict (good, warning, \
                 critical, unknown) and the readings (temperature, life left, wear, power-on \
                 hours, reallocated and pending sectors, errors, data read and written). A \
                 reading the drive did not give is the text \"Unavailable (needs administrator)\" \
                 or \"Unavailable (not reported by this drive)\", never a zero.",
                no_args_schema(),
            ),
            source,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Data {
    disks: Vec<Disk>,
    truncated: bool,
    /// Whether the app runs as administrator.
    elevated: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Disk {
    mount: String,
    name: String,
    kind: DiskKind,
    total_bytes: u64,
    free_bytes: u64,
    health: Health,
    /// Each reading: a number, true/false, or why it is unavailable.
    smart: Map<String, Value>,
    /// Where the readings came from ("NVMe health log", "ATA SMART"...).
    smart_source: Option<String>,
    /// Why some readings are missing, in the app's words.
    #[serde(skip_serializing_if = "Option::is_none")]
    smart_note: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Health {
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

fn mentions_admin(text: &str) -> bool {
    text.to_ascii_lowercase().contains("administrator")
}

/// The readings of one drive; missing ones explained.
fn readings(smart: &DiskSmart, missing: &'static str) -> Map<String, Value> {
    let number = |value: Option<u64>| value.map_or(Value::from(missing), Value::from);
    let mut map = Map::new();
    let mut put = |key: &str, value: Value| {
        map.insert(key.to_owned(), value);
    };
    put("temperatureC", number(smart.temperature_c.map(u64::from)));
    put("healthPercent", number(smart.health_percent.map(u64::from)));
    put("wearPercent", number(smart.wear_percent.map(u64::from)));
    put("powerOnHours", number(smart.power_on_hours.map(u64::from)));
    put("reallocatedSectors", number(smart.reallocated_sectors));
    put("pendingSectors", number(smart.pending_sectors));
    put("uncorrectableErrors", number(smart.uncorrectable_errors));
    put("readErrors", number(smart.read_errors));
    put("writeErrors", number(smart.write_errors));
    put("dataReadBytes", number(smart.data_read_bytes));
    put("dataWrittenBytes", number(smart.data_written_bytes));
    put(
        "predictFailure",
        smart
            .predict_failure
            .map_or(Value::from(missing), Value::from),
    );
    map
}

fn disk(info: &DiskInfo, elevated: bool) -> Disk {
    let (status, reason) = match &info.health {
        DiskHealth::Good => ("good", None),
        DiskHealth::Warning { reason } => ("warning", Some(reason)),
        DiskHealth::Critical { reason } => ("critical", Some(reason)),
        DiskHealth::Unknown { reason } => ("unknown", Some(reason)),
    };
    let admin_would_help = !elevated
        && (reason.is_some_and(|reason| mentions_admin(reason))
            || info
                .smart
                .unavailable_reason
                .as_deref()
                .is_some_and(mentions_admin));
    let missing = if admin_would_help {
        NEEDS_ADMIN
    } else {
        NOT_REPORTED
    };
    Disk {
        mount: cut(&info.mount, 120),
        name: cut(&info.name, 120),
        kind: info.kind,
        total_bytes: info.total_bytes,
        free_bytes: info.free_bytes,
        health: Health {
            status,
            reason: reason.map(|reason| cut(reason, 300)),
        },
        smart: readings(&info.smart, missing),
        smart_source: info.smart.source.as_deref().map(|source| cut(source, 60)),
        smart_note: info
            .smart
            .unavailable_reason
            .as_deref()
            .map(|note| cut(note, 300)),
    }
}

impl Tool for DiskHealthTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn call(&self, ctx: &ToolCtx, args: serde_json::Value) -> Result<ToolOutcome, ToolError> {
        Args::parse(args, &[])?;
        ctx.check_cancelled()?;
        let all = self.source.disks_with_health();
        ctx.check_cancelled()?;
        let elevated = self.source.is_elevated();
        let disks = take_within(
            all.iter().map(|info| disk(info, elevated)),
            MAX_DISKS,
            LIST_BUDGET,
        );
        let parts: Vec<String> = disks.iter().take(8).map(describe).collect();
        let summary = if disks.is_empty() {
            "No disks could be listed.".to_owned()
        } else {
            format!(
                "{}: {}.",
                plural(all.len(), "disk", "disks"),
                parts.join(", ")
            )
        };
        done(
            summary,
            Data {
                truncated: all.len() > disks.len(),
                disks,
                elevated,
            },
        )
    }
}

/// `C:\ good (97% life left)` / `D:\ unknown (needs administrator)`.
fn describe(disk: &Disk) -> String {
    let mount = disk.mount.trim_end_matches('\\');
    let detail = match (disk.health.status, disk.smart.get("healthPercent")) {
        (_, Some(Value::Number(percent))) => format!(" ({percent}% life left)"),
        ("unknown", Some(Value::String(text))) if text == NEEDS_ADMIN => {
            " (needs administrator)".to_owned()
        }
        _ => String::new(),
    };
    format!("{mount} {}{detail}", disk.health.status)
}

#[cfg(test)]
mod tests {
    use super::super::fake::{self, Fake};
    use super::*;

    fn call(fake: Fake) -> crate::ToolResult {
        match DiskHealthTool::new(Arc::new(fake))
            .call(&fake::ctx(), serde_json::json!({}))
            .unwrap()
        {
            ToolOutcome::Done(result) => result,
            ToolOutcome::Plan(_) => panic!("a read tool planned"),
        }
    }

    #[test]
    fn admin_gated_readings_say_so_never_zero() {
        let result = call(Fake::default());
        assert_eq!(result.summary, "1 disk: C: unknown (needs administrator).");
        let disk = &result.data["disks"][0];
        assert_eq!(disk["health"]["status"], "unknown");
        assert!(
            disk["health"]["reason"]
                .as_str()
                .unwrap()
                .contains("administrator")
        );
        for (key, value) in disk["smart"].as_object().unwrap() {
            assert_eq!(value, NEEDS_ADMIN, "{key}");
        }
        assert!(disk["smartSource"].is_null());
    }

    #[test]
    fn readings_that_exist_are_numbers() {
        let mut fake = Fake {
            elevated: true,
            ..Fake::default()
        };
        let info = &mut fake.disks[0];
        info.health = DiskHealth::Good;
        info.smart = DiskSmart {
            temperature_c: Some(41),
            health_percent: Some(97),
            wear_percent: Some(3),
            power_on_hours: Some(1200),
            reallocated_sectors: Some(0),
            predict_failure: Some(false),
            source: Some("NVMe health log".to_owned()),
            ..DiskSmart::default()
        };
        let result = call(fake);
        assert_eq!(result.summary, "1 disk: C: good (97% life left).");
        let disk = &result.data["disks"][0];
        assert_eq!(disk["health"]["status"], "good");
        assert!(disk["health"].get("reason").is_none());
        let smart = &disk["smart"];
        assert_eq!(smart["temperatureC"], 41);
        assert_eq!(smart["reallocatedSectors"], 0);
        assert_eq!(smart["predictFailure"], false);
        // Elevated: what is missing is not given by this drive.
        assert_eq!(smart["pendingSectors"], NOT_REPORTED);
        assert_eq!(disk["smartSource"], "NVMe health log");
        assert_eq!(result.data["elevated"], true);
    }

    #[test]
    fn a_hard_disk_without_life_percent_is_not_an_admin_matter() {
        let mut fake = Fake::default();
        let info = &mut fake.disks[0];
        info.kind = DiskKind::Hdd;
        info.health = DiskHealth::Warning {
            reason: "12 reallocated sectors".to_owned(),
        };
        info.smart = DiskSmart {
            reallocated_sectors: Some(12),
            unavailable_reason: Some("Hard disks don't report a remaining-life percentage".into()),
            ..DiskSmart::default()
        };
        let result = call(fake);
        let disk = &result.data["disks"][0];
        assert_eq!(disk["smart"]["healthPercent"], NOT_REPORTED);
        assert_eq!(disk["smart"]["reallocatedSectors"], 12);
        assert!(disk["smartNote"].as_str().unwrap().contains("Hard disks"));
        assert_eq!(result.summary, "1 disk: C: warning.");
    }

    #[test]
    fn bounded_and_empty() {
        let fake = Fake {
            disks: (0..40).map(|_| fake::disk(r"E:\", 1, 1)).collect(),
            ..Fake::default()
        };
        let result = call(fake);
        let listed = result.data["disks"].as_array().unwrap().len();
        assert!(listed > 0 && listed <= MAX_DISKS, "{listed}");
        assert_eq!(result.data["truncated"], true);
        assert!(result.data.to_string().len() < super::super::format::MAX_OUTPUT);
        let result = call(Fake {
            disks: Vec::new(),
            ..Fake::default()
        });
        assert_eq!(result.summary, "No disks could be listed.");
    }
}
