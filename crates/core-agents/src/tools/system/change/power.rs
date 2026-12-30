// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! `system_power_plan_set` and its step `system.power_plan_set`: switch the
//! active power plan (`power_plans::set_active`). Needs no administrator
//! rights. Undo switches back to the plan that was active before.

use std::sync::Arc;

use core_system::power_plans::PowerPlan;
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

/// Whether `text` looks like a GUID (`8-4-4-4-12` hex digits).
fn is_guid(text: &str) -> bool {
    let parts: Vec<&str> = text.split('-').collect();
    parts.len() == 5
        && parts
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(part, len)| part.len() == len && part.chars().all(|c| c.is_ascii_hexdigit()))
}

/// What the step and the tool say while the app keeps a plan pinned (its
/// watchdog would switch the plan back). The pin is never removed for the
/// agent.
pub const PINNED: &str =
    "A power plan is pinned in the app (Utility > Power). Unpin it there first.";

/// Refuses while a power plan is pinned in the app.
fn check_not_pinned(env: &SystemChangeEnv) -> Result<(), ToolError> {
    match env.pinned_power_plan() {
        Some(_) => Err(ToolError::Failed(PINNED.into())),
        None => Ok(()),
    }
}

fn active(plans: &[PowerPlan]) -> Option<&PowerPlan> {
    plans.iter().find(|p| p.active)
}

/// `system_power_plan_set`.
pub struct PowerPlanTool {
    spec: ToolSpec,
    actions: Arc<dyn SystemActions>,
    env: Arc<SystemChangeEnv>,
}

impl PowerPlanTool {
    /// The tool over `actions`; `env` says whether a plan is pinned.
    pub fn new(actions: Arc<dyn SystemActions>, env: Arc<SystemChangeEnv>) -> Self {
        Self {
            spec: change_spec(
                "system_power_plan_set",
                "Switch the power plan",
                "Proposes to make another existing power plan the active one (its GUID, as \
                 `powercfg /L` lists it). Undoable: undo switches back to the plan that was \
                 active before. Needs no administrator rights. Refused while a power plan is \
                 pinned in the app. Nothing changes until the user allows the plan.",
                false,
                json!({
                    "type": "object",
                    "properties": {
                        "guid": {
                            "type": "string",
                            "minLength": 36,
                            "maxLength": 36,
                            "description": "The power plan's GUID."
                        }
                    },
                    "required": ["guid"],
                    "additionalProperties": false
                }),
            ),
            actions,
            env,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PowerBefore {
    active_guid: String,
    active_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PowerParams {
    guid: String,
    name: String,
    before: PowerBefore,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PowerJournal {
    previous: String,
    set: String,
}

impl Tool for PowerPlanTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn call(&self, ctx: &ToolCtx, args: serde_json::Value) -> Result<ToolOutcome, ToolError> {
        let parsed = Args::parse(args, &["guid"])?;
        let guid = parsed
            .text("guid", 36)?
            .ok_or_else(|| ToolError::InvalidArgs("\"guid\" is required.".into()))?
            .to_ascii_lowercase();
        if !is_guid(&guid) {
            return Err(ToolError::InvalidArgs(format!(
                "\"guid\" must be a power plan GUID, got \"{guid}\"."
            )));
        }
        ctx.check_cancelled()?;
        check_not_pinned(&self.env)?;
        let plans = self.actions.power_plans();
        let target = plans
            .iter()
            .find(|p| p.guid.eq_ignore_ascii_case(&guid))
            .ok_or_else(|| ToolError::InvalidArgs(format!("No power plan has the GUID {guid}.")))?;
        let current = active(&plans).ok_or_else(|| {
            ToolError::Failed("Windows does not say which power plan is active.".into())
        })?;
        let data = json!({ "active": current.guid, "target": target.guid });
        if current.guid.eq_ignore_ascii_case(&target.guid) {
            return finish(
                String::new(),
                Vec::new(),
                format!(
                    "\"{}\" is already the active power plan; nothing to change.",
                    target.name
                ),
                data,
            );
        }
        let describe = format!(
            "Switch the power plan to \"{}\" (now \"{}\")",
            target.name, current.name
        );
        let step = Planned::new(
            kinds::POWER_PLAN_SET,
            PowerParams {
                guid: target.guid.clone(),
                name: target.name.clone(),
                before: PowerBefore {
                    active_guid: current.guid.clone(),
                    active_name: current.name.clone(),
                },
            },
            describe.clone(),
            false,
            true,
        )?;
        finish(describe, vec![step], String::new(), data)
    }
}

/// Runs `system.power_plan_set` steps.
pub struct PowerPlanHandler {
    actions: Arc<dyn SystemActions>,
    env: Arc<SystemChangeEnv>,
}

impl PowerPlanHandler {
    /// The handler over `actions`; `env` says whether a plan is pinned.
    pub fn new(actions: Arc<dyn SystemActions>, env: Arc<SystemChangeEnv>) -> Self {
        Self { actions, env }
    }
}

impl StepHandler for PowerPlanHandler {
    fn kind(&self) -> &'static str {
        kinds::POWER_PLAN_SET
    }

    fn needs_admin(&self, _step: &Step) -> bool {
        false
    }

    fn run(&self, ctx: &ToolCtx, step: &Step) -> Result<serde_json::Value, ToolError> {
        ctx.check_cancelled()?;
        let p: PowerParams = params(step)?;
        if !is_guid(&p.guid) {
            return Err(ToolError::InvalidArgs(
                "The power plan id is not valid.".into(),
            ));
        }
        check_not_pinned(&self.env)?;
        let plans = self.actions.power_plans();
        if !plans
            .iter()
            .any(|plan| plan.guid.eq_ignore_ascii_case(&p.guid))
        {
            return Err(changed(format!("the power plan \"{}\" is gone", p.name)));
        }
        match active(&plans) {
            Some(now) if now.guid.eq_ignore_ascii_case(&p.before.active_guid) => {}
            Some(now) => {
                return Err(changed(format!(
                    "the active power plan is \"{}\" now",
                    now.name
                )));
            }
            None => {
                return Err(changed("Windows no longer says which power plan is active"));
            }
        }
        self.actions
            .power_plan_set_active(&p.guid)
            .map_err(ToolError::Failed)?;
        record(PowerJournal {
            previous: p.before.active_guid,
            set: p.guid,
        })
    }

    fn undo(&self, ctx: &ToolCtx, step: &Step, data: &serde_json::Value) -> Result<(), ToolError> {
        ctx.check_cancelled()?;
        let p: PowerParams = params(step)?;
        let j: PowerJournal = journal(data)?;
        // The watchdog would switch it back to the pinned plan.
        check_not_pinned(&self.env)?;
        if !j.set.eq_ignore_ascii_case(&p.guid) || !is_guid(&j.previous) {
            return Err(ToolError::Failed(
                "The undo record belongs to another step.".into(),
            ));
        }
        let plans = self.actions.power_plans();
        let now = active(&plans).map(|plan| plan.guid.clone());
        if !now.is_some_and(|guid| guid.eq_ignore_ascii_case(&j.set)) {
            return Err(ToolError::Failed(format!(
                "The power plan was switched again since this step ran, so it was left as it is (\"{}\" is not active).",
                p.name
            )));
        }
        if !plans
            .iter()
            .any(|plan| plan.guid.eq_ignore_ascii_case(&j.previous))
        {
            return Err(ToolError::Failed(format!(
                "The power plan \"{}\" no longer exists, so it can't be made active again.",
                p.before.active_name
            )));
        }
        self.actions
            .power_plan_set_active(&j.previous)
            .map_err(ToolError::Failed)
    }
}

#[cfg(test)]
mod tests {
    use super::super::fake::{Fake, ctx, needs_admin, nothing, plan, registry, run, undo};
    use super::*;
    use crate::plan::Undoable;
    use crate::tool::Risk;

    const BALANCED: &str = "381b4222-f694-41f0-9685-ff5bb260df2e";
    const HIGH: &str = "8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c";

    #[test]
    fn plan_run_and_undo() {
        let (registry, fake, _dir) = registry(Fake::default());
        let draft = plan(&registry, "system_power_plan_set", json!({ "guid": HIGH }));
        assert!(fake.changes().is_empty());
        let step = &draft.steps[0];
        assert_eq!(
            step.describe,
            "Switch the power plan to \"High performance\" (now \"Balanced\")"
        );
        assert!(!draft.needs_admin);
        assert!(!needs_admin(&registry, step));
        assert_eq!(step.risk, Risk::Medium);
        assert_eq!(draft.undoable, Undoable::Yes);
        let data = run(&registry, step).unwrap();
        assert_eq!(data["previous"], BALANCED);
        assert_eq!(fake.active_plan(), HIGH);
        undo(&registry, step, &data).unwrap();
        assert_eq!(fake.active_plan(), BALANCED);
        assert_eq!(
            fake.changes(),
            [format!("power {HIGH}"), format!("power {BALANCED}")]
        );
    }

    #[test]
    fn changes_since_approval_and_after_the_step_are_refused() {
        let (registry, fake, _dir) = registry(Fake::default());
        let draft = plan(&registry, "system_power_plan_set", json!({ "guid": HIGH }));
        fake.set_active_plan(HIGH);
        let error = run(&registry, &draft.steps[0]).unwrap_err().to_string();
        assert!(
            error.starts_with("This changed since you approved it"),
            "{error}"
        );
        fake.set_active_plan(BALANCED);
        let data = run(&registry, &draft.steps[0]).unwrap();
        fake.set_active_plan(BALANCED);
        let error = undo(&registry, &draft.steps[0], &data).unwrap_err();
        assert!(error.to_string().contains("left as it is"), "{error}");
        assert_eq!(fake.changes().len(), 1);
    }

    #[test]
    fn a_pinned_plan_is_refused_at_planning_run_and_undo() {
        use std::sync::Mutex;

        // The app's pin, read the way its watchdog reads it.
        let pinned = Arc::new(Mutex::new(None::<String>));
        let read = pinned.clone();
        let env = SystemChangeEnv::new(std::env::temp_dir())
            .with_power_pin(Arc::new(move || read.lock().unwrap().clone()));
        let fake = Arc::new(Fake::default());
        let mut registry = crate::registry::ToolRegistry::new();
        super::super::register_changes_with(&mut registry, env, fake.clone()).unwrap();

        // Planning while pinned.
        *pinned.lock().unwrap() = Some(BALANCED.to_owned());
        let error = registry
            .call("system_power_plan_set", &ctx(), json!({ "guid": HIGH }))
            .unwrap_err();
        assert_eq!(error.to_string(), PINNED);

        // Planned without a pin, pinned before it runs.
        *pinned.lock().unwrap() = None;
        let draft = plan(&registry, "system_power_plan_set", json!({ "guid": HIGH }));
        *pinned.lock().unwrap() = Some(BALANCED.to_owned());
        let error = run(&registry, &draft.steps[0]).unwrap_err();
        assert_eq!(error.to_string(), PINNED);
        assert!(fake.changes().is_empty(), "nothing switched");
        assert_eq!(
            pinned.lock().unwrap().as_deref(),
            Some(BALANCED),
            "never unpinned"
        );

        // Ran without a pin, pinned before the undo.
        *pinned.lock().unwrap() = None;
        let data = run(&registry, &draft.steps[0]).unwrap();
        *pinned.lock().unwrap() = Some(HIGH.to_owned());
        let error = undo(&registry, &draft.steps[0], &data).unwrap_err();
        assert_eq!(error.to_string(), PINNED);
        assert_eq!(fake.changes().len(), 1);
    }

    #[test]
    fn refusals_and_nothing_to_do() {
        let (registry, fake, _dir) = registry(Fake::default());
        let summary = nothing(
            &registry,
            "system_power_plan_set",
            json!({ "guid": BALANCED }),
        );
        assert!(summary.contains("already the active"), "{summary}");
        for args in [
            json!({}),
            json!({ "guid": "not-a-guid-not-a-guid-not-a-guid-xx" }),
            json!({ "guid": "00000000-0000-0000-0000-000000000000" }),
        ] {
            assert!(
                registry
                    .call("system_power_plan_set", &ctx(), args)
                    .is_err()
            );
        }
        assert!(fake.changes().is_empty());
        assert!(is_guid(HIGH));
        assert!(!is_guid("8c5e7fda-e8bf-4a96-9a85-a6e23a8c635"));
    }
}
