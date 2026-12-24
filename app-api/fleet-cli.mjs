#!/usr/bin/env node
import { readFileSync } from 'node:fs';
import { createAppServices } from './lib/app-services.mjs';
import { env, LIMITS } from './lib/settings.mjs';

function parseArgs(argv) {
  const args = [];
  const flags = {};
  for (let i = 0; i < argv.length; i += 1) {
    const token = argv[i];
    if (token.startsWith('--')) {
      const key = token.slice(2);
      const eq = key.indexOf('=');
      if (eq >= 0) {
        flags[key.slice(0, eq)] = key.slice(eq + 1);
      } else {
        const next = argv[i + 1];
        if (next && !next.startsWith('--')) {
          flags[key] = next;
          i += 1;
        } else {
          flags[key] = true;
        }
      }
    } else {
      args.push(token);
    }
  }
  return { cmd: args[0] || 'help', rest: args.slice(1), flags };
}

function formatFleetBoard(status) {
  const s = status.summary || {};
  const lines = [
    `FLEET LOG  (total: ${s.total || 0} | free: ${s.free || 0} | running: ${s.running || 0} | paused: ${s.paused || 0} | offline: ${s.offline || 0} | queued: ${s.queuedJobs || 0})`,
    '─'.repeat(86),
  ];
  if (!status.devices || status.devices.length === 0) {
    lines.push('  (no iPhones registered yet — run `node app-api/fleet-cli.mjs sync` or `register`)');
    return lines.join('\n');
  }
  for (const [idx, d] of status.devices.entries()) {
    const num = String(idx + 1).padStart(2, '0');
    const alias = String(d.alias || d.udid).padEnd(14).slice(0, 14);
    const detail = String(d.detail || '').padEnd(44).slice(0, 44);
    const qInfo = d.queueDepth > 0 ? ` [+${d.queueDepth}q]` : '';
    const stateBadge = `${d.state}${qInfo}`;
    lines.push(`${num}  ${alias}  ${detail}  ${stateBadge}`);
    if (d.activeJob?.screenshotPath) {
      lines.push(`    ↳ screenshot: ${d.activeJob.screenshotPath}`);
    }
  }
  return lines.join('\n');
}

function loadWorkflowFromFlags(flags) {
  if (flags.file) {
    return JSON.parse(readFileSync(flags.file, 'utf8'));
  }
  if (flags.workflow) {
    return JSON.parse(flags.workflow);
  }
  if (flags.recipe) {
    const parsedArgs = flags.args ? JSON.parse(flags.args) : {};
    const wf = {
      name: flags.name || flags.recipe,
      recipe: flags.recipe,
      args: parsedArgs,
      fallback: flags.fallback || 'none',
    };
    if (flags['verify-text']) {
      wf.verify = { expectText: flags['verify-text'] };
    }
    if (flags['require-verify']) {
      wf.requireVerify = true;
    }
    return wf;
  }
  throw new Error('Provide --recipe <name>, --file <workflow.json>, or --workflow <json>');
}

async function callServer(serverUrl, method, path, body = null, token = null) {
  const headers = { 'content-type': 'application/json' };
  if (token) headers.authorization = `Bearer ${token}`;
  const resp = await fetch(`${serverUrl.replace(/\/+$/, '')}${path}`, {
    method,
    headers,
    body: body ? JSON.stringify(body) : undefined,
  });
  const data = await resp.json().catch(() => ({}));
  return { status: resp.status, data };
}

function printHelp() {
  console.log(`IFA Multi-iPhone Fleet CLI

Usage: node app-api/fleet-cli.mjs <command> [options]

Commands:
  status                                  Show live Fleet Log (one row per iPhone)
  sync                                    Discover connected iPhones via \`ifa devices\`
  register <udid> [--alias phone-01]      Register/update an iPhone slot (tags, region, gateway)
                  [--tags kr,canary] [--region KR] [--gateway-url http://...]
  logs <device> [--limit 50]              Read per-iPhone structured JSONL logs
  enqueue [--device phone-01|any_free]    Enqueue a recipe or workflow JSON on an iPhone
          --recipe <name> [--args '{}'] [--verify-text "..."] [--wait]
          | --file <workflow.json>
  canary --device <id> (--recipe ... | --file ...) [--no-doctor] [--require-verify]
                                          Verify workflow on 1 canary iPhone first
  rollout --canary-id <id> (--recipe ... | --file ...) [--devices a,b] [--tag ...] [--skip-canary]
                                          Fan out verified workflow across multiple iPhones
  pause <device> [--reason "..."]         Pause only this iPhone
  resume <device> [--action retry|skip|abort]
                                          Resume a stuck/paused iPhone without affecting others

Global options:
  --server <url>    Talk to running app-api/server.mjs (or set APP_API_SERVER)
  --token <secret>  Bearer token (or set APP_API_TOKEN)
  --json            Print raw JSON output`);
}

function openLocalFleet(readOnly) {
  const { fleet } = createAppServices({
    fleetOptions: { enforceProcessLock: !readOnly, autoStartWorkers: !readOnly },
  });
  // A local resume can return while a worker still has state to write.
  if (!readOnly) process.once('exit', () => fleet.close());
  return fleet;
}

function csv(value) {
  return String(value).split(',').map((s) => s.trim()).filter(Boolean);
}

async function main() {
  const { cmd, rest, flags } = parseArgs(process.argv.slice(2));
  const asJson = Boolean(flags.json);
  const serverUrl = typeof flags.server === 'string' ? flags.server : env('APP_API_SERVER');
  const token = typeof flags.token === 'string' ? flags.token : env('APP_API_TOKEN');

  if (cmd === 'help' || cmd === '--help' || cmd === '-h') {
    printHelp();
    return;
  }

  const fleet = serverUrl ? null : openLocalFleet(cmd === 'status' || cmd === 'logs');
  const device = rest[0] || flags.device;
  const devicePath = `/v1/fleet/devices/${encodeURIComponent(device)}`;
  const wait = { timeoutMs: Number(flags['wait-ms'] || LIMITS.fleetRunTimeoutMs) };
  const print = (data, failed = false) => {
    if (failed) process.exitCode = 1;
    if (cmd === 'status' && !asJson && !failed) console.log(formatFleetBoard(data));
    else console.log(JSON.stringify(data, null, 2));
  };
  const remote = async (path, body) => {
    const { status, data } = await callServer(serverUrl, body ? 'POST' : 'GET', path, body, token);
    print(data, status >= 400);
  };

  if (cmd === 'status') {
    if (serverUrl) return remote('/v1/fleet/status');
    return print(fleet.getStatus());
  }
  if (cmd === 'sync') {
    if (serverUrl) return remote('/v1/fleet/devices/sync', {});
    const result = await fleet.syncDevices();
    return print(result, !result.ok);
  }
  if (cmd === 'register') {
    const registration = {
      udid: rest[0] || flags.udid,
      alias: flags.alias || null,
      tags: flags.tags ? csv(flags.tags) : [],
      network: flags['gateway-url'] || flags.region || flags.ip ? {
        ...(flags['gateway-url'] ? { gatewayCheckUrl: flags['gateway-url'] } : {}),
        ...(flags.region ? { expectedRegion: flags.region } : {}),
        ...(flags.ip ? { expectedIp: flags.ip } : {}),
      } : null,
    };
    if (serverUrl) return remote('/v1/fleet/devices', registration);
    return print({ ok: true, device: fleet.registerDevice(registration, { trustedOperator: true }) });
  }
  if (cmd === 'logs') {
    const limit = Number(flags.limit || 50);
    if (serverUrl) return remote(`${devicePath}/logs?limit=${limit}`);
    return print({ ok: true, ...fleet.readDeviceLogs(device, { limit }) });
  }
  if (cmd === 'enqueue') {
    const request = { device: flags.device || 'any_free', tag: flags.tag || null, workflow: loadWorkflowFromFlags(flags) };
    if (serverUrl) {
      const waitMs = flags.wait ? Number(flags['wait-ms'] || 60_000) : 0;
      return remote('/v1/fleet/jobs', { ...request, waitMs });
    }
    const job = await fleet.waitForJob(fleet.enqueue(request).jobId, wait);
    return print({ ok: job.state === 'done', job }, job.state !== 'done');
  }
  if (cmd === 'canary') {
    const request = {
      device: flags.device || rest[0],
      workflow: loadWorkflowFromFlags(flags),
      runDoctor: !flags['no-doctor'],
      requireVerify: Boolean(flags['require-verify']),
    };
    if (serverUrl) return remote('/v1/fleet/canary', request);
    const result = await fleet.runCanary(request);
    return print(result, !result.ok);
  }
  if (cmd === 'rollout') {
    const request = {
      canaryId: flags['canary-id'],
      workflow: loadWorkflowFromFlags(flags),
      devices: flags.devices ? csv(flags.devices) : null,
      tag: flags.tag || null,
      skipCanaryDevice: Boolean(flags['skip-canary']),
    };
    if (serverUrl) return remote('/v1/fleet/rollout', request);
    const out = fleet.rollout(request);
    const results = await Promise.all(out.jobs.map((job) => fleet.waitForJob(job.jobId, wait)));
    const ok = results.every((job) => job.state === 'done');
    return print({ ...out, ok, results }, !ok);
  }
  if (cmd === 'pause') {
    const options = { reason: flags.reason };
    if (serverUrl) return remote(`${devicePath}/pause`, options);
    return print({ ok: true, ...fleet.pauseDevice(device, options) });
  }
  if (cmd === 'resume') {
    const options = { action: flags.action || 'retry', confirmUnknown: Boolean(flags['confirm-unknown']) };
    if (serverUrl) return remote(`${devicePath}/resume`, options);
    return print({ ok: true, ...fleet.resumeDevice(device, options) });
  }
  throw new Error(`Unknown command: ${cmd}`);
}

main().catch((err) => {
  console.error(JSON.stringify({ ok: false, error: { code: err.code || 'cli_error', message: err.message } }));
  process.exitCode = 1;
});
