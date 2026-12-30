docs/agents/
============

Design of the Agents feature (AI agents that use the app's tools through
MCP, with previews, approvals and undo).

architecture.md   components, flows, storage
decisions.md      decision records (ADR-001 onwards)
tools.md          every tool an agent can call, its tier and milestone
security.md       threats, mitigations, the elevated helper, PR checklist
plan.md           milestones and tasks (one issue and one PR each)
team-workflow.md  how the team works: branches, checks, rules
ipc.md            the agents_* commands and agents:// events (frontend spec)

The user guide is ../agents.md; the permission rows and threat rows of the
feature are in ../permissions.md and ../threat-model.md.
