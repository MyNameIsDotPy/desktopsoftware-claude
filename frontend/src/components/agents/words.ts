// Plain words for what the agents engine reports: who asks, how risky a
// step is and why, and which plans run commands.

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

/** Tools whose plans run a command (Command tier). */
const COMMAND_TOOLS = new Set(['run_command', 'projects_run_check']);

/** A step that runs a command: high risk without needing admin rights, never undoable. */
export function isCommandStep(plan: Pick<PlanView, 'tool' | 'needsAdmin'>, step: StepView): boolean {
  return COMMAND_TOOLS.has(plan.tool) || (!plan.needsAdmin && step.risk === 'high' && !step.undoable);
}

/** Whether the plan runs a command, which needs a second confirmation. */
export function isCommandPlan(plan: PlanView): boolean {
  return plan.steps.some((step) => isCommandStep(plan, step));
}

/** The command text a step shows: what is between backticks, else the whole sentence. */
export function commandText(step: StepView): string {
  const quoted = [...step.describe.matchAll(/`([^`]+)`/g)].map((match) => match[1]);
  return quoted.length > 0 ? quoted.join('\n') : step.describe;
}

/** Why a step is risky, in words; null for an ordinary, undoable change. */
export function riskReason(plan: PlanView, step: StepView): string | null {
  if (isCommandStep(plan, step)) return 'Runs a command. It can’t be undone.';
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
