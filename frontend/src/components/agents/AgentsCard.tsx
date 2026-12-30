import { Bot } from 'lucide-react';
import { cn } from '../../lib/cn';
import { useAgentsStore } from '../../stores/agentsStore';
import { useUiStore } from '../../stores/uiStore';
import { StatusDot } from '../ui/Display';
import { Label } from '../sidebar/NavItem';

/** Bottom card of the Agents sidebar: plans waiting and the MCP server. */
export function AgentsCard({ expanded }: { expanded: boolean }) {
  const navigate = useUiStore((s) => s.navigate);
  const status = useAgentsStore((s) => s.status);
  const count = status?.pendingCount ?? 0;
  const waiting = !status ? 'Checking…' : count === 0 ? 'Nothing waiting' : `${count} waiting for you`;
  const server = !status ? '' : !status.available ? 'Not available' : status.server.running ? 'Server on' : status.server.error ? 'Server failed' : 'Server off';
  return (
    <button
      type="button"
      onClick={() => navigate('agentsPending')}
      aria-label={`Agents: ${waiting}${server ? `, ${server}` : ''}`}
      className={cn('flex w-full items-center gap-3 rounded-[16px] p-2 text-left transition-colors hover:bg-[var(--hover)]', !expanded && 'justify-center')}
      style={{ background: expanded ? 'var(--surface-sunken)' : undefined }}
    >
      <span className="relative grid h-[38px] w-[38px] shrink-0 place-items-center rounded-full text-accent" style={{ background: 'rgb(var(--accent-rgb) / 0.12)' }}>
        <Bot size={18} aria-hidden />
        {count > 0 && (
          <span className="tabular absolute -right-1 -top-1 grid h-4 min-w-4 place-items-center rounded-full px-1 text-[9.5px] font-bold" style={{ background: 'var(--accent)', color: 'var(--on-accent)' }}>
            {count > 99 ? '99+' : count}
          </span>
        )}
      </span>
      <Label show={expanded} className="flex min-w-0 flex-col">
        <span className="text-[12px] font-semibold text-text">{waiting}</span>
        <span className="flex items-center gap-1.5 truncate text-[11px] text-muted">
          {status && <StatusDot tone={status.server.running ? 'good' : status.server.error || !status.available ? 'bad' : 'neutral'} />}
          {server}
        </span>
      </Label>
    </button>
  );
}
