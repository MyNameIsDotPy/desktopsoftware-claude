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

Recorded streams of the real CLIs (T2.4, T2.5) can be added here too.
