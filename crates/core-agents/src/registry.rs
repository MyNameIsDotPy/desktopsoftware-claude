// Copyright 2026 Tahsan Ahmed Rafat and contributors
// SPDX-License-Identifier: Apache-2.0

//! The tool registry: every tool and step handler agents can use.
//!
//! Each tool module registers its tools and step handlers at start-up; the
//! MCP server and the runners list and call tools through it, so an MCP
//! client sees the same tools as a runner. [`ToolRegistry::call`] also
//! checks what a tool returned against its tier, so a Change tool cannot
//! skip the plan and a plan cannot claim less risk than its steps carry.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::error::ToolError;
use crate::plan::{PlanDraft, Undoable};
use crate::step::{StepHandler, StepHandlers};
use crate::tool::{Risk, Tier, Tool, ToolCtx, ToolOutcome, ToolSpec};

/// Longest tool name accepted.
pub const MAX_TOOL_NAME: usize = 64;

/// Why a tool or step handler could not be registered.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RegistryError {
    /// Another tool already has this name.
    #[error("A tool named \"{0}\" is already registered.")]
    DuplicateTool(String),
    /// Another handler already handles this step kind.
    #[error("A step handler for \"{0}\" is already registered.")]
    DuplicateStepKind(String),
    /// The name is not lower-case letters, digits and `_`, starting with a
    /// letter, at most [`MAX_TOOL_NAME`] long.
    #[error("\"{0}\" is not a valid tool name.")]
    InvalidToolName(String),
    /// The kind is not `<module>.<operation>` in lower case.
    #[error("\"{0}\" is not a valid step kind.")]
    InvalidStepKind(String),
}

/// Whether `name` is a valid tool name (`files_move`).
pub fn is_valid_tool_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_TOOL_NAME
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// The tools and step handlers.
#[derive(Default, Clone)]
pub struct ToolRegistry {
    tools: BTreeMap<String, Arc<dyn Tool>>,
    handlers: StepHandlers,
}

impl ToolRegistry {
    /// An empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a tool; refuses an invalid name or one already registered.
    pub fn register_tool(&mut self, tool: Arc<dyn Tool>) -> Result<(), RegistryError> {
        let name = tool.spec().name.clone();
        if !is_valid_tool_name(&name) {
            return Err(RegistryError::InvalidToolName(name));
        }
        if self.tools.contains_key(&name) {
            return Err(RegistryError::DuplicateTool(name));
        }
        self.tools.insert(name, tool);
        Ok(())
    }

    /// Adds a step handler; refuses an invalid kind or one already
    /// registered.
    pub fn register_step(&mut self, handler: Arc<dyn StepHandler>) -> Result<(), RegistryError> {
        self.handlers.register(handler)
    }

    /// The specs of every tool, sorted by name.
    pub fn specs(&self) -> Vec<ToolSpec> {
        self.tools.values().map(|t| t.spec().clone()).collect()
    }

    /// The tool called `name`.
    pub fn find(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools.get(name).cloned()
    }

    /// The handler for step `kind`.
    pub fn step_handler(&self, kind: &str) -> Option<Arc<dyn StepHandler>> {
        self.handlers.get(kind)
    }

    /// All step handlers.
    pub fn step_handlers(&self) -> &StepHandlers {
        &self.handlers
    }

    /// Calls tool `name` and checks its outcome: Read tools must answer
    /// ([`ToolOutcome::Done`]); Change and Command tools plan
    /// ([`ToolOutcome::Plan`]) with a draft that passes
    /// [`check_draft`](Self::check_draft), or answer
    /// [`ToolOutcome::Done`] when there is nothing to do ("Nothing to sort
    /// in Downloads", ADR-005a). That answer changes nothing: planning never
    /// changes the system, so it opens no way around approval. Refuses at
    /// once if the run was cancelled.
    pub fn call(
        &self,
        name: &str,
        ctx: &ToolCtx,
        args: serde_json::Value,
    ) -> Result<ToolOutcome, ToolError> {
        ctx.check_cancelled()?;
        let tool = self
            .find(name)
            .ok_or_else(|| ToolError::NotFound(format!("The tool \"{name}\"")))?;
        let spec = tool.spec();
        let outcome = tool.call(ctx, args)?;
        match (&outcome, spec.tier) {
            // Read answers, and "nothing to do" from a Change or Command tool.
            (ToolOutcome::Done(_), _) => {}
            (ToolOutcome::Plan(draft), Tier::Change | Tier::Command) => {
                self.check_draft(spec, draft)?;
            }
            (ToolOutcome::Plan(_), Tier::Read) => {
                return Err(ToolError::Failed(format!(
                    "The tool \"{name}\" is read-only but returned a plan."
                )));
            }
        }
        Ok(outcome)
    }

    /// Checks a draft built by the tool `spec` before it is stored:
    ///
    /// - there is at least one step;
    /// - steps are numbered 0, 1, 2... in order;
    /// - every step kind has a registered handler;
    /// - `needs_admin` is set exactly when a step's handler needs it, and
    ///   only for a tool whose spec declares `needs_admin`;
    /// - no step claims less risk than its tier (and admin need) gives;
    /// - `undoable: Yes` only if every step is undoable;
    /// - Command plans are never undoable (ADR-003).
    pub fn check_draft(&self, spec: &ToolSpec, draft: &PlanDraft) -> Result<(), ToolError> {
        let bad = |why: String| {
            Err(ToolError::Failed(format!(
                "The tool \"{}\" made an invalid plan: {why}",
                spec.name
            )))
        };
        if draft.steps.is_empty() {
            return Err(ToolError::Failed(
                "The plan has no steps, so there is nothing to approve.".into(),
            ));
        }
        let mut any_admin = false;
        for (i, step) in draft.steps.iter().enumerate() {
            if usize::try_from(step.index).ok() != Some(i) {
                return bad(format!("step {i} is numbered {}.", step.index));
            }
            let Some(handler) = self.handlers.get(&step.kind) else {
                return bad(format!("no handler runs steps of kind \"{}\".", step.kind));
            };
            let admin = handler.needs_admin(step);
            any_admin |= admin;
            if step.risk < Risk::from_tier(spec.tier, admin) {
                return bad(format!("step {i} understates its risk."));
            }
            if spec.tier == Tier::Command && step.undoable {
                return bad(format!("step {i} of a command claims to be undoable."));
            }
        }
        if any_admin && !draft.needs_admin {
            return bad("a step needs administrator rights but the plan does not say so.".into());
        }
        if draft.needs_admin && !any_admin {
            // An unneeded admin prompt trains users to click yes.
            return bad("it asks for administrator rights but no step needs them.".into());
        }
        if draft.needs_admin && !spec.needs_admin {
            return bad("it needs administrator rights but the tool does not declare that.".into());
        }
        if draft.undoable == Undoable::Yes && draft.steps.iter().any(|s| !s.undoable) {
            return bad("it claims to be undoable but a step is not.".into());
        }
        if spec.tier == Tier::Command && draft.undoable != Undoable::No {
            return bad("a command cannot be undone.".into());
        }
        Ok(())
    }
}

impl std::fmt::Debug for ToolRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolRegistry")
            .field("tools", &self.tools.keys().collect::<Vec<_>>())
            .field("handlers", &self.handlers)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::Step;
    use crate::policy::PathPolicy;
    use crate::tool::{Source, ToolResult};
    use serde_json::{Value, json};

    struct FakeTool {
        spec: ToolSpec,
        outcome: ToolOutcome,
    }

    impl Tool for FakeTool {
        fn spec(&self) -> &ToolSpec {
            &self.spec
        }
        fn call(&self, _ctx: &ToolCtx, _args: Value) -> Result<ToolOutcome, ToolError> {
            Ok(self.outcome.clone())
        }
    }

    struct FakeStep {
        admin: bool,
    }

    impl StepHandler for FakeStep {
        fn kind(&self) -> &'static str {
            if self.admin {
                "test.admin"
            } else {
                "test.touch"
            }
        }
        fn needs_admin(&self, _step: &Step) -> bool {
            self.admin
        }
        fn run(&self, _ctx: &ToolCtx, _step: &Step) -> Result<Value, ToolError> {
            Ok(Value::Null)
        }
        fn undo(&self, _ctx: &ToolCtx, _step: &Step, _journal: &Value) -> Result<(), ToolError> {
            Ok(())
        }
    }

    fn spec(name: &str, tier: Tier, needs_admin: bool) -> ToolSpec {
        ToolSpec {
            name: name.into(),
            title: name.into(),
            description: "test".into(),
            input_schema: json!({ "type": "object" }),
            tier,
            needs_admin,
            network: false,
        }
    }

    fn done() -> ToolOutcome {
        ToolOutcome::Done(ToolResult {
            summary: "ok".into(),
            data: Value::Null,
        })
    }

    fn step(kind: &str, risk: Risk, undoable: bool) -> Step {
        Step {
            index: 0,
            kind: kind.into(),
            params: Value::Null,
            describe: "test".into(),
            risk,
            undoable,
        }
    }

    fn draft(steps: Vec<Step>, needs_admin: bool, undoable: Undoable) -> PlanDraft {
        PlanDraft {
            summary: "test".into(),
            steps,
            fingerprints: vec![],
            needs_admin,
            undoable,
        }
    }

    fn tool(spec: ToolSpec, outcome: ToolOutcome) -> Arc<dyn Tool> {
        Arc::new(FakeTool { spec, outcome })
    }

    fn ctx() -> ToolCtx {
        ToolCtx::new(
            Source::External {
                client: "test".into(),
            },
            Arc::new(PathPolicy::default()),
            0,
        )
    }

    fn registry() -> ToolRegistry {
        let mut r = ToolRegistry::new();
        r.register_step(Arc::new(FakeStep { admin: false }))
            .unwrap();
        r.register_step(Arc::new(FakeStep { admin: true })).unwrap();
        r
    }

    #[test]
    fn duplicate_names_are_refused() {
        let mut r = registry();
        r.register_tool(tool(spec("files_list", Tier::Read, false), done()))
            .unwrap();
        assert_eq!(
            r.register_tool(tool(spec("files_list", Tier::Read, false), done())),
            Err(RegistryError::DuplicateTool("files_list".into()))
        );
        assert_eq!(
            r.register_step(Arc::new(FakeStep { admin: false })),
            Err(RegistryError::DuplicateStepKind("test.touch".into()))
        );
    }

    #[test]
    fn invalid_names_are_refused() {
        let mut r = registry();
        for name in ["", "Files", "files-list", "1files", "files list"] {
            assert!(matches!(
                r.register_tool(tool(spec(name, Tier::Read, false), done())),
                Err(RegistryError::InvalidToolName(_))
            ));
        }
        let long = "a".repeat(MAX_TOOL_NAME + 1);
        assert!(
            r.register_tool(tool(spec(&long, Tier::Read, false), done()))
                .is_err()
        );
    }

    #[test]
    fn list_and_find() {
        let mut r = registry();
        r.register_tool(tool(spec("files_stat", Tier::Read, false), done()))
            .unwrap();
        r.register_tool(tool(spec("files_list", Tier::Read, false), done()))
            .unwrap();
        let names: Vec<String> = r.specs().into_iter().map(|s| s.name).collect();
        assert_eq!(names, ["files_list", "files_stat"]);
        assert_eq!(r.find("files_stat").unwrap().spec().name, "files_stat");
        assert!(r.find("files_move").is_none());
        assert!(r.step_handler("test.touch").is_some());
        assert!(r.step_handler("test.nope").is_none());
        assert_eq!(r.step_handlers().kinds(), ["test.admin", "test.touch"]);
    }

    #[test]
    fn call_checks_the_outcome_against_the_tier() {
        let mut r = registry();
        let plan = ToolOutcome::Plan(draft(
            vec![step("test.touch", Risk::Medium, true)],
            false,
            Undoable::Yes,
        ));
        r.register_tool(tool(spec("read_ok", Tier::Read, false), done()))
            .unwrap();
        r.register_tool(tool(spec("read_plans", Tier::Read, false), plan.clone()))
            .unwrap();
        r.register_tool(tool(spec("change_ok", Tier::Change, false), plan))
            .unwrap();
        r.register_tool(tool(spec("change_done", Tier::Change, false), done()))
            .unwrap();
        r.register_tool(tool(spec("command_done", Tier::Command, false), done()))
            .unwrap();
        let bad_plan = ToolOutcome::Plan(draft(vec![], false, Undoable::No));
        r.register_tool(tool(spec("change_bad", Tier::Change, false), bad_plan))
            .unwrap();
        let ctx = ctx();
        assert!(r.call("read_ok", &ctx, Value::Null).is_ok());
        assert!(r.call("change_ok", &ctx, Value::Null).is_ok());
        assert!(r.call("read_plans", &ctx, Value::Null).is_err());
        // "Nothing to do" from a Change or Command tool is an answer.
        assert_eq!(
            r.call("change_done", &ctx, Value::Null),
            Ok(done()),
            "a change tool may say there is nothing to do"
        );
        assert_eq!(r.call("command_done", &ctx, Value::Null), Ok(done()));
        // A plan is still checked.
        assert!(r.call("change_bad", &ctx, Value::Null).is_err());
        assert!(matches!(
            r.call("missing", &ctx, Value::Null),
            Err(ToolError::NotFound(_))
        ));
        ctx.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(
            r.call("read_ok", &ctx, Value::Null),
            Err(ToolError::Cancelled)
        );
    }

    #[test]
    fn check_draft_refuses_bad_plans() {
        let r = registry();
        let change = spec("c", Tier::Change, false);
        let admin = spec("a", Tier::Change, true);
        let command = spec("x", Tier::Command, false);
        // Empty plan.
        assert_eq!(
            r.check_draft(&change, &draft(vec![], false, Undoable::No)),
            Err(ToolError::Failed(
                "The plan has no steps, so there is nothing to approve.".into()
            ))
        );
        // Admin claimed though no step's handler needs it.
        let d = draft(
            vec![step("test.touch", Risk::High, true)],
            true,
            Undoable::Yes,
        );
        let err = r.check_draft(&admin, &d).unwrap_err().to_string();
        assert!(err.contains("no step needs them"), "{err}");

        let ok = draft(
            vec![step("test.touch", Risk::Medium, true)],
            false,
            Undoable::Yes,
        );
        assert!(r.check_draft(&change, &ok).is_ok());

        // Unknown kind.
        let d = draft(
            vec![step("test.nope", Risk::Medium, true)],
            false,
            Undoable::Yes,
        );
        assert!(r.check_draft(&change, &d).is_err());
        // Wrong numbering.
        let mut s = step("test.touch", Risk::Medium, true);
        s.index = 1;
        assert!(
            r.check_draft(&change, &draft(vec![s], false, Undoable::Yes))
                .is_err()
        );
        // Understated risk.
        let d = draft(
            vec![step("test.touch", Risk::Low, true)],
            false,
            Undoable::Yes,
        );
        assert!(r.check_draft(&change, &d).is_err());
        // Admin step not flagged, flagged on a tool that never needs admin,
        // and the correct form.
        let d = draft(
            vec![step("test.admin", Risk::High, true)],
            false,
            Undoable::Yes,
        );
        assert!(r.check_draft(&admin, &d).is_err());
        let d = draft(
            vec![step("test.admin", Risk::High, true)],
            true,
            Undoable::Yes,
        );
        assert!(r.check_draft(&change, &d).is_err());
        assert!(r.check_draft(&admin, &d).is_ok());
        let d = draft(
            vec![step("test.admin", Risk::Medium, true)],
            true,
            Undoable::Yes,
        );
        assert!(r.check_draft(&admin, &d).is_err());
        // Over-claimed undo.
        let d = draft(
            vec![step("test.touch", Risk::Medium, false)],
            false,
            Undoable::Yes,
        );
        assert!(r.check_draft(&change, &d).is_err());
        // Commands are never undoable.
        let d = draft(
            vec![step("test.touch", Risk::High, false)],
            false,
            Undoable::No,
        );
        assert!(r.check_draft(&command, &d).is_ok());
        let d = draft(
            vec![step("test.touch", Risk::High, true)],
            false,
            Undoable::No,
        );
        assert!(r.check_draft(&command, &d).is_err());
        let d = draft(
            vec![step("test.touch", Risk::High, false)],
            false,
            Undoable::Partly,
        );
        assert!(r.check_draft(&command, &d).is_err());
    }
}
