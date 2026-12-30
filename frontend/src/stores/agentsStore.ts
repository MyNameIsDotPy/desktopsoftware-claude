import { create } from 'zustand';
import { invoke } from '../lib/bridge';
import { messageOf } from '../lib/errors';
import {
  AGENTS_PLAN_DECIDED,
  AGENTS_PLAN_FINISHED,
  AGENTS_PLAN_SUBMITTED,
  AGENTS_SERVER,
  AGENTS_STEP,
  AGENTS_UNDO_FINISHED,
  onBackendEvent,
} from '../lib/events';
import type { AgentsStatus, HistoryView, PendingView, PlanSubmittedEvent, ServerStatus } from '../types/agents';

/** How many history entries the History page shows. */
export const HISTORY_LIMIT = 100;

interface AgentsState {
  status: AgentsStatus | null;
  pending: PendingView | null;
  history: HistoryView | null;
  /** Why the last load failed. */
  error: string | null;
  /** The plan the approval dialog shows. */
  dialogPlanId: string | null;
  loadStatus: () => Promise<void>;
  loadPending: () => Promise<void>;
  loadHistory: () => Promise<void>;
  openDialog: (planId: string) => void;
  closeDialog: () => void;
}

export const useAgentsStore = create<AgentsState>((set) => ({
  status: null,
  pending: null,
  history: null,
  error: null,
  dialogPlanId: null,
  loadStatus: async () => {
    try {
      set({ status: await invoke<AgentsStatus>('agents_status'), error: null });
    } catch (error) {
      set({ error: messageOf(error) });
    }
  },
  loadPending: async () => {
    try {
      set({ pending: await invoke<PendingView>('agents_pending'), error: null });
    } catch (error) {
      set({ error: messageOf(error) });
    }
  },
  loadHistory: async () => {
    try {
      set({ history: await invoke<HistoryView>('agents_history', { limit: HISTORY_LIMIT }), error: null });
    } catch (error) {
      set({ error: messageOf(error) });
    }
  },
  openDialog: (dialogPlanId) => set({ dialogPlanId }),
  closeDialog: () => set({ dialogPlanId: null }),
}));

/** Whether a plan's agent waits for the answer (only then may the dialog pop up). */
export function asksInteractively(actor: string): boolean {
  // MCP clients wait for the decision. Runs started by the app may be
  // background runs, whose plans only queue (security.md, approval fatigue).
  return actor.startsWith('mcp:');
}

/** Whether the user is looking at the app now. */
export function windowInFront(): boolean {
  return document.visibilityState === 'visible' && document.hasFocus();
}

/** Plans the user has seen the dialog for, so one plan pops up once. */
const shown = new Set<string>();

let started: Promise<() => void> | null = null;

/**
 * Subscribes once to every agents:// event: the lists follow the engine, and
 * a plan from an agent that waits for the answer opens the approval dialog
 * when the window is in front (otherwise the app's notification tells).
 * Returns the unsubscriber; later calls share the first subscription.
 */
export function startAgentsEvents(): Promise<() => void> {
  if (started) return started;
  const store = useAgentsStore.getState;
  const refresh = () => {
    void store().loadPending();
    void store().loadStatus();
    if (store().history) void store().loadHistory();
  };
  started = Promise.all([
    onBackendEvent<PlanSubmittedEvent>(AGENTS_PLAN_SUBMITTED, (event) => {
      refresh();
      if (asksInteractively(event.actor) && windowInFront() && store().dialogPlanId === null && !shown.has(event.planId)) {
        shown.add(event.planId);
        store().openDialog(event.planId);
      }
    }),
    onBackendEvent(AGENTS_PLAN_DECIDED, refresh),
    onBackendEvent(AGENTS_PLAN_FINISHED, refresh),
    onBackendEvent(AGENTS_STEP, () => {
      if (store().history) void store().loadHistory();
    }),
    onBackendEvent(AGENTS_UNDO_FINISHED, () => {
      if (store().history) void store().loadHistory();
    }),
    onBackendEvent<ServerStatus>(AGENTS_SERVER, (server) => {
      const status = store().status;
      if (status) useAgentsStore.setState({ status: { ...status, server, url: server.url, enabled: server.enabled } });
      void store().loadStatus();
    }),
  ]).then((unlisteners) => () => {
    unlisteners.forEach((unlisten) => unlisten());
    started = null;
  });
  return started;
}

/** For tests: forget the subscription and the plans already shown. */
export function resetAgentsEvents() {
  started = null;
  shown.clear();
}
