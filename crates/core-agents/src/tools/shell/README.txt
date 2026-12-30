crates/core-agents/src/tools/shell/
===================================

run_command (task T1.8, docs/agents/tools.md "Shell"): one Windows
PowerShell command in a working folder inside a root, Command tier. The
call only plans; the user approves the exact text; the shell.run step
handler runs it, never elevated.

  mod.rs      run_command (planning) and the shell.run step handler:
              argument checks, policy checks at plan and run time, the
              journal (64 KB per stream) and the agent's view (8 KB)
  script.rs   the one ASCII line written to `powershell.exe -Command -`
              that rebuilds the exact text and runs it as one script
  process.rs  ShellRunner and LiveShell: powershell.exe from %SystemRoot%,
              no window, command on stdin, own secrets out of the
              environment, Job Object ending the process tree on timeout,
              cancel and exit
  tests.rs    fake-runner tests and harmless real commands in temp folders
