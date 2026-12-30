# Agents: decision records

Each record: context, decision, consequences. Product decisions were made by
the product owner; technical ones by the tech lead. Change a record only with
a new one that supersedes it.

## ADR-001 Pure logic in a new crate `core-agents`

**Context.** The app crate is Tauri wiring; domain logic lives in `core-*`
crates with their own tests.
**Decision.** Engine, tools, policy, store, runners and MCP glue go in
`crates/core-agents`. `crates/app/src/agents/` only wires Tauri, IPC, the HTTP
listener, the helper and background triggers.
**Consequences.** Most code is tested without a window. `core-agents` depends
on `core-files`, `core-cleaner`, `core-process`, `core-system`,
`core-debloat`, `core-metrics` (disks and SMART only, without NVML),
`core-model`, never on `tauri`. State that only the app knows, such as the
app's own debloat backups, is supplied by the app (T1.10).

## ADR-002 MCP over Streamable HTTP on 127.0.0.1, with `rmcp`

**Context.** Claude Code and OpenCode accept MCP servers as HTTP endpoints
with headers. The workspace has no HTTP server; Tauri already brings tokio.
**Decision.** Use `rmcp` (the official Rust MCP SDK) with its Streamable HTTP
server on axum, bound to `127.0.0.1` only. Default port 47615, configurable;
if taken, the next free port, and connected client configs are rewritten.
Every request needs `Authorization: Bearer <token>`. A request that carries an
`Origin` header is refused unless it is `http://127.0.0.1:<port>` or
`http://localhost:<port>` (browsers), and the `Host` must be
`127.0.0.1:<port>` or `localhost:<port>` (DNS rebinding).
**As built (T1.9):** `rmcp` 3.17 in session mode. The only HTTP surface is
POST, GET and DELETE on `/mcp`. Revoking a token also cancels that token's
calls in flight. `plan_status` and `history_recent` show only the caller's own
plans.
**Consequences.** New dependencies `rmcp`, `axum`, `tokio` (the version Tauri
uses). If `rmcp`'s server does not fit, the fallback is JSON-RPC by hand on
axum, behind the same `core_agents::mcp` interface (decided in T1.9).

## ADR-003 Three tiers and one path for every tool call

**Decision.** `Read` runs at once. `Change` builds a plan that needs approval
and is undoable where the operation allows. `Command` (shell and running
project scripts) always needs approval and is never undoable. A tool also
declares `needs_admin` and `network`. Every call: policy -> plan -> approval
-> execute -> journal -> audit, whatever the source.
**Consequences.** No tool may change anything outside `execute` of an
approved plan. Reviewers reject any PR where a `Change` or `Command` tool
touches the system in its planning code.

## ADR-004 The plan the user approved is the plan that runs

**Decision.** A plan is immutable once stored; approval refers to its id and
content hash. Before each step the executor re-checks the path policy and the
fingerprint (exists, size, mtime) taken at planning time. A mismatch stops
the plan with "changed since you approved it". Plans expire after 24 h in
Pending.
**Consequences.** No partial surprises; the agent may re-plan.

## ADR-005a Tool results stay small; a Change tool may have nothing to do

Every tool result an agent sees stays under 16 KB (ADR-015). Lists are cut at
their limit and at about 12 KB, and say `truncated`. `projects_run_check`
gives the agent the last 8 KB of each output stream. The full output, up to
64 KB per stream, is kept in the store for the History page.

A Change tool that finds nothing to change returns a normal Read-style result
("Nothing to sort in Downloads") instead of an error. Planning never changes
anything, so this doesn't open a way around approval.

## ADR-005b `run_command` as built (T1.8)

- **How the text reaches PowerShell.** Windows PowerShell 5.1 mangles
  multi-line and non-ASCII text on stdin. So the approved text travels as one
  ASCII line: printable characters stay in quoted strings and every other
  character becomes `[char]N`. That line rebuilds the text exactly and runs it
  with `[ScriptBlock]::Create`. This isn't hiding anything, since the user
  approves the plain text and no `-EncodedCommand` is used. A test proves the
  rebuilt text matches the original.
- **Exit code.** It is the script's own exit code, or 1 on a terminating
  error. A `Write-Error` leaves it alone, and the agent sees stderr.
- **Leftover processes.** Anything the command leaves running is killed when
  PowerShell exits (Job Object), so nothing outlives the approved command.
- **Folder-move scan limit.** Raised from 10,000 to 100,000 entries, with
  cancellation honoured (issue #52). Above the limit the move is refused.

## ADR-005 Waiting for approval: block with progress, else queue

**Decision.** Interactive: the tool call waits up to `approvalWaitMinutes`
(default 10) and sends MCP progress notifications every 15 s. Runs started by
the app set the client's tool timeout above that (Claude Code:
`MCP_TOOL_TIMEOUT`). On timeout the plan stays Pending and the call returns
"waiting for the user; plan <id> is in Pending; call `plan_status`". Background
runs never wait: the call returns "queued" at once.

## ADR-006 Runners started by the app use the app's tools only

**Context.** Product decision: built-in shell/edit tools would bypass
approvals, undo and audit.
**Decision.** Claude Code: `--strict-mcp-config`, an inline `--mcp-config`
with only `utility`, `--allowedTools mcp__utility__*`, `--disallowedTools`
for every built-in, `--permission-mode dontAsk`. OpenCode: a generated agent
whose permissions deny `*` and allow only the `utility` MCP tools (verified by
spike T2.1 against OpenCode 2.4). Ollama: only the registry's tools exist.
**Consequences.** A unit test per runner asserts the exact argument list. A
runner whose CLI changes its flags fails closed: if the lock-down cannot be
verified (`--help` probe), the runner is unavailable with a readable reason.

**Verified form (spike T2.1, #15).**

*OpenCode 2.4.2*, verified live: every built-in (`shell`, `read`, `write`,
`edit`, `execute`, `webfetch`, `subagent`) answered "No tool named … available"
and changed nothing, and the MCP tool worked.
- No files: the config goes in env `OPENCODE_CONFIG_CONTENT`, with
  `OPENCODE_DISABLE_PROJECT_CONFIG=1`.
- `opencode run --standalone --archived --format json -m <provider/model>
  --agent utility-locked`, prompt on stdin. The user's global config is
  loaded, by product decision: their providers and plugins work, and their own
  MCP servers are loaded but denied by the agent. `--standalone` is required: the
  background service doesn't see the env. `-m` is always passed, because the
  default free model can hit its limit (429).
- Agent permissions: deny `*`, then one explicit allow per tool
  (`utility_files_list`, ...), not `utility_*`, so a future built-in named
  `utility_…` can't slip in. The last matching rule wins.
- Server: `{"type":"remote","url":…,"headers":{"Authorization":"Bearer …"},
  "oauth":false,"codemode":false}`. `codemode:false` is needed; otherwise MCP
  tools are only reachable through `execute`, which the deny removes.
- Stream: one JSON object per line with `type` (`step_start`, `tool_use`,
  `text`, `step_finish`, `error`). The turn ends at the last `step_finish` with
  reason `stop`. There are hard timeouts and the process tree is killed,
  because 2 of about 10 test runs stalled.

*Claude Code 2.1.330*, from `--help` and the installed files only, not run:
`-p --output-format stream-json --verbose --strict-mcp-config --mcp-config
'{"mcpServers":{"utility":{"type":"http","url":…,"headers":{"Authorization":"Bearer
…"},"alwaysLoad":true,"timeout":<ms>}}}' --tools "" --allowedTools
"mcp__utility__*" --disallowedTools <built-ins> --permission-mode dontAsk`,
prompt on stdin, `MCP_TOOL_TIMEOUT` set above the approval wait.
- `--verbose` is required with stream-json.
- `--tools ""` turns the built-ins off; `dontAsk` denies anything not allowed.
- `alwaysLoad` keeps the tools from being deferred.
- Not yet verified: whether `--tools ""` also removes ToolSearch, and the real
  stream-json format. The parser is built from documented samples and the
  stand-ins.
- Connecting: `claude mcp add --transport http --scope user utility <url>
  --header "Authorization: Bearer <t>"`, and `claude mcp remove --scope user
  utility`.

## ADR-007 Administrator actions run in a one-time elevated helper

**Context.** Product decision; restarting the app would kill running agents.
**Decision.** The app's own exe with `--agent-elevated <pipe> <nonce>`,
started with `runas`. The plan travels over a named pipe whose DACL allows
only the current user, checked by the helper together with the nonce and the
parent's process id and image path. The helper accepts only the typed
elevated step kinds (services, startup HKLM, admin cleaner targets, debloat
items with admin privilege, restore point); it never runs shell commands. It
re-validates, executes, streams results, writes the journal through the app
and exits. One UAC prompt per approved plan.
**Consequences.** `run_command` never runs elevated. `docs/permissions.md`
L1 ("runs in an elevated helper that re-validates the request") matches.

## ADR-008 Path policy builds on `core_cleaner::paths`

**Decision.** `PathPolicy` uses `normalize`, `is_within` (case-insensitive,
component-wise), `has_reparse_point` from `core_cleaner::paths` (made `pub`
where needed), plus `core_files::analyze::is_system_dir`. Roots are resolved
with the Known Folder API (`SHGetKnownFolderPath`), so OneDrive-redirected
Desktop/Documents work. Always denied, even inside a root: `AppData`, `.ssh`,
`.gnupg`, `.aws`, `.azure`, `.kube`, `.claude`, `.codex`, `.config/opencode`,
`.t3`, browser profile folders, the app's own data folder, `*.kdbx`,
`.env*` files (read denied), Windows and Program Files.
Default roots: Downloads, Desktop, Documents (ReadWrite). The user adds
others, each Read or ReadWrite.

Added after review of T1.2:
- **OneDrive:** allowed, but nothing is ever downloaded (product decision;
  Desktop and Documents are OneDrive folders on the owner's PC). Cloud-file
  reparse points count as ordinary files and folders, while every other
  reparse point (symlink, junction, mount point) is refused. Agents may list,
  move and rename online-only files. Tools that read content call
  `content_is_local` first, which looks at attributes only, and skip
  online-only files with a reason.
- **Drive roots:** the system drive's root can't be a root; other drive roots
  can. `System Volume Information` and `$Recycle.Bin` are always denied.
- **Root resolution:** a root whose path passes through a link or junction
  (other than OneDrive) is refused, both when added and when loaded.
- **Overlap:** overlapping roots are refused.
- **Re-checking:** `check_write` repeats the root's final-path check on every
  call, while `check_read` relies on the check made at add and load time.
  `subst` and mapped network drives fail that check and can't be roots.
  Listing an online-only OneDrive folder may make OneDrive fetch the folder
  listing. That is metadata, so it is allowed.

**Moving whole folders** (product decision, after T1.5): a folder that
contains `.git`, `.env*` files or links may be moved or renamed whole, on the
same drive, after approval, and the move is undoable. A folder that contains
an always-denied config location (`.ssh`, `AppData`, `.claude`, browser
profiles, password files…) is never moved whole. Agents are never allowed to
read what's inside a denied location in either case.

**OneDrive boundary:** "inside OneDrive" means under a registered OneDrive
folder (`HKCU\Software\Microsoft\OneDrive\Accounts\*\UserFolder`). An item
there may not be moved out of it.

## ADR-009 Undo journal, manifest first

**Decision.** Each executed step writes its journal record (what, from, to,
fingerprint after) **before** the operation, marked `started`, then `done`.
File moves go to a free name, never overwrite; deletes go to the Recycle Bin
(`core_files::delete_to_recycle_bin`); cleaner work goes to the existing
quarantine; registry/service/startup changes reuse their existing backups
(`DebloatBackups`, `service-backups.json`, `RemovedEntry`). Undo checks the
item is still as the step left it and refuses otherwise.
**Consequences.** History can undo a whole plan or one step. A crash between
`started` and `done` is shown as "unsure, check" with the paths.

## ADR-010 Storage in SQLite with `user_version` migrations

**Decision.** `AgentStore` in `core-agents`, `rusqlite` (same version as
`core-storage`, bundled), WAL, `busy_timeout` 5000, schema versions through
`PRAGMA user_version`. Daily purge of runs, messages and finished plans older
than 30 days; saved tasks stay until deleted; journal entries stay while undo
is possible (30 days).

## ADR-011 Audit records name the actor

**Decision.** `AuditService::record` gets an `actor` argument (existing calls
pass `"user"`). Agents use `agent:<runner>:<run-id>` and, for external MCP
clients, `mcp:<client-name>`. Operations are named `agents.<tool>`, phase
`end`, risk from the tier (Read low, Change medium, Command/admin high).

## ADR-012 Runner processes: pipes, no console, never elevated

**Decision.** Runners start with `CREATE_NO_WINDOW` and piped stdin/stdout/
stderr. When the app itself is elevated, they start de-elevated as children of
Explorer: `core_system::user_process` is extended to pass pipe handles (spike
in T2.2). If that cannot be done safely, runners are unavailable while the app
is elevated, with a message saying why.

**As built (T2.2).** De-elevated start works:
- The three pipe ends are copied into Explorer and listed in
  `PROC_THREAD_ATTRIBUTE_HANDLE_LIST`. The child is created suspended with
  Explorer as its parent, checked not to be elevated, put in a Job Object
  (kill on close), then resumed. The copies in Explorer are closed right after
  the process is created.
- When Explorer can't be the parent, runners report "Agents can't start while
  the app runs as administrator: <why>".
- The child gets the app's environment minus the secrets the app owns.
- **Timeouts.** The overall limit is 30 minutes. The idle limit is the
  approval wait plus 2 minutes (`Timeouts::with_approval_wait`, which every
  runner must use), because a CLI is silent while the user decides.
- **No `.cmd` or `.bat` launchers**, because `cmd.exe` re-parses the
  arguments. A runner resolves an npm launcher to the program it starts: the
  quoted `.exe` (or `node.exe` plus script) in the launcher, accepted only if
  it sits inside the launcher's own folder. On the owner's PC `claude.exe` is
  native (winget), while `opencode.cmd` launches
  `node_modules\@opencode\cli\bin\opencode.exe`.
- A manual check from an elevated prompt is `scripts/test-runner-deelevated.ps1`.
  The product owner runs it in T5.4.

## ADR-013 Background triggers only while the app runs

**Decision.** Scheduler and folder watcher live in the app process (window or
tray). Schedules: daily/weekly at a time, or every N hours. Missed runs run
once at the next start. Folder watch with `ReadDirectoryChangesW` (the
`notify` crate), 30 s debounce, ignoring changes the journal says the agents
made themselves (no loops). One background run at a time per task.

## ADR-014 Widget bar talks to the app by command line only

**Decision.** `vendor/smooth` (GPL-3.0) gets a button/prompt box that starts
`windows-all-in-one-utility.exe --agent-prompt "<text>"` through its existing
program-start path. The app's single-instance handler forwards the argument to
the running app, which opens a quick-run window. Every change in
`vendor/smooth/CHANGES.txt`; no code is shared.

## ADR-015 Ollama loop

**Decision.** `reqwest` (async, rustls) to `http://127.0.0.1:11434/api/chat`
with `tools`, `stream: true`. The model list comes from `/api/tags`; only
models whose `/api/show` capabilities include `tools` can be picked. Limits:
max 30 tool steps per run, context trimming by dropping the oldest tool
outputs first, tool output capped at 16 KB per call. Address configurable,
loopback only by default.

## ADR-015a Ollama client as built (T3.1)

- **Blocking API, async inside.** The engine and the tool loop are
  synchronous, but `reqwest::blocking` can't be interrupted while it waits
  and has only a per-read timeout. The client owns a one-thread tokio runtime
  and races each request against the cancel flag (checked every 50 ms), an
  idle limit (default 120 s, long enough for Ollama to load a large model
  before the first byte) and an overall limit (default 15 min). Stopping
  closes the connection, which makes Ollama stop generating.
- **Address.** Only `http://` on exactly `127.0.0.1`, `localhost` or `[::1]`
  (any port) unless remote addresses are allowed; then `https://` too. No
  user info, path, query or fragment. Never a proxy, never a redirect.
- **Tool models.** `/api/show` per installed model, four at a time; models
  whose capabilities include `tools`, cached for 60 s.
- **Review answers.** Only those three loopback hosts are accepted, and a
  proxy is never used. A model whose `show` fails is left out, while a server
  that is down fails the whole call. The wait for the first chunk is 300 s,
  because a cold 27B model took about 70 s here and larger ones take longer.
  After that the idle limit is 120 s (T3.2 sets this).

## ADR-015b Ollama tool loop as built (T3.2)

- **Same engine, no MCP hop.** `OllamaRunner` runs the loop on a worker
  thread. Each tool call goes to `Engine::call_tool` with source
  `Run { run_id, runner: ollama }`, an interactive wait and the run's cancel
  flag. So the call is recorded and audited like an MCP call, and a waiting
  plan is denied when the run stops.
- **What the model sees.** The model gets the same thing an MCP client gets:
  the summary text, then the structured content as JSON. Errors start with
  `Error: `. Each answer is capped at 16 KB with a note. A test checks this
  against the MCP server's own result builder. Arguments that aren't a JSON
  object, and unknown tools, come back as error answers, and the run goes on.
- **Limits.** At most 30 tool calls per run, after which the run fails with a
  reason. `num_ctx` is the smaller of the model's context length and 32 K.
  Before each request the loop estimates the tokens (bytes / 3, tool list
  included). Over 80 % of the window, the oldest tool outputs become
  `[older tool output removed]`. The system prompt, the user's request and
  the newest round of tool outputs are kept.
- **Events.** One `AssistantText` per model turn (not per token, so the store
  keeps one message per turn), one `Thinking` per turn that thinks.

## ADR-016 Network use by tools

**Decision.** Only `projects_outdated` goes online, for read-only version
lookups (`npm outdated --json`, crates.io index API). It is marked `network`
and listed in the approval/audit detail. No tool downloads or installs
without a `Command`/`Change` approval.

## ADR-017 Codex is out of scope

Product decision. The `Runner` trait keeps it possible later.
