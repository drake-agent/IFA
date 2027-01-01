import test from 'node:test';
import assert from 'node:assert/strict';
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { spawn, spawnSync } from 'node:child_process';
import { once } from 'node:events';
import { heldRunner } from './held-runner.mjs';
import { FleetManager } from '../lib/fleet.mjs';
import { acquireProcessLock } from '../lib/fleet-store.mjs';
import { PauseController } from '../lib/pause.mjs';
import { SomController } from '../lib/som-controller.mjs';
import { JOB_TRANSITIONS, TERMINAL, setJobState } from '../lib/fleet-job-state.mjs';
import { createAppApiServer } from '../lib/http.mjs';
import { handleFleetRoute } from '../lib/http-fleet.mjs';
import { createAppApiMcpHandler } from '../lib/mcp.mjs';

const __dirname = dirname(fileURLToPath(import.meta.url));
const FLEET_CLI = resolve(__dirname, '..', 'fleet-cli.mjs');
const TEST_AUTH = { apiToken: 'test-api-token', confirmToken: 'test-confirm-token' };
const AUTH_HEADER = { authorization: `Bearer ${TEST_AUTH.apiToken}` };

function makeTempDir() {
  return mkdtempSync(join(tmpdir(), 'ifa-fleet-test-'));
}

test('one stuck iPhone auto-pauses with screenshot while other iPhones finish uninterrupted, then resumes cleanly', async () => {
  const dir = makeTempDir();
  try {
    let failPhone2Once = true;
    const executed = [];

    const runner = {
      async runRecipe(recipe, args, { udid }) {
        executed.push({ udid, recipe, step: args.step || null });
        await new Promise((r) => setTimeout(r, 15));
        if (udid === 'IPHONE-02' && recipe === 'step-b' && failPhone2Once) {
          failPhone2Once = false;
          return {
            ok: false,
            outcome: 'not_sent',
            error: { code: 'element_not_found', message: 'unexpected popup blocking button' },
          };
        }
        return { ok: true, outcome: 'done', outputs: { udid, recipe, ok: true } };
      },
      async screenshot({ outputPath }) {
        writeFileSync(outputPath, Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]));
        return { ok: true, path: outputPath };
      },
    };

    const fleet = new FleetManager({ runner, stateDir: dir });
    fleet.registerDevice({ udid: 'IPHONE-01', alias: 'phone-01', ready: true });
    fleet.registerDevice({ udid: 'IPHONE-02', alias: 'phone-02', ready: true });
    fleet.registerDevice({ udid: 'IPHONE-03', alias: 'phone-03', ready: true });

    const wf = {
      name: 'multi-step-post',
      steps: [
        { id: 'open', kind: 'script', recipe: 'step-a' },
        { id: 'publish', kind: 'script', recipe: 'step-b' },
      ],
    };

    const j1 = fleet.enqueue({ device: 'phone-01', workflow: wf });
    const j2 = fleet.enqueue({ device: 'phone-02', workflow: wf });
    const j2Followup = fleet.enqueue({ device: 'phone-02', workflow: { name: 'followup', recipe: 'step-a' } });
    const j3 = fleet.enqueue({ device: 'phone-03', workflow: wf });

    const [r1, r2, r3] = await Promise.all([
      fleet.waitForJob(j1.jobId),
      fleet.waitForJob(j2.jobId),
      fleet.waitForJob(j3.jobId),
    ]);

    // Phone 01 and Phone 03 finished completely despite Phone 02 getting stuck!
    assert.equal(r1.state, 'done');
    assert.equal(r3.state, 'done');
    assert.equal(r2.state, 'paused_stuck');
    // The pause is observable before the optional screenshot finishes.
    await new Promise((resolve) => setImmediate(resolve));
    const screenshotPath = fleet.getJob(j2.jobId).stuckScreenshotPath;
    assert.ok(screenshotPath && existsSync(screenshotPath));

    // Phone 02's follow-up job stays safely queued behind the stuck job.
    assert.equal(fleet.getJob(j2Followup.jobId).state, 'queued');

    // Status board reflects exact per-device isolation
    const board = fleet.getStatus();
    assert.equal(board.summary.total, 3);
    assert.equal(board.summary.paused, 1);
    assert.equal(board.summary.free, 2);
    const row2 = board.devices.find((d) => d.alias === 'phone-02');
    assert.equal(row2.state, 'paused');
    assert.equal(row2.queueDepth, 1);
    assert.ok(row2.activeJob.screenshotPath);

    // Per-device logs exist separately for each phone
    const logs2 = fleet.readDeviceLogs('phone-02');
    assert.ok(logs2.entries.some((e) => e.event === 'device_paused_stuck'));
    const logs1 = fleet.readDeviceLogs('phone-01');
    assert.ok(logs1.entries.some((e) => e.event === 'job_done'));
    assert.ok(!logs1.entries.some((e) => e.event === 'device_paused_stuck'));

    // Resume ONLY phone-02 with action='retry' -> finishes stuck job + queued follow-up
    const resumed = fleet.resumeDevice('phone-02', { action: 'retry' });
    assert.equal(resumed.paused, false);
    const [r2Done, r2FollowDone] = await Promise.all([
      fleet.waitForJob(j2.jobId),
      fleet.waitForJob(j2Followup.jobId),
    ]);
    assert.equal(r2Done.state, 'done');
    assert.equal(r2FollowDone.state, 'done');
    assert.equal(fleet.getStatus().summary.paused, 0);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('hybrid script -> vision recovery handles popup and mandatory verify confirms post went live', async () => {
  const dir = makeTempDir();
  try {
    let popupPresent = true;
    let visionCalled = 0;

    const runner = {
      async runRecipe(recipe) {
        if (recipe === 'tap-post' && popupPresent) {
          return { ok: false, outcome: 'not_sent', error: { code: 'selector_not_found', message: 'modal popup blocking' } };
        }
        return { ok: true, outcome: 'done', outputs: { tapped: true } };
      },
      async readScreen() {
        return {
          ok: true,
          apps: [{ bundle_id: 'com.example.social', name: 'Social' }],
          elements: [{ role: 'static_text', label: '게시 완료 · 방금 전' }],
        };
      },
    };

    const fleet = new FleetManager({
      runner,
      stateDir: dir,
      visionHandler: async ({ step }) => {
        visionCalled += 1;
        assert.equal(step.id, 'post');
        popupPresent = false;
        return { ok: true, retryStep: true };
      },
    });
    fleet.registerDevice({ udid: 'IPHONE-V1', alias: 'vision-phone', ready: true });

    // requireVerify=true rejects workflow without a verify step
    assert.throws(
      () =>
        fleet.enqueue({
          device: 'vision-phone',
          workflow: { name: 'no-verify', recipe: 'tap-post', requireVerify: true },
        }),
      (err) => err.code === 'verify_step_required',
    );

    const job = fleet.enqueue({
      device: 'vision-phone',
      workflow: {
        name: 'hybrid-publish',
        requireVerify: true,
        steps: [
          { id: 'post', kind: 'script', recipe: 'tap-post', fallback: 'vision' },
          { id: 'check-live', kind: 'verify', expectText: '게시 완료', retries: 1, delayMs: 5 },
        ],
      },
    });

    const settled = await fleet.waitForJob(job.jobId);
    assert.equal(settled.state, 'done');
    assert.equal(visionCalled, 1);
    assert.equal(settled.stepResults[0].via, 'vision+script');
    assert.equal(settled.stepResults[1].via, 'verify');
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('network IP stability gate pauses ONLY the phone whose IP changes mid-session', async () => {
  const dir = makeTempDir();
  try {
    const checks = { 'IPHONE-NET-1': 0, 'IPHONE-NET-2': 0 };
    const runner = {
      async runRecipe() {
        return { ok: true, outcome: 'done', outputs: { ok: true } };
      },
    };

    const fleet = new FleetManager({
      runner,
      stateDir: dir,
      captureScreenshotOnStuck: false,
      networkChecker: async ({ udid }) => {
        checks[udid] += 1;
        if (udid === 'IPHONE-NET-1') {
          return { ip: '203.0.113.41', region: 'KR' };
        }
        // Phone 2 changes IP mid-session!
        return checks[udid] === 1
          ? { ip: '203.0.113.55', region: 'KR' }
          : { ip: '198.51.100.99', region: 'KR' };
      },
    });

    fleet.registerDevice({ udid: 'IPHONE-NET-1', alias: 'net-1', ready: true, network: { expectedRegion: 'KR' } });
    fleet.registerDevice({ udid: 'IPHONE-NET-2', alias: 'net-2', ready: true, network: { expectedRegion: 'KR' } });

    const j1 = fleet.enqueue({ device: 'net-1', workflow: { name: 'check', recipe: 'noop' } });
    const j2 = fleet.enqueue({ device: 'net-2', workflow: { name: 'check', recipe: 'noop' } });

    const [r1, r2] = await Promise.all([fleet.waitForJob(j1.jobId), fleet.waitForJob(j2.jobId)]);
    assert.equal(r1.state, 'done');
    assert.equal(r1.sessionNetwork.stable, true);
    assert.equal(r2.state, 'paused_stuck');
    assert.equal(r2.error.code, 'ip_changed_mid_session');
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('canary gate requires 1-phone pass before rollout and one-change experiment pinpoints breaking change', async () => {
  // Real case: an operator runs `fleet-cli canary` with default flags on a healthy unlocked iPhone;
  // the Rust `ifa doctor` reports the required touch_input check as Skipped (so not ready) only when asked to skip it.
  const dir = makeTempDir();
  try {
    const doctorCalls = [];
    const runner = {
      async doctor(opts) {
        doctorCalls.push(opts);
        if (opts?.noTouchTest) return { ok: true, ready: false, failing: ['touch_input'] };
        return { ok: true, ready: true, failing: [] };
      },
      async runRecipe(recipe, args) {
        if (args.locale === 'broken-XX') {
          return { ok: false, outcome: 'not_sent', error: { code: 'locale_broke_ui', message: 'label mismatch' } };
        }
        return { ok: true, outcome: 'done', outputs: { ok: true } };
      },
      async readScreen() {
        return { ok: true, apps: [{ name: 'App' }], elements: [{ label: 'LIVE' }] };
      },
    };

    const fleet = new FleetManager({ runner, stateDir: dir, captureScreenshotOnStuck: false });
    fleet.registerDevice({ udid: 'IPHONE-C1', alias: 'canary-01', tags: ['canary'], ready: true });
    fleet.registerDevice({ udid: 'IPHONE-C2', alias: 'farm-02', tags: ['prod'], ready: true });
    fleet.registerDevice({ udid: 'IPHONE-C3', alias: 'farm-03', tags: ['prod'], ready: true });

    const workflow = {
      name: 'daily-task',
      steps: [
        { id: 'act', kind: 'script', recipe: 'do-work', args: { locale: 'ko-KR' } },
        { id: 'ver', kind: 'verify', expectText: 'LIVE', retries: 0 },
      ],
    };

    // Rollout without canary fails
    assert.throws(() => fleet.rollout({ workflow }), (err) => err.code === 'canary_required');

    // Run canary on 1 phone first
    const canaryRes = await fleet.runCanary({ device: 'canary-01', workflow, requireVerify: true });
    assert.equal(canaryRes.ok, true);
    assert.ok(canaryRes.canary.canaryId);
    assert.equal(doctorCalls.length, 1);
    assert.equal(doctorCalls[0].udid, 'IPHONE-C1');
    assert.equal(doctorCalls[0].noTouchTest, false);

    // Modifying workflow after canary fails with canary_hash_mismatch
    assert.throws(
      () =>
        fleet.rollout({
          canaryId: canaryRes.canary.canaryId,
          workflow: { ...workflow, name: 'tampered-workflow' },
        }),
      (err) => err.code === 'canary_hash_mismatch',
    );

    // Rollout identical workflow to prod fleet (skipping canary phone)
    const rollout = fleet.rollout({
      canaryId: canaryRes.canary.canaryId,
      workflow,
      skipCanaryDevice: true,
    });
    assert.equal(rollout.ok, true);
    assert.equal(rollout.count, 2);
    const settled = await Promise.all(rollout.jobs.map((j) => fleet.waitForJob(j.jobId)));
    assert.ok(settled.every((j) => j.state === 'done'));

    // One-change-at-a-time experiment runner
    const exp = await fleet.runExperiment({
      device: 'canary-01',
      workflow,
      changes: [
        { label: 'timezone=Asia/Tokyo', patchArgs: { tz: 'Asia/Tokyo' } },
        { label: 'locale=broken-XX', patchArgs: { locale: 'broken-XX' } },
        { label: 'never-reached', patchArgs: { tz: 'UTC' } },
      ],
    });
    assert.equal(exp.ok, false);
    assert.equal(exp.failedAt, 'locale=broken-XX');
    assert.equal(exp.runs.length, 3); // baseline ok, tz ok, broken-XX failed -> stopped
    assert.equal(exp.runs[0].ok, true);
    assert.equal(exp.runs[1].ok, true);
    assert.equal(exp.runs[2].ok, false);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('canary rejects a genuinely not-ready phone at doctor without enqueueing, and runDoctor:false skips doctor', async () => {
  // Real case: the canary iPhone is locked, so `ifa doctor` reports ready:false with failing ['lock'] whatever the flags.
  const dir = makeTempDir();
  try {
    let doctorCount = 0;
    let recipeCount = 0;
    const runner = {
      async doctor() {
        doctorCount += 1;
        return { ok: true, ready: false, failing: ['lock'] };
      },
      async runRecipe() {
        recipeCount += 1;
        return { ok: true, outcome: 'done', outputs: { ok: true } };
      },
    };
    const fleet = new FleetManager({ runner, stateDir: dir, captureScreenshotOnStuck: false });
    fleet.registerDevice({ udid: 'IPHONE-L1', alias: 'locked-01', tags: ['canary'], ready: true });
    const workflow = { name: 'locked-wf', steps: [{ id: 'act', kind: 'script', recipe: 'do-work' }] };

    const res = await fleet.runCanary({ device: 'locked-01', workflow });
    assert.equal(res.ok, false);
    assert.equal(res.stage, 'doctor');
    assert.equal(res.error.code, 'doctor_not_ready');
    assert.equal(doctorCount, 1);
    assert.equal(fleet.jobs.size, 0);
    assert.equal(recipeCount, 0);

    const skipped = await fleet.runCanary({ device: 'locked-01', workflow, runDoctor: false });
    assert.equal(skipped.ok, true);
    assert.equal(skipped.canary.doctorChecked, false);
    assert.equal(doctorCount, 1);
    assert.equal(recipeCount, 1);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

function fleetSnapshot(dir) {
  const paths = ['devices.json', 'state.json', 'fleet.lock', ...readdirSync(join(dir, 'logs')).map((name) => join('logs', name))];
  return Object.fromEntries(paths.map((name) => {
    const path = join(dir, name);
    return [name, existsSync(path) ? readFileSync(path, 'utf8') : null];
  }));
}

test('fleet log lookups reject a mistyped alias without registering a ready device or writing logs', async (t) => {
  const stateDir = makeTempDir();
  t.after(() => rmSync(stateDir, { recursive: true, force: true }));
  const fleet = new FleetManager({ stateDir, enforceProcessLock: true });
  fleet.registerDevice({ udid: 'device-a', alias: 'phone-01' });
  fleet.registerDevice({ udid: 'device-b', alias: 'phone-02' });
  const before = fleetSnapshot(stateDir);
  const cli = await runLocalFleetCli(['logs', 'phone-2'], { stateDir, bin: makeFakeIfa(stateDir).bin });
  assert.equal(cli.code, 1);
  assert.equal(JSON.parse(cli.err).error.code, 'device_not_found');
  assert.throws(() => fleet.readDeviceLogs('phone-2'), { code: 'device_not_found', status: 404 });
  const url = new URL('http://localhost/v1/fleet/devices/phone-2/logs');
  await assert.rejects(handleFleetRoute({ method: 'GET', pathname: url.pathname, url, fleet }), {
    code: 'device_not_found', status: 404,
  });
  const mcp = createAppApiMcpHandler({ runner: {}, fleet });
  const reply = await mcp.handleMessage({
    jsonrpc: '2.0',
    id: 1,
    method: 'tools/call',
    params: { name: 'fleet_logs', arguments: { device: 'phone-2' } },
  });
  assert.equal(reply.result.isError, true);
  assert.equal(JSON.parse(reply.result.content[0].text).error.code, 'device_not_found');
  assert.equal(fleet.readDeviceLogs('DEVICE-B').alias, 'phone-02');
  assert.equal(fleet.getStatus().summary.total, 2);
  assert.deepEqual(fleetSnapshot(stateDir), before);
  fleet.close();
});

test('read-only status keeps only jobs updated during the live lock session running', (t) => {
  const stateDir = makeTempDir();
  t.after(() => rmSync(stateDir, { recursive: true, force: true }));
  const owner = new FleetManager({ stateDir, enforceProcessLock: true });
  const { startedAt } = JSON.parse(readFileSync(owner.lockPath));
  const jobs = ['current', 'stale'].map((udid, i) => {
    owner.registerDevice({ udid });
    return {
      udid, jobId: udid, state: 'running', currentStepIndex: 0,
      workflow: { name: 'demo', steps: [{ recipe: 'demo' }] },
      updatedAt: new Date(Date.parse(startedAt) - i).toISOString(),
    };
  });
  writeFileSync(owner.statePath, JSON.stringify({ jobs, activeJobs: { current: 'current', stale: 'stale' }, paused: {} }));
  const before = fleetSnapshot(stateDir);
  const reader = new FleetManager({ stateDir, autoStartWorkers: false });
  assert.equal(reader.getJob('current').state, 'running');
  assert.equal(reader.getJob('stale').state, 'paused_stuck');
  assert.equal(reader.getJob('stale').stuckOutcomeUnknown, true);
  assert.equal(reader.getStatus().summary.paused, 1);
  reader.close();
  assert.deepEqual(fleetSnapshot(stateDir), before);
  owner.close();

  const offline = new FleetManager({ stateDir, autoStartWorkers: false });
  assert.equal(offline.getJob('current').state, 'paused_stuck');
  assert.equal(offline.getStatus().summary.paused, 2);
  const restarted = new FleetManager({ stateDir, enforceProcessLock: true });
  assert.equal(restarted.getJob('current').stuckReason, 'interrupted_before_completion');
  restarted.close();
});

test('fleet persists state across restarts and safely marks crash-interrupted jobs as paused_stuck', () => {
  const dir = makeTempDir();
  try {
    const f1 = new FleetManager({ runner: {}, stateDir: dir });
    f1.registerDevice({ udid: 'IPHONE-CRASH', alias: 'crash-01', ready: true });
    // Simulate a job that was mid-flight when the server crashed
    writeFileSync(
      join(dir, 'state.json'),
      JSON.stringify({
        version: 1,
        jobs: [
          {
            jobId: 'job_inflight',
            udid: 'IPHONE-CRASH',
            alias: 'crash-01',
            workflow: { name: 'send', steps: [{ id: 's1', kind: 'script', recipe: 'x', args: {} }] },
            state: 'running',
            currentStepIndex: 0,
            stepResults: [],
          },
        ],
        deviceQueues: { 'iphone-crash': [] },
        activeJobs: { 'iphone-crash': 'job_inflight' },
        paused: {},
        canaries: [],
      }),
    );

    const f2 = new FleetManager({ runner: {}, stateDir: dir });
    const recovered = f2.getJob('job_inflight');
    assert.equal(recovered.state, 'paused_stuck');
    assert.equal(recovered.stuckReason, 'interrupted_before_completion');
    assert.equal(f2.pauseController.status('IPHONE-CRASH').paused, true);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('HTTP /v1/fleet/*, MCP fleet_* tools, and fleet-cli.mjs --server work end-to-end', async () => {
  const dir = makeTempDir();
  const runner = {
    async listDevices() {
      return {
        ok: true,
        devices: [
          { udid: 'IPHONE-HTTP-1', ready: true, connection: 'usb', model: 'iPhone16,1', ios_version: '18.2' },
          { udid: 'IPHONE-HTTP-2', ready: true, connection: 'wifi', model: 'iPhone15,2', ios_version: '18.2' },
        ],
      };
    },
    async doctor() {
      return { ok: true, ready: true };
    },
    async runRecipe(recipe, args, { udid }) {
      return { ok: true, outcome: 'done', outputs: { udid, recipe, args } };
    },
  };

  const { server, fleet } = createAppApiServer({
    runner,
    ...TEST_AUTH,
    fleetOptions: { stateDir: dir, captureScreenshotOnStuck: false },
  });

  await new Promise((r) => server.listen(0, '127.0.0.1', r));
  const { port } = server.address();
  const baseUrl = `http://127.0.0.1:${port}`;

  try {
    // 1) Sync devices via HTTP
    const syncRes = await fetch(`${baseUrl}/v1/fleet/devices/sync`, { method: 'POST', headers: AUTH_HEADER });
    assert.equal(syncRes.status, 200);
    const syncBody = await syncRes.json();
    assert.equal(syncBody.count, 2);

    // 2) Enqueue job via HTTP & wait
    const jobRes = await fetch(`${baseUrl}/v1/fleet/jobs`, {
      method: 'POST',
      headers: { 'content-type': 'application/json', ...AUTH_HEADER },
      body: JSON.stringify({ device: 'any_free', workflow: { name: 'ping-job', recipe: 'demo' }, waitMs: 5000 }),
    });
    assert.equal(jobRes.status, 200);
    const jobBody = await jobRes.json();
    assert.equal(jobBody.job.state, 'done');

    // 3) Run fleet-cli.mjs status --server
    const cliOut = await new Promise((resolveCli, rejectCli) => {
      const child = spawn(process.execPath, [FLEET_CLI, 'status', '--server', baseUrl, '--token', TEST_AUTH.apiToken], { stdio: ['ignore', 'pipe', 'pipe'] });
      let out = '';
      let err = '';
      child.stdout.on('data', (c) => (out += c.toString('utf8')));
      child.stderr.on('data', (c) => (err += c.toString('utf8')));
      child.on('close', (code) => (code === 0 ? resolveCli(out) : rejectCli(new Error(err || `exit ${code}`))));
    });
    assert.match(cliOut, /FLEET LOG/);
    assert.match(cliOut, /phone-01/);
    assert.match(cliOut, /phone-02/);

    // 4) MCP fleet_* tools work against the same FleetManager
    const mcp = createAppApiMcpHandler({ runner, fleet });
    const stReply = await mcp.handleMessage({
      jsonrpc: '2.0',
      id: 101,
      method: 'tools/call',
      params: { name: 'fleet_status', arguments: {} },
    });
    assert.equal(stReply.result.isError, false);
    const stJson = JSON.parse(stReply.result.content[0].text);
    assert.equal(stJson.summary.total, 2);

    const canaryReply = await mcp.handleMessage({
      jsonrpc: '2.0',
      id: 102,
      method: 'tools/call',
      params: {
        name: 'fleet_canary',
        arguments: { device: 'phone-01', workflow: { name: 'mcp-wf', recipe: 'demo' } },
      },
    });
    assert.equal(canaryReply.result.isError, false);
    const canaryId = JSON.parse(canaryReply.result.content[0].text).canary.canaryId;

    const rolloutReply = await mcp.handleMessage({
      jsonrpc: '2.0',
      id: 103,
      method: 'tools/call',
      params: {
        name: 'fleet_rollout',
        arguments: { canary_id: canaryId, workflow: { name: 'mcp-wf', recipe: 'demo' } },
      },
    });
    assert.equal(rolloutReply.result.isError, false);
    assert.equal(JSON.parse(rolloutReply.result.content[0].text).count, 2);
  } finally {
    await new Promise((r) => server.close(r));
    rmSync(dir, { recursive: true, force: true });
  }
});

test('security: blocks kakao-send-confirm, recipe path traversal, inline code, stepId traversal, and untrusted gateway URLs', async () => {
  const dir = makeTempDir();
  try {
    const capturedPaths = [];
    const runner = {
      async runRecipe() {
        return { ok: false, outcome: 'not_sent', error: { code: 'boom', message: 'fail' } };
      },
      async screenshot({ outputPath }) {
        capturedPaths.push(outputPath);
        writeFileSync(outputPath, Buffer.from([0x89, 0x50, 0x4e, 0x47]));
        return { ok: true, path: outputPath };
      },
    };
    const fleet = new FleetManager({ runner, stateDir: dir });
    fleet.registerDevice({ udid: 'IPHONE-SEC', alias: 'sec-01', ready: true });

    // KakaoTalk confirm recipe blocked in Fleet
    assert.throws(
      () => fleet.enqueue({ device: 'sec-01', workflow: { recipe: 'kakao-send-confirm', args: { confirmed: true } } }),
      (err) => err.code === 'recipe_blocked_in_fleet',
    );

    // Recipe name traversal rejected
    assert.throws(
      () => fleet.enqueue({ device: 'sec-01', workflow: { recipe: '../../etc/passwd' } }),
      (err) => err.code === 'invalid_request',
    );

    // Inline code disabled by default
    assert.throws(
      () => fleet.enqueue({ device: 'sec-01', workflow: { code: 'return 1;' } }),
      (err) => err.code === 'inline_code_disabled',
    );

    // Untrusted gatewayCheckUrl blocked by default (SSRF guard)
    assert.throws(
      () =>
        fleet.registerDevice({
          udid: 'IPHONE-SSRF',
          network: { gatewayCheckUrl: 'http://169.254.169.254/latest/meta-data' },
        }),
      (err) => err.code === 'gateway_url_not_allowed',
    );

    // Caller-controlled step.id with path traversal cannot escape artifactsDir
    const job = fleet.enqueue({
      device: 'sec-01',
      workflow: {
        name: 'traversal-test',
        steps: [{ id: '../../../../tmp/pwned', kind: 'script', recipe: 'safe-demo' }],
      },
    });
    const settled = await fleet.waitForJob(job.jobId);
    assert.equal(settled.state, 'paused_stuck');
    assert.equal(capturedPaths.length, 1);
    assert.ok(capturedPaths[0].startsWith(join(dir, 'artifacts')));
    assert.ok(!capturedPaths[0].includes('..'));
    assert.ok(!capturedPaths[0].includes('pwned'));
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('retry after end-of-session network failure does NOT re-execute already-succeeded step and clears stale error', async () => {
  const dir = makeTempDir();
  try {
    let execCount = 0;
    let netCall = 0;
    const runner = {
      async runRecipe() {
        execCount += 1;
        return { ok: true, outcome: 'done', outputs: { posted: true } };
      },
    };
    const fleet = new FleetManager({
      runner,
      stateDir: dir,
      captureScreenshotOnStuck: false,
      networkChecker: async ({ stage }) => {
        netCall += 1;
        if (stage === 'start') return { ip: '203.0.113.41', region: 'KR' };
        // First end check fails (missing region), second end check succeeds!
        if (netCall === 2) return { ip: '203.0.113.41', region: null };
        return { ip: '203.0.113.41', region: 'KR' };
      },
    });
    fleet.registerDevice({ udid: 'IPHONE-NO-DUP', alias: 'nodup-01', ready: true, network: { expectedRegion: 'KR' } });

    const job = fleet.enqueue({ device: 'nodup-01', workflow: { name: 'post-once', recipe: 'post-item' } });
    const stuck = await fleet.waitForJob(job.jobId);
    assert.equal(stuck.state, 'paused_stuck');
    assert.equal(stuck.error.code, 'region_missing');
    assert.equal(execCount, 1);

    // Resume with retry -> must NOT re-run step 0 (execCount stays 1!)
    fleet.resumeDevice('nodup-01', { action: 'retry' });
    const done = await fleet.waitForJob(job.jobId);
    assert.equal(done.state, 'done');
    assert.equal(execCount, 1);
    assert.equal(done.error, null);
    assert.equal(done.stuckScreenshotPath, null);
    assert.equal(done.previousErrors.length, 1);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('a pause during the verify retry delay holds the job before another search', async (t) => {
  const stateDir = makeTempDir();
  t.after(() => rmSync(stateDir, { recursive: true, force: true }));
  const device = 'phone-a';
  let calls = 0;
  const fleet = new FleetManager({
    stateDir,
    runner: { async runRecipe() {
      if (++calls === 1) setTimeout(() => fleet.pauseDevice(device), 0);
      return { ok: true, outputs: { verified: calls > 1 } };
    } },
  });
  const verify = { kind: 'verify', recipe: 'coupang-search', args: { query: 'soap' }, retries: 1, delayMs: 20 };
  const { jobId } = fleet.enqueue({ device, workflow: { steps: [verify] } });
  const held = await fleet.waitForJob(jobId);
  assert.equal(calls, 1);
  assert.equal(held.state, 'paused_stuck');
  assert.equal(held.heldByPause, true);
  assert.equal(held.stuckOutcomeUnknown, false);
  assert.equal(fleet.pauseController.status(device).paused, true);
  fleet.resumeDevice(device);
  assert.equal((await fleet.waitForJob(jobId)).state, 'done');
  assert.equal(calls, 2);
});

test('verify enforces concrete condition, explicit verified=true, never retries outcome=unknown, and experiment stops safely', async () => {
  const dir = makeTempDir();
  try {
    let verifyCalls = 0;
    let mode = 'empty_output';
    const runner = {
      async runRecipe(recipe) {
        if (recipe === 'check-live') {
          verifyCalls += 1;
          if (mode === 'empty_output') return { ok: true, outcome: 'done', outputs: {} };
          if (mode === 'unknown') {
            return { ok: false, outcome: 'unknown', error: { code: 'daemon_timeout', message: 'timed out' } };
          }
          return { ok: true, outcome: 'done', outputs: { verified: true } };
        }
        return { ok: true, outcome: 'done', outputs: { ok: true } };
      },
    };
    const fleet = new FleetManager({ runner, stateDir: dir, captureScreenshotOnStuck: false });
    fleet.registerDevice({ udid: 'IPHONE-VER', alias: 'ver-01', ready: true });

    // Empty verify step rejected
    assert.throws(
      () =>
        fleet.enqueue({
          device: 'ver-01',
          workflow: { name: 'empty-ver', requireVerify: true, steps: [{ id: 'v', kind: 'verify' }] },
        }),
      (err) => err.code === 'verify_condition_required',
    );

    // Unsupported SoM action rejected
    assert.throws(
      () =>
        fleet.enqueue({
          device: 'ver-01',
          workflow: { name: 'bad-som', steps: [{ id: 's', kind: 'som', action: 'delete_all' }] },
        }),
      (err) => err.code === 'invalid_request',
    );

    // Recipe verify returning `{}` without explicit verified:true fails
    const jEmpty = fleet.enqueue({
      device: 'ver-01',
      workflow: { name: 'empty-out', steps: [{ id: 'v', kind: 'verify', recipe: 'check-live', retries: 0 }] },
    });
    const rEmpty = await fleet.waitForJob(jEmpty.jobId);
    assert.equal(rEmpty.state, 'paused_stuck');
    fleet.resumeDevice('ver-01', { action: 'abort' });

    // outcome=unknown in verify must NOT retry even when retries=3, and requires confirmUnknown=true to retry
    verifyCalls = 0;
    mode = 'unknown';
    const jUnk = fleet.enqueue({
      device: 'ver-01',
      workflow: { name: 'unk-ver', steps: [{ id: 'v', kind: 'verify', recipe: 'check-live', retries: 3, delayMs: 1 }] },
    });
    const rUnk = await fleet.waitForJob(jUnk.jobId);
    assert.equal(rUnk.state, 'paused_stuck');
    assert.equal(verifyCalls, 1);
    assert.equal(rUnk.stuckOutcomeUnknown, true);

    assert.throws(
      () => fleet.resumeDevice('ver-01', { action: 'retry' }),
      (err) => err.code === 'unknown_outcome_confirmation_required',
    );
    fleet.resumeDevice('ver-01', { action: 'abort' });

    // Experiment stops safely on outcome=unknown and does NOT auto-resume or run subsequent changes
    let change2Applied = false;
    mode = 'unknown';
    const exp = await fleet.runExperiment({
      device: 'ver-01',
      workflow: { name: 'exp', steps: [{ id: 'v', kind: 'verify', recipe: 'check-live', retries: 2, delayMs: 1 }] },
      stopOnFail: false,
      changes: [
        {
          label: 'should-not-run',
          apply: () => {
            change2Applied = true;
          },
        },
      ],
    });
    assert.equal(exp.ok, false);
    assert.equal(exp.stoppedForSafety, true);
    assert.equal(change2Applied, false);
    assert.equal(fleet.pauseController.status('IPHONE-VER').paused, true);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('worker exceptions pause cleanly without hanging waiters, recovered queued jobs auto-start, and legacy resume + shared CallQueue serialize cleanly', async () => {
  const dir = makeTempDir();
  try {
    let throwOnce = true;
    const timeline = [];
    const runner = {
      async runRecipe(recipe) {
        if (throwOnce && recipe === 'throws') {
          throwOnce = false;
          throw new Error('unexpected runner crash');
        }
        timeline.push(`start:${recipe}`);
        await new Promise((r) => setTimeout(r, 25));
        timeline.push(`end:${recipe}`);
        return { ok: true, outcome: 'done', outputs: { ok: true } };
      },
      async readScreen() {
        timeline.push('start:som-read');
        await new Promise((r) => setTimeout(r, 25));
        timeline.push('end:som-read');
        return { ok: true, screen: { width: 390, height: 844 }, apps: [], elements: [] };
      },
      async screenshot() {
        return { ok: false };
      },
    };

    const { server, fleet, queue } = createAppApiServer({
      runner,
      ...TEST_AUTH,
      fleetOptions: { stateDir: dir, captureScreenshotOnStuck: false },
    });
    await new Promise((r) => server.listen(0, '127.0.0.1', r));
    const { port } = server.address();
    const baseUrl = `http://127.0.0.1:${port}`;

    try {
      fleet.registerDevice({ udid: 'IPHONE-EXC', alias: 'exc-01', ready: true });

      // 1) Thrown exception transitions cleanly to paused_stuck and resolves waitForJob immediately
      const jThrow = fleet.enqueue({ device: 'exc-01', workflow: { name: 'boom', recipe: 'throws' } });
      const rThrow = await fleet.waitForJob(jThrow.jobId, { timeoutMs: 2000 });
      assert.equal(rThrow.state, 'paused_stuck');
      assert.equal(rThrow.error.code, 'worker_exception');

      // 2) Legacy POST /v1/devices/:udid/resume delegates cleanly to Fleet (requires confirmUnknown for exception)
      const legacyRefused = await fetch(`${baseUrl}/v1/devices/IPHONE-EXC/resume`, {
        method: 'POST',
        headers: { 'content-type': 'application/json', ...AUTH_HEADER },
        body: JSON.stringify({}),
      });
      assert.equal(legacyRefused.status, 409);

      const legacyOk = await fetch(`${baseUrl}/v1/devices/IPHONE-EXC/resume`, {
        method: 'POST',
        headers: { 'content-type': 'application/json', ...AUTH_HEADER },
        body: JSON.stringify({ action: 'retry', confirmUnknown: true }),
      });
      assert.equal(legacyOk.status, 200);
      const rRecovered = await fleet.waitForJob(jThrow.jobId, { timeoutMs: 2000 });
      assert.equal(rRecovered.state, 'done');

      // 3) Shared CallQueue serializes Fleet job and legacy queue.enqueue on the same UDID (no interleaving!)
      timeline.length = 0;
      const jSer = fleet.enqueue({ device: 'exc-01', workflow: { name: 'ser', recipe: 'work' } });
      const legacyCall = queue.enqueue({ app: 'som', action: 'observe', udid: 'IPHONE-EXC', waitMs: 5000 }, async () => {
        await runner.readScreen();
        return { state: 'succeeded', answer: {} };
      });
      await Promise.all([fleet.waitForJob(jSer.jobId), legacyCall]);
      assert.equal(timeline.length, 4);
      // Either [start:work, end:work, start:som-read, end:som-read] OR reversed — never interleaved!
      assert.equal(timeline[0].replace('start:', ''), timeline[1].replace('end:', ''));
      assert.equal(timeline[2].replace('start:', ''), timeline[3].replace('end:', ''));
    } finally {
      await new Promise((r) => server.close(r));
    }

    // 4) Persisted queued job auto-starts when a fresh FleetManager boots
    writeFileSync(
      join(dir, 'state.json'),
      JSON.stringify({
        version: 1,
        jobs: [
          {
            jobId: 'job_persisted_q',
            udid: 'IPHONE-EXC',
            alias: 'exc-01',
            workflow: {
              name: 'boot-drain',
              checkNetwork: false,
              checkEveryStep: false,
              pauseOnError: true,
              steps: [{ id: 's1', kind: 'script', recipe: 'boot-ok', args: {} }],
            },
            state: 'queued',
            currentStepIndex: 0,
            stepResults: [],
          },
        ],
        deviceQueues: { 'iphone-exc': ['job_persisted_q'] },
        activeJobs: {},
        paused: {},
        canaries: [],
      }),
    );
    const booted = new FleetManager({ runner, stateDir: dir, captureScreenshotOnStuck: false });
    const drained = await booted.waitForJob('job_persisted_q', { timeoutMs: 2000 });
    assert.equal(drained.state, 'done');
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('canary hash binds checkNetwork policy, rollout deduplicates alias/UDID and rejects empty devices array, and missing visionHandler fails explicitly', async () => {
  const dir = makeTempDir();
  try {
    const runner = {
      async doctor() {
        return { ok: true, ready: true };
      },
      async runRecipe(recipe) {
        if (recipe === 'needs-vision') {
          return { ok: false, outcome: 'not_sent', error: { code: 'popup', message: 'popup' } };
        }
        return { ok: true, outcome: 'done', outputs: { ok: true } };
      },
    };
    const fleet = new FleetManager({ runner, stateDir: dir, captureScreenshotOnStuck: false });
    fleet.registerDevice({ udid: 'IPHONE-D1', alias: 'dup-1', ready: true });
    fleet.registerDevice({ udid: 'IPHONE-D2', alias: 'dup-2', ready: true });

    const wf = { name: 'net-bound', recipe: 'ok-demo', checkNetwork: true };
    const canary = await fleet.runCanary({ device: 'dup-1', workflow: wf });
    assert.equal(canary.ok, true);

    // Turning off checkNetwork after canary must fail hash check
    assert.throws(
      () => fleet.rollout({ canaryId: canary.canary.canaryId, workflow: { ...wf, checkNetwork: false } }),
      (err) => err.code === 'canary_hash_mismatch',
    );

    // Explicit empty devices array rejected
    assert.throws(
      () => fleet.rollout({ canaryId: canary.canary.canaryId, workflow: wf, devices: [] }),
      (err) => err.code === 'invalid_request',
    );

    // Passing both alias and UDID for same phone deduplicates to 1 job
    const dedup = fleet.rollout({
      canaryId: canary.canary.canaryId,
      workflow: wf,
      devices: ['dup-2', 'IPHONE-D2', 'iphone-d2'],
    });
    assert.equal(dedup.count, 1);
    await fleet.waitForJob(dedup.jobs[0].jobId);

    // fallback: 'vision' without visionHandler fails explicitly with vision_handler_not_configured
    const jVis = fleet.enqueue({
      device: 'dup-1',
      workflow: { name: 'vis', steps: [{ id: 's1', kind: 'script', recipe: 'needs-vision', fallback: 'vision' }] },
    });
    const rVis = await fleet.waitForJob(jVis.jobId);
    assert.equal(rVis.state, 'paused_stuck');
    assert.equal(rVis.error.code, 'vision_handler_not_configured');
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('fleet job moves follow JOB_TRANSITIONS: every row succeeds, every other move throws', () => {
  for (const { from, to, why } of JOB_TRANSITIONS) {
    const job = { state: from };
    setJobState(job, to, why);
    assert.equal(job.state, to, `${from} -> ${to} (${why})`);
  }
  const states = new Set(JOB_TRANSITIONS.flatMap(({ from, to }) => [from, to]));
  for (const from of [...states, 'cancelled']) {
    for (const to of [...states, 'cancelled']) {
      if (JOB_TRANSITIONS.some((r) => r.from === from && r.to === to)) continue;
      const job = { state: from };
      assert.throws(() => setJobState(job, to, 'test'), (err) => err.message.includes(`${from} -> ${to}`));
      assert.equal(job.state, from);
    }
  }
  for (const [from, to] of [['done', 'running'], ['failed', 'queued'], ['queued', 'done']]) {
    assert.throws(() => setJobState({ state: from }, to, 'test'));
  }
});

test('fleet job lifecycle: every state is reachable from queued and TERMINAL is {done, failed}', () => {
  for (const { from } of JOB_TRANSITIONS) {
    assert.ok(from === 'queued' || JOB_TRANSITIONS.some((r) => r.to === from), `${from} has no inbound row`);
  }
  assert.deepEqual([...TERMINAL].sort(), ['done', 'failed']);
  assert.ok(Object.isFrozen(TERMINAL));
});

test('fleet job state is only written by setJobState and no cancelled state remains', () => {
  for (const name of ['fleet.mjs', 'fleet-state.mjs', 'fleet-status.mjs', 'fleet-network.mjs', 'fleet-verify.mjs', 'fleet-job-state.mjs']) {
    const src = readFileSync(resolve(__dirname, '..', 'lib', name), 'utf8');
    assert.doesNotMatch(src, /cancelled/, `${name} mentions cancelled`);
    const writes = src.split('\n').filter((line) => /\.state\s*=[^=]/.test(line));
    const allowed = name === 'fleet-job-state.mjs' ? ['  job.state = next;'] : [];
    assert.deepEqual(writes, allowed, `${name} writes job state outside setJobState`);
  }
});

function makeSomFleet(dir, runner, somStore) {
  const pauseController = new PauseController();
  const somController = new SomController({ runner, pauseController, ...(somStore ? { somStore } : {}) });
  const fleet = new FleetManager({ runner, stateDir: dir, captureScreenshotOnStuck: false, pauseController, somController });
  fleet.registerDevice({ udid: 'IPHONE-SOM', alias: 'som-01', ready: true });
  return fleet;
}

function rejectsPlainRetry(fleet) {
  assert.throws(
    () => fleet.resumeDevice('som-01', { action: 'retry' }),
    (err) => err.code === 'unknown_outcome_confirmation_required',
  );
}

test('SoM type with runner outcome=unknown pauses outcome-unknown and needs confirmUnknown to retry', async () => {
  const dir = makeTempDir();
  try {
    let typeCalls = 0;
    const runner = {
      async typeText() {
        typeCalls += 1;
        if (typeCalls === 1) {
          return { ok: false, outcome: 'unknown', error: { code: 'type_not_verified', message: 'field not readable' } };
        }
        return { ok: true, outcome: 'done', value_changed: true };
      },
    };
    const fleet = makeSomFleet(dir, runner);
    const job = fleet.enqueue({
      device: 'som-01',
      workflow: { name: 'som-type', steps: [{ id: 't', kind: 'som', action: 'type', text: 'hello', submit: true }] },
    });
    const stuck = await fleet.waitForJob(job.jobId);
    assert.equal(stuck.state, 'paused_stuck');
    assert.equal(stuck.stuckOutcomeUnknown, true);
    assert.equal(stuck.error.outcomeUnknown, true);
    assert.equal(stuck.error.code, 'type_not_verified');

    rejectsPlainRetry(fleet);
    assert.equal(typeCalls, 1);

    fleet.resumeDevice('som-01', { action: 'retry', confirmUnknown: true });
    const done = await fleet.waitForJob(job.jobId);
    assert.equal(done.state, 'done');
    assert.equal(typeCalls, 2);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('SoM type whose focus tap returns outcome=unknown pauses outcome-unknown and never types', async () => {
  const dir = makeTempDir();
  try {
    let typeCalls = 0;
    const mark = { ref: '@e1', label: 'Message', guarded: false, center: { x: 10, y: 20 } };
    const somStore = {
      resolveTarget: () => ({ ok: true, mark }),
      invalidate() {},
    };
    const runner = {
      async tapPoint() {
        return { ok: false, outcome: 'unknown', error: { code: 'tap_not_verified', message: 'tap not confirmed' } };
      },
      async typeText() {
        typeCalls += 1;
        return { ok: true, outcome: 'done' };
      },
    };
    const fleet = makeSomFleet(dir, runner, somStore);
    const job = fleet.enqueue({
      device: 'som-01',
      workflow: {
        name: 'som-focus-type',
        steps: [{ id: 't', kind: 'som', action: 'type', target: '@e1', text: 'hello', submit: true }],
      },
    });
    const stuck = await fleet.waitForJob(job.jobId);
    assert.equal(stuck.state, 'paused_stuck');
    assert.equal(stuck.stuckOutcomeUnknown, true);
    rejectsPlainRetry(fleet);
    assert.equal(typeCalls, 0);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('SoM scroll with runner outcome=unknown pauses outcome-unknown; not_sent or missing outcome still allows plain retry', async () => {
  const dir = makeTempDir();
  try {
    let scrollResult = { ok: false, outcome: 'unknown', error: { code: 'scroll_failed', message: 'no reply' } };
    const runner = {
      async scroll() {
        return scrollResult;
      },
    };
    const fleet = makeSomFleet(dir, runner);
    const steps = [{ id: 's', kind: 'som', action: 'scroll', observeAfter: false }];

    const j1 = fleet.enqueue({ device: 'som-01', workflow: { name: 'som-scroll-unknown', steps } });
    const s1 = await fleet.waitForJob(j1.jobId);
    assert.equal(s1.state, 'paused_stuck');
    assert.equal(s1.stuckOutcomeUnknown, true);
    rejectsPlainRetry(fleet);
    fleet.resumeDevice('som-01', { action: 'abort' });

    for (const failure of [
      { ok: false, outcome: 'not_sent', error: { code: 'scroll_failed', message: 'daemon down' } },
      { ok: false, error: { code: 'scroll_failed', message: 'daemon down' } },
    ]) {
      scrollResult = failure;
      const job = fleet.enqueue({ device: 'som-01', workflow: { name: 'som-scroll-not-sent', steps } });
      const stuck = await fleet.waitForJob(job.jobId);
      assert.equal(stuck.state, 'paused_stuck');
      assert.equal(stuck.stuckOutcomeUnknown, false);
      scrollResult = { ok: true, outcome: 'done' };
      fleet.resumeDevice('som-01', { action: 'retry' });
      const done = await fleet.waitForJob(job.jobId);
      assert.equal(done.state, 'done');
    }
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('SoM type failure with outcome=not_sent pauses without outcome-unknown and accepts plain retry', async () => {
  const dir = makeTempDir();
  try {
    let typeCalls = 0;
    const runner = {
      async typeText() {
        typeCalls += 1;
        if (typeCalls === 1) {
          return { ok: false, outcome: 'not_sent', error: { code: 'type_failed', message: 'daemon down' } };
        }
        return { ok: true, outcome: 'done' };
      },
    };
    const fleet = makeSomFleet(dir, runner);
    const job = fleet.enqueue({
      device: 'som-01',
      workflow: { name: 'som-type-not-sent', steps: [{ id: 't', kind: 'som', action: 'type', text: 'hello', submit: true }] },
    });
    const stuck = await fleet.waitForJob(job.jobId);
    assert.equal(stuck.state, 'paused_stuck');
    assert.equal(stuck.stuckOutcomeUnknown, false);
    fleet.resumeDevice('som-01', { action: 'retry' });
    const done = await fleet.waitForJob(job.jobId);
    assert.equal(done.state, 'done');
    assert.equal(typeCalls, 2);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

function makeFakeIfa(dir) {
  const argvLog = join(dir, 'ifa-argv.log');
  const bin = join(dir, 'fake-ifa.sh');
  writeFileSync(bin, `#!/bin/sh\necho "$*" >> "${argvLog}"\necho '{"ok":true,"outcome":"done"}'\n`, { mode: 0o755 });
  return { bin, argvLog };
}

function runLocalFleetCli(args, { bin, stateDir }) {
  return new Promise((resolveCli) => {
    const child = spawn(process.execPath, [FLEET_CLI, ...args], {
      stdio: ['ignore', 'pipe', 'pipe'],
      env: { ...process.env, APP_API_SERVER: '', IFA_BIN: bin, IFA_FLEET_STATE_DIR: stateDir },
    });
    let out = '';
    let err = '';
    child.stdout.on('data', (c) => (out += c.toString('utf8')));
    child.stderr.on('data', (c) => (err += c.toString('utf8')));
    child.on('close', (code) => resolveCli({ code, out, err }));
  });
}

const SOM_SCROLL_WORKFLOW = JSON.stringify({
  name: 's',
  steps: [{ id: 's1', kind: 'som', action: 'scroll', direction: 'down', observeAfter: false }],
});

function scrollCalls(argvLog, udid) {
  if (!existsSync(argvLog)) return [];
  return readFileSync(argvLog, 'utf8')
    .split('\n')
    .filter((line) => line.includes(udid) && /\bscroll\b/.test(line));
}

test('local fleet-cli runs a SoM scroll step on the runner and a paused phone blocks it', async () => {
  const dir = makeTempDir();
  try {
    const stateDir = join(dir, 'state');
    const fake = makeFakeIfa(dir);
    const ctx = { bin: fake.bin, stateDir };

    const reg = await runLocalFleetCli(['register', 'FAKE-01', '--alias', 'phone-01'], ctx);
    assert.equal(reg.code, 0, reg.err || reg.out);
    const run = await runLocalFleetCli(['enqueue', '--device', 'phone-01', '--workflow', SOM_SCROLL_WORKFLOW], ctx);
    assert.doesNotMatch(run.out + run.err, /assertNotPaused|worker_exception/);
    assert.equal(run.code, 0, run.err || run.out);
    assert.equal(JSON.parse(run.out).job.state, 'done');
    assert.ok(scrollCalls(fake.argvLog, 'FAKE-01').length > 0, 'fake ifa got no scroll call for FAKE-01');

    const pausedDir = join(dir, 'paused');
    mkdirSync(pausedDir);
    const pausedFake = makeFakeIfa(pausedDir);
    const pctx = { bin: pausedFake.bin, stateDir: join(pausedDir, 'state') };
    assert.equal((await runLocalFleetCli(['register', 'FAKE-01', '--alias', 'phone-01'], pctx)).code, 0);
    assert.equal((await runLocalFleetCli(['pause', 'phone-01'], pctx)).code, 0);
    const blocked = await runLocalFleetCli(
      ['enqueue', '--device', 'phone-01', '--workflow', SOM_SCROLL_WORKFLOW, '--wait-ms', '1500'],
      pctx,
    );
    assert.notEqual(blocked.code, 0);
    assert.deepEqual(scrollCalls(pausedFake.argvLog, 'FAKE-01'), []);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

// Real case: a Fleet process is killed and two processes restart at once; both read the dead owner's fleet.lock.
for (const racedCheck of [1, 2]) {
  test(`two processes reclaiming a killed owner's fleet.lock leave one writer (rival arrives at liveness check ${racedCheck})`, async (t) => {
    const stateDir = makeTempDir();
    const lockPath = join(stateDir, 'fleet.lock');
    const deadPid = spawnSync(process.execPath, ['-e', '']).pid;
    writeFileSync(lockPath, JSON.stringify({ pid: deadPid }));
    const store = new URL('../lib/fleet-store.mjs', import.meta.url).href;
    const code = `const { acquireProcessLock } = await import(${JSON.stringify(store)});
      try { acquireProcessLock(${JSON.stringify(lockPath)}, ${JSON.stringify(stateDir)}); console.log('won'); }
      catch (err) { console.log(err.code); }
      setInterval(() => {}, 1000);`;
    const lockPid = () => JSON.parse(readFileSync(lockPath, 'utf8')).pid;
    let rival;
    t.after(() => {
      rival?.kill('SIGKILL');
      rmSync(stateDir, { recursive: true, force: true });
    });

    const realKill = process.kill.bind(process);
    let checks = 0;
    const kill = t.mock.method(process, 'kill', (pid, signal) => {
      if (pid === deadPid && ++checks === racedCheck) {
        rival = spawn(process.execPath, ['--input-type=module', '-e', code], { stdio: ['ignore', 'pipe', 'ignore'] });
        // The first check is before the reclaim, so the rival takes the lock; at the second it has to wait.
        const until = Date.now() + (racedCheck === 1 ? 10_000 : 1000);
        const nap = new Int32Array(new SharedArrayBuffer(4));
        while (lockPid() === deadPid && Date.now() < until) Atomics.wait(nap, 0, 0, 20);
      }
      return realKill(pid, signal);
    });
    let mine = 'won';
    try {
      acquireProcessLock(lockPath, stateDir);
    } catch (err) {
      mine = err.code;
    }
    kill.mock.restore();

    assert.ok(rival, 'the rival ran');
    const [line] = await once(rival.stdout, 'data');
    assert.deepEqual([mine, String(line).trim()].sort(), ['fleet_state_locked', 'won']);
    assert.equal(lockPid(), mine === 'won' ? process.pid : rival.pid);
  });
}

test('local resume holds fleet.lock until the resumed worker has saved its result and exited', async (t) => {
  const stateDir = makeTempDir();
  t.after(() => rmSync(stateDir, { recursive: true, force: true }));
  const runner = heldRunner(stateDir);
  const options = { stateDir, enforceProcessLock: true, autoStartWorkers: false };
  const seed = new FleetManager(options);
  seed.pauseDevice('phone-a');
  const { jobId } = seed.enqueue({ device: 'phone-a', workflow: { recipe: 'first' } });
  seed.close();

  const cli = runLocalFleetCli(['resume', 'phone-a'], { bin: runner.bin, stateDir });
  try {
    await runner.waitForStart();
    assert.throws(() => new FleetManager(options), { code: 'fleet_state_locked' });
    const before = fleetSnapshot(stateDir);
    const reader = new FleetManager({ stateDir, autoStartWorkers: false });
    const status = await runLocalFleetCli(['status', '--json'], { bin: runner.bin, stateDir });
    assert.equal(status.code, 0, status.err);
    for (const board of [JSON.parse(status.out), reader.getStatus()]) {
      assert.equal(board.devices[0].activeJob.state, 'running');
      assert.equal(board.devices[0].activeJob.stuckOutcomeUnknown, false);
      assert.equal(board.summary.running, 1);
      assert.equal(board.summary.paused, 0);
    }
    reader.close();
    assert.deepEqual(fleetSnapshot(stateDir), before);
  } finally {
    runner.release();
    await cli;
  }
  assert.equal((await cli).code, 0);
  assert.equal(existsSync(join(stateDir, 'fleet.lock')), false);
  const next = new FleetManager(options);
  assert.equal(next.getJob(jobId).state, 'done');
  next.pauseDevice('phone-b');
  next.close();
  assert.equal(JSON.parse(readFileSync(join(stateDir, 'state.json'))).paused['phone-b'].paused, true);
});

for (const [label, failure, unknown] of [
  ['explicit unknown', { outcome: 'unknown' }, true],
  ['read-only flag with explicit unknown', { readOnly: true, outcome: 'unknown' }, true],
  ['completed recovery with uncertain input', { ok: true, answer: { outcome: 'unknown' } }, true],
  ['unverified mutating recovery', { error: { code: 'agent_disconnected' } }, true],
  ['unknown flag', { outcomeUnknown: true }, true],
  ['mutating timeout', { error: { code: 'ai_fallback_timeout' } }, true],
  ['timeout error', { error: { code: 'ETIMEDOUT' } }, true],
  ['confirmed not sent', { outcome: 'not_sent', error: { code: 'ai_fallback_timeout' } }, false],
  ['read-only timeout', { readOnly: true, error: { code: 'ai_fallback_timeout' } }, false],
]) {
  test(`vision recovery preserves retry safety for ${label}`, async (t) => {
    const stateDir = makeTempDir();
    t.after(() => rmSync(stateDir, { recursive: true, force: true }));
    let calls = 0;
    let request;
    const { fleet } = createAppApiServer({
      ...TEST_AUTH,
      runner: { runRecipe: async () => ({ ok: ++calls > 1, outcome: 'not_sent' }) },
      aiFallback: async (payload) => {
        request = payload;
        return { ok: false, ...failure };
      },
      fleetOptions: { stateDir },
    });
    const device = 'phone-a';
    const { jobId } = fleet.enqueue({ device, workflow: { recipe: 'first', fallback: 'vision' } });
    const stuck = await fleet.waitForJob(jobId);
    assert.equal(request.readOnly, false);
    assert.equal(stuck.state, 'paused_stuck');
    assert.equal(stuck.stuckOutcomeUnknown, unknown);
    if (failure.error) assert.equal(stuck.error.code, failure.error.code);
    if (unknown) {
      assert.throws(() => fleet.resumeDevice(device), { code: 'unknown_outcome_confirmation_required' });
      assert.equal(calls, 1);
    } else {
      fleet.resumeDevice(device);
      assert.equal((await fleet.waitForJob(jobId)).state, 'done');
    }
  });
}

for (const stage of ['observe', 'recovery']) {
  test(`a pause during ${stage} defers the next vision action without reporting an unknown outcome`, async (t) => {
    const stateDir = makeTempDir();
    t.after(() => rmSync(stateDir, { recursive: true, force: true }));
    const device = 'phone-a';
    let scripts = 0;
    let recoveries = 0;
    const fleet = new FleetManager({
      stateDir,
      runner: { runRecipe: async () => ({ ok: ++scripts > 1, outcome: 'not_sent' }) },
      somController: { observe: async () => {
        if (stage === 'observe') fleet.pauseDevice(device);
      } },
      visionHandler: async () => {
        recoveries++;
        if (stage === 'recovery') fleet.pauseDevice(device);
        return { ok: true, retryStep: true };
      },
    });
    const { jobId } = fleet.enqueue({ device, workflow: { recipe: 'first', fallback: 'vision' } });
    const held = await fleet.waitForJob(jobId);
    assert.equal(scripts, 1);
    assert.equal(recoveries, stage === 'observe' ? 0 : 1);
    assert.equal(held.heldByPause, true);
    assert.equal(held.stuckOutcomeUnknown, false);
    assert.equal(held.error, null);
    fleet.resumeDevice(device);
    assert.equal((await fleet.waitForJob(jobId)).state, 'done');
    assert.equal(scripts, 2);
  });
}

test('unknown step pauses inside the device lock before queued input or a slow failure screenshot', { timeout: 5000 }, async (t) => {
  const stateDir = makeTempDir();
  t.after(() => rmSync(stateDir, { recursive: true, force: true }));
  const started = Promise.withResolvers();
  const step = Promise.withResolvers();
  const shot = Promise.withResolvers();
  const release = Promise.withResolvers();
  let inputs = 0;
  const runner = {
    runRecipe() {
      started.resolve();
      return step.promise;
    },
    async screenshot({ outputPath }) {
      shot.resolve(JSON.parse(readFileSync(join(stateDir, 'state.json'))));
      await release.promise;
      writeFileSync(outputPath, 'fake');
      return { ok: true };
    },
  };
  const { fleet, queue } = createAppApiMcpHandler({ runner, fleetOptions: { stateDir } });
  const udid = 'phone-a';
  const { jobId } = fleet.enqueue({ device: udid, workflow: { recipe: 'first', pauseOnError: false } });
  await started.promise;
  const queued = queue.enqueue({ app: 'som', action: 'type', udid }, () => {
    inputs++;
    return { state: 'succeeded' };
  });
  step.resolve({ ok: false, outcome: 'unknown' });
  const saved = await shot.promise;
  try {
    assert.equal((await queued).error?.code, 'paused_for_human');
    assert.equal(inputs, 0);
    assert.equal(saved.jobs[0].state, 'paused_stuck');
    assert.equal(saved.jobs[0].stuckOutcomeUnknown, true);
    assert.equal(saved.paused[udid].paused, true);
    assert.equal(fleet.getStatus().devices[0].state, 'paused');
    const other = await queue.enqueue({ app: 'som', action: 'type', udid: 'phone-b' }, () => ({}));
    assert.equal(other.state, 'succeeded');
    fleet.resumeDevice(udid, { action: 'abort' });
  } finally {
    release.resolve();
    await queue.runExclusive(udid, () => {});
  }
  assert.equal(fleet.getJob(jobId).state, 'failed');
  assert.equal(fleet.getJob(jobId).stuckScreenshotPath, null);
});

test('Fleet stops after unverified script typing but accepts an observed unchanged value', async (t) => {
  const unreadable = { verified: false, value: null, warning: { code: 'value_unreadable' } };
  for (const [result, unknown] of [
    [{ outputs: unreadable }, true],
    [{ output: unreadable }, true],
    [{ outputs: { verified: false, value: null } }, true],
    [{ outputs: { sent: true, verified: false } }, true],
    [{ outputs: { verified: true, value: 'hello', warning: 'clear_not_observed' } }, true],
    [{ outputs: { verified: true, value: '', warning: { code: 'value_empty' } } }, true],
    [{ outputs: { verified: false, warning: { code: 'value_unchanged' } } }, true],
    [{ outputs: { verified: false, value: 'hello', warning: { code: 'value_change_unknown' } } }, false],
    [{ outputs: { verified: true, value: 'hello', warning: { code: 'value_unchanged' } } }, false],
  ]) {
    const stateDir = makeTempDir();
    t.after(() => rmSync(stateDir, { recursive: true, force: true }));
    let calls = 0;
    const fleet = new FleetManager({
      stateDir, allowInlineCode: true,
      runner: { async runScriptCode() { calls++; return { ok: true, ...result }; } },
    });
    const device = 'phone-a';
    const step = { code: 'return type("hello")' };
    const { jobId } = fleet.enqueue({ device, workflow: { pauseOnError: false, steps: [step, step] } });
    const job = await fleet.waitForJob(jobId);
    assert.equal(calls, unknown ? 1 : 2);
    assert.equal(job.stepResults[0].ok, !unknown);
    assert.equal(job.state, unknown ? 'paused_stuck' : 'done');
    assert.equal(job.stuckOutcomeUnknown, unknown);
    assert.equal(fleet.pauseController.status(device).paused, unknown);
  }
});

test('unverified SoM typing blocks the next Fleet input and requires confirmation to retry', async (t) => {
  const dir = makeTempDir();
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  let calls = 0;
  const fleet = makeSomFleet(dir, {
    async typeText() {
      calls++;
      return { ok: true, verified: false, value: null, warning: { code: 'value_unreadable' } };
    },
  });
  const type = { kind: 'som', action: 'type', text: 'hello' };
  const { jobId } = fleet.enqueue({ device: 'som-01', workflow: { steps: [type, type] } });
  const stuck = await fleet.waitForJob(jobId);
  assert.equal(calls, 1);
  assert.equal(stuck.state, 'paused_stuck');
  assert.equal(stuck.stuckOutcomeUnknown, true);
  assert.equal(stuck.error.code, 'type_not_verified');
  rejectsPlainRetry(fleet);
});

test('Fleet refuses incomplete Kakao draft cleanup before running any device command', (t) => {
  const stateDir = makeTempDir();
  const commands = [];
  const runner = {
    runRecipe() { commands.push('recipe'); },
    screenshot() { commands.push('screenshot'); },
  };
  const fleet = new FleetManager({ runner, stateDir });
  t.after(() => {
    fleet.close();
    rmSync(stateDir, { recursive: true, force: true });
  });
  fleet.registerDevice({ udid: 'phone-a', ready: true });
  for (const args of [{}, { room: 'Room A' }, { message: 'hello' }, { room: 'Room A', expectedMessage: ' ' },
    { room: 'Room A', message: 'hello', expectedMessage: 1 }]) {
    const workflow = { recipe: 'kakao-send-cancel', args };
    assert.throws(() => fleet.enqueue({ device: 'phone-a', workflow }), { code: 'invalid_request' });
  }
  assert.deepEqual(commands, []);
});

test('Fleet cancel cannot clear a draft that prepare found already typed', async (t) => {
  const stateDir = makeTempDir();
  t.after(() => rmSync(stateDir, { recursive: true, force: true }));
  const device = 'phone-a';
  const args = { room: 'Room A', message: 'hello' };
  let composer = 'hello';
  const calls = [];
  const fleet = new FleetManager({
    stateDir,
    runner: { async runRecipe(recipe) {
      calls.push(recipe);
      if (recipe === 'kakao-send-prepare') {
        return { ok: true, outputs: { prepared: true, ...args, typedValue: composer, wroteDraft: false } };
      }
      composer = '';
      return { ok: true, outputs: { cleared: true } };
    } },
  });
  const prepare = { recipe: 'kakao-send-prepare', args: { ...args, stage: 'draft' } };
  const cancel = { recipe: 'kakao-send-cancel', args };
  const claimed = { ...cancel, args: { ...args, wroteDraft: true } };
  for (const steps of [[prepare, cancel], [prepare, claimed], [claimed]]) {
    const { jobId } = fleet.enqueue({ device, workflow: { steps, pauseOnError: false } });
    const job = await fleet.waitForJob(jobId);
    assert.equal(composer, 'hello');
    assert.equal(job.error.code, 'not_owned');
  }
  assert.deepEqual(calls, ['kakao-send-prepare', 'kakao-send-prepare']);
});

test('Fleet cancel keeps draft ownership across a retry after a pre-input failure', async (t) => {
  const stateDir = makeTempDir();
  t.after(() => rmSync(stateDir, { recursive: true, force: true }));
  const device = 'phone-a';
  const args = { room: 'Room A', message: 'hello' };
  let composer = '';
  let cancelAttempts = 0;
  const fleet = new FleetManager({
    stateDir, captureScreenshotOnStuck: false,
    runner: { async runRecipe(recipe) {
      if (recipe === 'kakao-send-prepare') {
        composer = args.message;
        return { ok: true, outputs: { prepared: true, ...args, typedValue: composer, wroteDraft: true } };
      }
      cancelAttempts += 1;
      if (cancelAttempts === 1) {
        return { ok: false, outcome: 'not_sent', error: { code: 'no_device', message: 'disconnected' } };
      }
      composer = '';
      return { ok: true, outputs: { cleared: true } };
    } },
  });
  const workflow = { steps: [
    { recipe: 'kakao-send-prepare', args: { ...args, stage: 'draft' } },
    { recipe: 'kakao-send-cancel', args },
  ] };
  const { jobId } = fleet.enqueue({ device, workflow });
  const stuck = await fleet.waitForJob(jobId);
  assert.equal(stuck.state, 'paused_stuck');
  assert.equal(cancelAttempts, 1);
  assert.equal(composer, 'hello');
  fleet.resumeDevice(device, { action: 'retry' });
  const done = await fleet.waitForJob(jobId);
  assert.equal(done.state, 'done');
  assert.equal(cancelAttempts, 2);
  assert.equal(composer, '');
});

test('Fleet never retries an unverified Kakao clear through vision', async (t) => {
  const stateDir = makeTempDir();
  let attempts = 0;
  let recoveries = 0;
  const fleet = new FleetManager({
    stateDir, captureScreenshotOnStuck: false,
    runner: { async runRecipe(recipe, args) {
      if (recipe === 'kakao-send-prepare') {
        return { ok: true, outputs: { prepared: true, ...args, typedValue: args.message, wroteDraft: true } };
      }
      attempts++;
      return { ok: true, outputs: { cleared: false, outcome: 'unknown' } };
    } },
    visionHandler: async () => { recoveries++; return { ok: true, retryStep: true }; },
  });
  t.after(() => {
    fleet.close();
    rmSync(stateDir, { recursive: true, force: true });
  });
  fleet.registerDevice({ udid: 'phone-a', ready: true });
  const args = { room: 'Room A', message: 'hello' };
  const workflow = { steps: [
    { recipe: 'kakao-send-prepare', args: { ...args, stage: 'draft' } },
    { recipe: 'kakao-send-cancel', args, fallback: 'vision' },
  ] };
  const { jobId } = fleet.enqueue({ device: 'phone-a', workflow });
  const job = await fleet.waitForJob(jobId);
  assert.equal(job.state, 'paused_stuck');
  assert.equal(job.stuckOutcomeUnknown, true);
  assert.equal(attempts, 1);
  assert.equal(recoveries, 0);
});
