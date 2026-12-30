crates/core-agents/src/tools/
=============================

The tools agents can call, one module per area (docs/agents/tools.md). Each
module registers its tools and step handlers with ToolRegistry.

  mod.rs   the module list
  files/   files and folders: list, search, stat, read text, largest,
           duplicates (Read); move, mkdir, rename, recycle, sort (Change)
