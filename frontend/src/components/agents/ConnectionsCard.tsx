import { Link2, Link2Off, RefreshCw } from 'lucide-react';
import { useCallback, useEffect, useState } from 'react';
import { invoke } from '../../lib/bridge';
import { messageOf } from '../../lib/errors';
import { useAgentsStore } from '../../stores/agentsStore';
import { notify } from '../../stores/notificationStore';
import { useSettingsStore } from '../../stores/settingsStore';
import type { ClientKind, ClientView } from '../../types/agentClients';
import { Button, IconButton } from '../ui/Button';
import { StatusDot } from '../ui/Display';
import { GlassCard } from '../ui/GlassCard';

function stateLine(client: ClientView): string {
  if (!client.installed && !client.connected) return 'Not installed';
  if (!client.connected) return 'Not connected';
  if (!client.urlMatches) return client.url ? `Connected to an old address (${client.url})` : 'Connected';
  return 'Connected';
}

/** Claude Code and OpenCode: installed, version, connected, with Connect / Disconnect. */
export function ConnectionsCard() {
  const [clients, setClients] = useState<ClientView[] | null>(null);
  const [busy, setBusy] = useState<ClientKind | 'all' | null>(null);
  const server = useAgentsStore((s) => s.status?.server);
  const configuredPort = useSettingsStore((s) => s.settings?.agents.mcpPort);
  // The configured port was taken: the server took the next free one.
  const movedUrl = server?.running && server.port !== null && configuredPort !== undefined && server.port !== configuredPort ? server.url : null;

  const load = useCallback(async () => {
    setBusy('all');
    try {
      setClients(await invoke<ClientView[]>('agents_clients'));
    } catch (error) {
      notify('high', 'Could not check the clients', messageOf(error));
    } finally {
      setBusy(null);
    }
  }, []);
  useEffect(() => void load(), [load]);

  const change = async (client: ClientView, connect: boolean) => {
    setBusy(client.client);
    try {
      const next = await invoke<ClientView>(connect ? 'agents_connect' : 'agents_disconnect', { client: client.client });
      setClients((all) => all?.map((item) => (item.client === next.client ? next : item)) ?? [next]);
      notify('low', connect ? `${client.title} connected` : `${client.title} disconnected`, connect ? 'It can use the app’s tools from its next start.' : undefined);
    } catch (error) {
      notify('high', connect ? `Could not connect ${client.title}` : `Could not disconnect ${client.title}`, messageOf(error));
      void load();
    } finally {
      setBusy(null);
    }
  };

  return (
    <GlassCard
      title="Connections"
      subtitle="Adds the app’s tools to Claude Code or OpenCode, each with a token of its own. Disconnecting stops that token at once."
      actions={<IconButton icon={RefreshCw} label="Check again" onClick={() => void load()} disabled={busy !== null} />}
    >
      {movedUrl && (
        <p role="status" className="mb-3 text-[12px]" style={{ color: 'var(--warn)' }}>
          The server runs on port {server?.port} because port {configuredPort} was taken. Clients connected here were moved. Clients you set up yourself need the
          new address: <span className="break-all font-mono">{movedUrl}</span>
        </p>
      )}
      {!clients ? (
        <p className="text-[12.5px] text-muted">Checking…</p>
      ) : (
        <ul className="flex flex-col gap-2" aria-label="Clients">
          {clients.map((client) => (
            <li key={client.client} className="flex flex-wrap items-center gap-3 rounded-[12px] p-3" style={{ background: 'var(--surface-sunken)' }}>
              <div className="min-w-0 flex-1">
                <p className="text-[13px] font-semibold text-text">
                  {client.title}
                  {client.version && <span className="ml-2 text-[11.5px] font-normal text-faint">{client.version}</span>}
                </p>
                <p className="flex items-center gap-1.5 text-[12px] text-muted">
                  <StatusDot tone={client.connected ? (client.urlMatches ? 'good' : 'warn') : 'neutral'} />
                  {stateLine(client)}
                </p>
                {client.configPath && <p className="mt-0.5 break-all font-mono text-[11px] text-faint">{client.configPath}</p>}
                {client.lastError && (
                  <p className="mt-1 text-[12px]" style={{ color: 'var(--bad)' }}>
                    {client.lastError}
                  </p>
                )}
              </div>
              {client.connected ? (
                <div className="flex gap-2">
                  {!client.urlMatches && client.installed && (
                    <Button size="sm" icon={Link2} onClick={() => void change(client, true)} loading={busy === client.client} aria-label={`Connect ${client.title} again`}>
                      Connect again
                    </Button>
                  )}
                  <Button size="sm" variant="ghost" icon={Link2Off} onClick={() => void change(client, false)} disabled={busy !== null} aria-label={`Disconnect ${client.title}`}>
                    Disconnect
                  </Button>
                </div>
              ) : (
                <Button
                  size="sm"
                  variant="primary"
                  icon={Link2}
                  onClick={() => void change(client, true)}
                  loading={busy === client.client}
                  disabled={!client.installed || (busy !== null && busy !== client.client)}
                  aria-label={`Connect ${client.title}`}
                >
                  Connect
                </Button>
              )}
            </li>
          ))}
        </ul>
      )}
    </GlassCard>
  );
}
