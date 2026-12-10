/**
 * Per-phone human takeover (`pause` / `resume`) controller.
 * When paused, all mutating actions (`tap`, `type`, `scroll`, `kakao/confirm`)
 * return `409 paused_for_human` without touching the device so the user can
 * act directly on their iPhone (Face ID, OTP, CAPTCHA, payment, etc.).
 */
export class PauseController {
  constructor() {
    this.pausedDevices = new Map();
  }

  _key(udid) {
    return (udid || 'default').toLowerCase();
  }

  pause(udid = null, { reason = 'Human takeover requested' } = {}) {
    const key = this._key(udid);
    const state = {
      udid: udid || null,
      paused: true,
      reason: String(reason || 'Human takeover requested'),
      pausedAt: new Date().toISOString(),
    };
    this.pausedDevices.set(key, state);
    return { ...state };
  }

  resume(udid = null) {
    const key = this._key(udid);
    const wasPaused = this.pausedDevices.delete(key);
    return {
      udid: udid || null,
      paused: false,
      wasPaused,
      resumedAt: new Date().toISOString(),
    };
  }

  status(udid = null) {
    const entry = this.pausedDevices.get(this._key(udid));
    if (!entry) {
      return { udid: udid || null, paused: false, reason: null, pausedAt: null };
    }
    return { ...entry };
  }

  assertNotPaused(udid = null) {
    const entry = this.pausedDevices.get(this._key(udid));
    if (!entry) return { ok: true };
    return {
      ok: false,
      status: 409,
      code: 'paused_for_human',
      message: `Device automation is paused for human control: ${entry.reason}. Call resume when ready.`,
      pause: { ...entry },
    };
  }
}
