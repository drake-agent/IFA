import { LIMITS } from './settings.mjs';

/**
 * Multi-iPhone Fleet HTTP route dispatcher (`/v1/fleet/*`).
 * Returns `true` if the request was handled, `false` otherwise.
 */
export async function handleFleetRoute({ method, pathname, url, req, res, fleet, readJsonBody, sendJson }) {
  if (!pathname.startsWith('/v1/fleet')) return false;

  if (method === 'GET' && pathname === '/v1/fleet/status') {
    sendJson(res, 200, fleet.getStatus());
    return true;
  }

  if (method === 'POST' && pathname === '/v1/fleet/devices/sync') {
    const synced = await fleet.syncDevices();
    sendJson(res, synced.ok ? 200 : 502, synced);
    return true;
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
    return true;
  }

  const fleetLogsMatch = pathname.match(/^\/v1\/fleet\/devices\/([^/]+)\/logs$/);
  if (method === 'GET' && fleetLogsMatch) {
    const ref = decodeURIComponent(fleetLogsMatch[1]);
    const limit = Number(url.searchParams.get('limit') || 100);
    const logs = fleet.readDeviceLogs(ref, { limit });
    sendJson(res, 200, { ok: true, ...logs });
    return true;
  }

  const fleetPauseMatch = pathname.match(/^\/v1\/fleet\/devices\/([^/]+)\/(pause|resume)$/);
  if (method === 'POST' && fleetPauseMatch) {
    const ref = decodeURIComponent(fleetPauseMatch[1]);
    const action = fleetPauseMatch[2];
    const body = await readJsonBody(req);
    if (action === 'pause') {
      const st = fleet.pauseDevice(ref, { reason: body.reason });
      sendJson(res, 200, { ok: true, ...st });
      return true;
    }
    const st = fleet.resumeDevice(ref, {
      action: body.action || 'retry',
      confirmUnknown: body.confirmUnknown === true,
    });
    sendJson(res, 200, { ok: true, ...st });
    return true;
  }

  if (method === 'GET' && pathname === '/v1/fleet/jobs') {
    const udidParam = url.searchParams.get('udid');
    const limit = Number(url.searchParams.get('limit') || 50);
    const jobs = fleet.listJobs({ udid: udidParam, limit });
    sendJson(res, 200, { ok: true, count: jobs.length, jobs });
    return true;
  }

  const fleetJobMatch = pathname.match(/^\/v1\/fleet\/jobs\/([^/]+)$/);
  if (method === 'GET' && fleetJobMatch) {
    const job = fleet.getJob(fleetJobMatch[1]);
    if (!job) {
      sendJson(res, 404, { error: { code: 'job_not_found', message: `Unknown jobId: ${fleetJobMatch[1]}` } });
      return true;
    }
    sendJson(res, 200, { ok: true, job });
    return true;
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
    const finalJob = waitMs > 0 ? await fleet.waitForJob(job.jobId, { timeoutMs: Math.min(LIMITS.maxWaitMs, waitMs) }) : job;
    const status =
      finalJob.state === 'done'
        ? 200
        : finalJob.state === 'paused_stuck'
          ? 409
          : finalJob.state === 'failed'
            ? 502
            : 202;
    sendJson(res, status, {
      ok: finalJob.state === 'done' || finalJob.state === 'queued' || finalJob.state === 'running',
      job: finalJob,
    });
    return true;
  }

  if (method === 'POST' && pathname === '/v1/fleet/canary') {
    const body = await readJsonBody(req);
    if (!body.device && !body.udid) {
      sendJson(res, 400, { error: { code: 'invalid_request', message: '`device` (alias or udid) is required for canary' } });
      return true;
    }
    const out = await fleet.runCanary({
      device: body.device || body.udid,
      workflow: body.workflow || body,
      runDoctor: body.runDoctor !== false,
      requireVerify: body.requireVerify === true,
      timeoutMs: body.timeoutMs ?? LIMITS.fleetRunTimeoutMs,
    });
    sendJson(res, out.ok ? 200 : 409, out);
    return true;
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
    return true;
  }

  if (method === 'POST' && pathname === '/v1/fleet/experiment') {
    const body = await readJsonBody(req);
    if (!body.device && !body.udid) {
      sendJson(res, 400, { error: { code: 'invalid_request', message: '`device` is required for experiment' } });
      return true;
    }
    const out = await fleet.runExperiment({
      device: body.device || body.udid,
      workflow: body.workflow,
      changes: Array.isArray(body.changes) ? body.changes : [],
      stopOnFail: body.stopOnFail !== false,
      timeoutMs: body.timeoutMs ?? LIMITS.fleetRunTimeoutMs,
    });
    sendJson(res, out.ok ? 200 : 409, out);
    return true;
  }

  return false;
}
