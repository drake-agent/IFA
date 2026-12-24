import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { acquireProcessLock, ensureDir, isPidAlive, releaseProcessLock, writeJsonAtomic } from './fleet-store.mjs';
import { phoneKey } from './ifa-runner.mjs';
import { env } from './settings.mjs';

function matchingPause(pauses, udid) {
  const key = phoneKey(udid);
  const global = phoneKey(null);
  return pauses.get(key) || (key === global ? pauses.values().next().value : pauses.get(global)) || null;
}

/**
 * Per-phone human takeover (`pause` / `resume`) controller.
 * While a phone is paused, `CallQueue` ends every call that could touch it with
 * `paused_for_human`; only screen observation and `wait_auth` still run. The user can
 * act directly on their iPhone (Face ID, OTP, CAPTCHA, payment, etc.).
 */
export class PauseController {
  constructor({ onChange } = {}) {
    this.pausedDevices = new Map();
    this.onChange = onChange;
  }

  pause(udid = null, { reason = 'Human takeover requested', persistent = false } = {}) {
    const key = phoneKey(udid);
    const state = {
      udid: udid || null,
      paused: true,
      reason: String(reason || 'Human takeover requested'),
      pausedAt: new Date().toISOString(),
    };
    if (key === phoneKey(null) && (persistent || this.pausedDevices.get(key)?.persistent)) state.persistent = true;
    this.pausedDevices.set(key, state);
    this.onChange?.(key);
    return { ...state };
  }

  resume(udid = null) {
    const key = phoneKey(udid);
    const wasPaused = this.pausedDevices.delete(key);
    if (wasPaused) this.onChange?.(key);
    return {
      udid: udid || null,
      paused: false,
      wasPaused,
      resumedAt: new Date().toISOString(),
    };
  }

  status(udid = null) {
    const entry = this.pausedDevices.get(phoneKey(udid));
    if (!entry) {
      return { udid: udid || null, paused: false, reason: null, pausedAt: null };
    }
    return { ...entry };
  }

  snapshot() {
    const paused = Object.fromEntries(this.pausedDevices);
    // Manual unnamed takeovers expire with the server. Unverified input needs an explicit resume.
    if (paused.default && !paused.default.persistent) paused.default = { ...paused.default, ownerPid: process.pid };
    return paused;
  }

  /**
   * The pause that stops work on this phone, or null; `status` reads only the pause made with
   * exactly this UDID. Without a UDID a pause or a call may mean any phone, so an unnamed pause
   * stops every phone, and an unnamed call is stopped by any pause. `udid` names the one to resume.
   */
  activePause(udid = null) {
    return matchingPause(this.pausedDevices, udid);
  }
}

/** Standalone commands re-read the writer's snapshot before each input, including after a prompt. */
export class StandalonePauseController extends PauseController {
  stateDir = env('IFA_FLEET_STATE_DIR');
  statePath = join(this.stateDir, 'state.json');

  #readState() {
    try {
      const state = JSON.parse(readFileSync(this.statePath, 'utf8'));
      if (!state || typeof state !== 'object' || Array.isArray(state) ||
          (state.paused != null && (typeof state.paused !== 'object' || Array.isArray(state.paused)))) {
        throw new Error('Invalid Fleet pause state');
      }
      return state;
    } catch (err) {
      if (err.code === 'ENOENT') return { version: 1 };
      throw err;
    }
  }

  activePause(udid = null) {
    let paused;
    try {
      paused = this.#readState().paused || {};
    } catch {
      return { paused: true, udid, reason: 'Cannot read Fleet pause state' };
    }
    if (paused.default?.ownerPid && !isPidAlive(paused.default.ownerPid)) delete paused.default;
    const active = new Map(Object.entries(paused).filter(([, state]) => state?.paused));
    return matchingPause(active, udid) || super.activePause(udid);
  }

  // Reserve the writer before touching the phone so an unverified result can always be saved.
  async withWriteLock(udid, run) {
    ensureDir(this.stateDir);
    const lockPath = join(this.stateDir, 'fleet.lock');
    try {
      acquireProcessLock(lockPath, this.stateDir);
    } catch (err) {
      if (err.code !== 'fleet_state_locked') throw err;
      return pausedCall(this, udid) ?? {
        state: 'failed', path: 'pause', error: { code: err.code, message: 'Use som_type on the running server.' },
      };
    }
    try {
      this.onChange = (key) => {
        const state = this.#readState();
        state.paused ??= {};
        if (this.pausedDevices.has(key)) state.paused[key] = this.snapshot()[key];
        else delete state.paused[key];
        writeJsonAtomic(this.statePath, state);
      };
      return await run();
    } finally {
      this.onChange = null;
      releaseProcessLock(lockPath);
    }
  }
}

// A refused call can settle a pending confirmation without running its worker.
export function pausedCall(controller, udid, onPaused) {
  const entry = controller.activePause(udid);
  if (!entry) return null;
  const error = {
    code: 'paused_for_human',
    message: `Device automation is paused for human control: ${entry.reason}. Call resume when ready.`,
    pause: { ...entry },
  };
  const refusal = { state: 'needs_user_control', path: 'pause', error };
  return onPaused?.(refusal) ?? refusal;
}
