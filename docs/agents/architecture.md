# Agents: architecture

Status: design, branch `feat/agent-automation`. Decisions and their reasons are
in [decisions.md](decisions.md), tools in [tools.md](tools.md), the security
model in [security.md](security.md), the work in [plan.md](plan.md).

## What it is

AI agents can look after the PC through the app: sort folders, check projects,
run the app's own system features and, with approval, shell commands. Two ways
in, one set of tools:

1. **The app is an MCP server.** Claude Code or OpenCode, started by you in a
   terminal, connect to `http://127.0.0.1:<port>/mcp` and get the app's tools.
2. **The app drives agents.** The Agents page, saved tasks, schedules, folder
   watches and the widget bar start a run with one of three runners:
   Claude Code, OpenCode, or the app's own loop against Ollama.

Whichever way a tool is called, it goes through the same path:
**policy check -> plan -> approval -> execute -> journal (undo) -> audit**.

## Fixed requirements (from the product owner)

| Topic | Decision |
|---|---|
| Runners | Claude Code, OpenCode, Ollama. Codex is out of scope |
| Connection | Both: app as MCP server, and app launching runners |
| Runner tools | App tools only: a runner started by the app has its built-in shell/edit tools turned off |
| Abilities | Files and folders, project checks, the app's system features, any shell command |
| Approval | Reads run freely; every change shows a preview and needs Allow; shell commands always ask |
| Background tasks | Read-only work runs; changes are queued; a Windows notification says so; nothing changes until approved |
| Triggers | Agents chat page, saved tasks on a schedule, widget bar, folder watch |
| Scheduling | Only while the app runs (window or tray); missed runs run at the next start |
| Default folders | Downloads, Desktop, Documents. Others, `repos` included, are added by the user |
| Administrator | An approved action that needs admin runs in a one-time elevated helper (UAC prompt), the app keeps running |
| History | Conversations, tool calls and output kept on this PC for 30 days |
| Network in tools | Read-only version lookups (crates.io, npm registry) allowed for project checks |
| Ollama | The app's own tool-calling loop, any local model with tool support |

## Components

```
 Claude Code / OpenCode (terminal)        Agents page, tasks, schedules, watches, widget bar
              |  MCP (HTTP, bearer token)            |  Tauri IPC (agents_*)
              v                                      v
 +------------------------------ crates/app -------------------------------+
 |  agents::mcp (HTTP server)   agents::ipc   agents::runs   agents::bg    |
 |        \______________________   |   ______________/        (scheduler,|
 |                                  v  v                         watcher)  |
 |                      core_agents::Engine                                |
 |     ToolRegistry -> PathPolicy -> Planner -> ApprovalQueue -> Executor  |
 |                                    |              |            |        |
 |                                AgentStore (SQLite)   Journal (undo)     |
 |                                                         AuditService    |
 +---------|-----------------------------|---------------------------------+
           | spawn (pipes, never elevated)   | runas, one plan, then exits
           v                                 v
   claude -p / opencode run         windows-all-in-one-utility.exe --agent-elevated
   (stand-ins in tests)             (elevated helper)
           \--- Ollama loop runs in process: core_agents::runner::ollama -> 127.0.0.1:11434
```

### New crate `crates/core-agents` (no Tauri)

Pure logic, unit-testable, Windows calls behind small traits.

- `tool` — the `Tool` trait, `Tier` (Read, Change, Command), `ToolSpec` (name,
  description, JSON schema, tier, needs_admin, network), `ToolCtx` (run id,
  source, policy, cancel flag).
- `registry` — the list of tools; filters per source (an MCP client sees the
  same tools as a runner).
- `policy` — `PathPolicy`: allowed roots (each Read or ReadWrite), the
  always-denied list, normalisation. Builds on `core_cleaner::paths`.
- `plan` — `Plan` (id, run id, tool, arguments, human summary, list of
  `Step`s, `Fingerprint`s of what it touches, needs_admin, created/expires),
  `Step` variants per operation kind.
- `approval` — `ApprovalQueue`: pending/approved/denied/expired/executed,
  waiters (interactive calls block on a decision), queue mode for background
  runs, events out.
- `exec` — `Executor`: re-checks policy and fingerprints, runs steps, writes
  the journal before each step, stops on the first failure.
- `journal` — the undo journal (what was done, how to reverse it, checks that
  the target is still as left).
- `store` — `AgentStore` on SQLite (`agents.sqlite3` in the app data folder):
  runs, messages, tool calls, plans, journal, saved tasks; `PRAGMA
  user_version` migrations; 30-day purge.
- `tools/` — `files`, `projects`, `system`, `shell` (see [tools.md](tools.md)).
- `runner/` — the `Runner` trait, `claude`, `opencode` (spawn + stream parse),
  `ollama` (HTTP client + tool loop), `standin` support for tests.
- `mcp` — the whole MCP server: protocol (tool list, call, progress
  notifications), the HTTP listener on `127.0.0.1`, token and Origin/Host
  checks. It is here rather than in the app so it can be tested without Tauri
  (decided at T1.9).

### `crates/app/src/agents/` (Tauri wiring)

- `mod.rs` — `AgentsState` managed in `setup`, started after the other
  `manage` calls, stopped on `RunEvent::Exit`.
- `mcp.rs` — starts and stops `core_agents::mcp` on Tauri's runtime, and
  provides the tokens (external client and per-run) and the current path
  policy.
- `ipc.rs` — `agents_*` commands for the frontend.
- `runs.rs` — starts and stops runs, streams their events, cancellation.
- `bg.rs` — scheduler and folder watcher (tray-time only).
- `elevated.rs` — the `--agent-elevated` helper mode and its client.
- `connect.rs` — connect/disconnect Claude Code and OpenCode to the MCP server.

### Frontend `frontend/src/components/agents/`

A fourth sidebar mode, **Agents**, with pages: **Chat** (runs), **Pending**
(approvals), **Tasks** (saved, scheduled, watched), **History** (what agents
did, with Undo), **Settings** (folders, connections, runners, Ollama model,
limits). A global `ApprovalDialog` appears over any page for interactive runs.

### Widget bar (`vendor/smooth`, GPL-3.0)

Stays a separate program. It gets a prompt box/button that starts the app's
exe with `--agent-prompt <text>`; the single-instance handler forwards it to
the running app. No code moves between the two projects.

## Main flows

### A change requested by an agent (interactive)

1. Runner calls `files_move` (MCP or in-process).
2. Registry finds the tool; `PathPolicy` checks every path (refusal = error to
   the agent, audit `Denied`).
3. The tool builds a `Plan`: steps plus fingerprints (path, size, mtime) of
   each source. Nothing is changed yet.
4. `ApprovalQueue` stores it (`agents://pending` event). The UI shows the
   `ApprovalDialog` with the summary and every step.
5. The tool call waits for the decision, sending MCP progress notifications so
   the client does not time out. If the wait passes the limit (default 10
   minutes) the plan stays in **Pending** and the agent is told so.
6. Allow -> `Executor` re-checks policy and fingerprints (anything changed
   since the preview -> refuse, no partial surprise), writes a journal entry,
   performs the step, repeats. Deny -> the agent is told it was denied.
7. Result to the agent; audit record (actor `agent:<runner>:<run>`); History
   shows it with Undo.

### Background task (schedule or folder watch)

Same as above, but the queue is in **queue mode**: the change tool returns at
once with "queued as plan <id> for the user to review"; the run finishes its
read-only work; one Windows notification per run ("Sort Downloads: 38 moves
ready to review"); clicking it opens **Pending**.

### Needs administrator

The plan is marked `needs_admin`. The dialog's Allow button says "Allow (admin
prompt)". On Allow the app writes nothing to disk for the helper: it starts its
own exe elevated with `--agent-elevated <pipe-name> <nonce>`, sends the plan
over a named pipe only the helper may open, the helper re-validates it, runs
the steps (only the elevated operation kinds it knows; never shell commands),
streams results back and exits. See [security.md](security.md#elevated-helper).

### Runner started by the app

`runs.rs` creates a run id and a per-run MCP token, then:

- **Claude Code:** `claude -p --output-format stream-json --verbose
  --strict-mcp-config --mcp-config <inline json with the run's token>
  --allowedTools mcp__utility__* --disallowedTools <all built-ins>
  --permission-mode dontAsk`, prompt on stdin.
- **OpenCode:** `opencode run --format json --agent utility-locked ...` with a
  generated agent definition that denies every built-in action and allows only
  the `utility` MCP server (exact form fixed by spike task T2.1).
- **Ollama:** no process; `core_agents::runner::ollama` calls `/api/chat` with
  the tools as JSON schemas and runs each tool call through the same engine.

Processes are started with pipes, without a console window, and never with
the app's admin rights (if the app runs as administrator they are started
de-elevated). Stop = kill the process tree and revoke the run's token.

## Storage

| What | Where | Kept |
|---|---|---|
| Runs, messages, tool calls, plans, journal, tasks | `<data>/agents.sqlite3` | 30 days, purged daily (tasks until deleted) |
| MCP token for external clients | `<data>/agents.token` | until rotated in Settings |
| Agent settings | `settings.json` (`agents` object) | |
| Backups of client configs | next to each config, `*.before-utility` | until disconnected |
| Audit | existing `audit.jsonl` | as today |

`<data>` is the app's existing data folder (`data_dir` in `crates/app/src/lib.rs`).
