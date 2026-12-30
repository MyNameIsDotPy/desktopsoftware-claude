crates/core-agents/src/tools/
=============================

The tools agents can call, one module per family. Each module registers its
own tools (and step handlers) through its `register` function, so families can
be added in parallel without editing a shared list.

  mod.rs     the list of tool modules
  args.rs    strict argument parsing with readable errors (shared)
  output.rs  command output: 64 KB per stream kept in the journal, the
             last 8 KB per stream shown to the agent (ADR-005a)
  files/     files and folders: list, search, stat, read text, largest,
             duplicates (Read); move, mkdir, rename, recycle, sort (Change)
  engine.rs  the engine's own read tools: roots_list, plan_status,
             history_recent
  system/    tools over the app's own features: read (overview, startup,
             services, processes, cleaner scan, debloat state, disk health)
             and change (startup, services, clean, debloat, power plan,
             restore point; system/change/)
  projects/  project tools: find, git status, summary, outdated dependencies,
             run a project's own check (Command tier)
  shell/     run_command: one PowerShell command in a root, after the user
             allows the exact text (Command tier, never elevated)
