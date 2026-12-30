import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '../../lib/bridge';
import type { PlanView } from '../../types/agents';
import { ApprovalDialog } from './ApprovalDialog';
import { HASH, adminPlan, commandPlan, testPlan } from './testPlans';

vi.mock('../../lib/bridge', () => ({ invoke: vi.fn() }));
const call = vi.mocked(invoke);

function open(plan: PlanView, onClose = vi.fn()) {
  call.mockImplementation(async (command: string) => {
    if (command === 'agents_plan') return plan;
    if (command === 'agents_approve') return { kind: 'handedToAgent', planId: plan.planId };
    if (command === 'agents_deny') return { ...plan, state: 'denied' };
    return null;
  });
  render(<ApprovalDialog planId={plan.planId} onClose={onClose} />);
  return onClose;
}

describe('ApprovalDialog', () => {
  beforeEach(() => call.mockReset());

  it('shows who asks, every step with its risk, and focuses Deny', async () => {
    open(testPlan());
    expect(await screen.findByRole('dialog', { name: 'Claude Code wants to make a change' })).toBeInTheDocument();
    const steps = screen.getByRole('list', { name: /Steps of/ });
    expect(within(steps).getAllByRole('listitem')).toHaveLength(2);
    expect(within(steps).getByText('Move b.pdf into Documents')).toBeInTheDocument();
    expect(within(steps).getAllByText('Medium risk')).toHaveLength(2);
    expect(within(steps).getAllByText('Can be undone')).toHaveLength(2);
    expect(screen.getByText(/Closing leaves it in Pending/)).toBeInTheDocument();
    await waitFor(() => expect(screen.getByRole('button', { name: 'Deny' })).toHaveFocus());
  });

  it('sends the hash exactly as received', async () => {
    const user = userEvent.setup();
    open(testPlan());
    await user.click(await screen.findByRole('button', { name: 'Allow' }));
    await waitFor(() => expect(call).toHaveBeenCalledWith('agents_approve', { planId: testPlan().planId, hash: HASH }));
    expect(await screen.findByRole('dialog', { name: 'Allowed' })).toBeInTheDocument();
  });

  it('denies with the reason given', async () => {
    const user = userEvent.setup();
    const onClose = open(testPlan());
    await waitFor(() => expect(screen.getByRole('button', { name: 'Deny' })).toHaveFocus());
    await user.type(screen.getByRole('textbox', { name: /Reason if you deny/ }), 'not today');
    await user.click(screen.getByRole('button', { name: 'Deny' }));
    await waitFor(() => expect(call).toHaveBeenCalledWith('agents_deny', { planId: testPlan().planId, reason: 'not today' }));
    expect(onClose).toHaveBeenCalled();
  });

  it('asks a second time for a command, showing its exact text', async () => {
    const user = userEvent.setup();
    const plan = commandPlan();
    open(plan);
    expect(await screen.findByText('Runs a command. It can’t be undone.')).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Allow' }));
    expect(call).not.toHaveBeenCalledWith('agents_approve', expect.anything());
    expect(await screen.findByRole('dialog', { name: 'Run this command?' })).toBeInTheDocument();
    expect(screen.getByText('npm run build')).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Run it' }));
    await waitFor(() => expect(call).toHaveBeenCalledWith('agents_approve', { planId: plan.planId, hash: HASH }));
  });

  it('says when the admin prompt will come', async () => {
    open(adminPlan());
    expect(await screen.findByRole('button', { name: 'Allow (admin prompt)' })).toBeInTheDocument();
    expect(screen.getAllByText('Admin prompt').length).toBeGreaterThan(0);
    expect(screen.getByText('Needs administrator rights.')).toBeInTheDocument();
  });

  it('shows why approving failed', async () => {
    const user = userEvent.setup();
    open(testPlan());
    call.mockImplementation(async (command: string) => {
      if (command === 'agents_plan') return testPlan();
      if (command === 'agents_approve') throw new Error('BridgeError: The plan changed since you saw it.');
      return null;
    });
    await user.click(await screen.findByRole('button', { name: 'Allow' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('The plan changed since you saw it.');
  });

  it('closes without deciding on Escape', async () => {
    const user = userEvent.setup();
    const onClose = open(testPlan());
    await screen.findByRole('button', { name: 'Allow' });
    await waitFor(() => expect(screen.getByRole('button', { name: 'Deny' })).toHaveFocus());
    await user.keyboard('{Escape}');
    expect(onClose).toHaveBeenCalled();
    expect(call).not.toHaveBeenCalledWith('agents_deny', expect.anything());
  });
});
