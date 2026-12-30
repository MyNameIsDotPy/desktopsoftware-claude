import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '../../lib/bridge';
import type { Notice } from '../../stores/notificationStore';
import { NoticeItem } from './NoticeItem';

vi.mock('../../lib/bridge', () => ({ invoke: vi.fn() }));

const running: Notice = {
  id: 1, tone: 'accent', title: 'Agent run', message: 'Working', atMs: Date.now(), read: false,
  jobId: 'job-42-1767052800000', running: true, percent: null,
};

describe('NoticeItem', () => {
  beforeEach(() => vi.mocked(invoke).mockReset());

  it('offers Cancel on a running cancellable job and calls job_cancel', async () => {
    vi.mocked(invoke).mockResolvedValue(true);
    const user = userEvent.setup();
    render(<NoticeItem notice={{ ...running, cancellable: true }} />);
    await user.click(screen.getByRole('button', { name: 'Cancel Agent run' }));
    expect(invoke).toHaveBeenCalledWith('job_cancel', { id: 'job-42-1767052800000' });
    expect(await screen.findByText('Cancelling…')).toBeTruthy();
  });

  it('shows no Cancel for jobs that cannot be cancelled', () => {
    render(<NoticeItem notice={running} />);
    expect(screen.queryByRole('button', { name: /cancel/i })).toBeNull();
  });

  it('shows no Cancel once a cancellable job has finished', () => {
    render(<NoticeItem notice={{ ...running, cancellable: true, running: false, tone: 'bad', message: 'Cancelled before it finished.' }} />);
    expect(screen.queryByRole('button', { name: /cancel/i })).toBeNull();
  });
});
