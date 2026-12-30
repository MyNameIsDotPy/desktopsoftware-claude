// Plans for the agents tests.
import type { PlanView, StepView } from '../../types/agents';

export const HASH = 'ab'.repeat(32);

export function step(change: Partial<StepView> = {}): StepView {
  return { index: 0, kind: 'files.move', describe: 'Move a.png into Images', risk: 'medium', undoable: true, status: 'notRun', error: null, ...change };
}

export function testPlan(change: Partial<PlanView> = {}): PlanView {
  return {
    planId: '00000000-0000-4000-8000-000000000001',
    tool: 'files_sort',
    summary: 'Sort 2 files in Downloads',
    source: { kind: 'external', client: 'claude-code' },
    actor: 'mcp:claude-code',
    state: 'pending',
    steps: [step(), step({ index: 1, describe: 'Move b.pdf into Documents' })],
    needsAdmin: false,
    risk: 'medium',
    undoable: 'yes',
    createdMs: Date.now() - 60_000,
    expiresMs: Date.now() + 3_600_000,
    decidedMs: null,
    decidedBy: null,
    error: null,
    hash: HASH,
    ...change,
  };
}

export const commandPlan = (): PlanView =>
  testPlan({
    planId: '00000000-0000-4000-8000-000000000002',
    tool: 'run_command',
    summary: 'Build the site',
    risk: 'high',
    undoable: 'no',
    steps: [step({ kind: 'shell.run', describe: 'Run `npm run build` in C:\\Users\\you\\site', risk: 'high', undoable: false })],
  });

export const adminPlan = (): PlanView =>
  testPlan({
    planId: '00000000-0000-4000-8000-000000000003',
    tool: 'system_service_set',
    summary: 'Stop the Fax service',
    needsAdmin: true,
    risk: 'high',
    steps: [step({ kind: 'system.service', describe: 'Stop the service “Fax”', risk: 'high', undoable: true })],
  });
