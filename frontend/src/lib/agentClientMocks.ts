// Mocks of agents_clients / agents_connect / agents_disconnect for
// browser-only UI work (`?mockBridge=1`).
import type { ClientKind, ClientView } from '../types/agentClients';

const URL = 'http://127.0.0.1:47615/mcp';

let clients: ClientView[] = [
  {
    client: 'claudeCode', title: 'Claude Code', installed: true, path: 'C:\\Users\\you\\AppData\\Local\\Programs\\claude\\claude.exe',
    version: '2.1.330 (Claude Code)', connected: false, url: null, urlMatches: false, configPath: null, lastError: null,
  },
  {
    client: 'openCode', title: 'OpenCode', installed: true, path: 'C:\\Users\\you\\AppData\\Roaming\\npm\\opencode.cmd',
    version: 'opencode v2.4.2', connected: true, url: 'http://127.0.0.1:47600/mcp', urlMatches: false,
    configPath: 'C:\\Users\\you\\.config\\opencode\\opencode.json', lastError: null,
  },
];

const wait = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

function set(kind: unknown, connected: boolean): ClientView {
  const found = clients.find((item) => item.client === (kind as ClientKind));
  if (!found) throw new Error('That is not a client the app can connect (claudeCode or openCode).');
  const next: ClientView = { ...found, connected, url: connected ? URL : null, urlMatches: connected, lastError: null };
  clients = clients.map((item) => (item.client === next.client ? next : item));
  return next;
}

export async function mockAgentClients(command: string, args?: Record<string, unknown>): Promise<unknown> {
  await wait(400);
  switch (command) {
    case 'agents_clients':
      return clients;
    case 'agents_connect':
      return set(args?.client, true);
    case 'agents_disconnect':
      return set(args?.client, false);
    default:
      throw new Error(`No mock for command "${command}".`);
  }
}
