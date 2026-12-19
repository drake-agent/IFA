import { mkdirSync, readFileSync, unlinkSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { randomUUID } from 'node:crypto';
import { buildSomMarks, SomStore } from './som.mjs';
import { renderSomImage } from './som-render.mjs';
import { detectVisionElements } from './som-vision.mjs';
import { LIMITS } from './settings.mjs';

const AUTH_SCREEN_RE = /(face\s*id|touch\s*id|얼굴이\s*인식되지|암호\s*입력|비밀번호\s*입력|잠금\s*해제|인증\s*필요|passcode|unlock\s+iphone|localauthentication)/i;

function defaultOutputDir() {
  const dir = join(tmpdir(), 'ifa-som-shots');
  mkdirSync(dir, { recursive: true, mode: 0o700 });
  return dir;
}

function sleep(ms) {
  return new Promise((r) => setTimeout(r, ms));
}

/** The runner reports `outcome` beside `error`; SoM results carry it inside `error`, where Fleet reads it. */
function runnerError(res, fallback) {
  const error = res?.error || fallback;
  return res?.outcome ? { ...error, outcome: res.outcome } : error;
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
    if (!reading || !reading.ok) {
      return {
        state: 'failed',
        error: reading?.error || { code: 'read_failed', message: 'Failed to read screen' },
      };
    }

    let rawShotPath = null;
    let shouldDeleteRaw = false;
    let visionBackend = 'none';
    let visionDetections = [];
    let renderedImagePath = null;
    let renderMeta = null;

    if (som || ocr || icons) {
      rawShotPath = join(this.outputDir, `raw-${randomUUID()}.png`);
      shouldDeleteRaw = true;
      const shot = typeof this.runner.screenshot === 'function'
        ? await this.runner.screenshot({ udid, outputPath: rawShotPath })
        : { ok: false };

      if (!shot || !shot.ok) {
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
          visionBackend = `error:${err.message}`;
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

  async tap({
    udid = null,
    target,
    snapshotId = null,
    longMs = null,
    observeAfter = false,
    som = true,
    ocr = false,
    icons = false,
    includeImage = false,
    settleMs = 350,
  } = {}) {
    const pauseCheck = this.pauseController.assertNotPaused(udid);
    if (!pauseCheck.ok) {
      return {
        state: 'needs_user_control',
        path: 'som',
        error: { code: pauseCheck.code, message: pauseCheck.message, pause: pauseCheck.pause },
      };
    }

    const resolved = this.somStore.resolveTarget({ udid, target, snapshotId });
    if (!resolved.ok) {
      return {
        state: 'failed',
        statusOverride: resolved.status,
        path: 'som',
        error: { code: resolved.code, message: resolved.message },
      };
    }

    const { mark } = resolved;
    if (mark.guarded) {
      return {
        state: 'needs_user_control',
        path: 'som',
        error: {
          code: 'guarded_action',
          message: `Refusing to tap guarded SoM target ${mark.ref} ("${mark.label || mark.badge}"). Hand over to the user.`,
          target: mark,
        },
      };
    }

    this.somStore.invalidate(udid);
    const tapResult = await this.runner.tapPoint({
      udid,
      x: mark.center.x,
      y: mark.center.y,
      longMs,
    });

    if (!tapResult || !tapResult.ok) {
      const code = tapResult?.error?.code || 'tap_failed';
      return {
        state: code === 'guarded_action' ? 'needs_user_control' : 'failed',
        path: 'som',
        error: {
          code,
          message: tapResult?.error?.message || 'Tap failed',
          ...(tapResult?.outcome ? { outcome: tapResult.outcome } : {}),
          target: mark,
        },
      };
    }

    let observation = null;
    if (observeAfter) {
      if (settleMs > 0) await sleep(settleMs);
      const obs = await this.observe({ udid, som, ocr, icons, includeImage, allowWireframeFallback: true });
      if (obs.state === 'succeeded') observation = obs.answer;
    }

    return {
      state: 'succeeded',
      path: 'som',
      answer: {
        tapped: mark,
        screenChanged: tapResult.screen_changed === true,
        observation,
      },
    };
  }

  async type({
    udid = null,
    target = null,
    snapshotId = null,
    text,
    clear = false,
    submit = false,
    observeAfter = false,
    som = true,
    ocr = false,
    icons = false,
    includeImage = false,
    settleMs = 300,
  } = {}) {
    const pauseCheck = this.pauseController.assertNotPaused(udid);
    if (!pauseCheck.ok) {
      return {
        state: 'needs_user_control',
        path: 'som',
        error: { code: pauseCheck.code, message: pauseCheck.message, pause: pauseCheck.pause },
      };
    }

    let focusedMark = null;
    if (target !== null && target !== undefined && target !== '') {
      const resolved = this.somStore.resolveTarget({ udid, target, snapshotId });
      if (!resolved.ok) {
        return {
          state: 'failed',
          statusOverride: resolved.status,
          path: 'som',
          error: { code: resolved.code, message: resolved.message },
        };
      }
      if (resolved.mark.guarded) {
        return {
          state: 'needs_user_control',
          path: 'som',
          error: {
            code: 'guarded_action',
            message: `Refusing to focus guarded target ${resolved.mark.ref}.`,
            target: resolved.mark,
          },
        };
      }
      focusedMark = resolved.mark;
      this.somStore.invalidate(udid);
      const tapRes = await this.runner.tapPoint({ udid, x: focusedMark.center.x, y: focusedMark.center.y });
      if (!tapRes || !tapRes.ok) {
        return {
          state: tapRes?.error?.code === 'guarded_action' ? 'needs_user_control' : 'failed',
          path: 'som',
          error: runnerError(tapRes, { code: 'tap_failed', message: 'Failed to focus input target' }),
        };
      }
      if (settleMs > 0) await sleep(Math.min(settleMs, 250));
    } else {
      this.somStore.invalidate(udid);
    }

    const typeRes = await this.runner.typeText({ udid, text, clear, submit });
    if (!typeRes || !typeRes.ok) {
      const code = typeRes?.error?.code || 'type_failed';
      return {
        state: code === 'guarded_action' ? 'needs_user_control' : 'failed',
        path: 'som',
        error: runnerError(typeRes, { code, message: 'Typing failed' }),
      };
    }

    let observation = null;
    if (observeAfter) {
      if (settleMs > 0) await sleep(settleMs);
      const obs = await this.observe({ udid, som, ocr, icons, includeImage, allowWireframeFallback: true });
      if (obs.state === 'succeeded') observation = obs.answer;
    }

    return {
      state: 'succeeded',
      path: 'som',
      answer: {
        focused: focusedMark,
        typed: text,
        valueChanged: typeRes.value_changed === true,
        observation,
      },
    };
  }

  async scroll({
    udid = null,
    direction = 'down',
    observeAfter = true,
    som = true,
    ocr = false,
    icons = false,
    includeImage = false,
    settleMs = 300,
  } = {}) {
    const pauseCheck = this.pauseController.assertNotPaused(udid);
    if (!pauseCheck.ok) {
      return {
        state: 'needs_user_control',
        path: 'som',
        error: { code: pauseCheck.code, message: pauseCheck.message, pause: pauseCheck.pause },
      };
    }

    this.somStore.invalidate(udid);
    const res = await this.runner.scroll({ udid, direction });
    if (!res || !res.ok) {
      const code = res?.error?.code || 'scroll_failed';
      return {
        state: code === 'guarded_action' ? 'needs_user_control' : 'failed',
        path: 'som',
        error: runnerError(res, { code, message: 'Scroll failed' }),
      };
    }

    let observation = null;
    if (observeAfter) {
      if (settleMs > 0) await sleep(settleMs);
      const obs = await this.observe({ udid, som, ocr, icons, includeImage, allowWireframeFallback: true });
      if (obs.state === 'succeeded') observation = obs.answer;
    }

    return {
      state: 'succeeded',
      path: 'som',
      answer: {
        direction: direction === 'up' ? 'up' : 'down',
        screenChanged: res.screen_changed === true,
        observation,
      },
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
      if (reading && reading.ok && !looksLikeAuthGate(reading)) {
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
