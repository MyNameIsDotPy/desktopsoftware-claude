core-agents - the agent automation engine, pure logic without Tauri.
Tools (Read, Change, Command tiers), plans with steps and fingerprints, the
path policy, step handlers and the tool registry. Every tool call follows one
path: policy check -> plan -> approval -> execute -> journal (undo) -> audit.
Design: docs/agents/architecture.md and docs/agents/decisions.md.
