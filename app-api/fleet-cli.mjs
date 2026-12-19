#!/usr/bin/env node
import { readFileSync } from 'node:fs';
import { createIfaRunner } from './lib/ifa-runner.mjs';
import { FleetManager } from './lib/fleet.mjs';
import { PauseController } from './lib/pause.mjs';
import { SomController } from './lib/som-controller.mjs';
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

async function main() {
  const { cmd, rest, flags } = parseArgs(process.argv.slice(2));
  const asJson = Boolean(flags.json);
  const serverUrl = typeof flags.server === 'string' ? flags.server : env('APP_API_SERVER');
  const token = typeof flags.token === 'string' ? flags.token : env('APP_API_TOKEN');

  if (cmd === 'help' || cmd === '--help' || cmd === '-h') {
    printHelp();
    return;
  }

  if (serverUrl) {
    let out;
    if (cmd === 'status') {
      out = await callServer(serverUrl, 'GET', '/v1/fleet/status', null, token);
      if (!asJson && out.status === 200) {
        console.log(formatFleetBoard(out.data));
        return;
      }
    } else if (cmd === 'sync') {
      out = await callServer(serverUrl, 'POST', '/v1/fleet/devices/sync', {}, token);
    } else if (cmd === 'register') {
      const udid = rest[0] || flags.udid;
      const network =
        flags['gateway-url'] || flags.region || flags.ip
          ? {
              gatewayCheckUrl: flags['gateway-url'] || null,
              expectedRegion: flags.region || null,
              expectedIp: flags.ip || null,
            }
          : null;
      out = await callServer(
        serverUrl,
        'POST',
        '/v1/fleet/devices',
        {
          udid,
          alias: flags.alias || null,
          tags: flags.tags ? String(flags.tags).split(',').map((s) => s.trim()).filter(Boolean) : [],
          network,
        },
        token,
      );
    } else if (cmd === 'logs') {
      const dev = rest[0] || flags.device;
      const limit = Number(flags.limit || 50);
      out = await callServer(serverUrl, 'GET', `/v1/fleet/devices/${encodeURIComponent(dev)}/logs?limit=${limit}`, null, token);
    } else if (cmd === 'enqueue') {
      const workflow = loadWorkflowFromFlags(flags);
      out = await callServer(
        serverUrl,
        'POST',
        '/v1/fleet/jobs',
        {
          device: flags.device || 'any_free',
          tag: flags.tag || null,
          workflow,
          waitMs: flags.wait ? Number(flags['wait-ms'] || 60_000) : 0,
        },
        token,
      );
    } else if (cmd === 'canary') {
      const workflow = loadWorkflowFromFlags(flags);
      out = await callServer(
        serverUrl,
        'POST',
        '/v1/fleet/canary',
        {
          device: flags.device || rest[0],
          workflow,
          runDoctor: !flags['no-doctor'],
          requireVerify: Boolean(flags['require-verify']),
        },
        token,
      );
    } else if (cmd === 'rollout') {
      const workflow = loadWorkflowFromFlags(flags);
      out = await callServer(
        serverUrl,
        'POST',
        '/v1/fleet/rollout',
        {
          canaryId: flags['canary-id'],
          workflow,
          devices: flags.devices ? String(flags.devices).split(',').map((s) => s.trim()).filter(Boolean) : null,
          tag: flags.tag || null,
          skipCanaryDevice: Boolean(flags['skip-canary']),
        },
        token,
      );
    } else if (cmd === 'pause') {
      const dev = rest[0] || flags.device;
      out = await callServer(serverUrl, 'POST', `/v1/fleet/devices/${encodeURIComponent(dev)}/pause`, { reason: flags.reason }, token);
    } else if (cmd === 'resume') {
      const dev = rest[0] || flags.device;
      out = await callServer(
        serverUrl,
        'POST',
        `/v1/fleet/devices/${encodeURIComponent(dev)}/resume`,
        { action: flags.action || 'retry', confirmUnknown: Boolean(flags['confirm-unknown']) },
        token,
      );
    } else {
      throw new Error(`Unknown command: ${cmd}`);
    }
    console.log(JSON.stringify(out.data, null, 2));
    if (out.status >= 400) process.exit(1);
    return;
  }

  // Local direct mode: read-only commands skip lock; mutating commands enforce process lock
  // so local CLI never clobbers a live app-api/server.mjs sharing the same state dir.
  const isReadOnly = cmd === 'status' || cmd === 'logs';
  const runner = createIfaRunner();
  // One PauseController for both: FleetManager restores paused phones from the state dir into it,
  // and SomController must see those pauses before any tap/type/scroll.
  const pauseController = new PauseController();
  const somController = new SomController({ runner, pauseController });
  const fleet = new FleetManager({
    runner,
    pauseController,
    somController,
    enforceProcessLock: !isReadOnly,
    autoStartWorkers: !isReadOnly,
  });

  try {
    if (cmd === 'status') {
      const st = fleet.getStatus();
      console.log(asJson ? JSON.stringify(st, null, 2) : formatFleetBoard(st));
      return;
    }
    if (cmd === 'sync') {
      const res = await fleet.syncDevices();
      console.log(JSON.stringify(res, null, 2));
      if (!res.ok) process.exit(1);
      return;
    }
    if (cmd === 'register') {
      const udid = rest[0] || flags.udid;
      const network =
        flags['gateway-url'] || flags.region || flags.ip
          ? {
              gatewayCheckUrl: flags['gateway-url'] || null,
              expectedRegion: flags.region || null,
              expectedIp: flags.ip || null,
            }
          : null;
      const rec = fleet.registerDevice(
        {
          udid,
          alias: flags.alias || null,
          tags: flags.tags ? String(flags.tags).split(',').map((s) => s.trim()).filter(Boolean) : [],
          network,
        },
        { trustedOperator: true },
      );
      console.log(JSON.stringify({ ok: true, device: rec }, null, 2));
      return;
    }
    if (cmd === 'logs') {
      const dev = rest[0] || flags.device;
      const logs = fleet.readDeviceLogs(dev, { limit: Number(flags.limit || 50) });
      console.log(JSON.stringify({ ok: true, ...logs }, null, 2));
      return;
    }
    if (cmd === 'enqueue') {
      const workflow = loadWorkflowFromFlags(flags);
      const job = fleet.enqueue({
        device: flags.device || 'any_free',
        tag: flags.tag || null,
        workflow,
      });
      const finalJob = await fleet.waitForJob(job.jobId, { timeoutMs: Number(flags['wait-ms'] || LIMITS.fleetRunTimeoutMs) });
      console.log(JSON.stringify({ ok: finalJob.state === 'done', job: finalJob }, null, 2));
      if (finalJob.state !== 'done') process.exit(1);
      return;
    }
    if (cmd === 'canary') {
      const workflow = loadWorkflowFromFlags(flags);
      const out = await fleet.runCanary({
        device: flags.device || rest[0],
        workflow,
        runDoctor: !flags['no-doctor'],
        requireVerify: Boolean(flags['require-verify']),
      });
      console.log(JSON.stringify(out, null, 2));
      if (!out.ok) process.exit(1);
      return;
    }
    if (cmd === 'rollout') {
      const workflow = loadWorkflowFromFlags(flags);
      const out = fleet.rollout({
        canaryId: flags['canary-id'],
        workflow,
        devices: flags.devices ? String(flags.devices).split(',').map((s) => s.trim()).filter(Boolean) : null,
        tag: flags.tag || null,
        skipCanaryDevice: Boolean(flags['skip-canary']),
      });
      const settled = await Promise.all(
        out.jobs.map((j) => fleet.waitForJob(j.jobId, { timeoutMs: Number(flags['wait-ms'] || LIMITS.fleetRunTimeoutMs) })),
      );
      const allOk = settled.every((j) => j.state === 'done');
      console.log(JSON.stringify({ ...out, ok: allOk, results: settled }, null, 2));
      if (!allOk) process.exit(1);
      return;
    }
    if (cmd === 'pause') {
      const dev = rest[0] || flags.device;
      console.log(JSON.stringify({ ok: true, ...fleet.pauseDevice(dev, { reason: flags.reason }) }, null, 2));
      return;
    }
    if (cmd === 'resume') {
      const dev = rest[0] || flags.device;
      console.log(
        JSON.stringify(
          {
            ok: true,
            ...fleet.resumeDevice(dev, {
              action: flags.action || 'retry',
              confirmUnknown: Boolean(flags['confirm-unknown']),
            }),
          },
          null,
          2,
        ),
      );
      return;
    }

    throw new Error(`Unknown command: ${cmd}`);
  } finally {
    fleet.close();
  }
}

main().catch((err) => {
  console.error(JSON.stringify({ ok: false, error: { code: err.code || 'cli_error', message: err.message } }));
  process.exit(1);
});
