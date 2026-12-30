frontend/src/components/agents/
===============================

The Agents section (fourth sidebar mode). Commands and events:
docs/agents/ipc.md; types in src/types/agents.ts; state in
src/stores/agentsStore.ts; browser mocks in src/lib/agentMocks.ts.

ApprovalDialog.tsx    Allow / Deny one plan; ApprovalHost mounts it over
                      every page (App.tsx) and starts the agents:// events.
PendingPage.tsx       Plans waiting for the user, oldest first.
HistoryPage.tsx       What agents did, with Undo per plan and per step.
AgentSettingsPage.tsx Folders, the MCP server, the connection and token.
AgentsCard.tsx        Bottom card of the sidebar: pending count, server.
ConnectionsCard.tsx   Connect / disconnect Claude Code and OpenCode.
PlanSteps.tsx         The step list with risk and status badges.
words.ts              Plain words: who asks, risk reasons, labels.
testPlans.ts          Plans for the tests.
