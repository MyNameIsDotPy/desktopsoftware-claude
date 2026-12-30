// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! A fake [`SystemSource`] for the unit tests: fixed data, no Windows calls.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use core_model::{
    ChangeKind, CleanPlan, CleanTarget, DebloatItem, DiskHealth, DiskInfo, DiskKind, DiskSmart,
    PlannedFile, Privilege, Recommendation, StartupEntry, StartupLocation,
};
use core_process::processes::ProcessInfo;
use core_process::services::{ServiceInfo, ServiceState, StartType};

use super::source::{OverviewData, ProcessSampler, SystemSource};
use crate::policy::PathPolicy;
use crate::tool::{Source, ToolCtx};

/// A context for tool calls in tests.
pub fn ctx() -> ToolCtx {
    ToolCtx::new(
        Source::External {
            client: "test".into(),
        },
        Arc::new(PathPolicy::default()),
        0,
    )
}

/// Fixed answers; each field can be replaced per test.
pub struct Fake {
    pub overview: Result<OverviewData, String>,
    pub startup: Result<Vec<StartupEntry>, String>,
    pub services: Result<Vec<ServiceInfo>, String>,
    /// The first and second process samples.
    pub samples: (Vec<ProcessInfo>, Vec<ProcessInfo>),
    pub plans: Vec<CleanPlan>,
    pub catalog: Vec<DebloatItem>,
    pub in_effect: Vec<String>,
    pub installed: Option<Vec<String>>,
    pub disks: Vec<DiskInfo>,
    pub elevated: bool,
    /// Categories `clean_plan` was asked for, in order.
    pub planned: Mutex<Vec<CleanTarget>>,
}

pub fn disk(mount: &str, total: u64, free: u64) -> DiskInfo {
    DiskInfo {
        id: mount.to_owned(),
        name: format!("Disk {mount}"),
        mount: mount.to_owned(),
        kind: DiskKind::Ssd,
        file_system: "NTFS".to_owned(),
        total_bytes: total,
        free_bytes: free,
        used_bytes: total - free,
        health: DiskHealth::Unknown {
            reason: "No SMART data for this volume - run as administrator to read drive health"
                .to_owned(),
        },
        smart: DiskSmart::default(),
    }
}

pub fn process(pid: u32, name: &str, cpu: f32, memory: u64) -> ProcessInfo {
    ProcessInfo {
        pid,
        parent_pid: None,
        name: name.to_owned(),
        exe: Some(format!(r"C:\Users\someone\{name}")),
        cpu_percent: cpu,
        memory_bytes: memory,
        disk_read_per_sec: 0,
        disk_write_per_sec: 0,
        start_time: 0,
        critical: pid <= 4,
    }
}

pub fn service(name: &str, display: &str, state: ServiceState) -> ServiceInfo {
    ServiceInfo {
        name: name.to_owned(),
        display_name: display.to_owned(),
        description: format!("{display} service."),
        state,
        start_type: StartType::Manual,
        pid: None,
        can_stop: state == ServiceState::Running,
        protected: false,
    }
}

pub fn item(id: &str, kind: ChangeKind, target: &str, privilege: Privilege) -> DebloatItem {
    DebloatItem {
        id: id.to_owned(),
        category: if kind == ChangeKind::Appx {
            "Bundled apps"
        } else {
            "Privacy"
        }
        .to_owned(),
        name: format!("Item {id}"),
        description: format!("Does {id}."),
        recommendation: Recommendation::Safe,
        privilege,
        kind,
        target: target.to_owned(),
        windows11_only: false,
        choice: None,
    }
}

pub fn plan(target: CleanTarget, sizes: &[u64], running: &[&str]) -> CleanPlan {
    CleanPlan {
        plan_id: format!("{}-0-{}", target.slug(), sizes.len()),
        target,
        files: sizes
            .iter()
            .enumerate()
            .map(|(i, size)| PlannedFile {
                path: format!(r"C:\Temp\{i}.tmp"),
                size_bytes: *size,
                modified_ms: 0,
            })
            .collect(),
        skipped: Vec::new(),
        total_bytes: sizes.iter().sum(),
        created_at_ms: 0,
        running_apps: running.iter().map(|app| (*app).to_owned()).collect(),
    }
}

impl Default for Fake {
    fn default() -> Self {
        const GB: u64 = 1024 * 1024 * 1024;
        Self {
            overview: Ok(OverviewData {
                os_name: Some("Windows 11 Pro 24H2".to_owned()),
                os_version: Some("11 (26100)".to_owned()),
                os_build: Some(26_100),
                cpu_name: Some("Test CPU 9000".to_owned()),
                cpu_cores: Some(8),
                cpu_threads: 16,
                cpu_usage_percent: 12.34,
                memory_total_bytes: 16 * GB,
                memory_used_bytes: 6 * GB,
                gpus: Ok(vec!["Test GPU".to_owned()]),
                disks: vec![
                    disk(r"C:\", 500 * GB, 100 * GB),
                    disk(r"D:\", 1000 * GB, 900 * GB),
                ],
                uptime_seconds: Some(3600),
            }),
            startup: Ok(vec![
                StartupEntry {
                    id: "hkcu-run:Chat".to_owned(),
                    name: "Chat".to_owned(),
                    command: r#""C:\Apps\chat.exe" --minimized"#.to_owned(),
                    location: StartupLocation::CurrentUserRun,
                    enabled: true,
                    requires_admin: false,
                },
                StartupEntry {
                    id: "hklm-run:Vendor".to_owned(),
                    name: "Vendor".to_owned(),
                    command: r"C:\Program Files\Vendor\tray.exe".to_owned(),
                    location: StartupLocation::MachineRun,
                    enabled: false,
                    requires_admin: true,
                },
            ]),
            services: Ok(vec![
                service("XblGameSave", "Xbox Live Game Save", ServiceState::Stopped),
                service("Spooler", "Print Spooler", ServiceState::Running),
                service(
                    "XboxNetApiSvc",
                    "Xbox Live Networking Service",
                    ServiceState::Running,
                ),
            ]),
            samples: (
                vec![process(1, "first-sample-only.exe", 99.0, 1)],
                vec![
                    process(4, "System", 0.5, 100),
                    process(100, "a.exe", 30.0, 10),
                    process(200, "b.exe", 5.0, 5_000),
                    process(300, "c.exe", 30.0, 20),
                ],
            ),
            plans: vec![
                plan(CleanTarget::UserTemp, &[100, 200], &[]),
                plan(CleanTarget::ChromeCache, &[5_000], &["chrome.exe"]),
            ],
            catalog: vec![
                item(
                    "telemetry",
                    ChangeKind::Registry,
                    r"HKCU\X",
                    Privilege::Standard,
                ),
                item(
                    "tasks",
                    ChangeKind::ScheduledTask,
                    "Task",
                    Privilege::Elevated,
                ),
                item(
                    "solitaire",
                    ChangeKind::Appx,
                    "Microsoft.Solitaire",
                    Privilege::Standard,
                ),
                item(
                    "maps",
                    ChangeKind::Appx,
                    "Microsoft.WindowsMaps",
                    Privilege::Standard,
                ),
            ],
            in_effect: vec!["telemetry".to_owned()],
            installed: Some(vec!["microsoft.solitairecollection".to_owned()]),
            disks: vec![disk(r"C:\", 500 * GB, 100 * GB)],
            elevated: false,
            planned: Mutex::new(Vec::new()),
        }
    }
}

struct Samples(Vec<Vec<ProcessInfo>>);

impl ProcessSampler for Samples {
    fn sample(&mut self) -> Vec<ProcessInfo> {
        if self.0.is_empty() {
            Vec::new()
        } else {
            self.0.remove(0)
        }
    }
}

impl SystemSource for Fake {
    fn overview(&self) -> Result<OverviewData, String> {
        self.overview.clone()
    }

    fn startup_entries(&self) -> Result<Vec<StartupEntry>, String> {
        self.startup.clone()
    }

    fn services(&self) -> Result<Vec<ServiceInfo>, String> {
        self.services.clone()
    }

    fn process_sampler(&self) -> Box<dyn ProcessSampler> {
        Box::new(Samples(vec![
            self.samples.0.clone(),
            self.samples.1.clone(),
        ]))
    }

    fn cpu_sample_interval(&self) -> Duration {
        Duration::ZERO
    }

    fn clean_plan(&self, target: CleanTarget) -> CleanPlan {
        self.planned.lock().unwrap().push(target);
        self.plans
            .iter()
            .find(|plan| plan.target == target)
            .cloned()
            .unwrap_or_else(|| plan(target, &[], &[]))
    }

    fn debloat_catalog(&self) -> Vec<DebloatItem> {
        self.catalog.clone()
    }

    fn debloat_in_effect(&self) -> Vec<String> {
        self.in_effect.clone()
    }

    fn installed_apps(&self) -> Option<Vec<String>> {
        self.installed.clone()
    }

    fn disks_with_health(&self) -> Vec<DiskInfo> {
        self.disks.clone()
    }

    fn is_elevated(&self) -> bool {
        self.elevated
    }
}
