crates/app/src/agents/
======================

The agents engine (crates/core-agents) wired into the app: managed
state, the MCP server's start and stop, tokens, events and the agents_*
commands. The engine itself has no Tauri; this folder is only wiring.
Design: docs/agents/, command spec: docs/agents/ipc.md.

acl.rs      User-only access list for the token file.
mod.rs      AgentsState / Agents: store, engine, policy, server, upkeep
            thread; start-up recovery; approve/deny/undo as the user.
ipc.rs      agents_* commands, their argument checks and views.
mcp.rs      ServerControl: starts and stops core_agents::mcp on Tauri's
            async runtime; ServerStatus.
tokens.rs   The external MCP token (agents.token) and per-run tokens.
policy.rs   AppPolicy: the path policy in force, built from settings.
events.rs   EngineEvents -> agents:// Tauri events and the notification.
audit.rs    AuditSink -> the app's audit log, with the actor (ADR-011).
connect.rs  Claude Code / OpenCode connections: per-client tokens,
            agents_clients / agents_connect / agents_disconnect.
elevated.rs `--agent-elevated`: the one-time elevated helper's entry point,
            run before any window (see core-agents/src/elevated); the
            engine's admin steps go to it through PipeElevatedRunner.
tests.rs    Tests of Agents with an in-memory store.
