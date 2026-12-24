import { randomUUID } from 'node:crypto';
import { readFileSync, renameSync, unlinkSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import {
  acquireProcessLock,
  assertFileReplaceable,
  ensureDir,
  isPidAlive,
  readLiveLock,
  readValidatedFleetState,
  releaseProcessLock,
  statStamp,
  withStateWriteLock,
  writeJsonAtomic,
} from './fleet-store.mjs';
import { phoneKey } from './ifa-runner.mjs';
import { env } from './settings.mjs';

function normalizeUdid(udid) {
  if (udid == null) return null;
  const s = String(udid).trim();
  if (!s || s.toLowerCase() === 'default') return null;
  return s;
}

function matchingPause(pauses, udid) {
  const key = phoneKey(normalizeUdid(udid));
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
    this.ensureWritable = null;
    this.getLastSaveError = null;
    this.persistErrors = new Map();
  }

  persistError(udid = null) {
    return this.persistErrors.get(phoneKey(normalizeUdid(udid))) || null;
  }

  clearPersistError(udid = null) {
    this.persistErrors.delete(phoneKey(normalizeUdid(udid)));
  }

  writableFailure() {
    const err = this.ensureWritable?.();
    if (!err) return null;
    return {
      code: err.code || 'fleet_state_unwritable',
      message: err.message || String(err),
      outcome: 'not_sent',
    };
  }

  pause(
    udid = null,
    { reason = 'Human takeover requested', persistent = false, ownerPid, ownerIds, pausedAt, persist = true } = {},
  ) {
    const normalized = normalizeUdid(udid);
    const key = phoneKey(normalized);
    const prev = this.pausedDevices.get(key);
    const state = {
      udid: normalized,
      paused: true,
      reason: typeof reason === 'string' && reason ? reason.toWellFormed() : 'Human takeover requested',
      pausedAt: typeof pausedAt === 'string' && pausedAt ? pausedAt.toWellFormed() : new Date().toISOString(),
    };
    if (key === phoneKey(null)) {
      if (persistent || prev?.persistent) state.persistent = true;
      else if (ownerPid === null) state.ownerPid = null;
      else if (Number.isInteger(ownerPid) && ownerPid > 0) state.ownerPid = ownerPid;
      if (!state.persistent && Array.isArray(ownerIds)) {
        const cleanIds = ownerIds.filter((id) => typeof id === 'string' && id);
        if (cleanIds.length) state.ownerIds = cleanIds;
      }
    }
    this.pausedDevices.set(key, state);
    if (persist) {
      const persisted = this.onChange?.(key, 'pause');
      if (persisted === false) {
        this.persistErrors.set(
          key,
          this.getLastSaveError?.() ||
            Object.assign(new Error('Could not persist Fleet pause state'), { code: 'fleet_state_unwritable' }),
        );
      } else {
        this.persistErrors.delete(key);
      }
    }
    const { ownerPid: _ownerPid, ownerIds: _ownerIds, ...publicState } = state;
    return publicState;
  }

  resume(udid = null) {
    const normalized = normalizeUdid(udid);
    const key = phoneKey(normalized);
    const prev = this.pausedDevices.get(key);
    const wasPaused = this.pausedDevices.delete(key);
    if (wasPaused) {
      const persisted = this.onChange?.(key, 'resume');
      if (persisted === false) {
        if (prev) this.pausedDevices.set(key, prev);
        this.persistErrors.set(
          key,
          this.getLastSaveError?.() ||
            Object.assign(new Error('Could not persist Fleet resume state'), { code: 'fleet_state_unwritable' }),
        );
      } else {
        this.persistErrors.delete(key);
      }
    }
    return {
      udid: normalized,
      paused: this.pausedDevices.has(key),
      wasPaused,
      resumedAt: new Date().toISOString(),
    };
  }

  status(udid = null) {
    try {
      this.syncFromDisk?.();
    } catch {
      // Corrupt disk state already sets an in-memory global pause.
    }
    const normalized = normalizeUdid(udid);
    const entry = this.pausedDevices.get(phoneKey(normalized));
    if (!entry) {
      return { udid: normalized, paused: false, reason: null, pausedAt: null };
    }
    const { ownerPid: _ownerPid, ownerIds: _ownerIds, ...publicEntry } = entry;
    return publicEntry;
  }

  snapshot() {
    const paused = {};
    for (const [key, entry] of this.pausedDevices) {
      const { ownerPid, ownerIds, ...rest } = entry;
      // Manual unnamed takeovers expire with their owner process. Unverified input needs an explicit resume.
      if (key === phoneKey(null) && !rest.persistent) {
        const cleanIds = Array.isArray(ownerIds) ? ownerIds.filter((id) => typeof id === 'string' && id) : [];
        const owners = cleanIds.length ? { ownerIds: cleanIds } : {};
        paused[key] = ownerPid === null ? rest : { ...rest, ownerPid: ownerPid ?? process.pid, ...owners };
      } else {
        paused[key] = rest;
      }
    }
    return paused;
  }

  /**
   * The pause that stops work on this phone, or null; `status` reads only the pause made with
   * exactly this UDID. Without a UDID a pause or a call may mean any phone, so an unnamed pause
   * stops every phone, and an unnamed call is stopped by any pause. `udid` names the one to resume.
   */
  activePause(udid = null) {
    try {
      this.syncFromDisk?.();
    } catch {
      // Corrupt disk state already sets an in-memory global pause.
    }
    return matchingPause(this.pausedDevices, udid);
  }

  /**
   * Ensure an exact-scope persistent pause after an unknown outcome without
   * overwriting an existing human takeover reason.
   */
  pinUnknownOutcome(udid, fallbackReason, { preserveReason = false, persist = true } = {}) {
    try {
      this.syncFromDisk?.();
    } catch {
      // Corrupt disk state already sets an in-memory global pause.
    }
    const own = this.status(udid);
    if (own.paused) {
      return this.pause(udid, {
        reason: own.reason,
        persistent: true,
        pausedAt: own.pausedAt,
        persist,
      });
    }
    const active = preserveReason ? this.activePause(udid) : null;
    return this.pause(udid, { reason: active ? active.reason : fallbackReason, persistent: true, persist });
  }
}

/** Standalone commands re-read the writer's snapshot before each input, including after a prompt. */
export class StandalonePauseController extends PauseController {
  stateDir = env('IFA_FLEET_STATE_DIR');
  statePath = join(this.stateDir, 'state.json');

  #readState() {
    return readValidatedFleetState(this.statePath) ?? { version: 1 };
  }

  activePause(udid = null) {
    let state;
    try {
      state = this.#readState();
    } catch {
      return { paused: true, udid: normalizeUdid(udid), reason: 'Cannot read Fleet pause state' };
    }
    const paused = state.paused || {};
    const active = new Map();
    for (const [k, entry] of Object.entries(paused)) {
      const key = phoneKey(k.toLowerCase() === 'default' ? null : (entry?.udid || k));
      if (key === phoneKey(null) && !entry?.persistent && entry?.ownerPid && !isPidAlive(entry.ownerPid)) {
        continue;
      }
      if (entry?.paused) active.set(key, entry);
    }
    const jobsById = new Map();
    const lockOwner = readLiveLock(join(this.stateDir, 'fleet.lock'));
    // A standalone CLI process never owns a Fleet job, even if it just acquired fleet.lock in the same millisecond.
    const owner = lockOwner && lockOwner.pid !== process.pid ? lockOwner : null;
    const liveSince = Date.parse(owner?.startedAt);
    if (Array.isArray(state.jobs)) {
      for (const j of state.jobs) {
        if (!j?.jobId) continue;
        jobsById.set(j.jobId, j);
        if (j.state === 'running') {
          const live = owner && Date.parse(j.updatedAt) >= liveSince;
          if (!live) {
            const jKey = phoneKey(normalizeUdid(j.udid));
            if (!active.has(jKey)) {
              active.set(jKey, {
                udid: normalizeUdid(j.udid),
                paused: true,
                reason: 'interrupted_before_completion',
              });
            }
          }
        }
      }
    }
    if (state.activeJobs && typeof state.activeJobs === 'object') {
      for (const [k, id] of Object.entries(state.activeJobs)) {
        const job = jobsById.get(id);
        if (job?.state === 'paused_stuck' && !job.heldByPause) {
          const jKey = phoneKey(normalizeUdid(job.udid || k));
          if (!active.has(jKey)) {
            active.set(jKey, {
              udid: normalizeUdid(job.udid || k),
              paused: true,
              reason: job.stuckReason || 'Paused before restart',
            });
          }
        }
      }
    }
    return matchingPause(active, udid) || super.activePause(udid);
  }

  // Reserve the writer before touching the phone so an unverified result can always be saved.
  async withWriteLock(udid, run) {
    const lockPath = join(this.stateDir, 'fleet.lock');
    try {
      ensureDir(this.stateDir);
      acquireProcessLock(lockPath, this.stateDir);
    } catch (err) {
      if (err.code === 'fleet_state_locked') {
        return pausedCall(this, udid) ?? {
          state: 'failed', path: 'pause', error: { code: err.code, message: 'Use som_type on the running server.' },
        };
      }
      return pausedCall(this, udid) ?? {
        ok: false,
        state: 'failed',
        path: 'pause',
        error: { code: err.code || 'fleet_state_unwritable', message: err.message },
      };
    }
    let lastSaveError = null;
    try {
      const refused = pausedCall(this, udid);
      if (refused) return refused;
      this.getLastSaveError = () => lastSaveError;
      this.ensureWritable = () => {
        try {
          return withStateWriteLock(this.statePath, () => {
            for (let attempt = 0; attempt < 5; attempt += 1) {
              const beforeStamp = statStamp(this.statePath);
              this.#readState();
              if (beforeStamp !== null) {
                assertFileReplaceable(this.statePath);
                const rawBytes = readFileSync(this.statePath);
                const tmp = `${this.statePath}.${randomUUID()}.tmp`;
                try {
                  writeFileSync(tmp, rawBytes, { mode: 0o600 });
                  if (statStamp(this.statePath) !== beforeStamp) {
                    try { unlinkSync(tmp); } catch { /* ignore */ }
                    continue;
                  }
                  renameSync(tmp, this.statePath);
                } catch (err) {
                  try { unlinkSync(tmp); } catch { /* ignore */ }
                  throw err;
                }
              } else {
                const probe = join(this.stateDir, `.write-probe-${randomUUID()}.tmp`);
                try {
                  writeFileSync(probe, '{"version":1,"paused":{}}\n', { mode: 0o600 });
                } finally {
                  try {
                    unlinkSync(probe);
                  } catch {
                    // ignore
                  }
                }
              }
              lastSaveError = null;
              return null;
            }
            throw Object.assign(new Error('Fleet state changed concurrently while verifying writability'), {
              status: 409,
              code: 'fleet_state_concurrent_write',
            });
          });
        } catch (err) {
          lastSaveError = err;
          return err;
        }
      };
      const writeErr = this.writableFailure();
      if (writeErr) {
        return { ok: false, state: 'failed', path: 'pause', error: writeErr };
      }
      this.clearPersistError(udid);
      this.onChange = (key) => {
        try {
          return withStateWriteLock(this.statePath, () => {
            for (let attempt = 0; attempt < 5; attempt += 1) {
              const beforeStamp = statStamp(this.statePath);
              const state = this.#readState();
              state.paused ??= {};
              for (const existingKey of Object.keys(state.paused)) {
                if (phoneKey(existingKey) === key && existingKey !== key) delete state.paused[existingKey];
              }
              if (this.pausedDevices.has(key)) state.paused[key] = this.snapshot()[key];
              else delete state.paused[key];
              if (writeJsonAtomic(this.statePath, state, { expectedStamp: beforeStamp })) {
                lastSaveError = null;
                return true;
              }
            }
            throw Object.assign(new Error('Fleet state changed concurrently while saving'), {
              status: 409,
              code: 'fleet_state_concurrent_write',
            });
          });
        } catch (err) {
          // Never truncate an existing state.json or crash result reporting if storage is full/unwritable.
          lastSaveError = err;
          return false;
        }
      };
      const res = await run();
      const persistErr = this.persistError(udid);
      if (persistErr && res && typeof res === 'object') {
        const persistDetail = {
          code: persistErr.code || 'fleet_state_unwritable',
          message: persistErr.message || String(persistErr),
        };
        res.error = {
          code: 'fleet_state_unwritable',
          message: persistDetail.message,
          ...res.error,
          pause_persisted: false,
          pause_persist_error: persistDetail,
        };
        if (res.ok === true) res.ok = false;
        if (res.state === 'succeeded') res.state = 'failed';
      }
      return res;
    } finally {
      this.onChange = null;
      this.ensureWritable = null;
      this.getLastSaveError = null;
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
