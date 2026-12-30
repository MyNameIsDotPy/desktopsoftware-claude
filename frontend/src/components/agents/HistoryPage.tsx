import { History, Undo2 } from 'lucide-react';
import { useEffect, useState } from 'react';
import { invoke } from '../../lib/bridge';
import { messageOf } from '../../lib/errors';
import { formatRelative } from '../../lib/time';
import { useAgentsStore } from '../../stores/agentsStore';
import { notify } from '../../stores/notificationStore';
import type { PlanState, PlanView, StepView, UndoReport } from '../../types/agents';
import { Button } from '../ui/Button';
import { ConfirmDialog } from '../ui/ConfirmDialog';
import { Badge, EmptyState } from '../ui/Display';
import { GlassCard } from '../ui/GlassCard';
import type { Tone } from '../ui/tone';
import { DamagedLine } from './PendingPage';
import { PlanSteps } from './PlanSteps';
import { STATE_LABEL, actorName } from './words';

const STATE_TONE: Record<PlanState, Tone | 'neutral'> = {
  pending: 'accent',
  approved: 'accent',
  executing: 'accent',
  done: 'good',
  failed: 'bad',
  denied: 'neutral',
  expired: 'neutral',
};

/** What an undo will revert, for its confirmation. */
type UndoAsk = { plan: PlanView; step: StepView | null };

const canUndo = (step: StepView) => step.undoable && step.status === 'done';

/** What agents did, newest first, with Undo for a whole plan or one step. */
export function HistoryPage() {
  const history = useAgentsStore((s) => s.history);
  const error = useAgentsStore((s) => s.error);
  const loadHistory = useAgentsStore((s) => s.loadHistory);
  const [ask, setAsk] = useState<UndoAsk | null>(null);
  const [busy, setBusy] = useState(false);
  useEffect(() => void loadHistory(), [loadHistory]);

  const undo = async ({ plan, step }: UndoAsk) => {
    setBusy(true);
    try {
      const report = step
        ? await invoke<UndoReport>('agents_undo_step', { planId: plan.planId, index: step.index })
        : await invoke<UndoReport>('agents_undo_plan', { planId: plan.planId });
      const count = report.undone.length;
      notify('low', 'Undone', `${count} step${count === 1 ? '' : 's'} of “${plan.summary}” undone${report.skipped.length ? `; ${report.skipped.length} can’t be undone` : ''}.`);
    } catch (failure) {
      notify('high', 'Could not undo', messageOf(failure));
    } finally {
      setBusy(false);
      setAsk(null);
      void loadHistory();
    }
  };

  const plans = history?.plans ?? [];
  const reverting = ask ? (ask.step ? [ask.step] : ask.plan.steps.filter(canUndo)) : [];
  return (
    <GlassCard title="History" subtitle="What agents did in the last 30 days. Undo puts things back as they were, if nothing changed them since.">
      {error && !history && (
        <p role="alert" className="text-[12.5px]" style={{ color: 'var(--bad)' }}>
          {error}
        </p>
      )}
      {history && plans.length === 0 ? (
        <EmptyState icon={History} title="Nothing yet" description="Plans agents asked for, and what became of them, are listed here." />
      ) : (
        <ol className="flex flex-col gap-3" aria-label="Agent history">
          {plans.map((plan) => {
            const undoable = plan.steps.some(canUndo);
            return (
              <li key={plan.planId} className="rounded-[16px] p-3" style={{ background: 'var(--surface-sunken)' }}>
                <div className="mb-2 flex flex-wrap items-start gap-3">
                  <div className="min-w-0 flex-1">
                    <p className="text-[11.5px] font-semibold text-muted">
                      {actorName(plan.actor)} · {formatRelative(plan.createdMs)}
                    </p>
                    <p className="break-words text-[13.5px] font-medium text-text">{plan.summary}</p>
                    {plan.error && <p className="mt-0.5 text-[12px] text-muted">{plan.error}</p>}
                  </div>
                  <Badge tone={STATE_TONE[plan.state]}>{STATE_LABEL[plan.state]}</Badge>
                  {undoable && (
                    <Button size="sm" icon={Undo2} aria-label={`Undo: ${plan.summary}`} onClick={() => setAsk({ plan, step: null })} disabled={busy}>
                      Undo
                    </Button>
                  )}
                </div>
                <PlanSteps
                  plan={plan}
                  showStatus
                  actionFor={(step) =>
                    canUndo(step) ? (
                      <Button size="sm" variant="ghost" icon={Undo2} aria-label={`Undo step ${step.index + 1}: ${step.describe}`} onClick={() => setAsk({ plan, step })} disabled={busy}>
                        Undo
                      </Button>
                    ) : null
                  }
                />
              </li>
            );
          })}
        </ol>
      )}
      <DamagedLine count={(history?.tampered ?? 0) + (history?.unreadable ?? 0)} />
      <ConfirmDialog
        open={ask !== null}
        title={ask?.step ? 'Undo this step?' : 'Undo this plan?'}
        body={
          <>
            <span className="block">This will revert:</span>
            <span className="mt-1 block">
              {reverting.map((step) => (
                <span key={step.index} className="block">
                  · {step.describe}
                </span>
              ))}
            </span>
          </>
        }
        confirmLabel="Undo"
        busy={busy}
        onConfirm={() => ask && void undo(ask)}
        onCancel={() => setAsk(null)}
      />
    </GlassCard>
  );
}
