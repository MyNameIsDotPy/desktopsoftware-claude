crates/core-agents/src/elevated/
================================

The one-time elevated helper (ADR-007, docs/agents/security.md): administrator
steps of an approved plan run in the app's own exe started with runas as
`--agent-elevated <pipe> <sha256(nonce)>`, over a user-only named pipe. One
UAC prompt per plan; never a shell command.

  mod.rs        overview, SWITCH, PIPE_PREFIX, timeouts
  protocol.rs   length-prefixed JSON frames (max 1 MB, versioned): Hello,
                Plan, Ready, Run, Undo, StepResult, Error, Bye
  allowlist.rs  ELEVATED_KINDS (empty until T4.5), forbidden command kinds,
                check_step / check_request (plan hash, tier, needs_admin)
  verify.rs     pure checks of the other process (client: launched pid,
                same exe, elevated, same user; server: parent, same exe,
                same user) and the nonce hash
  settings.rs   the helper's own path policy from the saved settings
                (agents.roots), read-only, fail closed
  session.rs    the app's side over any stream: handshake, ElevatedSession
  helper.rs     the helper's side over any stream: serve(), HelperExit codes
  pipe.rs       Windows: the pipe and its DACL, runas launch, process facts,
                PipeElevatedRunner (app) and run_helper (helper)
  test_kind.rs  test-only tool and step `test.admin_echo` (cfg(test) or the
                `test-helper` feature)
  tests.rs      sessions end to end without elevation: in memory, and over a
                real pipe in one process

The app's entry point is crates/app/src/agents_elevated.rs; the manual end-to-end
run (one UAC prompt) is scripts/test-agent-elevated.ps1.
