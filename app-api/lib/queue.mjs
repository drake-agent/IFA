import { randomUUID } from 'node:crypto';
import { pausedOutcome } from './pause.mjs';
import { LIMITS } from './settings.mjs';

/**
 * Per-phone FIFO serialization queue + async call store (PhoneUse style).
 * Calls targeting the same UDID run strictly one at a time; different UDIDs run in parallel.
 */
export class CallQueue {
  constructor({ pauseController, maxStoredCalls = 500 }) {
    this.pauseController = pauseController;
    this.maxStoredCalls = maxStoredCalls;
    this.calls = new Map();
    this.deviceTails = new Map();
  }

  getCall(callId) {
    return this.calls.get(callId) || null;
  }

  listCalls({ limit = 50 } = {}) {
    return Array.from(this.calls.values()).slice(-limit).reverse();
  }

  _prune() {
    if (this.calls.size <= this.maxStoredCalls) return;
    // Only evict completed terminal calls; never drop queued/running jobs.
    for (const [id, rec] of this.calls) {
      if (this.calls.size <= this.maxStoredCalls) break;
      if (rec.state !== 'queued' && rec.state !== 'running') {
        this.calls.delete(id);
      }
    }
  }

  /**
   * Serialize an arbitrary async critical section on the same per-UDID FIFO tail
   * used by `enqueue`, preventing Fleet workers and legacy HTTP/MCP calls from
   * touching the same iPhone concurrently.
   */
  runExclusive(udid, fn) {
    const key = (udid || 'default').toLowerCase();
    const prev = this.deviceTails.get(key) || Promise.resolve();
    const resultPromise = prev.catch(() => {}).then(() => fn());
    const nextTail = resultPromise.catch(() => {});
    this.deviceTails.set(key, nextTail);
    nextTail.finally(() => {
      if (this.deviceTails.get(key) === nextTail) {
        this.deviceTails.delete(key);
      }
    });
    return resultPromise;
  }

  /**
   * Enqueue a job on a specific phone queue and optionally wait up to `waitMs`.
   * The worker returns `{ state?, path?, answer?, confirmation?, error? }`.
   * If the phone is paused when its turn comes, the worker does not run and the call ends
   * `needs_user_control`. `runWhilePaused` is for workers that only look at the screen or
   * check the pause themselves.
   */
  async enqueue({ app, action, udid = null, waitMs = LIMITS.defaultWaitMs, runWhilePaused = false }, worker) {
    const callId = `call_${randomUUID()}`;
    const key = (udid || 'default').toLowerCase();
    const record = {
      callId,
      app,
      action,
      udid,
      state: 'queued',
      path: null,
      answer: null,
      confirmation: null,
      error: null,
      createdAt: new Date().toISOString(),
      startedAt: null,
      finishedAt: null,
    };
    this.calls.set(callId, record);
    this._prune();

    const prev = this.deviceTails.get(key) || Promise.resolve();
    let resolveDone;
    const donePromise = new Promise((r) => {
      resolveDone = r;
    });

    const nextTail = prev
      .catch(() => {})
      .then(async () => {
        record.state = 'running';
        record.startedAt = new Date().toISOString();
        try {
          const pause = runWhilePaused ? { ok: true } : this.pauseController.assertNotPaused(udid);
          const outcome = pause.ok ? await worker(record) : pausedOutcome(pause);
          record.path = outcome.path ?? record.path ?? 'recipe';
          record.state = outcome.state || 'succeeded';
          if (outcome.answer !== undefined) record.answer = outcome.answer;
          if (outcome.confirmation !== undefined) record.confirmation = outcome.confirmation;
          if (outcome.error !== undefined) record.error = outcome.error;
        } catch (err) {
          record.state = 'failed';
          record.error = {
            code: err.code || 'internal_error',
            message: err.message || String(err),
            ...(err.hint ? { hint: err.hint } : {}),
            ...(err.outcome ? { outcome: err.outcome } : {}),
          };
        } finally {
          record.finishedAt = new Date().toISOString();
          resolveDone(record);
        }
      });

    this.deviceTails.set(key, nextTail);
    nextTail.finally(() => {
      if (this.deviceTails.get(key) === nextTail) {
        this.deviceTails.delete(key);
      }
    });

    const clampedWait = Math.max(
      0,
      Math.min(LIMITS.maxWaitMs, Number.isFinite(Number(waitMs)) ? Number(waitMs) : LIMITS.defaultWaitMs),
    );
    if (clampedWait === 0) {
      return { ...record };
    }

    const timedOut = Symbol('timeout');
    let timer;
    const winner = await Promise.race([
      donePromise,
      new Promise((r) => {
        timer = setTimeout(() => r(timedOut), clampedWait);
      }),
    ]);
    clearTimeout(timer);

    return winner === timedOut ? { ...record } : { ...winner };
  }
}
