crates/core-agents/src/tools/
=============================

The tools agents can call, one module per family. Each module registers its
own tools (and step handlers) through its `register` function, so families can
be added in parallel without editing a shared list.

  mod.rs     the list of tool modules
  engine.rs  the engine's own read tools: roots_list, plan_status,
             history_recent
  system/    read-only tools over the app's own features (overview, startup,
             services, processes, cleaner scan, debloat state, disk health)
