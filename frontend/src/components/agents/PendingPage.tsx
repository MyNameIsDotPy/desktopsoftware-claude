import { Inbox, ShieldAlert } from 'lucide-react';
import { useEffect } from 'react';
import { formatRelative } from '../../lib/time';
import { useAgentsStore } from '../../stores/agentsStore';
import { Button } from '../ui/Button';
import { Badge, EmptyState } from '../ui/Display';
import { GlassCard } from '../ui/GlassCard';
import { RiskBadge } from './PlanSteps';
import { actorName, clock } from './words';

/** Says how many stored entries were left out because they can't be trusted. */
export function DamagedLine({ count }: { count: number }) {
  if (count === 0) return null;
  return (
    <p className="mt-3 text-[12px]" style={{ color: 'var(--warn)' }}>
      {count} damaged {count === 1 ? 'entry was' : 'entries were'} skipped. {count === 1 ? 'It was' : 'They were'} changed outside the app and can never be
      allowed.
    </p>
  );
}

/** Plans waiting for the user, oldest first. */
export function PendingPage() {
  const pending = useAgentsStore((s) => s.pending);
  const error = useAgentsStore((s) => s.error);
  const loadPending = useAgentsStore((s) => s.loadPending);
  const openDialog = useAgentsStore((s) => s.openDialog);
  useEffect(() => void loadPending(), [loadPending]);

  const plans = pending?.plans ?? [];
  const damaged = (pending?.tampered ?? 0) + (pending?.unreadable ?? 0);
  return (
    <GlassCard title="Pending" subtitle="Changes agents asked for. Nothing happens until you allow it; plans expire after 24 hours.">
      {error && !pending && (
        <p role="alert" className="text-[12.5px]" style={{ color: 'var(--bad)' }}>
          {error}
        </p>
      )}
      {pending && plans.length === 0 ? (
        <EmptyState icon={Inbox} title="Nothing waiting" description="When an agent wants to change something, it shows up here for you to allow or deny." />
      ) : (
        <ul className="flex flex-col gap-2" aria-label="Pending plans">
          {plans.map((plan) => (
            <li key={plan.planId} className="flex flex-wrap items-center gap-3 rounded-[14px] p-3" style={{ background: 'var(--surface-sunken)' }}>
              <div className="min-w-0 flex-1">
                <p className="text-[11.5px] font-semibold text-muted">{actorName(plan.actor)}</p>
                <p className="break-words text-[13.5px] font-medium text-text">{plan.summary}</p>
                <div className="mt-1 flex flex-wrap items-center gap-1.5 text-[11.5px] text-faint">
                  <RiskBadge risk={plan.risk} />
                  {plan.needsAdmin && (
                    <Badge tone="bad" className="gap-1">
                      <ShieldAlert size={10} aria-hidden />
                      Admin prompt
                    </Badge>
                  )}
                  <span>
                    {plan.steps.length} step{plan.steps.length === 1 ? '' : 's'} · asked {formatRelative(plan.createdMs)} · expires at {clock(plan.expiresMs)}
                  </span>
                </div>
              </div>
              <div className="flex gap-2">
                <Button size="sm" variant="secondary" aria-label={`Deny: ${plan.summary}`} onClick={() => openDialog(plan.planId)}>
                  Deny…
                </Button>
                <Button size="sm" variant="primary" aria-label={`Allow: ${plan.summary}`} onClick={() => openDialog(plan.planId)}>
                  Allow…
                </Button>
              </div>
            </li>
          ))}
        </ul>
      )}
      <DamagedLine count={damaged} />
    </GlassCard>
  );
}
