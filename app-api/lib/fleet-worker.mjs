import { randomUUID } from 'node:crypto';
import { existsSync } from 'node:fs';
import { resolve, sep } from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';
import { fingerprintReading, isAuthOrLockScreen } from './fleet-workflow.mjs';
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
    const key = phoneKey(udid);
    if (this._workers.has(key)) return;
    const workerPromise = this._runDeviceLoop(udid)
      .catch(() => {})
      .finally(() => {
        this._workers.delete(key);
        const q = this.deviceQueues.get(key) || [];
        if (q.length > 0 && !this.activeJobs.has(key) && !this.pauseController.activePause(udid)) {
          this._kickDeviceWorker(udid);
        }
      });

    this._workers.set(key, workerPromise);
  }

  async _runDeviceLoop(udid) {
    const key = phoneKey(udid);
    while (true) {
      if (this.pauseController.activePause(udid)) return;
      const queue = this.deviceQueues.get(key) || [];
      if (queue.length === 0) return;

      const jobId = queue.shift();
      const job = this.jobs.get(jobId);
      if (!job) continue;

      this.activeJobs.set(key, jobId);
      try {
        await this._executeJob(job);
      } catch (err) {
        // Never leave a job orphaned in `running` or leave waiters hanging!
        if (job.state === 'running') this._pauseException(job, err);
      }

      if (job.state === 'paused_stuck') {
        // The step has released the device lock. Capture is optional, never a prerequisite for pause.
        if (job.error) void this._captureStuckScreenshot(job);
        this._notifyWaiters(job);
        return;
      }

      this.activeJobs.delete(key);
      this._saveState();
      this._notifyWaiters(job);
    }
  }

  async _checkDeviceNetwork(dev, stage) {
    const netCfg = dev?.network;
    if (!netCfg) return { ok: true, skipped: true };

    let info = null;
    if (typeof this.networkChecker === 'function') {
      info = await this.networkChecker({ udid: dev.udid, alias: dev.alias, network: netCfg, stage });
    } else if (netCfg.gatewayCheckUrl) {
      const checkUrl = new URL(netCfg.gatewayCheckUrl);
      checkUrl.searchParams.set('udid', dev.udid);
      const controller = new AbortController();
      const timer = setTimeout(() => controller.abort(), 5000);
      try {
        // Block redirects to prevent SSRF redirect bypasses
        const resp = await fetch(checkUrl, {
          signal: controller.signal,
          redirect: 'error',
          headers: { 'x-ifa-udid': dev.udid },
        });
        if (!resp.ok) {
          return {
            ok: false,
            code: 'network_gateway_error',
            message: `Gateway check HTTP ${resp.status}`,
          };
        }
        info = await resp.json();
      } catch (err) {
        return {
          ok: false,
          code: 'network_gateway_unreachable',
          message: `Gateway check failed: ${err.message}`,
        };
      } finally {
        clearTimeout(timer);
      }
    } else {
      return { ok: true, skipped: true };
    }

    const ip = info?.ip ? String(info.ip).trim() : null;
    const region = info?.region ? String(info.region).trim() : null;
    if (!ip) {
      return { ok: false, code: 'network_ip_missing', message: 'Network check did not return an IP' };
    }

    dev.lastNetwork = { ip, region, checkedAt: new Date().toISOString() };
    this._saveDevices();
    this._log(dev.udid, 'network_check', { stage, ip, region });

    if (netCfg.expectedIp && ip !== netCfg.expectedIp) {
      return {
        ok: false,
        code: 'ip_mismatch',
        message: `Expected IP ${netCfg.expectedIp}, got ${ip}`,
        ip,
        region,
      };
    }
    if (netCfg.expectedRegion) {
      if (!region) {
        return {
          ok: false,
          code: 'region_missing',
          message: `Expected region ${netCfg.expectedRegion}, but network check omitted region`,
          ip,
          region: null,
        };
      }
      if (region.toLowerCase() !== netCfg.expectedRegion.toLowerCase()) {
        return {
          ok: false,
          code: 'region_mismatch',
          message: `Expected region ${netCfg.expectedRegion}, got ${region}`,
          ip,
          region,
        };
      }
    }
    return { ok: true, ip, region };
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

  _pauseStuck(job, { code, message, stepId = null, outcome }) {
    const outcomeUnknown = outcome === 'unknown';
    const dev = this.devices.get(phoneKey(job.udid));
    setJobState(job, 'paused_stuck', code);
    job.stuckReason = `${code}: ${message}`;
    job.stuckOutcomeUnknown = outcomeUnknown;
    job.stuckScreenshotPath = null;
    job.error = { code, message, stepId, outcomeUnknown };
    job.updatedAt = new Date().toISOString();

    this.pauseController.pause(job.udid, {
      reason: job.stuckReason,
    });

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

  async _checkSessionIp(job, dev, stage, stepId) {
    const { ok, ip, code, message } = await this._checkDeviceNetwork(dev, stage);
    const { startIp } = job.sessionNetwork;
    if (!ok) {
      this._pauseStuck(job, { code, message, stepId });
    } else if (ip && ip !== startIp) {
      this._pauseStuck(job, {
        code: 'ip_changed_mid_session', message: `IP changed mid-session: ${startIp} -> ${ip}`, stepId,
      });
    } else {
      if (stage === 'end') Object.assign(job.sessionNetwork, { endIp: ip, stable: true });
      return true;
    }
    return false;
  }

  async _executeJob(job) {
    const dev = this.devices.get(phoneKey(job.udid));
    setJobState(job, 'running', 'start');
    if (!job.startedAt) job.startedAt = new Date().toISOString();
    job.updatedAt = new Date().toISOString();
    this._saveState();
    this._log(job.udid, 'job_started', {
      jobId: job.jobId,
      workflow: job.workflow.name,
      fromStep: job.currentStepIndex,
    });

    // Pre-session network/IP pin check (only if steps remain or no startIp yet)
    if (job.workflow.checkNetwork && dev?.network && !job.sessionNetwork?.startIp) {
      const preNet = await this._checkDeviceNetwork(dev, 'start');
      if (!preNet.ok) {
        this._pauseStuck(job, { code: preNet.code, message: preNet.message, stepId: 'network-start' });
        return;
      }
      if (!preNet.skipped) {
        job.sessionNetwork = { startIp: preNet.ip, region: preNet.region, samples: [preNet.ip] };
        this._saveState();
      }
    }

    const steps = job.workflow.steps;
    while (job.currentStepIndex < steps.length) {
      const step = steps[job.currentStepIndex];
      // Check the pause and persist the result before releasing the phone to the next caller.
      const ok = await this.callQueue.runExclusive(job.udid, () => this._runLockedStep(job, step));
      if (!ok) return;

      if (job.workflow.checkNetwork && job.workflow.checkEveryStep && dev?.network && job.sessionNetwork?.startIp) {
        if (!await this._checkSessionIp(job, dev, `after:${step.id}`, step.id)) return;
      }
    }

    // End-of-session IP pin verification
    if (job.workflow.checkNetwork && dev?.network && job.sessionNetwork?.startIp) {
      if (!await this._checkSessionIp(job, dev, 'end', 'network-end')) return;
    }

    job.currentStepIndex = steps.length;
    setJobState(job, 'done', 'all steps ok');
    job.error = null;
    job.stuckReason = null;
    job.stuckScreenshotPath = null;
    job.finishedAt = new Date().toISOString();
    job.updatedAt = job.finishedAt;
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

  async _runLockedStep(job, step) {
    let result = this._heldByPause(job.udid);
    if (!result) {
      this._log(job.udid, 'step_started', { jobId: job.jobId, stepIndex: job.currentStepIndex, stepId: step.id, kind: step.kind });
      try {
        result = await this._executeStep(job, step);
      } catch (err) {
        this._pauseException(job, err);
        return false;
      }
    }
    if (result.heldBy) {
      setJobState(job, 'paused_stuck', 'paused mid-job');
      job.stuckReason = result.heldBy.reason;
      job.heldByPause = true;
      this._saveState();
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

    if (result.ok) {
      // A failed network check after this step must never repeat a successful input.
      job.currentStepIndex += 1;
      this._saveState();
      this._log(job.udid, 'step_succeeded', { jobId: job.jobId, stepId: step.id, via: result.via || step.kind });
      return true;
    }

    const { code, message } = result;
    this._log(job.udid, 'step_failed', { jobId: job.jobId, stepId: step.id, code, message });
    if (job.workflow.pauseOnError || result.mustPause || result.outcome === 'unknown') {
      this._pauseStuck(job, { ...result, stepId: step.id });
    } else {
      setJobState(job, 'failed', code);
      job.error = { code, message, stepId: step.id };
      job.finishedAt = new Date().toISOString();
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
    const mustPause = retry || error.code === 'guarded_action' || error.outcome === 'unknown';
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
    const held = this._heldByPause(udid);
    if (held) return held;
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

    return this._heldByPause(udid) ?? this._runScript(job, step, true);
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
      const action = step.action || 'observe';
      let res;
      if (action === 'tap') {
        res = await this.somController.tap({ udid, target: step.target, observeAfter: step.observeAfter === true });
      } else if (action === 'type') {
        res = await this.somController.type({
          udid, target: step.target ?? null, text: step.text,
          clear: step.clear === true, submit: step.submit === true, observeAfter: step.observeAfter === true,
        });
      } else if (action === 'scroll') {
        res = await this.somController.scroll({
          udid, direction: step.direction === 'up' ? 'up' : 'down', observeAfter: step.observeAfter !== false,
        });
      } else if (action === 'observe') {
        res = await this.somController.observe({ udid, som: true, ocr: step.ocr !== false, icons: step.icons === true });
      } else {
        return { ok: false, mustPause: true, code: 'invalid_som_action', message: `Unsupported SoM action: ${action}` };
      }
      if (res.state === 'succeeded' && outcomeOf(res) !== 'unknown') return { ok: true, via: 'som', output: res.answer };
      const error = runnerError(res, `som_${action}_failed`, `SoM ${action} failed`);
      return { ...error, ok: false, mustPause: true, output: res.answer };
    }

    if (step.kind === 'verify') {
      const retries = Math.max(0, Number(step.retries ?? 2));
      const delayMs = Math.max(0, Number(step.delayMs ?? 500));
      let lastReason = 'Post-condition verification failed';
      let lastFp = null;
      let sameFpCount = 0;

      for (let attempt = 0; attempt <= retries; attempt += 1) {
        if (attempt > 0 && delayMs > 0) await sleep(delayMs);
        const held = this._heldByPause(udid);
        if (held) return held;

        if (step.recipe) {
          const res = await this.runner.runRecipe(step.recipe, step.args, { udid });
          const error = runnerError(res, 'step_failed', 'Verification recipe returned an uncertain or guarded outcome');
          if (error.outcome === 'unknown' || error.code === 'guarded_action') {
            return { ...error, ok: false, mustPause: true };
          }
          const outputs = res?.outputs ?? {};
          // Require EXPLICIT boolean confirmation (`verified === true` or `live === true`)
          const verified = res?.ok && (outputs.verified === true || outputs.live === true);
          if (verified) {
            this._log(udid, 'verify_passed', { jobId: job.jobId, stepId: step.id, attempt });
            return { ok: true, via: 'verify', output: outputs };
          }
          lastReason =
            res?.error?.message ||
            outputs?.reason ||
            'Verification recipe did not return explicit `verified: true` or `live: true`';
          continue;
        }

        const reading = await this.runner.readScreen({ udid });
        if (outcomeOf(reading) === 'unknown') {
          const error = runnerError(reading, 'step_failed', 'Screen read returned outcome=unknown during verification');
          return { ...error, ok: false, mustPause: true };
        }
        if (!reading?.ok) {
          lastReason = reading?.error?.message || 'Could not read screen for verification';
          continue;
        }
        if (isAuthOrLockScreen(reading)) {
          return {
            ok: false,
            mustPause: true,
            code: 'auth_screen_detected',
            message: 'Authentication or lock screen detected during verification',
          };
        }
        const fp = fingerprintReading(reading);
        if (fp === lastFp) sameFpCount += 1;
        else {
          lastFp = fp;
          sameFpCount = 0;
        }

        const texts = (reading.elements || [])
          .map((e) => `${e?.label || ''} ${e?.value || ''} ${e?.title || ''}`)
          .join('\n');
        const apps = (reading.apps || []).map((a) => `${a?.bundle_id || ''} ${a?.name || ''}`).join('\n');

        const textOk = !step.expectText || texts.includes(step.expectText);
        const appOk = !step.expectApp || apps.toLowerCase().includes(String(step.expectApp).toLowerCase());
        if (textOk && appOk) {
          this._log(udid, 'verify_passed', { jobId: job.jobId, stepId: step.id, attempt });
          return {
            ok: true,
            via: 'verify',
            output: { verified: true, matchedText: step.expectText || null, matchedApp: step.expectApp || null },
          };
        }
        lastReason = `Expected ${[
          step.expectText ? `text "${step.expectText}"` : null,
          step.expectApp ? `app "${step.expectApp}"` : null,
        ]
          .filter(Boolean)
          .join(' and ')} not found on screen${sameFpCount >= 2 ? ' (screen unchanged)' : ''}`;
      }

      this._log(udid, 'verify_failed', { jobId: job.jobId, stepId: step.id, reason: lastReason });
      return { ok: false, mustPause: true, code: 'verify_failed', message: lastReason };
    }

    return { ok: false, mustPause: true, code: 'unsupported_step', message: `Unsupported step kind: ${step.kind}` };
  }
}
