/**
 * Per-phone human takeover (`pause` / `resume`) controller.
 * While a phone is paused, `CallQueue` ends every call that could touch it with
 * `paused_for_human`; only screen observation and `wait_auth` still run. The user can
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

  /**
   * The pause that stops work on this phone, or null; `status` reads only the pause made with
   * exactly this UDID. Without a UDID a pause or a call may mean any phone, so an unnamed pause
   * stops every phone, and an unnamed call is stopped by any pause. `udid` names the one to resume.
   */
  activePause(udid = null) {
    return (
      this.pausedDevices.get(this._key(udid)) ||
      (udid ? this.pausedDevices.get(this._key(null)) : this.pausedDevices.values().next().value) ||
      null
    );
  }

  assertNotPaused(udid = null) {
    const entry = this.activePause(udid);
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

/** The call result for a refused `assertNotPaused` check. */
export function pausedOutcome({ code, message, pause }) {
  return { state: 'needs_user_control', path: 'pause', error: { code, message, pause } };
}
