import { Copy, Eye, EyeOff, FolderPlus, KeyRound, RefreshCw, Trash2 } from 'lucide-react';
import { useEffect, useState } from 'react';
import { invoke } from '../../lib/bridge';
import { messageOf } from '../../lib/errors';
import { useAgentsStore } from '../../stores/agentsStore';
import { notify } from '../../stores/notificationStore';
import { useSettingsStore } from '../../stores/settingsStore';
import type { ConnectionInfo, RootsView, ServerStatus, SkippedRoot } from '../../types/agents';
import type { AgentRoot, AgentRootAccess, AgentSettings } from '../../types/models';
import { Button, IconButton } from '../ui/Button';
import { ConfirmDialog } from '../ui/ConfirmDialog';
import { StatusDot } from '../ui/Display';
import { GlassCard } from '../ui/GlassCard';
import { SegmentedControl } from '../ui/SegmentedControl';
import { Switch } from '../ui/Switch';
import { ConnectionsCard } from './ConnectionsCard';
import { looksLikeFolder } from './words';

const ACCESS: { value: AgentRootAccess; label: string }[] = [
  { value: 'read', label: 'Read' },
  { value: 'readWrite', label: 'Read and write' },
];

const INPUT = 'h-9 rounded-[10px] border border-border bg-transparent px-3 text-[13px] text-text outline-none focus:border-[var(--accent)]';

function Refused({ items }: { items: SkippedRoot[] }) {
  if (items.length === 0) return null;
  return (
    <ul role="alert" aria-label="Folders that could not be used" className="mt-3 flex flex-col gap-1">
      {items.map((item) => (
        <li key={item.name} className="text-[12px]" style={{ color: 'var(--warn)' }}>
          <span className="font-mono">{item.name}</span>: {item.reason}
        </li>
      ))}
    </ul>
  );
}

/** The folders agents may use; saved together, each checked by the app. */
function Folders() {
  const status = useAgentsStore((s) => s.status);
  const loadStatus = useAgentsStore((s) => s.loadStatus);
  const [draft, setDraft] = useState<AgentRoot[] | null>(null);
  const [path, setPath] = useState('');
  const [refused, setRefused] = useState<SkippedRoot[]>([]);
  const [busy, setBusy] = useState(false);
  const roots = draft ?? status?.roots ?? [];
  const pathError = path.trim() !== '' && !looksLikeFolder(path) ? 'Type a full folder path, such as C:\\Users\\you\\Projects.' : null;

  const edit = (next: AgentRoot[]) => setDraft(next);
  const add = () => {
    if (!looksLikeFolder(path)) return;
    edit([...roots, { path: path.trim(), access: 'read' }]);
    setPath('');
  };
  const save = async () => {
    setBusy(true);
    try {
      const result = await invoke<RootsView>('agents_roots_set', { roots });
      setRefused(result.skipped);
      setDraft(null);
      notify('low', 'Folders saved', result.skipped.length ? `${result.skipped.length} could not be used.` : undefined);
      void loadStatus();
    } catch (error) {
      notify('high', 'Could not save the folders', messageOf(error));
    } finally {
      setBusy(false);
    }
  };

  return (
    <GlassCard title="Folders" subtitle="Agents can see only these folders. Changes need your Allow; secret folders inside them stay closed.">
      {roots.length === 0 ? (
        <p className="text-[12.5px] text-muted">No folders: agents can’t see any files.</p>
      ) : (
        <ul className="flex flex-col gap-2" aria-label="Agent folders">
          {roots.map((root, index) => (
            <li key={`${root.path}-${index}`} className="flex flex-wrap items-center gap-2 rounded-[12px] p-2" style={{ background: 'var(--surface-sunken)' }}>
              <span className="min-w-0 flex-1 break-all font-mono text-[12.5px] text-text">{root.path}</span>
              <SegmentedControl
                size="sm"
                label={`Access to ${root.path}`}
                options={ACCESS}
                value={root.access}
                onChange={(access) => edit(roots.map((item, i) => (i === index ? { ...item, access } : item)))}
              />
              <IconButton icon={Trash2} label={`Remove ${root.path}`} onClick={() => edit(roots.filter((_, i) => i !== index))} />
            </li>
          ))}
        </ul>
      )}
      <div className="mt-3 flex flex-wrap items-start gap-2">
        <label className="flex min-w-[260px] flex-1 flex-col gap-1 text-[12px] text-muted">
          Add a folder
          <input
            value={path}
            placeholder="C:\Users\you\Projects"
            onChange={(event) => setPath(event.target.value)}
            onKeyDown={(event) => event.key === 'Enter' && add()}
            aria-invalid={pathError !== null}
            className={INPUT}
          />
          {pathError && <span style={{ color: 'var(--warn)' }}>{pathError}</span>}
        </label>
        <Button icon={FolderPlus} className="mt-[18px]" onClick={add} disabled={!looksLikeFolder(path)}>
          Add folder
        </Button>
      </div>
      <div className="mt-3 flex items-center gap-2">
        <Button variant="primary" onClick={() => void save()} loading={busy} disabled={draft === null}>
          Save folders
        </Button>
        {draft !== null && (
          <Button variant="ghost" onClick={() => setDraft(null)} disabled={busy}>
            Discard changes
          </Button>
        )}
      </div>
      <Refused items={draft === null && refused.length === 0 ? (status?.skippedRoots ?? []) : refused} />
    </GlassCard>
  );
}

function serverLine(server: ServerStatus | undefined): string {
  if (!server) return 'Checking…';
  if (server.running) return `Running on port ${server.port ?? '?'}`;
  if (server.error) return server.error;
  return server.enabled ? 'Starting…' : 'Off';
}

/** The MCP server: on or off, port, how long agents wait for you. */
function Server() {
  const settings = useSettingsStore((s) => s.settings);
  const update = useSettingsStore((s) => s.update);
  const status = useAgentsStore((s) => s.status);
  const loadStatus = useAgentsStore((s) => s.loadStatus);
  const agents = settings?.agents;
  const [port, setPort] = useState('');
  const [wait, setWait] = useState('');
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    if (!agents) return;
    setPort(String(agents.mcpPort));
    setWait(String(agents.approvalWaitMinutes));
  }, [agents]);

  const portNumber = Number(port);
  const waitNumber = Number(wait);
  const portOk = Number.isInteger(portNumber) && portNumber >= 1024 && portNumber <= 65535;
  const waitOk = Number.isInteger(waitNumber) && waitNumber >= 1 && waitNumber <= 60;

  const apply = async (patch: Partial<AgentSettings>, restart: boolean) => {
    if (!agents) return;
    setBusy(true);
    try {
      await update({ agents: { ...agents, ...patch } });
      if (restart) await invoke<ServerStatus>('agents_server_restart');
    } catch (error) {
      notify('high', 'Could not change the MCP server', messageOf(error));
    } finally {
      setBusy(false);
      void loadStatus();
    }
  };

  const server = status?.server;
  const changed = agents !== undefined && (portNumber !== agents.mcpPort || waitNumber !== agents.approvalWaitMinutes);
  return (
    <GlassCard
      title="MCP server"
      subtitle="Lets Claude Code and OpenCode in a terminal use the app’s tools, on this PC only."
      actions={<Switch label="MCP server" checked={agents?.enabled ?? false} disabled={!agents || busy} onChange={() => void apply({ enabled: !agents?.enabled }, true)} />}
    >
      <p className="flex items-center gap-2 text-[12.5px] text-muted">
        <StatusDot tone={server?.running ? 'good' : server?.error ? 'bad' : 'neutral'} />
        <span>{serverLine(server)}</span>
      </p>
      {server?.url && <p className="mt-1 font-mono text-[12px] text-muted">{server.url}</p>}
      <div className="mt-3 flex flex-wrap items-start gap-3">
        <label className="flex flex-col gap-1 text-[12px] text-muted">
          Port (1024–65535)
          <input value={port} inputMode="numeric" onChange={(event) => setPort(event.target.value)} aria-invalid={!portOk} className={`${INPUT} w-32`} />
        </label>
        <label className="flex flex-col gap-1 text-[12px] text-muted">
          Wait for my answer (minutes, 1–60)
          <input value={wait} inputMode="numeric" onChange={(event) => setWait(event.target.value)} aria-invalid={!waitOk} className={`${INPUT} w-32`} />
        </label>
        <Button
          className="mt-[18px]"
          variant="primary"
          disabled={!changed || !portOk || !waitOk || busy}
          onClick={() => void apply({ mcpPort: portNumber, approvalWaitMinutes: waitNumber }, portNumber !== agents?.mcpPort)}
        >
          Save
        </Button>
        <Button className="mt-[18px]" icon={RefreshCw} onClick={() => void apply({}, true)} disabled={!agents?.enabled || busy}>
          Restart
        </Button>
      </div>
    </GlassCard>
  );
}

/** The address and the secret token, shown only when asked for. */
function Connection() {
  const [info, setInfo] = useState<ConnectionInfo | null>(null);
  const [showToken, setShowToken] = useState(false);
  const [confirm, setConfirm] = useState(false);
  const [busy, setBusy] = useState(false);

  const reveal = async () => {
    try {
      setInfo(await invoke<ConnectionInfo>('agents_connection_info'));
    } catch (error) {
      notify('high', 'Could not read the connection details', messageOf(error));
    }
  };
  const copy = async (text: string, what: string) => {
    try {
      await navigator.clipboard.writeText(text);
      notify('low', `${what} copied`);
    } catch {
      notify('high', `Could not copy the ${what.toLowerCase()}`);
    }
  };
  const rotate = async () => {
    setBusy(true);
    try {
      await invoke<null>('agents_token_rotate');
      setShowToken(false);
      setInfo(info ? await invoke<ConnectionInfo>('agents_connection_info') : null);
      notify('low', 'New token made', 'Connect your MCP clients again with the new token.');
    } catch (error) {
      notify('high', 'Could not make a new token', messageOf(error));
    } finally {
      setBusy(false);
      setConfirm(false);
    }
  };

  return (
    <GlassCard title="Connection" subtitle="What a client needs to connect. Keep the token to yourself: it lets programs use the app’s tools.">
      {!info ? (
        <Button icon={Eye} onClick={() => void reveal()}>
          Show connection details
        </Button>
      ) : (
        <dl className="grid grid-cols-[auto_1fr_auto] items-center gap-x-3 gap-y-2 text-[12.5px]">
          <dt className="text-muted">Address</dt>
          <dd className="break-all font-mono text-text">{info.url ?? 'The server is not running.'}</dd>
          <dd>{info.url && <IconButton icon={Copy} label="Copy address" onClick={() => void copy(info.url ?? '', 'Address')} />}</dd>
          <dt className="text-muted">Token</dt>
          <dd className="break-all font-mono text-text" aria-label="Token">
            {showToken ? info.token : '•'.repeat(24)}
          </dd>
          <dd className="flex gap-1">
            <IconButton icon={showToken ? EyeOff : Eye} label={showToken ? 'Hide token' : 'Show token'} onClick={() => setShowToken(!showToken)} />
            <IconButton icon={Copy} label="Copy token" onClick={() => void copy(info.token, 'Token')} />
          </dd>
        </dl>
      )}
      <div className="mt-3">
        <Button icon={KeyRound} variant="ghost" onClick={() => setConfirm(true)}>
          Rotate token
        </Button>
      </div>
      <ConfirmDialog
        open={confirm}
        title="Make a new token?"
        body="The old token stops working at once: every connected client must be connected again with the new one."
        confirmLabel="Make a new token"
        tone="danger"
        busy={busy}
        onConfirm={() => void rotate()}
        onCancel={() => setConfirm(false)}
      />
    </GlassCard>
  );
}

/** Agents settings: folders, the MCP server and the connection. */
export function AgentSettingsPage() {
  const status = useAgentsStore((s) => s.status);
  const loadStatus = useAgentsStore((s) => s.loadStatus);
  useEffect(() => void loadStatus(), [loadStatus]);
  return (
    <div className="flex flex-col gap-4">
      {status && !status.available && (
        <GlassCard>
          <p role="alert" className="text-[12.5px]" style={{ color: 'var(--bad)' }}>
            {status.error ?? 'Agents are not available.'}
          </p>
        </GlassCard>
      )}
      <Folders />
      <Server />
      <Connection />
      <ConnectionsCard />
    </div>
  );
}
