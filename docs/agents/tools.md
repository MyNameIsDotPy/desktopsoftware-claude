# Agents: tool catalog

Every tool has a name (MCP name `mcp__utility__<name>` in Claude Code), a JSON
schema, a tier (see [decisions.md](decisions.md#adr-003-three-tiers-and-one-path-for-every-tool-call)),
and flags. All paths are checked by `PathPolicy`; "root" means an allowed
folder, Read or ReadWrite.

Legend: **R** Read (runs at once), **C** Change (preview + Allow, undo),
**X** Command (always Allow, no undo), **A** may need administrator (elevated
helper), **N** uses the network. Milestone in the last column.

## Engine

| Tool | Tier | What | M |
|---|---|---|---|
| `roots_list` | R | The allowed folders and whether each is Read or ReadWrite | 1 |
| `plan_status` | R | State of a plan (pending, approved, denied, expired, done, failed) and its result | 1 |
| `history_recent` | R | What agents did lately (from the journal), so an agent can avoid repeating work | 1 |

## Files and folders

| Tool | Tier | What | Reuses | M |
|---|---|---|---|---|
| `files_list` | R | Entries of a folder: name, kind, size, modified; paging | `core-files` scan_shallow | 1 |
| `files_search` | R | Names by glob/substring under a root, with limits | `core-files` walk | 1 |
| `files_stat` | R | Details of one path | std | 1 |
| `files_read_text` | R | First N KB of a text file (denied for secrets, binaries refused) | std | 1 |
| `files_largest` | R | Biggest files and per-category totals | `core-files` analyze | 1 |
| `files_duplicates` | R | Duplicate groups (BLAKE3) | `core-files` duplicates | 1 |
| `files_move` | C | Move/rename many items; never overwrites (free name) | new (journal) | 1 |
| `files_mkdir` | C | Create folders | new | 1 |
| `files_rename` | C | Rename in place | `core-files` shell::rename | 1 |
| `files_sort` | C | Plan a sort by rule (by type, by date, by extension map) and propose the moves; the plan is a set of `files_move` steps | new | 1 |
| `files_recycle` | C | Send to the Recycle Bin (only to the bin; refused if Windows would delete for good) | `core-files` delete_to_recycle_bin | 1 |

## Projects

Need a root that contains projects (the user adds e.g. `C:\Users\0srma\repos`).

| Tool | Tier | What | M |
|---|---|---|---|
| `projects_find` | R | Git repositories and project kinds (Cargo, npm, Python, .NET) under a root | 1 |
| `projects_git_status` | R | Branch, dirty files, ahead/behind, unpushed branches, stashes (git, read-only commands only) | 1 |
| `projects_summary` | R | Manifests: name, versions, scripts, dependency counts, lockfile present | 1 |
| `projects_outdated` | R, N | Newest versions from npm/crates.io for the project's dependencies (read-only lookups) | 1 |
| `projects_run_check` | X | Run a project's own check (`cargo test`, `npm test`, `npm run build`...) in its folder; output captured | 1 |

## System (the app's own features)

| Tool | Tier | What | Reuses | M |
|---|---|---|---|---|
| `system_overview` | R | OS, CPU/GPU/RAM, disks, health score inputs | `core-metrics` | 1 |
| `system_startup_list` | R | Startup entries | `core-system` startup | 1 |
| `system_services_list` | R | Services and start types | `core-process` | 1 |
| `system_processes_list` | R | Processes with CPU/RAM | `core-process` | 1 |
| `system_cleaner_scan` | R | What each cleaner category would free | `core-cleaner` plan | 1 |
| `system_debloat_state` | R | Tweaks in effect, removable apps | `core-debloat` | 1 |
| `system_disk_health` | R | SMART summary | `core-metrics` smart | 1 |
| `system_startup_set` | C, A | Enable/disable a startup entry (HKLM needs admin) | startup set_enabled | 4 |
| `system_service_set` | C, A | Start/stop or change start type, with the existing backup | services control/set_start_type | 4 |
| `system_clean` | C, A | Run cleaner categories into the quarantine | cleaner execute | 4 |
| `system_debloat_apply` | C, A | Apply catalog items (backups kept; Appx removal is marked not undoable) | debloat apply/revert | 4 |
| `system_power_plan_set` | C | Switch power plan | power_plans set_active | 4 |
| `system_restore_point` | C, A | Create a restore point | restore_point create | 4 |

Not offered to agents: driver updates, process kill/priority, display colour,
overlay and widget settings, removing power plans, emptying the Recycle Bin.

## Shell

| Tool | Tier | What | M |
|---|---|---|---|
| `run_command` | X | PowerShell (`-NoProfile -NonInteractive`) in a working folder inside a root; exact text shown for approval; timeout (default 120 s, max 30 min); stdout/stderr capped at 64 KB each; never elevated | 1 |

## Result shape

Every tool returns MCP `content` with one text block (a short human summary)
and `structuredContent` with the data. Change/Command tools return
`{ planId, state, summary, steps, result? }`. Errors are MCP tool errors with a
readable sentence (as the rest of the app does), never a Rust debug string.
