# Agents: security model

Adds to [../threat-model.md](../threat-model.md); the rows marked there come
from this file (task T1.13).

## Assets

- The user's files in the allowed folders, and everything outside them.
- System state the app can change (services, startup, debloat, cleaner).
- Secrets on the PC: SSH keys, cloud and AI tool credentials, browser data,
  password databases, `.env` files.
- The MCP token, the per-run tokens, the elevated helper.

## Trust boundaries

1. **Model output -> engine.** Everything a model asks for is untrusted,
   including file names and text it read from files (prompt injection).
2. **Local processes -> MCP port.** Any program on the PC (and any web page in
   a browser) can try to reach `127.0.0.1:<port>`.
3. **Standard user -> elevated helper.** A non-admin process could try to feed
   the helper a plan.
4. **Engine -> runner CLIs.** The app starts third-party programs with the
   user's rights.
5. **Tools -> network.** Only `projects_outdated` lookups and Ollama on
   loopback.

## Threats and mitigations

| Threat | Mitigation |
|---|---|
| A model (or text it read) asks to delete or move files the user cares about | Every change is a previewed plan the user allows; moves never overwrite; deletes only to the Recycle Bin; undo journal |
| A model reaches outside the allowed folders with `..`, links, junctions, 8.3 names or UNC paths | `PathPolicy`: normalise, refuse `..`, refuse reparse points, case-insensitive component compare, refuse UNC and device paths, re-check at execute time |
| A model reads secrets and sends them away through a later tool call | Secret locations are always denied, also inside a root; `files_read_text` refuses binaries and caps size; the only network tool sends package names only |
| The approved plan differs from what runs | Plans are immutable, approved by id and hash; fingerprints re-checked before each step |
| A web page posts to the MCP port | Bearer token required; `Origin` and `Host` checked; no CORS headers; JSON only |
| Another local program uses the MCP server | Token in the app data folder (user-only ACL); per-run tokens revoked when the run ends; every request audited with its source; the user can rotate the token |
| A runner CLI uses its own shell/edit tools | Lock-down flags per runner, asserted by tests; refuse to run if the lock-down cannot be verified |
| A runner inherits admin rights | Runners start de-elevated (or not at all) when the app is elevated |
| A non-admin process abuses the elevated helper | Helper accepts only a plan over a user-only named pipe, with a nonce, from the app's own process (pid + image path); only typed elevated steps; never shell; exits after one plan |
| A shell command does harm | `run_command` always needs Allow showing the exact text, runs in a root, never elevated, has a timeout, output capped; Deny is the dialog's default button |
| Approval fatigue | Plans group many steps into one decision; background runs queue instead of popping up; risky steps (Command, admin, not undoable) are shown in the `bad` colour with a reason |
| A folder watch loops on its own changes | Changes the journal attributes to agents are ignored by the watcher; one run per task at a time |
| History leaks private content | Stored only on this PC, 30-day purge, "delete all" in Settings; audit keeps hashed paths as today |
| Uncensored local models (e.g. "abliterated") comply with harmful requests | Nothing in the design relies on the model refusing; the user's approval is the control |

## Elevated helper

1. The user allows a plan marked `needs_admin`.
2. The app creates a named pipe `\\.\pipe\utility-agent-<random>` with a DACL
   for the current user only and `FILE_FLAG_FIRST_PIPE_INSTANCE`, and a
   random 32-byte nonce.
3. It starts `<own exe> --agent-elevated <pipe> <nonce-hash>` with `runas`.
4. The helper checks it is elevated, connects (identification level only,
   so the app can't impersonate it), and checks the server's process id
   (`GetNamedPipeServerProcessId`) is its parent, with the same exe image
   path and the same user. The app checks the client
   (`GetNamedPipeClientProcessId`) is exactly the process `runas` started,
   with the same exe, elevated, as the same user; only then does it send
   the nonce and the plan. The helper checks the nonce against the hash on
   its command line.
5. It re-validates the plan (policy, fingerprints, allowed elevated step
   kinds), executes, sends each step's journal data and result back, exits.
6. Timeout 120 s with no client -> the pipe is closed, the plan stays approved
   but unexecuted, the UI offers to try again.

## Review checklist (every PR)

- [ ] No state change outside `Executor` for an approved plan.
- [ ] Every new path argument goes through `PathPolicy` (and has a refusal test).
- [ ] New tool has its tier, `needs_admin`, `network` set and a row in
      [tools.md](tools.md) and `docs/permissions.md`.
- [ ] Audit record written with the right actor.
- [ ] No secret, token or full prompt in logs (`tracing`).
- [ ] Errors are readable sentences.
