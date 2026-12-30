crates/core-agents/src/policy/
==============================

The path policy (ADR-008): which folders agents may read and change.

  mod.rs     PathPolicy, Root, Access, PolicySettings, SkippedRoot,
             PolicyError; the structural checks (absolute drive paths only,
             no "..", UNC, device or \\?\ paths, streams, reserved names,
             8.3 short names, links or junctions, system folders)
  denied.rs  DeniedList: secret folders and files denied even inside a root
             (.ssh, AppData, browser profiles, .env, *.kdbx, ...), git
             internals for writes, and the app's own data folder
  source.rs  PolicySource (the policy in force, asked per tool call,
             approval and undo) and FixedPolicy
  win.rs     Windows calls: Known Folder paths (Downloads, Desktop,
             Documents), long/short name expansion, attributes with the
             reparse tag (cloud placeholders are not links), final paths
             of roots; none of them reads file content or starts a
             OneDrive download
  tests.rs   refusal tests, only in temp folders they create
