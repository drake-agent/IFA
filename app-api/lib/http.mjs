import http from 'node:http';
import { CallQueue } from './queue.mjs';
import { ConfirmationStore } from './confirmations.mjs';
import { createIfaRunner, validateUdid } from './ifa-runner.mjs';
import { PauseController } from './pause.mjs';
import { SomController } from './som-controller.mjs';
import { FleetManager } from './fleet.mjs';
import {
  checkReadOnlyInstruction,
  createCommandFallback,
  validateAnswerAgainstShape,
  validateAnswerShapeSchema,
} from './fallback.mjs';

const SUPPORTED_APPS = new Set(['coupang', 'toss', 'kakao']);
const MAX_BODY_BYTES = 64 * 1024;
const DEFAULT_KAKAO_BUNDLE = 'com.iwilab.KakaoTalk';

function sendJson(res, status, body) {
  const payload = JSON.stringify(body);
  res.writeHead(status, {
    'content-type': 'application/json; charset=utf-8',
    'content-length': Buffer.byteLength(payload),
  });
  res.end(payload);
}

async function readJsonBody(req) {
  return new Promise((resolve, reject) => {
    const chunks = [];
    let size = 0;
    let tooLarge = false;

    req.on('data', (chunk) => {
      size += chunk.length;
      if (size > MAX_BODY_BYTES) {
        tooLarge = true;
        return;
      }
      if (!tooLarge) chunks.push(chunk);
    });

    req.on('end', () => {
      if (tooLarge) {
        reject(Object.assign(new Error('Request body exceeds 64 KB'), { status: 413, code: 'payload_too_large' }));
        return;
      }
      const raw = Buffer.concat(chunks).toString('utf8').trim();
      if (!raw) {
        resolve({});
        return;
      }
      try {
        const parsed = JSON.parse(raw);
        if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
          reject(Object.assign(new Error('Request body must be a JSON object'), { status: 400, code: 'invalid_request' }));
          return;
        }
        resolve(parsed);
      } catch (e) {
        reject(Object.assign(new Error(`Invalid JSON body: ${e.message}`), { status: 400, code: 'invalid_request' }));
      }
    });
    req.on('error', reject);
  });
}

function classifyIfaFailure(result) {
  // Script-internal action refusals put `guarded_action` under `result.reason.code`
  // while `result.error.code` is `script_failed`.
  const causeCode = result?.reason?.code || result?.error?.code || 'recipe_failed';
  if (causeCode === 'guarded_action') {
    return { state: 'needs_user_control', code: 'guarded_action' };
  }
  return { state: 'failed', code: causeCode };
}

/**
 * Create the PhoneUse-style HTTP App API server backed by `ifa`.
 */
export function createAppApiServer(options = {}) {
  const runner = options.runner || createIfaRunner(options.ifa);
  const queue = options.queue || new CallQueue();
  const confirmations = options.confirmations || new ConfirmationStore(options.confirmationsOptions);
  const pauseController = options.pauseController || new PauseController();
  const somController =
    options.somController ||
    new SomController({
      runner,
      pauseController,
      ...(options.somOptions || {}),
    });
  const aiFallback = options.aiFallback !== undefined ? options.aiFallback : createCommandFallback();
  const defaultVisionHandler =
    typeof aiFallback === 'function'
      ? async ({ udid, step, error, observation }) => {
          const fb = await aiFallback({
            app: 'fleet',
            action: 'vision_recover',
            udid,
            instruction:
              step.visionInstruction ||
              `Recover from screen failure (${error.code}: ${error.message}) so step "${step.id}" can proceed.`,
            observation,
            readOnly: false,
          });
          return fb && fb.ok ? { ok: true, retryStep: fb.retryStep !== false, output: fb.answer } : { ok: false, message: fb?.error?.message };
        }
      : null;
  const fleet =
    options.fleet ||
    new FleetManager({
      runner,
      callQueue: queue,
      pauseController,
      somController,
      visionHandler: defaultVisionHandler,
      ...(options.fleetOptions || {}),
    });
  const apiToken = options.apiToken !== undefined ? options.apiToken : process.env.APP_API_TOKEN || null;
  // Separate human-approval secret for /confirm so an agent holding only APP_API_TOKEN cannot self-approve sends.
  const confirmToken =
    options.confirmToken !== undefined ? options.confirmToken : process.env.APP_API_CONFIRM_TOKEN || null;

  function checkAuth(req, res) {
    if (!apiToken) return true;
    const header = req.headers.authorization || '';
    if (header === `Bearer ${apiToken}`) return true;
    sendJson(res, 401, {
      error: { code: 'unauthorized', message: 'Missing or invalid Bearer token' },
    });
    return false;
  }

  function checkConfirmAuth(req, res) {
    if (!confirmToken) return true;
    const confirmHeader = req.headers['x-confirm-token'] || '';
    const authHeader = req.headers.authorization || '';
    if (confirmHeader === confirmToken || authHeader === `Bearer ${confirmToken}`) return true;
    sendJson(res, 403, {
      error: {
        code: 'confirm_token_required',
        message: 'Confirming a KakaoTalk send requires the separate X-Confirm-Token human approval secret.',
      },
    });
    return false;
  }

  async function runRecipeWithFallback({
    app,
    action,
    recipe,
    args,
    udid,
    fallbackPayload = null,
    allowFallback = true,
  }) {
    const res = await runner.runRecipe(recipe, args, { udid });
    if (res.ok) {
      return {
        state: 'succeeded',
        path: 'recipe',
        answer: res.outputs ?? {},
      };
    }

    const classified = classifyIfaFailure(res);
    // For read-only recipes, `launch()` counts as an input so `script_failed` carries
    // `outcome: "unknown"`; falling back to a read-only AI observer is still safe unless
    // the money guard tripped or no phone is available. Mutating routes set `allowFallback: false`.
    const canFallback =
      allowFallback &&
      typeof aiFallback === 'function' &&
      classified.code !== 'guarded_action' &&
      classified.code !== 'no_device' &&
      classified.code !== 'multiple_devices' &&
      classified.code !== 'tunnel_failed';

    if (canFallback) {
      const fb = await aiFallback({
        app,
        action,
        udid,
        readOnly: true,
        params: fallbackPayload,
        recipeError: res.error,
        recipeReason: res.reason || null,
        screenSummary: res.screen_summary || null,
      });
      if (fb && fb.ok) {
        return {
          state: 'succeeded',
          path: 'ai',
          answer: fb.answer,
        };
      }
      return {
        state: fb?.needsUserControl ? 'needs_user_control' : 'failed',
        path: 'ai',
        error: fb?.error || res.error,
      };
    }

    return {
      state: classified.state,
      path: 'recipe',
      error: {
        code: classified.code,
        message: res.error?.message || 'Recipe execution failed',
        ...(res.error?.hint ? { hint: res.error.hint } : {}),
        ...(res.outcome ? { outcome: res.outcome } : {}),
        ...(res.reason ? { reason: res.reason } : {}),
        ...(res.screen_summary ? { screenSummary: res.screen_summary } : {}),
      },
    };
  }

  async function cancelConfirmationAndClearDraft(confirmationId, { clearInput = true, waitMs = 15_000 } = {}) {
    const before = confirmations.get(confirmationId);
    const cancelled = confirmations.cancel(confirmationId);
    if (!cancelled.ok) {
      return { ok: false, status: cancelled.status, body: { error: { code: cancelled.code, message: cancelled.message } } };
    }
    let clearResult = null;
    if (!cancelled.alreadyCancelled && before && before.stage === 'draft' && clearInput) {
      clearResult = await queue.enqueue(
        { app: 'kakao', action: 'send_cancel', udid: before.udid, waitMs },
        () =>
          runRecipeWithFallback({
            app: 'kakao',
            action: 'send_cancel',
            recipe: 'kakao-send-cancel',
            udid: before.udid,
            allowFallback: false,
            args: {
              room: before.room,
              message: before.message,
              app: before.appBundle,
              clearInput: true,
            },
          }),
      );
    }
    return { ok: true, status: 200, body: { confirmation: cancelled.item, clearResult } };
  }

  function respondCall(res, call) {
    const status =
      call.state === 'running' || call.state === 'queued'
        ? 202
        : call.state === 'needs_confirmation'
          ? 202
          : call.state === 'needs_user_control'
            ? 409
            : call.state === 'failed'
              ? 502
              : 200;
    sendJson(res, status, call);
  }

  const server = http.createServer(async (req, res) => {
    try {
      const url = new URL(req.url || '/', 'http://localhost');
      const pathname = url.pathname.replace(/\/+$/, '') || '/';
      const method = (req.method || 'GET').toUpperCase();

      if (method === 'GET' && pathname === '/health') {
        sendJson(res, 200, { ok: true, service: 'ifa-app-api', apps: Array.from(SUPPORTED_APPS) });
        return;
      }

      if (!checkAuth(req, res)) return;

      if (method === 'GET' && pathname === '/v1/apps') {
        sendJson(res, 200, {
          apps: {
            coupang: {
              readOnly: true,
              endpoints: [
                'POST /v1/apps/coupang/search',
                'POST /v1/apps/coupang/product-details',
                'POST /v1/apps/coupang/orders',
                'POST /v1/apps/coupang/ask',
              ],
            },
            toss: {
              readOnly: true,
              endpoints: [
                'POST /v1/apps/toss/accounts',
                'POST /v1/apps/toss/transactions',
                'POST /v1/apps/toss/ask',
              ],
            },
            kakao: {
              readOnly: false,
              sendPolicy: 'two_step_confirmation_required',
              separateConfirmTokenEnabled: Boolean(confirmToken),
              endpoints: [
                'POST /v1/apps/kakao/chats',
                'POST /v1/apps/kakao/read',
                'POST /v1/apps/kakao/send',
                'GET /v1/apps/kakao/confirmations',
                'GET /v1/apps/kakao/confirmations/:confirmationId',
                'POST /v1/apps/kakao/confirmations/:confirmationId/confirm',
                'POST /v1/apps/kakao/confirmations/:confirmationId/cancel',
                'POST /v1/apps/kakao/ask',
              ],
            },
          },
          callsEndpoint: 'GET /v1/apps/calls/:callId',
          somEndpoints: [
            'POST /v1/som/observe',
            'POST /v1/som/tap',
            'POST /v1/som/type',
            'POST /v1/som/scroll',
            'POST /v1/som/wait-auth',
            'GET /v1/devices/:udid/control',
            'POST /v1/devices/:udid/pause',
            'POST /v1/devices/:udid/resume',
          ],
          fleetEndpoints: [
            'GET /v1/fleet/status',
            'POST /v1/fleet/devices/sync',
            'POST /v1/fleet/devices',
            'GET /v1/fleet/devices/:id/logs',
            'POST /v1/fleet/devices/:id/pause',
            'POST /v1/fleet/devices/:id/resume',
            'POST /v1/fleet/jobs',
            'GET /v1/fleet/jobs',
            'GET /v1/fleet/jobs/:jobId',
            'POST /v1/fleet/canary',
            'POST /v1/fleet/rollout',
            'POST /v1/fleet/experiment',
          ],
        });
        return;
      }

      // ---- Multi-iPhone Fleet (Phone Farm) Endpoints ----
      if (method === 'GET' && pathname === '/v1/fleet/status') {
        sendJson(res, 200, fleet.getStatus());
        return;
      }

      if (method === 'POST' && pathname === '/v1/fleet/devices/sync') {
        const synced = await fleet.syncDevices();
        sendJson(res, synced.ok ? 200 : 502, synced);
        return;
      }

      if (method === 'POST' && pathname === '/v1/fleet/devices') {
        const body = await readJsonBody(req);
        const rec = fleet.registerDevice({
          udid: body.udid,
          alias: body.alias,
          tags: body.tags,
          network: body.network ?? null,
          ready: body.ready,
          connection: body.connection,
          model: body.model,
          iosVersion: body.iosVersion,
        });
        sendJson(res, 200, { ok: true, device: rec });
        return;
      }

      const fleetLogsMatch = pathname.match(/^\/v1\/fleet\/devices\/([^/]+)\/logs$/);
      if (method === 'GET' && fleetLogsMatch) {
        const ref = decodeURIComponent(fleetLogsMatch[1]);
        const limit = Number(url.searchParams.get('limit') || 100);
        const logs = fleet.readDeviceLogs(ref, { limit });
        sendJson(res, 200, { ok: true, ...logs });
        return;
      }

      const fleetPauseMatch = pathname.match(/^\/v1\/fleet\/devices\/([^/]+)\/(pause|resume)$/);
      if (method === 'POST' && fleetPauseMatch) {
        const ref = decodeURIComponent(fleetPauseMatch[1]);
        const action = fleetPauseMatch[2];
        const body = await readJsonBody(req);
        if (action === 'pause') {
          const st = fleet.pauseDevice(ref, { reason: body.reason });
          sendJson(res, 200, { ok: true, ...st });
          return;
        }
        const st = fleet.resumeDevice(ref, {
          action: body.action || 'retry',
          confirmUnknown: body.confirmUnknown === true,
        });
        sendJson(res, 200, { ok: true, ...st });
        return;
      }

      if (method === 'GET' && pathname === '/v1/fleet/jobs') {
        const udidParam = url.searchParams.get('udid');
        const limit = Number(url.searchParams.get('limit') || 50);
        const jobs = fleet.listJobs({ udid: udidParam, limit });
        sendJson(res, 200, { ok: true, count: jobs.length, jobs });
        return;
      }

      const fleetJobMatch = pathname.match(/^\/v1\/fleet\/jobs\/([^/]+)$/);
      if (method === 'GET' && fleetJobMatch) {
        const job = fleet.getJob(fleetJobMatch[1]);
        if (!job) {
          sendJson(res, 404, { error: { code: 'job_not_found', message: `Unknown jobId: ${fleetJobMatch[1]}` } });
          return;
        }
        sendJson(res, 200, { ok: true, job });
        return;
      }

      if (method === 'POST' && pathname === '/v1/fleet/jobs') {
        const body = await readJsonBody(req);
        const workflow = body.workflow || body;
        const job = fleet.enqueue({
          device: body.device || body.udid || 'any_free',
          tag: body.tag || null,
          workflow,
          metadata: body.metadata || null,
        });
        const waitMs = Number(body.waitMs ?? 0);
        const finalJob = waitMs > 0 ? await fleet.waitForJob(job.jobId, { timeoutMs: Math.min(120_000, waitMs) }) : job;
        const status = finalJob.state === 'done' ? 200 : finalJob.state === 'paused_stuck' ? 409 : finalJob.state === 'failed' ? 502 : 202;
        sendJson(res, status, { ok: finalJob.state === 'done' || finalJob.state === 'queued' || finalJob.state === 'running', job: finalJob });
        return;
      }

      if (method === 'POST' && pathname === '/v1/fleet/canary') {
        const body = await readJsonBody(req);
        if (!body.device && !body.udid) {
          sendJson(res, 400, { error: { code: 'invalid_request', message: '`device` (alias or udid) is required for canary' } });
          return;
        }
        const out = await fleet.runCanary({
          device: body.device || body.udid,
          workflow: body.workflow || body,
          runDoctor: body.runDoctor !== false,
          requireVerify: body.requireVerify === true,
          timeoutMs: body.timeoutMs ?? 120_000,
        });
        sendJson(res, out.ok ? 200 : 409, out);
        return;
      }

      if (method === 'POST' && pathname === '/v1/fleet/rollout') {
        const body = await readJsonBody(req);
        const out = fleet.rollout({
          canaryId: body.canaryId,
          workflow: body.workflow || body,
          devices: body.devices || null,
          tag: body.tag || null,
          skipCanaryDevice: body.skipCanaryDevice === true,
        });
        sendJson(res, 202, out);
        return;
      }

      if (method === 'POST' && pathname === '/v1/fleet/experiment') {
        const body = await readJsonBody(req);
        if (!body.device && !body.udid) {
          sendJson(res, 400, { error: { code: 'invalid_request', message: '`device` is required for experiment' } });
          return;
        }
        const out = await fleet.runExperiment({
          device: body.device || body.udid,
          workflow: body.workflow,
          changes: Array.isArray(body.changes) ? body.changes : [],
          stopOnFail: body.stopOnFail !== false,
          timeoutMs: body.timeoutMs ?? 120_000,
        });
        sendJson(res, out.ok ? 200 : 409, out);
        return;
      }

      if (method === 'GET' && pathname === '/v1/devices') {
        const devices = await runner.listDevices();
        sendJson(res, devices.ok ? 200 : 502, devices);
        return;
      }

      // ---- Human Takeover: Pause / Resume / Status ----
      const devControlMatch = pathname.match(/^\/v1\/devices\/([^/]+)\/(control|pause|resume)$/);
      if (devControlMatch) {
        const rawUdid = devControlMatch[1];
        const action = devControlMatch[2];
        const udid = rawUdid === 'default' ? null : validateUdid(rawUdid);
        if (method === 'GET' && action === 'control') {
          sendJson(res, 200, pauseController.status(udid));
          return;
        }
        if (method === 'POST' && action === 'pause') {
          const body = await readJsonBody(req);
          sendJson(res, 200, pauseController.pause(udid, { reason: body.reason }));
          return;
        }
        if (method === 'POST' && action === 'resume') {
          const body = await readJsonBody(req);
          const fleetResumed = fleet.handleExternalResume(udid, {
            action: body.action || 'retry',
            confirmUnknown: body.confirmUnknown === true,
          });
          sendJson(res, 200, fleetResumed || pauseController.resume(udid));
          return;
        }
      }

      // ---- Set-of-Mark (SoM) Observe / Act / Wait-Auth ----
      if (method === 'POST' && pathname === '/v1/som/observe') {
        const body = await readJsonBody(req);
        const udid = validateUdid(body.udid);
        const call = await queue.enqueue(
          { app: 'som', action: 'observe', udid, waitMs: body.waitMs },
          () =>
            somController.observe({
              udid,
              som: body.som !== false,
              ocr: body.ocr === true,
              icons: body.icons === true,
              visionMode: body.visionMode || 'auto',
              includeImage: body.includeImage === true,
              includeStaticText: body.includeStaticText !== false,
              maxMarks: body.maxMarks,
              ttlMs: body.ttlMs,
              allowWireframeFallback: body.allowWireframeFallback === true,
            }),
        );
        respondCall(res, call);
        return;
      }

      if (method === 'POST' && pathname === '/v1/som/tap') {
        const body = await readJsonBody(req);
        const udid = validateUdid(body.udid);
        if (body.target === undefined || body.target === null || body.target === '') {
          sendJson(res, 400, { error: { code: 'invalid_request', message: '`target` (e.g. "@e4" or "0004") is required' } });
          return;
        }
        let statusOverride = null;
        const call = await queue.enqueue(
          { app: 'som', action: 'tap', udid, waitMs: body.waitMs },
          async () => {
            const out = await somController.tap({
              udid,
              target: body.target,
              snapshotId: body.snapshotId || null,
              longMs: body.longMs,
              observeAfter: body.observeAfter === true,
              som: body.som !== false,
              ocr: body.ocr === true,
              icons: body.icons === true,
              includeImage: body.includeImage === true,
              settleMs: body.settleMs ?? 350,
            });
            statusOverride = out.statusOverride || null;
            return out;
          },
        );
        if (statusOverride) {
          sendJson(res, statusOverride, call);
        } else {
          respondCall(res, call);
        }
        return;
      }

      if (method === 'POST' && pathname === '/v1/som/type') {
        const body = await readJsonBody(req);
        const udid = validateUdid(body.udid);
        if (typeof body.text !== 'string') {
          sendJson(res, 400, { error: { code: 'invalid_request', message: '`text` must be a string' } });
          return;
        }
        let statusOverride = null;
        const call = await queue.enqueue(
          { app: 'som', action: 'type', udid, waitMs: body.waitMs },
          async () => {
            const out = await somController.type({
              udid,
              target: body.target ?? null,
              snapshotId: body.snapshotId || null,
              text: body.text,
              clear: body.clear === true,
              submit: body.submit === true,
              observeAfter: body.observeAfter === true,
              som: body.som !== false,
              ocr: body.ocr === true,
              includeImage: body.includeImage === true,
              settleMs: body.settleMs ?? 300,
            });
            statusOverride = out.statusOverride || null;
            return out;
          },
        );
        if (statusOverride) {
          sendJson(res, statusOverride, call);
        } else {
          respondCall(res, call);
        }
        return;
      }

      if (method === 'POST' && pathname === '/v1/som/scroll') {
        const body = await readJsonBody(req);
        const udid = validateUdid(body.udid);
        const call = await queue.enqueue(
          { app: 'som', action: 'scroll', udid, waitMs: body.waitMs },
          () =>
            somController.scroll({
              udid,
              direction: body.direction || 'down',
              observeAfter: body.observeAfter !== false,
              som: body.som !== false,
              ocr: body.ocr === true,
              includeImage: body.includeImage === true,
              settleMs: body.settleMs ?? 300,
            }),
        );
        respondCall(res, call);
        return;
      }

      if (method === 'POST' && pathname === '/v1/som/wait-auth') {
        const body = await readJsonBody(req);
        const udid = validateUdid(body.udid);
        const call = await queue.enqueue(
          { app: 'som', action: 'wait_auth', udid, waitMs: body.waitMs ?? 35_000 },
          () =>
            somController.waitAuth({
              udid,
              timeoutMs: body.timeoutMs ?? 30_000,
              pollIntervalMs: body.pollIntervalMs ?? 1500,
              som: body.som !== false,
              ocr: body.ocr === true,
              includeImage: body.includeImage === true,
            }),
        );
        respondCall(res, call);
        return;
      }

      const callMatch = pathname.match(/^\/v1\/apps\/calls\/([^/]+)$/);
      if (method === 'GET' && callMatch) {
        const call = queue.getCall(callMatch[1]);
        if (!call) {
          sendJson(res, 404, { error: { code: 'call_not_found', message: `Unknown callId: ${callMatch[1]}` } });
          return;
        }
        sendJson(res, 200, call);
        return;
      }

      // ---- Coupang ----
      if (method === 'POST' && pathname === '/v1/apps/coupang/search') {
        const body = await readJsonBody(req);
        const udid = validateUdid(body.udid);
        if (typeof body.query !== 'string' || !body.query.trim()) {
          sendJson(res, 400, { error: { code: 'invalid_request', message: '`query` is required' } });
          return;
        }
        const query = body.query.trim();
        const call = await queue.enqueue(
          { app: 'coupang', action: 'search', udid, waitMs: body.waitMs },
          () =>
            runRecipeWithFallback({
              app: 'coupang',
              action: 'search',
              recipe: 'coupang-search',
              udid,
              args: { query, limit: body.limit, maxScrolls: body.maxScrolls, app: body.app, restart: body.restart },
              fallbackPayload: { query, limit: body.limit ?? 10 },
            }),
        );
        respondCall(res, call);
        return;
      }

      if (method === 'POST' && pathname === '/v1/apps/coupang/product-details') {
        const body = await readJsonBody(req);
        const udid = validateUdid(body.udid);
        const call = await queue.enqueue(
          { app: 'coupang', action: 'product_details', udid, waitMs: body.waitMs },
          () =>
            runRecipeWithFallback({
              app: 'coupang',
              action: 'product_details',
              recipe: 'coupang-product',
              udid,
              args: {
                query: body.query,
                titleContains: body.titleContains,
                position: body.position,
                maxScrolls: body.maxScrolls,
                openResult: body.openResult,
                app: body.app,
                restart: body.restart,
              },
              fallbackPayload: { query: body.query, titleContains: body.titleContains, position: body.position },
            }),
        );
        respondCall(res, call);
        return;
      }

      if (method === 'POST' && pathname === '/v1/apps/coupang/orders') {
        const body = await readJsonBody(req);
        const udid = validateUdid(body.udid);
        const call = await queue.enqueue(
          { app: 'coupang', action: 'orders', udid, waitMs: body.waitMs },
          () =>
            runRecipeWithFallback({
              app: 'coupang',
              action: 'orders',
              recipe: 'coupang-orders',
              udid,
              args: { limit: body.limit, maxScrolls: body.maxScrolls, app: body.app, restart: body.restart },
              fallbackPayload: { limit: body.limit ?? 10 },
            }),
        );
        respondCall(res, call);
        return;
      }

      // ---- Toss (strictly read-only) ----
      if (method === 'POST' && pathname === '/v1/apps/toss/accounts') {
        const body = await readJsonBody(req);
        const udid = validateUdid(body.udid);
        const call = await queue.enqueue(
          { app: 'toss', action: 'accounts', udid, waitMs: body.waitMs },
          () =>
            runRecipeWithFallback({
              app: 'toss',
              action: 'accounts',
              recipe: 'toss-accounts',
              udid,
              args: {
                maxScrolls: body.maxScrolls,
                unlockTimeoutMs: body.unlockTimeoutMs,
                app: body.app,
                restart: body.restart,
              },
              fallbackPayload: { readOnly: true },
            }),
        );
        respondCall(res, call);
        return;
      }

      if (method === 'POST' && pathname === '/v1/apps/toss/transactions') {
        const body = await readJsonBody(req);
        const udid = validateUdid(body.udid);
        const call = await queue.enqueue(
          { app: 'toss', action: 'transactions', udid, waitMs: body.waitMs },
          () =>
            runRecipeWithFallback({
              app: 'toss',
              action: 'transactions',
              recipe: 'toss-transactions',
              udid,
              args: {
                account: body.account,
                limit: body.limit,
                maxScrolls: body.maxScrolls,
                unlockTimeoutMs: body.unlockTimeoutMs,
                app: body.app,
                restart: body.restart,
              },
              fallbackPayload: { account: body.account || '소비', limit: body.limit ?? 20 },
            }),
        );
        respondCall(res, call);
        return;
      }

      // ---- KakaoTalk (read + 2-step confirmed send) ----
      if (method === 'POST' && pathname === '/v1/apps/kakao/chats') {
        const body = await readJsonBody(req);
        const udid = validateUdid(body.udid);
        const call = await queue.enqueue(
          { app: 'kakao', action: 'chats', udid, waitMs: body.waitMs },
          () =>
            runRecipeWithFallback({
              app: 'kakao',
              action: 'chats',
              recipe: 'kakao-chats',
              udid,
              args: { limit: body.limit, maxScrolls: body.maxScrolls, app: body.app, restart: body.restart },
              fallbackPayload: { limit: body.limit ?? 15 },
            }),
        );
        respondCall(res, call);
        return;
      }

      if (method === 'POST' && pathname === '/v1/apps/kakao/read') {
        const body = await readJsonBody(req);
        const udid = validateUdid(body.udid);
        if (typeof body.room !== 'string' || !body.room.trim()) {
          sendJson(res, 400, { error: { code: 'invalid_request', message: '`room` is required' } });
          return;
        }
        const room = body.room.trim();
        const call = await queue.enqueue(
          { app: 'kakao', action: 'read', udid, waitMs: body.waitMs },
          () =>
            runRecipeWithFallback({
              app: 'kakao',
              action: 'read',
              recipe: 'kakao-read',
              udid,
              args: { room, limit: body.limit, app: body.app, restart: body.restart },
              fallbackPayload: { room, limit: body.limit ?? 20 },
            }),
        );
        respondCall(res, call);
        return;
      }

      // Step 1: Prepare KakaoTalk send -> ALWAYS returns `needs_confirmation` (never sends directly!).
      if (method === 'POST' && pathname === '/v1/apps/kakao/send') {
        const body = await readJsonBody(req);
        const udid = validateUdid(body.udid);
        const room = typeof body.room === 'string' ? body.room.trim() : '';
        const message = typeof body.message === 'string' ? body.message.trim() : '';
        if (!room || !message) {
          sendJson(res, 400, { error: { code: 'invalid_request', message: '`room` and `message` are required' } });
          return;
        }
        const appBundle = typeof body.app === 'string' && body.app.trim() ? body.app.trim() : DEFAULT_KAKAO_BUNDLE;
        const stage = ['preview_only', 'verify', 'draft'].includes(body.stage) ? body.stage : 'verify';

        if (stage === 'preview_only') {
          const pending = confirmations.createPending({
            udid,
            appBundle,
            room,
            message,
            stage,
            ttlMs: body.ttlMs,
            preview: {
              sendUiOpened: false,
              room,
              message,
              recentMessages: null,
              note: '보내기 기능을 열기 전 사용자 확인 단계입니다. 승인 시 채팅방을 확인하고 전송합니다.',
            },
          });
          sendJson(res, 202, {
            state: 'needs_confirmation',
            path: 'confirmation',
            confirmation: pending,
            next: {
              confirm: `POST /v1/apps/kakao/confirmations/${pending.confirmationId}/confirm`,
              cancel: `POST /v1/apps/kakao/confirmations/${pending.confirmationId}/cancel`,
            },
          });
          return;
        }

        const call = await queue.enqueue(
          { app: 'kakao', action: 'send_prepare', udid, waitMs: body.waitMs },
          async () => {
            const prepared = await runRecipeWithFallback({
              app: 'kakao',
              action: 'send_prepare',
              recipe: 'kakao-send-prepare',
              udid,
              allowFallback: false,
              args: {
                room,
                message,
                stage,
                overwriteDraft: body.overwriteDraft === true,
                contextLimit: body.contextLimit,
                app: appBundle,
                restart: body.restart,
              },
            });
            if (prepared.state !== 'succeeded') {
              return prepared;
            }
            const pending = confirmations.createPending({
              udid,
              appBundle,
              room,
              message,
              stage,
              ttlMs: body.ttlMs,
              preview: prepared.answer,
            });
            return {
              state: 'needs_confirmation',
              path: 'recipe',
              confirmation: pending,
              answer: {
                sent: false,
                confirmationId: pending.confirmationId,
                expiresAt: pending.expiresAt,
                preview: prepared.answer,
                confirmEndpoint: `/v1/apps/kakao/confirmations/${pending.confirmationId}/confirm`,
                cancelEndpoint: `/v1/apps/kakao/confirmations/${pending.confirmationId}/cancel`,
              },
            };
          },
        );
        respondCall(res, call);
        return;
      }

      if (method === 'GET' && pathname === '/v1/apps/kakao/confirmations') {
        const state = url.searchParams.get('state');
        sendJson(res, 200, { confirmations: confirmations.list({ state }) });
        return;
      }

      const cfmGetMatch = pathname.match(/^\/v1\/apps\/kakao\/confirmations\/([^/]+)$/);
      if (method === 'GET' && cfmGetMatch) {
        const item = confirmations.get(cfmGetMatch[1]);
        if (!item) {
          sendJson(res, 404, { error: { code: 'confirmation_not_found', message: `Unknown confirmationId: ${cfmGetMatch[1]}` } });
          return;
        }
        sendJson(res, 200, { confirmation: item });
        return;
      }

      // Step 2: Explicitly confirm & execute KakaoTalk send!
      const cfmConfirmMatch = pathname.match(/^\/v1\/apps\/kakao\/confirmations\/([^/]+)\/confirm$/);
      if (method === 'POST' && cfmConfirmMatch) {
        if (!checkConfirmAuth(req, res)) return;
        const confirmationId = cfmConfirmMatch[1];
        const body = await readJsonBody(req);

        if (body.approve === false) {
          const cancelled = await cancelConfirmationAndClearDraft(confirmationId, {
            clearInput: body.clearInput !== false,
            waitMs: body.waitMs ?? 15_000,
          });
          sendJson(res, cancelled.status, cancelled.body);
          return;
        }

        if (body.app !== undefined) {
          sendJson(res, 400, {
            error: {
              code: 'invalid_request',
              message: '`app` cannot be overridden during confirmation; it is locked at prepare time.',
            },
          });
          return;
        }

        const claimed = confirmations.claimForConfirm(confirmationId, {
          approve: body.approve,
          expectedRoom: body.expectedRoom,
          expectedMessage: body.expectedMessage,
        });
        if (!claimed.ok) {
          sendJson(res, claimed.status, { error: { code: claimed.code, message: claimed.message } });
          return;
        }

        const pending = claimed.item;
        const pauseCheck = pauseController.assertNotPaused(pending.udid);
        if (!pauseCheck.ok) {
          confirmations.markFailed(confirmationId, { code: pauseCheck.code, message: pauseCheck.message });
          sendJson(res, 409, {
            state: 'needs_user_control',
            error: { code: pauseCheck.code, message: pauseCheck.message, pause: pauseCheck.pause },
          });
          return;
        }
        const call = await queue.enqueue(
          { app: 'kakao', action: 'send_confirm', udid: pending.udid, waitMs: body.waitMs },
          async () => {
            const validNow = confirmations.checkValidBeforeSend(confirmationId);
            if (!validNow.ok) {
              return {
                state: 'failed',
                path: 'confirmation',
                confirmation: confirmations.get(confirmationId),
                error: { code: validNow.code, message: validNow.message },
              };
            }

            const executed = await runRecipeWithFallback({
              app: 'kakao',
              action: 'send_confirm',
              recipe: 'kakao-send-confirm',
              udid: pending.udid,
              allowFallback: false,
              args: {
                confirmed: true,
                room: pending.room,
                message: pending.message,
                app: pending.appBundle,
              },
            });
            if (executed.state === 'succeeded') {
              const updated = confirmations.markSent(confirmationId, executed.answer);
              return {
                state: 'succeeded',
                path: 'recipe',
                confirmation: updated,
                answer: executed.answer,
              };
            }
            const isUnknown = executed.error?.outcome === 'unknown';
            const updated = isUnknown
              ? confirmations.markUnknown(confirmationId, executed.error)
              : confirmations.markFailed(confirmationId, executed.error);
            return {
              ...executed,
              confirmation: updated,
            };
          },
        );
        respondCall(res, call);
        return;
      }

      // Step 2 (alt): Cancel pending KakaoTalk send (and clear drafted text if any).
      const cfmCancelMatch = pathname.match(/^\/v1\/apps\/kakao\/confirmations\/([^/]+)\/cancel$/);
      if (method === 'POST' && cfmCancelMatch) {
        const confirmationId = cfmCancelMatch[1];
        const body = await readJsonBody(req);
        const cancelled = await cancelConfirmationAndClearDraft(confirmationId, {
          clearInput: body.clearInput !== false,
          waitMs: body.waitMs ?? 15_000,
        });
        sendJson(res, cancelled.status, cancelled.body);
        return;
      }

      // ---- Open-ended read-only /ask (PhoneUse style) ----
      const askMatch = pathname.match(/^\/v1\/apps\/([^/]+)\/ask$/);
      if (method === 'POST' && askMatch) {
        const app = askMatch[1];
        if (!SUPPORTED_APPS.has(app)) {
          sendJson(res, 404, { error: { code: 'unknown_app', message: `Unsupported app: ${app}` } });
          return;
        }
        const body = await readJsonBody(req);
        const udid = validateUdid(body.udid);
        const check = checkReadOnlyInstruction(body.instruction);
        if (!check.ok) {
          sendJson(res, check.needsUserControl ? 409 : 400, {
            state: check.needsUserControl ? 'needs_user_control' : 'failed',
            error: { code: check.code, message: check.message },
          });
          return;
        }
        if (body.answerShape !== undefined) {
          const schemaErr = validateAnswerShapeSchema(body.answerShape);
          if (schemaErr) {
            sendJson(res, 400, { error: { code: 'invalid_request', message: schemaErr } });
            return;
          }
        }
        if (typeof aiFallback !== 'function') {
          sendJson(res, 501, {
            error: {
              code: 'ai_fallback_not_configured',
              message: 'Set APP_API_AI_FALLBACK_CMD (or inject aiFallback) to enable /ask AI-driven runs.',
            },
          });
          return;
        }

        const call = await queue.enqueue(
          { app, action: 'ask', udid, waitMs: body.waitMs },
          async () => {
            const fb = await aiFallback({
              app,
              action: 'ask',
              udid,
              instruction: body.instruction.trim(),
              answerShape: body.answerShape || null,
              readOnly: true,
            });
            if (!fb || !fb.ok) {
              return {
                state: fb?.needsUserControl ? 'needs_user_control' : 'failed',
                path: 'ai',
                error: fb?.error || { code: 'ai_fallback_failed', message: 'AI agent did not return an answer' },
              };
            }
            const answer = fb.answer;
            if (body.answerShape) {
              const validationErr = validateAnswerAgainstShape(answer, body.answerShape);
              if (validationErr) {
                return {
                  state: 'failed',
                  path: 'ai',
                  error: { code: 'answer_invalid', message: validationErr },
                };
              }
            }
            return { state: 'succeeded', path: 'ai', answer };
          },
        );
        respondCall(res, call);
        return;
      }

      sendJson(res, 404, { error: { code: 'not_found', message: `No route for ${method} ${pathname}` } });
    } catch (err) {
      const status = err.status || 500;
      sendJson(res, status, {
        error: { code: err.code || 'internal_error', message: err.message || 'Internal server error' },
      });
    }
  });

  server.on('close', () => fleet.close());

  return { server, queue, confirmations, pauseController, somController, runner, fleet };
}
