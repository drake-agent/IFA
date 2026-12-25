import { mkdirSync, readFileSync, unlinkSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { randomUUID } from 'node:crypto';
import { setTimeout as sleep } from 'node:timers/promises';
import { buildSomMarks, SomStore } from './som.mjs';
import { renderSomImage } from './som-render.mjs';
import { detectVisionElements } from './som-vision.mjs';
import { outcomeOf, runnerError, runnerSucceeded } from './ifa-runner.mjs';
import { pausedCall } from './pause.mjs';
import { LIMITS } from './settings.mjs';

const AUTH_SCREEN_RE = /(face\s*id|touch\s*id|얼굴이\s*인식되지|암호\s*입력|비밀번호\s*입력|잠금\s*해제|인증\s*필요|passcode|unlock\s+iphone|localauthentication)/i;

function defaultOutputDir() {
  const dir = join(tmpdir(), 'ifa-som-shots');
  mkdirSync(dir, { recursive: true, mode: 0o700 });
  return dir;
}

function inputFailure(result, code, message) {
  const error = runnerError(result, code, message);
  return {
    state: ['guarded_action', 'paused_for_human'].includes(error.code) ? 'needs_user_control' : 'failed',
    path: 'som',
    error,
  };
}

function snapshotFailure({ status, code, message }) {
  return { state: 'failed', path: 'som', statusOverride: status, error: { code, message } };
}

function looksLikeAuthGate(reading) {
  const els = Array.isArray(reading?.elements) ? reading.elements : [];
  if (els.length === 0) return true;
  const visible = els.filter((e) => e.on_screen !== false && e.role !== 'application');
  if (visible.length === 0) return true;
  return visible.some(
    (e) =>
      (typeof e.label === 'string' && AUTH_SCREEN_RE.test(e.label)) ||
      (typeof e.identifier === 'string' && AUTH_SCREEN_RE.test(e.identifier)),
  );
}

/**
 * Orchestrates Set-of-Mark (`--som`) perception + `@eN` actions + `wait-auth`,
 * integrated with IFA's runner, money guard, and human pause/resume gate.
 */
export class SomController {
  constructor({
    runner,
    pauseController,
    somStore = new SomStore(),
    renderImage = renderSomImage,
    detectVision = detectVisionElements,
    outputDir = defaultOutputDir(),
  }) {
    this.runner = runner;
    this.pauseController = pauseController;
    this.somStore = somStore;
    this.renderImage = renderImage;
    this.detectVision = detectVision;
    this.outputDir = outputDir;
  }

  async observe({
    udid = null,
    som = true,
    ocr = false,
    icons = false,
    visionMode = 'auto',
    outputPath = null,
    includeImage = false,
    includeStaticText = true,
    maxMarks = 120,
    ttlMs = 60_000,
    allowWireframeFallback = false,
  } = {}) {
    const reading = await this.runner.readScreen({ udid, full: true });
    if (!runnerSucceeded(reading)) {
      return {
        state: 'failed',
        error: runnerError(reading, 'read_failed', 'Failed to read screen'),
      };
    }

    let rawShotPath = null;
    let shouldDeleteRaw = false;
    let visionBackend = 'none';
    let visionError;
    let visionDetections = [];
    let renderedImagePath = null;
    let renderMeta = null;

    if (som || ocr || icons) {
      rawShotPath = join(this.outputDir, `raw-${randomUUID()}.png`);
      shouldDeleteRaw = true;
      const shot = typeof this.runner.screenshot === 'function'
        ? await this.runner.screenshot({ udid, outputPath: rawShotPath })
        : { ok: false };

      if (!runnerSucceeded(shot)) {
        rawShotPath = null;
        shouldDeleteRaw = false;
        if (!allowWireframeFallback && !som) {
          return {
            state: 'failed',
            error: shot?.error || { code: 'screenshot_failed', message: 'Failed to capture screenshot' },
          };
        }
      }

      if ((ocr || icons) && rawShotPath) {
        try {
          const vis = await this.detectVision({
            imagePath: rawShotPath,
            screen: reading.screen || { width: reading.width || 390, height: reading.height || 844 },
            mode: visionMode,
            ocr,
            icons,
          });
          visionBackend = vis.backend || 'none';
          visionDetections = vis.detections || [];
        } catch (err) {
          visionError = { code: err.code || 'vision_failed', message: err.message };
        }
      }
    }

    const observation = buildSomMarks({
      reading,
      visionDetections,
      includeStaticText,
      maxMarks,
    });

    if (som && (rawShotPath || allowWireframeFallback)) {
      renderedImagePath = outputPath || join(this.outputDir, `som-${randomUUID()}.png`);
      renderMeta = await this.renderImage({
        inputPng: rawShotPath,
        outputPng: renderedImagePath,
        screen: observation.screen,
        marks: observation.marks,
        wireframe: !rawShotPath,
      });
    }

    if (shouldDeleteRaw && rawShotPath) {
      try {
        unlinkSync(rawShotPath);
      } catch {
        // Ignore temp cleanup failure.
      }
    }

    const saved = this.somStore.save({
      udid,
      observation,
      imagePath: renderedImagePath,
      ttlMs,
    });

    const answer = {
      snapshotId: saved.snapshotId,
      expiresAt: saved.expiresAt,
      screen: saved.screen,
      frontApp: saved.frontApp,
      imagePath: renderedImagePath,
      render: renderMeta,
      visionBackend,
      visionError,
      count: saved.count,
      guardedCount: saved.guardedCount,
      visionCount: saved.visionCount,
      marks: saved.marks,
    };

    if (includeImage && renderedImagePath) {
      answer.imageBase64 = readFileSync(renderedImagePath).toString('base64');
    }

    return { state: 'succeeded', path: 'som', answer };
  }

  async #observeAfter({ udid, som = true, ocr, icons, includeImage, settleMs }) {
    if (settleMs > 0) await sleep(settleMs);
    const obs = await this.observe({ udid, som, ocr, icons, includeImage, allowWireframeFallback: true });
    return obs.state === 'succeeded' ? obs.answer : null;
  }

  // A focus tap consumes the same mark and obeys the same guards as an ordinary tap.
  async #tapTarget({ udid, target, snapshotId, longMs, beforeInput = null, persistUnknown = true }) {
    const refused = pausedCall(this.pauseController, udid);
    if (refused) return refused;
    const writeErr = beforeInput ? beforeInput() : this.pauseController.writableFailure();
    if (writeErr) return { state: 'failed', path: 'pause', error: writeErr };
    const refusedAfter = pausedCall(this.pauseController, udid);
    if (refusedAfter) return refusedAfter;
    const resolved = this.somStore.resolveTarget({ udid, target, snapshotId });
    if (!resolved.ok) return snapshotFailure(resolved);
    const { mark } = resolved;
    if (mark.guarded) {
      return {
        state: 'needs_user_control', path: 'som',
        error: {
          code: 'guarded_action',
          message: `Refusing to tap guarded SoM target ${mark.ref} ("${mark.label || mark.badge}"). Hand over to the user.`,
          target: mark,
        },
      };
    }
    this.somStore.invalidate(udid);
    const tap = await this.runner.tapPoint({ udid, x: mark.center.x, y: mark.center.y, longMs });
    if (!runnerSucceeded(tap)) {
      const failure = inputFailure(tap, 'tap_failed', 'Tap failed');
      if (failure.error.outcome === 'unknown') {
        this.pauseController.pinUnknownOutcome(
          udid,
          'Tap could not be verified. Check the phone before resuming.',
          { preserveReason: failure.error.code === 'paused_for_human', persist: persistUnknown },
        );
      }
      failure.error.target = mark;
      return failure;
    }
    return { mark, tap };
  }

  async tap({
    udid = null, target, snapshotId = null, longMs = null, observeAfter = false, settleMs = 350,
    beforeInput = null, persistUnknown = true, ...view
  } = {}) {
    const result = await this.#tapTarget({ udid, target, snapshotId, longMs, beforeInput, persistUnknown });
    if (!result.tap) return result;
    const observation = observeAfter ? await this.#observeAfter({ udid, settleMs, ...view }) : null;
    return {
      state: 'succeeded', path: 'som',
      answer: { tapped: result.mark, screenChanged: result.tap.screen_changed === true, observation },
    };
  }

  async type({
    udid = null, target = null, snapshotId = null, text, clear = false, submit = false,
    observeAfter = false, settleMs = 300, beforeInput = null, persistUnknown = true, ...view
  } = {}) {
    let focused = null;
    let focusOutcome;
    if (target != null && target !== '') {
      const result = await this.#tapTarget({ udid, target, snapshotId, beforeInput, persistUnknown });
      if (!result.tap) return result;
      focused = result.mark;
      focusOutcome = outcomeOf(result.tap) || 'done';
      if (settleMs > 0) await sleep(Math.min(settleMs, 250));
    }

    const refused = pausedCall(this.pauseController, udid);
    if (refused) {
      if (!focused) return refused;
      return { ...refused, path: 'som', answer: { focused, focusOutcome, typed: null } };
    }
    const writeErr = beforeInput ? beforeInput() : this.pauseController.writableFailure();
    if (writeErr) {
      const fail = { state: 'failed', path: 'pause', error: writeErr };
      if (!focused) return fail;
      return { ...fail, path: 'som', answer: { focused, focusOutcome, typed: null } };
    }
    const refusedAfter = pausedCall(this.pauseController, udid);
    if (refusedAfter) {
      if (!focused) return refusedAfter;
      return { ...refusedAfter, path: 'som', answer: { focused, focusOutcome, typed: null } };
    }
    if (!focused) this.somStore.invalidate(udid);
    const res = await this.runner.typeText({ udid, text, clear, submit });
    const unverified = outcomeOf(res) === 'unknown' ||
      (res?.ok && (res.verified === false || res.value === null || res.warning));
    if (unverified) {
      const isPaused = res?.error?.code === 'paused_for_human' || res?.reason?.code === 'paused_for_human';
      this.pauseController.pinUnknownOutcome(
        udid,
        'Typing could not be verified. Check the phone before resuming.',
        { preserveReason: isPaused, persist: persistUnknown },
      );
    }
    if (!res?.ok) return inputFailure(res, 'type_failed', 'Typing failed');
    if (unverified) {
      const message = res.warning?.message || 'Typing was not verified. Check the field before sending more input.';
      return {
        state: 'needs_user_control', path: 'som',
        answer: { focused, typed: null, verified: false, warning: res.warning ?? null },
        error: { code: 'type_not_verified', message, outcome: 'unknown' },
      };
    }
    const observation = observeAfter ? await this.#observeAfter({ udid, settleMs, ...view }) : null;
    return {
      state: 'succeeded', path: 'som',
      answer: { focused, typed: text, valueChanged: res.value_changed === true, observation },
    };
  }

  async scroll({
    udid = null, direction = 'down', observeAfter = true, settleMs = 300, requireSnapshot = false,
    beforeInput = null, persistUnknown = true, ...view
  } = {}) {
    const refused = pausedCall(this.pauseController, udid);
    if (refused) return refused;
    const writeErr = beforeInput ? beforeInput() : this.pauseController.writableFailure();
    if (writeErr) return { state: 'failed', path: 'pause', error: writeErr };
    const refusedAfter = pausedCall(this.pauseController, udid);
    if (refusedAfter) return refusedAfter;
    if (requireSnapshot) {
      const resolved = this.somStore.resolveSnapshot(udid);
      if (!resolved.ok) return snapshotFailure(resolved);
    }
    this.somStore.invalidate(udid);
    const res = await this.runner.scroll({ udid, direction });
    if (!runnerSucceeded(res)) {
      const failure = inputFailure(res, 'scroll_failed', 'Scroll failed');
      if (failure.error.outcome === 'unknown') {
        this.pauseController.pinUnknownOutcome(
          udid,
          'Scroll could not be verified. Check the phone before resuming.',
          { preserveReason: failure.error.code === 'paused_for_human', persist: persistUnknown },
        );
      }
      return failure;
    }

    const observation = observeAfter ? await this.#observeAfter({ udid, settleMs, ...view }) : null;
    return {
      state: 'succeeded', path: 'som',
      answer: { direction: direction === 'up' ? 'up' : 'down', screenChanged: res.screen_changed === true, observation },
    };
  }

  async waitAuth({
    udid = null,
    timeoutMs = LIMITS.defaultWaitMs,
    pollIntervalMs = 1500,
    som = true,
    ocr = false,
    icons = false,
    includeImage = false,
  } = {}) {
    const deadline = Date.now() + Math.max(500, Math.min(LIMITS.maxWaitMs, Number(timeoutMs) || LIMITS.defaultWaitMs));
    const started = Date.now();

    while (Date.now() <= deadline) {
      const reading = await this.runner.readScreen({ udid, full: true });
      if (runnerSucceeded(reading) && !looksLikeAuthGate(reading)) {
        const obs = await this.observe({ udid, som, ocr, icons, includeImage, allowWireframeFallback: true });
        return {
          state: 'succeeded',
          path: 'som',
          answer: {
            unlocked: true,
            waitedMs: Date.now() - started,
            observation: obs.state === 'succeeded' ? obs.answer : null,
          },
        };
      }
      if (Date.now() + pollIntervalMs > deadline) break;
      await sleep(pollIntervalMs);
    }

    return {
      state: 'needs_user_control',
      path: 'som',
      error: {
        code: 'auth_timeout',
        message: 'Timed out waiting for Face ID / passcode / 2FA authentication on the iPhone.',
        hint: 'Complete authentication on the iPhone, then retry.',
      },
    };
  }
}
