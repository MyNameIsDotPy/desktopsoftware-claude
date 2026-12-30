// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! `system_startup_set` and its step `system.startup_set`: enable or
//! disable one startup entry, as the Startup page does
//! (`StartupManager::set_enabled`; disabling keeps the entry recoverable).
//! Machine-wide (HKLM) entries need administrator rights and run in the
//! elevated helper; the user's own entries run in the app.

use std::sync::Arc;

use core_model::{StartupEntry, StartupLocation};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::super::args::Args;
use super::{Planned, SystemActions, change_spec, changed, finish, journal, kinds, params, record};
use crate::error::ToolError;
use crate::plan::Step;
use crate::step::StepHandler;
use crate::tool::{Tool, ToolCtx, ToolOutcome, ToolSpec};

/// Longest entry id accepted.
const MAX_ID: usize = 600;

/// Whether changing `entry` needs administrator rights: machine-wide entries.
fn entry_needs_admin(entry: &StartupEntry) -> bool {
    entry.requires_admin || entry.location == StartupLocation::MachineRun
}

/// Whether `entry` is a RunOnce entry, which Windows runs once and which
/// the app never switches.
fn is_run_once(entry: &StartupEntry) -> bool {
    entry.id.contains(":RunOnce:") || entry.name.starts_with("RunOnce:")
}

fn on_off(enabled: bool) -> &'static str {
    if enabled { "enabled" } else { "disabled" }
}

/// `system_startup_set`.
pub struct StartupSetTool {
    spec: ToolSpec,
    actions: Arc<dyn SystemActions>,
}

impl StartupSetTool {
    /// The tool over `actions`.
    pub fn new(actions: Arc<dyn SystemActions>) -> Self {
        Self {
            spec: change_spec(
                "system_startup_set",
                "Enable or disable a startup program",
                "Proposes to enable or disable one program that starts with Windows (an id from \
                 `system_startup_list`). Disabling keeps the entry, so it can be enabled again; \
                 the change is undoable. Machine-wide entries need administrator rights (one \
                 Windows prompt when the user allows the plan). Nothing changes until the user \
                 allows the plan.",
                true,
                json!({
                    "type": "object",
                    "properties": {
                        "id": {
                            "type": "string",
                            "minLength": 1,
                            "maxLength": MAX_ID,
                            "description": "The entry's id from system_startup_list."
                        },
                        "enabled": {
                            "type": "boolean",
                            "description": "true to enable, false to disable."
                        }
                    },
                    "required": ["id", "enabled"],
                    "additionalProperties": false
                }),
            ),
            actions,
        }
    }
}

/// The "before" state of an entry, as seen at planning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Before {
    enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartupParams {
    id: String,
    name: String,
    location: StartupLocation,
    /// Machine-wide: runs in the elevated helper.
    admin: bool,
    /// The state to set.
    enabled: bool,
    before: Before,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartupJournal {
    id: String,
    before: bool,
    after: bool,
}

impl Tool for StartupSetTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn call(&self, ctx: &ToolCtx, args: serde_json::Value) -> Result<ToolOutcome, ToolError> {
        let parsed = Args::parse(args, &["id", "enabled"])?;
        let id = parsed
            .text("id", MAX_ID)?
            .ok_or_else(|| ToolError::InvalidArgs("\"id\" is required.".into()))?;
        if !parsed.has("enabled") {
            return Err(ToolError::InvalidArgs("\"enabled\" is required.".into()));
        }
        let enabled = parsed.flag("enabled", false)?;
        ctx.check_cancelled()?;
        let entries = self.actions.startup_entries().map_err(ToolError::Failed)?;
        let entry = entries.iter().find(|e| e.id == id).ok_or_else(|| {
            ToolError::InvalidArgs(format!(
                "No startup entry has the id \"{id}\"; system_startup_list gives the ids."
            ))
        })?;
        if is_run_once(entry) {
            return Err(ToolError::Failed(format!(
                "\"{}\" runs once at the next sign-in; it can't be enabled or disabled.",
                entry.name
            )));
        }
        let data = json!({ "id": entry.id, "enabled": entry.enabled });
        if entry.enabled == enabled {
            return finish(
                String::new(),
                Vec::new(),
                format!(
                    "The startup entry \"{}\" is already {}; nothing to change.",
                    entry.name,
                    on_off(enabled)
                ),
                data,
            );
        }
        let admin = entry_needs_admin(entry);
        let verb = if enabled { "Enable" } else { "Disable" };
        let mut describe = format!("{verb} the startup entry \"{}\"", entry.name);
        if admin {
            describe.push_str(" (machine-wide; needs administrator rights)");
        }
        let step = Planned::new(
            kinds::STARTUP_SET,
            StartupParams {
                id: entry.id.clone(),
                name: entry.name.clone(),
                location: entry.location,
                admin,
                enabled,
                before: Before {
                    enabled: entry.enabled,
                },
            },
            describe.clone(),
            admin,
            true,
        )?;
        finish(describe, vec![step], String::new(), data)
    }
}

/// Runs `system.startup_set` steps.
pub struct StartupSetHandler {
    actions: Arc<dyn SystemActions>,
}

impl StartupSetHandler {
    /// The handler over `actions`.
    pub fn new(actions: Arc<dyn SystemActions>) -> Self {
        Self { actions }
    }

    fn live(&self, id: &str) -> Result<Option<StartupEntry>, ToolError> {
        Ok(self
            .actions
            .startup_entries()
            .map_err(ToolError::Failed)?
            .into_iter()
            .find(|e| e.id == id))
    }
}

impl StepHandler for StartupSetHandler {
    fn kind(&self) -> &'static str {
        kinds::STARTUP_SET
    }

    fn needs_admin(&self, step: &Step) -> bool {
        // Decided at planning from where the entry lives; `run` checks the
        // entry is still there.
        params::<StartupParams>(step).is_ok_and(|p| p.admin)
    }

    fn run(&self, ctx: &ToolCtx, step: &Step) -> Result<serde_json::Value, ToolError> {
        ctx.check_cancelled()?;
        let p: StartupParams = params(step)?;
        let Some(entry) = self.live(&p.id)? else {
            return Err(changed(format!("the startup entry \"{}\" is gone", p.name)));
        };
        if is_run_once(&entry)
            || entry.location != p.location
            || entry_needs_admin(&entry) != p.admin
        {
            return Err(changed(format!(
                "the startup entry \"{}\" is registered elsewhere now",
                p.name
            )));
        }
        if entry.enabled != p.before.enabled {
            return Err(changed(format!(
                "the startup entry \"{}\" is {} now",
                p.name,
                on_off(entry.enabled)
            )));
        }
        self.actions
            .startup_set_enabled(&p.id, p.enabled)
            .map_err(ToolError::Failed)?;
        record(StartupJournal {
            id: p.id,
            before: p.before.enabled,
            after: p.enabled,
        })
    }

    fn undo(&self, ctx: &ToolCtx, step: &Step, data: &serde_json::Value) -> Result<(), ToolError> {
        ctx.check_cancelled()?;
        let p: StartupParams = params(step)?;
        let j: StartupJournal = journal(data)?;
        if j.id != p.id {
            return Err(ToolError::Failed(
                "The undo record belongs to another startup entry.".into(),
            ));
        }
        let Some(entry) = self.live(&j.id)? else {
            return Err(ToolError::Failed(format!(
                "The startup entry \"{}\" is no longer there, so nothing was undone.",
                p.name
            )));
        };
        if entry.enabled != j.after {
            return Err(ToolError::Failed(format!(
                "The startup entry \"{}\" was changed since this step ran (it is {} now), so it was left as it is.",
                p.name,
                on_off(entry.enabled)
            )));
        }
        self.actions
            .startup_set_enabled(&j.id, j.before)
            .map_err(ToolError::Failed)
    }
}

#[cfg(test)]
mod tests {
    use super::super::fake::{Fake, needs_admin, nothing, plan, registry, run, undo};
    use super::*;
    use crate::plan::Undoable;
    use crate::tool::Risk;

    #[test]
    fn planning_changes_nothing_and_describes_the_step() {
        let (registry, fake, _dir) = registry(Fake::default());
        let draft = plan(
            &registry,
            "system_startup_set",
            json!({ "id": "hkcu-run:Spotify", "enabled": false }),
        );
        assert!(fake.changes().is_empty());
        assert_eq!(draft.steps.len(), 1);
        let step = &draft.steps[0];
        assert_eq!(step.kind, "system.startup_set");
        assert_eq!(step.describe, "Disable the startup entry \"Spotify\"");
        assert_eq!(step.params["before"]["enabled"], true);
        assert!(step.undoable);
        assert_eq!(step.risk, Risk::Medium);
        assert!(!draft.needs_admin);
        assert_eq!(draft.undoable, Undoable::Yes);
        assert!(!needs_admin(&registry, step));
    }

    #[test]
    fn machine_entries_need_admin_and_user_entries_do_not() {
        let (registry, fake, _dir) = registry(Fake::default());
        let draft = plan(
            &registry,
            "system_startup_set",
            json!({ "id": "hklm-run:Vendor", "enabled": false }),
        );
        assert!(draft.needs_admin);
        assert!(needs_admin(&registry, &draft.steps[0]));
        assert_eq!(draft.steps[0].risk, Risk::High);
        assert!(draft.steps[0].describe.contains("administrator"));
        let draft = plan(
            &registry,
            "system_startup_set",
            json!({ "id": "startup-folder:Notes.lnk", "enabled": true }),
        );
        assert!(!draft.needs_admin);
        assert!(!needs_admin(&registry, &draft.steps[0]));
        assert_eq!(
            draft.steps[0].describe,
            "Enable the startup entry \"Notes.lnk\""
        );
        assert!(fake.changes().is_empty());
    }

    #[test]
    fn run_and_undo_switch_the_entry_back() {
        let (registry, fake, _dir) = registry(Fake::default());
        let draft = plan(
            &registry,
            "system_startup_set",
            json!({ "id": "hkcu-run:Spotify", "enabled": false }),
        );
        let step = &draft.steps[0];
        let data = run(&registry, step).unwrap();
        assert_eq!(data["before"], true);
        assert_eq!(data["after"], false);
        undo(&registry, step, &data).unwrap();
        assert_eq!(
            fake.changes(),
            [
                "startup hkcu-run:Spotify enabled=false",
                "startup hkcu-run:Spotify enabled=true"
            ]
        );
    }

    #[test]
    fn a_change_since_approval_is_refused() {
        let (registry, fake, _dir) = registry(Fake::default());
        let draft = plan(
            &registry,
            "system_startup_set",
            json!({ "id": "hkcu-run:Spotify", "enabled": false }),
        );
        // Someone disabled it in the meantime.
        fake.set_entry_enabled("hkcu-run:Spotify", false);
        let error = run(&registry, &draft.steps[0]).unwrap_err().to_string();
        assert!(
            error.starts_with("This changed since you approved it"),
            "{error}"
        );
        // Gone altogether.
        fake.startup
            .lock()
            .unwrap()
            .retain(|e| e.id != "hkcu-run:Spotify");
        let error = run(&registry, &draft.steps[0]).unwrap_err().to_string();
        assert!(error.contains("is gone"), "{error}");
        assert!(fake.changes().is_empty());
    }

    #[test]
    fn undo_refuses_when_the_entry_changed_after_the_step() {
        let (registry, fake, _dir) = registry(Fake::default());
        let draft = plan(
            &registry,
            "system_startup_set",
            json!({ "id": "hkcu-run:Spotify", "enabled": false }),
        );
        let data = run(&registry, &draft.steps[0]).unwrap();
        fake.set_entry_enabled("hkcu-run:Spotify", true);
        let error = undo(&registry, &draft.steps[0], &data).unwrap_err();
        assert!(error.to_string().contains("left as it is"), "{error}");
        assert_eq!(fake.changes().len(), 1);
    }

    #[test]
    fn nothing_to_do_unknown_and_run_once_entries() {
        let (registry, fake, _dir) = registry(Fake::default());
        let summary = nothing(
            &registry,
            "system_startup_set",
            json!({ "id": "hkcu-run:Spotify", "enabled": true }),
        );
        assert!(summary.contains("already enabled"), "{summary}");
        let error = registry
            .call(
                "system_startup_set",
                &super::super::fake::ctx(),
                json!({ "id": "hkcu-run:Nope", "enabled": true }),
            )
            .unwrap_err();
        assert!(error.to_string().contains("system_startup_list"), "{error}");
        let error = registry
            .call(
                "system_startup_set",
                &super::super::fake::ctx(),
                json!({ "id": "hkcu-run:RunOnce:Setup", "enabled": false }),
            )
            .unwrap_err();
        assert!(error.to_string().contains("runs once"), "{error}");
        let error = registry
            .call(
                "system_startup_set",
                &super::super::fake::ctx(),
                json!({ "id": "hkcu-run:Spotify" }),
            )
            .unwrap_err();
        assert!(
            error.to_string().contains("\"enabled\" is required"),
            "{error}"
        );
        assert!(fake.changes().is_empty());
    }
}
