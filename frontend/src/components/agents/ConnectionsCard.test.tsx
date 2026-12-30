import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '../../lib/bridge';
import { useNotifications } from '../../stores/notificationStore';
import type { ClientView } from '../../types/agentClients';
import { ConnectionsCard } from './ConnectionsCard';

vi.mock('../../lib/bridge', () => ({ invoke: vi.fn() }));
const call = vi.mocked(invoke);

const claude: ClientView = {
  client: 'claudeCode', title: 'Claude Code', installed: true, path: 'C:\\bin\\claude.exe', version: '2.1.330 (Claude Code)',
  connected: false, url: null, urlMatches: false, configPath: null, lastError: null,
};
const opencode: ClientView = {
  client: 'openCode', title: 'OpenCode', installed: false, path: null, version: null,
  connected: false, url: null, urlMatches: false, configPath: null, lastError: null,
};

describe('ConnectionsCard', () => {
  beforeEach(() => {
    call.mockReset();
    useNotifications.setState({ history: [], toasts: [] });
  });

  it('shows each client and connects one', async () => {
    call.mockImplementation(async (command: string) => {
      if (command === 'agents_clients') return [claude, opencode];
      if (command === 'agents_connect') return { ...claude, connected: true, url: 'http://127.0.0.1:47615/mcp', urlMatches: true };
      return null;
    });
    const user = userEvent.setup();
    render(<ConnectionsCard />);
    expect(await screen.findByText('2.1.330 (Claude Code)')).toBeInTheDocument();
    expect(screen.getByText('Not installed')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Connect OpenCode' })).toBeDisabled();
    await user.click(screen.getByRole('button', { name: 'Connect Claude Code' }));
    await waitFor(() => expect(call).toHaveBeenCalledWith('agents_connect', { client: 'claudeCode' }));
    expect(await screen.findByRole('button', { name: 'Disconnect Claude Code' })).toBeInTheDocument();
  });

  it('offers to reconnect a client on an old address, and disconnects', async () => {
    const moved = { ...claude, connected: true, url: 'http://127.0.0.1:47600/mcp', urlMatches: false };
    call.mockImplementation(async (command: string) => {
      if (command === 'agents_clients') return [moved];
      if (command === 'agents_disconnect') return { ...claude };
      return null;
    });
    const user = userEvent.setup();
    render(<ConnectionsCard />);
    expect(await screen.findByText(/old address/)).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Connect Claude Code again' })).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Disconnect Claude Code' }));
    await waitFor(() => expect(call).toHaveBeenCalledWith('agents_disconnect', { client: 'claudeCode' }));
    expect(await screen.findByRole('button', { name: 'Connect Claude Code' })).toBeInTheDocument();
  });

  it('says why connecting failed', async () => {
    call.mockImplementation(async (command: string) => {
      if (command === 'agents_clients') return [claude];
      if (command === 'agents_connect') throw new Error('BridgeError: Start the MCP server first.');
      return null;
    });
    const user = userEvent.setup();
    render(<ConnectionsCard />);
    await user.click(await screen.findByRole('button', { name: 'Connect Claude Code' }));
    await waitFor(() => expect(useNotifications.getState().history[0]).toMatchObject({ message: 'Start the MCP server first.' }));
  });
});
