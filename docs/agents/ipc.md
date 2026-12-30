# Agents: IPC commands and events

The frontend's interface to the agents engine (task T1.10), for the Agents
pages (task T1.11). Code: `crates/app/src/agents/ipc.rs` (commands),
`events.rs` (events), `mcp.rs` (server status). Design: see
[architecture.md](architecture.md); decisions in [decisions.md](decisions.md).

Conventions:

- Arguments are camelCase (Tauri's default: `planId` for `plan_id`).
- Every command returns a promise; failures reject with **one readable
  sentence** (a string), e.g. `"That is not the id of a plan."`.
- Every argument is checked: plan ids must be canonical lower-case UUIDs,
  hashes 64 lower-case hex characters, folders absolute local paths
  (`C:\...`), limits and lengths within the bounds given below.
- If the agents engine could not be opened (database or policy problem),
  every command except `agents_status` rejects with
  `"Agents are not available: <reason>"`; `agents_status` reports it.
- Approve, deny and undo exist **only** here, in the app's own window. The
  MCP server offers no such path.

## Shared shapes

```ts
type PlanState = 'pending' | 'approved' | 'denied' | 'expired' | 'executing' | 'done' | 'failed';
type Risk = 'low' | 'medium' | 'high';
type Undoable = 'yes' | 'partly' | 'no';
type StepStatus = 'notRun' | 'running' | 'unsure' | 'done' | 'failed' | 'undone';
type RunnerKind = 'claudeCode' | 'openCode' | 'ollama';

type Source =
  | { kind: 'external'; client: string }          // MCP client in a terminal
  | { kind: 'run'; runId: string; runner: RunnerKind }; // run started by the app

interface StepView {
  index: number;          // from 0
  kind: string;           // e.g. 'files.move'
  describe: string;       // one sentence for the dialog
  risk: Risk;
  undoable: boolean;
  status: StepStatus;     // 'unsure': the app stopped mid-step, check by hand
  error: string | null;
  command: CommandView | null; // set for steps that run a command
}

interface CommandView {   // from the step's handler (StepHandler::command_text)
  text: string;           // the exact command line that runs; show verbatim
  cwd: string;            // the folder it runs in
}

type Tier = 'read' | 'change' | 'command';

interface PlanView {
  planId: string;
  tool: string;           // the tool that made it, e.g. 'files_move'
  tier: Tier;             // from the tool's spec; a tool the app no longer
                          // has comes as 'command' (fail safe)
  interactive: boolean;   // an agent's call is blocked waiting for this
                          // answer now; false for queued/background plans
  summary: string;        // e.g. 'Move 38 files from Downloads into 5 folders'
  source: Source;
  actor: string;          // 'mcp:<client>' or 'agent:<runner>:<runId>'
  state: PlanState;
  steps: StepView[];
  needsAdmin: boolean;    // Allow button says "Allow (admin prompt)"
  risk: Risk;             // highest step risk
  undoable: Undoable;
  createdMs: number;      // ms since the Unix epoch
  expiresMs: number;      // pending plans expire 24 h after creation
  decidedMs: number | null;
  decidedBy: string | null; // 'user', 'system' (expiry), ...
  error: string | null;   // why it failed
  hash: string;           // pass to agents_approve
}

interface StepReport {    // as the executor reports it
  index: number;
  describe: string;
  undoable: boolean;
  status: StepStatus;
  error: string | null;
}

interface ExecutionReport {
  planId: string;
  state: 'done' | 'failed';
  steps: StepReport[];
  error: string | null;   // why the plan stopped
  result: unknown | null; // what the tool stored as its result
}

interface UndoReport {
  undone: number[];       // step indexes, in the order undone
  skipped: number[];      // done steps that cannot be undone
}

interface AgentRoot { path: string; access: 'read' | 'readWrite' }
interface SkippedRoot { name: string; reason: string } // reason is a sentence

interface ServerStatus {
  enabled: boolean;       // settings.agents.enabled
  running: boolean;
  port: number | null;    // may be after the configured port if that was taken
  url: string | null;     // 'http://127.0.0.1:<port>/mcp' while running
  error: string | null;   // why it could not start
}
```

Plans show the step descriptions, not raw tool arguments or step
parameters.

## Commands

| Command | Arguments | Returns |
|---|---|---|
| `agents_status` | none | `StatusView` |
| `agents_pending` | none | `PendingView` |
| `agents_plan` | `planId: string` | `PlanView` |
| `agents_approve` | `planId: string, hash: string` | `ApproveView` |
| `agents_deny` | `planId: string, reason?: string \| null` | `PlanView` (now `denied`) |
| `agents_history` | `limit?: number \| null` (1-500, default 50) | `HistoryView` |
| `agents_undo_plan` | `planId: string` | `UndoReport` |
| `agents_undo_step` | `planId: string, index: number` (0-4999) | `UndoReport` |
| `agents_roots_set` | `roots: AgentRoot[]` (at most 64) | `RootsView` |
| `agents_token_rotate` | none | `null` |
| `agents_connection_info` | none | `ConnectionInfo` (**secret**) |
| `agents_server_restart` | none | `ServerStatus` |

```ts
interface StatusView {
  available: boolean;     // false: the engine could not be opened
  error: string | null;   // why not
  enabled: boolean;
  server: ServerStatus;
  url: string | null;     // same as server.url
  roots: AgentRoot[];     // the folders in force
  skippedRoots: SkippedRoot[]; // stored folders that could not be used now
  pendingCount: number;
}

interface PendingView {
  plans: PlanView[];      // oldest first
  tampered: number;       // plans changed outside the app; never approvable
  unreadable: number;
}

interface HistoryView {
  plans: PlanView[];      // newest first
  tampered: number;
  unreadable: number;
}

type ApproveView =
  | { kind: 'handedToAgent'; planId: string } // the agent's waiting call runs it
  | { kind: 'executed'; report: ExecutionReport }; // nobody waited; it ran now

interface RootsView {
  roots: AgentRoot[];     // what is now stored and in force (normalised)
  skipped: SkippedRoot[]; // refused, with reasons; not stored
}

interface ConnectionInfo {
  url: string | null;     // null while the server is not running
  token: string;          // the bearer token: show masked, copy on request
}
```

Notes per command:

- **`agents_approve`**: `hash` is the `hash` of the `PlanView` the user was
  shown; a plan that changed since is refused. It may take a while (the
  plan runs on a background thread); show progress from the `agents://step`
  events. A failed step is not an error: the result is `executed` with
  `report.state = 'failed'` and `report.error`.
- **`agents_deny`**: `reason` is trimmed, at most 500 characters, without
  line breaks; empty means none. The agent is told the reason.
- **`agents_undo_plan` / `agents_undo_step`**: refused with a sentence when
  the item is no longer as the step left it.
- **`agents_roots_set`**: replaces the whole list. Each path must be a full
  local path (`C:\...`; no UNC, `\\?\`, relative or drive-relative paths).
  The path policy then checks each folder (exists, not a link, not a system
  or secret folder, not the system drive's root, no overlap); refused ones
  come back in `skipped` and are not stored. An empty list removes every
  folder (agents can then use none; the defaults are not restored).
- **`agents_token_rotate`**: the old token stops working at once, including
  for connected clients, which must be connected again.
- **`agents_connection_info`**: **returns the secret token.** Call it only
  for the Connect page, never log it, never keep it in a store that is
  persisted.
- **`agents_server_restart`**: applies `settings.agents.enabled` and
  `mcpPort` as saved: stops the server if disabled, otherwise (re)starts it.
  Call it after changing either through `update_settings`.
  `approvalWaitMinutes` applies to the next request without a restart.

## Client connections (T1.12)

Code: `crates/app/src/agents/connect.rs`, `crates/core-agents/src/connect/`.

| Command | Arguments | Returns |
|---|---|---|
| `agents_clients` | none | `ClientView[]` (Claude Code, then OpenCode) |
| `agents_connect` | `client: 'claudeCode' \| 'openCode'` | `ClientView` |
| `agents_disconnect` | `client: 'claudeCode' \| 'openCode'` | `ClientView` |

```ts
interface ClientView {
  client: 'claudeCode' | 'openCode';
  title: string;            // 'Claude Code' / 'OpenCode'
  installed: boolean;       // the program was found on PATH
  path: string | null;
  version: string | null;   // first line of --version
  connected: boolean;       // `utility` is configured in the client
  url: string | null;       // the URL it is configured with
  urlMatches: boolean;      // ...is the server's URL now
  configPath: string | null; // OpenCode's opencode.json
  lastError: string | null; // why the last connect/disconnect failed
}
```

- **`agents_connect`** needs the server running (its URL is written into the
  client). Each client gets a token of its own (actor `mcp:claude-code` /
  `mcp:opencode`); connecting again replaces it and revokes the old one.
  Claude Code: `claude mcp add --transport http --scope user utility <url>
  --header "Authorization: Bearer <token>"` (an existing entry is removed
  first). OpenCode: `mcp.servers.utility` in `opencode.json`, edited in place
  (JSONC with comments and trailing commas is fine; only our entry changes,
  every other byte stays; backup `opencode.json.before-utility` made once;
  a file that doesn't parse is refused). Takes a few seconds; audited
  (`agents.connect`, actor `user`).
- **`agents_disconnect`** removes only the `utility` entry and revokes the
  client's token, also when the client's config could not be changed (the
  error is returned). Audited (`agents.disconnect`).
- When the server starts on another port than a client the app connected
  uses, that client is moved to the new URL with its token before
  `agents://server` is sent. Clients the app did not connect are never
  touched; the Connections card tells the new address for them when
  `server.port` differs from `settings.agents.mcpPort`.
- `agents_clients` runs `claude --version`, `claude mcp get utility` and
  `opencode --version` / `opencode debug paths` (hidden, with timeouts):
  call it when the card is shown, not in a loop.

## Settings

`AppSettings.agents` (`get_settings`, `update_settings`):

```ts
interface AgentSettings {
  roots: AgentRoot[] | null; // null until the first start stores the defaults
  mcpPort: number;           // 1024-65535, default 47615
  approvalWaitMinutes: number; // 1-60, default 10
  enabled: boolean;          // default true; the MCP server runs only when true
}
```

`update_settings({ patch: { agents: { mcpPort, approvalWaitMinutes, enabled } } })`
changes those three (each optional); out-of-range values are refused. `roots`
in a patch is **ignored**: folders change only through `agents_roots_set`.

## Events

Payloads are camelCase and carry ids, states and summaries only (no file
contents, arguments or tokens); fetch details with `agents_plan`.

| Event | Payload | When |
|---|---|---|
| `agents://plan-submitted` | `{ planId, tool, summary, actor, stepCount, needsAdmin, risk, createdMs, expiresMs, interactive }` | A plan waits for the user; open the ApprovalDialog when `interactive` and the window is focused |
| `agents://plan-decided` | `{ planId, state }` (`approved`, `denied`, `expired`) | A pending plan was decided |
| `agents://step` | `{ planId, index, phase: 'started' \| 'finished', error: string \| null }` | A step starts or ends |
| `agents://plan-finished` | `{ planId, state }` (`done`, `failed`) | A plan finished executing |
| `agents://undo-finished` | `{ planId, index, error: string \| null }` | One step's undo worked or was refused |
| `agents://server` | `ServerStatus` | The MCP server started, stopped or failed |

## The approval dialog decides from these fields only

- **Command confirmation:** shown if and only if `tier === 'command'`. It
  lists every step with `command.text` verbatim (monospaced) and its
  `cwd`. A step of a command plan without `command` can't be confirmed, so
  "Run it" stays disabled. Nothing is guessed from risk, undoability, tool
  names or the `describe` text.
- **Popping up:** the dialog opens for a submitted plan with
  `interactive: true` while the window is focused, whoever the actor is;
  other plans wait in Pending.

## Known gaps (found while building the frontend, T1.11)

- There is no folder picker command; folders are typed as paths and checked
  by `agents_roots_set`.

When a plan is submitted while the main window is hidden, minimised or not
focused, and `desktopNotifications` is on, the app also shows a Windows
notification "Approval needed: An agent wants to: &lt;summary&gt;".
