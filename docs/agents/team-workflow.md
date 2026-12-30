# Agents: team workflow

How the development team works on `feat/agent-automation` in the fork
`MyNameIsDotPy/desktopsoftware-claude`.

## Roles

- **Product owner** (repository owner): decides scope and behaviour, answers
  open questions. Nothing about behaviour is assumed: a developer who finds a
  question the docs don't answer stops and asks the tech lead, who asks the
  product owner.
- **Tech lead**: keeps the design docs, splits the work, reviews and merges
  every PR, resolves conflicts, runs the full checks after each merge.
- **Developers** (up to three at a time): one task each.

## A task, start to finish

1. Take the issue; branch from the current `feat/agent-automation`:
   `agents/t1.5-file-tools` (task id, short name). Work in its own git
   worktree.
2. Read [architecture.md](architecture.md), [decisions.md](decisions.md),
   [security.md](security.md) and the issue. Stay inside the files the task
   owns ([plan.md](plan.md)); anything else is raised in the PR, not done
   quietly.
3. Write the code with tests. Follow `AGENTS.md` and the repository's style:
   `//!` doc comment at the top of every module, `///` on public items, a
   `README.txt` in every new folder, the copyright/SPDX header used in the
   crates, readable error sentences.
4. Run the checks before pushing (below). All must pass.
5. Commit with a short imperative subject in the repo's style, e.g.
   `feat(agents): file tools with undo journal`, body explaining why.
   End the message with the co-author trailer used on this branch.
6. Push the branch to `origin` (the fork) and open a PR **into
   `feat/agent-automation`**, never `main`, never the upstream repository.
   Body: what, why, how it was tested, the security checklist from
   [security.md](security.md#review-checklist-every-pr), `Closes #<issue>`.
7. The tech lead reviews; fixes go into the same branch.

## Checks

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cd frontend; npm run typecheck; npm run lint; npm run test; npm run build
./scripts/check-readmes.ps1
./scripts/check-docs.ps1
```

Rust-only tasks may skip the frontend commands and the reverse, but the tech
lead runs everything after merging.

## Rules

- Never push tags (`v*` starts the release workflow).
- Never push to `main` or to the upstream repository.
- No live Claude Code runs (`claude -p`) in tests or by hand; use the stand-ins.
  OpenCode and Ollama live tests are allowed, marked `#[ignore]`, run on
  purpose only.
- Tests touch only temp folders they create, never the user's real
  Downloads, Desktop, Documents or repos.
- Never run the built app against real user folders; use scratch test folders.
- New dependencies: name and reason in the PR; licence compatible with
  Apache-2.0; nothing from `vendor/smooth` (GPL) in the app.
- Secrets, tokens and prompts never go to logs.
