# Permissions

Privilege levels:

- **L0** — runs as the normal user, no elevation.
- **L1** — requires administrator; runs in an elevated helper that re-validates the request.
- **L2** — intentionally **not implemented** (dangerous or security-reducing).

| Operation | Level | Reversible | Notes |
|---|---|---|---|
| Read CPU/RAM/process metrics | L0 | n/a | `sysinfo` |
| Read network adapter counters | L0 | n/a | PDH / `GetIfTable2` |
| GPU telemetry (NVIDIA) | L0 | n/a | NVML, needs NVIDIA driver |
| Read CPU temperature (ACPI zone) | L0 | n/a | Best-effort system zone, not a CPU-package sensor; often absent on desktops |
| Read CPU temperature and power from MSI Afterburner | L0 | n/a | Reads the sensor values Afterburner shares while it runs; no driver is installed |
| Start as administrator at sign-in | L1 | n/a | Optional scheduled task with highest privileges. It runs a copy in Program Files, which standard programs can't modify; removed from Settings or by the uninstaller |
| Count a game's frames (overlay FPS) | L1 | n/a | Listens to Windows' own DirectX and graphics-kernel events (ETW), which Windows limits to administrators; never opens or injects into the game |
| Show pressed keys and mouse buttons (keyboard overlay) | L0 | n/a | Raw Input, no hooks, nothing injected; off by default; only the shown keys leave the input thread and nothing is stored. See [keyboard-overlay.md](keyboard-overlay.md) |
| Read disk predictive-failure flag | L0 | n/a | WMI `MSStorageDriver_FailurePredictStatus`; not a wear percentage |
| Read full SMART attributes | L1 | n/a | Requires admin/vendor tooling; not implemented |
| Start, stop and configure the widgets | L0 | Yes | A separate program that never runs elevated, also when the app does. See [widgets.md](widgets.md) |
| Hand shortcuts to the widgets over programs that run as administrator | L1 | n/a | A second process of the app (`--widget-keys`), only while the app runs as administrator and the widgets have key options on. It has a keyboard hook only while such a program is in front, and in full screen hands over Alt+Tab alone. Alt+Tab, the Windows key and what is pressed with it, and the volume keys go to the widgets, never what is typed. Nothing is logged or stored. See [widgets.md](widgets.md#safety) |
| Clean user `%TEMP%` | L0 | Quarantine | Preview + confirm |
| Empty Recycle Bin | L0 | No | Typed confirmation |
| Clean `C:\Windows\Temp` | L1 | No | Elevated helper |
| Clean `C:\Windows\Prefetch` | L1 | No | Affects load times only |
| Startup apps (HKCU Run, Startup folder) | L0 | Yes | Backup folder |
| Startup apps (HKLM, scheduled tasks) | L1 | Yes | Registry export |
| Remove per-user Appx | L0 | Partial | Manifest backup |
| Remove provisioned Appx | L1 | Often reinstall | Typed confirmation |
| HKCU customization tweaks | L0 | Yes | Hive backup |
| HKLM tweaks / services | L1 | Yes | Hive backup, typed confirmation |
| Agents: MCP server on `127.0.0.1` | L0 | n/a | Loopback only, bearer token, `Origin`/`Host` checked; off with *Agent settings > MCP server*. See [agents.md](agents.md) |
| Agents: connect Claude Code / OpenCode | L0 | Yes | `claude mcp add/remove --scope user utility`; OpenCode: only `mcp.servers.utility` in `opencode.json`, backup `opencode.json.before-utility` once; each client its own token, revoked on disconnect |
| Agents: `roots_list`, `plan_status`, `history_recent` | L0 | n/a | Read; an agent sees only its own plans |
| Agents: `files_list`, `files_search`, `files_stat`, `files_read_text`, `files_largest`, `files_duplicates` | L0 | n/a | Read, inside the allowed folders only; secret locations always denied; text only, 64 KB by default; online-only OneDrive files skipped, never downloaded |
| Agents: `files_mkdir` (step `files.mkdir`) | L0 | Yes | Plan + Allow; undo removes the folder if still empty |
| Agents: `files_move`, `files_sort` (steps `files.move`, `files.mkdir`) | L0 | Yes | Plan + Allow; never overwrites (free name); nothing moved out of OneDrive; fingerprints re-checked before each step |
| Agents: `files_rename` (step `files.rename`) | L0 | Yes | Plan + Allow |
| Agents: `files_recycle` (step `files.recycle`) | L0 | Recycle Bin | Plan + Allow, marked risky; only to the Recycle Bin, refused if Windows would delete for good; restored from the Recycle Bin, not by the app's Undo |
| Agents: `projects_find`, `projects_git_status`, `projects_summary` | L0 | n/a | Read; git with read-only subcommands only |
| Agents: `projects_outdated` | L0 | n/a | Read, **network**: package names to npm / crates.io |
| Agents: `projects_run_check` (step `projects.run_check`) | L0 | No | Command: Allow showing the exact command line; the project's own check in its folder; never elevated; output capped |
| Agents: `run_command` (step `shell.run`) | L0 | No | Command: Allow, then a second confirmation with the exact text; PowerShell `-NoProfile -NonInteractive` in an allowed folder; refused while the app is elevated; timeout 120 s (max 30 min); output capped; process tree ended on timeout |
| Agents: `system_overview`, `system_startup_list`, `system_services_list`, `system_processes_list`, `system_cleaner_scan`, `system_debloat_state`, `system_disk_health` | L0 | n/a | Read; only the listing and planning functions of the pages |
| Agents: `system_startup_set` (step `system.startup_set`), user entries (HKCU Run, Startup folder) | L0 | Yes | Plan + Allow; re-checks the entry is still as planned; undo switches it back |
| Agents: `system_startup_set` (step `system.startup_set`), machine entries (HKLM Run) | L1 | Yes | Elevated helper; otherwise as above |
| Agents: `system_service_set` (steps `system.service_start_type`, `system.service_control`) | L1 | Yes (a restart: no) | Elevated helper; protected services refused; original start type saved in `service-backups.json` (shared with the Services page) before the change; undo restores the start type or state |
| Agents: `system_clean` (step `system.clean`), user categories | L0 | Quarantine | Plan + Allow; files older than an hour at planning time, at most 10,000 per category; undo restores from the quarantine; the Recycle Bin is refused |
| Agents: `system_clean` (step `system.clean`), Windows folders (Windows temp, Prefetch, Windows Update, Delivery Optimization, logs) | L1 | Quarantine | Elevated helper; otherwise as above; undo refuses quarantine notes that point outside the category's folders |
| Agents: `system_debloat_apply` (step `system.debloat_apply`), standard items | L0 | Yes / Appx: No | Plan + Allow; backups in `DebloatBackups` first; undo reverts only what the catalog item changes; app removal marked not undoable |
| Agents: `system_debloat_apply` (step `system.debloat_apply`), elevated items (HKLM, scheduled tasks) | L1 | Yes | Elevated helper; otherwise as above |
| Agents: `system_power_plan_set` (step `system.power_plan_set`) | L0 | Yes | Plan + Allow; refused while a plan is pinned on the Power page (never unpinned for the agent); undo switches back to the previous plan |
| Agents: `system_restore_point` (step `system.restore_point`) | L1 | n/a | Elevated helper; a safety net, never undone |
| Agents: administrator steps | L1 | Per step | One-time elevated helper (`--agent-elevated`) after Allow and one UAC prompt per plan; plan over a user-only named pipe with a nonce, checked against the parent process; only allowlisted step kinds (`system.startup_set`, `system.service_control`, `system.service_start_type`, `system.clean`, `system.debloat_apply`, `system.restore_point`) whose handler needs admin for that step, never commands; re-validates, then exits |
| Disable Defender / security policy | **L2** | — | **Never implemented** |

> This table is maintained by hand today and will be generated from operation IDs
> in a later phase so it cannot drift from the code.
