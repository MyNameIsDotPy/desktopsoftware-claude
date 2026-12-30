// Agents mocks for browser-only UI work (`?mockBridge=1`): pending plans,
// history with every step status, the MCP server, and events, so the
// approval dialog can be seen popping up.
import { AGENTS_PLAN_DECIDED, AGENTS_PLAN_FINISHED, AGENTS_PLAN_SUBMITTED, AGENTS_SERVER, AGENTS_UNDO_FINISHED, mockEmit } from './events';
import type {
  AgentsStatus,
  CommandView,
  ApproveView,
  ConnectionInfo,
  HistoryView,
  PendingView,
  PlanState,
  PlanView,
  Risk,
  RootsView,
  ServerStatus,
  StepStatus,
  StepView,
  Tier,
  UndoReport,
} from '../types/agents';
import type { AgentRoot } from '../types/models';

const MINUTE = 60_000;
const HOUR = 60 * MINUTE;
const HOME = 'C:\\Users\\you';

let counter = 0;
const id = () => {
  counter += 1;
  return `00000000-0000-4000-8000-${String(counter).padStart(12, '0')}`;
};
const hash = (seed: string) => Array.from({ length: 64 }, (_, i) => '0123456789abcdef'[(seed.charCodeAt(i % seed.length) + i) % 16]).join('');

type StepSpec = [describe: string, risk: Risk, undoable: boolean, status?: StepStatus, error?: string | null, command?: CommandView];

/** The tier the backend reports from the tool's spec (mocked by name here only). */
const TIERS: Record<string, Tier> = { run_command: 'command', projects_run_check: 'command' };

function plan(
  tool: string,
  actor: string,
  summary: string,
  steps: StepSpec[],
  options: { state?: PlanState; ageMs?: number; needsAdmin?: boolean; error?: string; interactive?: boolean } = {},
): PlanView {
  const planId = id();
  const createdMs = Date.now() - (options.ageMs ?? 5 * MINUTE);
  const views: StepView[] = steps.map(([describe, risk, undoable, status = 'notRun', error = null, command = null], index) => ({
    index,
    kind: tool.startsWith('files') ? 'files.move' : tool === 'run_command' ? 'shell.run' : 'system.change',
    describe,
    risk,
    undoable,
    status,
    error,
    command,
  }));
  const undoableCount = views.filter((step) => step.undoable).length;
  const [kind = 'mcp', who = 'mcp'] = actor.split(':');
  const state = options.state ?? 'pending';
  return {
    planId,
    tool,
    tier: TIERS[tool] ?? 'change',
    interactive: state === 'pending' && (options.interactive ?? false),
    summary,
    source: kind === 'agent' ? { kind: 'run', runId: id(), runner: who === 'ollama' ? 'ollama' : who === 'opencode' ? 'openCode' : 'claudeCode' } : { kind: 'external', client: who },
    actor,
    state,
    steps: views,
    needsAdmin: options.needsAdmin ?? false,
    risk: views.reduce<Risk>((top, step) => (step.risk === 'high' || top === 'high' ? 'high' : step.risk === 'medium' ? 'medium' : top), 'low'),
    undoable: undoableCount === 0 ? 'no' : undoableCount === views.length ? 'yes' : 'partly',
    createdMs,
    expiresMs: createdMs + 24 * HOUR,
    decidedMs: state === 'pending' ? null : createdMs + MINUTE,
    decidedBy: state === 'pending' ? null : state === 'expired' ? 'system' : 'user',
    error: options.error ?? null,
    hash: hash(planId + summary),
  };
}

const sortPlan = () =>
  plan('files_sort', 'mcp:claude-code', 'Sort 6 files in Downloads into Images, Documents and Installers', [
    [`Create the folder ${HOME}\\Downloads\\Images`, 'medium', true],
    [`Move holiday.jpg into ${HOME}\\Downloads\\Images`, 'medium', true],
    [`Move screenshot-2026-12-28.png into ${HOME}\\Downloads\\Images`, 'medium', true],
    [`Move invoice-december.pdf into ${HOME}\\Downloads\\Documents`, 'medium', true],
    [`Move lease-renewal.docx into ${HOME}\\Downloads\\Documents`, 'medium', true],
    [`Move NodeSetup-22.msi into ${HOME}\\Downloads\\Installers`, 'medium', true],
  ]);

let pending: PlanView[] = [
  sortPlan(),
  plan(
    'run_command',
    'mcp:opencode',
    'Build the website project',
    [[`Run \`npm run build\` in ${HOME}\\Projects\\site`, 'high', false, 'notRun', null, { text: 'npm run build', cwd: `${HOME}\\Projects\\site` }]],
    { ageMs: 2 * MINUTE, interactive: true },
  ),
  plan('system_service_set', 'agent:ollama:run', 'Stop and disable the Fax service', [
    ['Stop the service “Fax”', 'high', true],
    ['Set the start type of “Fax” to Disabled', 'high', true],
  ], { needsAdmin: true, ageMs: MINUTE }),
];

let history: PlanView[] = [
  plan('files_move', 'mcp:claude-code', 'Move 3 old installers to the Recycle Bin', [
    ['Move Setup-1.2.exe to the Recycle Bin', 'medium', true, 'done'],
    ['Move Setup-1.3.exe to the Recycle Bin', 'medium', true, 'undone'],
    ['Move Setup-1.4.exe to the Recycle Bin', 'medium', true, 'done'],
  ], { state: 'done', ageMs: 3 * HOUR }),
  plan('files_sort', 'agent:opencode:run', 'Sort Desktop screenshots', [
    [`Move shot-1.png into ${HOME}\\Desktop\\Screenshots`, 'medium', true, 'done'],
    [`Move shot-2.png into ${HOME}\\Desktop\\Screenshots`, 'medium', true, 'unsure'],
    [`Move shot-3.png into ${HOME}\\Desktop\\Screenshots`, 'medium', true, 'notRun'],
  ], { state: 'failed', ageMs: 26 * HOUR, error: 'The app stopped while this plan ran; check the steps marked unsure.' }),
  plan('run_command', 'mcp:claude-code', 'Run the tests of the API project', [[`Run \`cargo test\` in ${HOME}\\Projects\\api`, 'high', false, 'failed', 'The command ended with exit code 101.', { text: 'cargo test', cwd: `${HOME}\\Projects\\api` }]], {
    state: 'failed',
    ageMs: 2 * 24 * HOUR,
    error: 'Step 1 failed: the command ended with exit code 101.',
  }),
  plan('files_rename', 'mcp:mcp', 'Rename report.txt to report-2026.txt', [[`Rename ${HOME}\\Documents\\report.txt to report-2026.txt`, 'medium', true]], { state: 'denied', ageMs: 4 * 24 * HOUR }),
];

let roots: AgentRoot[] = [
  { path: `${HOME}\\Downloads`, access: 'readWrite' },
  { path: `${HOME}\\Desktop`, access: 'readWrite' },
  { path: `${HOME}\\Documents`, access: 'readWrite' },
];
let server: ServerStatus = { enabled: true, running: true, port: 47615, url: 'http://127.0.0.1:47615/mcp', error: null };
let token = hash('first-token');
let demoQueued = false;

const tampered = 1;

function status(): AgentsStatus {
  return { available: true, error: null, enabled: server.enabled, server, url: server.url, roots, skippedRoots: [], pendingCount: pending.length };
}

/** Once per page: a plan arrives a few seconds in, as an agent would send it. */
function queueDemo() {
  if (demoQueued) return;
  demoQueued = true;
  window.setTimeout(() => {
    const next = { ...sortPlan(), interactive: true };
    pending = [...pending, next];
    mockEmit(AGENTS_PLAN_SUBMITTED, {
      planId: next.planId, tool: next.tool, summary: next.summary, actor: next.actor, stepCount: next.steps.length,
      needsAdmin: next.needsAdmin, risk: next.risk, createdMs: next.createdMs, expiresMs: next.expiresMs, interactive: next.interactive,
    });
  }, 6000);
}

function take(planId: unknown): PlanView {
  const found = [...pending, ...history].find((item) => item.planId === planId);
  if (!found) throw new Error(`The plan ${String(planId)} was not found.`);
  return found;
}

function decide(found: PlanView, state: PlanState, steps: StepStatus | null): PlanView {
  const decided: PlanView = {
    ...found,
    state,
    decidedMs: Date.now(),
    decidedBy: 'user',
    interactive: false,
    steps: steps ? found.steps.map((step) => ({ ...step, status: steps })) : found.steps,
  };
  pending = pending.filter((item) => item.planId !== found.planId);
  history = [decided, ...history];
  return decided;
}

const wait = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

export async function mockAgents(command: string, args?: Record<string, unknown>): Promise<unknown> {
  switch (command) {
    case 'agents_status':
      queueDemo();
      return status();
    case 'agents_pending':
      return { plans: pending, tampered, unreadable: 0 } satisfies PendingView;
    case 'agents_plan':
      return take(args?.planId);
    case 'agents_history':
      return { plans: history.slice(0, Number(args?.limit ?? 50)), tampered: 0, unreadable: 0 } satisfies HistoryView;
    case 'agents_approve': {
      const found = take(args?.planId);
      if (found.state !== 'pending') throw new Error(`The plan is ${found.state}, so it cannot become approved.`);
      if (args?.hash !== found.hash) throw new Error('The plan changed since you saw it; open it again.');
      await wait(700);
      mockEmit(AGENTS_PLAN_DECIDED, { planId: found.planId, state: 'approved' });
      if (found.interactive) {
        decide(found, 'done', 'done');
        mockEmit(AGENTS_PLAN_FINISHED, { planId: found.planId, state: 'done' });
        return { kind: 'handedToAgent', planId: found.planId } satisfies ApproveView;
      }
      const done = decide(found, 'done', 'done');
      mockEmit(AGENTS_PLAN_FINISHED, { planId: found.planId, state: 'done' });
      return {
        kind: 'executed',
        report: { planId: done.planId, state: 'done', error: null, result: null, steps: done.steps.map(({ index, describe, undoable, status: stepStatus, error }) => ({ index, describe, undoable, status: stepStatus, error })) },
      } satisfies ApproveView;
    }
    case 'agents_deny': {
      const denied = decide(take(args?.planId), 'denied', null);
      mockEmit(AGENTS_PLAN_DECIDED, { planId: denied.planId, state: 'denied' });
      return denied;
    }
    case 'agents_undo_plan':
    case 'agents_undo_step': {
      const found = take(args?.planId);
      const only = command === 'agents_undo_step' ? Number(args?.index) : null;
      const undone = found.steps.filter((step) => step.undoable && step.status === 'done' && (only === null || step.index === only)).map((step) => step.index);
      if (undone.length === 0) throw new Error('Nothing in this plan can be undone now.');
      history = history.map((item) =>
        item.planId === found.planId ? { ...item, steps: item.steps.map((step) => (undone.includes(step.index) ? { ...step, status: 'undone' } : step)) } : item,
      );
      undone.forEach((index) => mockEmit(AGENTS_UNDO_FINISHED, { planId: found.planId, index, error: null }));
      return { undone: [...undone].reverse(), skipped: [] } satisfies UndoReport;
    }
    case 'agents_roots_set': {
      const asked = (args?.roots as AgentRoot[] | undefined) ?? [];
      const skipped = asked
        .filter((root) => /^C:\\Windows/i.test(root.path) || /AppData/i.test(root.path) || /^[A-Z]:\\?$/i.test(root.path))
        .map((root) => ({ name: root.path, reason: `Agents may not use ${root.path}: it is a system or secret folder.` }));
      roots = asked.filter((root) => !skipped.some((item) => item.name === root.path));
      return { roots, skipped } satisfies RootsView;
    }
    case 'agents_token_rotate':
      token = hash(`token-${Date.now()}`);
      return null;
    case 'agents_connection_info':
      return { url: server.url, token } satisfies ConnectionInfo;
    case 'agents_server_restart': {
      const { useSettingsStore } = await import('../stores/settingsStore');
      const saved = useSettingsStore.getState().settings?.agents;
      const enabled = saved?.enabled ?? true;
      const port = saved?.mcpPort ?? 47615;
      server = enabled ? { enabled, running: true, port, url: `http://127.0.0.1:${port}/mcp`, error: null } : { enabled, running: false, port: null, url: null, error: null };
      mockEmit(AGENTS_SERVER, server);
      return server;
    }
    default:
      throw new Error(`No mock for command "${command}".`);
  }
}
