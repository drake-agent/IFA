// The fleet's saved state: jobs, queues, active jobs, canaries and pauses, kept in state.json. It loads them with crash
// recovery and saves them merged with what other processes wrote.
import { realpathSync, statSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { setJobState, TERMINAL } from './fleet-job-state.mjs';
import {
  applyDefaultPauseOwner,
  assertResumeCommitAllowed,
  buildSingleKeyPauseMap,
  ensureDir,
  findDiskJob,
  isPidAlive,
  isRunningJobOwned,
  mergeDiskPausesIntoController,
  mergeFleetStateForSave,
  mergeResumedMap,
  readLiveLock,
  readValidatedFleetState,
  releaseDefaultPauseOwner,
  statStamp,
  withStateWriteLock,
  writeJsonAtomic,
} from './fleet-store.mjs';
import { phoneKey } from './ifa-runner.mjs';

const conflict = (code, message, extra) => Object.assign(new Error(message), { status: 409, code, ...extra });

export class FleetState {
  constructor({ stateDir, pauseController, maxStoredJobs }) {
    this.stateDir = stateDir;
    this.path = join(stateDir, 'state.json');
    this.pauseController = pauseController;
    this.maxStoredJobs = maxStoredJobs;

    /** @type {Map<string, object>} key = jobId */
    this.jobs = new Map();
    /** @type {Map<string, string[]>} key = udid.toLowerCase() -> queued jobIds */
    this.deviceQueues = new Map();
    /** @type {Map<string, string>} key = udid.toLowerCase() -> currently active/paused jobId */
    this.activeJobs = new Map();
    /** @type {Map<string, object>} key = canaryId */
    this.canaries = new Map();

    /** Jobs changed here since the last save. */
    this.dirtyJobIds = new Set();
    /** Jobs dropped by the storage limit; never taken back from disk. */
    this.evictedJobIds = new Set();
    /** Phones whose active job this process runs. */
    this.ownedActiveKeys = new Set();
    /** The last failed save, or null. */
    this.lastSaveError = null;
    /** Why state.json cannot be trusted; once set, nothing is saved or run. */
    this.corruptStateError = null;
    this._expiredDefault = null;

    // Pauses known to be on disk, shared by every manager of this folder on the same pause controller.
    let canonicalDir = resolve(stateDir);
    try {
      const st = statSync(stateDir);
      canonicalDir = st.ino ? `${st.dev}:${st.ino}` : realpathSync(stateDir).toLowerCase();
    } catch {
      // Fall back to resolved path when stat is unavailable.
    }
    const syncedByDir = (pauseController._syncedPauseKeysByDir ||= new Map());
    if (!syncedByDir.has(canonicalDir)) syncedByDir.set(canonicalDir, new Set());
    this.syncedPauseKeys = syncedByDir.get(canonicalDir);
  }

  /**
   * Read and validate state.json, taking over pauses other processes wrote. Throws `fleet_state_corrupted` (and pauses
   * every phone) when the file cannot be trusted.
   */
  check({ mergePauses = true, ignorePauseKey = null } = {}) {
    if (this.corruptStateError) {
      throw Object.assign(new Error(this.corruptStateError), { status: 500, code: 'fleet_state_corrupted' });
    }
    let stData;
    try {
      stData = readValidatedFleetState(this.path);
    } catch (err) {
      this.corruptStateError = `Fleet state file is corrupted or invalid (${err.message}); refusing to overwrite or run inputs.`;
      this.pauseController.pause(null, { reason: this.corruptStateError, persistent: true });
      throw Object.assign(new Error(this.corruptStateError), { status: 500, code: 'fleet_state_corrupted' });
    }
    if (mergePauses && stData?.paused) {
      mergeDiskPausesIntoController({
        diskPaused: stData.paused,
        pauseController: this.pauseController,
        syncedPauseKeys: this.syncedPauseKeys,
        ignorePauseKey,
        expiredDefault: this._expiredDefault,
      });
    }
    return stData;
  }

  /**
   * Merge this process's changes into state.json under the write lock, retrying when another process wrote meanwhile.
   * Returns false, with the reason in `lastSaveError`, when nothing was saved. Call it through FleetManager._saveState.
   */
  save({
    ignorePauseKey = null,
    deletePauseKey = null,
    pauseOnlyKey = null,
    addDefaultOwnerId = null,
    releaseDefaultOwnerId = null,
    markResumedKey = null,
    claimJob = null,
    verifyRunningJob = null,
    stuckJob = null,
    finalizeJob = null,
    resumeCommit = null,
    prependQueue = null,
    newJobId = null,
  } = {}) {
    try {
      ensureDir(this.stateDir);
      return withStateWriteLock(this.path, () => {
        for (let attempt = 0; attempt < 5; attempt += 1) {
          const beforeStamp = statStamp(this.path);
          const diskState = this.check({ ignorePauseKey });
          if (releaseDefaultOwnerId && !diskState) {
            return true;
          }
          if (pauseOnlyKey !== null && diskState) {
            const diskDefault = diskState.paused?.default;
            if (releaseDefaultOwnerId) {
              const nextPaused = releaseDefaultPauseOwner(diskState.paused, releaseDefaultOwnerId);
              if (!nextPaused) return true;
              const committed = writeJsonAtomic(
                this.path,
                { ...diskState, version: diskState.version ?? 1, paused: nextPaused },
                { expectedStamp: beforeStamp },
              );
              if (committed) {
                const defaultKey = phoneKey(null);
                if (!nextPaused.default) {
                  this.pauseController.pausedDevices.delete(defaultKey);
                  this.syncedPauseKeys.delete(defaultKey);
                } else {
                  const curMem = this.pauseController.pausedDevices.get(defaultKey);
                  if (curMem && !curMem.persistent) curMem.ownerIds = nextPaused.default.ownerIds;
                  this.syncedPauseKeys.add(defaultKey);
                }
                this.lastSaveError = null;
                return true;
              }
              continue;
            }
            const resumingKey = deletePauseKey || (ignorePauseKey === pauseOnlyKey && !addDefaultOwnerId ? pauseOnlyKey : null);
            if (resumingKey && resumingKey !== phoneKey(null)) {
              const dj = findDiskJob(diskState, diskState.activeJobs?.[resumingKey]);
              if (dj && dj.state === 'paused_stuck' && dj.stuckOutcomeUnknown) {
                throw conflict(
                  'unknown_outcome_confirmation_required',
                  'Cannot blindly resume a phone with an unverified unknown outcome. Inspect the screen first and confirmUnknown=true.',
                );
              }
            }
            const snap = this.pauseController.snapshot();
            if (addDefaultOwnerId && Object.hasOwn(snap, phoneKey(null))) {
              applyDefaultPauseOwner(
                diskDefault,
                snap.default,
                this.pauseController.pausedDevices.get(phoneKey(null)),
                addDefaultOwnerId,
              );
            }
            const nextPaused = buildSingleKeyPauseMap(diskState.paused, pauseOnlyKey, snap, deletePauseKey);
            const nextResumed = mergeResumedMap(diskState.resumed, markResumedKey);
            const committed = writeJsonAtomic(
              this.path,
              {
                ...diskState,
                version: diskState.version ?? 1,
                paused: nextPaused,
                ...(Object.keys(nextResumed).length ? { resumed: nextResumed } : {}),
              },
              { expectedStamp: beforeStamp },
            );
            if (committed) {
              if (Object.hasOwn(snap, pauseOnlyKey)) {
                this.syncedPauseKeys.add(pauseOnlyKey);
              } else {
                this.syncedPauseKeys.delete(pauseOnlyKey);
              }
              this._expiredDefault = null;
              this.lastSaveError = null;
              return true;
            }
            continue;
          }
          if (claimJob && diskState) {
            const diskActiveId = diskState.activeJobs?.[claimJob.activeKey];
            if (diskActiveId && diskActiveId !== claimJob.jobId) {
              const diskActive = findDiskJob(diskState, diskActiveId);
              if (diskActive && (diskActive.state === 'running' || diskActive.state === 'paused_stuck')) {
                throw conflict('device_already_active', `Device ${claimJob.activeKey} already has active job ${diskActiveId}`);
              }
            }
            const dj = findDiskJob(diskState, claimJob.jobId);
            if (!dj || dj.state !== 'queued') {
              if (dj) this.jobs.set(claimJob.jobId, dj);
              this.dirtyJobIds.delete(claimJob.jobId);
              throw conflict('job_already_transitioned', `Job ${claimJob.jobId} is ${dj ? dj.state : 'missing'} on disk`);
            }
            const localClaim = this.jobs.get(claimJob.jobId);
            if (localClaim && this.pauseController.activePause(localClaim.udid)) {
              throw conflict('paused_for_human', 'Device was paused before claiming job');
            }
            // Sync any operator skip or earlier step progress recorded on disk before claiming.
            if (localClaim) Object.assign(localClaim, dj);
          }
          if (verifyRunningJob && diskState) {
            const { owned, diskJob } = isRunningJobOwned(diskState, verifyRunningJob);
            if (!owned) {
              throw conflict('job_ownership_lost', `Job ${verifyRunningJob.jobId} lost running ownership on disk`, {
                diskJob,
              });
            }
          }
          if (stuckJob && diskState) {
            const { owned, diskJob: dj } = isRunningJobOwned(diskState, stuckJob);
            if (!owned) {
              if (!stuckJob.outcomeUnknown) {
                throw conflict('job_ownership_lost', `Job ${stuckJob.jobId} lost running ownership on disk`, {
                  diskJob: dj,
                });
              }
              const snap = this.pauseController.snapshot();
              const nextPaused = buildSingleKeyPauseMap(diskState.paused, stuckJob.activeKey, snap);
              const committed = writeJsonAtomic(
                this.path,
                { ...diskState, version: diskState.version ?? 1, paused: nextPaused },
                { expectedStamp: beforeStamp },
              );
              if (committed) {
                const localJob = this.jobs.get(stuckJob.jobId);
                if (localJob) {
                  if (dj) Object.assign(localJob, dj);
                  else setJobState(localJob, 'failed', 'evicted on disk');
                }
                this.dirtyJobIds.delete(stuckJob.jobId);
                this.activeJobs.delete(stuckJob.activeKey);
                this.ownedActiveKeys.delete(stuckJob.activeKey);
                if (Object.hasOwn(snap, stuckJob.activeKey)) this.syncedPauseKeys.add(stuckJob.activeKey);
                this._expiredDefault = null;
                this.lastSaveError = null;
                return true;
              }
              continue;
            }
          }
          if (finalizeJob && diskState) {
            const { owned, diskJob } = isRunningJobOwned(diskState, finalizeJob);
            if (!owned) {
              throw conflict('job_already_terminal', `Job ${finalizeJob.jobId} is ${diskJob ? diskJob.state : 'evicted'} on disk`, {
                diskJob,
              });
            }
          }
          if (resumeCommit && diskState) {
            const lockedPause = resumeCommit.abortIfPausedKey
              ? this.pauseController.pausedDevices.get(resumeCommit.abortIfPausedKey) ||
                this.pauseController.pausedDevices.get(phoneKey(null)) ||
                null
              : null;
            assertResumeCommitAllowed(diskState, resumeCommit, TERMINAL, lockedPause);
          }
          const merged = mergeFleetStateForSave({
            diskState,
            jobs: this.jobs,
            maxStoredJobs: this.maxStoredJobs,
            evictedJobIds: this.evictedJobIds,
            dirtyJobIds: this.dirtyJobIds,
            activeJobs: this.activeJobs,
            ownedActiveKeys: this.ownedActiveKeys,
            deviceQueues: this.deviceQueues,
            canaries: this.canaries,
            terminalStates: TERMINAL,
            claimJob,
            finalizeJob,
            resumeCommit,
            prependQueue,
            newJobId,
          });
          const { evictIds } = merged;
          const pausedSnapshot = this.pauseController.snapshot();
          if (deletePauseKey) delete pausedSnapshot[deletePauseKey];
          const nextResumed = mergeResumedMap(diskState?.resumed, markResumedKey);
          const committed = writeJsonAtomic(
            this.path,
            {
              version: 1,
              jobs: merged.jobs,
              deviceQueues: merged.deviceQueues,
              activeJobs: merged.activeJobs,
              paused: pausedSnapshot,
              ...(Object.keys(nextResumed).length ? { resumed: nextResumed } : {}),
              canaries: merged.canaries,
            },
            { expectedStamp: beforeStamp },
          );
          if (committed) {
            for (const id of evictIds) {
              this.jobs.delete(id);
              this.evictedJobIds.add(id);
            }
            this.dirtyJobIds.clear();
            for (const k of Object.keys(pausedSnapshot)) this.syncedPauseKeys.add(k);
            if (deletePauseKey) this.syncedPauseKeys.delete(deletePauseKey);
            this._expiredDefault = null;
            this.lastSaveError = null;
            return true;
          }
        }
        throw Object.assign(new Error('Fleet state changed concurrently while saving'), {
          status: 409,
          code: 'fleet_state_concurrent_write',
        });
      });
    } catch (err) {
      // Preserve in-memory pause/job state and never corrupt state.json or drop unknown outcomes on ENOSPC/EACCES.
      this.lastSaveError = err;
      return false;
    }
  }

  /**
   * Fill the maps from state.json at start, turning jobs a dead process left running into stuck ones. `mutated` tells
   * the manager that the recovery itself needs saving.
   */
  load({ lockPath, enforceProcessLock, autoStartWorkers }) {
    let stData;
    try {
      stData = readValidatedFleetState(this.path);
    } catch (err) {
      this.corruptStateError = `Fleet state file is corrupted or invalid (${err.message}); refusing to overwrite or run inputs.`;
      this.pauseController.pause(null, { reason: this.corruptStateError, persistent: true });
      return;
    }
    if (!stData) return { mutated: false, prependQueue: [] };
    let recoveredMutation = false;
    const prependQueue = [];
    const liveLockOwner = enforceProcessLock ? null : readLiveLock(lockPath);
    const defaultPauseLive = (st) => !st.ownerPid || isPidAlive(st.ownerPid);
    const diskPausedKeys = new Set();
    for (const [k, st] of Object.entries(stData.paused || {})) {
      if (!st?.paused) continue;
      const norm = k.toLowerCase();
      if (norm === 'default' && !st.persistent && !defaultPauseLive(st)) continue;
      diskPausedKeys.add(norm);
    }

    const willPersistRecovery =
      enforceProcessLock || (autoStartWorkers && !readLiveLock(lockPath));
    if (Array.isArray(stData.jobs)) {
      // Only a reader can observe another manager's live session. A newly acquired lock
      // never vouches for jobs inherited from the previous owner, even in the same millisecond.
      const owner = liveLockOwner;
      const liveSince = Date.parse(owner?.startedAt);
      for (const j of stData.jobs) {
        if (!j?.jobId) continue;
        // Missing or invalid timestamps cannot establish that the input is still in flight.
        const live = owner && Date.parse(j.updatedAt) >= liveSince;
        if (j.state === 'running' && !live) {
          setJobState(j, 'paused_stuck', 'crash recovery on load');
          j.stuckReason = 'interrupted_before_completion';
          j.stuckOutcomeUnknown = true;
          j.updatedAt = new Date().toISOString();
          if (willPersistRecovery) this.dirtyJobIds.add(j.jobId);
          if (j.udid) {
            this.pauseController.pause(j.udid, { reason: j.stuckReason });
            if (!willPersistRecovery) this.syncedPauseKeys.add(phoneKey(j.udid));
          }
          recoveredMutation = true;
        }
        this.jobs.set(j.jobId, j);
      }
    }
    if (stData.deviceQueues && typeof stData.deviceQueues === 'object') {
      for (const [k, q] of Object.entries(stData.deviceQueues)) {
        if (Array.isArray(q)) {
          this.deviceQueues.set(k, q.filter((id) => this.jobs.has(id)));
        }
      }
    }
    if (stData.activeJobs && typeof stData.activeJobs === 'object') {
      for (const [k, id] of Object.entries(stData.activeJobs)) {
        if (this.jobs.has(id)) {
          this.activeJobs.set(k, id);
          const job = this.jobs.get(id);
          if (job.heldByPause && !diskPausedKeys.has(k.toLowerCase()) && !diskPausedKeys.has('default')) {
            // An unsent step held by a global pause stays first in line after recovery.
            setJobState(job, 'queued', 'resume retry');
            job.heldByPause = false;
            job.stuckReason = null;
            job.updatedAt = new Date().toISOString();
            if (willPersistRecovery) this.dirtyJobIds.add(id);
            this.deviceQueues.set(k, [id, ...(this.deviceQueues.get(k) || [])]);
            prependQueue.push({ key: k, jobId: id });
            this.activeJobs.delete(k);
            recoveredMutation = true;
          } else if (job.state === 'paused_stuck' && !job.heldByPause) {
            this.pauseController.pause(job.udid, {
              reason: job.stuckReason || 'Paused before restart',
            });
            if (!willPersistRecovery) this.syncedPauseKeys.add(phoneKey(job.udid));
            if (!diskPausedKeys.has(phoneKey(job.udid))) recoveredMutation = true;
          }
        }
      }
    }
    if (stData.paused && typeof stData.paused === 'object') {
      for (const [k, st] of Object.entries(stData.paused)) {
        const isDefault = k.toLowerCase() === 'default';
        if (!st?.paused) continue;
        if (isDefault && !st.persistent) {
          if (defaultPauseLive(st)) {
            if (this.syncedPauseKeys.has(phoneKey(null))) {
              this.pauseController.pausedDevices.delete(phoneKey(null));
            }
            this.pauseController.pause(null, {
              reason: st.reason || 'Paused',
              persistent: false,
              ownerPid: st.ownerPid ?? null,
              ownerIds: st.ownerIds,
              pausedAt: st.pausedAt,
              persist: false,
            });
            this.syncedPauseKeys.add(phoneKey(null));
          } else {
            this._expiredDefault = { ownerPid: st.ownerPid, pausedAt: st.pausedAt || null };
          }
          continue;
        }
        const udid = isDefault ? null : (st.udid || k);
        this.pauseController.pause(udid, {
          reason: st.reason || 'Paused',
          persistent: st.persistent,
          pausedAt: st.pausedAt,
          persist: false,
        });
        this.syncedPauseKeys.add(phoneKey(udid));
      }
      for (const key of Array.from(this.pauseController.pausedDevices.keys())) {
        if (this.syncedPauseKeys.has(key) && !diskPausedKeys.has(key)) {
          this.pauseController.pausedDevices.delete(key);
          this.syncedPauseKeys.delete(key);
        }
      }
    }
    if (Array.isArray(stData.canaries)) {
      for (const c of stData.canaries) {
        if (c?.canaryId) this.canaries.set(c.canaryId, c);
      }
    }
    return { mutated: recoveredMutation, prependQueue };
  }
}
