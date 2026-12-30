crates/core-agents/src/store/
=============================

AgentStore: the agents database (agents.sqlite3, ADR-010). No SQL lives
outside this folder.

  mod.rs      AgentStore (open, open_in_memory, purge), StoreError,
              PurgeCounts, shared helpers
  migrate.rs  schema v1 and the PRAGMA user_version migrations
  runs.rs     runs, messages, tool calls
  plans.rs    plans with their state (compare-and-set transitions, hash
              check on load) and the undo journal
  tasks.rs    saved tasks (M4), simple CRUD
  tests.rs    tests of all of the above
