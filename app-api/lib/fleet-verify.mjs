// The verify step: confirms a post-condition by a recipe or by reading the screen, with retries.
import { setTimeout as sleep } from 'node:timers/promises';
import { fingerprintReading, isAuthOrLockScreen } from './fleet-workflow.mjs';
import { outcomeOf, runnerError } from './ifa-runner.mjs';

/**
 * Run one verify step. The worker's live state comes in as functions, so a close, a pause or a lost claim that happens
 * during a wait is seen: `isClosed()`; `heldByPause()` gives the result to return, or null; `recheckClaim()` saves and
 * confirms the job is still ours, giving null or the result to return; `checkState()` reads the state on disk.
 */
export async function runVerifyStep(job, step, { runner, log, isClosed, heldByPause, recheckClaim, checkState }) {
  const { udid } = job;
  const retries = Math.max(0, Number(step.retries ?? 2));
  const delayMs = Math.max(0, Number(step.delayMs ?? 500));
  let lastReason = 'Post-condition verification failed';
  let lastFp = null;
  let sameFpCount = 0;

  for (let attempt = 0; attempt <= retries; attempt += 1) {
    if (attempt > 0 && delayMs > 0) await sleep(delayMs);
    if (isClosed()) return { requeueOnShutdown: true };
    const held = heldByPause();
    if (held) return held;

    if (attempt > 0) {
      const refused = recheckClaim();
      // A screen read sends no input, so a save that failed for another reason stops only a recipe.
      if (refused && (refused.lostOwnership || step.recipe)) return refused;
      const heldVerify = heldByPause();
      if (heldVerify) return heldVerify;
    }

    if (step.recipe) {
      const res = await runner.runRecipe(step.recipe, step.args, { udid });
      const error = runnerError(res, 'step_failed', 'Verification recipe returned an uncertain or guarded outcome');
      if (error.code === 'paused_for_human') {
        try {
          checkState();
        } catch {
          // Corrupt state already sets an in-memory global pause.
        }
      }
      if (error.code === 'paused_for_human' && error.outcome !== 'unknown') {
        const held = heldByPause();
        if (held) return held;
        if (isClosed()) return { requeueOnShutdown: true };
        return { ...error, ok: false, mustPause: true };
      }
      if (error.code === 'paused_for_human' || error.outcome === 'unknown' || error.code === 'guarded_action') {
        return { ...error, ok: false, mustPause: true };
      }
      const outputs = res?.outputs ?? {};
      // Require EXPLICIT boolean confirmation (`verified === true` or `live === true`)
      const verified = res?.ok && (outputs.verified === true || outputs.live === true);
      if (verified) {
        log(udid, 'verify_passed', { jobId: job.jobId, stepId: step.id, attempt });
        return { ok: true, via: 'verify', output: outputs };
      }
      lastReason =
        res?.error?.message ||
        outputs?.reason ||
        'Verification recipe did not return explicit `verified: true` or `live: true`';
      continue;
    }

    const reading = await runner.readScreen({ udid });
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
      log(udid, 'verify_passed', { jobId: job.jobId, stepId: step.id, attempt });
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

  log(udid, 'verify_failed', { jobId: job.jobId, stepId: step.id, reason: lastReason });
  return { ok: false, mustPause: true, code: 'verify_failed', message: lastReason };
}
