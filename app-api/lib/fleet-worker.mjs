import { randomUUID } from 'node:crypto';
import { existsSync } from 'node:fs';
import { resolve, sep } from 'node:path';
import { checkDeviceNetwork, sessionNetworkFailure } from './fleet-network.mjs';
import { runVerifyStep } from './fleet-verify.mjs';
import { outcomeOf, phoneKey, runCheckedRecipe, runnerError, runnerSucceeded } from './ifa-runner.mjs';
import { setJobState } from './fleet-job-state.mjs';

// Only the immediately preceding draft result can authorize cleanup on this phone.
function ownsDraft(job, step) {
  const prepare = job.workflow.steps[job.currentStepIndex - 1];
  const result = job.stepResults.findLast((r) => r.stepId !== step.id);
  return prepare?.kind === 'script' && !prepare.code && prepare.recipe === 'kakao-send-prepare' &&
    prepare.args.stage === 'draft' && prepare.args.app === step.args.app &&
    prepare.args.room === step.args.room && prepare.args.message === (step.args.expectedMessage ?? step.args.message) &&
    result?.stepId === prepare.id && result.ok && result.output?.wroteDraft === true;
}

function visionFailure(result, originalMessage) {
  const error = result?.error || result;
  const code = result?.code || error?.code || 'vision_recovery_failed';
  const message = result?.message || error?.message || `Vision recovery failed after: ${originalMessage}`;
  // A failed mutating recovery may have sent input unless the adapter rules it out.
  const reported = outcomeOf(result);
  const safe = reported === 'not_sent' || (reported == null && result?.readOnly === true);
  return { ok: false, mustPause: true, code, message, outcome: safe ? 'not_sent' : 'unknown' };
}

export class FleetWorker {
  _kickDeviceWorker(udid) {
    if (this._closed || this.stateFile.corruptStateError) return;
    const key = phoneKey(udid);
    if (this._workers.has(key)) return;
    let deferred = false;
    const workerPromise = this._runDeviceLoop(udid)
      .then((res) => {
        deferred = res === 'disk_busy';
      })
      .catch(() => {})
      .finally(() => {
        this._workers.delete(key);
        const q = this.deviceQueues.get(key) || [];
        const ownsActive = this.stateFile.ownedActiveKeys.has(key) && this.activeJobs.has(key);
        if (!this._closed && q.length > 0 && !ownsActive && !this.pauseController.activePause(udid)) {
          if (deferred) {
            setTimeout(() => this._kickDeviceWorker(udid), 25).unref?.();
          } else {
            this._kickDeviceWorker(udid);
          }
        }
      });

    this._workers.set(key, workerPromise);
  }

  async _runDeviceLoop(udid) {
    const key = phoneKey(udid);
    while (!this._closed) {
      let diskState;
      try {
        diskState = this.stateFile.check();
      } catch {
        return;
      }
      if (this.pauseController.activePause(udid)) return;
      const diskActiveId = diskState?.activeJobs?.[key];
      if (diskActiveId && Array.isArray(diskState?.jobs)) {
        const diskActive = diskState.jobs.find((j) => j?.jobId === diskActiveId);
        if (diskActive && (diskActive.state === 'running' || diskActive.state === 'paused_stuck')) {
          return 'disk_busy';
        }
      } else if (diskState && !diskActiveId && this.activeJobs.has(key) && !this.stateFile.ownedActiveKeys.has(key)) {
        this.activeJobs.delete(key);
      }
      const localQueue = this.deviceQueues.get(key) || [];
      const diskQueue = Array.isArray(diskState?.deviceQueues?.[key]) ? diskState.deviceQueues[key] : [];
      if (localQueue.length > 0 && diskQueue.length > 0 && Array.isArray(diskState?.jobs)) {
        const synced = [];
        for (const id of diskQueue) {
          if (this.stateFile.evictedJobIds.has(id)) continue;
          const dj = diskState.jobs.find((j) => j?.jobId === id);
          if (!dj || dj.state !== 'queued') continue;
          if (!this.jobs.has(id)) this.jobs.set(id, dj);
          synced.push(id);
        }
        for (const id of localQueue) {
          if (!synced.includes(id)) synced.push(id);
        }
        this.deviceQueues.set(key, synced);
      } else if (this.enforceProcessLock && localQueue.length === 0 && diskQueue.length > 0) {
        setTimeout(() => {
          if (this._closed || this._workers.has(key)) return;
          let st;
          try {
            st = this.stateFile.check();
          } catch {
            return;
          }
          if (this.pauseController.activePause(udid) || st?.activeJobs?.[key]) return;
          const pending = Array.isArray(st?.deviceQueues?.[key]) ? st.deviceQueues[key] : [];
          if (pending.length === 0 || !Array.isArray(st?.jobs)) return;
          const adopted = [];
          for (const id of pending) {
            if (this.stateFile.evictedJobIds.has(id)) continue;
            const dj = st.jobs.find((j) => j?.jobId === id);
            if (!dj || dj.state !== 'queued') continue;
            if (!this.jobs.has(id)) this.jobs.set(id, dj);
            adopted.push(id);
          }
          if (adopted.length > 0) {
            this.deviceQueues.set(key, adopted);
            this._kickDeviceWorker(udid);
          }
        }, 55).unref?.();
        return;
      }
      const queue = this.deviceQueues.get(key) || [];
      if (queue.length === 0) return;

      const jobId = queue.shift();
      const job = this.jobs.get(jobId);
      if (!job) continue;
      if (diskState && Array.isArray(diskState.jobs)) {
        const diskJob = diskState.jobs.find((j) => j?.jobId === jobId);
        if (!diskJob) {
          if (!this.stateFile.dirtyJobIds.has(jobId)) {
            this.jobs.delete(jobId);
            continue;
          }
        } else if (diskJob.state !== 'queued') {
          this.jobs.set(jobId, diskJob);
          continue;
        } else {
          // Refresh step progress from disk so an operator skip or earlier progress is never replayed.
          Object.assign(job, diskJob);
        }
      }

      this.stateFile.ownedActiveKeys.add(key);
      this.activeJobs.set(key, jobId);
      let execResult;
      try {
        execResult = await this._executeJob(job);
      } catch (err) {
        // Never leave a job orphaned in `running` or leave waiters hanging!
        if (job.state === 'running') this._pauseException(job, err);
      }
      if (execResult === 'disk_busy' || execResult === 'paused') {
        this.activeJobs.delete(key);
        this.stateFile.ownedActiveKeys.delete(key);
        if (!queue.includes(jobId)) queue.unshift(jobId);
        return execResult === 'disk_busy' ? 'disk_busy' : undefined;
      }

      if (execResult === 'ownership_lost') {
        this._notifyWaiters(job);
        return;
      }

      if (job.state === 'paused_stuck') {
        // The step has released the device lock. Capture is optional, never a prerequisite for pause.
        if (job.error) void this._captureStuckScreenshot(job);
        this._notifyWaiters(job);
        return;
      }

      if (this.activeJobs.has(key)) {
        this.activeJobs.delete(key);
        this.stateFile.ownedActiveKeys.delete(key);
        this._saveState();
      }
      this._notifyWaiters(job);
    }
  }

  async _captureStuckScreenshot(job) {
    if (!this.captureScreenshotOnStuck || typeof this.runner?.screenshot !== 'function') return;
    const failure = job.error;
    const stillStuck = () => job.state === 'paused_stuck' && job.error === failure;
    try {
      // Never interpolate caller-supplied step IDs into the artifact path.
      const dir = resolve(this.artifactsDir);
      const outputPath = resolve(dir, `${job.udid}-${job.jobId}-${randomUUID().slice(0, 8)}.png`);
      if (!outputPath.startsWith(`${dir}${sep}`)) return;
      const shot = await this.callQueue.runExclusive(job.udid, () =>
        stillStuck() && this.runner.screenshot({ udid: job.udid, outputPath }),
      );
      if (stillStuck() && shot?.ok && existsSync(outputPath)) {
        job.stuckScreenshotPath = outputPath;
        this._saveState();
      }
    } catch {
      // Best-effort artifact capture.
    }
  }

  _pauseException(job, err) {
    this._pauseStuck(job, {
      code: err?.code || 'worker_exception',
      message: err?.message || String(err),
      stepId: job.workflow.steps[job.currentStepIndex]?.id || null,
      outcome: 'unknown',
    });
  }

  _handleOwnershipLost(job, key) {
    if (this.lastSaveError?.code !== 'job_ownership_lost' && this.lastSaveError?.code !== 'job_already_terminal') {
      return false;
    }
    if (this.lastSaveError.diskJob) {
      Object.assign(job, this.lastSaveError.diskJob);
    } else {
      setJobState(job, 'failed', 'evicted on disk');
      job.error = { code: 'job_evicted', message: 'Job was already finalized or evicted by another manager' };
    }
    this.stateFile.dirtyJobIds.delete(job.jobId);
    this.activeJobs.delete(key);
    this.stateFile.ownedActiveKeys.delete(key);
    return true;
  }

  _pauseStuck(job, { code, message, stepId = null, outcome, preClaim = false }) {
    const outcomeUnknown = outcome === 'unknown';
    const key = phoneKey(job.udid);
    const dev = this.devices.get(key);
    setJobState(job, 'paused_stuck', code);
    job.stuckReason = `${code}: ${message}`;
    job.stuckOutcomeUnknown = outcomeUnknown;
    job.stuckScreenshotPath = null;
    job.error = { code, message, stepId, outcomeUnknown };
    job.updatedAt = new Date().toISOString();
    this.stateFile.dirtyJobIds.add(job.jobId);

    this.pauseController.clearPersistError(job.udid);
    if (code === 'paused_for_human') {
      this.pauseController.pinUnknownOutcome(job.udid, job.stuckReason, { preserveReason: true, persist: false });
    } else {
      this.pauseController.pause(job.udid, {
        reason: job.stuckReason,
        persist: false,
      });
    }
    this.stateFile.syncedPauseKeys.delete(key);
    const stuckJob = !preClaim && job.claimId
      ? { jobId: job.jobId, activeKey: key, claimId: job.claimId, outcomeUnknown }
      : null;
    const saved = this._saveState(stuckJob ? { stuckJob } : undefined);
    if (!saved && this._handleOwnershipLost(job, key)) {
      return;
    }
    if (!saved) {
      this.pauseController.persistErrors.set(
        key,
        this.lastSaveError ||
          Object.assign(new Error('Could not persist Fleet pause state'), { code: 'fleet_state_unwritable' }),
      );
    }
    const persistErr = this.pauseController.persistError(job.udid) || (saved ? null : this.lastSaveError);
    if (persistErr) {
      job.error.pause_persisted = false;
      job.error.pause_persist_error = {
        code: persistErr.code || 'fleet_state_unwritable',
        message: persistErr.message || String(persistErr),
      };
    }

    this._log(job.udid, 'device_paused_stuck', {
      jobId: job.jobId,
      alias: dev?.alias || job.alias,
      stepIndex: job.currentStepIndex,
      stepId,
      code,
      message,
      outcomeUnknown,
    });
  }

  _networkInputs() {
    return { networkChecker: this.networkChecker, registry: this.registry, log: (...args) => this._log(...args) };
  }

  /** Check the phone's network against the job's session; a broken pin pauses the job. */
  async _checkSessionIp(job, dev, stage, stepId) {
    const check = await checkDeviceNetwork(dev, stage, this._networkInputs());
    const failure = sessionNetworkFailure(job.sessionNetwork, dev?.network, check);
    if (failure) {
      const key = phoneKey(job.udid);
      if (
        !this._saveState({ verifyRunningJob: { jobId: job.jobId, activeKey: key, claimId: job.claimId } }) &&
        this._handleOwnershipLost(job, key)
      ) {
        return 'ownership_lost';
      }
      this._pauseStuck(job, { ...failure, stepId });
      return false;
    }
    if (stage === 'end' && !check.skipped) Object.assign(job.sessionNetwork, { endIp: check.ip, stable: true });
    return true;
  }

  async _executeJob(job) {
    const key = phoneKey(job.udid);
    this.registry.syncFromDisk();
    const dev = this.devices.get(key);
    const now = new Date().toISOString();
    const startedAt = job.startedAt || now;
    const claimId = randomUUID();
    const claimPatch = { state: 'running', claimId, startedAt, updatedAt: now };
    if (!this._saveState({ requireQueuedJobId: job.jobId, claimJob: { jobId: job.jobId, activeKey: key, patch: claimPatch } })) {
      if (this.lastSaveError?.code === 'device_already_active') {
        return 'disk_busy';
      }
      if (this.lastSaveError?.code === 'paused_for_human') {
        return 'paused';
      }
      if (this.lastSaveError?.code === 'job_already_transitioned') {
        return;
      }
      setJobState(job, 'running', 'start');
      job.claimId = claimId;
      if (!job.startedAt) job.startedAt = startedAt;
      job.updatedAt = now;
      this._pauseStuck(job, {
        code: this.lastSaveError?.code || 'fleet_state_unwritable',
        message: this.lastSaveError?.message || 'Could not persist running job state before sending input',
        stepId: job.workflow.steps[job.currentStepIndex]?.id || 'start',
        preClaim: true,
      });
      return;
    }
    setJobState(job, 'running', 'start');
    job.claimId = claimId;
    if (!job.startedAt) job.startedAt = startedAt;
    job.updatedAt = now;
    this.stateFile.dirtyJobIds.add(job.jobId);
    this._log(job.udid, 'job_started', {
      jobId: job.jobId,
      workflow: job.workflow.name,
      fromStep: job.currentStepIndex,
    });

    // Pre-session network/IP pin check (also re-verify updated pins before resuming remaining steps)
    if (job.workflow.checkNetwork && dev?.network) {
      if (!job.sessionNetwork?.startIp) {
        const preNet = await checkDeviceNetwork(dev, 'start', this._networkInputs());
        if (!preNet.ok) {
          if (
            !this._saveState({ verifyRunningJob: { jobId: job.jobId, activeKey: key, claimId: job.claimId } }) &&
            this._handleOwnershipLost(job, key)
          ) {
            return 'ownership_lost';
          }
          this._pauseStuck(job, { code: preNet.code, message: preNet.message, stepId: 'network-start' });
          return;
        }
        if (!preNet.skipped) {
          job.sessionNetwork = { startIp: preNet.ip, region: preNet.region, samples: [preNet.ip] };
          if (
            !this._saveState({
              verifyRunningJob: {
                jobId: job.jobId,
                activeKey: key,
                claimId: job.claimId,
                expectedStepIndex: job.currentStepIndex,
              },
            })
          ) {
            if (this._handleOwnershipLost(job, key)) return 'ownership_lost';
            this._pauseStuck(job, {
              code: this.lastSaveError?.code || 'fleet_state_unwritable',
              message: this.lastSaveError?.message || 'Could not persist Fleet state before continuing',
              stepId: 'network-start',
            });
            return;
          }
        }
      } else if (job.currentStepIndex < job.workflow.steps.length) {
        const resumeNet = await this._checkSessionIp(job, dev, 'resume', 'network-resume');
        if (resumeNet === 'ownership_lost') return 'ownership_lost';
        if (!resumeNet) return;
      }
    }

    const steps = job.workflow.steps;
    while (job.currentStepIndex < steps.length) {
      const step = steps[job.currentStepIndex];
      // Check the pause and persist the result before releasing the phone to the next caller.
      const stepOutcome = await this.callQueue.runExclusive(job.udid, () => this._runLockedStep(job, step));
      if (stepOutcome === 'ownership_lost') return 'ownership_lost';
      if (!stepOutcome) return;

      if (this._closed && job.currentStepIndex < steps.length) {
        this._requeueOnShutdown(job, key, job.currentStepIndex);
        return 'ownership_lost';
      }
      if (job.workflow.checkNetwork && job.workflow.checkEveryStep && dev?.network && job.sessionNetwork?.startIp) {
        const netRes = await this._checkSessionIp(job, dev, `after:${step.id}`, step.id);
        if (netRes === 'ownership_lost') return 'ownership_lost';
        if (!netRes) return;
      }
    }

    // End-of-session IP pin verification
    if (job.workflow.checkNetwork && dev?.network && job.sessionNetwork?.startIp) {
      const endNet = await this._checkSessionIp(job, dev, 'end', 'network-end');
      if (endNet === 'ownership_lost') return 'ownership_lost';
      if (!endNet) return;
    }

    const finishedAt = new Date().toISOString();
    const donePatch = {
      state: 'done',
      claimId: null,
      currentStepIndex: steps.length,
      error: null,
      stuckReason: null,
      stuckScreenshotPath: null,
      finishedAt,
      updatedAt: finishedAt,
    };
    if (!this._saveState({ finalizeJob: { jobId: job.jobId, activeKey: key, claimId: job.claimId, patch: donePatch } })) {
      if (this._handleOwnershipLost(job, key)) return 'ownership_lost';
      this._pauseStuck(job, {
        code: this.lastSaveError?.code || 'fleet_state_unwritable',
        message: this.lastSaveError?.message || 'Could not persist completed job state',
        stepId: steps[steps.length - 1]?.id || 'done',
      });
      return;
    }

    job.currentStepIndex = steps.length;
    setJobState(job, 'done', 'all steps ok');
    job.error = null;
    job.stuckReason = null;
    job.stuckScreenshotPath = null;
    job.finishedAt = finishedAt;
    job.updatedAt = finishedAt;
    this.activeJobs.delete(key);
    this.stateFile.ownedActiveKeys.delete(key);
    this._log(job.udid, 'job_done', {
      jobId: job.jobId,
      workflow: job.workflow.name,
      steps: steps.length,
    });
  }

  _heldByPause(udid) {
    const heldBy = this.pauseController.activePause(udid);
    return heldBy ? { heldBy } : null;
  }

  _requeueOnShutdown(job, key, expectedStepIndex = job.currentStepIndex) {
    const verifyRunningJob = {
      jobId: job.jobId,
      activeKey: key,
      claimId: job.claimId,
      expectedStepIndex,
    };
    setJobState(job, 'queued', 'requeued before next step on shutdown');
    job.claimId = null;
    job.updatedAt = new Date().toISOString();
    this.activeJobs.delete(key);
    this.stateFile.ownedActiveKeys.delete(key);
    const q = (this.deviceQueues.get(key) || []).filter((id) => id !== job.jobId);
    q.unshift(job.jobId);
    this.deviceQueues.set(key, q);
    this.stateFile.dirtyJobIds.add(job.jobId);
    if (!this._saveState({ verifyRunningJob, prependQueue: [{ key, jobId: job.jobId }] })) {
      this._handleOwnershipLost(job, key);
    }
  }

  async _runLockedStep(job, step) {
    const key = phoneKey(job.udid);
    const stepIndex = job.currentStepIndex;
    const verifyRunningJob = {
      jobId: job.jobId,
      activeKey: key,
      claimId: job.claimId,
      expectedStepIndex: stepIndex,
    };
    if (this._closed) {
      this._requeueOnShutdown(job, key, stepIndex);
      return 'ownership_lost';
    }
    let result = this._heldByPause(job.udid);
    if (!result && !this._saveState({ verifyRunningJob })) {
      if (this._handleOwnershipLost(job, key)) return 'ownership_lost';
      this._pauseStuck(job, {
        code: this.lastSaveError?.code || 'fleet_state_unwritable',
        message: this.lastSaveError?.message || 'Could not persist Fleet state before running step',
        stepId: step.id,
      });
      return false;
    }
    // _saveState() may have merged a new external pause from disk while waiting for the write lock.
    if (!result) result = this._heldByPause(job.udid);
    if (!result) {
      this._log(job.udid, 'step_started', { jobId: job.jobId, stepIndex, stepId: step.id, kind: step.kind });
      try {
        result = await this._executeStep(job, step);
      } catch (err) {
        this._pauseException(job, err);
        return false;
      }
    }
    if (result.requeueOnShutdown) {
      this._requeueOnShutdown(job, key, stepIndex);
      return 'ownership_lost';
    }
    if (result.lostOwnership) return 'ownership_lost';
    if (result.heldBy) {
      setJobState(job, 'paused_stuck', 'paused mid-job');
      job.stuckReason = result.heldBy.reason;
      job.heldByPause = true;
      this.stateFile.dirtyJobIds.add(job.jobId);
      if (!this._saveState({ verifyRunningJob }) && this._handleOwnershipLost(job, key)) {
        return 'ownership_lost';
      }
      return false;
    }
    job.stepResults.push({
      stepId: step.id,
      kind: step.kind,
      ok: result.ok,
      via: result.via || step.kind,
      output: result.output ?? null,
      error: result.ok ? null : { code: result.code, message: result.message },
      at: new Date().toISOString(),
    });
    job.updatedAt = new Date().toISOString();
    this.stateFile.dirtyJobIds.add(job.jobId);

    if (result.ok) {
      // A failed network check after this step must never repeat a successful input.
      job.currentStepIndex += 1;
      if (this._closed && job.currentStepIndex < job.workflow.steps.length) {
        this._requeueOnShutdown(job, key, stepIndex);
        this._log(job.udid, 'step_succeeded', { jobId: job.jobId, stepId: step.id, via: result.via || step.kind });
        return 'ownership_lost';
      }
      if (!this._saveState({ verifyRunningJob })) {
        if (this._handleOwnershipLost(job, key)) return 'ownership_lost';
        this._pauseStuck(job, {
          code: this.lastSaveError?.code || 'fleet_state_unwritable',
          message: this.lastSaveError?.message || 'Could not persist step progress to Fleet state',
          stepId: step.id,
        });
        return false;
      }
      this._log(job.udid, 'step_succeeded', { jobId: job.jobId, stepId: step.id, via: result.via || step.kind });
      return true;
    }

    if (
      result.outcome !== 'unknown' &&
      !this._saveState({ verifyRunningJob }) &&
      this._handleOwnershipLost(job, key)
    ) {
      return 'ownership_lost';
    }

    const { code, message } = result;
    this._log(job.udid, 'step_failed', { jobId: job.jobId, stepId: step.id, code, message });
    if (job.workflow.pauseOnError || result.mustPause || result.outcome === 'unknown') {
      this._pauseStuck(job, { ...result, stepId: step.id });
    } else {
      setJobState(job, 'failed', code);
      job.claimId = null;
      job.error = { code, message, stepId: step.id };
      job.finishedAt = new Date().toISOString();
      job.updatedAt = job.finishedAt;
      this.stateFile.dirtyJobIds.add(job.jobId);
      this._log(job.udid, 'job_failed', { jobId: job.jobId, code, message });
    }
    return false;
  }

  async _runScript(job, step, retry = false) {
    const { udid } = job;
    if (step.recipe === 'kakao-send-cancel' && step.args.clearInput !== false && step.args.clearInput !== 'false' &&
        !ownsDraft(job, step)) {
      return { ok: false, code: 'not_owned', message: 'Fleet did not write this draft', outcome: 'not_sent' };
    }
    const res = step.code
      ? await this.runner.runScriptCode(step.code, step.args, { udid })
      : await runCheckedRecipe(this.runner, step.recipe, step.args, { udid });

    if (runnerSucceeded(res)) {
      return { ok: true, via: retry ? 'vision+script' : 'script', output: res.outputs ?? res };
    }
    const error = runnerError(res, 'step_failed', retry ? 'Script retry failed after vision recovery' : 'Script step failed');
    if (error.code === 'paused_for_human') {
      try {
        this.stateFile.check();
      } catch {
        // Corrupt state already sets an in-memory global pause.
      }
    }
    if (error.code === 'paused_for_human' && error.outcome !== 'unknown') {
      const held = this._heldByPause(udid);
      if (held) return held;
      if (this._closed) return { requeueOnShutdown: true };
    }
    const mustPause = retry || error.code === 'guarded_action' || error.code === 'paused_for_human' || error.outcome === 'unknown';
    if (mustPause || step.fallback !== 'vision' || step.recipe?.startsWith('kakao-send-')) {
      return { ...error, ok: false, mustPause };
    }
    if (typeof this.visionHandler !== 'function') {
      return {
        ok: false, mustPause: true, code: 'vision_handler_not_configured',
        message: `Step "${step.id}" requested fallback="vision", but no visionHandler is configured (original error: ${error.message})`,
      };
    }

    let observation = null;
    try {
      const obs = await this.somController?.observe({ udid, som: true, ocr: true, icons: true });
      observation = obs?.answer || obs || null;
    } catch {
      // Recovery can also work without an observation.
    }
    const key = phoneKey(udid);
    const verifyRunningJob = {
      jobId: job.jobId,
      activeKey: key,
      claimId: job.claimId,
      expectedStepIndex: job.currentStepIndex,
    };
    const held = this._heldByPause(udid);
    if (held) return held;
    if (!this._saveState({ verifyRunningJob })) {
      if (this._handleOwnershipLost(job, key)) return { lostOwnership: true };
      return {
        ok: false,
        mustPause: true,
        code: this.lastSaveError?.code || 'fleet_state_unwritable',
        message: this.lastSaveError?.message || 'Could not persist Fleet state before vision recovery',
        outcome: 'not_sent',
      };
    }
    const heldAfterSave = this._heldByPause(udid);
    if (heldAfterSave) return heldAfterSave;
    let recovered;
    try {
      recovered = await this.visionHandler({ udid, job, step, error, observation });
    } catch (err) {
      return visionFailure(err, error.message);
    }
    const ok = runnerSucceeded(recovered);
    this._log(udid, 'step_vision_fallback', {
      jobId: job.jobId, stepId: step.id, ok, retryStep: Boolean(recovered?.retryStep),
    });
    if (!ok) return visionFailure(recovered, error.message);
    if (!recovered.retryStep) return { ok: true, via: 'vision', output: recovered.output ?? recovered };

    const heldRetry = this._heldByPause(udid);
    if (heldRetry) return heldRetry;
    if (!this._saveState({ verifyRunningJob })) {
      if (this._handleOwnershipLost(job, key)) return { lostOwnership: true };
      return {
        ok: false,
        mustPause: true,
        code: this.lastSaveError?.code || 'fleet_state_unwritable',
        message: this.lastSaveError?.message || 'Could not persist Fleet state before retrying step',
        outcome: 'not_sent',
      };
    }
    const heldRetryAfterSave = this._heldByPause(udid);
    if (heldRetryAfterSave) return heldRetryAfterSave;
    return this._runScript(job, step, true);
  }

  async _executeStep(job, step) {
    const udid = job.udid;
    if (step.kind === 'script') return this._runScript(job, step);

    if (step.kind === 'decision') {
      if (typeof this.decisionHandler !== 'function') {
        return {
          ok: false,
          mustPause: true,
          code: 'human_decision_required',
          message: step.instruction || `Step "${step.id}" requires a human or model decision`,
        };
      }
      const res = await this.decisionHandler({ udid, job, step });
      if (runnerSucceeded(res)) {
        return { ok: true, via: 'decision', output: res.output ?? res };
      }
      return {
        ok: false,
        mustPause: true,
        outcome: outcomeOf(res),
        code: res?.code || 'decision_failed',
        message: res?.message || 'Decision step failed',
      };
    }

    if (step.kind === 'som') {
      if (!this.somController) {
        return { ok: false, mustPause: true, code: 'som_unavailable', message: 'SoM controller not configured' };
      }
      const key = phoneKey(udid);
      const verifyRunningJob = {
        jobId: job.jobId,
        activeKey: key,
        claimId: job.claimId,
        expectedStepIndex: job.currentStepIndex,
      };
      const beforeInput = () => {
        if (this._closed) {
          return { code: 'job_ownership_lost', message: 'Fleet manager closed', outcome: 'not_sent', requeueOnShutdown: true };
        }
        if (!this._saveState({ verifyRunningJob })) {
          if (this._handleOwnershipLost(job, key)) {
            return { code: 'job_ownership_lost', message: 'Job lost running ownership on disk', outcome: 'not_sent', lostOwnership: true };
          }
          return {
            code: this.lastSaveError?.code || 'fleet_state_unwritable',
            message: this.lastSaveError?.message || 'Could not persist Fleet state before SoM input',
            outcome: 'not_sent',
          };
        }
        return null;
      };
      const somOpts = { beforeInput, persistUnknown: false };
      const action = step.action || 'observe';
      let res;
      if (action === 'tap') {
        res = await this.somController.tap({ udid, target: step.target, observeAfter: step.observeAfter === true, ...somOpts });
      } else if (action === 'type') {
        res = await this.somController.type({
          udid, target: step.target ?? null, text: step.text,
          clear: step.clear === true, submit: step.submit === true, observeAfter: step.observeAfter === true,
          ...somOpts,
        });
      } else if (action === 'scroll') {
        res = await this.somController.scroll({
          udid, direction: step.direction === 'up' ? 'up' : 'down', observeAfter: step.observeAfter !== false,
          ...somOpts,
        });
      } else if (action === 'observe') {
        res = await this.somController.observe({ udid, som: true, ocr: step.ocr !== false, icons: step.icons === true });
      } else {
        return { ok: false, mustPause: true, code: 'invalid_som_action', message: `Unsupported SoM action: ${action}` };
      }
      if (res?.error?.requeueOnShutdown) return { requeueOnShutdown: true };
      if (res?.error?.lostOwnership) return { lostOwnership: true };
      if (res.state === 'succeeded' && outcomeOf(res) !== 'unknown') return { ok: true, via: 'som', output: res.answer };
      const error = runnerError(res, `som_${action}_failed`, `SoM ${action} failed`);
      return { ...error, ok: false, mustPause: true, output: res.answer };
    }

    if (step.kind === 'verify') {
      const key = phoneKey(udid);
      const verifyRunningJob = {
        jobId: job.jobId,
        activeKey: key,
        claimId: job.claimId,
        expectedStepIndex: job.currentStepIndex,
      };
      return runVerifyStep(job, step, {
        runner: this.runner,
        log: (...args) => this._log(...args),
        isClosed: () => this._closed,
        heldByPause: () => this._heldByPause(udid),
        recheckClaim: () => {
          if (this._saveState({ verifyRunningJob })) return null;
          if (this._handleOwnershipLost(job, key)) return { lostOwnership: true };
          return {
            ok: false,
            mustPause: true,
            code: this.lastSaveError?.code || 'fleet_state_unwritable',
            message: this.lastSaveError?.message || 'Could not persist Fleet state before retrying verification',
            outcome: 'not_sent',
          };
        },
        checkState: () => this.stateFile.check(),
      });
    }

    return { ok: false, mustPause: true, code: 'unsupported_step', message: `Unsupported step kind: ${step.kind}` };
  }
}
