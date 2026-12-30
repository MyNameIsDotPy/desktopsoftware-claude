crates/core-agents/src/engine/
==============================

The Engine facade: one path for every tool call (policy -> plan ->
approval -> execute -> journal -> audit).

  mod.rs    Engine, EngineParts, CallOutcome, PlanOutcome, ApproveOutcome;
            the plan state machine in the module docs
  seams.rs  what the app implements: EngineEvents and AuditSink (with no-op
            and recording versions), and the Clock
  tests.rs  tests of the engine, approval queue, executor and journal with
            fake tools and step handlers in a temp folder

The queue, executor and journal live next to this folder: approval.rs,
exec.rs, journal.rs.
