crates/core-agents/src/tools/projects/
======================================

Project tools (task T1.6). Every path argument goes through the path policy;
manifests are read only when local and at most 1 MB; programs start through
CommandRunner (hidden window, no shell, timeout, capped output).

  mod.rs        register(), shared spec/path/result helpers
                (argument parsing is the system tools' args.rs, shared)
  runner.rs     CommandSpec, CommandRunner, LiveRunner (timeout, cancel,
                output tail kept, process tree ended on timeout)
  manifest.rs   project kinds by manifest, safe manifest reading, parsers
                (Cargo.toml, Cargo.lock, package.json, pyproject.toml,
                requirements.txt, go.mod, *.csproj)
  find.rs       projects_find          (folder, maxDepth)
  git.rs        projects_git_status    (path); GitQuery is the allowlist of
                read-only git commands
  summary.rs    projects_summary       (path)
  outdated.rs   projects_outdated      (path; network: npm outdated and the
                crates.io sparse index)
  run_check.rs  projects_run_check     (path, check, tool, timeoutMinutes;
                Command tier) and the projects.run_check step handler
  testutil.rs   temp roots, a fake runner, fixture git repos (tests only)
