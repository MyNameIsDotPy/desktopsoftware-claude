import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '../lib/bridge';
import { AGENTS_PLAN_DECIDED, AGENTS_PLAN_SUBMITTED, AGENTS_SERVER, onBackendEvent } from '../lib/events';
import { resetAgentsEvents, startAgentsEvents, useAgentsStore, windowInFront } from './agentsStore';

vi.mock('../lib/bridge', () => ({ invoke: vi.fn() }));

// A tiny event bus standing in for Tauri.
const handlers = new Map<string, (payload: unknown) => void>();
vi.mock('../lib/events', async (original) => ({
  ...(await original<typeof import('../lib/events')>()),
  onBackendEvent: vi.fn(async (event: string, handler: (payload: unknown) => void) => {
    handlers.set(event, handler);
    return () => handlers.delete(event);
  }),
}));

const call = vi.mocked(invoke);
const emit = (event: string, payload: unknown) => handlers.get(event)?.(payload);
const submitted = (actor: string, interactive: boolean, planId = '00000000-0000-4000-8000-000000000009') => ({
  planId, tool: 'files_sort', summary: 'Sort', actor, stepCount: 1, needsAdmin: false, risk: 'medium', createdMs: 1, expiresMs: 2, interactive,
});
const status = { available: true, error: null, enabled: true, server: { enabled: true, running: true, port: 47615, url: 'http://127.0.0.1:47615/mcp', error: null }, url: null, roots: [], skippedRoots: [], pendingCount: 1 };

describe('agentsStore', () => {
  beforeEach(() => {
    call.mockReset();
    call.mockImplementation(async (command: string) => (command === 'agents_status' ? status : command === 'agents_pending' ? { plans: [], tampered: 0, unreadable: 0 } : null));
    handlers.clear();
    resetAgentsEvents();
    useAgentsStore.setState({ status: null, pending: null, history: null, error: null, dialogPlanId: null });
    vi.spyOn(document, 'hasFocus').mockReturnValue(true);
  });
  afterEach(() => vi.restoreAllMocks());

  it('subscribes once to every agents event', async () => {
    await startAgentsEvents();
    await startAgentsEvents();
    const events = vi.mocked(onBackendEvent).mock.calls.map(([event]) => event);
    expect(new Set(events).size).toBe(6);
    expect(events.every((event) => event.startsWith('agents://'))).toBe(true);
  });

  it('refreshes and opens the dialog for an interactive plan while the window is in front', async () => {
    await startAgentsEvents();
    emit(AGENTS_PLAN_SUBMITTED, submitted('mcp:claude-code', true));
    expect(useAgentsStore.getState().dialogPlanId).toBe('00000000-0000-4000-8000-000000000009');
    await vi.waitFor(() => expect(useAgentsStore.getState().status).toEqual(status));
    expect(call).toHaveBeenCalledWith('agents_pending');
  });

  it('keeps background plans and plans in a hidden window in Pending only', async () => {
    await startAgentsEvents();
    emit(AGENTS_PLAN_SUBMITTED, submitted('agent:ollama:run', false, '00000000-0000-4000-8000-000000000010'));
    expect(useAgentsStore.getState().dialogPlanId).toBeNull();
    vi.mocked(document.hasFocus).mockReturnValue(false);
    expect(windowInFront()).toBe(false);
    emit(AGENTS_PLAN_SUBMITTED, submitted('mcp:opencode', true, '00000000-0000-4000-8000-000000000011'));
    expect(useAgentsStore.getState().dialogPlanId).toBeNull();
    expect(call).toHaveBeenCalledWith('agents_pending');
  });

  it('decides by interactive alone, never by who asks', async () => {
    await startAgentsEvents();
    // A queued plan from an MCP client stays in Pending.
    emit(AGENTS_PLAN_SUBMITTED, submitted('mcp:claude-code', false, '00000000-0000-4000-8000-000000000012'));
    expect(useAgentsStore.getState().dialogPlanId).toBeNull();
    // A run started by the app that waits for the answer pops up.
    emit(AGENTS_PLAN_SUBMITTED, submitted('agent:claude-code:run', true, '00000000-0000-4000-8000-000000000013'));
    expect(useAgentsStore.getState().dialogPlanId).toBe('00000000-0000-4000-8000-000000000013');
  });

  it('refreshes on a decision and follows the server', async () => {
    await startAgentsEvents();
    useAgentsStore.setState({ status });
    emit(AGENTS_PLAN_DECIDED, { planId: 'x', state: 'denied' });
    expect(call).toHaveBeenCalledWith('agents_pending');
    call.mockClear();
    emit(AGENTS_SERVER, { enabled: false, running: false, port: null, url: null, error: null });
    expect(useAgentsStore.getState().status?.server.running).toBe(false);
    expect(call).toHaveBeenCalledWith('agents_status');
  });

  it('keeps the reason a load failed', async () => {
    call.mockRejectedValue(new Error('BridgeError: Agents are not available: locked.'));
    await useAgentsStore.getState().loadPending();
    expect(useAgentsStore.getState().error).toBe('Agents are not available: locked.');
  });
});
