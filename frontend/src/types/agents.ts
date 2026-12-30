// Types of the agents_* commands and agents:// events.
// Mirrors docs/agents/ipc.md (crates/app/src/agents/ipc.rs, events.rs, mcp.rs).

import type { AgentRoot } from './models';

export type PlanState = 'pending' | 'approved' | 'denied' | 'expired' | 'executing' | 'done' | 'failed';
export type Risk = 'low' | 'medium' | 'high';
export type Undoable = 'yes' | 'partly' | 'no';
export type StepStatus = 'notRun' | 'running' | 'unsure' | 'done' | 'failed' | 'undone';
export type RunnerKind = 'claudeCode' | 'openCode' | 'ollama';

export type PlanSource = { kind: 'external'; client: string } | { kind: 'run'; runId: string; runner: RunnerKind };

export interface StepView {
  index: number;
  kind: string;
  describe: string;
  risk: Risk;
  undoable: boolean;
  status: StepStatus;
  error: string | null;
  /** For a step that runs a command: the exact text that runs and its folder. Show verbatim. */
  command: CommandView | null;
}

/** A tool's tier, from its spec. An unknown tool comes as 'command'. */
export type Tier = 'read' | 'change' | 'command';

export interface CommandView {
  /** The exact command line; never reformat it. */
  text: string;
  /** The folder it runs in. */
  cwd: string;
}

export interface PlanView {
  planId: string;
  tool: string;
  /** Decides the command confirmation: shown iff 'command'. */
  tier: Tier;
  /** An agent's call is blocked waiting for this answer (false for queued, background plans). */
  interactive: boolean;
  summary: string;
  source: PlanSource;
  actor: string;
  state: PlanState;
  steps: StepView[];
  needsAdmin: boolean;
  risk: Risk;
  undoable: Undoable;
  createdMs: number;
  expiresMs: number;
  decidedMs: number | null;
  decidedBy: string | null;
  error: string | null;
  /** Sent back unchanged to agents_approve (ADR-004). */
  hash: string;
}

export interface StepReport {
  index: number;
  describe: string;
  undoable: boolean;
  status: StepStatus;
  error: string | null;
}

export interface ExecutionReport {
  planId: string;
  state: 'done' | 'failed';
  steps: StepReport[];
  error: string | null;
  result: unknown;
}

export interface UndoReport {
  undone: number[];
  skipped: number[];
}

export interface SkippedRoot {
  name: string;
  reason: string;
}

export interface ServerStatus {
  enabled: boolean;
  running: boolean;
  port: number | null;
  url: string | null;
  error: string | null;
}

export interface AgentsStatus {
  available: boolean;
  error: string | null;
  enabled: boolean;
  server: ServerStatus;
  url: string | null;
  roots: AgentRoot[];
  skippedRoots: SkippedRoot[];
  pendingCount: number;
}

export interface PendingView {
  plans: PlanView[];
  tampered: number;
  unreadable: number;
}

export interface HistoryView {
  plans: PlanView[];
  tampered: number;
  unreadable: number;
}

export type ApproveView = { kind: 'handedToAgent'; planId: string } | { kind: 'executed'; report: ExecutionReport };

export interface RootsView {
  roots: AgentRoot[];
  skipped: SkippedRoot[];
}

/** Contains the secret token: never log or persist it. */
export interface ConnectionInfo {
  url: string | null;
  token: string;
}

/** Payload of agents://plan-submitted. */
export interface PlanSubmittedEvent {
  planId: string;
  tool: string;
  summary: string;
  actor: string;
  stepCount: number;
  needsAdmin: boolean;
  risk: Risk;
  createdMs: number;
  expiresMs: number;
  /** An agent's call waits for the answer: the dialog may open at once. */
  interactive: boolean;
}

/** Payload of agents://plan-decided and agents://plan-finished. */
export interface PlanStateEvent {
  planId: string;
  state: PlanState;
}

/** Payload of agents://step. */
export interface StepEvent {
  planId: string;
  index: number;
  phase: 'started' | 'finished';
  error: string | null;
}

/** Payload of agents://undo-finished. */
export interface UndoFinishedEvent {
  planId: string;
  index: number;
  error: string | null;
}
