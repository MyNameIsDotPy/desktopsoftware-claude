crates/core-agents/tests/standins/
==================================

Stand-in runner CLIs (T2.6): the runner tests start these instead of Claude
Code or OpenCode, which are never run by tests (no live `claude -p`).

  standin.rs  the `core-agents-standin` binary (a [[bin]] of core-agents
              with `test = false`, standard library only, never shipped).
              Reads stdin; with STANDIN_DUMP writes its arguments, folder,
              environment and stdin to a file; with STANDIN_FIXTURE prints a
              fixture line by line, obeying `#!` directives (sleep, hang,
              tick, stderr, stderr-bulk, spawn-child, exit, and mcp-call,
              which calls a tool on the app's MCP server named in the
              runner's config, with its token, as the real CLI would); exits with
              STANDIN_EXIT. See the file's doc comment for the details.
  fixtures/   scripted output streams (see fixtures/README.txt)

The tests that use it are in src/runner/standin_tests.rs.
