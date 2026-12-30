// Plain words for what the agents engine reports: who asks, how risky a
// step is and why. Whether a plan runs a command comes from the backend.

import type { PlanState, PlanView, Risk, StepStatus, StepView } from '../../types/agents';

const CLIENTS: Record<string, string> = {
  'claude-code': 'Claude Code',
  claudecode: 'Claude Code',
  opencode: 'OpenCode',
  ollama: 'Ollama',
};

/** Who asks, from an audit actor (`mcp:<client>` or `agent:<runner>:<run>`). */
export function actorName(actor: string): string {
  const [kind, who = ''] = actor.split(':');
  const name = CLIENTS[who.toLowerCase()];
  if (kind === 'agent') return name ?? 'An agent started by the app';
  if (kind === 'mcp') return name ?? 'A program using the MCP connection';
  if (actor === 'user') return 'You';
  return 'An agent';
}

/**
 * Whether the plan needs the second, command confirmation. Decided by the
 * backend only: the tool's tier (an unknown tool comes as 'command'). Never
 * guessed from risk, undoability, tool names or the step text.
 */
export function isCommandPlan(plan: Pick<PlanView, 'tier'>): boolean {
  return plan.tier === 'command';
}

/** Whether a step runs a command: the backend gave its exact command text. */
export function runsCommand(step: StepView): boolean {
  return step.command !== null;
}

/** Why a step is risky, in words; null for an ordinary, undoable change. */
export function riskReason(plan: PlanView, step: StepView): string | null {
  if (runsCommand(step) || isCommandPlan(plan)) return 'Runs a command. It can’t be undone.';
  if (step.risk === 'high' && plan.needsAdmin) return step.undoable ? 'Needs administrator rights.' : 'Needs administrator rights and can’t be undone.';
  if (!step.undoable) return 'Can’t be undone.';
  return null;
}

export const RISK_LABEL: Record<Risk, string> = { low: 'Low risk', medium: 'Medium risk', high: 'High risk' };

export const STATE_LABEL: Record<PlanState, string> = {
  pending: 'Waiting for you',
  approved: 'Allowed',
  denied: 'Denied',
  expired: 'Expired',
  executing: 'Running',
  done: 'Done',
  failed: 'Failed',
};

export const STATUS_LABEL: Record<StepStatus, string> = {
  notRun: 'Not run',
  running: 'Running',
  unsure: 'Unsure',
  done: 'Done',
  failed: 'Failed',
  undone: 'Undone',
};

/** A full local folder path, as the backend accepts it (`C:\...`). */
export const looksLikeFolder = (path: string) => /^[A-Za-z]:\\/.test(path.trim());

/** A time as the user reads it: "14:05" today, else "3 Jan, 14:05". */
export function clock(ms: number, now: number = Date.now()): string {
  const date = new Date(ms);
  const time = date.toLocaleTimeString(undefined, { hour: '2-digit', minute: '2-digit' });
  return new Date(now).toDateString() === date.toDateString() ? time : `${date.toLocaleDateString(undefined, { day: 'numeric', month: 'short' })}, ${time}`;
}
