// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! `system_processes_list`: running processes with CPU and memory.
//!
//! CPU use is the change between two samples, so the tool samples, waits
//! about half a second (checking for cancellation) and samples again.

use std::cmp::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use core_process::processes::ProcessInfo;
use serde::Serialize;

use super::args::Args;
use super::format::{LIST_BUDGET, bytes, cut, round1, take_within};
use super::source::SystemSource;
use super::{done, read_spec};
use crate::error::ToolError;
use crate::tool::{Tool, ToolCtx, ToolOutcome, ToolSpec};

/// Processes listed when `limit` is not given.
const DEFAULT_LIMIT: usize = 25;
/// Most processes listed.
const MAX_LIMIT: usize = 200;
/// How often the wait between samples looks at the cancel flag.
const CANCEL_POLL: Duration = Duration::from_millis(50);

/// `system_processes_list`.
pub struct ProcessesList {
    spec: ToolSpec,
    source: Arc<dyn SystemSource>,
}

impl ProcessesList {
    /// The tool over `source`.
    pub fn new(source: Arc<dyn SystemSource>) -> Self {
        Self {
            spec: read_spec(
                "system_processes_list",
                "Running processes",
                "The busiest running processes with process id, name, CPU use (percent of the \
                 whole CPU, measured over about half a second) and memory. Sorted by CPU or \
                 memory, highest first.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "sortBy": {
                            "type": "string",
                            "enum": ["cpu", "memory"],
                            "default": "cpu",
                            "description": "Sort by CPU use or by memory, highest first."
                        },
                        "limit": {
                            "type": "integer",
                            "minimum": 1,
                            "maximum": MAX_LIMIT,
                            "default": DEFAULT_LIMIT,
                            "description": "Most processes to return."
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
    processes: Vec<Process>,
    /// Processes running.
    total: usize,
    sort_by: &'static str,
    truncated: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Process {
    pid: u32,
    name: String,
    cpu_percent: f64,
    memory_bytes: u64,
    /// Windows needs it; the app refuses to end it.
    critical: bool,
}

/// Waits `total`, returning early with `Cancelled` if the run is stopped.
fn wait(ctx: &ToolCtx, total: Duration) -> Result<(), ToolError> {
    let end = Instant::now() + total;
    loop {
        ctx.check_cancelled()?;
        let now = Instant::now();
        if now >= end {
            return Ok(());
        }
        std::thread::sleep(CANCEL_POLL.min(end - now));
    }
}

fn by_cpu(a: &ProcessInfo, b: &ProcessInfo) -> Ordering {
    b.cpu_percent
        .total_cmp(&a.cpu_percent)
        .then(b.memory_bytes.cmp(&a.memory_bytes))
        .then(a.pid.cmp(&b.pid))
}

fn by_memory(a: &ProcessInfo, b: &ProcessInfo) -> Ordering {
    b.memory_bytes
        .cmp(&a.memory_bytes)
        .then(b.cpu_percent.total_cmp(&a.cpu_percent))
        .then(a.pid.cmp(&b.pid))
}

impl Tool for ProcessesList {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn call(&self, ctx: &ToolCtx, args: serde_json::Value) -> Result<ToolOutcome, ToolError> {
        let args = Args::parse(args, &["sortBy", "limit"])?;
        let sort_by = args.choice("sortBy", &["cpu", "memory"], "cpu")?;
        let limit = args.limit("limit", DEFAULT_LIMIT, MAX_LIMIT)?;
        ctx.check_cancelled()?;
        let mut sampler = self.source.process_sampler();
        // The first sample is the baseline CPU use is measured against.
        sampler.sample();
        wait(ctx, self.source.cpu_sample_interval())?;
        let mut all = sampler.sample();
        ctx.check_cancelled()?;
        all.sort_by(if sort_by == "cpu" { by_cpu } else { by_memory });
        let processes = take_within(
            all.iter().map(|process| Process {
                pid: process.pid,
                name: cut(&process.name, 120),
                cpu_percent: round1(process.cpu_percent.clamp(0.0, 100.0)),
                memory_bytes: process.memory_bytes,
                critical: process.critical,
            }),
            limit,
            LIST_BUDGET,
        );
        let top: Vec<String> = processes
            .iter()
            .take(3)
            .map(|process| {
                if sort_by == "cpu" {
                    format!("{} {}%", process.name, process.cpu_percent)
                } else {
                    format!("{} {}", process.name, bytes(process.memory_bytes))
                }
            })
            .collect();
        let what = if sort_by == "cpu" { "CPU" } else { "memory" };
        let summary = if processes.is_empty() {
            "No processes could be listed.".to_owned()
        } else {
            format!(
                "Top {} of {} processes by {what}: {}.",
                processes.len(),
                all.len(),
                top.join(", ")
            )
        };
        let data = Data {
            truncated: processes.len() < all.len(),
            total: all.len(),
            sort_by,
            processes,
        };
        done(summary, data)
    }
}

#[cfg(test)]
mod tests {
    use super::super::fake::{self, Fake};
    use super::*;
    use serde_json::json;
    use std::sync::atomic::Ordering as AtomicOrdering;

    fn call(fake: Fake, args: serde_json::Value) -> Result<crate::ToolResult, ToolError> {
        match ProcessesList::new(Arc::new(fake)).call(&fake::ctx(), args)? {
            ToolOutcome::Done(result) => Ok(result),
            ToolOutcome::Plan(_) => panic!("a read tool planned"),
        }
    }

    fn pids(data: &serde_json::Value) -> Vec<u64> {
        data["processes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|process| process["pid"].as_u64().unwrap())
            .collect()
    }

    #[test]
    fn uses_the_second_sample_sorted_by_cpu() {
        let result = call(Fake::default(), json!({})).unwrap();
        // Ties on CPU go to the bigger memory user.
        assert_eq!(pids(&result.data), [300, 100, 200, 4]);
        assert_eq!(
            result.summary,
            "Top 4 of 4 processes by CPU: c.exe 30%, a.exe 30%, b.exe 5%."
        );
        let first = &result.data["processes"][0];
        assert_eq!(first["cpuPercent"], 30.0);
        assert_eq!(first["memoryBytes"], 20);
        // No executable paths: they carry the user's folder names.
        assert!(first.get("exe").is_none());
        assert_eq!(result.data["processes"][3]["critical"], true);
        assert_eq!(result.data["sortBy"], "cpu");
    }

    #[test]
    fn sorts_by_memory_and_limits() {
        let result = call(Fake::default(), json!({ "sortBy": "memory", "limit": 2 })).unwrap();
        assert_eq!(pids(&result.data), [200, 4]);
        assert_eq!(result.data["truncated"], true);
        assert_eq!(result.data["total"], 4);
        assert_eq!(
            result.summary,
            "Top 2 of 4 processes by memory: b.exe 4.9 KB, System 100 B."
        );
    }

    #[test]
    fn default_limit_is_25_and_max_200() {
        let many: Vec<_> = (0..300)
            .map(|i| fake::process(i + 10, "p.exe", 1.0, 1))
            .collect();
        let fake = || Fake {
            samples: (Vec::new(), many.clone()),
            ..Fake::default()
        };
        assert_eq!(pids(&call(fake(), json!({})).unwrap().data).len(), 25);
        // The most asked for, but never more than 16 KB.
        let result = call(fake(), json!({ "limit": 200 })).unwrap();
        let listed = pids(&result.data).len();
        assert!((100..=200).contains(&listed), "{listed}");
        assert!(result.data.to_string().len() < super::super::format::MAX_OUTPUT);
        assert!(result.summary.starts_with(&format!("Top {listed} of 300")));
        assert!(call(fake(), json!({ "limit": 201 })).is_err());
        assert!(call(fake(), json!({ "sortBy": "disk" })).is_err());
    }

    #[test]
    fn cancelled_before_sampling() {
        let ctx = fake::ctx();
        ctx.cancel.store(true, AtomicOrdering::Relaxed);
        let tool = ProcessesList::new(Arc::new(Fake::default()));
        assert_eq!(
            tool.call(&ctx, json!({})).unwrap_err(),
            ToolError::Cancelled
        );
    }

    #[test]
    fn the_wait_stops_when_cancelled() {
        let ctx = fake::ctx();
        let cancel = ctx.cancel.clone();
        let started = Instant::now();
        let stopper = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(60));
            cancel.store(true, AtomicOrdering::Relaxed);
        });
        let result = wait(&ctx, Duration::from_secs(30));
        stopper.join().unwrap();
        assert_eq!(result, Err(ToolError::Cancelled));
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(wait(&fake::ctx(), Duration::ZERO).is_ok());
    }

    #[test]
    fn nothing_listed_is_said_plainly() {
        let fake = Fake {
            samples: (Vec::new(), Vec::new()),
            ..Fake::default()
        };
        assert_eq!(
            call(fake, json!({})).unwrap().summary,
            "No processes could be listed."
        );
    }
}
