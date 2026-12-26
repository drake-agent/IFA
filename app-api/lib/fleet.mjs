import { randomUUID } from 'node:crypto';
import { realpathSync, statSync } from 'node:fs';
import { FleetWorker } from './fleet-worker.mjs';
import { join, resolve } from 'node:path';
import { phoneKey, RECIPES_DIR, validateUdid } from './ifa-runner.mjs';
import { CallQueue } from './queue.mjs';
import {
  acquireProcessLock,
  appendDeviceLog,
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
  readDeviceLogFile,
  readJsonSafe,
  readLiveLock,
  readValidatedFleetState,
  releaseDefaultPauseOwner,
  releaseProcessLock,
  sanitizeJsonValue,
  statStamp,
  withStateWriteLock,
  writeJsonAtomic,
} from './fleet-store.mjs';
import {
  BLOCKED_FLEET_RECIPES,
  computeWorkflowHash,
  normalizeWorkflow,
  validateGatewayUrl,
} from './fleet-workflow.mjs';
import { rollout, runCanary, runExperiment } from './fleet-rollout.mjs';
import { env } from './settings.mjs';
import { setJobState, TERMINAL } from './fleet-job-state.mjs';

const conflict = (code, message, extra) => Object.assign(new Error(message), { status: 409, code, ...extra });

export { BLOCKED_FLEET_RECIPES, computeWorkflowHash, normalizeWorkflow };

/**
 * Multi-iPhone Fleet Manager:
 * - Independent per-iPhone FIFO queue + persistent per-iPhone JSONL log
 * - Serializes with legacy HTTP/MCP commands on the same CallQueue per UDID
 * - Fault isolation: a stuck iPhone auto-pauses ONLY itself (with server-named screenshot)
 *   while every other iPhone keeps running uninterrupted
 * - Hybrid execution: deterministic QuickJS scripts + step-level SoM/Vision recovery + read-only verify
 * - Network egress IP pinning check (start vs. end of session)
 * - Canary-first rollout (verify on 1 phone -> fan out to N) & one-change experiment runner
 */
export class FleetManager extends FleetWorker {
  constructor(options = {}) {
    super();
    this.runner = options.runner;
    this.callQueue = options.callQueue || new CallQueue({ pauseController: options.pauseController });
    this.pauseController = this.callQueue.pauseController;
    this.somController = options.somController || null;
    this.visionHandler = options.visionHandler || null;
    this.decisionHandler = options.decisionHandler || null;
    this.networkChecker = options.networkChecker || null;
    this.stateDir = options.stateDir || env('IFA_FLEET_STATE_DIR');
    this.maxStoredJobs = options.maxStoredJobs || 1000;
    this.captureScreenshotOnStuck = options.captureScreenshotOnStuck !== false;

    // Security policy controls
    this.allowInlineCode =
      options.allowInlineCode === true || env('IFA_FLEET_ALLOW_INLINE_CODE') === '1';
    this.allowedRecipes = options.allowedRecipes ? new Set(options.allowedRecipes) : null;
    this.blockedRecipes = new Set([
      ...BLOCKED_FLEET_RECIPES,
      ...(Array.isArray(options.blockedRecipes) ? options.blockedRecipes : []),
    ]);
    this.allowedGatewayHosts =
      options.allowedGatewayHosts ||
      (env('IFA_FLEET_GATEWAY_HOSTS')
        ? env('IFA_FLEET_GATEWAY_HOSTS').split(',').map((s) => s.trim()).filter(Boolean)
        : null);
    this.allowGatewayUrls =
      options.allowGatewayUrls === true ||
      Boolean(this.allowedGatewayHosts && this.allowedGatewayHosts.length > 0);
    this.enforceProcessLock = options.enforceProcessLock === true;
    this.autoStartWorkers = options.autoStartWorkers !== false;

    this.logsDir = join(this.stateDir, 'logs');
    this.artifactsDir = join(this.stateDir, 'artifacts');
    this.devicesPath = join(this.stateDir, 'devices.json');
    this.statePath = join(this.stateDir, 'state.json');
    this.lockPath = join(this.stateDir, 'fleet.lock');

    ensureDir(this.stateDir);
    ensureDir(this.logsDir);
    ensureDir(this.artifactsDir);

    if (this.enforceProcessLock) {
      this._acquireProcessLock();
    }

    /** @type {Map<string, object>} key = udid.toLowerCase() */
    this.devices = new Map();
    /** @type {Map<string, object>} key = jobId */
    this.jobs = new Map();
    /** @type {Map<string, string[]>} key = udid.toLowerCase() -> queued jobIds */
    this.deviceQueues = new Map();
    /** @type {Map<string, string>} key = udid.toLowerCase() -> currently active/paused jobId */
    this.activeJobs = new Map();
    /** @type {Map<string, object>} key = canaryId */
    this.canaries = new Map();

    // Runtime-only worker state
    this._workers = new Map();
    this._jobWaiters = new Map();
    this._evictedJobIds = new Set();
    this._ownedActiveKeys = new Set();
    let canonicalDir = resolve(this.stateDir);
    try {
      const st = statSync(this.stateDir);
      canonicalDir = st.ino ? `${st.dev}:${st.ino}` : realpathSync(this.stateDir).toLowerCase();
    } catch {
      // Fall back to resolved path when stat is unavailable.
    }
    const syncedByDir = (this.pauseController._syncedPauseKeysByDir ||= new Map());
    if (!syncedByDir.has(canonicalDir)) syncedByDir.set(canonicalDir, new Set());
    this._syncedPauseKeys = syncedByDir.get(canonicalDir);
    this._dirtyJobIds = new Set();
    this._dirtyDeviceKeys = new Set();
    this._managerId = randomUUID();
    this._claimedDefaultPause = false;
    this._rrCursor = 0;

    const recovered = this._loadFromDisk();
    this._attachPauseHooks();
    if (recovered?.mutated && (this.enforceProcessLock || (this.autoStartWorkers && !readLiveLock(this.lockPath)))) {
      this._saveState({ prependQueue: recovered.prependQueue });
    }

    if (this.autoStartWorkers) {
      this._kickRecoveredQueues();
    }
  }

  _workflowPolicy() {
    return {
      allowInlineCode: this.allowInlineCode,
      allowedRecipes: this.allowedRecipes,
      blockedRecipes: this.blockedRecipes,
    };
  }

  _recipesDir() {
    return this.runner?.recipesDir || RECIPES_DIR;
  }

  _acquireProcessLock() {
    acquireProcessLock(this.lockPath, this.stateDir);
  }

  _attachPauseHooks() {
    const pc = this.pauseController;
    if (!pc._fleetManagers) pc._fleetManagers = new Set();
    pc._fleetManagers.add(this);
    const active = () => {
      const owner = pc._activePauseOwner;
      if (owner && !owner._closed) return owner;
      const list = Array.from(pc._fleetManagers);
      return list[list.length - 1] || null;
    };
    const forPersist = () => active() || pc._fallbackManager || null;
    pc.syncFromDisk = () => forPersist()?._checkDiskState();
    pc.onChange = (key, op) => (op === 'pause' ? forPersist() : active())?._handlePauseChange(key, op);
    pc.ensureWritable = () => {
      const mgr = forPersist();
      if (!mgr) return null;
      return mgr._saveState()
        ? null
        : (mgr.lastSaveError || Object.assign(new Error('Fleet state is not writable'), { code: 'fleet_state_unwritable' }));
    };
    pc.getLastSaveError = () => forPersist()?.lastSaveError || null;
  }

  _handlePauseChange(key, op) {
    if (op === 'pause') this._syncedPauseKeys.delete(key);
    let addDefaultOwnerId = null;
    if (key === phoneKey(null) && op === 'pause') {
      const cur = this.pauseController.pausedDevices.get(key);
      if (cur && !cur.persistent && cur.ownerPid !== null) {
        if (this._closed) {
          cur.ownerPid = null;
          delete cur.ownerIds;
        } else {
          addDefaultOwnerId = this._managerId;
          this._claimedDefaultPause = true;
          cur.ownerIds = [this._managerId];
        }
      }
    }
    return this._saveState({
      ignorePauseKey: op === 'resume' || addDefaultOwnerId ? key : null,
      deletePauseKey: op === 'resume' ? key : null,
      pauseOnlyKey: key,
      addDefaultOwnerId,
      markResumedKey: op === 'resume' ? key : null,
    });
  }

  _withPauseOwner(fn) {
    const pc = this.pauseController;
    const prev = pc._activePauseOwner;
    pc._activePauseOwner = this;
    try {
      return fn();
    } finally {
      pc._activePauseOwner = prev;
    }
  }

  beginShutdown() {
    this._closed = true;
  }

  hasActiveWorkers() {
    return this._workers.size > 0;
  }

  async drainWorkers() {
    while (this._workers.size > 0) {
      await Promise.allSettled(Array.from(this._workers.values()));
    }
  }

  close() {
    this._closed = true;
    const defaultKey = phoneKey(null);
    if (this._claimedDefaultPause && !this.corruptStateError) {
      this._saveState({
        pauseOnlyKey: defaultKey,
        releaseDefaultOwnerId: this._managerId,
      });
      this._claimedDefaultPause = false;
    }
    const pc = this.pauseController;
    pc._fleetManagers?.delete(this);
    pc._fallbackManager = this;
    if (this.enforceProcessLock) releaseProcessLock(this.lockPath);
  }

  _log(udid, event, detail = {}) {
    appendDeviceLog(this.logsDir, udid, event, detail);
  }

  _saveDevices({ onlyIfMissingKey = null, patchFields = null } = {}) {
    ensureDir(this.stateDir);
    withStateWriteLock(this.devicesPath, () => {
      const merged = new Map();
      const disk = readJsonSafe(this.devicesPath, null);
      if (disk && Array.isArray(disk.devices)) {
        for (const d of disk.devices) {
          if (d?.udid && validateUdid(d.udid)) merged.set(phoneKey(d.udid), d);
        }
      }
      let dirtyCount = 0;
      if (patchFields) {
        for (const [k, fields] of patchFields) {
          const existing = merged.get(k);
          if (!existing) continue;
          const updated = { ...existing, ...fields };
          merged.set(k, updated);
          this.devices.set(k, updated);
          dirtyCount += 1;
        }
      }
      for (const k of this._dirtyDeviceKeys) {
        const d = this.devices.get(k);
        if (!d) continue;
        if (onlyIfMissingKey === k && merged.has(k)) {
          this.devices.set(k, merged.get(k));
          continue;
        }
        merged.set(k, d);
        dirtyCount += 1;
      }
      if (dirtyCount > 0) {
        writeJsonAtomic(this.devicesPath, { version: 1, devices: Array.from(merged.values()) });
      }
      this._dirtyDeviceKeys.clear();
    });
  }

  _syncDevicesFromDisk() {
    const devData = readJsonSafe(this.devicesPath, null);
    if (devData && Array.isArray(devData.devices)) {
      for (const d of devData.devices) {
        if (!d?.udid || !validateUdid(d.udid)) continue;
        const k = phoneKey(d.udid);
        if (!this._dirtyDeviceKeys.has(k)) this.devices.set(k, d);
      }
    }
  }

  _checkDiskState({ mergePauses = true, ignorePauseKey = null } = {}) {
    if (this.corruptStateError) {
      throw Object.assign(new Error(this.corruptStateError), { status: 500, code: 'fleet_state_corrupted' });
    }
    let stData;
    try {
      stData = readValidatedFleetState(this.statePath);
    } catch (err) {
      this.corruptStateError = `Fleet state file is corrupted or invalid (${err.message}); refusing to overwrite or run inputs.`;
      this.pauseController.pause(null, { reason: this.corruptStateError, persistent: true });
      throw Object.assign(new Error(this.corruptStateError), { status: 500, code: 'fleet_state_corrupted' });
    }
    if (mergePauses && stData?.paused) {
      mergeDiskPausesIntoController({
        diskPaused: stData.paused,
        pauseController: this.pauseController,
        syncedPauseKeys: this._syncedPauseKeys,
        ignorePauseKey,
        expiredDefault: this._expiredDefault,
      });
    }
    return stData;
  }

  _saveState({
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
      return withStateWriteLock(this.statePath, () => {
        for (let attempt = 0; attempt < 5; attempt += 1) {
          const beforeStamp = statStamp(this.statePath);
          const diskState = this._checkDiskState({ ignorePauseKey });
          if (releaseDefaultOwnerId && !diskState) {
            return true;
          }
          if (pauseOnlyKey !== null && diskState) {
            const diskDefault = diskState.paused?.default;
            if (releaseDefaultOwnerId) {
              const nextPaused = releaseDefaultPauseOwner(diskState.paused, releaseDefaultOwnerId);
              if (!nextPaused) return true;
              const committed = writeJsonAtomic(
                this.statePath,
                { ...diskState, version: diskState.version ?? 1, paused: nextPaused },
                { expectedStamp: beforeStamp },
              );
              if (committed) {
                const defaultKey = phoneKey(null);
                if (!nextPaused.default) {
                  this.pauseController.pausedDevices.delete(defaultKey);
                  this._syncedPauseKeys.delete(defaultKey);
                } else {
                  const curMem = this.pauseController.pausedDevices.get(defaultKey);
                  if (curMem && !curMem.persistent) curMem.ownerIds = nextPaused.default.ownerIds;
                  this._syncedPauseKeys.add(defaultKey);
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
              this.statePath,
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
                this._syncedPauseKeys.add(pauseOnlyKey);
              } else {
                this._syncedPauseKeys.delete(pauseOnlyKey);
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
              this._dirtyJobIds.delete(claimJob.jobId);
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
                this.statePath,
                { ...diskState, version: diskState.version ?? 1, paused: nextPaused },
                { expectedStamp: beforeStamp },
              );
              if (committed) {
                const localJob = this.jobs.get(stuckJob.jobId);
                if (localJob) {
                  if (dj) Object.assign(localJob, dj);
                  else setJobState(localJob, 'failed', 'evicted on disk');
                }
                this._dirtyJobIds.delete(stuckJob.jobId);
                this.activeJobs.delete(stuckJob.activeKey);
                this._ownedActiveKeys.delete(stuckJob.activeKey);
                if (Object.hasOwn(snap, stuckJob.activeKey)) this._syncedPauseKeys.add(stuckJob.activeKey);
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
            evictedJobIds: this._evictedJobIds,
            dirtyJobIds: this._dirtyJobIds,
            activeJobs: this.activeJobs,
            ownedActiveKeys: this._ownedActiveKeys,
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
            this.statePath,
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
              this._evictedJobIds.add(id);
            }
            this._dirtyJobIds.clear();
            for (const k of Object.keys(pausedSnapshot)) this._syncedPauseKeys.add(k);
            if (deletePauseKey) this._syncedPauseKeys.delete(deletePauseKey);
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

  _loadFromDisk() {
    const devData = readJsonSafe(this.devicesPath, null);
    if (devData && Array.isArray(devData.devices)) {
      for (const d of devData.devices) {
        if (d?.udid && validateUdid(d.udid)) {
          this.devices.set(phoneKey(d.udid), d);
        }
      }
    }

    let stData;
    try {
      stData = readValidatedFleetState(this.statePath);
    } catch (err) {
      this.corruptStateError = `Fleet state file is corrupted or invalid (${err.message}); refusing to overwrite or run inputs.`;
      this.pauseController.pause(null, { reason: this.corruptStateError, persistent: true });
      return;
    }
    if (!stData) return { mutated: false, prependQueue: [] };
    let recoveredMutation = false;
    const prependQueue = [];
    const liveLockOwner = this.enforceProcessLock ? null : readLiveLock(this.lockPath);
    const defaultPauseLive = (st) => !st.ownerPid || isPidAlive(st.ownerPid);
    const diskPausedKeys = new Set();
    for (const [k, st] of Object.entries(stData.paused || {})) {
      if (!st?.paused) continue;
      const norm = k.toLowerCase();
      if (norm === 'default' && !st.persistent && !defaultPauseLive(st)) continue;
      diskPausedKeys.add(norm);
    }

    const willPersistRecovery =
      this.enforceProcessLock || (this.autoStartWorkers && !readLiveLock(this.lockPath));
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
          if (willPersistRecovery) this._dirtyJobIds.add(j.jobId);
          if (j.udid) {
            this.pauseController.pause(j.udid, { reason: j.stuckReason });
            if (!willPersistRecovery) this._syncedPauseKeys.add(phoneKey(j.udid));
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
            if (willPersistRecovery) this._dirtyJobIds.add(id);
            this.deviceQueues.set(k, [id, ...(this.deviceQueues.get(k) || [])]);
            prependQueue.push({ key: k, jobId: id });
            this.activeJobs.delete(k);
            recoveredMutation = true;
          } else if (job.state === 'paused_stuck' && !job.heldByPause) {
            this.pauseController.pause(job.udid, {
              reason: job.stuckReason || 'Paused before restart',
            });
            if (!willPersistRecovery) this._syncedPauseKeys.add(phoneKey(job.udid));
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
            if (this._syncedPauseKeys.has(phoneKey(null))) {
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
            this._syncedPauseKeys.add(phoneKey(null));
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
        this._syncedPauseKeys.add(phoneKey(udid));
      }
      for (const key of Array.from(this.pauseController.pausedDevices.keys())) {
        if (this._syncedPauseKeys.has(key) && !diskPausedKeys.has(key)) {
          this.pauseController.pausedDevices.delete(key);
          this._syncedPauseKeys.delete(key);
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

  _kickRecoveredQueues() {
    for (const [k, q] of this.deviceQueues) {
      if (!q || q.length === 0) continue;
      const activeId = this.activeJobs.get(k);
      if (activeId && this.jobs.get(activeId)?.state === 'paused_stuck') continue;
      const dev = this.devices.get(k);
      const udid = dev?.udid || this.jobs.get(q[0])?.udid;
      if (!udid) continue;
      queueMicrotask(() => this._kickDeviceWorker(udid));
    }
  }

  /**
   * Register or update a managed iPhone slot (alias, tags, proxy/network rules).
   */
  registerDevice(
    { udid, alias = null, tags = [], network = null, ready = true, connection = null, model = null, iosVersion = null } = {},
    { trustedOperator = false, onlyIfMissing = false } = {},
  ) {
    const safeUdid = validateUdid(udid);
    if (!safeUdid) {
      throw Object.assign(new Error('`udid` is required'), { status: 400, code: 'invalid_request' });
    }

    this._syncDevicesFromDisk();
    const key = phoneKey(safeUdid);
    const existing = this.devices.get(key);
    let validatedNetwork = null;
    if (network !== null && network !== undefined) {
      if (typeof network !== 'object' || Array.isArray(network)) {
        throw Object.assign(new Error('`network` must be an object'), { status: 400, code: 'invalid_request' });
      }
      validatedNetwork = {
        expectedRegion: network.expectedRegion ? String(network.expectedRegion).trim() : null,
        expectedIp: network.expectedIp ? String(network.expectedIp).trim() : null,
        gatewayCheckUrl:
          network.gatewayCheckUrl === undefined || (!trustedOperator && network.gatewayCheckUrl === null)
            ? (existing?.network?.gatewayCheckUrl ?? null)
            : null,
      };
      if (network.gatewayCheckUrl) {
        if (!trustedOperator && !this.allowGatewayUrls) {
          throw Object.assign(
            new Error(
              'Setting `network.gatewayCheckUrl` via untrusted API is disabled (configure IFA_FLEET_GATEWAY_HOSTS or register locally)',
            ),
            { status: 403, code: 'gateway_url_not_allowed' },
          );
        }
        validatedNetwork.gatewayCheckUrl = validateGatewayUrl(
          network.gatewayCheckUrl,
          trustedOperator ? null : this.allowedGatewayHosts,
        );
      }
    }

    const nextAlias = alias || existing?.alias || `phone-${String(this.devices.size + 1).padStart(2, '0')}`;
    const cleanTags = Array.isArray(tags)
      ? Array.from(new Set(tags.map((t) => String(t).trim()).filter(Boolean)))
      : existing?.tags || [];

    const record = {
      udid: safeUdid,
      alias: String(nextAlias).trim(),
      tags: cleanTags,
      network: network !== null ? validatedNetwork : existing?.network || null,
      connection: connection ?? existing?.connection ?? null,
      model: model ?? existing?.model ?? null,
      iosVersion: iosVersion ?? existing?.iosVersion ?? null,
      ready: ready ?? existing?.ready ?? false,
      lastSeenAt: new Date().toISOString(),
    };
    this.devices.set(key, record);
    this._dirtyDeviceKeys.add(key);
    if (!this.deviceQueues.has(key)) this.deviceQueues.set(key, []);
    this._saveDevices({ onlyIfMissingKey: onlyIfMissing ? key : null });
    const persisted = this.devices.get(key) || record;
    this._log(safeUdid, 'device_registered', { alias: persisted.alias, tags: persisted.tags });
    return { ...persisted };
  }

  /**
   * Discover ALL connected iPhones via `ifa devices` (ignoring default IFA_UDID/config udid)
   * and sync them into the fleet registry.
   */
  async syncDevices() {
    if (!this.runner || typeof this.runner.listDevices !== 'function') {
      throw Object.assign(new Error('IFA runner with listDevices() is required'), {
        status: 500,
        code: 'runner_missing',
      });
    }
    const res = await this.runner.listDevices({ ignoreSelected: true });
    if (!res || res.ok === false) {
      return { ok: false, error: res?.error || { code: 'discovery_failed', message: 'ifa devices failed' } };
    }
    this._syncDevicesFromDisk();
    const seenKeys = new Set();
    const synced = [];
    const patchFields = new Map();
    const now = new Date().toISOString();
    for (const d of res.devices || []) {
      if (!d?.udid) continue;
      const key = phoneKey(d.udid);
      seenKeys.add(key);
      if (this.devices.has(key)) {
        const update = {
          ready: d.ready === true,
          connection: d.connection ?? this.devices.get(key)?.connection ?? null,
          model: d.model ?? this.devices.get(key)?.model ?? null,
          iosVersion: d.ios_version ?? this.devices.get(key)?.iosVersion ?? null,
          lastSeenAt: now,
        };
        patchFields.set(key, update);
        synced.push({ ...this.devices.get(key), ...update });
      } else {
        synced.push(
          this.registerDevice(
            {
              udid: d.udid,
              ready: d.ready === true,
              connection: d.connection || null,
              model: d.model || null,
              iosVersion: d.ios_version || null,
            },
            { trustedOperator: true, onlyIfMissing: true },
          ),
        );
      }
    }
    for (const k of this.devices.keys()) {
      if (!seenKeys.has(k)) patchFields.set(k, { ready: false });
    }
    if (patchFields.size > 0) this._saveDevices({ patchFields });
    return { ok: true, count: synced.length, devices: synced.map((s) => ({ ...(this.devices.get(phoneKey(s.udid)) || s) })) };
  }

  /**
   * Resolve a device by UDID or alias.
   */
  resolveDevice(ref, { autoRegister = true } = {}) {
    if (!ref || typeof ref !== 'string') return null;
    const lower = ref.trim().toLowerCase();
    if (this.devices.has(lower)) return this.devices.get(lower);
    for (const dev of this.devices.values()) {
      if (dev.alias.toLowerCase() === lower) return dev;
    }
    if (!autoRegister) return null;
    try {
      const safe = validateUdid(ref.trim());
      if (safe) {
        return this.registerDevice({ udid: safe, ready: true }, { onlyIfMissing: true });
      }
    } catch {
      return null;
    }
    return null;
  }

  /**
   * Pick a free (least-busy, ready, unpaused) iPhone, optionally filtered by tag.
   */
  pickFreeDevice({ tag = null } = {}) {
    const candidates = Array.from(this.devices.values()).filter((d) => {
      if (!d.ready) return false;
      if (tag && !(d.tags || []).includes(tag)) return false;
      if (this.pauseController.activePause(d.udid)) return false;
      const activeId = this.activeJobs.get(phoneKey(d.udid));
      if (activeId) {
        const activeJob = this.jobs.get(activeId);
        if (activeJob?.state === 'paused_stuck') return false;
      }
      return true;
    });
    if (candidates.length === 0) return null;

    const load = (device) => {
      const key = phoneKey(device.udid);
      return Number(this.activeJobs.has(key)) + (this.deviceQueues.get(key)?.length || 0);
    };
    candidates.sort((a, b) => load(a) - load(b) || a.alias.localeCompare(b.alias));
    const minLoad = load(candidates[0]);
    const tied = candidates.filter((device) => load(device) === minLoad);
    const picked = tied[this._rrCursor % tied.length];
    this._rrCursor += 1;
    return picked;
  }

  /**
   * Read per-device structured JSONL log entries (newest last).
   */
  readDeviceLogs(deviceRef, { limit = 100 } = {}) {
    const dev = this.resolveDevice(deviceRef, { autoRegister: false });
    if (!dev) {
      throw Object.assign(new Error(`Unknown device: ${deviceRef}`), { status: 404, code: 'device_not_found' });
    }
    const { logPath, entries } = readDeviceLogFile(this.logsDir, dev.udid, { limit });
    return { udid: dev.udid, alias: dev.alias, logPath, count: entries.length, entries };
  }

  /**
   * Live Fleet Status Board: one row per iPhone showing queue, active progress, and stuck/paused state.
   */
  getStatus() {
    const rows = [];
    const summary = {
      total: 0,
      free: 0,
      running: 0,
      paused: 0,
      offline: 0,
      queuedJobs: 0,
      completedJobs: 0,
    };

    const sorted = Array.from(this.devices.values()).sort((a, b) => a.alias.localeCompare(b.alias));
    for (const dev of sorted) {
      const key = phoneKey(dev.udid);
      const queueIds = this.deviceQueues.get(key) || [];
      const activeId = this.activeJobs.get(key) || null;
      const activeJob = activeId ? this.jobs.get(activeId) || null : null;
      const pause = this.pauseController.activePause(dev.udid);

      const devJobs = Array.from(this.jobs.values()).filter((j) => phoneKey(j.udid) === key);
      const doneCount = devJobs.filter((j) => j.state === 'done').length;
      const lastJob = devJobs.at(-1) || null;

      let state = 'free';
      let detail = 'queue empty';
      if (pause || activeJob?.state === 'paused_stuck') {
        state = 'paused';
        detail = activeJob?.stuckReason || pause?.reason || 'paused';
      } else if (activeJob && activeJob.state === 'running') {
        state = 'running';
        const stepPos = Math.min(activeJob.currentStepIndex + 1, activeJob.workflow.steps.length);
        detail = `job ${stepPos}/${activeJob.workflow.steps.length} (${activeJob.workflow.name})`;
      } else if (!dev.ready) {
        state = 'offline';
        detail = 'not ready';
      } else if (queueIds.length > 0) {
        state = 'running';
        detail = `${queueIds.length} queued`;
      } else if (doneCount > 0 && lastJob?.state === 'done') {
        state = 'free';
        detail = `last ${lastJob.workflow.steps.length}/${lastJob.workflow.steps.length} done`;
      }

      summary.total += 1;
      summary[state] = (summary[state] || 0) + 1;
      summary.queuedJobs += queueIds.length;
      summary.completedJobs += doneCount;

      rows.push({
        alias: dev.alias,
        udid: dev.udid,
        tags: dev.tags || [],
        ready: dev.ready,
        state,
        detail,
        queueDepth: queueIds.length,
        completedCount: doneCount,
        activeJob: activeJob
          ? {
              jobId: activeJob.jobId,
              name: activeJob.workflow.name,
              state: activeJob.state,
              step: `${Math.min(activeJob.currentStepIndex + 1, activeJob.workflow.steps.length)}/${activeJob.workflow.steps.length}`,
              stuckReason: activeJob.stuckReason || null,
              stuckOutcomeUnknown: Boolean(activeJob.stuckOutcomeUnknown),
              screenshotPath: activeJob.stuckScreenshotPath || null,
            }
          : null,
        pause,
        network: dev.network
          ? {
              expectedRegion: dev.network.expectedRegion || null,
              lastIp: dev.lastNetwork?.ip || null,
              lastRegion: dev.lastNetwork?.region || null,
            }
          : null,
      });
    }

    return {
      ok: true,
      timestamp: new Date().toISOString(),
      summary,
      devices: rows,
    };
  }

  getJob(jobId) {
    return this.jobs.get(jobId) || null;
  }

  listJobs({ udid = null, limit = 50 } = {}) {
    let arr = Array.from(this.jobs.values());
    if (udid) {
      const k = phoneKey(udid);
      arr = arr.filter((j) => phoneKey(j.udid) === k);
    }
    return arr.slice(-limit).reverse();
  }

  /**
   * Enqueue a workflow job onto a specific iPhone (by udid/alias) or the least-busy free iPhone ('any_free').
   */
  enqueue({ device = 'any_free', tag = null, workflow, metadata = null } = {}) {
    this._checkDiskState();
    this._syncDevicesFromDisk();
    const safeMetadata = metadata ? sanitizeJsonValue(metadata, 0, 32) : null;
    const policy = this._workflowPolicy();
    const normalized = sanitizeJsonValue(normalizeWorkflow(workflow, policy), 0, 32);
    const targetDev =
      !device || device === 'any_free' ? this.pickFreeDevice({ tag }) : this.resolveDevice(device);

    if (!targetDev) {
      throw Object.assign(
        new Error(
          !device || device === 'any_free'
            ? 'No ready, unpaused iPhone is available in the fleet'
            : `Unknown iPhone: ${device}`,
        ),
        { status: 404, code: 'no_available_device' },
      );
    }

    const jobId = `job_${randomUUID().slice(0, 12)}`;
    const now = new Date().toISOString();
    const job = {
      jobId,
      udid: targetDev.udid,
      alias: targetDev.alias,
      workflow: normalized,
      workflowHash: computeWorkflowHash(normalized, { recipesDir: this._recipesDir(), policy }),
      metadata: safeMetadata,
      state: 'queued',
      currentStepIndex: 0,
      stepResults: [],
      sessionNetwork: null,
      stuckReason: null,
      stuckOutcomeUnknown: false,
      stuckScreenshotPath: null,
      error: null,
      previousErrors: [],
      createdAt: now,
      startedAt: null,
      finishedAt: null,
      updatedAt: now,
    };

    const key = phoneKey(targetDev.udid);
    const hadQueue = this.deviceQueues.has(key);
    this.jobs.set(jobId, job);
    this._dirtyJobIds.add(jobId);
    if (!hadQueue) this.deviceQueues.set(key, []);
    this.deviceQueues.get(key).push(jobId);
    if (!this._saveState({ newJobId: jobId })) {
      this.jobs.delete(jobId);
      this._dirtyJobIds.delete(jobId);
      const q = this.deviceQueues.get(key);
      if (q) {
        const idx = q.lastIndexOf(jobId);
        if (idx >= 0) q.splice(idx, 1);
        if (!hadQueue && q.length === 0) this.deviceQueues.delete(key);
      }
      const err = this.lastSaveError;
      throw Object.assign(
        new Error(`Could not persist enqueued job to Fleet state (${err?.message || 'disk write failed'})`),
        { status: err?.status || 500, code: err?.code || 'fleet_state_unwritable' },
      );
    }
    this._log(targetDev.udid, 'job_enqueued', {
      jobId,
      workflow: normalized.name,
      steps: normalized.steps.length,
    });

    this._kickDeviceWorker(targetDev.udid);
    return { ...job };
  }

  /**
   * Wait until a job reaches a terminal or paused_stuck state (or timeoutMs elapses).
   */
  async waitForJob(jobId, { timeoutMs = 60_000 } = {}) {
    const job = this.jobs.get(jobId);
    if (!job) {
      throw Object.assign(new Error(`Unknown jobId: ${jobId}`), { status: 404, code: 'job_not_found' });
    }
    if (TERMINAL.has(job.state) || job.state === 'paused_stuck') {
      return { ...job };
    }
    return new Promise((resolveWait) => {
      let timer;
      const done = (updated) => {
        clearTimeout(timer);
        resolveWait({ ...updated });
      };
      if (!this._jobWaiters.has(jobId)) this._jobWaiters.set(jobId, []);
      this._jobWaiters.get(jobId).push(done);
      timer = setTimeout(() => {
        const list = this._jobWaiters.get(jobId) || [];
        const idx = list.indexOf(done);
        if (idx >= 0) list.splice(idx, 1);
        resolveWait({ ...(this.jobs.get(jobId) || job) });
      }, timeoutMs);
    });
  }

  _notifyWaiters(job) {
    const list = this._jobWaiters.get(job.jobId);
    if (!list || list.length === 0) return;
    this._jobWaiters.delete(job.jobId);
    for (const fn of list) fn(job);
  }

  pauseAndPersist(udid = null, { reason } = {}) {
    this.lastSaveError = null;
    const state = this._withPauseOwner(() => this.pauseController.pause(udid, { reason }));
    if (this.lastSaveError) {
      const err = this.lastSaveError;
      throw Object.assign(
        new Error(`Pause active in memory only; failed to persist Fleet state (${err.message})`),
        { status: err.status || 500, code: err.code || 'fleet_state_unwritable' },
      );
    }
    return state;
  }

  pauseDevice(deviceRef, { reason = 'Paused by operator' } = {}) {
    this._syncDevicesFromDisk();
    const dev = this.resolveDevice(deviceRef);
    if (!dev) {
      throw Object.assign(new Error(`Unknown device: ${deviceRef}`), { status: 404, code: 'device_not_found' });
    }
    const state = this.pauseAndPersist(dev.udid, { reason });
    this._log(dev.udid, 'device_paused', { reason });
    return { alias: dev.alias, ...state };
  }

  _ownsLiveJob(key) {
    return (
      this._workers.has(key) &&
      this._ownedActiveKeys.has(key) &&
      this.activeJobs.has(key) &&
      this.jobs.get(this.activeJobs.get(key))?.state === 'running'
    );
  }

  _syncDiskQueueForKey(diskState, k) {
    const q = diskState?.deviceQueues?.[k];
    if (!Array.isArray(q) || q.length === 0 || !Array.isArray(diskState?.jobs)) return;
    const local = this.deviceQueues.get(k) || [];
    const merged = [];
    for (const id of q) {
      if (this._evictedJobIds.has(id)) continue;
      const dj = diskState.jobs.find((j) => j?.jobId === id);
      if (!dj || dj.state !== 'queued') continue;
      if (!this.jobs.has(id)) this.jobs.set(id, dj);
      merged.push(id);
    }
    for (const id of local) {
      if (!merged.includes(id)) merged.push(id);
    }
    if (merged.length > 0) this.deviceQueues.set(k, merged);
  }

  // Only an explicit phone identity can release an individual pause or retry a stuck step.
  handleExternalResume(udid, options) {
    const diskState = this._checkDiskState();
    const key = phoneKey(udid);
    if (
      udid &&
      (this.devices.has(key) ||
        this.activeJobs.has(key) ||
        this.deviceQueues.get(key)?.length ||
        diskState?.activeJobs?.[key] ||
        diskState?.deviceQueues?.[key]?.length)
    ) {
      return this.resumeDevice(udid, options);
    }
    this.lastSaveError = null;
    const res = this._withPauseOwner(() => this.pauseController.resume(udid));
    if (!res.wasPaused) {
      this._saveState({ ignorePauseKey: key, deletePauseKey: key, pauseOnlyKey: key, markResumedKey: key });
    }
    const persistErr = this.pauseController.persistError(udid) || this.lastSaveError;
    if (persistErr) {
      throw Object.assign(
        new Error(`Could not persist resume to Fleet state (${persistErr.message || 'disk write failed'})`),
        { status: persistErr.status || 500, code: persistErr.code || 'fleet_state_unwritable' },
      );
    }
    if (!res.wasPaused || res.udid) return res;
    this._syncDevicesFromDisk();
    const syncState = this._checkDiskState() || diskState;
    if (syncState?.activeJobs && typeof syncState.activeJobs === 'object' && Array.isArray(syncState.jobs)) {
      for (const [k, id] of Object.entries(syncState.activeJobs)) {
        if (!this._ownsLiveJob(k)) {
          const dj = syncState.jobs.find((j) => j?.jobId === id);
          if (dj) {
            this.jobs.set(id, dj);
            this.activeJobs.set(k, id);
          }
        }
      }
    }
    if (syncState?.deviceQueues && typeof syncState.deviceQueues === 'object') {
      for (const k of Object.keys(syncState.deviceQueues)) this._syncDiskQueueForKey(syncState, k);
    }
    const targetKeys = new Set([
      ...this.devices.keys(),
      ...this.activeJobs.keys(),
      ...this.deviceQueues.keys(),
    ]);
    for (const k of targetKeys) {
      const dev = this.devices.get(k);
      const targetUdid = dev?.udid || this.jobs.get(this.activeJobs.get(k))?.udid || this.jobs.get(this.deviceQueues.get(k)?.[0])?.udid;
      if (!targetUdid || this.pauseController.activePause(targetUdid)) continue;
      if (this.jobs.get(this.activeJobs.get(k))?.heldByPause) {
        try {
          this.resumeDevice(targetUdid, { globalAutoRelease: true });
        } catch (err) {
          if (err?.code !== 'paused_for_human') throw err;
        }
      } else {
        this._kickDeviceWorker(targetUdid);
      }
    }
    return res;
  }

  /**
   * Resume a paused/stuck iPhone without affecting any other phone.
   * action: 'retry' (re-run stuck step), 'skip' (skip stuck step), 'abort' (fail stuck job and continue queue).
   * If the stuck step had outcome=unknown (or crash recovery), retrying requires explicit `confirmUnknown: true`.
   */
  resumeDevice(deviceRef, { action = 'retry', confirmUnknown = false, globalAutoRelease = false } = {}) {
    const diskState = this._checkDiskState();
    this._syncDevicesFromDisk();
    let dev = this.resolveDevice(deviceRef, { autoRegister: false });
    if (!dev && typeof deviceRef === 'string') {
      try {
        const safe = validateUdid(deviceRef.trim());
        if (safe) dev = { udid: safe, alias: null };
      } catch {
        dev = null;
      }
    }
    if (!dev) {
      throw Object.assign(new Error(`Unknown device: ${deviceRef}`), { status: 404, code: 'device_not_found' });
    }
    if (!['retry', 'skip', 'abort'].includes(action)) {
      throw Object.assign(new Error('resume action must be retry, skip, or abort'), {
        status: 400,
        code: 'invalid_request',
      });
    }

    const key = phoneKey(dev.udid);
    const ownsActiveJob = this._ownsLiveJob(key);
    const diskActiveId = diskState?.activeJobs?.[key] || null;
    if (!ownsActiveJob) {
      if (diskActiveId && Array.isArray(diskState?.jobs)) {
        const diskActiveJob = diskState.jobs.find((j) => j?.jobId === diskActiveId);
        if (diskActiveJob) {
          const local = this.jobs.get(diskActiveId);
          const diskTs = Date.parse(diskActiveJob.updatedAt) || 0;
          const localTs = Date.parse(local?.updatedAt) || 0;
          if (
            !local ||
            !this._dirtyJobIds.has(diskActiveId) ||
            diskActiveJob.stuckOutcomeUnknown ||
            diskTs >= localTs
          ) {
            this.jobs.set(diskActiveId, diskActiveJob);
            this.activeJobs.set(key, diskActiveId);
          }
        }
      } else if (diskState && !diskActiveId && this.activeJobs.has(key)) {
        const staleId = this.activeJobs.get(key);
        const diskJob = Array.isArray(diskState.jobs) ? diskState.jobs.find((j) => j?.jobId === staleId) : null;
        if (!diskJob || TERMINAL.has(diskJob.state) || diskJob.state !== 'paused_stuck') {
          if (diskJob) this.jobs.set(staleId, diskJob);
          this.activeJobs.delete(key);
          this._ownedActiveKeys.delete(key);
        }
      }
    }
    const activeId = this.activeJobs.get(key);
    const activeJob = activeId ? this.jobs.get(activeId) : null;

    if (
      activeJob &&
      activeJob.state === 'paused_stuck' &&
      activeJob.stuckOutcomeUnknown &&
      action === 'retry' &&
      confirmUnknown !== true
    ) {
      throw Object.assign(
        new Error(
          'Cannot blindly retry a step with outcome=unknown (input may have reached the phone). Inspect the screen first, then pass confirmUnknown=true, or resume with action="skip" / "abort".',
        ),
        { status: 409, code: 'unknown_outcome_confirmation_required' },
      );
    }

    const hasStuckJob = Boolean(activeJob && activeJob.state === 'paused_stuck');
    const wasPaused = this.pauseController.status(dev.udid).paused;
    const now = new Date().toISOString();
    let resumeCommit = null;
    let historyEntry = null;
    let skipResultEntry = null;

    if (hasStuckJob) {
      if (activeJob.error || activeJob.stuckReason) {
        historyEntry = {
          at: activeJob.updatedAt || now,
          reason: activeJob.stuckReason,
          error: activeJob.error,
          screenshotPath: activeJob.stuckScreenshotPath || null,
          resolvedBy: action,
        };
      }
      const nextPreviousErrors = historyEntry
        ? [...(Array.isArray(activeJob.previousErrors) ? activeJob.previousErrors : []), historyEntry]
        : activeJob.previousErrors;
      if (action === 'abort') {
        resumeCommit = {
          jobId: activeJob.jobId,
          action,
          confirmUnknown,
          expectedStepIndex: activeJob.currentStepIndex,
          expectedUnknown: Boolean(activeJob.stuckOutcomeUnknown),
          clearActiveKey: key,
          patch: {
            state: 'failed',
            claimId: null,
            heldByPause: false,
            stuckReason: null,
            stuckOutcomeUnknown: false,
            stuckScreenshotPath: null,
            error: { code: 'aborted_after_stuck', message: 'Job aborted by operator on resume' },
            previousErrors: nextPreviousErrors,
            finishedAt: now,
            updatedAt: now,
          },
        };
      } else {
        let nextStepIndex = activeJob.currentStepIndex;
        let nextStepResults = activeJob.stepResults;
        if (action === 'skip' && activeJob.currentStepIndex < activeJob.workflow.steps.length) {
          const skippedStep = activeJob.workflow.steps[activeJob.currentStepIndex];
          skipResultEntry = {
            stepId: skippedStep?.id || `step-${activeJob.currentStepIndex + 1}`,
            kind: skippedStep?.kind || 'script',
            ok: true,
            skipped: true,
            at: now,
          };
          nextStepResults = [...activeJob.stepResults, skipResultEntry];
          nextStepIndex += 1;
        }
        resumeCommit = {
          jobId: activeJob.jobId,
          action,
          confirmUnknown,
          expectedStepIndex: activeJob.currentStepIndex,
          expectedUnknown: Boolean(activeJob.stuckOutcomeUnknown),
          clearActiveKey: key,
          abortIfPausedKey: globalAutoRelease ? key : null,
          enqueueKey: key,
          enqueueJobId: activeJob.jobId,
          patch: {
            state: 'queued',
            claimId: null,
            currentStepIndex: nextStepIndex,
            stepResults: nextStepResults,
            heldByPause: false,
            stuckReason: null,
            stuckOutcomeUnknown: false,
            stuckScreenshotPath: null,
            error: null,
            previousErrors: nextPreviousErrors,
            updatedAt: now,
          },
        };
      }
    }

    const targetPauseKey = globalAutoRelease ? null : key;
    const saveOpts = hasStuckJob
      ? { ignorePauseKey: targetPauseKey, deletePauseKey: targetPauseKey, markResumedKey: targetPauseKey, resumeCommit }
      : { ignorePauseKey: targetPauseKey, deletePauseKey: targetPauseKey, pauseOnlyKey: key, markResumedKey: targetPauseKey };
    if (!this._saveState(saveOpts)) {
      const err = this.lastSaveError;
      throw Object.assign(
        new Error(`Could not persist resume to Fleet state (${err?.message || 'disk write failed'})`),
        { status: err?.status || 500, code: err?.code || 'fleet_state_unwritable' },
      );
    }

    let affectedJob = null;
    if (hasStuckJob) {
      affectedJob = activeJob;
      if (historyEntry) {
        if (!Array.isArray(activeJob.previousErrors)) activeJob.previousErrors = [];
        activeJob.previousErrors.push(historyEntry);
      }
      activeJob.heldByPause = false;
      activeJob.stuckReason = null;
      activeJob.stuckOutcomeUnknown = false;
      activeJob.stuckScreenshotPath = null;
      activeJob.error = null;
      activeJob.updatedAt = now;

      if (action === 'abort') {
        setJobState(activeJob, 'failed', 'resume abort');
        activeJob.error = { code: 'aborted_after_stuck', message: 'Job aborted by operator on resume' };
        activeJob.finishedAt = now;
        this.activeJobs.delete(key);
        this._ownedActiveKeys.delete(key);
        this._notifyWaiters(activeJob);
      } else {
        if (skipResultEntry) {
          activeJob.stepResults.push(skipResultEntry);
          activeJob.currentStepIndex += 1;
        }
        setJobState(activeJob, 'queued', `resume ${action}`);
        const q = this.deviceQueues.get(key) || [];
        if (!q.includes(activeJob.jobId)) q.unshift(activeJob.jobId);
        this.deviceQueues.set(key, q);
        this.activeJobs.delete(key);
        this._ownedActiveKeys.delete(key);
      }
    }

    if (!globalAutoRelease) {
      this.pauseController.pausedDevices.delete(key);
      this.pauseController.clearPersistError(dev.udid);
    }
    const res = {
      udid: dev.udid,
      paused: false,
      wasPaused,
      resumedAt: now,
    };
    this._log(dev.udid, 'device_resumed', { action, jobId: affectedJob?.jobId || null });
    this._syncDiskQueueForKey(this._checkDiskState() || diskState, key);
    this._kickDeviceWorker(dev.udid);

    return {
      alias: dev.alias,
      ...res,
      action,
      job: affectedJob ? { jobId: affectedJob.jobId, state: affectedJob.state } : null,
    };
  }

  runCanary(options) {
    return runCanary.call(this, options);
  }

  rollout(options) {
    return rollout.call(this, options);
  }

  runExperiment(options) {
    return runExperiment.call(this, options);
  }
}
