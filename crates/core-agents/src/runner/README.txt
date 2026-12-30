crates/core-agents/src/runner/
==============================

Runners: the programs that drive a run started by the app (T2.2, ADR-006,
ADR-012). The CLI runners themselves (Claude Code T2.4, OpenCode T2.5) and
the Ollama loop (T3.2) build on these pieces.

  mod.rs            Runner and RunHandle traits, RunRequest, RunEvent (the
                    normalised stream for the UI and the store), RunExit,
                    ExitOutcome, Availability, RunnerError, Canceller
  process.rs        ProcessRunner and ProcessSpec: starts a CLI through
                    core_system::user_process::spawn_piped (pipes, no
                    console, Job Object, de-elevated when the app is
                    elevated), environment without the app's secrets,
                    stdout lines through a LineParser, stderr tail (16 KB),
                    overall (30 min) and idle (10 min, above the approval
                    wait) timeouts, cancel kills the tree
  ollama/           the Ollama client and the in-process tool loop
                    (see ollama/README.txt)
  guard.rs          RunGuard: issues the run's MCP token, revokes it on drop
  launch.rs         Launch and resolve: an .exe as it is; an npm .cmd
                    launcher resolved to the .exe (or node.exe + script) it
                    starts, accepted only inside the launcher's own folder
  probe.rs          ProbeRunner: --version, --help, models of a runner CLI,
                    started like runs (de-elevated, Job Object, no secrets)
  opencode.rs       OpenCodeRunner (T2.5, ADR-006 "Verified form"): locked
                    agent config with one allow per registry tool, argv,
                    OpenCodeParser for --format json, availability checks,
                    list_models
  claude.rs         ClaudeRunner (T2.4, ADR-006): the verified argument list
                    with the inline --mcp-config (the only place of the
                    token), MCP_TOOL_TIMEOUT, ClaudeParser for stream-json
                    (fails closed on foreign tools or no utility server),
                    --version/--help availability checks. Never runs a prompt
                    in tests
  claude_tests.rs   its tests, on fixtures written from the documentation
                    (not from a live run); the only real `claude` test is
                    #[ignore]d and runs --version and --help alone
  opencode_tests.rs its tests: exact argv/config, the recorded stream, fake
                    probes, the stand-in end to end (also against a real MCP
                    server), one live #[ignore] test
  record.rs         RunRecorder and drain_into_store: run row, messages,
                    session id and final state in the AgentStore
  standin_tests.rs  ProcessRunner tests with the stand-in CLI
                    (tests/standins/), never a real runner
