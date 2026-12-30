# Threat model

## Assets

- The user's files and Windows configuration.
- Integrity of the app and its update channel.
- The audit log (a record of what was changed).
- Secrets on the PC that AI agents must never reach: SSH keys, cloud and AI tool
  credentials, browser data, password databases, `.env` files.
- The agents' MCP tokens (shared, per connected client, per run) and the
  one-time elevated helper.

## Trust boundaries

1. **UI → services.** The GPUI views run in the same Rust process, but their input is
   still treated as untrusted: service functions validate every argument, and no UI
   string becomes a raw filesystem path or command line.
2. **Rust → Windows.** Operations are allowlisted. Every destructive action is
   planned (dry-run), shown to the user, confirmed at a level matching its risk, and
   recorded in the audit log.
3. **Network → app.** The updater (when enabled), Driver Booster and what is set up in
   the widgets. Answers are data: versions, names and links. Links only open on the
   maker's own domain, and nothing downloaded is run except Windows packages that pass
   the checksum and the signature check. Agent tools go online only for
   `projects_outdated` (package names to npm and crates.io); the Ollama runner
   (coming) talks to `127.0.0.1` only.
4. **Model output → agents engine.** Everything an AI agent asks for is untrusted,
   including file names and text it read from files (prompt injection). Every tool
   call goes policy → plan → approval → execute → journal → audit; see
   [agents/security.md](agents/security.md).
5. **Local processes → MCP port.** Any program on the PC, and any web page in a
   browser, can try to reach `127.0.0.1:<port>`.
6. **Standard user → elevated helper.** A non-admin process could try to feed the
   agents' elevated helper a plan.
7. **Engine → runner CLIs (coming).** The app will start Claude Code, OpenCode and
   others with the user's rights.

## Threats and mitigations

| Threat | Mitigation |
|---|---|
| Path traversal / junction trick deletes outside the target | Canonicalize via handle, reject reparse points, strict allowlist roots |
| Malicious update | minisign signature over `SHA256SUMS` + SHA-256 of asset; fail closed |
| Compromised release pipeline | Code-signing cert, protected release environment, review |
| Privilege escalation via UI input | No scripting layer; service functions validate paths, plans and confirmations |
| Silent destructive change | Preview + tiered confirmation + audit + backups |
| Elevated sign-in task runs a file malware replaced | The task runs a copy in Program Files, writable by administrators only; paths come from Windows, not environment variables; WebView2 override variables are ignored when elevated |
| The widgets' program file is replaced by malware and started by the elevated app | It is created as a child of Explorer, so it gets ordinary rights, and is closed if it is elevated anyway |
| A tampered copy of the widgets arrives with an update | They are inside the setup and the zip, which are covered by the signed `SHA256SUMS` |
| A manipulated driver from the Microsoft Update Catalog | HTTPS from Microsoft's hosts only, SHA-256 from the catalog, and `pnputil` refuses packages without a valid signature |
| A crafted program id reaches the winget command line | Ids are checked letter by letter and passed as separate arguments |
| An AI agent (or text it read) asks to delete or move files the user cares about | Every change is a previewed plan the user allows; moves never overwrite; deletes only to the Recycle Bin; undo journal |
| An agent reaches outside the allowed folders with `..`, links, junctions, 8.3 names or UNC paths | Agents path policy: normalise, refuse `..`, refuse reparse points (OneDrive placeholders excepted), case-insensitive component compare, refuse UNC and device paths, re-check at execute time |
| An agent reads secrets and sends them away through a later tool call | Secret locations are always denied, also inside an allowed folder; `files_read_text` refuses binaries and caps size; the only network tool sends package names only |
| The plan that runs differs from the one approved | Plans are immutable, approved by id and hash; fingerprints re-checked before each step |
| A web page posts to the MCP port | Bearer token required; `Origin` and `Host` checked; no CORS headers; JSON only; 1 MB body limit |
| Another local program uses the MCP server | Tokens in the app data folder with a user-only ACL; one token per connected client, per-run tokens revoked when the run ends; every call audited with its source; the user can disconnect a client or rotate the token |
| An agent approves its own plan | Approve, deny and undo exist only in the app's window (Tauri IPC); the MCP server has no such path |
| A non-admin process abuses the elevated helper | Plan only over a user-only named pipe with a nonce, from the app's own process (pid + image path); only allowlisted elevated step kinds, never commands; exits after one plan |
| A shell command from an agent does harm | `run_command` always needs Allow plus a second confirmation showing the exact text, runs in an allowed folder, never elevated, with a timeout and capped output |
| A runner CLI uses its own shell or edit tools (coming) | Lock-down flags per runner, asserted by tests; refuse to run if the lock-down cannot be verified |
| Approval fatigue | Plans group many steps into one decision; background plans queue instead of popping up; risky steps are marked with the reason |
| Agent history leaks private content | Stored only on this PC, purged after 30 days; the audit log keeps hashed paths |
| Uncensored local models comply with harmful requests | Nothing relies on the model refusing; the user's approval is the control |
| Data exfiltration | No telemetry; logs local; a driver scan sends chip numbers to Microsoft, never what is installed; no other network use except the update check, Windows Update, version lists, what the user sets up in the widgets (weather, calendars, GitHub activity) and the agents' dependency-version lookups (package names only). The agent programs the user connects talk to their own model providers, outside the app; they reach files only through the app's tools, inside the allowed folders |

## Non-goals

- Protecting against an attacker who already has administrator rights.
- Replacing Windows Defender or other security software.
