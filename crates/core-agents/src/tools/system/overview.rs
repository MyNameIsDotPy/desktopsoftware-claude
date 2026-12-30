// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! `system_overview`: OS, CPU, memory, GPUs and volumes.

use std::sync::Arc;

use core_model::{DiskInfo, DiskKind};
use serde::Serialize;

use super::args::Args;
use super::format::{bytes, cut, plural, round1};
use super::source::SystemSource;
use super::{done, no_args_schema, read_spec};
use crate::error::ToolError;
use crate::tool::{Tool, ToolCtx, ToolOutcome, ToolSpec};

/// Most GPUs listed.
const MAX_GPUS: usize = 8;
/// Most volumes listed.
const MAX_DISKS: usize = 32;
/// Longest name kept (CPU, GPU, OS, volume).
const MAX_NAME: usize = 120;

/// `system_overview`.
pub struct Overview {
    spec: ToolSpec,
    source: Arc<dyn SystemSource>,
}

impl Overview {
    /// The tool over `source`.
    pub fn new(source: Arc<dyn SystemSource>) -> Self {
        Self {
            spec: read_spec(
                "system_overview",
                "System overview",
                "The PC at a glance: Windows version and build, CPU name, cores and current use, \
                 GPU names, memory total and used, and each volume with its size and free space. \
                 Values Windows does not report are null, never zero.",
                no_args_schema(),
            ),
            source,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Data {
    os: Os,
    cpu: Cpu,
    memory: Memory,
    /// `None` when the GPUs could not be listed (see `gpus_unavailable`).
    gpus: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    gpus_unavailable: Option<String>,
    disks: Vec<Disk>,
    disks_truncated: bool,
    uptime_seconds: Option<u64>,
    /// Whether the app runs as administrator (some data needs it).
    elevated: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Os {
    name: Option<String>,
    version: Option<String>,
    build: Option<u32>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Cpu {
    name: Option<String>,
    cores: Option<usize>,
    threads: usize,
    usage_percent: f64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Memory {
    total_bytes: u64,
    used_bytes: u64,
    usage_percent: Option<f64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Disk {
    /// `C:` when the volume has a drive letter.
    letter: Option<String>,
    mount: String,
    name: String,
    kind: DiskKind,
    file_system: String,
    total_bytes: u64,
    free_bytes: u64,
    used_percent: Option<f64>,
}

/// `C:` out of `C:\`.
fn letter(mount: &str) -> Option<String> {
    let mut chars = mount.chars();
    let first = chars.next()?;
    (first.is_ascii_alphabetic() && chars.next() == Some(':'))
        .then(|| format!("{}:", first.to_ascii_uppercase()))
}

fn percent(part: u64, whole: u64) -> Option<f64> {
    (whole > 0).then(|| round1((part as f64 / whole as f64 * 100.0) as f32))
}

fn disk(info: &DiskInfo) -> Disk {
    Disk {
        letter: letter(&info.mount),
        mount: cut(&info.mount, MAX_NAME),
        name: cut(&info.name, MAX_NAME),
        kind: info.kind,
        file_system: cut(&info.file_system, 20),
        total_bytes: info.total_bytes,
        free_bytes: info.free_bytes,
        used_percent: percent(
            info.total_bytes.saturating_sub(info.free_bytes),
            info.total_bytes,
        ),
    }
}

impl Tool for Overview {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn call(&self, ctx: &ToolCtx, args: serde_json::Value) -> Result<ToolOutcome, ToolError> {
        Args::parse(args, &[])?;
        ctx.check_cancelled()?;
        let raw = self.source.overview().map_err(ToolError::Failed)?;
        ctx.check_cancelled()?;
        let (gpus, gpus_unavailable) = match raw.gpus {
            Ok(names) => (
                Some(
                    names
                        .iter()
                        .take(MAX_GPUS)
                        .map(|name| cut(name, MAX_NAME))
                        .collect::<Vec<_>>(),
                ),
                None,
            ),
            Err(reason) => (None, Some(cut(&reason, 200))),
        };
        let data = Data {
            os: Os {
                name: raw.os_name.as_deref().map(|name| cut(name, MAX_NAME)),
                version: raw
                    .os_version
                    .as_deref()
                    .map(|version| cut(version, MAX_NAME)),
                build: raw.os_build,
            },
            cpu: Cpu {
                name: raw.cpu_name.as_deref().map(|name| cut(name, MAX_NAME)),
                cores: raw.cpu_cores,
                threads: raw.cpu_threads,
                usage_percent: round1(raw.cpu_usage_percent.clamp(0.0, 100.0)),
            },
            memory: Memory {
                total_bytes: raw.memory_total_bytes,
                used_bytes: raw.memory_used_bytes,
                usage_percent: percent(raw.memory_used_bytes, raw.memory_total_bytes),
            },
            gpus,
            gpus_unavailable,
            disks: raw.disks.iter().take(MAX_DISKS).map(disk).collect(),
            disks_truncated: raw.disks.len() > MAX_DISKS,
            uptime_seconds: raw.uptime_seconds,
            elevated: self.source.is_elevated(),
        };
        let summary = summary(&data);
        done(summary, data)
    }
}

fn summary(data: &Data) -> String {
    let os = match (&data.os.name, data.os.build) {
        (Some(name), Some(build)) => format!("{name} (build {build})"),
        (Some(name), None) => name.clone(),
        (None, Some(build)) => format!("Windows build {build}"),
        (None, None) => "Unknown Windows version".to_owned(),
    };
    let cores = match data.cpu.cores {
        Some(cores) => format!("{cores} cores / {} threads", data.cpu.threads),
        None => plural(data.cpu.threads, "thread", "threads"),
    };
    let cpu = format!(
        "{} ({cores}, {}% busy)",
        data.cpu.name.as_deref().unwrap_or("Unknown CPU"),
        data.cpu.usage_percent
    );
    let memory = format!(
        "{} RAM, {} used",
        bytes(data.memory.total_bytes),
        bytes(data.memory.used_bytes)
    );
    let gpus = match &data.gpus {
        Some(names) if names.is_empty() => "no GPU listed".to_owned(),
        Some(names) => names.join(", "),
        None => "GPUs unavailable".to_owned(),
    };
    let free: u64 = data.disks.iter().map(|disk| disk.free_bytes).sum();
    let total: u64 = data.disks.iter().map(|disk| disk.total_bytes).sum();
    let disks = format!(
        "{}, {} free of {}",
        plural(data.disks.len(), "volume", "volumes"),
        bytes(free),
        bytes(total)
    );
    format!("{os}; {cpu}; {memory}; {gpus}; {disks}.")
}

#[cfg(test)]
mod tests {
    use super::super::fake::{self, Fake};
    use super::*;

    fn call(fake: Fake) -> Result<crate::ToolResult, ToolError> {
        match Overview::new(Arc::new(fake)).call(&fake::ctx(), serde_json::json!({}))? {
            ToolOutcome::Done(result) => Ok(result),
            ToolOutcome::Plan(_) => panic!("a read tool planned"),
        }
    }

    #[test]
    fn reports_the_machine_in_camel_case() {
        let result = call(Fake::default()).unwrap();
        assert_eq!(
            result.summary,
            "Windows 11 Pro 24H2 (build 26100); Test CPU 9000 (8 cores / 16 threads, 12.3% busy); \
             16.0 GB RAM, 6.0 GB used; Test GPU; 2 volumes, 1000.0 GB free of 1.5 TB."
        );
        let data = &result.data;
        assert_eq!(data["os"]["build"], 26_100);
        assert_eq!(data["cpu"]["usagePercent"], 12.3);
        assert_eq!(data["memory"]["usagePercent"], 37.5);
        assert_eq!(data["gpus"][0], "Test GPU");
        assert!(data.get("gpusUnavailable").is_none());
        assert_eq!(data["disks"][0]["letter"], "C:");
        assert_eq!(data["disks"][0]["usedPercent"], 80.0);
        assert_eq!(data["disks"][0]["fileSystem"], "NTFS");
        assert_eq!(data["elevated"], false);
    }

    #[test]
    fn unknown_values_are_null_not_zero() {
        let mut fake = Fake::default();
        let overview = fake.overview.as_mut().unwrap();
        overview.os_name = None;
        overview.os_build = None;
        overview.cpu_name = None;
        overview.cpu_cores = None;
        overview.memory_total_bytes = 0;
        overview.gpus = Err("WMI is unavailable".to_owned());
        overview.uptime_seconds = None;
        overview.disks[0].total_bytes = 0;
        let result = call(fake).unwrap();
        let data = &result.data;
        assert!(data["os"]["name"].is_null());
        assert!(data["cpu"]["cores"].is_null());
        assert!(data["memory"]["usagePercent"].is_null());
        assert!(data["gpus"].is_null());
        assert_eq!(data["gpusUnavailable"], "WMI is unavailable");
        assert!(data["uptimeSeconds"].is_null());
        assert!(data["disks"][0]["usedPercent"].is_null());
        assert!(
            result
                .summary
                .starts_with("Unknown Windows version; Unknown CPU (16 threads")
        );
        assert!(result.summary.contains("GPUs unavailable"));
    }

    #[test]
    fn lists_are_bounded() {
        let mut fake = Fake::default();
        let overview = fake.overview.as_mut().unwrap();
        overview.gpus = Ok((0..20)
            .map(|i| format!("GPU {i} {}", "x".repeat(500)))
            .collect());
        overview.disks = (0..40)
            .map(|_| fake::disk(r"\\?\Volume{1}\", 10, 5))
            .collect();
        let data = call(fake).unwrap().data;
        assert_eq!(data["gpus"].as_array().unwrap().len(), MAX_GPUS);
        assert!(data["gpus"][0].as_str().unwrap().chars().count() <= MAX_NAME);
        assert_eq!(data["disks"].as_array().unwrap().len(), MAX_DISKS);
        assert_eq!(data["disksTruncated"], true);
        assert!(data["disks"][0]["letter"].is_null());
    }

    #[test]
    fn a_failed_read_is_a_readable_error() {
        let fake = Fake {
            overview: Err("Could not read the system information: denied".to_owned()),
            ..Fake::default()
        };
        let error = call(fake).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Could not read the system information: denied"
        );
    }

    #[test]
    fn takes_no_arguments() {
        let tool = Overview::new(Arc::new(Fake::default()));
        let error = tool
            .call(&fake::ctx(), serde_json::json!({ "limit": 3 }))
            .unwrap_err();
        assert!(matches!(error, ToolError::InvalidArgs(_)));
    }
}
