// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! `system_service_set` and its steps `system.service_start_type` and
//! `system.service_control`: change a service's start type and start, stop
//! or restart it, as the Services page does. Services always need
//! administrator rights. Protected services (the ones Windows needs to run
//! safely, `core_process::services::is_protected`) are refused outright.
//!
//! Before a start type changes, its original goes into the app's own
//! `service-backups.json` ([`ServiceBackups`]), with the same rules as the
//! Services page, so its "Revert" knows about agent changes too.

use std::sync::Arc;

use core_process::service_backups::ServiceBackups;
use core_process::services::{ServiceAction, ServiceInfo, ServiceState, StartType, is_protected};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::super::args::Args;
use super::{
    Planned, SystemActions, SystemChangeEnv, change_spec, changed, finish, journal, kinds, params,
    record,
};
use crate::error::ToolError;
use crate::plan::Step;
use crate::step::StepHandler;
use crate::tool::{Tool, ToolCtx, ToolOutcome, ToolSpec};

/// Longest service name accepted (Windows allows 256).
const MAX_NAME: usize = 256;

const ACTIONS: &[&str] = &["start", "stop", "restart"];
const START_TYPES: &[&str] = &["automatic", "manual", "disabled"];

fn refuse_protected(name: &str) -> ToolError {
    ToolError::Failed(format!(
        "{name} is protected: Windows needs it to run safely, so agents never change it."
    ))
}

fn state_text(state: ServiceState) -> &'static str {
    match state {
        ServiceState::Running => "running",
        ServiceState::Stopped => "stopped",
        ServiceState::StartPending => "starting",
        ServiceState::StopPending => "stopping",
        ServiceState::Paused => "paused",
        ServiceState::Other => "in another state",
    }
}

/// "the Windows Update service"; the name is added when it says more.
fn title(service: &ServiceInfo) -> String {
    if service.display_name.is_empty() || service.display_name == service.name {
        format!("the {} service", service.name)
    } else {
        format!("the {} service", service.display_name)
    }
}

/// `system_service_set`.
pub struct ServiceSetTool {
    spec: ToolSpec,
    actions: Arc<dyn SystemActions>,
}

impl ServiceSetTool {
    /// The tool over `actions`.
    pub fn new(actions: Arc<dyn SystemActions>) -> Self {
        Self {
            spec: change_spec(
                "system_service_set",
                "Change a Windows service",
                "Proposes to change one Windows service (a name from `system_services_list`): \
                 its start type (`startType`: automatic, manual or disabled) and/or start, stop \
                 or restart it (`action`). Services need administrator rights (one Windows \
                 prompt when the user allows the plan). The original start type is saved in the \
                 app's service backups; starting and stopping and the start type can be undone, \
                 a restart can't. Services Windows needs to run safely are refused. Nothing \
                 changes until the user allows the plan.",
                true,
                json!({
                    "type": "object",
                    "properties": {
                        "name": {
                            "type": "string",
                            "minLength": 1,
                            "maxLength": MAX_NAME,
                            "description": "The service's name (not its display name) from system_services_list."
                        },
                        "action": {
                            "type": "string",
                            "enum": ACTIONS,
                            "description": "Start, stop or restart the service."
                        },
                        "startType": {
                            "type": "string",
                            "enum": START_TYPES,
                            "description": "The start type to set."
                        }
                    },
                    "required": ["name"],
                    "additionalProperties": false
                }),
            ),
            actions,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartTypeBefore {
    start_type: StartType,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartTypeParams {
    name: String,
    display_name: String,
    start_type: StartType,
    before: StartTypeBefore,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartTypeJournal {
    name: String,
    /// The start type before the step.
    original: StartType,
    /// The start type the step set.
    after: StartType,
    /// Whether the step added the entry in `service-backups.json`.
    backup_added: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ControlBefore {
    state: ServiceState,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ControlParams {
    name: String,
    display_name: String,
    action: ServiceAction,
    before: ControlBefore,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ControlJournal {
    name: String,
    action: ServiceAction,
    before: ServiceState,
}

fn parse_action(text: &str) -> ServiceAction {
    match text {
        "start" => ServiceAction::Start,
        "stop" => ServiceAction::Stop,
        _ => ServiceAction::Restart,
    }
}

fn parse_start_type(text: &str) -> StartType {
    match text {
        "automatic" => StartType::Automatic,
        "manual" => StartType::Manual,
        _ => StartType::Disabled,
    }
}

impl Tool for ServiceSetTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn call(&self, ctx: &ToolCtx, args: serde_json::Value) -> Result<ToolOutcome, ToolError> {
        let parsed = Args::parse(args, &["name", "action", "startType"])?;
        let name = parsed
            .text("name", MAX_NAME)?
            .ok_or_else(|| ToolError::InvalidArgs("\"name\" is required.".into()))?;
        let action = parsed
            .has("action")
            .then(|| parsed.choice("action", ACTIONS, "start"))
            .transpose()?
            .map(parse_action);
        let start_type = parsed
            .has("startType")
            .then(|| parsed.choice("startType", START_TYPES, "manual"))
            .transpose()?
            .map(parse_start_type);
        if action.is_none() && start_type.is_none() {
            return Err(ToolError::InvalidArgs(
                "Give an \"action\", a \"startType\" or both.".into(),
            ));
        }
        ctx.check_cancelled()?;
        let services = self.actions.services().map_err(|error| {
            ToolError::Failed(format!("Could not list the Windows services: {error}"))
        })?;
        let service = services
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(&name))
            .ok_or_else(|| {
                ToolError::InvalidArgs(format!(
                    "No service is named \"{name}\"; system_services_list gives the names."
                ))
            })?;
        if service.protected || is_protected(&service.name) {
            return Err(refuse_protected(&service.name));
        }
        let what = title(service);
        let mut steps = Vec::new();
        let mut notes: Vec<String> = Vec::new();

        if let Some(target) = start_type {
            if matches!(service.start_type, StartType::Boot | StartType::System) {
                return Err(ToolError::Failed(format!(
                    "{what} is a driver (start type {}); its start type is never changed here.",
                    service.start_type.label()
                )));
            }
            if service.start_type == target {
                notes.push(format!("{what} is already {}", target.label()));
            } else {
                steps.push(Planned::new(
                    kinds::SERVICE_START_TYPE,
                    StartTypeParams {
                        name: service.name.clone(),
                        display_name: service.display_name.clone(),
                        start_type: target,
                        before: StartTypeBefore {
                            start_type: service.start_type,
                        },
                    },
                    format!(
                        "Set {what} to {} (now {})",
                        target.label(),
                        service.start_type.label()
                    ),
                    true,
                    true,
                )?);
            }
        }

        if let Some(action) = action {
            let state = service.state;
            if !matches!(state, ServiceState::Running | ServiceState::Stopped) {
                return Err(ToolError::Failed(format!(
                    "{what} is {} right now; try again when it has settled.",
                    state_text(state)
                )));
            }
            let disabled_after = start_type.unwrap_or(service.start_type) == StartType::Disabled;
            match (action, state) {
                (ServiceAction::Start, ServiceState::Running) => {
                    notes.push(format!("{what} is already running"));
                }
                (ServiceAction::Stop, ServiceState::Stopped) => {
                    notes.push(format!("{what} is already stopped"));
                }
                (ServiceAction::Restart, ServiceState::Stopped) => {
                    return Err(ToolError::Failed(format!(
                        "{what} is not running, so it can't be restarted; ask to start it."
                    )));
                }
                (ServiceAction::Start | ServiceAction::Restart, _) if disabled_after => {
                    return Err(ToolError::Failed(format!(
                        "{what} is disabled, so it can't start; set another start type too."
                    )));
                }
                (ServiceAction::Stop | ServiceAction::Restart, _) if !service.can_stop => {
                    return Err(ToolError::Failed(format!(
                        "Windows does not let {what} be stopped."
                    )));
                }
                _ => {
                    let (describe, undoable) = match action {
                        ServiceAction::Start => (format!("Start {what} (now stopped)"), true),
                        ServiceAction::Stop => (format!("Stop {what} (now running)"), true),
                        ServiceAction::Restart => {
                            (format!("Restart {what} (a restart can't be undone)"), false)
                        }
                    };
                    steps.push(Planned::new(
                        kinds::SERVICE_CONTROL,
                        ControlParams {
                            name: service.name.clone(),
                            display_name: service.display_name.clone(),
                            action,
                            before: ControlBefore { state },
                        },
                        describe,
                        true,
                        undoable,
                    )?);
                }
            }
        }

        let data = json!({
            "name": service.name,
            "state": service.state,
            "startType": service.start_type,
        });
        let summary = match steps.as_slice() {
            [only] => only.describe.clone(),
            _ => format!("Change {what}"),
        };
        let nothing = format!("{}; nothing to change.", notes.join(" and "));
        finish(summary, steps, upper_first(&nothing), data)
    }
}

/// The text with its first letter in upper case.
fn upper_first(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// Runs `system.service_start_type` steps.
pub struct ServiceStartTypeHandler {
    actions: Arc<dyn SystemActions>,
    env: Arc<SystemChangeEnv>,
}

impl ServiceStartTypeHandler {
    /// The handler over `actions`, with the app's data folder in `env`.
    pub fn new(actions: Arc<dyn SystemActions>, env: Arc<SystemChangeEnv>) -> Self {
        Self { actions, env }
    }

    fn backups(&self) -> ServiceBackups {
        ServiceBackups::new(self.env.service_backups_file())
    }
}

impl StepHandler for ServiceStartTypeHandler {
    fn kind(&self) -> &'static str {
        kinds::SERVICE_START_TYPE
    }

    fn needs_admin(&self, _step: &Step) -> bool {
        true
    }

    fn run(&self, ctx: &ToolCtx, step: &Step) -> Result<serde_json::Value, ToolError> {
        ctx.check_cancelled()?;
        let p: StartTypeParams = params(step)?;
        if is_protected(&p.name) {
            return Err(refuse_protected(&p.name));
        }
        if matches!(p.start_type, StartType::Boot | StartType::System) {
            return Err(ToolError::InvalidArgs(
                "Driver start types are never set here.".into(),
            ));
        }
        self.env.check_data_dir()?;
        let now = self
            .actions
            .service_start_type(&p.name)
            .map_err(|error| changed(format!("the service {} can't be read: {error}", p.name)))?;
        if now != p.before.start_type {
            return Err(changed(format!(
                "the service {} is set to {} now",
                p.name,
                now.label()
            )));
        }
        let actions = &self.actions;
        let backup_added = self
            .backups()
            .set_start_type(
                &p.name,
                p.start_type,
                |name| actions.service_start_type(name),
                |name, start| actions.service_set_start_type(name, start),
            )
            .map_err(ToolError::Failed)?;
        record(StartTypeJournal {
            name: p.name,
            original: p.before.start_type,
            after: p.start_type,
            backup_added,
        })
    }

    fn undo(&self, ctx: &ToolCtx, step: &Step, data: &serde_json::Value) -> Result<(), ToolError> {
        ctx.check_cancelled()?;
        let p: StartTypeParams = params(step)?;
        let j: StartTypeJournal = journal(data)?;
        if !j.name.eq_ignore_ascii_case(&p.name) {
            return Err(ToolError::Failed(
                "The undo record belongs to another service.".into(),
            ));
        }
        if is_protected(&j.name) || matches!(j.original, StartType::Boot | StartType::System) {
            return Err(refuse_protected(&j.name));
        }
        self.env.check_data_dir()?;
        let now = self
            .actions
            .service_start_type(&j.name)
            .map_err(ToolError::Failed)?;
        if now != j.after {
            return Err(ToolError::Failed(format!(
                "The service {} was changed since this step ran (it is {} now), so it was left as it is.",
                j.name,
                now.label()
            )));
        }
        self.actions
            .service_set_start_type(&j.name, j.original)
            .map_err(ToolError::Failed)?;
        if j.backup_added
            && let Err(error) = self.backups().forget_if(&j.name, j.original)
        {
            // The service is back as it was; only the "changed" mark stays.
            tracing::warn!(%error, "could not update the service backups after an undo");
        }
        Ok(())
    }
}

/// Runs `system.service_control` steps.
pub struct ServiceControlHandler {
    actions: Arc<dyn SystemActions>,
}

impl ServiceControlHandler {
    /// The handler over `actions`.
    pub fn new(actions: Arc<dyn SystemActions>) -> Self {
        Self { actions }
    }

    fn state(&self, name: &str) -> Result<Option<ServiceState>, ToolError> {
        Ok(self
            .actions
            .services()
            .map_err(ToolError::Failed)?
            .into_iter()
            .find(|s| s.name.eq_ignore_ascii_case(name))
            .map(|s| s.state))
    }
}

impl StepHandler for ServiceControlHandler {
    fn kind(&self) -> &'static str {
        kinds::SERVICE_CONTROL
    }

    fn needs_admin(&self, _step: &Step) -> bool {
        true
    }

    fn run(&self, ctx: &ToolCtx, step: &Step) -> Result<serde_json::Value, ToolError> {
        ctx.check_cancelled()?;
        let p: ControlParams = params(step)?;
        if is_protected(&p.name) {
            return Err(refuse_protected(&p.name));
        }
        let Some(state) = self.state(&p.name)? else {
            return Err(changed(format!("the service {} is gone", p.name)));
        };
        if state != p.before.state {
            return Err(changed(format!(
                "the service {} is {} now",
                p.name,
                state_text(state)
            )));
        }
        self.actions
            .service_control(&p.name, p.action)
            .map_err(ToolError::Failed)?;
        record(ControlJournal {
            name: p.name,
            action: p.action,
            before: state,
        })
    }

    fn undo(&self, ctx: &ToolCtx, step: &Step, data: &serde_json::Value) -> Result<(), ToolError> {
        ctx.check_cancelled()?;
        let p: ControlParams = params(step)?;
        let j: ControlJournal = journal(data)?;
        if !j.name.eq_ignore_ascii_case(&p.name) || j.action != p.action {
            return Err(ToolError::Failed(
                "The undo record belongs to another step.".into(),
            ));
        }
        if is_protected(&j.name) {
            return Err(refuse_protected(&j.name));
        }
        let (left, reverse) = match j.action {
            ServiceAction::Start => (ServiceState::Running, ServiceAction::Stop),
            ServiceAction::Stop => (ServiceState::Stopped, ServiceAction::Start),
            ServiceAction::Restart => {
                return Err(ToolError::Failed("A restart can't be undone.".into()));
            }
        };
        let Some(state) = self.state(&j.name)? else {
            return Err(ToolError::Failed(format!(
                "The service {} is no longer there, so nothing was undone.",
                j.name
            )));
        };
        if state != left {
            return Err(ToolError::Failed(format!(
                "The service {} was changed since this step ran (it is {} now), so it was left as it is.",
                j.name,
                state_text(state)
            )));
        }
        self.actions
            .service_control(&j.name, reverse)
            .map_err(ToolError::Failed)
    }
}

#[cfg(test)]
mod tests {
    use super::super::fake::{Fake, ctx, needs_admin, nothing, plan, registry, run, undo};
    use super::*;
    use crate::plan::Undoable;
    use crate::tool::Risk;

    #[test]
    fn planning_changes_nothing_and_describes_both_steps() {
        let (registry, fake, dir) = registry(Fake::default());
        let draft = plan(
            &registry,
            "system_service_set",
            json!({ "name": "wuauserv", "startType": "manual", "action": "stop" }),
        );
        assert!(fake.changes().is_empty());
        assert!(!dir.0.join("service-backups.json").exists());
        assert_eq!(draft.steps.len(), 2);
        assert_eq!(draft.steps[0].kind, "system.service_start_type");
        assert_eq!(
            draft.steps[0].describe,
            "Set the Windows Update service to Manual (now Automatic)"
        );
        assert_eq!(draft.steps[1].kind, "system.service_control");
        assert_eq!(
            draft.steps[1].describe,
            "Stop the Windows Update service (now running)"
        );
        assert!(draft.needs_admin);
        assert_eq!(draft.undoable, Undoable::Yes);
        for step in &draft.steps {
            assert!(needs_admin(&registry, step));
            assert_eq!(step.risk, Risk::High);
        }
    }

    #[test]
    fn start_type_run_saves_the_original_and_undo_restores_it() {
        let (registry, fake, dir) = registry(Fake::default());
        let draft = plan(
            &registry,
            "system_service_set",
            json!({ "name": "wuauserv", "startType": "disabled" }),
        );
        let step = &draft.steps[0];
        let data = run(&registry, step).unwrap();
        assert_eq!(fake.service_now("wuauserv").start_type, StartType::Disabled);
        assert_eq!(data["original"], "automatic");
        assert_eq!(data["backupAdded"], true);
        // The same backup the Services page uses, in the app's data folder.
        let backups = ServiceBackups::in_data_dir(&dir.0).load().unwrap();
        assert_eq!(backups.get("wuauserv"), Some(&StartType::Automatic));

        undo(&registry, step, &data).unwrap();
        assert_eq!(
            fake.service_now("wuauserv").start_type,
            StartType::Automatic
        );
        assert!(
            ServiceBackups::in_data_dir(&dir.0)
                .load()
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            fake.changes(),
            [
                "service wuauserv start=Disabled",
                "service wuauserv start=Automatic"
            ]
        );
    }

    #[test]
    fn an_earlier_backup_from_the_services_page_is_kept() {
        let (registry, fake, dir) = registry(Fake::default());
        // The page changed Spooler before: its first original was Automatic.
        let backups = ServiceBackups::in_data_dir(&dir.0);
        backups
            .set_start_type(
                "Spooler",
                StartType::Manual,
                |_| Ok(StartType::Automatic),
                |_, _| Ok(()),
            )
            .unwrap();
        let draft = plan(
            &registry,
            "system_service_set",
            json!({ "name": "spooler", "startType": "disabled" }),
        );
        let data = run(&registry, &draft.steps[0]).unwrap();
        assert_eq!(data["backupAdded"], false);
        undo(&registry, &draft.steps[0], &data).unwrap();
        assert_eq!(fake.service_now("Spooler").start_type, StartType::Manual);
        assert_eq!(
            backups.load().unwrap().get("Spooler"),
            Some(&StartType::Automatic)
        );
    }

    #[test]
    fn a_failed_start_type_change_leaves_no_backup() {
        let (registry, fake, dir) = registry(Fake::default());
        let draft = plan(
            &registry,
            "system_service_set",
            json!({ "name": "wuauserv", "startType": "manual" }),
        );
        fake.fail_next("Access is denied.");
        let error = run(&registry, &draft.steps[0]).unwrap_err();
        assert_eq!(error.to_string(), "Access is denied.");
        assert!(
            ServiceBackups::in_data_dir(&dir.0)
                .load()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn control_run_and_undo() {
        let (registry, fake, _dir) = registry(Fake::default());
        let draft = plan(
            &registry,
            "system_service_set",
            json!({ "name": "Spooler", "action": "start" }),
        );
        assert_eq!(
            draft.steps[0].describe,
            "Start the Print Spooler service (now stopped)"
        );
        let data = run(&registry, &draft.steps[0]).unwrap();
        assert_eq!(fake.service_now("Spooler").state, ServiceState::Running);
        undo(&registry, &draft.steps[0], &data).unwrap();
        assert_eq!(fake.service_now("Spooler").state, ServiceState::Stopped);
        assert_eq!(
            fake.changes(),
            ["service Spooler Start", "service Spooler Stop"]
        );
    }

    #[test]
    fn a_restart_is_not_undoable() {
        let (registry, _fake, _dir) = registry(Fake::default());
        let draft = plan(
            &registry,
            "system_service_set",
            json!({ "name": "wuauserv", "action": "restart" }),
        );
        assert!(!draft.steps[0].undoable);
        assert!(draft.steps[0].describe.contains("can't be undone"));
        assert_eq!(draft.undoable, Undoable::No);
    }

    #[test]
    fn protected_services_are_refused_at_planning_and_at_run() {
        let (registry, fake, _dir) = registry(Fake::default());
        for args in [
            json!({ "name": "RpcSs", "action": "stop" }),
            json!({ "name": "rpcss", "startType": "manual" }),
            json!({ "name": "RpcSs", "action": "start" }),
        ] {
            let error = registry
                .call("system_service_set", &ctx(), args)
                .unwrap_err()
                .to_string();
            assert!(error.contains("protected"), "{error}");
        }
        // A step for a protected service (as if planned elsewhere) is refused too.
        let step = Step {
            index: 0,
            kind: kinds::SERVICE_CONTROL.into(),
            params: json!({
                "name": "RpcSs", "displayName": "RPC", "action": "stop",
                "before": { "state": "running" }
            }),
            describe: String::new(),
            risk: Risk::High,
            undoable: true,
        };
        assert!(
            run(&registry, &step)
                .unwrap_err()
                .to_string()
                .contains("protected")
        );
        let step = Step {
            kind: kinds::SERVICE_START_TYPE.into(),
            params: json!({
                "name": "WinDefend", "displayName": "Defender", "startType": "disabled",
                "before": { "startType": "automatic" }
            }),
            ..step
        };
        assert!(
            run(&registry, &step)
                .unwrap_err()
                .to_string()
                .contains("protected")
        );
        assert!(fake.changes().is_empty());
    }

    #[test]
    fn changes_since_approval_are_refused() {
        let (registry, fake, _dir) = registry(Fake::default());
        let draft = plan(
            &registry,
            "system_service_set",
            json!({ "name": "wuauserv", "startType": "manual", "action": "stop" }),
        );
        fake.set_service("wuauserv", ServiceState::Stopped, StartType::Disabled);
        for step in &draft.steps {
            let error = run(&registry, step).unwrap_err().to_string();
            assert!(
                error.starts_with("This changed since you approved it"),
                "{error}"
            );
        }
        assert!(fake.changes().is_empty());
    }

    #[test]
    fn undo_refuses_a_service_changed_after_the_step() {
        let (registry, fake, _dir) = registry(Fake::default());
        let draft = plan(
            &registry,
            "system_service_set",
            json!({ "name": "wuauserv", "action": "stop" }),
        );
        let data = run(&registry, &draft.steps[0]).unwrap();
        fake.set_service("wuauserv", ServiceState::Running, StartType::Automatic);
        let error = undo(&registry, &draft.steps[0], &data).unwrap_err();
        assert!(error.to_string().contains("left as it is"), "{error}");
        assert_eq!(fake.changes().len(), 1);
    }

    #[test]
    fn refusals_and_nothing_to_do() {
        let (registry, fake, _dir) = registry(Fake::default());
        let summary = nothing(
            &registry,
            "system_service_set",
            json!({ "name": "wuauserv", "action": "start", "startType": "automatic" }),
        );
        assert_eq!(
            summary,
            "The Windows Update service is already Automatic and the Windows Update service is already running; nothing to change."
        );
        for (args, expected) in [
            (json!({ "name": "wuauserv" }), "Give an"),
            (
                json!({ "name": "nope", "action": "stop" }),
                "system_services_list",
            ),
            (
                json!({ "name": "Spooler", "action": "restart" }),
                "not running",
            ),
            (
                json!({ "name": "Spooler", "action": "start", "startType": "disabled" }),
                "disabled",
            ),
            (
                json!({ "name": "BootDriver", "startType": "manual" }),
                "driver",
            ),
            (
                json!({ "name": "wuauserv", "action": "pause" }),
                "must be one of",
            ),
            (
                json!({ "name": "wuauserv", "startType": "delayed" }),
                "must be one of",
            ),
        ] {
            let error = registry
                .call("system_service_set", &ctx(), args.clone())
                .unwrap_err()
                .to_string();
            assert!(error.contains(expected), "{args}: {error}");
        }
        assert!(fake.changes().is_empty());
    }
}
