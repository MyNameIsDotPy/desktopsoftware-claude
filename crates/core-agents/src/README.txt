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
  tools/          the tools agents call (see tools/README.txt)
  store/         AgentStore: SQLite runs, messages, tool calls, plans,
                  journal and saved tasks (see store/README.txt)
  approval.rs     ApprovalQueue: submit (wait or queue), approve by hash, deny,
                  expire
  exec.rs         Executor: runs approved plans step by step (fingerprints,
                  journal first), ElevatedRunner/ElevatedSession seam (one admin
                  session per plan), StepStatus
  journal.rs      history view (Unsure after a crash) and undo of a plan or step
  elevated/       the one-time elevated helper: pipe protocol, allowlist, app and
                  helper sides (see elevated/README.txt)
  engine/         Engine facade, EngineEvents and AuditSink seams (see
                  engine/README.txt)
  mcp/            the MCP server on 127.0.0.1: guards, tokens, tools/list and
                  tools/call only (see mcp/README.txt)
  tools/          the tools, one module per family (see tools/README.txt)
  runner/         Runner trait, RunEvent, ProcessRunner (pipes, Job Object,
                  de-elevated start, timeouts), RunGuard (per-run token),
                  RunRecorder (events into the store) (see runner/README.txt)
  ollama/         the HTTP client for a local Ollama server: models, tool
                  capability, streamed chat (see ollama/README.txt)
