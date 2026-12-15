import { randomUUID } from 'node:crypto';
import { LIMITS } from './settings.mjs';

/**
 * Two-step confirmation store for KakaoTalk message sending.
 *
 * Hard safety invariants:
 * - Step 1 (`createPending`) NEVER sends a message; it locks target `udid`, `appBundle`,
 *   `room`, `message`, and `stage` with a bounded TTL.
 * - Step 2 (`claimForConfirm`) requires explicit `approve === true`, matching `expectedRoom`
 *   and `expectedMessage`, and performs an atomic single-use transition (`pending -> confirming`).
 * - Before executing on the phone queue, `assertStillValidBeforeSend` re-checks expiry.
 * - If the send call returns `outcome === 'unknown'`, state becomes `unknown` so callers
 *   know to check KakaoTalk rather than blindly retrying.
 */
export class ConfirmationStore {
  constructor({ defaultTtlMs = 5 * 60 * 1000, maxStored = 500, now = () => Date.now() } = {}) {
    this.defaultTtlMs = defaultTtlMs;
    this.maxStored = maxStored;
    this.now = now;
    this.items = new Map();
  }

  _refreshExpiry(item) {
    if (item && item.state === 'pending' && this.now() >= item.expiresAtMs) {
      item.state = 'expired';
      item.updatedAt = new Date(this.now()).toISOString();
    }
    return item;
  }

  _prune() {
    if (this.items.size <= this.maxStored) return;
    for (const [id, item] of this.items) {
      if (this.items.size <= this.maxStored) break;
      this._refreshExpiry(item);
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

  createPending({ udid = null, appBundle = 'com.iwilab.KakaoTalk', room, message, stage = 'verify', preview = null, ttlMs } = {}) {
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

    item.state = 'confirming';
    item.updatedAt = new Date(this.now()).toISOString();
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
    if (this.now() >= item.expiresAtMs) {
      item.state = 'expired';
      item.updatedAt = new Date(this.now()).toISOString();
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
    item.state = 'sent';
    item.result = result;
    item.error = null;
    item.updatedAt = new Date(this.now()).toISOString();
    return this._publicView(item);
  }

  markUnknown(confirmationId, error) {
    const item = this.items.get(confirmationId);
    if (!item) return null;
    item.state = 'unknown';
    item.error = error;
    item.updatedAt = new Date(this.now()).toISOString();
    return this._publicView(item);
  }

  markFailed(confirmationId, error) {
    const item = this.items.get(confirmationId);
    if (!item) return null;
    item.state = 'failed';
    item.error = error;
    item.updatedAt = new Date(this.now()).toISOString();
    return this._publicView(item);
  }

  cancel(confirmationId) {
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
    item.state = 'cancelled';
    item.updatedAt = new Date(this.now()).toISOString();
    return { ok: true, alreadyCancelled: false, item: this._publicView(item) };
  }
}
