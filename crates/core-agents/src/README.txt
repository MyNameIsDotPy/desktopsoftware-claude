crates/core-agents/src/
=======================

Source for core-agents. One file per concern, so tool modules can be added in
parallel without editing a shared enum:

  lib.rs          crate docs and re-exports
  error.rs        ToolError, the readable error every tool returns
  ids.rs          RunId and PlanId (random v4 UUIDs, string form)
  tool.rs         Tier, Risk, ToolSpec, Source, RunnerKind, ToolCtx, Tool
  plan.rs         Step, PlanDraft, Undoable, Plan (stored, hashed, 24 h expiry)
  fingerprint.rs  Fingerprint of a path at planning time (exists, size, mtime)
  step.rs         StepHandler trait and the StepHandlers registry by kind
  registry.rs     ToolRegistry: tools and step handlers, checked calls
  policy/         PathPolicy: roots, always-denied list, path checks
  tools/          the tools agents call (files/ so far, see tools/README.txt)
  store/         AgentStore: SQLite runs, messages, tool calls, plans,
                  journal and saved tasks (see store/README.txt)
