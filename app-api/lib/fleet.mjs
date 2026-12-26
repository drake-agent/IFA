import { randomUUID } from 'node:crypto';
import { FleetWorker } from './fleet-worker.mjs';
import { join } from 'node:path';
import { phoneKey, RECIPES_DIR, validateUdid } from './ifa-runner.mjs';
import { CallQueue } from './queue.mjs';
import {
  acquireProcessLock,
  appendDeviceLog,
  ensureDir,
  readDeviceLogFile,
  readLiveLock,
  releaseProcessLock,
  sanitizeJsonValue,
} from './fleet-store.mjs';
import {
  BLOCKED_FLEET_RECIPES,
  computeWorkflowHash,
  normalizeWorkflow,
} from './fleet-workflow.mjs';
import { FleetRegistry } from './fleet-registry.mjs';
import { FleetState } from './fleet-state.mjs';
import { fleetStatus } from './fleet-status.mjs';
import { rollout, runCanary, runExperiment } from './fleet-rollout.mjs';
import { env } from './settings.mjs';
import { setJobState, TERMINAL } from './fleet-job-state.mjs';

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
    this.lockPath = join(this.stateDir, 'fleet.lock');

    ensureDir(this.stateDir);
    ensureDir(this.logsDir);
    ensureDir(this.artifactsDir);

    if (this.enforceProcessLock) {
      this._acquireProcessLock();
    }

    this.registry = new FleetRegistry({
      stateDir: this.stateDir,
      allowGatewayUrls: this.allowGatewayUrls,
      allowedGatewayHosts: this.allowedGatewayHosts,
    });
    this.stateFile = new FleetState({
      stateDir: this.stateDir,
      pauseController: this.pauseController,
      maxStoredJobs: options.maxStoredJobs || 1000,
    });
    // The same maps their owners hold, under the names callers read.
    this.devices = this.registry.devices;
    this.jobs = this.stateFile.jobs;
    this.deviceQueues = this.stateFile.deviceQueues;
    this.activeJobs = this.stateFile.activeJobs;
    this.canaries = this.stateFile.canaries;
    this.statePath = this.stateFile.path;

    // Runtime-only worker state
    this._workers = new Map();
    this._jobWaiters = new Map();
    this._managerId = randomUUID();
    this._claimedDefaultPause = false;
    this._rrCursor = 0;

    const recovered = this.stateFile.load({
      lockPath: this.lockPath,
      enforceProcessLock: this.enforceProcessLock,
      autoStartWorkers: this.autoStartWorkers,
    });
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
    pc.syncFromDisk = () => forPersist()?.stateFile.check();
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
    if (op === 'pause') this.stateFile.syncedPauseKeys.delete(key);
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
    if (this._claimedDefaultPause && !this.stateFile.corruptStateError) {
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

  /** Every write of state.json goes through here. Returns false, with the reason in `lastSaveError`, when it failed. */
  _saveState(options) {
    return this.stateFile.save(options);
  }

  get lastSaveError() {
    return this.stateFile.lastSaveError;
  }

  set lastSaveError(err) {
    this.stateFile.lastSaveError = err;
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
  registerDevice(slot, options) {
    const device = this.registry.register(slot, options);
    const key = phoneKey(device.udid);
    if (!this.deviceQueues.has(key)) this.deviceQueues.set(key, []);
    this._log(device.udid, 'device_registered', { alias: device.alias, tags: device.tags });
    return { ...device };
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
    const devices = this.registry.applyDiscovery(res.devices || [], (slot, options) => this.registerDevice(slot, options));
    return { ok: true, count: devices.length, devices };
  }

  /**
   * Resolve a device by UDID or alias.
   */
  resolveDevice(ref, { autoRegister = true } = {}) {
    if (!ref || typeof ref !== 'string') return null;
    const known = this.registry.find(ref);
    if (known || !autoRegister) return known;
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
    return fleetStatus(this);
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
    this.stateFile.check();
    this.registry.syncFromDisk();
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
    this.stateFile.dirtyJobIds.add(jobId);
    if (!hadQueue) this.deviceQueues.set(key, []);
    this.deviceQueues.get(key).push(jobId);
    if (!this._saveState({ newJobId: jobId })) {
      this.jobs.delete(jobId);
      this.stateFile.dirtyJobIds.delete(jobId);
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
    this.registry.syncFromDisk();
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
      this.stateFile.ownedActiveKeys.has(key) &&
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
      if (this.stateFile.evictedJobIds.has(id)) continue;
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
    const diskState = this.stateFile.check();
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
    this.registry.syncFromDisk();
    const syncState = this.stateFile.check() || diskState;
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
    const diskState = this.stateFile.check();
    this.registry.syncFromDisk();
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
            !this.stateFile.dirtyJobIds.has(diskActiveId) ||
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
          this.stateFile.ownedActiveKeys.delete(key);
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
        this.stateFile.ownedActiveKeys.delete(key);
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
        this.stateFile.ownedActiveKeys.delete(key);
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
    this._syncDiskQueueForKey(this.stateFile.check() || diskState, key);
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
