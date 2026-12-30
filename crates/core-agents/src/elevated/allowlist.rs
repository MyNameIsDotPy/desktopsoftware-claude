// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! What the elevated helper agrees to run (ADR-007).
//!
//! A step runs with administrator rights only if **all** of these hold, in
//! the helper (which trusts nothing the app sends) and, before the UAC
//! prompt, in the app (so the user is never asked for something the helper
//! will refuse):
//!
//! 1. its kind is not a command kind ([`is_forbidden_kind`]): shell
//!    commands and project scripts never run elevated, whatever else says;
//! 2. its kind is in [`ELEVATED_KINDS`];
//! 3. the plan's tool is registered, is not [`Tier::Command`] and declares
//!    `needs_admin`;
//! 4. a handler for the kind is registered and its
//!    [`needs_admin`](crate::StepHandler::needs_admin) is true for this
//!    step (no admin rights for a step that does not need them).

use std::collections::BTreeSet;

use crate::plan::{Plan, Step};
use crate::registry::ToolRegistry;
use crate::tool::Tier;

/// The step kinds the elevated helper may run.
///
/// Empty for now: no tool has administrator steps yet. Task T4.5 (system
/// change tools: services, startup HKLM, admin cleaner targets, debloat
/// items with admin privilege, restore point) adds its kinds here, each
/// with a test that its handler's `needs_admin` is true.
///
/// Never add a kind that runs a command or a script (see
/// [`is_forbidden_kind`]; a test checks this list against it).
pub const ELEVATED_KINDS: &[&str] = &[];

/// The step kind of the test-only admin tool ([`super::test_kind`]): in the
/// allowlist only in unit tests and with the `test-helper` feature.
pub const TEST_ADMIN_KIND: &str = "test.admin_echo";

/// Step kinds that never run elevated, even if added to
/// [`ELEVATED_KINDS`] by mistake.
pub const FORBIDDEN_KINDS: &[&str] = &["projects.run_check", "shell.run_command"];

/// Whether `kind` runs a command or a script: one of [`FORBIDDEN_KINDS`],
/// anything in the `shell` module, or any kind whose operation names a
/// command, a script or a check run.
pub fn is_forbidden_kind(kind: &str) -> bool {
    let lower = kind.to_ascii_lowercase();
    FORBIDDEN_KINDS.contains(&lower.as_str())
        || lower.starts_with("shell.")
        || lower.split('.').any(|part| {
            [
                "command",
                "script",
                "run_check",
                "exec",
                "powershell",
                "cmd",
            ]
            .iter()
            .any(|word| part.contains(word))
        })
}

/// Whether `kind` is in the allowlist (and not forbidden).
pub fn is_allowed_kind(kind: &str) -> bool {
    if is_forbidden_kind(kind) {
        return false;
    }
    if ELEVATED_KINDS.contains(&kind) {
        return true;
    }
    cfg!(any(test, feature = "test-helper")) && kind == TEST_ADMIN_KIND
}

/// Checks one step of `plan` against the rules of the module docs.
pub fn check_step(registry: &ToolRegistry, plan: &Plan, step: &Step) -> Result<(), String> {
    let n = step.index.saturating_add(1);
    if is_forbidden_kind(&step.kind) {
        return Err(format!(
            "Step {n} runs a command, and commands never run with administrator rights."
        ));
    }
    if !is_allowed_kind(&step.kind) {
        return Err(format!(
            "Step {n} (\"{}\") is not an operation the elevated helper runs.",
            step.kind
        ));
    }
    let Some(tool) = registry.find(&plan.tool) else {
        return Err(format!(
            "The plan comes from the tool \"{}\", which this app does not have.",
            plan.tool
        ));
    };
    let spec = tool.spec();
    if spec.tier == Tier::Command {
        return Err(format!(
            "The plan comes from \"{}\", a command tool, and commands never run with administrator rights.",
            plan.tool
        ));
    }
    if !spec.needs_admin {
        return Err(format!(
            "The tool \"{}\" never needs administrator rights.",
            plan.tool
        ));
    }
    let Some(handler) = registry.step_handler(&step.kind) else {
        return Err(format!("No handler runs steps of kind \"{}\".", step.kind));
    };
    if !handler.needs_admin(step) {
        return Err(format!(
            "Step {n} does not need administrator rights, so it is not run with them."
        ));
    }
    Ok(())
}

/// Checks the whole request of a session: the plan is intact and marked
/// `needs_admin`, and `indices` are distinct steps of it that each pass
/// [`check_step`]. Returns the accepted indices.
pub fn check_request(
    registry: &ToolRegistry,
    plan: &Plan,
    indices: &[u32],
) -> Result<BTreeSet<u32>, String> {
    if !plan.hash_matches() {
        return Err("The plan is not the one you approved (its content changed).".into());
    }
    if !plan.needs_admin {
        return Err("The plan does not ask for administrator rights.".into());
    }
    for (i, step) in plan.steps.iter().enumerate() {
        if usize::try_from(step.index).ok() != Some(i) {
            return Err(format!("Step {i} of the plan is numbered {}.", step.index));
        }
    }
    if indices.is_empty() {
        return Err("No step was asked to run with administrator rights.".into());
    }
    let mut accepted = BTreeSet::new();
    for &index in indices {
        let step = usize::try_from(index)
            .ok()
            .and_then(|i| plan.steps.get(i))
            .ok_or_else(|| format!("The plan has no step {}.", index.saturating_add(1)))?;
        if !accepted.insert(index) {
            return Err(format!(
                "Step {} was asked for twice.",
                index.saturating_add(1)
            ));
        }
        check_step(registry, plan, step)?;
    }
    Ok(accepted)
}

/// The indices of the steps of `plan` whose handler needs administrator
/// rights: what the app asks the helper to accept.
pub fn admin_steps(registry: &ToolRegistry, plan: &Plan) -> Vec<u32> {
    plan.steps
        .iter()
        .filter(|s| {
            registry
                .step_handler(&s.kind)
                .is_some_and(|h| h.needs_admin(s))
        })
        .map(|s| s.index)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elevated::tests::{
        ADMIN_TOOL, COMMAND_TOOL, PLAIN_TOOL, admin_plan, plan_with, registry,
    };

    #[test]
    fn the_allowlist_has_no_command_kinds() {
        for kind in ELEVATED_KINDS {
            assert!(!is_forbidden_kind(kind), "{kind}");
            assert!(crate::step::is_valid_kind(kind), "{kind}");
        }
        assert!(!is_forbidden_kind(TEST_ADMIN_KIND));
    }

    #[test]
    fn command_kinds_are_forbidden() {
        for kind in [
            "projects.run_check",
            "shell.run_command",
            "shell.anything",
            "system.run_command",
            "files.run_script",
            "system.exec",
            "system.powershell",
            "Shell.Run_Command",
        ] {
            assert!(is_forbidden_kind(kind), "{kind}");
            assert!(!is_allowed_kind(kind), "{kind}");
        }
        assert!(!is_forbidden_kind("files.move"));
        assert!(!is_forbidden_kind("system.service_set"));
    }

    #[test]
    fn the_test_kind_is_allowed_in_tests_only() {
        // Under `cfg(test)` it is allowed; release builds have neither the
        // kind nor its handler (see `test_kind`).
        assert!(is_allowed_kind(TEST_ADMIN_KIND));
        assert!(!is_allowed_kind("files.move"));
        assert!(!is_allowed_kind("test.unknown"));
    }

    #[test]
    fn an_admin_plan_is_accepted() {
        let r = registry();
        let plan = admin_plan();
        assert_eq!(admin_steps(&r, &plan), vec![0]);
        assert_eq!(check_request(&r, &plan, &[0]), Ok(BTreeSet::from([0])));
    }

    #[test]
    fn non_admin_steps_are_refused() {
        let r = registry();
        // A mixed plan: step 1 is an ordinary file step.
        let plan = plan_with(ADMIN_TOOL, &[TEST_ADMIN_KIND, "test.plain"]);
        assert_eq!(admin_steps(&r, &plan), vec![0]);
        let err = check_request(&r, &plan, &[0, 1]).unwrap_err();
        assert!(err.contains("not an operation"), "{err}");
        // The test kind with a parameter that makes its handler say "no
        // admin needed" is refused too.
        let mut plan = plan_with(ADMIN_TOOL, &[TEST_ADMIN_KIND]);
        plan.steps[0].params = serde_json::json!({ "admin": false });
        plan.hash = plan.compute_hash().unwrap();
        let err = check_request(&r, &plan, &[0]).unwrap_err();
        assert!(err.contains("does not need administrator"), "{err}");
    }

    #[test]
    fn command_steps_and_command_tools_are_refused() {
        let r = registry();
        let plan = plan_with(ADMIN_TOOL, &["projects.run_check"]);
        let err = check_request(&r, &plan, &[0]).unwrap_err();
        assert!(err.contains("commands never run"), "{err}");
        let plan = plan_with(ADMIN_TOOL, &["shell.run_command"]);
        assert!(check_request(&r, &plan, &[0]).is_err());
        // An allowed kind in a plan made by a Command tool.
        let plan = plan_with(COMMAND_TOOL, &[TEST_ADMIN_KIND]);
        let err = check_request(&r, &plan, &[0]).unwrap_err();
        assert!(err.contains("command tool"), "{err}");
    }

    #[test]
    fn unknown_kinds_and_tools_are_refused() {
        let r = registry();
        let plan = plan_with(ADMIN_TOOL, &["system.format_disk"]);
        let err = check_request(&r, &plan, &[0]).unwrap_err();
        assert!(err.contains("not an operation"), "{err}");
        let plan = plan_with("no_such_tool", &[TEST_ADMIN_KIND]);
        let err = check_request(&r, &plan, &[0]).unwrap_err();
        assert!(err.contains("does not have"), "{err}");
        // A tool that never declares admin.
        let plan = plan_with(PLAIN_TOOL, &[TEST_ADMIN_KIND]);
        let err = check_request(&r, &plan, &[0]).unwrap_err();
        assert!(err.contains("never needs"), "{err}");
        // An allowed kind without a registered handler.
        let empty = ToolRegistry::new();
        assert!(check_request(&empty, &admin_plan(), &[0]).is_err());
    }

    #[test]
    fn tampered_plans_and_bad_indices_are_refused() {
        let r = registry();
        let mut plan = admin_plan();
        plan.steps[0].params = serde_json::json!({ "text": "something else" });
        let err = check_request(&r, &plan, &[0]).unwrap_err();
        assert!(err.contains("not the one you approved"), "{err}");

        let plan = admin_plan();
        assert!(check_request(&r, &plan, &[]).is_err());
        assert!(check_request(&r, &plan, &[1]).is_err());
        assert!(check_request(&r, &plan, &[u32::MAX]).is_err());
        assert!(check_request(&r, &plan, &[0, 0]).is_err());

        let mut plan = admin_plan();
        plan.needs_admin = false;
        plan.hash = plan.compute_hash().unwrap();
        assert!(check_request(&r, &plan, &[0]).is_err());
    }
}
