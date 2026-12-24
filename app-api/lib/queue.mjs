import { randomUUID } from 'node:crypto';
import { outcomeOf, phoneKey } from './ifa-runner.mjs';
import { pausedCall, PauseController } from './pause.mjs';
import { LIMITS } from './settings.mjs';

/**
 * Per-phone FIFO serialization queue + async call store (PhoneUse style).
 * Calls targeting the same UDID run strictly one at a time; different UDIDs run in parallel.
 */
export class CallQueue {
  constructor({ pauseController = new PauseController(), maxStoredCalls = 500 } = {}) {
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
    const key = phoneKey(udid);
    const global = phoneKey(null);
    // An unnamed action can touch any phone. Named phones may otherwise run in parallel.
    const prior = key === global ? this.deviceTails.values() : [this.deviceTails.get(key), this.deviceTails.get(global)];
    const result = Promise.all(prior).then(() => fn());
    const tail = result.catch(() => {});
    this.deviceTails.set(key, tail);
    tail.then(() => {
      if (this.deviceTails.get(key) === tail) this.deviceTails.delete(key);
    });
    return result;
  }

  // Only observation can run while paused. A refused call can also settle its confirmation.
  async enqueue(meta, worker) {
    const { app, action, udid = null, waitMs = LIMITS.defaultWaitMs, runWhilePaused = false, onPaused } = meta;
    const callId = `call_${randomUUID()}`;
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

    const done = this.runExclusive(udid, async () => {
      record.state = 'running';
      record.startedAt = new Date().toISOString();
      try {
        const refused = runWhilePaused ? null : pausedCall(this.pauseController, udid, onPaused);
        const outcome = refused ?? await worker(record);
        record.path = outcome.path ?? record.path ?? 'recipe';
        record.state = outcome.state || (outcome.ok === false ? 'failed' : 'succeeded');
        if (outcome.answer !== undefined) record.answer = outcome.answer;
        if (outcome.confirmation !== undefined) record.confirmation = outcome.confirmation;
        if (outcome.error !== undefined) record.error = outcome.error;
        if (outcomeOf(outcome) === 'unknown') {
          if (record.state !== 'needs_user_control') record.state = 'failed';
          record.error = { code: 'outcome_unknown', ...record.error, outcome: 'unknown' };
        }
      } catch (err) {
        record.state = 'failed';
        record.error = {
          code: err.code || 'internal_error',
          message: err.message || String(err),
          ...(err.hint ? { hint: err.hint } : {}),
          outcome: outcomeOf(err),
        };
      } finally {
        record.finishedAt = new Date().toISOString();
      }
    });

    const clampedWait = Math.max(
      0,
      Math.min(LIMITS.maxWaitMs, Number.isFinite(Number(waitMs)) ? Number(waitMs) : LIMITS.defaultWaitMs),
    );
    if (clampedWait > 0) {
      let timer;
      const timeout = new Promise((resolve) => { timer = setTimeout(resolve, clampedWait); });
      await Promise.race([done, timeout]);
      clearTimeout(timer);
    }
    return { ...record };
  }
}
