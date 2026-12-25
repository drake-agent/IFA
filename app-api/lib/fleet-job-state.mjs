/**
 * Fleet job lifecycle. A job is created in `queued`; every later move is one row here.
 */
export const JOB_TRANSITIONS = Object.freeze([
  { from: 'queued', to: 'running', why: 'start' },
  { from: 'running', to: 'done', why: 'all steps ok' },
  { from: 'running', to: 'failed', why: 'step failed' },
  { from: 'running', to: 'paused_stuck', why: 'stuck, paused mid-job or worker exception' },
  { from: 'running', to: 'paused_stuck', why: 'crash recovery on load' },
  { from: 'running', to: 'queued', why: 'requeued before next step on shutdown' },
  { from: 'paused_stuck', to: 'queued', why: 'resume retry' },
  { from: 'paused_stuck', to: 'queued', why: 'resume skip' },
  { from: 'paused_stuck', to: 'failed', why: 'resume abort' },
].map((row) => Object.freeze(row)));

const ALLOWED = new Set(JOB_TRANSITIONS.map(({ from, to }) => `${from}>${to}`));

export const TERMINAL = Object.freeze(
  new Set(JOB_TRANSITIONS.map(({ to }) => to).filter((s) => !JOB_TRANSITIONS.some(({ from }) => from === s))),
);

export function setJobState(job, next, why) {
  if (!ALLOWED.has(`${job.state}>${next}`)) {
    throw new Error(`Illegal fleet job state move ${job.state} -> ${next} (${why})`);
  }
  job.state = next;
}
