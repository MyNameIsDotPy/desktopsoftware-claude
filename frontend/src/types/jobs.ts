// Mirrors crates/app/src/jobs.rs.

export type JobUndo =
  | { kind: 'quarantineRestore'; ids: string[] }
  | { kind: 'debloatRevert'; itemIds: string[] }
  /** Only offered by the Startup page, never sent by a job. */
  | { kind: 'startupRestore'; id: string };

export interface JobProgress {
  id: string;
  kind: string;
  title: string;
  /** 0-100, or null while the amount of work is unknown. */
  percent: number | null;
  message: string;
  /** The job can be stopped with `job_cancel`. */
  cancellable: boolean;
}

export interface JobDone {
  id: string;
  kind: string;
  title: string;
  ok: boolean;
  summary: string;
  undo: JobUndo | null;
  finishedAtMs: number;
}

export const JOB_PROGRESS_EVENT = 'job://progress';
export const JOB_DONE_EVENT = 'job://done';
