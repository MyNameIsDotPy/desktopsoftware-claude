import { AlertTriangle, CheckCircle2, CircleDashed, CircleHelp, Loader2, RotateCcw, ShieldAlert, Terminal, Undo2, XCircle } from 'lucide-react';
import type { ReactNode } from 'react';
import type { PlanView, StepStatus, StepView } from '../../types/agents';
import { Badge } from '../ui/Display';
import { VirtualList } from '../ui/VirtualList';
import type { Tone } from '../ui/tone';
import { RISK_LABEL, STATUS_LABEL, riskReason, runsCommand } from './words';

/** Above this many steps the list is windowed. */
const WINDOW_FROM = 40;
const ROW_HEIGHT = 64;

const RISK_TONE = { low: 'good', medium: 'warn', high: 'bad' } as const satisfies Record<string, Tone>;

const STATUS_ICON: Record<StepStatus, typeof CheckCircle2> = {
  notRun: CircleDashed,
  running: Loader2,
  unsure: CircleHelp,
  done: CheckCircle2,
  failed: XCircle,
  undone: RotateCcw,
};

const STATUS_TONE: Record<StepStatus, Tone | 'neutral'> = {
  notRun: 'neutral',
  running: 'accent',
  unsure: 'warn',
  done: 'good',
  failed: 'bad',
  undone: 'neutral',
};

/** A risk shown in text and with an icon, never by colour alone. */
export function RiskBadge({ risk }: { risk: PlanView['risk'] }) {
  return (
    <Badge tone={RISK_TONE[risk]} className="gap-1">
      {risk === 'high' && <AlertTriangle size={10} aria-hidden />}
      {RISK_LABEL[risk]}
    </Badge>
  );
}

/** Where a step is: icon and word. */
export function StatusBadge({ status }: { status: StepStatus }) {
  const Icon = STATUS_ICON[status];
  return (
    <Badge tone={STATUS_TONE[status]} className="gap-1">
      <Icon size={10} aria-hidden />
      {STATUS_LABEL[status]}
    </Badge>
  );
}

function StepRow({ plan, step, showStatus, action }: { plan: PlanView; step: StepView; showStatus: boolean; action?: ReactNode }) {
  const reason = riskReason(plan, step);
  const risky = reason !== null && (step.risk === 'high' || !step.undoable);
  const command = runsCommand(step);
  return (
    <li
      className="flex items-start gap-3 rounded-[12px] px-3 py-2"
      style={{ background: 'var(--surface-sunken)', boxShadow: risky ? 'inset 3px 0 0 var(--bad)' : undefined }}
    >
      <span className="tabular mt-0.5 w-5 shrink-0 text-right text-[11px] text-faint">{step.index + 1}</span>
      <div className="min-w-0 flex-1">
        <p className="break-words text-[13px] text-text">
          {command && <Terminal size={12} className="mr-1 inline align-[-1px]" aria-hidden />}
          {step.describe}
        </p>
        {step.command && (
          <code className="mt-1 block whitespace-pre-wrap break-all font-mono text-[12px] text-text">{step.command.text}</code>
        )}
        <div className="mt-1 flex flex-wrap items-center gap-1.5 text-[11px] text-muted">
          <RiskBadge risk={step.risk} />
          {plan.needsAdmin && step.risk === 'high' && !command && (
            <Badge tone="bad" className="gap-1">
              <ShieldAlert size={10} aria-hidden />
              Admin prompt
            </Badge>
          )}
          <span className="inline-flex items-center gap-1">
            <Undo2 size={11} aria-hidden />
            {step.undoable ? 'Can be undone' : 'Can’t be undone'}
          </span>
          {showStatus && <StatusBadge status={step.status} />}
        </div>
        {reason && risky && <p className="mt-1 text-[11.5px] font-medium" style={{ color: 'var(--bad)' }}>{reason}</p>}
        {step.status === 'unsure' && (
          <p className="mt-1 text-[11.5px] font-medium" style={{ color: 'var(--warn)' }}>
            The app stopped while this step ran: check this by hand.
          </p>
        )}
        {step.error && <p className="mt-1 text-[11.5px] text-muted">{step.error}</p>}
      </div>
      {action}
    </li>
  );
}

/** Every step of a plan: what it does, its risk, whether it can be undone. */
export function PlanSteps({ plan, showStatus = false, actionFor }: { plan: PlanView; showStatus?: boolean; actionFor?: (step: StepView) => ReactNode }) {
  if (plan.steps.length > WINDOW_FROM) {
    return (
      <VirtualList
        label={`Steps of: ${plan.summary}`}
        items={plan.steps}
        rowHeight={ROW_HEIGHT}
        getKey={(step) => step.index}
        className="max-h-[320px]"
        renderRow={(step) => (
          <ul className="pb-1.5">
            <StepRow plan={plan} step={step} showStatus={showStatus} action={actionFor?.(step)} />
          </ul>
        )}
      />
    );
  }
  return (
    <ul aria-label={`Steps of: ${plan.summary}`} className="flex flex-col gap-1.5">
      {plan.steps.map((step) => (
        <StepRow key={step.index} plan={plan} step={step} showStatus={showStatus} action={actionFor?.(step)} />
      ))}
    </ul>
  );
}
