import { randomUUID } from 'node:crypto';
import { outcomeOf, recipeCall, runCheckedRecipe } from './ifa-runner.mjs';
import { pausedCall } from './pause.mjs';
import { LIMITS } from './settings.mjs';

export const DEFAULT_KAKAO_BUNDLE = 'com.iwilab.KakaoTalk';

/** Which confirmation state may follow which. States with no entry after them are terminal. */
export const TRANSITIONS = Object.freeze({
  pending: Object.freeze(['confirming', 'expired', 'cancelled', 'failed']),
  confirming: Object.freeze(['sent', 'unknown', 'failed', 'expired']),
  sent: Object.freeze([]),
  unknown: Object.freeze([]),
  failed: Object.freeze([]),
  expired: Object.freeze([]),
  cancelled: Object.freeze([]),
});

/**
 * Two-step confirmation store for KakaoTalk message sending.
 *
 * Hard safety invariants:
 * - Step 1 (`createPending`) NEVER sends a message; it locks target `udid`, `appBundle`,
 *   `room`, `message`, and `stage` with a bounded TTL.
 * - Step 2 (`claimForConfirm`) requires explicit `approve === true`, matching `expectedRoom`
 *   and `expectedMessage`, and performs an atomic single-use transition (`pending -> confirming`).
 * - Before executing on the phone queue, `checkValidBeforeSend` re-checks expiry.
 * - If the send call returns `outcome === 'unknown'`, state becomes `unknown` and the phone
 *   pauses until an explicit resume, so nobody blindly retries before checking KakaoTalk.
 * - Every state change goes through `_to`, which only allows the changes in `TRANSITIONS`.
 */
export class ConfirmationStore {
  constructor({ defaultTtlMs = 5 * 60 * 1000, maxStored = 500, now = () => Date.now() } = {}) {
    this.defaultTtlMs = defaultTtlMs;
    this.maxStored = maxStored;
    this.now = now;
    this.items = new Map();
  }

  _to(item, next) {
    if (!TRANSITIONS[item.state]?.includes(next)) {
      throw new Error(`Illegal confirmation state change "${item.state}" -> "${next}"`);
    }
    item.state = next;
    item.updatedAt = new Date(this.now()).toISOString();
  }

  _refreshExpiry(item) {
    if (item && item.state === 'pending' && this.now() >= item.expiresAtMs) {
      this._to(item, 'expired');
    }
    return item;
  }

  _prune() {
    if (this.items.size <= this.maxStored) return;
    for (const [id, item] of this.items) {
      if (this.items.size <= this.maxStored) break;
      this._refreshExpiry(item);
      if (item.cleanupStatus === 'pending' || item.cleanupStatus === 'in_progress') continue;
      if (item.state !== 'pending' && item.state !== 'confirming') {
        this.items.delete(id);
      }
    }
  }

  _publicView(item) {
    if (!item) return null;
    return {
      confirmationId: item.confirmationId,
      app: item.app,
      appBundle: item.appBundle,
      action: item.action,
      state: item.state,
      stage: item.stage,
      wroteDraft: item.wroteDraft,
      cleanupStatus: item.cleanupStatus,
      udid: item.udid,
      room: item.room,
      message: item.message,
      preview: item.preview,
      result: item.result,
      error: item.error,
      createdAt: item.createdAt,
      expiresAt: item.expiresAt,
      updatedAt: item.updatedAt,
    };
  }

  createPending({
    udid = null, appBundle = DEFAULT_KAKAO_BUNDLE, room, message, stage = 'verify',
    preview = null, ttlMs,
  } = {}) {
    const confirmationId = `cfm_${randomUUID()}`;
    const nowMs = this.now();
    const effectiveTtl = Math.max(
      LIMITS.confirmTtlMinMs,
      Math.min(LIMITS.confirmTtlMaxMs, Number(ttlMs) || this.defaultTtlMs),
    );
    const item = {
      confirmationId,
      app: 'kakao',
      appBundle,
      action: 'send',
      state: 'pending',
      stage,
      udid,
      room,
      message,
      preview,
      wroteDraft: stage === 'draft' && preview?.wroteDraft === true,
      cleanupStatus: 'not_needed',
      cleanupCall: null,
      result: null,
      error: null,
      createdAt: new Date(nowMs).toISOString(),
      expiresAt: new Date(nowMs + effectiveTtl).toISOString(),
      expiresAtMs: nowMs + effectiveTtl,
      updatedAt: new Date(nowMs).toISOString(),
    };
    this.items.set(confirmationId, item);
    this._prune();
    return this._publicView(item);
  }

  get(confirmationId) {
    const item = this.items.get(confirmationId);
    if (!item) return null;
    this._refreshExpiry(item);
    return this._publicView(item);
  }

  list({ state = null } = {}) {
    const out = [];
    for (const item of this.items.values()) {
      this._refreshExpiry(item);
      if (!state || item.state === state) {
        out.push(this._publicView(item));
      }
    }
    return out.reverse();
  }

  /**
   * Atomically claim a pending confirmation for execution.
   * Requires explicit `approve === true`, `expectedRoom`, and `expectedMessage`.
   */
  claimForConfirm(confirmationId, { approve, expectedRoom, expectedMessage } = {}) {
    const item = this.items.get(confirmationId);
    if (!item) {
      return { ok: false, status: 404, code: 'confirmation_not_found', message: `Unknown confirmationId: ${confirmationId}` };
    }
    this._refreshExpiry(item);
    if (item.state === 'expired') {
      return { ok: false, status: 410, code: 'confirmation_expired', message: 'Confirmation expired before approval; prepare a new send request.' };
    }
    if (item.state !== 'pending') {
      return {
        ok: false,
        status: 409,
        code: 'confirmation_not_pending',
        message: `Confirmation is already in state "${item.state}" and cannot be confirmed again.`,
      };
    }
    if (approve !== true) {
      return {
        ok: false,
        status: 400,
        code: 'confirmation_approval_required',
        message: 'Explicit `approve: true` is required to confirm sending.',
      };
    }
    if (typeof expectedRoom !== 'string' || expectedRoom !== item.room) {
      return {
        ok: false,
        status: 400,
        code: 'confirmation_mismatch',
        message: '`expectedRoom` is required and must exactly match the pending room.',
      };
    }
    if (typeof expectedMessage !== 'string' || expectedMessage !== item.message) {
      return {
        ok: false,
        status: 400,
        code: 'confirmation_mismatch',
        message: '`expectedMessage` is required and must exactly match the pending message.',
      };
    }

    this._to(item, 'confirming');
    return { ok: true, item: this._publicView(item) };
  }

  /**
   * Re-check expiry right before sending on the serialized phone queue.
   */
  checkValidBeforeSend(confirmationId) {
    const item = this.items.get(confirmationId);
    if (!item) {
      return { ok: false, code: 'confirmation_not_found', message: `Unknown confirmationId: ${confirmationId}` };
    }
    if (this.now() >= item.expiresAtMs && TRANSITIONS[item.state].includes('expired')) {
      this._to(item, 'expired');
      return { ok: false, code: 'confirmation_expired', message: 'Confirmation expired while waiting in the phone queue.' };
    }
    if (item.state !== 'confirming') {
      return { ok: false, code: 'confirmation_not_confirming', message: `Unexpected state "${item.state}"` };
    }
    return { ok: true, item: this._publicView(item) };
  }

  markSent(confirmationId, result) {
    const item = this.items.get(confirmationId);
    if (!item) return null;
    this._to(item, 'sent');
    item.result = result;
    item.error = null;
    return this._publicView(item);
  }

  markUnknown(confirmationId, error) {
    const item = this.items.get(confirmationId);
    if (!item) return null;
    this._to(item, 'unknown');
    item.error = error;
    return this._publicView(item);
  }

  markFailed(confirmationId, error) {
    const item = this.items.get(confirmationId);
    if (!item) return null;
    this._to(item, 'failed');
    item.error = error;
    return this._publicView(item);
  }

  cancel(confirmationId, { clearInput = true } = {}) {
    const item = this.items.get(confirmationId);
    if (!item) {
      return { ok: false, status: 404, code: 'confirmation_not_found', message: `Unknown confirmationId: ${confirmationId}` };
    }
    this._refreshExpiry(item);
    if (item.state === 'cancelled') {
      return { ok: true, alreadyCancelled: true, item: this._publicView(item) };
    }
    if (item.state !== 'pending') {
      return {
        ok: false,
        status: 409,
        code: 'confirmation_not_cancellable',
        message: `Cannot cancel confirmation in state "${item.state}"`,
      };
    }
    this._to(item, 'cancelled');
    if (clearInput && item.wroteDraft) item.cleanupStatus = 'pending';
    return { ok: true, alreadyCancelled: false, item: this._publicView(item) };
  }

  // Cancellation is terminal. Only a pause before the recipe starts leaves cleanup pending.
  async cancelAndClear(confirmationId, { queue, runner, clearInput = true, waitMs = 15_000 }) {
    const cancelled = this.cancel(confirmationId, { clearInput });
    if (!cancelled.ok) return { claim: cancelled };
    const item = this.items.get(confirmationId);
    const response = (clearResult) => {
      const call = clearResult ?? { state: 'succeeded' };
      return { call: { ...call, ok: call.state === 'succeeded', confirmation: this._publicView(item), clearResult } };
    };
    if (item.cleanupStatus === 'not_needed') return response(null);
    if (item.cleanupStatus === 'pending') {
      if (!clearInput) return response(null);
      const refused = pausedCall(queue.pauseController, item.udid);
      if (refused) return response(refused);

      item.cleanupStatus = 'in_progress';
      const onPaused = (refusal) => {
        item.cleanupStatus = 'pending';
        return { ...refusal, confirmation: this._publicView(item) };
      };
      const meta = { app: 'kakao', action: 'send_cancel', udid: item.udid, waitMs, onPaused };
      item.cleanupCall = queue.enqueue(meta, async (record) => {
        const result = await runKakaoAction(runner, 'cancel', item);
        if (result.error?.outcome === 'unknown') {
          item.cleanupStatus = 'unknown';
          queue.pauseController.pinUnknownOutcome(
            item.udid,
            'KakaoTalk draft cleanup could not be verified. Check the phone before resuming.',
            { preserveReason: result.error?.code === 'paused_for_human' },
          );
        } else if (result.state === 'succeeded') item.cleanupStatus = 'cleared';
        else item.cleanupStatus = result.state === 'skipped' ? 'skipped' : 'failed';
        // Keep the terminal result even if the caller only waited for a queued snapshot.
        item.cleanupCall = { ...result, callId: record?.callId };
        return { ...result, confirmation: this._publicView(item) };
      });
    }
    return response(await item.cleanupCall);
  }
}

export async function runKakaoAction(runner, action, { room, message, udid, appBundle, stage }, options = {}) {
  const args = { room, message, app: appBundle, stage, ...options };
  if (action === 'confirm') args.confirmed = true;
  if (action === 'cancel') args.clearInput = true;
  try {
    return recipeCall(await runCheckedRecipe(runner, 'kakao-send-' + action, args, { udid }));
  } catch (err) {
    return recipeCall({ ok: false, outcome: outcomeOf(err) || 'unknown', error: err });
  }
}

// Consume an approval immediately, even if refused. Recheck pause and expiry at the phone's turn.
export async function confirmAndSend({ store, queue, confirmationId, approval, waitMs, send }) {
  const claimed = store.claimForConfirm(confirmationId, approval);
  if (!claimed.ok) return { ok: false, claim: claimed };

  const pending = claimed.item;
  const onPaused = (refusal) => ({
    ...refusal, confirmation: store.markFailed(confirmationId, refusal.error),
  });
  const refused = pausedCall(queue.pauseController, pending.udid, onPaused);
  if (refused) return { ok: true, call: refused };

  const meta = { app: 'kakao', action: 'send_confirm', udid: pending.udid, waitMs, onPaused };
  const call = await queue.enqueue(meta, async () => {
    const validNow = store.checkValidBeforeSend(confirmationId);
    if (!validNow.ok) {
      return {
        state: 'failed',
        path: 'confirmation',
        confirmation: store.get(confirmationId),
        error: { code: validNow.code, message: validNow.message },
      };
    }

    const result = await send(pending);
    const { outcome, ...executed } = result;
    try {
      queue.pauseController.syncFromDisk?.();
    } catch {
      // Corrupt disk state already sets an in-memory global pause.
    }
    const activePause = executed.state === 'succeeded' ? queue.pauseController.activePause(pending.udid) : null;
    if (outcomeOf(result) === 'unknown' || activePause || (executed.state === 'succeeded' && executed.answer?.sent !== true)) {
      const error = activePause
        ? { code: 'paused_for_human', message: activePause.reason, outcome: 'unknown' }
        : { code: 'send_unverified', ...executed.error, outcome: 'unknown' };
      const confirmation = store.markUnknown(confirmationId, error);
      // Pause inside this turn, so a call already waiting for the phone cannot send again.
      queue.pauseController.pinUnknownOutcome(
        pending.udid,
        'A KakaoTalk send could not be verified. Check the phone before resuming.',
        { preserveReason: error.code === 'paused_for_human' },
      );
      const state = error.code === 'paused_for_human' ? 'needs_user_control' : 'failed';
      const { answer: _discarded, ...safeExecuted } = executed;
      return { ...safeExecuted, state, error, confirmation };
    }
    const confirmation = executed.state === 'succeeded'
      ? store.markSent(confirmationId, executed.answer)
      : store.markFailed(confirmationId, executed.error);
    return { ...executed, confirmation };
  });
  return { ok: true, call };
}
