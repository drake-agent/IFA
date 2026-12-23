import { randomUUID } from 'node:crypto';
import { FleetWorker } from './fleet-worker.mjs';
import { join } from 'node:path';
import { RECIPES_DIR, validateUdid } from './ifa-runner.mjs';
import { PauseController } from './pause.mjs';
import {
  acquireProcessLock,
  appendDeviceLog,
  ensureDir,
  readDeviceLogFile,
  readJsonSafe,
  releaseProcessLock,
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
    this.callQueue = options.callQueue || null;
    this.pauseController = options.pauseController || new PauseController();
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
    this._rrCursor = 0;

    this._loadFromDisk();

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

  close() {
    releaseProcessLock(this.lockPath);
  }

  _key(udid) {
    return String(udid).toLowerCase();
  }

  _log(udid, event, detail = {}) {
    appendDeviceLog(this.logsDir, udid, event, detail);
  }

  _saveDevices() {
    ensureDir(this.stateDir);
    writeJsonAtomic(this.devicesPath, {
      version: 1,
      devices: Array.from(this.devices.values()),
    });
  }

  _saveState() {
    ensureDir(this.stateDir);
    if (this.jobs.size > this.maxStoredJobs) {
      for (const [id, job] of this.jobs) {
        if (this.jobs.size <= this.maxStoredJobs) break;
        if (TERMINAL.has(job.state)) {
          this.jobs.delete(id);
        }
      }
    }
    const queuesObj = {};
    for (const [k, q] of this.deviceQueues) queuesObj[k] = q;
    const activeObj = {};
    for (const [k, id] of this.activeJobs) activeObj[k] = id;
    const pausedObj = {};
    for (const [k, dev] of this.devices) {
      const st = this.pauseController.status(dev.udid);
      if (st.paused) pausedObj[k] = st;
    }

    writeJsonAtomic(this.statePath, {
      version: 1,
      jobs: Array.from(this.jobs.values()),
      deviceQueues: queuesObj,
      activeJobs: activeObj,
      paused: pausedObj,
      canaries: Array.from(this.canaries.values()),
    });
  }

  _loadFromDisk() {
    const devData = readJsonSafe(this.devicesPath, null);
    if (devData && Array.isArray(devData.devices)) {
      for (const d of devData.devices) {
        if (d?.udid && validateUdid(d.udid)) {
          this.devices.set(this._key(d.udid), d);
        }
      }
    }

    const stData = readJsonSafe(this.statePath, null);
    if (!stData) return;

    if (Array.isArray(stData.jobs)) {
      for (const j of stData.jobs) {
        if (!j?.jobId) continue;
        // Safety on crash recovery: never blindly re-run an in-flight job whose input may have reached the phone.
        if (j.state === 'running') {
          setJobState(j, 'paused_stuck', 'crash recovery on load');
          j.stuckReason = 'interrupted_before_completion';
          j.stuckOutcomeUnknown = true;
          j.updatedAt = new Date().toISOString();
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
          if (job.heldByPause && !stData.paused?.[k]) {
            // Held by an unnamed pause, which ends with the process: the unsent step is next in line.
            setJobState(job, 'queued', 'resume retry');
            job.heldByPause = false;
            job.stuckReason = null;
            this.deviceQueues.set(k, [id, ...(this.deviceQueues.get(k) || [])]);
            this.activeJobs.delete(k);
          } else if (job.state === 'paused_stuck') {
            this.pauseController.pause(job.udid, {
              reason: job.stuckReason || 'Paused before restart',
            });
          }
        }
      }
    }
    if (stData.paused && typeof stData.paused === 'object') {
      for (const [, st] of Object.entries(stData.paused)) {
        if (st?.udid && st.paused) {
          this.pauseController.pause(st.udid, { reason: st.reason || 'Paused' });
        }
      }
    }
    if (Array.isArray(stData.canaries)) {
      for (const c of stData.canaries) {
        if (c?.canaryId) this.canaries.set(c.canaryId, c);
      }
    }
  }

  _kickRecoveredQueues() {
    for (const [k, q] of this.deviceQueues) {
      if (!q || q.length === 0) continue;
      if (this.activeJobs.has(k)) continue;
      const dev = this.devices.get(k);
      const udid = dev?.udid || this.jobs.get(q[0])?.udid;
      if (!udid) continue;
      if (this.pauseController.activePause(udid)) continue;
      queueMicrotask(() => this._kickDeviceWorker(udid));
    }
  }

  /**
   * Register or update a managed iPhone slot (alias, tags, proxy/network rules).
   */
  registerDevice(
    { udid, alias = null, tags = [], network = null, ready = true, connection = null, model = null, iosVersion = null } = {},
    { trustedOperator = false } = {},
  ) {
    const safeUdid = validateUdid(udid);
    if (!safeUdid) {
      throw Object.assign(new Error('`udid` is required'), { status: 400, code: 'invalid_request' });
    }

    let validatedNetwork = null;
    if (network !== null && network !== undefined) {
      if (typeof network !== 'object' || Array.isArray(network)) {
        throw Object.assign(new Error('`network` must be an object'), { status: 400, code: 'invalid_request' });
      }
      validatedNetwork = {
        expectedRegion: network.expectedRegion ? String(network.expectedRegion).trim() : null,
        expectedIp: network.expectedIp ? String(network.expectedIp).trim() : null,
        gatewayCheckUrl: null,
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

    const key = this._key(safeUdid);
    const existing = this.devices.get(key);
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
    if (!this.deviceQueues.has(key)) this.deviceQueues.set(key, []);
    this._saveDevices();
    this._log(safeUdid, 'device_registered', { alias: record.alias, tags: record.tags });
    return { ...record };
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
    const seenKeys = new Set();
    const synced = [];
    for (const d of res.devices || []) {
      if (!d?.udid) continue;
      const key = this._key(d.udid);
      seenKeys.add(key);
      const existing = this.devices.get(key);
      const rec = this.registerDevice(
        {
          udid: d.udid,
          alias: existing?.alias,
          tags: existing?.tags || [],
          network: null, // preserve existing network config
          ready: d.ready === true,
          connection: d.connection || null,
          model: d.model || null,
          iosVersion: d.ios_version || null,
        },
        { trustedOperator: true },
      );
      synced.push(rec);
    }
    for (const [k, dev] of this.devices) {
      if (!seenKeys.has(k)) {
        dev.ready = false;
      }
    }
    this._saveDevices();
    return { ok: true, count: synced.length, devices: synced };
  }

  /**
   * Resolve a device by UDID or alias.
   */
  resolveDevice(ref) {
    if (!ref || typeof ref !== 'string') return null;
    const lower = ref.trim().toLowerCase();
    if (this.devices.has(lower)) return this.devices.get(lower);
    for (const dev of this.devices.values()) {
      if (dev.alias.toLowerCase() === lower) return dev;
    }
    try {
      const safe = validateUdid(ref.trim());
      if (safe) {
        return this.registerDevice({ udid: safe, ready: true });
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
      const activeId = this.activeJobs.get(this._key(d.udid));
      if (activeId) {
        const activeJob = this.jobs.get(activeId);
        if (activeJob?.state === 'paused_stuck') return false;
      }
      return true;
    });
    if (candidates.length === 0) return null;

    candidates.sort((a, b) => {
      const ka = this._key(a.udid);
      const kb = this._key(b.udid);
      const loadA = (this.activeJobs.has(ka) ? 1 : 0) + (this.deviceQueues.get(ka)?.length || 0);
      const loadB = (this.activeJobs.has(kb) ? 1 : 0) + (this.deviceQueues.get(kb)?.length || 0);
      if (loadA !== loadB) return loadA - loadB;
      return a.alias.localeCompare(b.alias);
    });

    const minLoad =
      (this.activeJobs.has(this._key(candidates[0].udid)) ? 1 : 0) +
      (this.deviceQueues.get(this._key(candidates[0].udid))?.length || 0);
    const tied = candidates.filter((d) => {
      const k = this._key(d.udid);
      const load = (this.activeJobs.has(k) ? 1 : 0) + (this.deviceQueues.get(k)?.length || 0);
      return load === minLoad;
    });
    const picked = tied[this._rrCursor % tied.length];
    this._rrCursor += 1;
    return picked;
  }

  /**
   * Read per-device structured JSONL log entries (newest last).
   */
  readDeviceLogs(deviceRef, { limit = 100 } = {}) {
    const dev = this.resolveDevice(deviceRef);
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
      const key = this._key(dev.udid);
      const queueIds = this.deviceQueues.get(key) || [];
      const activeId = this.activeJobs.get(key) || null;
      const activeJob = activeId ? this.jobs.get(activeId) || null : null;
      const pause = this.pauseController.activePause(dev.udid);

      const devJobs = Array.from(this.jobs.values()).filter((j) => this._key(j.udid) === key);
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
      const k = this._key(udid);
      arr = arr.filter((j) => this._key(j.udid) === k);
    }
    return arr.slice(-limit).reverse();
  }

  /**
   * Enqueue a workflow job onto a specific iPhone (by udid/alias) or the least-busy free iPhone ('any_free').
   */
  enqueue({ device = 'any_free', tag = null, workflow, metadata = null } = {}) {
    const policy = this._workflowPolicy();
    const normalized = normalizeWorkflow(workflow, policy);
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
      metadata: metadata || null,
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

    const key = this._key(targetDev.udid);
    this.jobs.set(jobId, job);
    if (!this.deviceQueues.has(key)) this.deviceQueues.set(key, []);
    this.deviceQueues.get(key).push(jobId);
    this._saveState();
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

  pauseDevice(deviceRef, { reason = 'Paused by operator' } = {}) {
    const dev = this.resolveDevice(deviceRef);
    if (!dev) {
      throw Object.assign(new Error(`Unknown device: ${deviceRef}`), { status: 404, code: 'device_not_found' });
    }
    const state = this.pauseController.pause(dev.udid, { reason });
    this._log(dev.udid, 'device_paused', { reason });
    this._saveState();
    return { alias: dev.alias, ...state };
  }

  /**
   * Called by legacy /v1/devices/:udid/resume and MCP device_resume so that
   * resuming via legacy endpoints never orphans a Fleet paused_stuck job or queue.
   */
  handleExternalResume(udid, { action = 'retry', confirmUnknown = false } = {}) {
    let targetUdid = udid;
    if (!targetUdid) {
      // An unnamed resume ends an unnamed pause first; a phone paused by name stays paused.
      if (this.pauseController.status(null).paused) return this._endUnnamedPause();
      // If called on 'default' (no udid) and exactly one Fleet device is registered/paused, resolve it.
      const pausedKeys = Array.from(this.devices.values()).filter(
        (d) => this.pauseController.status(d.udid).paused || this.activeJobs.has(this._key(d.udid)),
      );
      if (pausedKeys.length === 1) {
        targetUdid = pausedKeys[0].udid;
      } else {
        return null;
      }
    }
    const key = this._key(targetUdid);
    const hasFleetWork = this.activeJobs.has(key) || (this.deviceQueues.get(key)?.length || 0) > 0;
    if (!hasFleetWork && !this.devices.has(key)) return null;
    return this.resumeDevice(targetUdid, { action, confirmUnknown });
  }

  /** End the unnamed pause and restart the fleet work it held on every phone not paused by name. */
  _endUnnamedPause() {
    const res = this.pauseController.resume(null);
    for (const [key, dev] of this.devices) {
      if (this.pauseController.activePause(dev.udid)) continue;
      if (this.jobs.get(this.activeJobs.get(key))?.heldByPause) this.resumeDevice(dev.udid);
      else this._kickDeviceWorker(dev.udid);
    }
    return res;
  }

  /**
   * Resume a paused/stuck iPhone without affecting any other phone.
   * action: 'retry' (re-run stuck step), 'skip' (skip stuck step), 'abort' (fail stuck job and continue queue).
   * If the stuck step had outcome=unknown (or crash recovery), retrying requires explicit `confirmUnknown: true`.
   */
  resumeDevice(deviceRef, { action = 'retry', confirmUnknown = false } = {}) {
    const dev = this.resolveDevice(deviceRef);
    if (!dev) {
      throw Object.assign(new Error(`Unknown device: ${deviceRef}`), { status: 404, code: 'device_not_found' });
    }
    if (!['retry', 'skip', 'abort'].includes(action)) {
      throw Object.assign(new Error('resume action must be retry, skip, or abort'), {
        status: 400,
        code: 'invalid_request',
      });
    }

    const key = this._key(dev.udid);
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

    const res = this.pauseController.resume(dev.udid);
    let affectedJob = null;

    if (activeJob && activeJob.state === 'paused_stuck') {
      affectedJob = activeJob;
      // Archive previous failure into history and clear current error/screenshot fields
      if (activeJob.error || activeJob.stuckReason) {
        if (!Array.isArray(activeJob.previousErrors)) activeJob.previousErrors = [];
        activeJob.previousErrors.push({
          at: activeJob.updatedAt || new Date().toISOString(),
          reason: activeJob.stuckReason,
          error: activeJob.error,
          screenshotPath: activeJob.stuckScreenshotPath || null,
          resolvedBy: action,
        });
      }
      activeJob.heldByPause = false;
      activeJob.stuckReason = null;
      activeJob.stuckOutcomeUnknown = false;
      activeJob.stuckScreenshotPath = null;
      activeJob.error = null;
      activeJob.updatedAt = new Date().toISOString();

      if (action === 'abort') {
        setJobState(activeJob, 'failed', 'resume abort');
        activeJob.error = { code: 'aborted_after_stuck', message: 'Job aborted by operator on resume' };
        activeJob.finishedAt = new Date().toISOString();
        this.activeJobs.delete(key);
        this._notifyWaiters(activeJob);
      } else {
        if (action === 'skip' && activeJob.currentStepIndex < activeJob.workflow.steps.length) {
          const skippedStep = activeJob.workflow.steps[activeJob.currentStepIndex];
          activeJob.stepResults.push({
            stepId: skippedStep?.id || `step-${activeJob.currentStepIndex + 1}`,
            kind: skippedStep?.kind || 'script',
            ok: true,
            skipped: true,
            at: new Date().toISOString(),
          });
          activeJob.currentStepIndex += 1;
        }
        setJobState(activeJob, 'queued', `resume ${action}`);
        const q = this.deviceQueues.get(key) || [];
        if (!q.includes(activeJob.jobId)) q.unshift(activeJob.jobId);
        this.deviceQueues.set(key, q);
        this.activeJobs.delete(key);
      }
    }

    this._log(dev.udid, 'device_resumed', { action, jobId: affectedJob?.jobId || null });
    this._saveState();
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
