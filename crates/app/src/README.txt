crates/app/src/
================

Rust sources for the main application crate.

ipc/       Typed command surface (frontend -> Rust).
agents/    The agents engine and MCP server wired into the app.
settings.rs AppSettings, SettingsPatch and the thread-safe store.
logging.rs Subscriber + rotating log directory.
lib.rs     run() wires everything together; main.rs calls it.
signin.rs  Start at sign-in: Run key, or an elevated scheduled task.
agents_elevated.rs  `--agent-elevated`: the agents' one-time elevated helper
           (runs before any window; see core-agents/src/elevated).
