import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '../../lib/bridge';
import { useAgentsStore } from '../../stores/agentsStore';
import { useNotifications } from '../../stores/notificationStore';
import { useSettingsStore } from '../../stores/settingsStore';
import type { AppSettings } from '../../types/models';
import { AgentSettingsPage } from './AgentSettingsPage';
import { HistoryPage } from './HistoryPage';
import { PendingPage } from './PendingPage';
import { step, testPlan } from './testPlans';

vi.mock('../../lib/bridge', () => ({ invoke: vi.fn() }));
const call = vi.mocked(invoke);

const TOKEN = 'cd'.repeat(32);
const status = {
  available: true,
  error: null,
  enabled: true,
  server: { enabled: true, running: true, port: 47615, url: 'http://127.0.0.1:47615/mcp', error: null },
  url: 'http://127.0.0.1:47615/mcp',
  roots: [{ path: 'C:\\Users\\you\\Downloads', access: 'readWrite' as const }],
  skippedRoots: [],
  pendingCount: 0,
};

function answer(replies: Record<string, unknown>) {
  call.mockImplementation(async (command: string) => {
    if (!(command in replies)) return null;
    const reply = replies[command];
    if (reply instanceof Error) throw reply;
    return reply;
  });
}

beforeEach(() => {
  call.mockReset();
  useAgentsStore.setState({ status: null, pending: null, history: null, error: null, dialogPlanId: null });
  useNotifications.setState({ history: [], toasts: [] });
});

describe('PendingPage', () => {
  it('says when nothing waits, and counts damaged entries', async () => {
    answer({ agents_pending: { plans: [], tampered: 2, unreadable: 0 } });
    render(<PendingPage />);
    expect(await screen.findByText('Nothing waiting')).toBeInTheDocument();
    expect(screen.getByText(/2 damaged entries were skipped/)).toBeInTheDocument();
  });

  it('lists plans and opens the dialog', async () => {
    answer({ agents_pending: { plans: [testPlan()], tampered: 0, unreadable: 0 } });
    const user = userEvent.setup();
    render(<PendingPage />);
    expect(await screen.findByText('Sort 2 files in Downloads')).toBeInTheDocument();
    expect(screen.getByText('Claude Code')).toBeInTheDocument();
    expect(screen.queryByText(/damaged/)).toBeNull();
    await user.click(screen.getByRole('button', { name: 'Allow: Sort 2 files in Downloads' }));
    expect(useAgentsStore.getState().dialogPlanId).toBe(testPlan().planId);
  });
});

describe('HistoryPage', () => {
  const done = testPlan({
    state: 'done',
    steps: [step({ status: 'done' }), step({ index: 1, describe: 'Move b.pdf into Documents', status: 'unsure' })],
  });

  it('confirms an undo with what it reverts, then calls it', async () => {
    answer({ agents_history: { plans: [done], tampered: 0, unreadable: 0 }, agents_undo_plan: { undone: [0], skipped: [] } });
    const user = userEvent.setup();
    render(<HistoryPage />);
    expect(await screen.findByText('Sort 2 files in Downloads')).toBeInTheDocument();
    expect(screen.getAllByText('Done')).toHaveLength(2);
    expect(screen.getByText('Unsure')).toBeInTheDocument();
    expect(screen.getByText(/check this by hand/)).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Undo: Sort 2 files in Downloads' }));
    const dialog = await screen.findByRole('dialog', { name: 'Undo this plan?' });
    expect(within(dialog).getByText(/Move a.png into Images/)).toBeInTheDocument();
    expect(call).not.toHaveBeenCalledWith('agents_undo_plan', expect.anything());
    await user.click(within(dialog).getByRole('button', { name: 'Undo' }));
    await waitFor(() => expect(call).toHaveBeenCalledWith('agents_undo_plan', { planId: done.planId }));
  });

  it('undoes one step', async () => {
    answer({ agents_history: { plans: [done], tampered: 0, unreadable: 0 }, agents_undo_step: { undone: [0], skipped: [] } });
    const user = userEvent.setup();
    render(<HistoryPage />);
    await user.click(await screen.findByRole('button', { name: 'Undo step 1: Move a.png into Images' }));
    await user.click(within(await screen.findByRole('dialog', { name: 'Undo this step?' })).getByRole('button', { name: 'Undo' }));
    await waitFor(() => expect(call).toHaveBeenCalledWith('agents_undo_step', { planId: done.planId, index: 0 }));
    // An unsure step is never offered for undo.
    expect(screen.queryByRole('button', { name: /Undo step 2/ })).toBeNull();
  });
});

describe('AgentSettingsPage', () => {
  beforeEach(() => {
    useSettingsStore.setState({ settings: { agents: { roots: status.roots, mcpPort: 47615, approvalWaitMinutes: 10, enabled: true } } as AppSettings });
  });

  it('saves edited folders and shows the refused ones with reasons', async () => {
    answer({
      agents_status: status,
      agents_roots_set: {
        roots: [{ path: 'C:\\Users\\you\\Downloads', access: 'read' }],
        skipped: [{ name: 'C:\\Windows', reason: 'Agents may not use C:\\Windows: it is a system folder.' }],
      },
    });
    const user = userEvent.setup();
    render(<AgentSettingsPage />);
    const access = await screen.findByRole('radiogroup', { name: 'Access to C:\\Users\\you\\Downloads' });
    await user.click(within(access).getByRole('radio', { name: 'Read' }));
    const field = screen.getByRole('textbox', { name: /Add a folder/ });
    await user.type(field, 'Windows');
    expect(screen.getByText(/Type a full folder path/)).toBeInTheDocument();
    await user.clear(field);
    await user.type(field, 'C:\\Windows');
    await user.click(screen.getByRole('button', { name: 'Add folder' }));
    await user.click(screen.getByRole('button', { name: 'Save folders' }));
    await waitFor(() =>
      expect(call).toHaveBeenCalledWith('agents_roots_set', {
        roots: [
          { path: 'C:\\Users\\you\\Downloads', access: 'read' },
          { path: 'C:\\Windows', access: 'read' },
        ],
      }),
    );
    expect(await screen.findByRole('alert', { name: 'Folders that could not be used' })).toHaveTextContent('it is a system folder');
  });

  it('keeps the token hidden until asked, and confirms a rotation', async () => {
    answer({ agents_status: status, agents_connection_info: { url: status.url, token: TOKEN }, agents_token_rotate: null });
    const user = userEvent.setup();
    render(<AgentSettingsPage />);
    expect(screen.queryByText(TOKEN)).toBeNull();
    await user.click(screen.getByRole('button', { name: 'Show connection details' }));
    expect(await screen.findByText('http://127.0.0.1:47615/mcp', { selector: 'dd' })).toBeInTheDocument();
    expect(screen.queryByText(TOKEN)).toBeNull();
    await user.click(screen.getByRole('button', { name: 'Show token' }));
    expect(screen.getByText(TOKEN)).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Rotate token' }));
    const dialog = await screen.findByRole('dialog', { name: 'Make a new token?' });
    expect(within(dialog).getByText(/every connected client must be connected again/)).toBeInTheDocument();
    expect(call).not.toHaveBeenCalledWith('agents_token_rotate');
    await user.click(within(dialog).getByRole('button', { name: 'Make a new token' }));
    await waitFor(() => expect(call).toHaveBeenCalledWith('agents_token_rotate'));
  });

  it('turns the server off and applies it', async () => {
    answer({ agents_status: status, update_settings: { agents: { roots: status.roots, mcpPort: 47615, approvalWaitMinutes: 10, enabled: false } } });
    const user = userEvent.setup();
    render(<AgentSettingsPage />);
    await user.click(screen.getByRole('switch', { name: 'MCP server' }));
    await waitFor(() => expect(call).toHaveBeenCalledWith('update_settings', { patch: { agents: { roots: status.roots, mcpPort: 47615, approvalWaitMinutes: 10, enabled: false } } }));
    await waitFor(() => expect(call).toHaveBeenCalledWith('agents_server_restart'));
  });
});
