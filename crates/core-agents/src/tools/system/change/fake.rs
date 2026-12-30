// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! A fake [`SystemActions`] for the unit tests: state in memory, every
//! change recorded, no Windows call at all.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use core_model::{
    ChangeKind, CleanPlan, CleanReceipt, CleanReport, CleanStatus, CleanTarget, DebloatItem,
    DebloatReceipt, PlannedFile, Privilege, QuarantineEntry, Recommendation, StartupEntry,
    StartupLocation,
};
use core_process::services::{ServiceAction, ServiceInfo, ServiceState, StartType};
use core_system::power_plans::PowerPlan;

use super::{SystemActions, SystemChangeEnv, register_changes_with};
use crate::plan::{PlanDraft, Step};
use crate::policy::PathPolicy;
use crate::registry::ToolRegistry;
use crate::tool::{Source, ToolCtx, ToolOutcome};

/// The time the fake's clean plans are made at.
pub const PLANNED_AT: i64 = 10_000_000_000;
/// An hour, in milliseconds.
pub const HOUR: i64 = 60 * 60 * 1000;

/// A context for tool calls and steps in tests.
pub fn ctx() -> ToolCtx {
    ToolCtx::new(
        Source::External {
            client: "test".into(),
        },
        Arc::new(PathPolicy::default()),
        PLANNED_AT,
    )
}

/// A temporary data folder, removed when dropped.
pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "core-agents-system-change-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A registry with only the change tools, over `fake`, with a fresh data
/// folder.
pub fn registry(fake: Fake) -> (ToolRegistry, Arc<Fake>, TempDir) {
    let dir = TempDir::new();
    let fake = Arc::new(fake);
    let mut registry = ToolRegistry::new();
    register_changes_with(
        &mut registry,
        SystemChangeEnv::new(dir.0.clone()),
        fake.clone(),
    )
    .unwrap();
    (registry, fake, dir)
}

/// Calls `tool` and returns its plan; panics on anything else.
pub fn plan(registry: &ToolRegistry, tool: &str, args: serde_json::Value) -> PlanDraft {
    match registry.call(tool, &ctx(), args) {
        Ok(ToolOutcome::Plan(draft)) => draft,
        other => panic!("{tool} did not plan: {other:?}"),
    }
}

/// Calls `tool` and returns its "nothing to do" summary.
pub fn nothing(registry: &ToolRegistry, tool: &str, args: serde_json::Value) -> String {
    match registry.call(tool, &ctx(), args) {
        Ok(ToolOutcome::Done(result)) => result.summary,
        other => panic!("{tool} planned or failed: {other:?}"),
    }
}

/// Runs `step` through its handler.
pub fn run(registry: &ToolRegistry, step: &Step) -> Result<serde_json::Value, crate::ToolError> {
    registry.step_handler(&step.kind).unwrap().run(&ctx(), step)
}

/// Undoes `step` through its handler.
pub fn undo(
    registry: &ToolRegistry,
    step: &Step,
    journal: &serde_json::Value,
) -> Result<(), crate::ToolError> {
    registry
        .step_handler(&step.kind)
        .unwrap()
        .undo(&ctx(), step, journal)
}

/// Whether `step`'s handler says it needs administrator rights.
pub fn needs_admin(registry: &ToolRegistry, step: &Step) -> bool {
    registry.step_handler(&step.kind).unwrap().needs_admin(step)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|held| held.into_inner())
}

/// The fake system.
pub struct Fake {
    pub startup: Mutex<Vec<StartupEntry>>,
    pub services: Mutex<Vec<ServiceInfo>>,
    /// Files per category, with their modified times.
    pub files: Mutex<Vec<(CleanTarget, PlannedFile)>>,
    pub roots: Vec<(CleanTarget, PathBuf)>,
    pub quarantine: Mutex<Vec<QuarantineEntry>>,
    pub catalog: Vec<DebloatItem>,
    pub in_effect: Mutex<Vec<String>>,
    /// Items with a saved backup (what `debloat_revert` can revert).
    pub backed_up: Mutex<Vec<String>>,
    pub installed: Mutex<Option<Vec<String>>>,
    pub power: Mutex<Vec<PowerPlan>>,
    /// When set, the next change fails with this message.
    pub fail: Mutex<Option<String>>,
    /// Every change made, in order.
    pub log: Mutex<Vec<String>>,
}

pub fn entry(id: &str, name: &str, location: StartupLocation, enabled: bool) -> StartupEntry {
    StartupEntry {
        id: id.to_owned(),
        name: name.to_owned(),
        command: format!(r"C:\Apps\{name}.exe"),
        location,
        enabled,
        requires_admin: location == StartupLocation::MachineRun,
    }
}

pub fn service(name: &str, display: &str, state: ServiceState, start: StartType) -> ServiceInfo {
    ServiceInfo {
        name: name.to_owned(),
        display_name: display.to_owned(),
        description: String::new(),
        state,
        start_type: start,
        pid: None,
        can_stop: state == ServiceState::Running,
        protected: core_process::services::is_protected(name),
    }
}

pub fn item(id: &str, kind: ChangeKind, target: &str, privilege: Privilege) -> DebloatItem {
    DebloatItem {
        id: id.to_owned(),
        category: "Test".to_owned(),
        name: format!("Item {id}"),
        description: String::new(),
        recommendation: Recommendation::Safe,
        privilege,
        kind,
        target: target.to_owned(),
        windows11_only: false,
        choice: None,
    }
}

fn file(path: &str, size: u64, modified_ms: i64) -> PlannedFile {
    PlannedFile {
        path: path.to_owned(),
        size_bytes: size,
        modified_ms,
    }
}

impl Default for Fake {
    fn default() -> Self {
        let old = PLANNED_AT - 2 * HOUR;
        Self {
            startup: Mutex::new(vec![
                entry(
                    "hkcu-run:Spotify",
                    "Spotify",
                    StartupLocation::CurrentUserRun,
                    true,
                ),
                entry(
                    "hklm-run:Vendor",
                    "Vendor",
                    StartupLocation::MachineRun,
                    true,
                ),
                entry(
                    "startup-folder:Notes.lnk",
                    "Notes.lnk",
                    StartupLocation::UserStartupFolder,
                    false,
                ),
                entry(
                    "hkcu-run:RunOnce:Setup",
                    "RunOnce: Setup",
                    StartupLocation::CurrentUserRun,
                    true,
                ),
            ]),
            services: Mutex::new(vec![
                service(
                    "wuauserv",
                    "Windows Update",
                    ServiceState::Running,
                    StartType::Automatic,
                ),
                service(
                    "Spooler",
                    "Print Spooler",
                    ServiceState::Stopped,
                    StartType::Manual,
                ),
                service(
                    "RpcSs",
                    "Remote Procedure Call (RPC)",
                    ServiceState::Running,
                    StartType::Automatic,
                ),
                service(
                    "BootDriver",
                    "A boot driver",
                    ServiceState::Running,
                    StartType::Boot,
                ),
            ]),
            files: Mutex::new(vec![
                (
                    CleanTarget::UserTemp,
                    file(r"C:\Users\me\AppData\Local\Temp\a.tmp", 100, old),
                ),
                (
                    CleanTarget::UserTemp,
                    file(r"C:\Users\me\AppData\Local\Temp\b.tmp", 200, old),
                ),
                (
                    CleanTarget::WindowsTemp,
                    file(r"C:\Windows\Temp\c.tmp", 300, old),
                ),
            ]),
            roots: vec![
                (
                    CleanTarget::UserTemp,
                    PathBuf::from(r"C:\Users\me\AppData\Local\Temp"),
                ),
                (CleanTarget::WindowsTemp, PathBuf::from(r"C:\Windows\Temp")),
            ],
            quarantine: Mutex::new(Vec::new()),
            catalog: vec![
                item(
                    "telemetry",
                    ChangeKind::Registry,
                    r"HKCU\X",
                    Privilege::Standard,
                ),
                item(
                    "policy",
                    ChangeKind::Registry,
                    r"HKLM\Y",
                    Privilege::Elevated,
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
            in_effect: Mutex::new(vec!["already".to_owned()]),
            backed_up: Mutex::new(Vec::new()),
            installed: Mutex::new(Some(vec!["microsoft.solitairecollection".to_owned()])),
            power: Mutex::new(vec![
                PowerPlan {
                    guid: "381b4222-f694-41f0-9685-ff5bb260df2e".to_owned(),
                    name: "Balanced".to_owned(),
                    active: true,
                },
                PowerPlan {
                    guid: "8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c".to_owned(),
                    name: "High performance".to_owned(),
                    active: false,
                },
            ]),
            fail: Mutex::new(None),
            log: Mutex::new(Vec::new()),
        }
    }
}

impl Fake {
    /// Every change made so far.
    pub fn changes(&self) -> Vec<String> {
        lock(&self.log).clone()
    }

    /// Makes the next change fail with `message`.
    pub fn fail_next(&self, message: &str) {
        *lock(&self.fail) = Some(message.to_owned());
    }

    fn change(&self, what: String) -> Result<(), String> {
        if let Some(message) = lock(&self.fail).take() {
            return Err(message);
        }
        lock(&self.log).push(what);
        Ok(())
    }

    pub fn set_entry_enabled(&self, id: &str, enabled: bool) {
        if let Some(entry) = lock(&self.startup).iter_mut().find(|e| e.id == id) {
            entry.enabled = enabled;
        }
    }

    pub fn set_service(&self, name: &str, state: ServiceState, start: StartType) {
        if let Some(service) = lock(&self.services).iter_mut().find(|s| s.name == name) {
            service.state = state;
            service.start_type = start;
        }
    }

    pub fn service_now(&self, name: &str) -> ServiceInfo {
        lock(&self.services)
            .iter()
            .find(|s| s.name == name)
            .cloned()
            .unwrap()
    }

    pub fn set_active_plan(&self, guid: &str) {
        for plan in lock(&self.power).iter_mut() {
            plan.active = plan.guid == guid;
        }
    }

    pub fn active_plan(&self) -> String {
        lock(&self.power)
            .iter()
            .find(|plan| plan.active)
            .map(|plan| plan.guid.clone())
            .unwrap_or_default()
    }
}

impl SystemActions for Fake {
    fn startup_entries(&self) -> Result<Vec<StartupEntry>, String> {
        Ok(lock(&self.startup).clone())
    }

    fn startup_set_enabled(&self, id: &str, enabled: bool) -> Result<(), String> {
        self.change(format!("startup {id} enabled={enabled}"))?;
        self.set_entry_enabled(id, enabled);
        Ok(())
    }

    fn services(&self) -> Result<Vec<ServiceInfo>, String> {
        Ok(lock(&self.services).clone())
    }

    fn service_start_type(&self, name: &str) -> Result<StartType, String> {
        lock(&self.services)
            .iter()
            .find(|s| s.name == name)
            .map(|s| s.start_type)
            .ok_or_else(|| format!("No service {name}"))
    }

    fn service_control(&self, name: &str, action: ServiceAction) -> Result<(), String> {
        self.change(format!("service {name} {action:?}"))?;
        let mut services = lock(&self.services);
        let service = services.iter_mut().find(|s| s.name == name).unwrap();
        service.state = match action {
            ServiceAction::Stop => ServiceState::Stopped,
            ServiceAction::Start | ServiceAction::Restart => ServiceState::Running,
        };
        Ok(())
    }

    fn service_set_start_type(&self, name: &str, start: StartType) -> Result<(), String> {
        self.change(format!("service {name} start={}", start.label()))?;
        let mut services = lock(&self.services);
        services
            .iter_mut()
            .find(|s| s.name == name)
            .unwrap()
            .start_type = start;
        Ok(())
    }

    fn clean_plan(&self, target: CleanTarget, now_ms: i64) -> CleanPlan {
        let cutoff = now_ms - HOUR;
        let files: Vec<PlannedFile> = lock(&self.files)
            .iter()
            .filter(|(t, f)| *t == target && f.modified_ms <= cutoff)
            .map(|(_, f)| f.clone())
            .collect();
        CleanPlan {
            plan_id: format!("{}-{now_ms}-{}", target.slug(), files.len()),
            target,
            total_bytes: files.iter().map(|f| f.size_bytes).sum(),
            files,
            skipped: Vec::new(),
            created_at_ms: now_ms,
            running_apps: Vec::new(),
        }
    }

    fn clean_roots(&self, target: CleanTarget) -> Vec<PathBuf> {
        self.roots
            .iter()
            .filter(|(t, _)| *t == target)
            .map(|(_, root)| root.clone())
            .collect()
    }

    fn clean_execute(&self, plan: &CleanPlan, quarantine: &Path, now_ms: i64) -> CleanReport {
        let _ = quarantine;
        let mut receipts = Vec::new();
        let mut freed = 0;
        for (i, planned) in plan.files.iter().enumerate() {
            match self.change(format!("clean {}", planned.path)) {
                Ok(()) => {
                    let id = format!("{now_ms}-0123456789ab-{i}");
                    lock(&self.quarantine).push(QuarantineEntry {
                        id: id.clone(),
                        original_path: planned.path.clone(),
                        size_bytes: planned.size_bytes,
                        quarantined_at_ms: now_ms,
                        expires_at_ms: now_ms + 30 * 24 * HOUR,
                        sha256: String::new(),
                    });
                    lock(&self.files).retain(|(_, f)| f.path != planned.path);
                    freed += planned.size_bytes;
                    receipts.push(CleanReceipt {
                        path: planned.path.clone(),
                        size_bytes: planned.size_bytes,
                        status: CleanStatus::Quarantined,
                        restore_id: Some(id),
                    });
                }
                Err(error) => receipts.push(CleanReceipt {
                    path: planned.path.clone(),
                    size_bytes: 0,
                    status: CleanStatus::Failed { error },
                    restore_id: None,
                }),
            }
        }
        CleanReport {
            plan_id: plan.plan_id.clone(),
            target: plan.target,
            freed_bytes: freed,
            receipts,
            finished_at_ms: now_ms,
        }
    }

    fn quarantine_entries(&self, _quarantine: &Path) -> Vec<QuarantineEntry> {
        lock(&self.quarantine).clone()
    }

    fn quarantine_restore(&self, _quarantine: &Path, id: &str) -> Result<QuarantineEntry, String> {
        self.change(format!("restore {id}"))?;
        let mut entries = lock(&self.quarantine);
        let index = entries
            .iter()
            .position(|e| e.id == id)
            .ok_or_else(|| format!("unknown quarantine entry: {id}"))?;
        Ok(entries.remove(index))
    }

    fn debloat_catalog(&self) -> Vec<DebloatItem> {
        self.catalog.clone()
    }

    fn debloat_in_effect(&self) -> Vec<String> {
        lock(&self.in_effect).clone()
    }

    fn installed_apps(&self) -> Option<Vec<String>> {
        lock(&self.installed).clone()
    }

    fn debloat_apply(
        &self,
        item_id: &str,
        _backups_dir: &Path,
        _now_ms: i64,
    ) -> Result<DebloatReceipt, String> {
        self.change(format!("debloat apply {item_id}"))?;
        let item = self.catalog.iter().find(|i| i.id == item_id).unwrap();
        if item.kind == ChangeKind::Appx {
            if let Some(installed) = lock(&self.installed).as_mut() {
                let target = item.target.to_ascii_lowercase();
                installed.retain(|package| !package.starts_with(&target));
            }
        } else {
            lock(&self.in_effect).push(item_id.to_owned());
            lock(&self.backed_up).push(item_id.to_owned());
        }
        Ok(DebloatReceipt {
            item_id: item_id.to_owned(),
            applied: true,
            detail: "1 registry value(s) updated".to_owned(),
        })
    }

    fn debloat_revert(&self, item_id: &str, _backups_dir: &Path) -> Result<bool, String> {
        if !lock(&self.backed_up).iter().any(|id| id == item_id) {
            return Ok(false);
        }
        self.change(format!("debloat revert {item_id}"))?;
        lock(&self.backed_up).retain(|id| id != item_id);
        lock(&self.in_effect).retain(|id| id != item_id);
        Ok(true)
    }

    fn power_plans(&self) -> Vec<PowerPlan> {
        lock(&self.power).clone()
    }

    fn power_plan_set_active(&self, guid: &str) -> Result<(), String> {
        self.change(format!("power {guid}"))?;
        self.set_active_plan(guid);
        Ok(())
    }

    fn restore_point_create(&self, description: &str) -> Result<(), String> {
        self.change(format!("restore point {description}"))
    }
}
