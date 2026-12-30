# Agents: plan

Five milestones on `feat/agent-automation`. Each task becomes one GitHub issue
and one PR into that branch (see [team-workflow.md](team-workflow.md)).
"Needs" lists the tasks that must be merged first. "Owns" lists the files a
task may create or change; two tasks running at the same time never own the
same file. Shared files (`crates/app/src/lib.rs`, `Cargo.toml`s, `routes.ts`,
`bridge.ts`, `types/models.ts`) are touched in small, separate commits and
merged by the tech lead in order.

## Status

| Milestone | Done | Open |
|---|---|---|
| M0 | T0.1, T0.2, T0.3 | - |
| M1 | T1.1-T1.12, T1.14 (merged into `feat/agent-automation`); T1.13 docs ([../agents.md](../agents.md), permissions, threat model, changelog) | - |
| M2 | T2.1 (spike, ADR-006), T2.3 (job cancellation) | T2.2, T2.4-T2.7 |
| M3-M5 | - | all |

As built in M1: the MCP server lives in `core-agents` (T1.9), `run_command`
is offered to agents (T1.8), the elevated helper runs only allowlisted step
kinds (none in M1; T4.5 allowlisted the six system change kinds that can
need admin), and each connected client has its own token (T1.12).

## M0 Setup (tech lead)

| Id | Task | Done when |
|---|---|---|
| T0.1 | Design docs (this folder) | Reviewed by the product owner |
| T0.2 | PR checks also run for PRs into `feat/agent-automation` | `pr.yml` triggers on it; marked "drop before upstream" |
| T0.3 | Labels, milestones, issues, project board | Every task below has an issue on the fork |

## M1 Engine, MCP server, approvals, tools

| Id | Task | Needs | Owns | Done when |
|---|---|---|---|---|
| T1.1 | `core-agents` skeleton: `Tool`, `Tier`, `ToolSpec`, `ToolCtx`, `ToolRegistry`, `Plan`, `Step`, `Fingerprint`, errors (thiserror), README.txt files | - | `crates/core-agents/**` (skeleton), workspace `Cargo.toml` | Builds; registry unit tests; doc comments on every public item |
| T1.2 | `PathPolicy`: roots (Read/ReadWrite), Known Folder resolution, always-denied list, normalisation on top of `core_cleaner::paths` (make needed items `pub`) | T1.1 | `core-agents/src/policy*`, `core-cleaner/src/paths.rs` (visibility only) | Refusal tests: `..`, junction, symlink, UNC, `\\?\`, 8.3 name, case, secret folders, outside root, write to Read root |
| T1.3 | `AgentStore`: SQLite schema (runs, messages, tool_calls, plans, journal, tasks), `user_version` migrations, 30-day purge | T1.1 | `core-agents/src/store*` | Migration from empty and from v1; purge test; in-memory test store |
| T1.4 | `ApprovalQueue` + `Executor` + journal: states, waiters with timeout, queue mode, fingerprint re-check, journal started/done, undo of a plan or step, events trait | T1.1, T1.3 | `core-agents/src/{approval,exec,journal}*` | Tests: approve, deny, expire, timeout -> still pending, changed-since-approval refused, crash between started/done shows "unsure", undo refused when target changed |
| T1.5 | File tools (R and C) from [tools.md](tools.md) | T1.2, T1.4 | `core-agents/src/tools/files*` | Each tool tested in a temp root; moves never overwrite; recycle only to bin; sort rules tested |
| T1.6 | Project tools incl. `projects_outdated` (N) and `projects_run_check` (X) | T1.2, T1.4 | `core-agents/src/tools/projects*` | Tests on fixture repos made in temp dirs; git invoked only with read-only subcommands (allowlist test); network test `#[ignore]` |
| T1.7 | System tools, read-only set | T1.1 | `core-agents/src/tools/system*` | Each returns structured data; live tests gated like `core-system/tests` |
| T1.8 | `run_command` (X) | T1.2, T1.4 | `core-agents/src/tools/shell*` | Timeout, caps, cwd inside root, never elevated, exit code returned; tests with harmless commands |
| T1.9 | MCP server: `rmcp` glue in `core-agents/src/mcp*`, HTTP listener in `app/src/agents/mcp.rs`, token, per-run tokens, Origin/Host checks, progress notifications, port selection | T1.1, T1.4 | those files, `crates/app/Cargo.toml` | Integration test: a test client lists tools and calls one; refusals for missing token, bad Origin, bad Host |
| T1.10 | App wiring: `AgentsState`, startup/shutdown, `agents_*` IPC (pending, approve, deny, history, undo, roots, server status, token rotate), events `agents://...`, audit `actor` argument, settings `agents` object | T1.4, T1.9 | `app/src/agents/{mod,ipc}.rs`, `app/src/audit.rs`, `app/src/settings.rs`, `app/src/lib.rs` | `cargo test`; every command validates input; existing audit calls pass `"user"` |
| T1.11 | Frontend: Agents mode in the sidebar; Pending page; global ApprovalDialog; History with Undo; Agents settings (folders, server, token); `agentMocks.ts`; tests | T1.10 (types can start from the IPC spec in the issue) | `frontend/src/components/agents/**`, `frontend/src/stores/agents*`, `frontend/src/lib/agentMocks.ts`, `frontend/src/types/agents.ts`, shared files in small commits | typecheck, lint, tests; works under `?mockBridge=1`; design system rules of AGENTS.md |
| T1.12 | Connect/disconnect Claude Code (`claude mcp add --transport http --scope user ...`) and OpenCode (merge into `mcp.servers` of its config with backup); detection of installed CLIs | T1.9 | `app/src/agents/connect.rs`, `core-agents/src/connect*` | Tests on temp config dirs: add, re-add, remove, keeps user's other servers, backup made once |
| T1.13 | Docs: `docs/agents.md` (user guide), rows in `permissions.md`, rows and boundaries in `threat-model.md`, CHANGELOG `[Unreleased]`, credits for new GitHub projects used | T1.5-T1.12 | docs | `check-docs.ps1`, `check-readmes.ps1` pass |
| T1.14 | Elevated helper (`--agent-elevated`), pipe protocol, client in the executor | T1.4 | `app/src/agents/elevated.rs`, `core-agents/src/elevated*` | Protocol unit tests; manual test script `scripts/test-agent-elevated.ps1` |

## M2 Runners and the Chat page

| Id | Task | Needs | Done when |
|---|---|---|---|
| T2.1 | Spike: lock down OpenCode 2.4 to the `utility` MCP tools; confirm Claude Code flags by `--help` probe | M1 | Written result in the issue; the exact config/flags go into ADR-006 |
| T2.2 | `Runner` trait, process spawning with pipes and no console, de-elevated spawn with pipes (extend `core_system::user_process`), cancellation, per-run tokens | M1 | Tests with stand-in runner exes |
| T2.3 | Job cancellation in `app/src/jobs.rs` (generic cancel flag + `job_cancel` command) | - | Existing jobs unchanged; test |
| T2.4 | Claude Code runner: args, stream-json parser, `MCP_TOOL_TIMEOUT`, session id kept | T2.1, T2.2 | Parser tests on recorded streams; stand-in exe test; **no live Claude runs** |
| T2.5 | OpenCode runner: generated locked agent, `--format json` parser | T2.1, T2.2 | Parser tests; one live test `#[ignore]` (allowed on this PC) |
| T2.6 | Stand-in CLIs (`crates/core-agents/tests/standins/`) that replay recorded streams and call the MCP server | T2.2 | Used by T2.4/T2.5/T2.7 tests |
| T2.7 | Chat page: pick runner/model/folders, streaming transcript, tool-call cards with inline approvals, Stop, run list | T2.4 or T2.5 | Frontend tests; mock stream |

## M3 Ollama

| Id | Task | Needs | Done when |
|---|---|---|---|
| T3.1 | Ollama client: `/api/tags`, `/api/show` capability filter, `/api/chat` streaming with tools | M1 | Tests against a mock HTTP server |
| T3.2 | Tool loop: step limit, context trimming, output caps, cancellation, through the same engine | T3.1, T2.2 | Unit tests with a scripted fake model; live test `#[ignore]` with the local Qwen model |
| T3.3 | Settings and picker: address (loopback default), model, limits | T3.1, T2.7 | Frontend tests |

## M4 Automation and system changes

| Id | Task | Needs | Done when |
|---|---|---|---|
| T4.1 | Saved tasks: model, store, IPC, editor page | M2 | Create/edit/delete/run now |
| T4.2 | Scheduler (daily, weekly, every N hours; missed -> once at start) | T4.1 | Clock-injected tests |
| T4.3 | Folder watcher (`notify`, debounce, self-change filter) | T4.1 | Tests in temp dirs |
| T4.4 | Background mode: queue mode, one notification per run, click opens Pending | T4.2 | Test of the notification text and the queue |
| T4.5 | System change tools (startup, services, cleaner, debloat, power, restore point), elevated via T1.14 | M1 | Each with plan, undo where possible, permissions row |

## M5 Widget bar and hardening

| Id | Task | Needs | Done when |
|---|---|---|---|
| T5.1 | `--agent-prompt` argument, single-instance forwarding, quick-run window | M2 | Manual test + unit test of argument parsing |
| T5.2 | Smooth: prompt box/button on the bar starting the app with `--agent-prompt` | T5.1 | Built with `cargo build --release -p smooth-shell`; `CHANGES.txt` entry |
| T5.3 | Security review of the whole feature against [security.md](security.md); fixes | M1-M4 | Checklist done; findings closed |
| T5.4 | End-to-end pass on the built app with test folders in a scratch location | T5.3 | Written test report in the PR |

## Order and parallelism (3 developers)

1. Wave 1: T1.1 (alone, small, merged first).
2. Wave 2: T1.2, T1.3, T1.7.
3. Wave 3: T1.4, then T1.9 and T1.14 once T1.4 is in.
4. Wave 4: T1.5, T1.6, T1.8.
5. Wave 5: T1.10, T1.12, T1.11.
6. Wave 6: T1.13, then M2 (T2.1, T2.3 at once; T2.2, T2.6; T2.4, T2.5; T2.7).
7. M3 and M4 overlap after M2; M5 last.
