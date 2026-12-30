import { ShieldAlert, Terminal } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import { invoke } from '../../lib/bridge';
import { messageOf } from '../../lib/errors';
import { startAgentsEvents, useAgentsStore } from '../../stores/agentsStore';
import type { ApproveView, PlanView } from '../../types/agents';
import { Button } from '../ui/Button';
import { Badge } from '../ui/Display';
import { Dialog } from '../ui/Dialog';
import { PlanSteps, RiskBadge, StatusBadge } from './PlanSteps';
import { actorName, clock, isCommandPlan } from './words';

type Stage = 'review' | 'confirmCommand' | 'outcome';

/**
 * The user's decision about one plan: who asks, what every step does and
 * how risky it is. Deny has the first focus. Closing (Escape) decides
 * nothing: the plan stays in Pending. A plan of a Command-tier tool (the
 * backend says so, never guessed) asks a second time, showing every step's exact command text verbatim. Allow sends the plan's hash
 * exactly as it was received, so a changed plan is refused (ADR-004).
 */
export function ApprovalDialog({ planId, onClose }: { planId: string | null; onClose: () => void }) {
  const [plan, setPlan] = useState<PlanView | null>(null);
  const [stage, setStage] = useState<Stage>('review');
  const [outcome, setOutcome] = useState<ApproveView | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [reason, setReason] = useState('');
  const denyRef = useRef<HTMLButtonElement>(null);
  const backRef = useRef<HTMLButtonElement>(null);
  const doneRef = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    setPlan(null);
    setStage('review');
    setOutcome(null);
    setError(null);
    setReason('');
    if (!planId) return;
    let cancelled = false;
    invoke<PlanView>('agents_plan', { planId })
      .then((found) => !cancelled && setPlan(found))
      .catch((failure: unknown) => !cancelled && setError(messageOf(failure)));
    return () => {
      cancelled = true;
    };
  }, [planId]);

  // The plan arrives after the dialog opened: Deny takes the focus then.
  useEffect(() => {
    if (!plan || stage !== 'review') return;
    const frame = requestAnimationFrame(() => denyRef.current?.focus());
    return () => cancelAnimationFrame(frame);
  }, [plan, stage]);

  const refresh = () => {
    const store = useAgentsStore.getState();
    void store.loadPending();
    void store.loadStatus();
    if (store.history) void store.loadHistory();
  };

  const approve = async () => {
    if (!plan) return;
    setBusy(true);
    setError(null);
    try {
      setOutcome(await invoke<ApproveView>('agents_approve', { planId: plan.planId, hash: plan.hash }));
      setStage('outcome');
    } catch (failure) {
      setError(messageOf(failure));
      setStage('review');
    } finally {
      setBusy(false);
      refresh();
    }
  };

  const deny = async () => {
    if (!plan) return;
    setBusy(true);
    setError(null);
    try {
      const text = reason.trim();
      await invoke<PlanView>('agents_deny', { planId: plan.planId, reason: text === '' ? null : text });
      refresh();
      onClose();
    } catch (failure) {
      setError(messageOf(failure));
    } finally {
      setBusy(false);
    }
  };

  const allowLabel = plan?.needsAdmin ? 'Allow (admin prompt)' : 'Allow';
  const pending = plan?.state === 'pending';
  const command = plan !== null && isCommandPlan(plan);
  const who = plan ? actorName(plan.actor) : '';

  if (stage === 'confirmCommand' && plan) {
    // Every step of a command plan, each with its exact command text. A
    // step the backend gave no text for can't be confirmed, so Run is off.
    const missing = plan.steps.some((step) => step.command === null);
    return (
      <Dialog
        open={planId !== null}
        onClose={onClose}
        busy={busy}
        width="lg"
        initialFocusRef={backRef}
        title="Run this command?"
        description="It runs with your rights in the folder shown, and it can’t be undone."
        footer={
          <>
            <Button ref={backRef} variant="ghost" onClick={() => setStage('review')} disabled={busy}>
              Back
            </Button>
            <Button variant="danger" icon={Terminal} loading={busy} disabled={missing} onClick={() => void approve()}>
              {plan.needsAdmin ? 'Run it (admin prompt)' : 'Run it'}
            </Button>
          </>
        }
      >
        <ul className="flex flex-col gap-2" aria-label="Commands">
          {plan.steps.map((step) => (
            <li key={step.index}>
              {step.command ? (
                <>
                  <pre
                    className="overflow-x-auto whitespace-pre-wrap break-all rounded-[12px] px-3 py-2 font-mono text-[12.5px] text-text"
                    style={{ background: 'var(--surface-sunken)', boxShadow: 'inset 3px 0 0 var(--bad)' }}
                  >
                    {step.command.text}
                  </pre>
                  <p className="mt-1 text-[11.5px] text-muted">
                    In <span className="font-mono">{step.command.cwd}</span>. {step.describe}
                  </p>
                </>
              ) : (
                <>
                  <p className="rounded-[12px] px-3 py-2 text-[12.5px] text-text" style={{ background: 'var(--surface-sunken)', boxShadow: 'inset 3px 0 0 var(--bad)' }}>
                    {step.describe}
                  </p>
                  <p className="mt-1 text-[11.5px] font-medium" style={{ color: 'var(--bad)' }}>
                    The app can’t show the exact command of this step, so it can’t be run from here.
                  </p>
                </>
              )}
            </li>
          ))}
        </ul>
        {error && (
          <p role="alert" className="mt-3 text-[12.5px]" style={{ color: 'var(--bad)' }}>
            {error}
          </p>
        )}
      </Dialog>
    );
  }

  if (stage === 'outcome' && plan && outcome) {
    return (
      <Dialog
        open={planId !== null}
        onClose={onClose}
        initialFocusRef={doneRef}
        title={outcome.kind === 'handedToAgent' ? 'Allowed' : outcome.report.state === 'done' ? 'Done' : 'It stopped'}
        description={
          outcome.kind === 'handedToAgent'
            ? `${who} is carrying it out now. You can follow it in History.`
            : (outcome.report.error ?? 'Every step ran.')
        }
        footer={
          <Button ref={doneRef} variant="primary" onClick={onClose}>
            Close
          </Button>
        }
      >
        {outcome.kind === 'executed' && (
          <ul aria-label="Step results" className="flex flex-col gap-1.5">
            {outcome.report.steps.map((step) => (
              <li key={step.index} className="flex items-start gap-2 rounded-[12px] px-3 py-2 text-[12.5px]" style={{ background: 'var(--surface-sunken)' }}>
                <StatusBadge status={step.status} />
                <span className="min-w-0 flex-1 break-words text-text">
                  {step.describe}
                  {step.error && <span className="block text-[11.5px] text-muted">{step.error}</span>}
                </span>
              </li>
            ))}
          </ul>
        )}
      </Dialog>
    );
  }

  return (
    <Dialog
      open={planId !== null}
      onClose={onClose}
      busy={busy}
      width="lg"
      initialFocusRef={denyRef}
      title={plan ? `${who} wants to make a change` : 'An agent wants to make a change'}
      description={plan?.summary ?? (error ? undefined : 'Loading…')}
      footer={
        plan && pending ? (
          <>
            <span className="mr-auto self-center text-[11.5px] text-faint">Closing leaves it in Pending.</span>
            <Button ref={denyRef} variant="secondary" onClick={() => void deny()} disabled={busy}>
              Deny
            </Button>
            <Button
              variant="primary"
              {...(plan.needsAdmin ? { icon: ShieldAlert } : {})}
              loading={busy}
              onClick={() => (command ? setStage('confirmCommand') : void approve())}
            >
              {allowLabel}
            </Button>
          </>
        ) : (
          <Button ref={denyRef} variant="secondary" onClick={onClose}>
            Close
          </Button>
        )
      }
    >
      {plan && (
        <div className="flex flex-col gap-3 pb-1">
          <div className="flex flex-wrap items-center gap-2 text-[12px] text-muted">
            <RiskBadge risk={plan.risk} />
            {plan.needsAdmin && (
              <Badge tone="bad" className="gap-1">
                <ShieldAlert size={10} aria-hidden />
                Admin prompt
              </Badge>
            )}
            <span>
              {plan.steps.length} step{plan.steps.length === 1 ? '' : 's'}
            </span>
            {pending ? <span>· Expires at {clock(plan.expiresMs)}</span> : <span>· No longer waiting for you</span>}
          </div>
          <PlanSteps plan={plan} />
          {pending && (
            <label className="flex flex-col gap-1 text-[12px] text-muted">
              Reason if you deny (optional, the agent is told)
              <input
                value={reason}
                maxLength={500}
                onChange={(event) => setReason(event.target.value)}
                className="h-9 rounded-[10px] border border-border bg-transparent px-3 text-[13px] text-text outline-none focus:border-[var(--accent)]"
              />
            </label>
          )}
        </div>
      )}
      {error && (
        <p role="alert" className="pb-1 text-[12.5px]" style={{ color: 'var(--bad)' }}>
          {error}
        </p>
      )}
    </Dialog>
  );
}

/**
 * The dialog over every page, for the plan the store points at. Mounted
 * once in App: it subscribes to the agents:// events for the app's lifetime
 * and loads the status and pending plans.
 */
export function ApprovalHost() {
  const planId = useAgentsStore((s) => s.dialogPlanId);
  const close = useAgentsStore((s) => s.closeDialog);
  useEffect(() => {
    void startAgentsEvents();
    void useAgentsStore.getState().loadStatus();
    void useAgentsStore.getState().loadPending();
  }, []);
  return <ApprovalDialog planId={planId} onClose={close} />;
}
