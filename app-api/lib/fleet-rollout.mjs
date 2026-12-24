import { randomUUID } from 'node:crypto';
import { outcomeOf, phoneKey, runnerSucceeded } from './ifa-runner.mjs';
import { computeWorkflowHash, normalizeWorkflow } from './fleet-workflow.mjs';
import { pausedCall } from './pause.mjs';
import { LIMITS } from './settings.mjs';

// Canary, rollout and experiment for FleetManager. Each function runs with
// `this` bound to the FleetManager instance (see its delegating methods).

/**
 * Runs doctor + full workflow on one canary iPhone and issues a tamper-evident canary receipt.
 */
export async function runCanary({ device, workflow, runDoctor = true, requireVerify = false, timeoutMs = LIMITS.fleetRunTimeoutMs } = {}) {
  const dev = this.resolveDevice(device);
  if (!dev) {
    throw Object.assign(new Error(`Unknown canary device: ${device}`), { status: 404, code: 'device_not_found' });
  }
  const policy = this._workflowPolicy();
  const normalized = normalizeWorkflow({ ...workflow, requireVerify }, policy);
  const workflowHash = computeWorkflowHash(normalized, { recipesDir: this._recipesDir(), policy });

  let doctorResult = null;
  if (runDoctor && this.runner && typeof this.runner.doctor === 'function') {
    // This doctor sends a test touch, so it takes the phone's turn and respects a pause like a step.
    doctorResult = await this.callQueue.runExclusive(dev.udid, async () => {
      const refused = pausedCall(this.pauseController, dev.udid);
      if (refused) return { ok: false, error: refused.error };
      if (!this._saveState()) {
        return {
          ok: false,
          error: {
            code: this.lastSaveError?.code || 'fleet_state_unwritable',
            message: this.lastSaveError?.message || 'Cannot persist Fleet state before running canary doctor',
          },
        };
      }
      const refusedAfterSave = pausedCall(this.pauseController, dev.udid);
      if (refusedAfterSave) return { ok: false, error: refusedAfterSave.error };
      this.pauseController.clearPersistError(dev.udid);
      let res;
      try {
        res = await this.runner.doctor({ udid: dev.udid, noTouchTest: false });
      } catch (err) {
        if (outcomeOf(err) === 'unknown') {
          this.pauseController.pinUnknownOutcome(
            dev.udid,
            'Canary doctor input could not be verified. Check the phone before resuming.',
            { preserveReason: err?.code === 'paused_for_human' },
          );
          const persistErr = this.pauseController.persistError(dev.udid);
          return {
            ok: false,
            error: {
              code: err?.code || 'doctor_failed',
              message: err?.message || String(err),
              outcome: 'unknown',
              ...(persistErr
                ? {
                    pause_persisted: false,
                    pause_persist_error: {
                      code: persistErr.code || 'fleet_state_unwritable',
                      message: persistErr.message || String(persistErr),
                    },
                  }
                : {}),
            },
          };
        }
        throw err;
      }
      if (outcomeOf(res) === 'unknown') {
        this.pauseController.pinUnknownOutcome(
          dev.udid,
          'Canary doctor input could not be verified. Check the phone before resuming.',
          { preserveReason: res?.error?.code === 'paused_for_human' },
        );
        const persistErr = this.pauseController.persistError(dev.udid);
        if (persistErr) {
          const detail = {
            code: persistErr.code || 'fleet_state_unwritable',
            message: persistErr.message || String(persistErr),
          };
          return {
            ...res,
            ok: false,
            error: {
              code: 'doctor_failed',
              message: detail.message,
              ...res?.error,
              outcome: 'unknown',
              pause_persisted: false,
              pause_persist_error: detail,
            },
          };
        }
      }
      return res;
    });
    if (!runnerSucceeded(doctorResult) || doctorResult.ready === false) {
      this._log(dev.udid, 'canary_failed', { stage: 'doctor', workflow: normalized.name });
      return {
        ok: false,
        stage: 'doctor',
        error: doctorResult?.error || { code: 'doctor_not_ready', message: 'Canary device failed ifa doctor' },
        doctor: doctorResult,
      };
    }
  }

  const job = this.enqueue({
    device: dev.udid,
    workflow: normalized,
    metadata: { canary: true },
  });
  const finalJob = await this.waitForJob(job.jobId, { timeoutMs });

  if (finalJob.state !== 'done') {
    this._log(dev.udid, 'canary_failed', { stage: 'workflow', jobId: finalJob.jobId, state: finalJob.state });
    return {
      ok: false,
      stage: 'workflow',
      job: finalJob,
      error: finalJob.error || { code: 'canary_workflow_failed', message: `Canary ended in state ${finalJob.state}` },
    };
  }

  const canary = {
    canaryId: `canary_${randomUUID().slice(0, 10)}`,
    udid: dev.udid,
    alias: dev.alias,
    workflowName: normalized.name,
    workflowHash,
    doctorChecked: runDoctor,
    verified: normalized.steps.some((s) => s.kind === 'verify'),
    jobId: finalJob.jobId,
    passedAt: new Date().toISOString(),
  };
  this.canaries.set(canary.canaryId, canary);
  if (!this._saveState()) {
    this.canaries.delete(canary.canaryId);
    return {
      ok: false,
      stage: 'canary',
      job: finalJob,
      error: {
        code: this.lastSaveError?.code || 'fleet_state_unwritable',
        message: this.lastSaveError?.message || 'Could not persist canary receipt',
      },
    };
  }
  this._log(dev.udid, 'canary_passed', { canaryId: canary.canaryId, workflowHash });

  return { ok: true, canary, job: finalJob };
}

/**
 * Fan out a canary-verified workflow across N iPhones.
 * Refuses unless `canaryId` passed for the exact same workflow + policy + recipe file hashes.
 * Deduplicates targets by UDID and rejects explicit empty `devices: []`.
 */
export function rollout({ canaryId, workflow, devices = null, tag = null, skipCanaryDevice = false } = {}) {
  if (!canaryId || !this.canaries.has(canaryId)) {
    throw Object.assign(
      new Error('rollout requires a valid passed `canaryId` — verify on 1 iPhone first'),
      { status: 400, code: 'canary_required' },
    );
  }
  const canary = this.canaries.get(canaryId);
  const policy = this._workflowPolicy();
  const normalized = normalizeWorkflow(workflow, policy);
  const hash = computeWorkflowHash(normalized, { recipesDir: this._recipesDir(), policy });
  if (canary.workflowHash !== hash) {
    throw Object.assign(
      new Error('workflow, execution policy, or recipe file changed since canary passed — re-run canary on 1 iPhone before rollout'),
      { status: 409, code: 'canary_hash_mismatch' },
    );
  }

  let rawTargets = [];
  if (devices !== null && devices !== undefined) {
    if (!Array.isArray(devices) || devices.length === 0) {
      throw Object.assign(new Error('`devices` must be a non-empty array of device aliases/UDIDs (or omitted)'), {
        status: 400,
        code: 'invalid_request',
      });
    }
    for (const ref of devices) {
      const d = this.resolveDevice(ref);
      if (!d) {
        throw Object.assign(new Error(`Unknown rollout target device: ${ref}`), {
          status: 404,
          code: 'device_not_found',
        });
      }
      rawTargets.push(d);
    }
  } else {
    rawTargets = Array.from(this.devices.values()).filter((d) => {
      if (!d.ready) return false;
      if (tag && !(d.tags || []).includes(tag)) return false;
      if (this.pauseController.activePause(d.udid)) return false;
      return true;
    });
  }

  // Deduplicate targets by canonical lowercase UDID
  const seen = new Set();
  let targets = [];
  for (const d of rawTargets) {
    const k = phoneKey(d.udid);
    if (seen.has(k)) continue;
    seen.add(k);
    targets.push(d);
  }

  if (skipCanaryDevice) {
    targets = targets.filter((d) => phoneKey(d.udid) !== phoneKey(canary.udid));
  }
  if (targets.length === 0) {
    throw Object.assign(new Error('No eligible target iPhones for rollout'), {
      status: 400,
      code: 'no_rollout_targets',
    });
  }

  const dispatched = targets.map((d) =>
    this.enqueue({
      device: d.udid,
      workflow: normalized,
      metadata: { rollout: true, canaryId },
    }),
  );

  return {
    ok: true,
    canaryId,
    workflowName: normalized.name,
    count: dispatched.length,
    jobs: dispatched.map((j) => ({ jobId: j.jobId, alias: j.alias, udid: j.udid, state: j.state })),
  };
}

/**
 * Run a baseline workflow then test one isolated change per run.
 * Requires exclusive access to an idle, unpaused iPhone.
 * Never auto-resumes on unknown/guarded/auth/manual pause, stops on timeout,
 * and reverts each change after its run so every variation starts from baseline.
 */
export async function runExperiment({ device, workflow, changes = [], stopOnFail = true, timeoutMs = LIMITS.fleetRunTimeoutMs } = {}) {
  const dev = this.resolveDevice(device);
  if (!dev) {
    throw Object.assign(new Error(`Unknown experiment device: ${device}`), { status: 404, code: 'device_not_found' });
  }
  const key = phoneKey(dev.udid);
  if (
    this.pauseController.activePause(dev.udid) ||
    this.activeJobs.has(key) ||
    (this.deviceQueues.get(key)?.length || 0) > 0
  ) {
    throw Object.assign(
      new Error('Experiment requires an idle, unpaused iPhone with an empty queue'),
      { status: 409, code: 'device_busy_or_paused' },
    );
  }

  const baseNormalized = normalizeWorkflow({ ...workflow, pauseOnError: false }, this._workflowPolicy());
  const runs = [];

  const executeOne = async (runIndex, label, wf) => {
    const started = Date.now();
    const job = this.enqueue({ device: dev.udid, workflow: wf, metadata: { experimentRun: runIndex, label } });
    const finalJob = await this.waitForJob(job.jobId, { timeoutMs });

    // Never proceed if the job is still running (timeout) or hit an unsafe pause condition!
    const timedOut = finalJob.state === 'running' || finalJob.state === 'queued';
    const unsafePause = finalJob.state === 'paused_stuck';
    return {
      run: runIndex,
      label,
      ok: finalJob.state === 'done',
      state: timedOut ? 'timeout' : finalJob.state,
      jobId: finalJob.jobId,
      error: timedOut
        ? { code: 'experiment_timeout', message: `Experiment run exceeded ${timeoutMs}ms` }
        : finalJob.error || null,
      elapsedMs: Date.now() - started,
      mustStop: timedOut || unsafePause,
    };
  };

  const baseline = await executeOne(1, 'nothing changed (baseline)', baseNormalized);
  runs.push({ ...baseline, mustStop: undefined });
  if (!baseline.ok) {
    return { ok: false, failedAt: baseline.label, stoppedForSafety: baseline.mustStop, runs };
  }

  for (let idx = 0; idx < changes.length; idx += 1) {
    const ch = changes[idx];
    const label = ch.label || `change-${idx + 1}`;
    if (typeof ch.apply === 'function') {
      await ch.apply({ udid: dev.udid, alias: dev.alias });
    }
    const patchedWorkflow = {
      ...baseNormalized,
      steps: baseNormalized.steps.map((s) =>
        ch.patchArgs ? { ...s, args: { ...s.args, ...ch.patchArgs } } : s,
      ),
    };
    const result = await executeOne(idx + 2, label, patchedWorkflow);
    runs.push({ ...result, mustStop: undefined });

    // Always restore baseline state between variations unless explicitly kept
    if (typeof ch.revert === 'function' && !ch.keepChange) {
      await ch.revert({ udid: dev.udid, alias: dev.alias });
    }
    if (result.mustStop) {
      return { ok: false, failedAt: label, stoppedForSafety: true, runs };
    }
    if (!result.ok && stopOnFail) {
      return { ok: false, failedAt: label, stoppedForSafety: false, runs };
    }
  }

  return { ok: runs.every((r) => r.ok), failedAt: null, stoppedForSafety: false, runs };
}
