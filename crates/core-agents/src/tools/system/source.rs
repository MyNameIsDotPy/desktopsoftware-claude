// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! Where the system tools get their data: [`SystemSource`].
//!
//! [`LiveSource`] calls the same crates the app's pages call (see
//! `crates/app/src/ipc/`), and only their reading and planning functions.
//! Tests use a fake, so the tools' own logic runs without Windows.

use std::time::Duration;

use core_model::{CleanPlan, CleanTarget, DebloatItem, DiskInfo, StartupEntry};
use core_process::processes::ProcessInfo;
use core_process::services::ServiceInfo;

/// Machine facts for `system_overview`.
#[derive(Debug, Clone, PartialEq)]
pub struct OverviewData {
    /// e.g. "Windows 11 Pro 24H2"; `None` when Windows won't say.
    pub os_name: Option<String>,
    /// e.g. "11 (26100)".
    pub os_version: Option<String>,
    /// The Windows build number (e.g. 26100).
    pub os_build: Option<u32>,
    /// The CPU's brand string.
    pub cpu_name: Option<String>,
    /// Physical cores, when known.
    pub cpu_cores: Option<usize>,
    /// Logical processors (threads).
    pub cpu_threads: usize,
    /// Whole-CPU use over a short sample, 0-100.
    pub cpu_usage_percent: f32,
    pub memory_total_bytes: u64,
    pub memory_used_bytes: u64,
    /// GPU names, or why they could not be read.
    pub gpus: Result<Vec<String>, String>,
    /// Volumes with capacity (health not read here).
    pub disks: Vec<DiskInfo>,
    pub uptime_seconds: Option<u64>,
}

/// Takes process samples; CPU use is the change between two of them.
pub trait ProcessSampler {
    /// Every process now.
    fn sample(&mut self) -> Vec<ProcessInfo>;
}

/// The system calls the tools make, behind a trait so tests can fake them.
///
/// Every method only reads: implementations must never change the system.
pub trait SystemSource: Send + Sync {
    /// OS, CPU, memory, GPUs, volumes.
    fn overview(&self) -> Result<OverviewData, String>;
    /// Startup entries (`StartupManager::list`).
    fn startup_entries(&self) -> Result<Vec<StartupEntry>, String>;
    /// Windows services (`services::list`).
    fn services(&self) -> Result<Vec<ServiceInfo>, String>;
    /// A primed process sampler (`ProcessMonitor`).
    fn process_sampler(&self) -> Box<dyn ProcessSampler>;
    /// How long to wait between the two process samples.
    fn cpu_sample_interval(&self) -> Duration {
        Duration::from_millis(500)
    }
    /// A dry-run clean plan for one category (`core_cleaner::plan`).
    fn clean_plan(&self, target: CleanTarget) -> CleanPlan;
    /// The debloat catalog.
    fn debloat_catalog(&self) -> Vec<DebloatItem>;
    /// Ids of catalog tweaks in effect on this PC.
    fn debloat_in_effect(&self) -> Vec<String>;
    /// Installed Appx package names, or `None` when they can't be listed.
    fn installed_apps(&self) -> Option<Vec<String>>;
    /// Volumes with health and SMART, as the Disks page shows them.
    fn disks_with_health(&self) -> Vec<DiskInfo>;
    /// Whether this process runs as administrator.
    fn is_elevated(&self) -> bool;
}

/// The real system.
#[derive(Debug, Clone, Copy, Default)]
pub struct LiveSource;

impl SystemSource for LiveSource {
    fn overview(&self) -> Result<OverviewData, String> {
        use core_metrics::providers::DiskProvider;
        use sysinfo::{MINIMUM_CPU_UPDATE_INTERVAL, System};

        let mut system = System::new()
            .map_err(|error| format!("Could not read the system information: {error}"))?;
        system.refresh_cpu_all();
        system.refresh_memory();
        // A first CPU refresh has nothing to compare with (as the Sampler does).
        std::thread::sleep(MINIMUM_CPU_UPDATE_INTERVAL);
        system.refresh_cpu_usage();
        let known = |text: String| Some(text.trim().to_owned()).filter(|text| !text.is_empty());
        Ok(OverviewData {
            os_name: System::long_os_version().ok().and_then(known),
            os_version: System::os_version().ok().and_then(known),
            os_build: core_system::os::windows_build(),
            cpu_name: system
                .cpus()
                .first()
                .map(|cpu| cpu.brand().to_owned())
                .and_then(known),
            cpu_cores: System::physical_core_count().ok(),
            cpu_threads: system.cpus().len(),
            cpu_usage_percent: system.global_cpu_usage(),
            memory_total_bytes: system.total_memory(),
            memory_used_bytes: system.used_memory(),
            gpus: gpu_names(),
            disks: core_metrics::providers::disk::SystemDiskProvider::new().list(),
            uptime_seconds: System::uptime().ok(),
        })
    }

    fn startup_entries(&self) -> Result<Vec<StartupEntry>, String> {
        core_system::StartupManager::new()
            .list()
            .map_err(|error| format!("Could not list the startup entries: {error}"))
    }

    fn services(&self) -> Result<Vec<ServiceInfo>, String> {
        core_process::services::list()
    }

    fn process_sampler(&self) -> Box<dyn ProcessSampler> {
        Box::new(core_process::processes::ProcessMonitor::new())
    }

    fn clean_plan(&self, target: CleanTarget) -> CleanPlan {
        core_cleaner::plan(&core_cleaner::ProcessEnv, target, core_cleaner::now_ms())
    }

    fn debloat_catalog(&self) -> Vec<DebloatItem> {
        core_debloat::catalog()
    }

    fn debloat_in_effect(&self) -> Vec<String> {
        core_debloat::in_effect()
    }

    fn installed_apps(&self) -> Option<Vec<String>> {
        core_debloat::installed_apps()
    }

    fn disks_with_health(&self) -> Vec<DiskInfo> {
        use core_metrics::providers::DiskProvider;
        let mut disks = core_metrics::providers::disk::SystemDiskProvider::new().list();
        core_metrics::providers::smart::enrich(&mut disks);
        disks
    }

    fn is_elevated(&self) -> bool {
        core_system::elevation::is_elevated()
    }
}

impl ProcessSampler for core_process::processes::ProcessMonitor {
    fn sample(&mut self) -> Vec<ProcessInfo> {
        core_process::processes::ProcessMonitor::sample(self)
    }
}

/// GPU names from `Win32_VideoController`, which needs no admin rights and
/// covers every vendor. On its own thread: WMI sets up COM for the thread,
/// which must not clash with how the caller's thread uses COM.
#[cfg(windows)]
fn gpu_names() -> Result<Vec<String>, String> {
    std::thread::spawn(|| {
        #[derive(serde::Deserialize)]
        #[serde(rename = "Win32_VideoController")]
        struct Row {
            #[serde(rename = "Name")]
            name: Option<String>,
        }
        let wmi =
            wmi::WMIConnection::new().map_err(|error| format!("WMI is unavailable: {error}"))?;
        let rows: Vec<Row> = wmi
            .raw_query("SELECT Name FROM Win32_VideoController")
            .map_err(|error| format!("Could not list the graphics adapters: {error}"))?;
        Ok(rows
            .into_iter()
            .filter_map(|row| row.name)
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty())
            .collect())
    })
    .join()
    .unwrap_or_else(|_| Err("Listing the graphics adapters failed.".to_owned()))
}

#[cfg(not(windows))]
fn gpu_names() -> Result<Vec<String>, String> {
    Err("Graphics adapters are only listed on Windows.".to_owned())
}
