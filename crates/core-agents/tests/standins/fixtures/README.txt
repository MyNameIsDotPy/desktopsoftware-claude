crates/core-agents/tests/standins/fixtures/
===========================================

Scripted output of the stand-in runner, one JSON object per line in a small
test format (`start`, `thinking`, `tool`, `result`, `text`, `finish`), read
by the fixture parser in src/runner/standin_tests.rs. Lines starting with
`#!` are directives for the stand-in (see ../standin.rs).

  basic.jsonl        a complete run: session, thinking, a tool call and its
                     result, an answer, finish
  no-finish.jsonl    an answer that never finishes (exit 0 anyway)
  spawn-hang.jsonl   starts a child process, then hangs (cancel, tree kill)
  idle.jsonl         one line, then silence (idle timeout)
  ticking.jsonl      a line every 50 ms forever (overall timeout)
  stderr-fail.jsonl  40 KB of stderr, a last error line, exit code 3

OpenCode (`--format json`, read by the real OpenCodeParser):

  opencode-sample.jsonl  recorded from OpenCode 2.4.2 in spike T2.1: a call
                         of utility_echo and the answer, then the forced
                         built-in calls (shell, read) that OpenCode refused
  opencode-stall.jsonl   the first run of the sample, then the process hangs
                         after its last step (seen in the spike)
  opencode-error.jsonl   an error event (free-model limit), exit code 1
  opencode-mcp.jsonl     calls roots_list on the real MCP server (#!mcp-call)

Claude Code (`stream-json`, read by the real ClaudeParser). WRITTEN BY HAND
from Claude Code's documented message types (system/init, assistant,
user, result), NOT recorded from a live run: no live Claude Code session is
ever started for this project's tests.

  claude-docs-basic.jsonl          init, thinking + a tool call, its result,
                                   a failed call, the answer, result success
  claude-docs-error.jsonl          init, result error_during_execution, exit 1
  claude-docs-unlocked.jsonl       init listing built-in tools (Bash, Read):
                                   the run must be stopped at once
  claude-docs-not-connected.jsonl  init with the utility server failed
  claude-docs-mcp.jsonl            calls roots_list on the real MCP server
                                   with the token from --mcp-config
