// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! System change tools (task T4.5): the app's own features, as Change-tier
//! tools with previews, approval, undo and, where Windows asks for it, the
//! elevated helper.
//!
//! | Tool | Step kinds | Admin | Undo |
//! |---|---|---|---|
//! | `system_startup_set` | `system.startup_set` | machine (HKLM) entries | the reverse switch |
//! | `system_service_set` | `system.service_start_type`, `system.service_control` | always | the original start type / state |
//! | `system_clean` | `system.clean` (one per category) | categories with `requires_admin()` | restore from the quarantine |
//! | `system_debloat_apply` | `system.debloat_apply` (one per item) | items with the elevated privilege | `revert(item)`; app removal is not undoable |
//! | `system_power_plan_set` | `system.power_plan_set` | never | the previous plan |
//! | `system_restore_point` | `system.restore_point` | always | none (a safety net, not a change) |
//!
//! Rules every tool here follows:
//!
//! - **Planning changes nothing.** It reads the live state through
//!   [`SystemActions`] (the listing functions the app's pages use) and puts
//!   what it saw, the "before" state, into the step's parameters.
//! - **Every handler re-validates.** Before it changes anything it reads the
//!   live state again and refuses with "This changed since you approved
//!   it" when it differs from the "before" state, the non-file equivalent
//!   of a plan's fingerprints (ADR-004).
//! - **Undo checks too.** An undo refuses when the target is no longer as
//!   the step left it.
//! - **One backup with the app.** Services use the app's
//!   `service-backups.json`, the cleaner the app's quarantine, debloat the
//!   app's `DebloatBackups` (ADR-009), all in the data folder given by
//!   [`SystemChangeEnv`].
//! - **Every Windows call is behind [`SystemActions`].** The tests use a
//!   fake; only the app and its elevated helper use [`LiveActions`], so no
//!   automated test changes a service, the registry, a power plan or a file
//!   outside a temporary folder.

mod clean;
mod debloat;
mod power;
mod restore_point;
mod services;
mod startup;

#[cfg(test)]
pub(crate) mod fake;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use core_model::{
    CleanPlan, CleanReport, CleanTarget, DebloatItem, DebloatReceipt, QuarantineEntry, StartupEntry,
};
use core_process::services::{ServiceAction, ServiceInfo, StartType};
use core_system::power_plans::PowerPlan;
use serde::de::DeserializeOwned;

use crate::error::ToolError;
use crate::plan::{PlanDraft, Step, Undoable};
use crate::registry::{RegistryError, ToolRegistry};
use crate::tool::{Risk, Tier, ToolOutcome, ToolSpec};

pub use clean::{CleanHandler, CleanTool, MAX_CLEAN_FILES};
pub use debloat::{DebloatApplyHandler, DebloatApplyTool};
pub use power::{PowerPlanHandler, PowerPlanTool};
pub use restore_point::{RestorePointHandler, RestorePointTool};
pub use services::{ServiceControlHandler, ServiceSetTool, ServiceStartTypeHandler};
pub use startup::{StartupSetHandler, StartupSetTool};

/// The step kinds of this module.
pub mod kinds {
    /// Enable or disable a startup entry.
    pub const STARTUP_SET: &str = "system.startup_set";
    /// Start, stop or restart a service.
    pub const SERVICE_CONTROL: &str = "system.service_control";
    /// Change a service's start type.
    pub const SERVICE_START_TYPE: &str = "system.service_start_type";
    /// Clean one cleaner category into the quarantine.
    pub const CLEAN: &str = "system.clean";
    /// Apply one debloat catalog item.
    pub const DEBLOAT_APPLY: &str = "system.debloat_apply";
    /// Switch the active power plan.
    pub const POWER_PLAN_SET: &str = "system.power_plan_set";
    /// Create a System Restore point.
    pub const RESTORE_POINT: &str = "system.restore_point";

    /// Every kind whose handler can need administrator rights: exactly the
    /// kinds in the elevated helper's allowlist
    /// ([`ELEVATED_KINDS`](crate::elevated::allowlist::ELEVATED_KINDS)).
    pub const ADMIN_CAPABLE: &[&str] = &[
        STARTUP_SET,
        SERVICE_CONTROL,
        SERVICE_START_TYPE,
        CLEAN,
        DEBLOAT_APPLY,
        RESTORE_POINT,
    ];
}

/// What the app owns that the change tools use: its data folder, which
/// holds the quarantine (`quarantine/`), the debloat backups
/// (`debloat-backups.json`) and the service backups
/// (`service-backups.json`), the same files the app's pages use.
///
/// The app passes its data folder; the elevated helper builds the same env
/// from the same folder (`settings::saved_data_dir`), so a step and its undo
/// use the same backups wherever they run.
///
/// The app also gives it the power plan pinned on its Power page
/// ([`with_power_pin`](Self::with_power_pin)), read the way its watchdog
/// reads it: while a plan is pinned, `system_power_plan_set` refuses (the
/// watchdog would switch the plan back). The helper has no pin; power plan
/// steps never run there.
#[derive(Clone)]
pub struct SystemChangeEnv {
    /// The app's data folder.
    pub data_dir: PathBuf,
    /// Reads the pinned power plan, if any.
    power_pin: Option<PowerPin>,
}

/// Reads the power plan the app keeps pinned (`None`: no pin).
pub type PowerPin = Arc<dyn Fn() -> Option<String> + Send + Sync>;

impl std::fmt::Debug for SystemChangeEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SystemChangeEnv")
            .field("data_dir", &self.data_dir)
            .field("power_pin", &self.power_pin.is_some())
            .finish()
    }
}

impl SystemChangeEnv {
    /// The env over the data folder `data_dir`, without a power plan pin.
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
            power_pin: None,
        }
    }

    /// The same env, reading the app's pinned power plan with `pin`.
    pub fn with_power_pin(mut self, pin: PowerPin) -> Self {
        self.power_pin = Some(pin);
        self
    }

    /// The pinned power plan's GUID, if a plan is pinned in the app.
    pub fn pinned_power_plan(&self) -> Option<String> {
        self.power_pin.as_ref().and_then(|pin| pin())
    }

    /// The cleaner's quarantine (`<data>/quarantine`), as the Cleaner page uses it.
    pub fn quarantine_dir(&self) -> PathBuf {
        self.data_dir.join("quarantine")
    }

    /// Where `DebloatBackups` keeps `debloat-backups.json` (the data folder).
    pub fn debloat_backups_dir(&self) -> PathBuf {
        self.data_dir.clone()
    }

    /// The service backups file (`<data>/service-backups.json`).
    pub fn service_backups_file(&self) -> PathBuf {
        self.data_dir.join(core_process::service_backups::FILE_NAME)
    }

    /// Refuses when the data folder is not an absolute path or any folder
    /// on the way to it is a link or junction. Steps that write backups or
    /// quarantine files check this first: the elevated helper writes there
    /// as administrator, and a junction could send those writes elsewhere.
    pub fn check_data_dir(&self) -> Result<(), ToolError> {
        let refuse = |why: String| {
            Err(ToolError::Failed(format!(
                "The app's data folder {} {why}, so nothing was changed.",
                self.data_dir.display()
            )))
        };
        if !self.data_dir.is_absolute() {
            return refuse("is not a full path".into());
        }
        for folder in self.data_dir.ancestors() {
            match std::fs::symlink_metadata(folder) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    return refuse(format!("passes through a link ({})", folder.display()));
                }
                _ => {}
            }
        }
        Ok(())
    }
}

/// The Windows calls the change tools make, behind a trait so tests can
/// fake them. The read methods are the listing functions of the app's
/// pages; the others change the system and are called only by the step
/// handlers of an approved plan.
pub trait SystemActions: Send + Sync {
    // -- Startup ------------------------------------------------------------

    /// Startup entries (`StartupManager::list`).
    fn startup_entries(&self) -> Result<Vec<StartupEntry>, String>;
    /// `StartupManager::set_enabled`.
    fn startup_set_enabled(&self, id: &str, enabled: bool) -> Result<(), String>;

    // -- Services -----------------------------------------------------------

    /// Windows services (`services::list`).
    fn services(&self) -> Result<Vec<ServiceInfo>, String>;
    /// The start type of one service (`services::read_start_type`).
    fn service_start_type(&self, name: &str) -> Result<StartType, String>;
    /// `services::control`.
    fn service_control(&self, name: &str, action: ServiceAction) -> Result<(), String>;
    /// `services::set_start_type`.
    fn service_set_start_type(&self, name: &str, start: StartType) -> Result<(), String>;

    // -- Cleaner ------------------------------------------------------------

    /// The cleaner's dry run for `target` as of `now_ms`
    /// (`core_cleaner::plan`): files older than an hour before `now_ms`.
    fn clean_plan(&self, target: CleanTarget, now_ms: i64) -> CleanPlan;
    /// The folders the cleaner may clean for `target` (`paths::roots_for`).
    fn clean_roots(&self, target: CleanTarget) -> Vec<PathBuf>;
    /// Moves the plan's files into the quarantine at `quarantine`
    /// (`core_cleaner::execute`).
    fn clean_execute(&self, plan: &CleanPlan, quarantine: &Path, now_ms: i64) -> CleanReport;
    /// The quarantined files (`Quarantine::list`).
    fn quarantine_entries(&self, quarantine: &Path) -> Vec<QuarantineEntry>;
    /// `Quarantine::restore`.
    fn quarantine_restore(&self, quarantine: &Path, id: &str) -> Result<QuarantineEntry, String>;

    // -- Debloat ------------------------------------------------------------

    /// The debloat catalog.
    fn debloat_catalog(&self) -> Vec<DebloatItem>;
    /// Ids of catalog tweaks in effect on this PC (`core_debloat::in_effect`).
    fn debloat_in_effect(&self) -> Vec<String>;
    /// Installed Appx package names, or `None` when they can't be listed.
    fn installed_apps(&self) -> Option<Vec<String>>;
    /// Applies one catalog item with the backups in `backups_dir`
    /// (`build_plan` + `apply`).
    fn debloat_apply(
        &self,
        item_id: &str,
        backups_dir: &Path,
        now_ms: i64,
    ) -> Result<DebloatReceipt, String>;
    /// Reverts one item from the backups in `backups_dir`, only when every
    /// backup is one the catalog makes (`DebloatBackups::revert_known`).
    /// `Ok(false)` when nothing was saved for it.
    fn debloat_revert(&self, item_id: &str, backups_dir: &Path) -> Result<bool, String>;

    // -- Power plans and restore points --------------------------------------

    /// The power plans, with the active one marked (`power_plans::list`).
    fn power_plans(&self) -> Vec<PowerPlan>;
    /// `power_plans::set_active`.
    fn power_plan_set_active(&self, guid: &str) -> Result<(), String>;
    /// `restore_point::create`.
    fn restore_point_create(&self, description: &str) -> Result<(), String>;
}

/// The real system: the same crate functions the app's pages call.
#[derive(Debug, Clone, Copy, Default)]
pub struct LiveActions;

impl SystemActions for LiveActions {
    fn startup_entries(&self) -> Result<Vec<StartupEntry>, String> {
        core_system::StartupManager::new()
            .list()
            .map_err(|error| format!("Could not list the startup entries: {error}"))
    }

    fn startup_set_enabled(&self, id: &str, enabled: bool) -> Result<(), String> {
        core_system::StartupManager::new()
            .set_enabled(id, enabled)
            .map_err(|error| error.to_string())
    }

    fn services(&self) -> Result<Vec<ServiceInfo>, String> {
        core_process::services::list()
    }

    fn service_start_type(&self, name: &str) -> Result<StartType, String> {
        core_process::services::read_start_type(name)
    }

    fn service_control(&self, name: &str, action: ServiceAction) -> Result<(), String> {
        core_process::services::control(name, action)
    }

    fn service_set_start_type(&self, name: &str, start: StartType) -> Result<(), String> {
        core_process::services::set_start_type(name, start)
    }

    fn clean_plan(&self, target: CleanTarget, now_ms: i64) -> CleanPlan {
        core_cleaner::plan(&core_cleaner::ProcessEnv, target, now_ms)
    }

    fn clean_roots(&self, target: CleanTarget) -> Vec<PathBuf> {
        core_cleaner::paths::roots_for(&core_cleaner::ProcessEnv, target)
    }

    fn clean_execute(&self, plan: &CleanPlan, quarantine: &Path, now_ms: i64) -> CleanReport {
        let quarantine = core_cleaner::quarantine::Quarantine::new(quarantine);
        core_cleaner::execute(plan, &quarantine, now_ms)
    }

    fn quarantine_entries(&self, quarantine: &Path) -> Vec<QuarantineEntry> {
        core_cleaner::quarantine::Quarantine::new(quarantine).list()
    }

    fn quarantine_restore(&self, quarantine: &Path, id: &str) -> Result<QuarantineEntry, String> {
        core_cleaner::quarantine::Quarantine::new(quarantine)
            .restore(id)
            .map_err(|error| error.to_string())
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

    fn debloat_apply(
        &self,
        item_id: &str,
        backups_dir: &Path,
        now_ms: i64,
    ) -> Result<DebloatReceipt, String> {
        let plan = core_debloat::build_plan(&[item_id.to_owned()], now_ms)
            .map_err(|error| error.to_string())?;
        let backups = core_debloat::DebloatBackups::open(backups_dir);
        let report =
            core_debloat::apply(&plan, &backups, now_ms).map_err(|error| error.to_string())?;
        report
            .receipts
            .into_iter()
            .next()
            .ok_or_else(|| format!("Nothing was applied for {item_id}."))
    }

    fn debloat_revert(&self, item_id: &str, backups_dir: &Path) -> Result<bool, String> {
        core_debloat::DebloatBackups::open(backups_dir)
            .revert_known(item_id)
            .map_err(|error| error.to_string())
    }

    fn power_plans(&self) -> Vec<PowerPlan> {
        core_system::power_plans::list()
    }

    fn power_plan_set_active(&self, guid: &str) -> Result<(), String> {
        core_system::power_plans::set_active(guid)
    }

    fn restore_point_create(&self, description: &str) -> Result<(), String> {
        core_system::restore_point::create(description)
    }
}

/// Registers the six system change tools and their step handlers over the
/// real system, with the app's data folder in `env`.
pub fn register_changes(
    registry: &mut ToolRegistry,
    env: SystemChangeEnv,
) -> Result<(), RegistryError> {
    register_changes_with(registry, env, Arc::new(LiveActions))
}

/// Registers the change tools over `actions` (a fake in tests).
pub fn register_changes_with(
    registry: &mut ToolRegistry,
    env: SystemChangeEnv,
    actions: Arc<dyn SystemActions>,
) -> Result<(), RegistryError> {
    let env = Arc::new(env);
    registry.register_tool(Arc::new(StartupSetTool::new(actions.clone())))?;
    registry.register_tool(Arc::new(ServiceSetTool::new(actions.clone())))?;
    registry.register_tool(Arc::new(CleanTool::new(actions.clone())))?;
    registry.register_tool(Arc::new(DebloatApplyTool::new(actions.clone())))?;
    registry.register_tool(Arc::new(PowerPlanTool::new(actions.clone(), env.clone())))?;
    registry.register_tool(Arc::new(RestorePointTool::new()))?;
    registry.register_step(Arc::new(StartupSetHandler::new(actions.clone())))?;
    registry.register_step(Arc::new(ServiceStartTypeHandler::new(
        actions.clone(),
        env.clone(),
    )))?;
    registry.register_step(Arc::new(ServiceControlHandler::new(actions.clone())))?;
    registry.register_step(Arc::new(CleanHandler::new(actions.clone(), env.clone())))?;
    registry.register_step(Arc::new(DebloatApplyHandler::new(
        actions.clone(),
        env.clone(),
    )))?;
    registry.register_step(Arc::new(PowerPlanHandler::new(actions.clone(), env)))?;
    registry.register_step(Arc::new(RestorePointHandler::new(actions)))?;
    Ok(())
}

// -- Shared helpers -----------------------------------------------------------

/// The spec of a change tool: Change tier, no network.
fn change_spec(
    name: &str,
    title: &str,
    description: &str,
    needs_admin: bool,
    schema: serde_json::Value,
) -> ToolSpec {
    ToolSpec {
        name: name.to_owned(),
        title: title.to_owned(),
        description: description.to_owned(),
        input_schema: schema,
        tier: Tier::Change,
        needs_admin,
        network: false,
    }
}

/// A step being planned, before it is numbered.
struct Planned {
    kind: &'static str,
    params: serde_json::Value,
    describe: String,
    admin: bool,
    undoable: bool,
}

impl Planned {
    fn new(
        kind: &'static str,
        params: impl serde::Serialize,
        describe: String,
        admin: bool,
        undoable: bool,
    ) -> Result<Self, ToolError> {
        Ok(Self {
            kind,
            params: serde_json::to_value(params)
                .map_err(|error| ToolError::Failed(format!("Could not plan the step: {error}")))?,
            describe,
            admin,
            undoable,
        })
    }
}

/// The risk of a system step: high when it needs administrator rights or
/// can't be undone (the approval dialog marks it red), else medium.
fn step_risk(admin: bool, undoable: bool) -> Risk {
    if admin || !undoable {
        Risk::High
    } else {
        Risk::Medium
    }
}

/// The plan of `steps`, or `nothing` as a "nothing to do" answer (ADR-005a).
fn finish(
    summary: String,
    steps: Vec<Planned>,
    nothing: String,
    data: serde_json::Value,
) -> Result<ToolOutcome, ToolError> {
    if steps.is_empty() {
        return Ok(ToolOutcome::Done(crate::tool::ToolResult {
            summary: nothing,
            data,
        }));
    }
    let needs_admin = steps.iter().any(|step| step.admin);
    let steps: Vec<Step> = steps
        .into_iter()
        .enumerate()
        .map(|(index, planned)| Step {
            index: u32::try_from(index).unwrap_or(u32::MAX),
            kind: planned.kind.to_owned(),
            params: planned.params,
            describe: planned.describe,
            risk: step_risk(planned.admin, planned.undoable),
            undoable: planned.undoable,
        })
        .collect();
    let undoable = Undoable::from_steps(&steps);
    Ok(ToolOutcome::Plan(PlanDraft {
        summary,
        steps,
        fingerprints: Vec::new(),
        needs_admin,
        undoable,
    }))
}

/// A step's typed parameters.
fn params<T: DeserializeOwned>(step: &Step) -> Result<T, ToolError> {
    serde_json::from_value(step.params.clone()).map_err(|error| {
        ToolError::InvalidArgs(format!(
            "step {} has invalid parameters: {error}",
            step.index.saturating_add(1)
        ))
    })
}

/// A journal record's typed data.
fn journal<T: DeserializeOwned>(value: &serde_json::Value) -> Result<T, ToolError> {
    serde_json::from_value(value.clone())
        .map_err(|error| ToolError::Failed(format!("The undo record is not valid: {error}.")))
}

/// Encodes a journal record.
fn record(value: impl serde::Serialize) -> Result<serde_json::Value, ToolError> {
    serde_json::to_value(value)
        .map_err(|error| ToolError::Failed(format!("Could not record the step: {error}")))
}

/// "This changed since you approved it: <what>" (ADR-004).
fn changed(what: impl std::fmt::Display) -> ToolError {
    ToolError::Failed(format!("This changed since you approved it: {what}"))
}

/// The current time in milliseconds since the Unix epoch.
fn now_ms() -> i64 {
    core_cleaner::now_ms()
}

#[cfg(test)]
mod tests {
    use super::fake::{Fake, ctx, registry};
    use super::*;
    use crate::elevated::allowlist::ELEVATED_KINDS;

    #[test]
    fn registers_six_change_tools_and_seven_step_kinds() {
        let (registry, _fake, _dir) = registry(Fake::default());
        let mut names: Vec<String> = registry.specs().into_iter().map(|s| s.name).collect();
        names.sort();
        assert_eq!(
            names,
            [
                "system_clean",
                "system_debloat_apply",
                "system_power_plan_set",
                "system_restore_point",
                "system_service_set",
                "system_startup_set",
            ]
        );
        for spec in registry.specs() {
            assert_eq!(spec.tier, Tier::Change, "{}", spec.name);
            assert!(!spec.network, "{}", spec.name);
            assert_eq!(spec.input_schema["additionalProperties"], false);
            assert_eq!(
                spec.needs_admin,
                spec.name != "system_power_plan_set",
                "{}",
                spec.name
            );
        }
        assert_eq!(
            registry.step_handlers().kinds(),
            [
                kinds::CLEAN,
                kinds::DEBLOAT_APPLY,
                kinds::POWER_PLAN_SET,
                kinds::RESTORE_POINT,
                kinds::SERVICE_CONTROL,
                kinds::SERVICE_START_TYPE,
                kinds::STARTUP_SET,
            ]
        );
    }

    #[test]
    fn the_admin_capable_kinds_are_exactly_the_elevated_allowlist() {
        let mut ours: Vec<&str> = kinds::ADMIN_CAPABLE.to_vec();
        ours.sort_unstable();
        let mut allowed: Vec<&str> = ELEVATED_KINDS.to_vec();
        allowed.sort_unstable();
        assert_eq!(ours, allowed);
        assert!(!ELEVATED_KINDS.contains(&kinds::POWER_PLAN_SET));
    }

    #[test]
    fn unknown_arguments_are_refused_by_every_tool() {
        let (registry, fake, _dir) = registry(Fake::default());
        for spec in registry.specs() {
            let error = registry
                .call(&spec.name, &ctx(), serde_json::json!({ "bogus": 1 }))
                .unwrap_err();
            assert!(error.to_string().contains("\"bogus\""), "{error}");
        }
        assert!(fake.changes().is_empty());
    }

    #[test]
    fn the_data_dir_check_refuses_relative_paths() {
        assert!(
            SystemChangeEnv::new("relative\\data")
                .check_data_dir()
                .is_err()
        );
        let env = SystemChangeEnv::new(std::env::temp_dir());
        assert!(env.check_data_dir().is_ok());
        assert_eq!(
            env.quarantine_dir(),
            std::env::temp_dir().join("quarantine")
        );
        assert_eq!(
            env.service_backups_file(),
            std::env::temp_dir().join("service-backups.json")
        );
        assert_eq!(env.debloat_backups_dir(), std::env::temp_dir());
    }
}
