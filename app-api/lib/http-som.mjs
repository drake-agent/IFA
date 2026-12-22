import { validateUdid } from './ifa-runner.mjs';
import { LIMITS } from './settings.mjs';

/**
 * Set-of-Mark HTTP route dispatcher (`/v1/som/observe|tap|type|scroll|wait-auth`).
 * Returns `true` if the request was handled, `false` otherwise.
 */
export async function handleSomRoute({ method, pathname, req, res, queue, somController, readJsonBody, sendJson, respondCall }) {
  if (method === 'POST' && pathname === '/v1/som/observe') {
    const body = await readJsonBody(req);
    const udid = validateUdid(body.udid);
    const call = await queue.enqueue(
      { app: 'som', action: 'observe', udid, waitMs: body.waitMs, runWhilePaused: true },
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
    return true;
  }

  if (method === 'POST' && pathname === '/v1/som/tap') {
    const body = await readJsonBody(req);
    const udid = validateUdid(body.udid);
    if (body.target === undefined || body.target === null || body.target === '') {
      sendJson(res, 400, { error: { code: 'invalid_request', message: '`target` (e.g. "@e4" or "0004") is required' } });
      return true;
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
    return true;
  }

  if (method === 'POST' && pathname === '/v1/som/type') {
    const body = await readJsonBody(req);
    const udid = validateUdid(body.udid);
    if (typeof body.text !== 'string') {
      sendJson(res, 400, { error: { code: 'invalid_request', message: '`text` must be a string' } });
      return true;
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
    return true;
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
    return true;
  }

  if (method === 'POST' && pathname === '/v1/som/wait-auth') {
    const body = await readJsonBody(req);
    const udid = validateUdid(body.udid);
    const call = await queue.enqueue(
      { app: 'som', action: 'wait_auth', udid, waitMs: body.waitMs ?? 35_000, runWhilePaused: true },
      () =>
        somController.waitAuth({
          udid,
          timeoutMs: body.timeoutMs ?? LIMITS.defaultWaitMs,
          pollIntervalMs: body.pollIntervalMs ?? 1500,
          som: body.som !== false,
          ocr: body.ocr === true,
          includeImage: body.includeImage === true,
        }),
    );
    respondCall(res, call);
    return true;
  }

  return false;
}
