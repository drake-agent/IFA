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
      this.pauseController.clearPersistError(udid);
      try {
        let outcome = runWhilePaused ? null : pausedCall(this.pauseController, udid, onPaused);
        if (!outcome && !runWhilePaused) {
          const writeErr = this.pauseController.writableFailure();
          if (writeErr) {
            const fail = { state: 'failed', path: 'pause', error: writeErr };
            outcome = onPaused?.(fail) ?? fail;
          } else {
            outcome = pausedCall(this.pauseController, udid, onPaused);
          }
        }
        if (!outcome) outcome = await worker(record);
        record.path = outcome.path ?? record.path ?? 'recipe';
        record.state = outcome.state || (outcome.ok === false ? 'failed' : 'succeeded');
        if (outcome.answer !== undefined) record.answer = outcome.answer;
        if (outcome.confirmation !== undefined) record.confirmation = outcome.confirmation;
        if (outcome.error !== undefined) record.error = outcome.error;
        if (outcomeOf(outcome) === 'unknown') {
          if (record.state !== 'needs_user_control') record.state = 'failed';
          record.error = { code: 'outcome_unknown', ...record.error, outcome: 'unknown' };
        }
        const persistErr = this.pauseController.persistError(udid);
        if (persistErr) {
          if (record.state === 'succeeded') record.state = 'failed';
          record.error = {
            code: 'fleet_state_unwritable',
            message: persistErr.message || String(persistErr),
            ...record.error,
            pause_persisted: false,
            pause_persist_error: {
              code: persistErr.code || 'fleet_state_unwritable',
              message: persistErr.message || String(persistErr),
            },
          };
        }
      } catch (err) {
        const errOutcome = outcomeOf(err);
        if (!runWhilePaused && errOutcome === 'unknown') {
          this.pauseController.pinUnknownOutcome(
            udid,
            'Input could not be verified after an unexpected runner error. Check the phone before resuming.',
            { preserveReason: err?.code === 'paused_for_human' },
          );
        }
        const persistErr = this.pauseController.persistError(udid);
        record.state = 'failed';
        record.error = {
          code: err.code || 'internal_error',
          message: err.message || String(err),
          ...(err.hint ? { hint: err.hint } : {}),
          outcome: errOutcome,
          ...(persistErr
            ? {
                pause_persisted: false,
                pause_persist_error: {
                  code: persistErr.code || 'fleet_state_unwritable',
                  message: persistErr.message || String(persistErr),
                },
              }
            : {}),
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

  isIdle() {
    return this.deviceTails.size === 0;
  }

  async drain() {
    while (this.deviceTails.size > 0) {
      await Promise.allSettled(Array.from(this.deviceTails.values()));
    }
  }
}
