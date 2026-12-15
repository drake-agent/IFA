import { CallQueue } from './queue.mjs';
import { ConfirmationStore } from './confirmations.mjs';
import { createIfaRunner, validateUdid } from './ifa-runner.mjs';
import { PauseController } from './pause.mjs';
import { SomController } from './som-controller.mjs';
import { FleetManager } from './fleet.mjs';
import { env, LIMITS } from './settings.mjs';

const DEFAULT_KAKAO_BUNDLE = 'com.iwilab.KakaoTalk';

export const MCP_TOOLS = [
  {
    name: 'som_observe',
    description:
      'Capture the iPhone screen, fuse AX tree with optional OCR and textless-icon detection, and return numbered Set-of-Mark targets (@e1..@eN) plus an inline annotated PNG.',
    inputSchema: {
      type: 'object',
      properties: {
        udid: { type: 'string' },
        som: { type: 'boolean', description: 'Render annotated PNG overlay (default true).' },
        ocr: { type: 'boolean', description: 'Run OCR fusion (Apple Vision -> PaddleOCR -> Tesseract).' },
        icons: { type: 'boolean', description: 'Detect textless UI icons missing from AX tree.' },
        vision_mode: { type: 'string', enum: ['auto', 'apple-vision', 'paddleocr', 'rapidocr', 'tesseract', 'icons', 'none'] },
        include_image: { type: 'boolean', description: 'Attach annotated PNG inline (default true).' },
        max_marks: { type: 'integer', minimum: 1, maximum: 200 },
      },
      additionalProperties: false,
    },
  },
  {
    name: 'som_tap',
    description:
      'Tap a Set-of-Mark target (@e4 or 0004) from the active snapshot. Refuses guarded money targets and paused devices. Set observe_after=true for one-shot tap + fresh SoM screenshot.',
    inputSchema: {
      type: 'object',
      properties: {
        target: { type: 'string', description: 'Target reference like "@e4" or "0004".' },
        snapshot_id: { type: 'string' },
        observe_after: { type: 'boolean' },
        ocr: { type: 'boolean' },
        icons: { type: 'boolean' },
        include_image: { type: 'boolean' },
        long_ms: { type: 'integer' },
        udid: { type: 'string' },
      },
      required: ['target'],
      additionalProperties: false,
    },
  },
  {
    name: 'som_type',
    description: 'Optionally focus a SoM target (@eN) and type text. Defaults to submit=false.',
    inputSchema: {
      type: 'object',
      properties: {
        text: { type: 'string' },
        target: { type: 'string' },
        snapshot_id: { type: 'string' },
        clear: { type: 'boolean' },
        submit: { type: 'boolean' },
        observe_after: { type: 'boolean' },
        ocr: { type: 'boolean' },
        icons: { type: 'boolean' },
        include_image: { type: 'boolean' },
        udid: { type: 'string' },
      },
      required: ['text'],
      additionalProperties: false,
    },
  },
  {
    name: 'som_scroll',
    description: 'Scroll up or down and return a fresh Set-of-Mark observation.',
    inputSchema: {
      type: 'object',
      properties: {
        direction: { type: 'string', enum: ['up', 'down'] },
        observe_after: { type: 'boolean' },
        ocr: { type: 'boolean' },
        icons: { type: 'boolean' },
        include_image: { type: 'boolean' },
        udid: { type: 'string' },
      },
      required: ['direction'],
      additionalProperties: false,
    },
  },
  {
    name: 'som_wait_auth',
    description: 'Wait for Face ID / passcode / 2FA authentication to complete on the iPhone, then return a fresh SoM observation.',
    inputSchema: {
      type: 'object',
      properties: {
        timeout_ms: { type: 'integer', minimum: 500, maximum: LIMITS.maxWaitMs },
        ocr: { type: 'boolean' },
        icons: { type: 'boolean' },
        include_image: { type: 'boolean' },
        udid: { type: 'string' },
      },
      additionalProperties: false,
    },
  },
  {
    name: 'device_pause',
    description: 'Pause automation on the iPhone so a human can take over (Face ID, OTP, CAPTCHA, payments).',
    inputSchema: {
      type: 'object',
      properties: {
        reason: { type: 'string' },
        udid: { type: 'string' },
      },
      additionalProperties: false,
    },
  },
  {
    name: 'device_resume',
    description: 'Resume automation on the iPhone after human takeover completes.',
    inputSchema: {
      type: 'object',
      properties: { udid: { type: 'string' } },
      additionalProperties: false,
    },
  },
  {
    name: 'device_control_status',
    description: 'Check whether automation on the iPhone is currently paused for human control.',
    inputSchema: {
      type: 'object',
      properties: { udid: { type: 'string' } },
      additionalProperties: false,
    },
  },
  {
    name: 'coupang_search',
    description: 'Read-only: Search Coupang app and return structured product JSON.',
    inputSchema: {
      type: 'object',
      properties: {
        query: { type: 'string' },
        limit: { type: 'integer', minimum: 1, maximum: 30 },
        max_scrolls: { type: 'integer', minimum: 0, maximum: 8 },
        udid: { type: 'string' },
      },
      required: ['query'],
      additionalProperties: false,
    },
  },
  {
    name: 'coupang_product',
    description: 'Read-only: Open a Coupang product and return price, delivery, seller, stock, and rating.',
    inputSchema: {
      type: 'object',
      properties: {
        query: { type: 'string' },
        title_contains: { type: 'string' },
        position: { type: 'integer', minimum: 1 },
        open_result: { type: 'boolean' },
        udid: { type: 'string' },
      },
      additionalProperties: false,
    },
  },
  {
    name: 'coupang_orders',
    description: 'Read-only: Read recent Coupang order/delivery history.',
    inputSchema: {
      type: 'object',
      properties: {
        limit: { type: 'integer', minimum: 1, maximum: 20 },
        udid: { type: 'string' },
      },
      additionalProperties: false,
    },
  },
  {
    name: 'toss_accounts',
    description: 'Read-only: Read Toss home account and asset balances (never transfers or confirms).',
    inputSchema: {
      type: 'object',
      properties: {
        max_scrolls: { type: 'integer', minimum: 0, maximum: 6 },
        udid: { type: 'string' },
      },
      additionalProperties: false,
    },
  },
  {
    name: 'toss_transactions',
    description: 'Read-only: Read Toss spending summary or account transaction history.',
    inputSchema: {
      type: 'object',
      properties: {
        account: { type: 'string' },
        limit: { type: 'integer', minimum: 1, maximum: 40 },
        udid: { type: 'string' },
      },
      additionalProperties: false,
    },
  },
  {
    name: 'kakao_chats',
    description: 'Read-only: List KakaoTalk chat rooms, last messages, and unread counts.',
    inputSchema: {
      type: 'object',
      properties: {
        limit: { type: 'integer', minimum: 1, maximum: 40 },
        udid: { type: 'string' },
      },
      additionalProperties: false,
    },
  },
  {
    name: 'kakao_read',
    description: 'Read-only: Open a KakaoTalk room by exact name and read recent messages.',
    inputSchema: {
      type: 'object',
      properties: {
        room: { type: 'string' },
        limit: { type: 'integer', minimum: 1, maximum: 50 },
        udid: { type: 'string' },
      },
      required: ['room'],
      additionalProperties: false,
    },
  },
  {
    name: 'kakao_send_prepare',
    description:
      'Step 1 of 2-step KakaoTalk send: verifies the exact room and recent messages WITHOUT opening the send UI (stage="verify", default) and returns a confirmation_id for human approval.',
    inputSchema: {
      type: 'object',
      properties: {
        room: { type: 'string' },
        message: { type: 'string' },
        stage: { type: 'string', enum: ['preview_only', 'verify', 'draft'] },
        udid: { type: 'string' },
      },
      required: ['room', 'message'],
      additionalProperties: false,
    },
  },
  {
    name: 'kakao_send_cancel',
    description: 'Cancel a pending KakaoTalk send confirmation (and clear drafted text if stage="draft").',
    inputSchema: {
      type: 'object',
      properties: {
        confirmation_id: { type: 'string' },
      },
      required: ['confirmation_id'],
      additionalProperties: false,
    },
  },
  {
    name: 'kakao_send_confirm',
    description:
      'Step 2 of 2-step KakaoTalk send: executes send ONLY after explicit human approval. Disabled by default unless APP_API_CONFIRM_TOKEN (passed as confirm_token) or --allow-mcp-confirm is enabled.',
    inputSchema: {
      type: 'object',
      properties: {
        confirmation_id: { type: 'string' },
        approve: { type: 'boolean' },
        expected_room: { type: 'string' },
        expected_message: { type: 'string' },
        confirm_token: { type: 'string' },
      },
      required: ['confirmation_id', 'approve', 'expected_room', 'expected_message'],
      additionalProperties: false,
    },
  },
  {
    name: 'fleet_status',
    description:
      'Show the live Multi-iPhone Fleet status board: every iPhone alias/UDID, queue depth, active job step, stuck/paused state, and failure screenshot path.',
    inputSchema: {
      type: 'object',
      properties: {},
      additionalProperties: false,
    },
  },
  {
    name: 'fleet_sync_devices',
    description: 'Discover all connected iPhones via `ifa devices` and sync them into the fleet registry.',
    inputSchema: {
      type: 'object',
      properties: {},
      additionalProperties: false,
    },
  },
  {
    name: 'fleet_enqueue',
    description:
      'Enqueue a recipe or multi-step hybrid workflow (script/decision/som/verify) onto one iPhone (alias or UDID) or "any_free". Each iPhone runs its own isolated queue.',
    inputSchema: {
      type: 'object',
      properties: {
        device: { type: 'string', description: 'Device alias, UDID, or "any_free" (default).' },
        tag: { type: 'string', description: 'Optional device tag filter when device="any_free".' },
        workflow: { type: 'object', description: 'Workflow object with `steps` or `recipe` + `args` + optional `verify`.' },
        wait_ms: { type: 'integer', minimum: 0, maximum: LIMITS.maxWaitMs },
      },
      required: ['workflow'],
      additionalProperties: false,
    },
  },
  {
    name: 'fleet_logs',
    description: 'Read structured per-device JSONL logs for one iPhone in the fleet.',
    inputSchema: {
      type: 'object',
      properties: {
        device: { type: 'string', description: 'Device alias or UDID.' },
        limit: { type: 'integer', minimum: 1, maximum: 500 },
      },
      required: ['device'],
      additionalProperties: false,
    },
  },
  {
    name: 'fleet_resume',
    description:
      'Resume a single paused/stuck iPhone without affecting any other phone in the fleet. Choose action: retry (default), skip, or abort. Set confirm_unknown=true only after inspecting the screen when outcome was unknown.',
    inputSchema: {
      type: 'object',
      properties: {
        device: { type: 'string', description: 'Device alias or UDID.' },
        action: { type: 'string', enum: ['retry', 'skip', 'abort'] },
        confirm_unknown: { type: 'boolean' },
      },
      required: ['device'],
      additionalProperties: false,
    },
  },
  {
    name: 'fleet_canary',
    description:
      'Verify a workflow on ONE canary iPhone first (runs doctor + workflow + verify) and returns a canaryId required for fleet_rollout.',
    inputSchema: {
      type: 'object',
      properties: {
        device: { type: 'string', description: 'Canary iPhone alias or UDID.' },
        workflow: { type: 'object' },
        run_doctor: { type: 'boolean' },
        require_verify: { type: 'boolean' },
      },
      required: ['device', 'workflow'],
      additionalProperties: false,
    },
  },
  {
    name: 'fleet_rollout',
    description:
      'Fan out a canary-verified workflow across multiple iPhones in parallel. Refuses unless canary_id passed for the exact same workflow.',
    inputSchema: {
      type: 'object',
      properties: {
        canary_id: { type: 'string' },
        workflow: { type: 'object' },
        devices: { type: 'array', items: { type: 'string' } },
        tag: { type: 'string' },
        skip_canary_device: { type: 'boolean' },
      },
      required: ['canary_id', 'workflow'],
      additionalProperties: false,
    },
  },
];

function stripImageAndFormatToolResult(payload, isError = false) {
  let imageBase64 = null;
  const clone = JSON.parse(JSON.stringify(payload));
  if (clone?.answer?.imageBase64) {
    imageBase64 = clone.answer.imageBase64;
    delete clone.answer.imageBase64;
  } else if (clone?.answer?.observation?.imageBase64) {
    imageBase64 = clone.answer.observation.imageBase64;
    delete clone.answer.observation.imageBase64;
  }

  const content = [{ type: 'text', text: JSON.stringify(clone) }];
  if (imageBase64) {
    content.push({ type: 'image', data: imageBase64, mimeType: 'image/png' });
  }
  return { content, isError };
}

/**
 * Create a JSON-RPC 2.0 MCP message handler exposing SoM + Coupang/Toss/KakaoTalk + Pause/Resume.
 */
export function createAppApiMcpHandler(options = {}) {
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
  const fleet =
    options.fleet ||
    new FleetManager({
      runner,
      callQueue: queue,
      pauseController,
      somController,
      ...(options.fleetOptions || {}),
    });
  const confirmToken =
    options.confirmToken !== undefined ? options.confirmToken : env('APP_API_CONFIRM_TOKEN');
  const allowMcpConfirm = options.allowMcpConfirm === true;

  async function callTool(name, rawArgs = {}) {
    const args = rawArgs && typeof rawArgs === 'object' && !Array.isArray(rawArgs) ? rawArgs : {};
    let udid = null;
    try {
      udid = validateUdid(args.udid);
    } catch (err) {
      return stripImageAndFormatToolResult({ ok: false, error: { code: 'invalid_request', message: err.message } }, true);
    }

    if (name === 'som_observe') {
      const res = await queue.enqueue({ app: 'som', action: 'observe', udid }, () =>
        somController.observe({
          udid,
          som: args.som !== false,
          ocr: args.ocr === true,
          icons: args.icons === true,
          visionMode: args.vision_mode || 'auto',
          includeImage: args.include_image !== false,
          maxMarks: args.max_marks,
          allowWireframeFallback: options.allowWireframeFallback === true,
        }),
      );
      return stripImageAndFormatToolResult(res, res.state !== 'succeeded');
    }

    if (name === 'som_tap') {
      const res = await queue.enqueue({ app: 'som', action: 'tap', udid }, () =>
        somController.tap({
          udid,
          target: args.target,
          snapshotId: args.snapshot_id || null,
          longMs: args.long_ms,
          observeAfter: args.observe_after === true,
          som: true,
          ocr: args.ocr === true,
          icons: args.icons === true,
          includeImage: args.include_image !== false,
          settleMs: options.settleMs ?? 350,
        }),
      );
      return stripImageAndFormatToolResult(res, res.state !== 'succeeded');
    }

    if (name === 'som_type') {
      const res = await queue.enqueue({ app: 'som', action: 'type', udid }, () =>
        somController.type({
          udid,
          target: args.target ?? null,
          snapshotId: args.snapshot_id || null,
          text: args.text,
          clear: args.clear === true,
          submit: args.submit === true,
          observeAfter: args.observe_after === true,
          som: true,
          ocr: args.ocr === true,
          icons: args.icons === true,
          includeImage: args.include_image !== false,
          settleMs: options.settleMs ?? 300,
        }),
      );
      return stripImageAndFormatToolResult(res, res.state !== 'succeeded');
    }

    if (name === 'som_scroll') {
      const res = await queue.enqueue({ app: 'som', action: 'scroll', udid }, () =>
        somController.scroll({
          udid,
          direction: args.direction || 'down',
          observeAfter: args.observe_after !== false,
          som: true,
          ocr: args.ocr === true,
          icons: args.icons === true,
          includeImage: args.include_image !== false,
          settleMs: options.settleMs ?? 300,
        }),
      );
      return stripImageAndFormatToolResult(res, res.state !== 'succeeded');
    }

    if (name === 'som_wait_auth') {
      const res = await queue.enqueue({ app: 'som', action: 'wait_auth', udid, waitMs: LIMITS.maxWaitMs }, () =>
        somController.waitAuth({
          udid,
          timeoutMs: args.timeout_ms ?? LIMITS.defaultWaitMs,
          pollIntervalMs: options.pollIntervalMs ?? 1500,
          som: true,
          ocr: args.ocr === true,
          icons: args.icons === true,
          includeImage: args.include_image !== false,
        }),
      );
      return stripImageAndFormatToolResult(res, res.state !== 'succeeded');
    }

    if (name === 'device_pause') {
      return stripImageAndFormatToolResult({ ok: true, control: pauseController.pause(udid, { reason: args.reason }) }, false);
    }
    if (name === 'device_resume') {
      try {
        const fleetResumed = fleet.handleExternalResume(udid, { action: 'retry', confirmUnknown: false });
        return stripImageAndFormatToolResult({ ok: true, control: fleetResumed || pauseController.resume(udid) }, false);
      } catch (err) {
        return stripImageAndFormatToolResult({ ok: false, error: { code: err.code || 'resume_failed', message: err.message } }, true);
      }
    }
    if (name === 'device_control_status') {
      return stripImageAndFormatToolResult({ ok: true, control: pauseController.status(udid) }, false);
    }

    const recipeMap = {
      coupang_search: { app: 'coupang', recipe: 'coupang-search', map: (a) => ({ query: a.query, limit: a.limit, maxScrolls: a.max_scrolls }) },
      coupang_product: { app: 'coupang', recipe: 'coupang-product', map: (a) => ({ query: a.query, titleContains: a.title_contains, position: a.position, openResult: a.open_result }) },
      coupang_orders: { app: 'coupang', recipe: 'coupang-orders', map: (a) => ({ limit: a.limit }) },
      toss_accounts: { app: 'toss', recipe: 'toss-accounts', map: (a) => ({ maxScrolls: a.max_scrolls }) },
      toss_transactions: { app: 'toss', recipe: 'toss-transactions', map: (a) => ({ account: a.account, limit: a.limit }) },
      kakao_chats: { app: 'kakao', recipe: 'kakao-chats', map: (a) => ({ limit: a.limit }) },
      kakao_read: { app: 'kakao', recipe: 'kakao-read', map: (a) => ({ room: a.room, limit: a.limit }) },
    };

    if (recipeMap[name]) {
      const spec = recipeMap[name];
      const res = await queue.enqueue({ app: spec.app, action: name, udid }, async () => {
        const out = await runner.runRecipe(spec.recipe, spec.map(args), { udid });
        if (out.ok) return { state: 'succeeded', path: 'recipe', answer: out.outputs ?? {} };
        const causeCode = out.reason?.code || out.error?.code || 'recipe_failed';
        return {
          state: causeCode === 'guarded_action' ? 'needs_user_control' : 'failed',
          path: 'recipe',
          error: { code: causeCode, message: out.error?.message || 'Recipe failed', ...(out.reason ? { reason: out.reason } : {}) },
        };
      });
      return stripImageAndFormatToolResult(res, res.state !== 'succeeded');
    }

    if (name === 'kakao_send_prepare') {
      const room = typeof args.room === 'string' ? args.room.trim() : '';
      const message = typeof args.message === 'string' ? args.message.trim() : '';
      if (!room || !message) {
        return stripImageAndFormatToolResult({ ok: false, error: { code: 'invalid_request', message: '`room` and `message` are required' } }, true);
      }
      const stage = ['preview_only', 'verify', 'draft'].includes(args.stage) ? args.stage : 'verify';
      if (stage === 'preview_only') {
        const pending = confirmations.createPending({ udid, appBundle: DEFAULT_KAKAO_BUNDLE, room, message, stage });
        return stripImageAndFormatToolResult({ state: 'needs_confirmation', confirmation: pending }, false);
      }
      const res = await queue.enqueue({ app: 'kakao', action: 'send_prepare', udid }, async () => {
        const out = await runner.runRecipe('kakao-send-prepare', { room, message, stage, app: DEFAULT_KAKAO_BUNDLE }, { udid });
        if (!out.ok) {
          return { state: 'failed', path: 'recipe', error: out.error };
        }
        const pending = confirmations.createPending({
          udid,
          appBundle: DEFAULT_KAKAO_BUNDLE,
          room,
          message,
          stage,
          preview: out.outputs,
        });
        return {
          state: 'needs_confirmation',
          path: 'recipe',
          confirmation: pending,
          answer: { sent: false, confirmationId: pending.confirmationId, preview: out.outputs },
        };
      });
      return stripImageAndFormatToolResult(res, res.state !== 'needs_confirmation');
    }

    if (name === 'kakao_send_cancel') {
      const before = confirmations.get(args.confirmation_id);
      const cancelled = confirmations.cancel(args.confirmation_id);
      if (!cancelled.ok) {
        return stripImageAndFormatToolResult({ ok: false, error: cancelled }, true);
      }
      if (!cancelled.alreadyCancelled && before && before.stage === 'draft') {
        await queue.enqueue({ app: 'kakao', action: 'send_cancel', udid: before.udid }, async () => {
          await runner.runRecipe('kakao-send-cancel', { room: before.room, message: before.message, clearInput: true }, { udid: before.udid });
          return { state: 'succeeded', path: 'recipe', answer: { cancelled: true } };
        });
      }
      return stripImageAndFormatToolResult({ ok: true, confirmation: cancelled.item }, false);
    }

    if (name === 'kakao_send_confirm') {
      // Prevent AI self-approval: require either separate confirmToken or explicit --allow-mcp-confirm.
      if (confirmToken) {
        if (args.confirm_token !== confirmToken) {
          return stripImageAndFormatToolResult(
            {
              ok: false,
              state: 'needs_user_control',
              error: {
                code: 'confirm_token_required',
                message: 'Invalid or missing `confirm_token`. Ask the human user to approve or run `node app-api/kakao-send.mjs`.',
              },
            },
            true,
          );
        }
      } else if (!allowMcpConfirm) {
        return stripImageAndFormatToolResult(
          {
            ok: false,
            state: 'needs_user_control',
            error: {
              code: 'confirm_disabled_in_mcp',
              message:
                'Direct MCP confirmation is disabled by default to prevent AI self-approval. Ask the user to confirm via `node app-api/kakao-send.mjs`, HTTP `/confirm`, or start MCP with APP_API_CONFIRM_TOKEN.',
            },
          },
          true,
        );
      }

      const claimed = confirmations.claimForConfirm(args.confirmation_id, {
        approve: args.approve,
        expectedRoom: args.expected_room,
        expectedMessage: args.expected_message,
      });
      if (!claimed.ok) {
        return stripImageAndFormatToolResult({ ok: false, error: claimed }, true);
      }

      const pending = claimed.item;
      const pauseCheck = pauseController.assertNotPaused(pending.udid);
      if (!pauseCheck.ok) {
        confirmations.markFailed(pending.confirmationId, { code: pauseCheck.code, message: pauseCheck.message });
        return stripImageAndFormatToolResult({ ok: false, state: 'needs_user_control', error: pauseCheck }, true);
      }

      const res = await queue.enqueue({ app: 'kakao', action: 'send_confirm', udid: pending.udid }, async () => {
        const validNow = confirmations.checkValidBeforeSend(pending.confirmationId);
        if (!validNow.ok) {
          return { state: 'failed', path: 'confirmation', error: validNow };
        }
        const out = await runner.runRecipe(
          'kakao-send-confirm',
          { confirmed: true, room: pending.room, message: pending.message, app: pending.appBundle },
          { udid: pending.udid },
        );
        if (out.ok) {
          const updated = confirmations.markSent(pending.confirmationId, out.outputs);
          return { state: 'succeeded', path: 'recipe', confirmation: updated, answer: out.outputs };
        }
        const isUnknown = out.outcome === 'unknown';
        const updated = isUnknown
          ? confirmations.markUnknown(pending.confirmationId, out.error)
          : confirmations.markFailed(pending.confirmationId, out.error);
        return { state: 'failed', path: 'recipe', confirmation: updated, error: out.error };
      });
      return stripImageAndFormatToolResult(res, res.state !== 'succeeded');
    }

    if (name === 'fleet_status') {
      return stripImageAndFormatToolResult(fleet.getStatus(), false);
    }

    if (name === 'fleet_sync_devices') {
      const res = await fleet.syncDevices();
      return stripImageAndFormatToolResult(res, !res.ok);
    }

    if (name === 'fleet_enqueue') {
      try {
        const job = fleet.enqueue({
          device: args.device || 'any_free',
          tag: args.tag || null,
          workflow: args.workflow,
        });
        const waitMs = Number(args.wait_ms ?? 0);
        const finalJob = waitMs > 0 ? await fleet.waitForJob(job.jobId, { timeoutMs: Math.min(LIMITS.maxWaitMs, waitMs) }) : job;
        const isErr = finalJob.state === 'failed' || finalJob.state === 'paused_stuck';
        return stripImageAndFormatToolResult({ ok: !isErr, job: finalJob }, isErr);
      } catch (err) {
        return stripImageAndFormatToolResult({ ok: false, error: { code: err.code || 'invalid_request', message: err.message } }, true);
      }
    }

    if (name === 'fleet_logs') {
      try {
        const logs = fleet.readDeviceLogs(args.device, { limit: args.limit ?? 100 });
        return stripImageAndFormatToolResult({ ok: true, ...logs }, false);
      } catch (err) {
        return stripImageAndFormatToolResult({ ok: false, error: { code: err.code || 'device_not_found', message: err.message } }, true);
      }
    }

    if (name === 'fleet_resume') {
      try {
        const res = fleet.resumeDevice(args.device, {
          action: args.action || 'retry',
          confirmUnknown: args.confirm_unknown === true,
        });
        return stripImageAndFormatToolResult({ ok: true, ...res }, false);
      } catch (err) {
        return stripImageAndFormatToolResult({ ok: false, error: { code: err.code || 'invalid_request', message: err.message } }, true);
      }
    }

    if (name === 'fleet_canary') {
      try {
        const out = await fleet.runCanary({
          device: args.device,
          workflow: args.workflow,
          runDoctor: args.run_doctor !== false,
          requireVerify: args.require_verify === true,
        });
        return stripImageAndFormatToolResult(out, !out.ok);
      } catch (err) {
        return stripImageAndFormatToolResult({ ok: false, error: { code: err.code || 'invalid_request', message: err.message } }, true);
      }
    }

    if (name === 'fleet_rollout') {
      try {
        const out = fleet.rollout({
          canaryId: args.canary_id,
          workflow: args.workflow,
          devices: args.devices || null,
          tag: args.tag || null,
          skipCanaryDevice: args.skip_canary_device === true,
        });
        return stripImageAndFormatToolResult(out, false);
      } catch (err) {
        return stripImageAndFormatToolResult({ ok: false, error: { code: err.code || 'invalid_request', message: err.message } }, true);
      }
    }

    return null;
  }

  async function handleMessage(msg) {
    if (!msg || typeof msg !== 'object') {
      return { jsonrpc: '2.0', id: null, error: { code: -32700, message: 'parse error' } };
    }
    const { id, method } = msg;
    const params = msg.params && typeof msg.params === 'object' ? msg.params : {};
    // Notifications have no id -> no reply.
    if (typeof method !== 'string' || id === undefined) return null;

    if (method === 'initialize') {
      return {
        jsonrpc: '2.0',
        id,
        result: {
          protocolVersion: typeof params.protocolVersion === 'string' ? params.protocolVersion : '2025-06-18',
          capabilities: { tools: {} },
          serverInfo: { name: 'ifa-app-api', version: '0.1.0' },
          instructions:
            'Drives a real iPhone with Set-of-Mark (@e1..@eN) perception + Coupang/Toss/KakaoTalk recipes. Use som_observe (with ocr/icons as needed) to see numbered targets, som_tap(@eN, observe_after=true) to act, and device_pause/som_wait_auth when Face ID or payments appear. KakaoTalk sending always requires 2-step confirmation (kakao_send_prepare first).',
        },
      };
    }
    if (method === 'ping') {
      return { jsonrpc: '2.0', id, result: {} };
    }
    if (method === 'tools/list') {
      return { jsonrpc: '2.0', id, result: { tools: MCP_TOOLS } };
    }
    if (method === 'resources/list') {
      return { jsonrpc: '2.0', id, result: { resources: [] } };
    }
    if (method === 'prompts/list') {
      return { jsonrpc: '2.0', id, result: { prompts: [] } };
    }
    if (method === 'tools/call') {
      const toolName = params.name;
      if (typeof toolName !== 'string' || !toolName) {
        return { jsonrpc: '2.0', id, error: { code: -32602, message: 'tools/call needs a tool name' } };
      }
      if (!MCP_TOOLS.some((t) => t.name === toolName)) {
        return { jsonrpc: '2.0', id, error: { code: -32602, message: `unknown tool: ${toolName}` } };
      }
      const result = await callTool(toolName, params.arguments || {});
      return { jsonrpc: '2.0', id, result };
    }

    return { jsonrpc: '2.0', id, error: { code: -32601, message: 'method not found' } };
  }

  return { handleMessage, pauseController, somController, confirmations, queue, runner, fleet };
}
