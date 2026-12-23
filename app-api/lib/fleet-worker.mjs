import { randomUUID } from 'node:crypto';
import { existsSync } from 'node:fs';
import { resolve, sep } from 'node:path';
import { extractCauseCode, fingerprintReading, isAuthOrLockScreen } from './fleet-workflow.mjs';
import { setJobState } from './fleet-job-state.mjs';

function sleep(ms) {
  return new Promise((r) => setTimeout(r, ms));
}

export class FleetWorker {
  _kickDeviceWorker(udid) {
    const key = this._key(udid);
    if (this._workers.has(key)) return;
    if (this.pauseController.activePause(udid)) return;

    const workerPromise = this._runDeviceLoop(udid)
      .catch(() => {})
      .finally(() => {
        this._workers.delete(key);
        const q = this.deviceQueues.get(key) || [];
        if (q.length > 0 && !this.pauseController.activePause(udid) && !this.activeJobs.has(key)) {
          this._kickDeviceWorker(udid);
        }
      });

    this._workers.set(key, workerPromise);
  }

  async _runWithDeviceLock(udid, fn) {
    if (this.callQueue && typeof this.callQueue.runExclusive === 'function') {
      return this.callQueue.runExclusive(udid, fn);
    }
    return fn();
  }

  async _runDeviceLoop(udid) {
    const key = this._key(udid);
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
        if (job.state === 'running') await this._pauseStuck(job, {
          code: err?.code || 'worker_exception',
          message: err?.message || String(err),
          stepId: job.workflow.steps[job.currentStepIndex]?.id || null,
          outcomeUnknown: true,
        });
      }

      if (job.state === 'paused_stuck') {
        this._saveState();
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

  async _pauseStuck(job, { code, message, stepId = null, outcomeUnknown = false }) {
    const dev = this.devices.get(this._key(job.udid));
    let screenshotPath = null;
    if (this.captureScreenshotOnStuck && this.runner && typeof this.runner.screenshot === 'function') {
      // Strictly server-generated filename — never interpolate caller-supplied stepId into path!
      const safeFilename = `${job.udid}-${job.jobId}-${randomUUID().slice(0, 8)}.png`;
      const resolvedArtifacts = resolve(this.artifactsDir);
      const outPath = resolve(resolvedArtifacts, safeFilename);
      if (outPath.startsWith(`${resolvedArtifacts}${sep}`)) {
        try {
          const shot = await this._runWithDeviceLock(job.udid, () =>
            this.runner.screenshot({ udid: job.udid, outputPath: outPath }),
          );
          if (shot?.ok && existsSync(outPath)) {
            screenshotPath = outPath;
          }
        } catch {
          // Best-effort artifact capture
        }
      }
    }

    setJobState(job, 'paused_stuck', code);
    job.stuckReason = `${code}: ${message}`;
    job.stuckOutcomeUnknown = Boolean(outcomeUnknown);
    job.stuckScreenshotPath = screenshotPath;
    job.error = { code, message, stepId, outcomeUnknown: Boolean(outcomeUnknown) };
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
      outcomeUnknown: Boolean(outcomeUnknown),
      screenshotPath,
    });
    this._saveState();
  }

  async _executeJob(job) {
    const dev = this.devices.get(this._key(job.udid));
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
        await this._pauseStuck(job, { code: preNet.code, message: preNet.message, stepId: 'network-start' });
        return;
      }
      if (!preNet.skipped) {
        job.sessionNetwork = { startIp: preNet.ip, region: preNet.region, samples: [preNet.ip] };
        this._saveState();
      }
    }

    const steps = job.workflow.steps;
    for (let i = job.currentStepIndex; i < steps.length; i += 1) {
      job.currentStepIndex = i;
      const step = steps[i];
      // Serialize each step on the shared per-UDID CallQueue lock so legacy SoM/App API never overlaps!
      // The pause is read when the step's turn comes, right before it would touch the phone.
      const outcome = await this._runWithDeviceLock(job.udid, () => {
        const pause = this.pauseController.activePause(job.udid);
        if (pause) return { heldBy: pause };
        this._log(job.udid, 'step_started', { jobId: job.jobId, stepIndex: i, stepId: step.id, kind: step.kind });
        return this._executeStep(job, step);
      });
      if (outcome.heldBy) {
        setJobState(job, 'paused_stuck', 'paused mid-job');
        job.stuckReason = outcome.heldBy.reason;
        job.heldByPause = true;
        return;
      }
      job.stepResults.push({
        stepId: step.id,
        kind: step.kind,
        ok: outcome.ok,
        via: outcome.via || step.kind,
        output: outcome.output ?? null,
        error: outcome.ok ? null : { code: outcome.code, message: outcome.message },
        at: new Date().toISOString(),
      });
      job.updatedAt = new Date().toISOString();

      if (!outcome.ok) {
        this._log(job.udid, 'step_failed', {
          jobId: job.jobId,
          stepId: step.id,
          code: outcome.code,
          message: outcome.message,
        });
        if (job.workflow.pauseOnError || outcome.mustPause) {
          await this._pauseStuck(job, {
            code: outcome.code,
            message: outcome.message,
            stepId: step.id,
            outcomeUnknown: Boolean(outcome.outcomeUnknown),
          });
          return;
        }
        setJobState(job, 'failed', outcome.code);
        job.error = { code: outcome.code, message: outcome.message, stepId: step.id };
        job.finishedAt = new Date().toISOString();
        this._log(job.udid, 'job_failed', { jobId: job.jobId, code: outcome.code, message: outcome.message });
        return;
      }

      // Advance step cursor & persist IMMEDIATELY after step succeeds, BEFORE any subsequent network check!
      // That way a failed post-step/end network check + retry NEVER re-executes an already-succeeded step.
      job.currentStepIndex = i + 1;
      this._saveState();
      this._log(job.udid, 'step_succeeded', { jobId: job.jobId, stepId: step.id, via: outcome.via || step.kind });

      if (job.workflow.checkNetwork && job.workflow.checkEveryStep && dev?.network && job.sessionNetwork?.startIp) {
        const midNet = await this._checkDeviceNetwork(dev, `after:${step.id}`);
        if (!midNet.ok) {
          await this._pauseStuck(job, { code: midNet.code, message: midNet.message, stepId: step.id });
          return;
        }
        if (midNet.ip && midNet.ip !== job.sessionNetwork.startIp) {
          await this._pauseStuck(job, {
            code: 'ip_changed_mid_session',
            message: `IP changed mid-session: ${job.sessionNetwork.startIp} -> ${midNet.ip}`,
            stepId: step.id,
          });
          return;
        }
      }
    }

    // End-of-session IP pin verification
    if (job.workflow.checkNetwork && dev?.network && job.sessionNetwork?.startIp) {
      const endNet = await this._checkDeviceNetwork(dev, 'end');
      if (!endNet.ok) {
        await this._pauseStuck(job, { code: endNet.code, message: endNet.message, stepId: 'network-end' });
        return;
      }
      if (endNet.ip && endNet.ip !== job.sessionNetwork.startIp) {
        await this._pauseStuck(job, {
          code: 'ip_changed_mid_session',
          message: `IP changed mid-session: ${job.sessionNetwork.startIp} -> ${endNet.ip}`,
          stepId: 'network-end',
        });
        return;
      }
      job.sessionNetwork.endIp = endNet.ip;
      job.sessionNetwork.stable = true;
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

  async _executeStep(job, step) {
    const udid = job.udid;

    if (step.kind === 'script') {
      const res = step.code
        ? await this.runner.runScriptCode(step.code, step.args, { udid })
        : await this.runner.runRecipe(step.recipe, step.args, { udid });

      if (res?.ok) {
        return { ok: true, via: 'script', output: res.outputs ?? res };
      }

      const code = extractCauseCode(res);
      const message = res?.error?.message || res?.reason?.message || 'Script step failed';
      const isUnknown = res?.outcome === 'unknown';
      const isGuarded = code === 'guarded_action';

      // Never auto-recover on guarded money actions or outcome=unknown (input may have fired).
      if (step.fallback === 'vision' && !isUnknown && !isGuarded) {
        if (typeof this.visionHandler !== 'function') {
          return {
            ok: false,
            mustPause: true,
            code: 'vision_handler_not_configured',
            message: `Step "${step.id}" requested fallback="vision", but no visionHandler is configured (original error: ${message})`,
          };
        }
        let observation = null;
        if (this.somController && typeof this.somController.observe === 'function') {
          try {
            const obs = await this.somController.observe({ udid, som: true, ocr: true, icons: true });
            observation = obs?.answer || obs;
          } catch {
            observation = null;
          }
        }
        const recovered = await this.visionHandler({
          udid,
          job,
          step,
          error: { code, message },
          observation,
        });
        this._log(udid, 'step_vision_fallback', {
          jobId: job.jobId,
          stepId: step.id,
          ok: Boolean(recovered?.ok),
          retryStep: Boolean(recovered?.retryStep),
        });
        if (recovered?.ok) {
          if (recovered.retryStep) {
            const retryRes = step.code
              ? await this.runner.runScriptCode(step.code, step.args, { udid })
              : await this.runner.runRecipe(step.recipe, step.args, { udid });
            if (retryRes?.ok) {
              return { ok: true, via: 'vision+script', output: retryRes.outputs ?? retryRes };
            }
            return {
              ok: false,
              mustPause: true,
              outcomeUnknown: retryRes?.outcome === 'unknown',
              code: extractCauseCode(retryRes),
              message: retryRes?.error?.message || 'Script retry failed after vision recovery',
            };
          }
          return { ok: true, via: 'vision', output: recovered.output ?? recovered };
        }
        return {
          ok: false,
          mustPause: true,
          code: recovered?.code || 'vision_recovery_failed',
          message: recovered?.message || `Vision recovery failed after: ${message}`,
        };
      }

      return {
        ok: false,
        mustPause: isUnknown || isGuarded,
        outcomeUnknown: isUnknown,
        code,
        message,
      };
    }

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
      if (res?.ok) {
        return { ok: true, via: 'decision', output: res.output ?? res };
      }
      return {
        ok: false,
        mustPause: true,
        code: res?.code || 'decision_failed',
        message: res?.message || 'Decision step failed',
      };
    }

    if (step.kind === 'som') {
      if (!this.somController) {
        return { ok: false, mustPause: true, code: 'som_unavailable', message: 'SoM controller not configured' };
      }
      const action = step.action || 'observe';
      if (action === 'tap') {
        const res = await this.somController.tap({ udid, target: step.target, observeAfter: step.observeAfter === true });
        if (res.state === 'succeeded') return { ok: true, via: 'som', output: res.answer };
        return {
          ok: false,
          mustPause: true,
          outcomeUnknown: res.error?.outcome === 'unknown',
          code: res.error?.code || 'som_tap_failed',
          message: res.error?.message || 'SoM tap failed',
        };
      }
      if (action === 'type') {
        const res = await this.somController.type({
          udid,
          target: step.target ?? null,
          text: step.text,
          clear: step.clear === true,
          submit: step.submit === true,
          observeAfter: step.observeAfter === true,
        });
        if (res.state === 'succeeded') return { ok: true, via: 'som', output: res.answer };
        return {
          ok: false,
          mustPause: true,
          outcomeUnknown: res.error?.outcome === 'unknown',
          code: res.error?.code || 'som_type_failed',
          message: res.error?.message || 'SoM type failed',
        };
      }
      if (action === 'scroll') {
        const res = await this.somController.scroll({
          udid,
          direction: step.direction === 'up' ? 'up' : 'down',
          observeAfter: step.observeAfter !== false,
        });
        if (res.state === 'succeeded') return { ok: true, via: 'som', output: res.answer };
        return {
          ok: false,
          mustPause: true,
          outcomeUnknown: res.error?.outcome === 'unknown',
          code: res.error?.code || 'som_scroll_failed',
          message: res.error?.message || 'SoM scroll failed',
        };
      }
      if (action === 'observe') {
        const obs = await this.somController.observe({ udid, som: true, ocr: step.ocr !== false, icons: step.icons === true });
        if (obs.state === 'succeeded') return { ok: true, via: 'som', output: obs.answer };
        return {
          ok: false,
          mustPause: true,
          code: obs.error?.code || 'som_observe_failed',
          message: obs.error?.message || 'SoM observe failed',
        };
      }
      return { ok: false, mustPause: true, code: 'invalid_som_action', message: `Unsupported SoM action: ${action}` };
    }

    if (step.kind === 'verify') {
      const retries = Math.max(0, Number(step.retries ?? 2));
      const delayMs = Math.max(0, Number(step.delayMs ?? 500));
      let lastReason = 'Post-condition verification failed';
      let lastFp = null;
      let sameFpCount = 0;

      for (let attempt = 0; attempt <= retries; attempt += 1) {
        if (attempt > 0 && delayMs > 0) await sleep(delayMs);

        if (step.recipe) {
          const res = await this.runner.runRecipe(step.recipe, step.args, { udid });
          const causeCode = extractCauseCode(res);
          // NEVER retry when outcome is unknown or guarded!
          if (res?.outcome === 'unknown' || causeCode === 'guarded_action') {
            return {
              ok: false,
              mustPause: true,
              outcomeUnknown: res?.outcome === 'unknown',
              code: causeCode,
              message: res?.error?.message || 'Verification recipe returned uncertain/guarded outcome; stopped without retry',
            };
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
        if (!reading?.ok) {
          if (reading?.outcome === 'unknown') {
            return {
              ok: false,
              mustPause: true,
              outcomeUnknown: true,
              code: extractCauseCode(reading),
              message: reading?.error?.message || 'Screen read returned outcome=unknown during verification',
            };
          }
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
