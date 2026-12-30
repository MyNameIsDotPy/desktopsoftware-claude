crates/core-agents/src/connect/
===============================

Connecting Claude Code and OpenCode to the app's MCP server (T1.12,
ADR-006 "Verified form"). No Tauri; the app wires it in
crates/app/src/agents/connect.rs.

mod.rs       ClientKind, finding programs on PATH (no shell), the Runner
             trait (hidden window, timeout) and --version.
claude.rs    claude mcp add/remove/get argument lists and output parsing.
opencode.rs  Editing mcp.servers.utility in opencode.json in place (JSONC,
             every other byte kept): backup once, atomic write, damaged
             files refused, only our key removed.
tests.rs     Temp folders and a fake runner; no real CLI or config.
