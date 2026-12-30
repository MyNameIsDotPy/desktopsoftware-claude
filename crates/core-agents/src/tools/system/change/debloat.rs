// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! `system_debloat_apply` and its step `system.debloat_apply`: apply debloat
//! catalog items, as the Debloat page does (`build_plan` + `apply`, with the
//! app's own `DebloatBackups`). One step per item. Undo is
//! `DebloatBackups::revert_known(item)`, which restores only what the
//! catalog's item changes. Removing a bundled app (Appx) can't be undone:
//! the app comes back from the Store only. Items with the elevated privilege
//! run in the elevated helper.

use std::sync::Arc;

use core_model::{ChangeKind, DebloatItem, Privilege};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::super::args::Args;
use super::{
    Planned, SystemActions, SystemChangeEnv, change_spec, changed, finish, journal, kinds, now_ms,
    params, record,
};
use crate::error::ToolError;
use crate::plan::Step;
use crate::step::StepHandler;
use crate::tool::{Tool, ToolCtx, ToolOutcome, ToolSpec};

/// Most items in one plan.
const MAX_ITEMS: usize = 50;
/// Longest item id accepted.
const MAX_ID: usize = 200;

/// `system_debloat_apply`.
pub struct DebloatApplyTool {
    spec: ToolSpec,
    actions: Arc<dyn SystemActions>,
}

impl DebloatApplyTool {
    /// The tool over `actions`.
    pub fn new(actions: Arc<dyn SystemActions>) -> Self {
        Self {
            spec: change_spec(
                "system_debloat_apply",
                "Apply debloat items",
                "Proposes to apply debloat catalog items (ids from `system_debloat_state`): \
                 registry tweaks and scheduled tasks are backed up first and can be undone; \
                 removing a bundled app can't be undone (it comes back from the Store only) and \
                 is marked so. Items that change machine-wide settings need administrator \
                 rights. Items already in effect, and apps that aren't installed, are left out. \
                 Nothing changes until the user allows the plan.",
                true,
                json!({
                    "type": "object",
                    "properties": {
                        "itemIds": {
                            "type": "array",
                            "items": { "type": "string", "minLength": 1, "maxLength": MAX_ID },
                            "minItems": 1,
                            "maxItems": MAX_ITEMS,
                            "uniqueItems": true,
                            "description": "Catalog item ids from system_debloat_state."
                        }
                    },
                    "required": ["itemIds"],
                    "additionalProperties": false
                }),
            ),
            actions,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DebloatBefore {
    /// Registry/task items: in effect. Apps: installed.
    in_effect: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DebloatParams {
    item_id: String,
    name: String,
    kind: ChangeKind,
    privilege: Privilege,
    before: DebloatBefore,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DebloatJournal {
    item_id: String,
    detail: String,
}

/// The live state of `item` the step compares with: in effect for tweaks,
/// installed for apps (`None` when the apps can't be listed).
fn live_state(actions: &dyn SystemActions, item: &DebloatItem) -> Option<bool> {
    if item.kind == ChangeKind::Appx {
        let installed = actions.installed_apps()?;
        Some(core_debloat::app_installed(&item.target, &installed))
    } else {
        Some(actions.debloat_in_effect().contains(&item.id))
    }
}

impl Tool for DebloatApplyTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn call(&self, ctx: &ToolCtx, args: serde_json::Value) -> Result<ToolOutcome, ToolError> {
        let parsed = Args::parse(args, &["itemIds"])?;
        let ids = parsed
            .text_list("itemIds", MAX_ITEMS, MAX_ID)?
            .ok_or_else(|| ToolError::InvalidArgs("\"itemIds\" is required.".into()))?;
        ctx.check_cancelled()?;
        let catalog = self.actions.debloat_catalog();
        let mut items = Vec::new();
        for id in &ids {
            let item = catalog.iter().find(|i| &i.id == id).ok_or_else(|| {
                ToolError::InvalidArgs(format!(
                    "No debloat item has the id \"{id}\"; system_debloat_state gives the ids."
                ))
            })?;
            items.push(item);
        }
        let in_effect = self.actions.debloat_in_effect();
        let installed = if items.iter().any(|i| i.kind == ChangeKind::Appx) {
            Some(self.actions.installed_apps().ok_or_else(|| {
                ToolError::Failed(
                    "The installed apps can't be listed right now, so no app removal is planned."
                        .into(),
                )
            })?)
        } else {
            None
        };
        let mut steps = Vec::new();
        let mut skipped = Vec::new();
        for item in items {
            let appx = item.kind == ChangeKind::Appx;
            let state = if appx {
                installed
                    .as_deref()
                    .is_some_and(|list| core_debloat::app_installed(&item.target, list))
            } else {
                in_effect.contains(&item.id)
            };
            // An app must be installed; a tweak must not be in effect yet.
            if state != appx {
                skipped.push(json!({
                    "id": item.id,
                    "reason": if appx { "not installed" } else { "already in effect" },
                }));
                continue;
            }
            let admin = item.privilege == Privilege::Elevated;
            let mut describe = if appx {
                format!(
                    "Remove the app \"{}\" (can't be undone: it comes back from the Store only)",
                    item.name
                )
            } else {
                format!("Apply \"{}\"", item.name)
            };
            if admin {
                describe.push_str(" (needs administrator rights)");
            }
            steps.push(Planned::new(
                kinds::DEBLOAT_APPLY,
                DebloatParams {
                    item_id: item.id.clone(),
                    name: item.name.clone(),
                    kind: item.kind,
                    privilege: item.privilege,
                    before: DebloatBefore { in_effect: state },
                },
                describe,
                admin,
                !appx,
            )?);
        }
        let mut summary = match steps.as_slice() {
            [only] => only.describe.clone(),
            _ => format!("Apply {} debloat items", steps.len()),
        };
        let in_effect = skipped
            .iter()
            .filter(|s| s["reason"] == "already in effect")
            .count();
        let not_installed = skipped.len() - in_effect;
        let mut left_out = Vec::new();
        if in_effect > 0 {
            left_out.push(format!("{in_effect} already in effect"));
        }
        if not_installed > 0 {
            left_out.push(format!("{not_installed} not installed"));
        }
        if !left_out.is_empty() {
            summary.push_str(&format!("; skipped {}", left_out.join(", ")));
        }
        finish(
            summary,
            steps,
            "Every item is already in effect (or the app isn't installed); nothing to apply."
                .into(),
            json!({ "skipped": skipped }),
        )
    }
}

/// Runs `system.debloat_apply` steps.
pub struct DebloatApplyHandler {
    actions: Arc<dyn SystemActions>,
    env: Arc<SystemChangeEnv>,
}

impl DebloatApplyHandler {
    /// The handler over `actions`, with the app's data folder in `env`.
    pub fn new(actions: Arc<dyn SystemActions>, env: Arc<SystemChangeEnv>) -> Self {
        Self { actions, env }
    }

    /// The catalog item of `p`, checked against what was planned.
    fn item(&self, p: &DebloatParams) -> Result<DebloatItem, ToolError> {
        let item = self
            .actions
            .debloat_catalog()
            .into_iter()
            .find(|i| i.id == p.item_id)
            .ok_or_else(|| changed(format!("the debloat item \"{}\" is gone", p.name)))?;
        if item.kind != p.kind || item.privilege != p.privilege {
            return Err(changed(format!(
                "the debloat item \"{}\" works differently now",
                p.name
            )));
        }
        Ok(item)
    }
}

impl StepHandler for DebloatApplyHandler {
    fn kind(&self) -> &'static str {
        kinds::DEBLOAT_APPLY
    }

    fn needs_admin(&self, step: &Step) -> bool {
        params::<DebloatParams>(step).is_ok_and(|p| p.privilege == Privilege::Elevated)
    }

    fn run(&self, ctx: &ToolCtx, step: &Step) -> Result<serde_json::Value, ToolError> {
        ctx.check_cancelled()?;
        let p: DebloatParams = params(step)?;
        let item = self.item(&p)?;
        let now = live_state(self.actions.as_ref(), &item).ok_or_else(|| {
            ToolError::Failed("The installed apps can't be listed right now.".into())
        })?;
        if now != p.before.in_effect {
            return Err(changed(if item.kind == ChangeKind::Appx {
                format!("the app \"{}\" is no longer installed", p.name)
            } else {
                format!("\"{}\" is already in effect", p.name)
            }));
        }
        self.env.check_data_dir()?;
        let receipt = self
            .actions
            .debloat_apply(&p.item_id, &self.env.debloat_backups_dir(), now_ms())
            .map_err(ToolError::Failed)?;
        if !receipt.applied {
            return Err(ToolError::Failed(format!(
                "\"{}\" was not applied: {}",
                p.name, receipt.detail
            )));
        }
        record(DebloatJournal {
            item_id: p.item_id,
            detail: receipt.detail,
        })
    }

    fn undo(&self, ctx: &ToolCtx, step: &Step, data: &serde_json::Value) -> Result<(), ToolError> {
        ctx.check_cancelled()?;
        let p: DebloatParams = params(step)?;
        let j: DebloatJournal = journal(data)?;
        if j.item_id != p.item_id {
            return Err(ToolError::Failed(
                "The undo record belongs to another item.".into(),
            ));
        }
        if p.kind == ChangeKind::Appx {
            return Err(ToolError::Failed(format!(
                "A removed app can't be put back by the app; install \"{}\" from the Microsoft Store.",
                p.name
            )));
        }
        self.env.check_data_dir()?;
        let reverted = self
            .actions
            .debloat_revert(&p.item_id, &self.env.debloat_backups_dir())
            .map_err(ToolError::Failed)?;
        if !reverted {
            return Err(ToolError::Failed(format!(
                "Nothing is saved to undo \"{}\" (it was reverted already), so nothing was changed.",
                p.name
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::fake::{Fake, ctx, needs_admin, nothing, plan, registry, run, undo};
    use super::*;
    use crate::plan::Undoable;
    use crate::tool::Risk;

    #[test]
    fn planning_changes_nothing_and_marks_apps_not_undoable() {
        let (registry, fake, dir) = registry(Fake::default());
        let draft = plan(
            &registry,
            "system_debloat_apply",
            json!({ "itemIds": ["telemetry", "policy", "solitaire", "maps"] }),
        );
        assert!(fake.changes().is_empty());
        assert!(!dir.0.join("debloat-backups.json").exists());
        // "maps" is not installed, so it is left out, and the summary says so.
        assert_eq!(draft.steps.len(), 3);
        assert_eq!(
            draft.summary,
            "Apply 3 debloat items; skipped 1 not installed"
        );
        assert_eq!(draft.steps[0].describe, "Apply \"Item telemetry\"");
        assert!(!needs_admin(&registry, &draft.steps[0]));
        assert!(draft.steps[0].undoable);
        assert!(needs_admin(&registry, &draft.steps[1]));
        assert_eq!(draft.steps[1].risk, Risk::High);
        let app = &draft.steps[2];
        assert!(!app.undoable);
        assert_eq!(app.risk, Risk::High);
        assert!(app.describe.contains("can't be undone"), "{}", app.describe);
        assert!(!needs_admin(&registry, app));
        assert_eq!(draft.undoable, Undoable::Partly);
        assert!(draft.needs_admin);

        let draft = plan(
            &registry,
            "system_debloat_apply",
            json!({ "itemIds": ["solitaire"] }),
        );
        assert_eq!(draft.undoable, Undoable::No);

        fake.in_effect.lock().unwrap().push("telemetry".into());
        let draft = plan(
            &registry,
            "system_debloat_apply",
            json!({ "itemIds": ["telemetry", "policy", "maps"] }),
        );
        assert_eq!(
            draft.summary,
            "Apply \"Item policy\" (needs administrator rights); skipped 1 already in effect, 1 not installed"
        );
    }

    #[test]
    fn run_applies_and_undo_reverts() {
        let (registry, fake, _dir) = registry(Fake::default());
        let draft = plan(
            &registry,
            "system_debloat_apply",
            json!({ "itemIds": ["telemetry"] }),
        );
        let data = run(&registry, &draft.steps[0]).unwrap();
        assert_eq!(data["itemId"], "telemetry");
        undo(&registry, &draft.steps[0], &data).unwrap();
        assert_eq!(
            fake.changes(),
            ["debloat apply telemetry", "debloat revert telemetry"]
        );
        // A second undo finds nothing saved.
        let error = undo(&registry, &draft.steps[0], &data).unwrap_err();
        assert!(error.to_string().contains("reverted already"), "{error}");
    }

    #[test]
    fn an_app_removal_is_never_undone() {
        let (registry, fake, _dir) = registry(Fake::default());
        let draft = plan(
            &registry,
            "system_debloat_apply",
            json!({ "itemIds": ["solitaire"] }),
        );
        let data = run(&registry, &draft.steps[0]).unwrap();
        let error = undo(&registry, &draft.steps[0], &data).unwrap_err();
        assert!(error.to_string().contains("Microsoft Store"), "{error}");
        assert_eq!(fake.changes(), ["debloat apply solitaire"]);
    }

    #[test]
    fn a_change_since_approval_is_refused() {
        let (registry, fake, _dir) = registry(Fake::default());
        let draft = plan(
            &registry,
            "system_debloat_apply",
            json!({ "itemIds": ["telemetry", "solitaire"] }),
        );
        fake.in_effect.lock().unwrap().push("telemetry".into());
        *fake.installed.lock().unwrap() = Some(Vec::new());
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
    fn refusals_and_nothing_to_do() {
        let (registry, fake, _dir) = registry(Fake::default());
        let summary = nothing(
            &registry,
            "system_debloat_apply",
            json!({ "itemIds": ["maps"] }),
        );
        assert!(summary.contains("nothing to apply"), "{summary}");
        let error = registry
            .call(
                "system_debloat_apply",
                &ctx(),
                json!({ "itemIds": ["nope"] }),
            )
            .unwrap_err();
        assert!(
            error.to_string().contains("system_debloat_state"),
            "{error}"
        );
        *fake.installed.lock().unwrap() = None;
        let error = registry
            .call(
                "system_debloat_apply",
                &ctx(),
                json!({ "itemIds": ["solitaire"] }),
            )
            .unwrap_err();
        assert!(error.to_string().contains("can't be listed"), "{error}");
        for args in [
            json!({}),
            json!({ "itemIds": [] }),
            json!({ "itemIds": ["a", "a"] }),
            json!({ "itemIds": [3] }),
        ] {
            assert!(registry.call("system_debloat_apply", &ctx(), args).is_err());
        }
        assert!(fake.changes().is_empty());
    }
}
