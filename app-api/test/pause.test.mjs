import test from 'node:test';
import assert from 'node:assert/strict';
import { chmodSync, existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createAppServices } from '../lib/app-services.mjs';
import { createAppApiMcpHandler } from '../lib/mcp.mjs';
import { createAppApiServer } from '../lib/http.mjs';
import { FleetManager } from '../lib/fleet.mjs';
import { pausedCall, PauseController } from '../lib/pause.mjs';
import { CallQueue } from '../lib/queue.mjs';

function recordingRunner() {
  const recipes = [];
  return {
    recipes,
    runRecipe: async (name) => {
      recipes.push(name);
      return { ok: true, outputs: {} };
    },
  };
}

function tempState(t) {
  const stateDir = mkdtempSync(join(tmpdir(), 'ifa-pause-'));
  t.after(() => rmSync(stateDir, { recursive: true, force: true }));
  return { stateDir };
}

test('a paused phone runs no app recipe over MCP until it is resumed', async (t) => {
  const runner = recordingRunner();
  const { handleMessage, fleet } = createAppApiMcpHandler({ runner, fleetOptions: tempState(t) });
  t.after(() => fleet.close());
  const call = async (name, args = {}) => {
    const res = await handleMessage({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name, arguments: args } });
    return JSON.parse(res.result.content[0].text);
  };
  const calls = [
    ['coupang_search', { query: '생수' }],
    ['coupang_product', { query: '생수' }],
    ['coupang_orders', {}],
    ['toss_accounts', {}],
    ['toss_transactions', { account: '소비' }],
    ['kakao_chats', {}],
    ['kakao_read', { room: '엄마' }],
    ['kakao_send_prepare', { room: '엄마', message: '출발', stage: 'draft' }],
  ];

  await call('device_pause', { reason: 'Face ID' });
  for (const [name, args] of calls) {
    const res = await call(name, args);
    assert.equal(res.state, 'needs_user_control', name);
    assert.equal(res.error.code, 'paused_for_human', name);
  }
  assert.deepEqual(runner.recipes, []);

  await call('device_resume');
  for (const [name, args] of calls) await call(name, args);
  assert.equal(runner.recipes.length, calls.length);
});

test('a paused phone answers 409 to HTTP recipes and /ask without running them', async (t) => {
  const runner = recordingRunner();
  let asked = 0;
  const { server, pauseController } = createAppApiServer({
    runner,
    fleetOptions: tempState(t),
    apiToken: 'api',
    confirmToken: 'confirm',
    aiFallback: async () => {
      asked += 1;
      return { ok: true, answer: {} };
    },
  });
  await new Promise((r) => server.listen(0, '127.0.0.1', r));
  try {
    pauseController.pause(null, { reason: 'OTP' });
    for (const [path, body] of [
      ['coupang/search', { query: '생수' }],
      ['kakao/send', { room: '엄마', message: '출발' }],
      ['toss/ask', { instruction: '잔액 알려줘' }],
    ]) {
      const res = await fetch(`http://127.0.0.1:${server.address().port}/v1/apps/${path}`, {
        method: 'POST',
        headers: { authorization: 'Bearer api', 'content-type': 'application/json' },
        body: JSON.stringify(body),
      });
      assert.equal(res.status, 409, path);
      assert.equal((await res.json()).error.code, 'paused_for_human', path);
    }
    assert.deepEqual(runner.recipes, []);
    assert.equal(asked, 0);
  } finally {
    await new Promise((r) => server.close(r));
  }
});

test('HTTP stops before AI fallback when the phone is paused during a failing recipe', async (t) => {
  const runner = fleetRunner(() => ({ ok: false, error: { code: 'no_results' } }));
  const release = runner.hold('phone-a:coupang-search');
  let fallbackCalls = 0;
  const { server, fleet } = createAppApiServer({
    runner, fleetOptions: tempState(t), apiToken: 'api', confirmToken: 'confirm',
    aiFallback: async () => { fallbackCalls++; return { ok: true, answer: {} }; },
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const post = (path, body) => fetch(`http://127.0.0.1:${server.address().port}/v1/${path}`, {
    method: 'POST',
    headers: { authorization: 'Bearer api', 'content-type': 'application/json' },
    body: JSON.stringify(body),
  });
  try {
    const search = post('apps/coupang/search', { udid: 'phone-a', query: 'test' });
    await until(() => runner.runs.length === 1);
    assert.equal((await post('devices/phone-a/pause', {})).status, 200);
    release();
    const response = await search;
    const call = await response.json();
    assert.equal(fallbackCalls, 0);
    assert.equal(response.status, 409);
    assert.equal(call.state, 'needs_user_control');
    assert.equal(call.error.code, 'paused_for_human');
  } finally {
    release();
    await new Promise((resolve) => server.close(resolve));
    fleet.close();
  }
});

test('a call already queued when the phone is paused does not run', async () => {
  const pauseController = new PauseController();
  const queue = new CallQueue({ pauseController });
  let release;
  const first = queue.enqueue({ app: 'a', action: 'x' }, () => new Promise((r) => (release = () => r({}))));
  let ran = false;
  const second = queue.enqueue({ app: 'a', action: 'y' }, async () => {
    ran = true;
    return {};
  });
  await new Promise((r) => setImmediate(r));
  pauseController.pause();
  release();
  assert.equal((await first).state, 'succeeded');
  assert.equal((await second).state, 'needs_user_control');
  assert.equal(ran, false);
});

test('an unnamed call waits for named work and blocks later phones until its turn ends', async () => {
  const queue = new CallQueue();
  const held = Promise.withResolvers();
  const first = queue.runExclusive('phone-a', () => held.promise);
  const order = [];
  await queue.runExclusive('phone-b', () => order.push('independent'));
  const unnamed = queue.enqueue({ app: 'test', action: 'input' }, () => {
    order.push('input');
    return {};
  });
  const next = queue.runExclusive('phone-b', () => order.push('next'));
  await new Promise((resolve) => setImmediate(resolve));
  assert.deepEqual(order, ['independent']);
  queue.pauseController.pause('phone-a');
  held.resolve();
  await Promise.all([first, next]);
  assert.equal((await unnamed).error.code, 'paused_for_human');
  assert.deepEqual(order, ['independent', 'next']);
});

test('a surface attached to an existing fleet shares its pauses and serialization queue', async (t) => {
  const runner = recordingRunner();
  const fleet = new FleetManager({ runner, ...tempState(t) });
  t.after(() => fleet.close());
  const mcp = createAppApiMcpHandler({ fleet });
  fleet.pauseDevice('phone-a');
  const reply = await mcp.handleMessage({
    id: 1, method: 'tools/call', params: { name: 'toss_accounts', arguments: {} },
  });
  assert.equal(JSON.parse(reply.result.content[0].text).error.code, 'paused_for_human');
  assert.deepEqual(runner.recipes, []);
  assert.equal(mcp.queue, fleet.callQueue);
});

test('a pause or call without a UDID covers every phone; named phones stay independent', () => {
  const pause = new PauseController();
  pause.pause('PHONE-A');
  assert.equal(pausedCall(pause, 'phone-a').error.code, 'paused_for_human');
  assert.equal(pausedCall(pause, 'PHONE-B'), null);
  assert.equal(pausedCall(pause).error.pause.udid, 'PHONE-A');
  pause.resume('PHONE-A');
  assert.equal(pausedCall(pause), null);
  pause.pause();
  assert.equal(pausedCall(pause, 'PHONE-B').error.code, 'paused_for_human');
});

test('an unnamed resume ends only the unnamed pause while a fleet phone stays paused by name', async (t) => {
  const runner = recordingRunner();
  const { handleMessage, fleet } = createAppApiMcpHandler({ runner, fleetOptions: tempState(t) });
  t.after(() => fleet.close());
  const { server, fleet: httpFleet, pauseController } = createAppApiServer({
    runner,
    fleetOptions: tempState(t),
    apiToken: 'api',
    confirmToken: 'confirm',
  });
  await new Promise((r) => server.listen(0, '127.0.0.1', r));
  t.after(() => new Promise((r) => server.close(r)));
  const udid = 'PHONE-A';
  fleet.registerDevice({ udid });
  httpFleet.registerDevice({ udid });

  const call = async (name, args = {}) => {
    const res = await handleMessage({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name, arguments: args } });
    return JSON.parse(res.result.content[0].text);
  };
  await call('device_pause', { udid });
  await call('device_pause');
  await call('device_resume');
  assert.equal((await call('coupang_search', { udid, query: '생수' })).error.code, 'paused_for_human');
  assert.equal((await call('coupang_search', { udid: 'PHONE-B', query: '생수' })).state, 'succeeded');

  pauseController.pause(udid);
  pauseController.pause();
  await fetch(`http://127.0.0.1:${server.address().port}/v1/devices/default/resume`, {
    method: 'POST',
    headers: { authorization: 'Bearer api', 'content-type': 'application/json' },
    body: '{}',
  });
  assert.equal(pauseController.status().paused, false);
  assert.equal(pauseController.status(udid).paused, true);
});

/** A runner that records `<udid>:<step>`; `hold(name)` keeps that run open until the returned release is called. */
function fleetRunner(resultFor = () => ({ ok: true, outcome: 'done', outputs: {} })) {
  const runs = [];
  const gates = new Map();
  return {
    runs,
    hold(name) {
      let release;
      gates.set(name, new Promise((r) => (release = r)));
      return release;
    },
    async runRecipe(recipe, args, { udid }) {
      const name = `${udid}:${args.step || recipe}`;
      runs.push(name);
      await gates.get(name);
      return resultFor(name);
    },
    listDevices: async () => ({ ok: true, devices: [{ udid: 'PHONE-A', ready: true }, { udid: 'PHONE-B', ready: true }] }),
  };
}

const steps = (...ids) => ({
  name: ids.join('-'),
  steps: ids.map((id) => ({ id, kind: 'script', recipe: 'coupang-search', args: { step: id } })),
});

const settle = () => new Promise((r) => setTimeout(r, 40));

async function until(check) {
  for (let i = 0; i < 200 && !check(); i += 1) await new Promise((r) => setTimeout(r, 5));
  assert.ok(check(), `timed out: ${check}`);
}

/** MCP calls against a fleet with PHONE-A and PHONE-B registered. */
async function mcpFleet(t, runner) {
  const { handleMessage, fleet } = createAppApiMcpHandler({
    runner,
    fleetOptions: { ...tempState(t), captureScreenshotOnStuck: false },
  });
  t.after(() => fleet.close());
  const call = async (name, args = {}) => {
    const res = await handleMessage({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name, arguments: args } });
    return JSON.parse(res.result.content[0].text);
  };
  const enqueue = async (device, workflow) => (await call('fleet_enqueue', { device, workflow })).job.jobId;
  await call('fleet_sync_devices');
  return { call, enqueue, fleet };
}

// Real case: an agent calls device_pause without a udid for Face ID, then another agent enqueues a fleet job.
test('an unnamed pause holds a new fleet job until the unnamed resume', async (t) => {
  const runner = fleetRunner();
  const { call, enqueue, fleet } = await mcpFleet(t, runner);
  await call('device_pause', { reason: 'Face ID' });
  const jobId = await enqueue('PHONE-A', steps('one'));
  await settle();
  assert.equal(fleet.getJob(jobId).state, 'queued');
  assert.deepEqual(runner.runs, []);
  const board = await call('fleet_status');
  assert.deepEqual(board.devices.map((d) => [d.state, d.pause?.reason]), [['paused', 'Face ID'], ['paused', 'Face ID']]);
  assert.equal(fleet.pickFreeDevice(), null);
  await call('device_resume');
  await until(() => fleet.getJob(jobId).state === 'done');
  assert.deepEqual(runner.runs, ['PHONE-A:one']);
});

// Real case: the user pauses for an OTP while a multi-step fleet job is on its first step.
test('an unnamed pause mid-job stops at the next step and resume runs the rest once', async (t) => {
  const runner = fleetRunner();
  const release = runner.hold('PHONE-A:1');
  const { call, enqueue, fleet } = await mcpFleet(t, runner);
  const jobId = await enqueue('PHONE-A', steps('1', '2', '3'));
  await until(() => runner.runs.length === 1);
  await call('device_pause');
  release();
  await settle();
  assert.deepEqual(runner.runs, ['PHONE-A:1']);
  await call('device_resume');
  await until(() => fleet.getJob(jobId).state === 'done');
  assert.deepEqual(runner.runs, ['PHONE-A:1', 'PHONE-A:2', 'PHONE-A:3']);
});

// Real case: a fleet step is waiting behind a direct Coupang search when the user pauses that phone.
test('a fleet step waiting its turn does not run on a phone paused meanwhile', async (t) => {
  const runner = fleetRunner();
  const release = runner.hold('PHONE-A:coupang-search');
  const { call, enqueue, fleet } = await mcpFleet(t, runner);
  const direct = call('coupang_search', { udid: 'PHONE-A', query: '생수' });
  await until(() => runner.runs.length === 1);
  const jobId = await enqueue('PHONE-A', steps('fleet'));
  await settle();
  await call('device_pause', { udid: 'PHONE-A' });
  release();
  assert.equal((await direct).state, 'succeeded');
  await settle();
  assert.deepEqual(runner.runs, ['PHONE-A:coupang-search']);
  await call('device_resume', { udid: 'PHONE-A' });
  await until(() => fleet.getJob(jobId).state === 'done');
  assert.deepEqual(runner.runs, ['PHONE-A:coupang-search', 'PHONE-A:fleet']);
});

// Real case: one phone is paused by name for a payment while everything is paused and resumed for Face ID.
test('an unnamed resume over MCP or HTTP leaves the fleet job of a phone paused by name waiting', async (t) => {
  const runner = fleetRunner();
  const { call, enqueue, fleet } = await mcpFleet(t, runner);
  const httpRunner = fleetRunner();
  const { server, fleet: httpFleet } = createAppApiServer({
    runner: httpRunner,
    fleetOptions: tempState(t),
    apiToken: 'api',
    confirmToken: 'confirm',
  });
  await new Promise((r) => server.listen(0, '127.0.0.1', r));
  t.after(() => new Promise((r) => server.close(r)));
  const post = async (path, body = {}) => {
    const res = await fetch(`http://127.0.0.1:${server.address().port}${path}`, {
      method: 'POST',
      headers: { authorization: 'Bearer api', 'content-type': 'application/json' },
      body: JSON.stringify(body),
    });
    return res.json();
  };
  const http = {
    control: (action, udid) => post(`/v1/devices/${udid || 'default'}/${action}`),
    enqueue: async (device) => (await post('/v1/fleet/jobs', { device, workflow: steps('one') })).job.jobId,
  };
  const mcp = {
    control: (action, udid) => call(`device_${action}`, udid ? { udid } : {}),
    enqueue: (device) => enqueue(device, steps('one')),
  };
  for (const [api, manager, { runs }] of [[mcp, fleet, runner], [http, httpFleet, httpRunner]]) {
    await api.control('pause', 'PHONE-A');
    await api.control('resume');
    assert.equal(manager.pauseController.status('PHONE-A').paused, true);
    await api.control('pause');
    const jobA = await api.enqueue('PHONE-A');
    const jobB = await api.enqueue('PHONE-B');
    await settle();
    assert.deepEqual(runs, []);
    await api.control('resume');
    await until(() => manager.getJob(jobB).state === 'done');
    await api.control('resume');
    await settle();
    assert.equal(manager.getJob(jobA).state, 'queued');
    assert.deepEqual(runs, ['PHONE-B:one']);
    await api.control('resume', 'PHONE-A');
    await until(() => manager.getJob(jobA).state === 'done');
    assert.deepEqual(runs, ['PHONE-B:one', 'PHONE-A:one']);
  }
});

// Real case: the server restarts while an unnamed pause holds a job between two steps.
test('a restart does not turn an unnamed pause into a pause by name', async (t) => {
  const { stateDir } = tempState(t);
  const runner = fleetRunner();
  const release = runner.hold('PHONE-A:1');
  const before = new FleetManager({ runner, stateDir });
  before.registerDevice({ udid: 'PHONE-A' });
  const { jobId } = before.enqueue({ device: 'PHONE-A', workflow: steps('1', '2') });
  await until(() => runner.runs.length === 1);
  before.pauseController.pause();
  release();
  await until(() => before.getJob(jobId).state === 'paused_stuck');
  await settle();
  before.close();

  const after = new FleetManager({ runner, stateDir });
  assert.equal(after.pauseController.status('PHONE-A').paused, false);
  await until(() => after.getJob(jobId).state === 'done');
  assert.deepEqual(runner.runs, ['PHONE-A:1', 'PHONE-A:2']);
});

// Real case: an operator starts a canary, whose doctor sends a test touch, while the user is on Face ID.
test('a canary sends no doctor touch to a paused phone', async (t) => {
  let touched = false;
  const runner = { ...fleetRunner(), doctor: async () => ((touched = true), { ok: true }) };
  const { call } = await mcpFleet(t, runner);
  await call('device_pause');
  const res = await call('fleet_canary', { device: 'PHONE-A', workflow: steps('one') });
  assert.equal(res.error.code, 'paused_for_human');
  assert.equal(touched, false);
  assert.deepEqual(runner.runs, []);
});

// Real case: a payment-like step ended with an unknown outcome, then the user pauses and resumes for something else.
test('an unnamed pause and resume does not re-run a step with an unknown outcome', async (t) => {
  const runner = fleetRunner(() => ({ ok: false, outcome: 'unknown', error: { code: 'timeout', message: 'no answer' } }));
  const { call, enqueue, fleet } = await mcpFleet(t, runner);
  const jobId = await enqueue('PHONE-A', steps('pay'));
  await until(() => fleet.getJob(jobId).state === 'paused_stuck');
  await call('device_pause');
  await call('device_resume');
  await settle();
  assert.deepEqual(runner.runs, ['PHONE-A:pay']);
  assert.equal(fleet.getJob(jobId).stuckOutcomeUnknown, true);
  assert.equal((await call('device_resume', { udid: 'PHONE-A' })).error.code, 'unknown_outcome_confirmation_required');
});

for (const pauseAll of [false, true]) {
  const scenario = pauseAll ? 'a second resume-all' : 'unnamed resume without pause-all';
  test(`${scenario} never releases the only individually paused phone`, async (t) => {
    const runner = fleetRunner();
    const { call, enqueue, fleet } = await mcpFleet(t, runner);
    const udid = 'PHONE-B';
    await call('device_pause', { udid });
    const jobId = await enqueue(udid, steps('one'));
    if (pauseAll) {
      await call('device_pause');
      await call('device_resume');
    }
    await call('device_resume');
    assert.equal(fleet.pauseController.status(udid).paused, true);
    assert.equal(fleet.getJob(jobId).state, 'queued');
    assert.deepEqual(runner.runs, []);

    await call('device_resume', { udid });
    await until(() => fleet.getJob(jobId).state === 'done');
    assert.deepEqual(runner.runs, ['PHONE-B:one']);
  });
}

test('createAppServices forwards fleet stateDir to spawned ifa binary via IFA_FLEET_STATE_DIR', async (t) => {
  const { stateDir } = tempState(t);
  const binDir = mkdtempSync(join(tmpdir(), 'ifa-fake-bin-'));
  t.after(() => rmSync(binDir, { recursive: true, force: true }));
  const fakeBin = join(binDir, 'fake-ifa.mjs');
  writeFileSync(
    fakeBin,
    `#!${process.execPath}\nconsole.log(JSON.stringify({ ok: true, outputs: { stateDir: process.env.IFA_FLEET_STATE_DIR || null } }));\n`,
  );
  chmodSync(fakeBin, 0o755);
  const services = createAppServices({
    ifa: { bin: fakeBin },
    fleetOptions: { stateDir, captureScreenshotOnStuck: false },
  });
  t.after(() => services.fleet.close());
  const res = await services.runner.runRecipe('toss-accounts', {}, { udid: 'PHONE-A' });
  assert.equal(res.ok, true);
  assert.equal(res.outputs.stateDir, stateDir);
});

test('mid-script paused_for_human stops HTTP without AI fallback, skips Fleet vision, and never marks KakaoTalk sent', async (t) => {
  let aiCalls = 0;
  const pausedFailure = {
    ok: false,
    exitCode: 2,
    outcome: 'unknown',
    inputs_sent: 2,
    failed_call: { cmd: 'type', outcome: 'not_sent' },
    reason: { code: 'paused_for_human', message: 'Device automation is paused for human control' },
    error: { code: 'script_failed', message: '`type` failed: paused' },
  };
  const { server, fleet: httpFleet } = createAppApiServer({
    fleetOptions: { ...tempState(t), captureScreenshotOnStuck: false },
    runner: { async runRecipe() { return pausedFailure; } },
    aiFallback: async () => { aiCalls += 1; return { ok: true, answer: {} }; },
    apiToken: 'a'.repeat(32),
    confirmToken: 'b'.repeat(32),
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => {
    httpFleet.close();
    return new Promise((resolve) => server.close(resolve));
  });
  const httpRes = await fetch(`http://127.0.0.1:${server.address().port}/v1/apps/coupang/search`, {
    method: 'POST',
    headers: { 'content-type': 'application/json', authorization: `Bearer ${'a'.repeat(32)}` },
    body: JSON.stringify({ query: 'soap', udid: 'PHONE-A' }),
  });
  const httpBody = await httpRes.json();
  assert.equal(httpRes.status, 409);
  assert.equal(httpBody.state, 'needs_user_control');
  assert.equal(httpBody.error.code, 'paused_for_human');
  assert.equal(aiCalls, 0);

  // Fleet never invokes visionHandler when a script stops on mid-script paused_for_human.
  for (const [outcome, expectUnknown] of [['not_sent', false], ['unknown', true]]) {
    let visionCalls = 0;
    const fleet = new FleetManager({
      ...tempState(t),
      captureScreenshotOnStuck: false,
      runner: {
        async runRecipe() {
          fleet.pauseController.pause('PHONE-A', { reason: 'OTP' });
          return {
            ok: false,
            exitCode: outcome === 'unknown' ? 2 : 1,
            outcome,
            reason: { code: 'paused_for_human', message: 'paused' },
            error: { code: 'script_failed', message: 'paused' },
          };
        },
      },
      visionHandler: async () => { visionCalls += 1; return { ok: true, retryStep: true }; },
    });
    t.after(() => fleet.close());
    const { jobId } = fleet.enqueue({
      device: 'PHONE-A',
      workflow: { steps: [{ id: 's1', kind: 'script', recipe: 'coupang-search', args: { query: 'soap' }, fallback: 'vision' }] },
    });
    const stuck = await fleet.waitForJob(jobId);
    assert.equal(stuck.state, 'paused_stuck');
    assert.equal(visionCalls, 0);
    assert.equal(stuck.stuckOutcomeUnknown, expectUnknown);
    assert.equal(Boolean(stuck.heldByPause), !expectUnknown);
    assert.equal(fleet.pauseController.status('PHONE-A').reason, 'OTP');
  }

  // HTTP & MCP KakaoTalk confirm interrupted mid-script by paused_for_human keep confirmation unknown,
  // preserve the user's pause reason, and answer 409 needs_user_control.
  const { server: kServer, fleet: kFleet, pauseController: kPause } = createAppApiServer({
    fleetOptions: { ...tempState(t), captureScreenshotOnStuck: false },
    runner: {
      async runRecipe(recipe) {
        if (recipe === 'kakao-send-prepare') {
          return { ok: true, outputs: { prepared: true, room: 'Room A', message: 'hello', typedValue: 'hello', wroteDraft: true } };
        }
        kPause.pause('PHONE-A', { reason: 'User OTP' });
        return pausedFailure;
      },
    },
    apiToken: 'a'.repeat(32),
    confirmToken: 'b'.repeat(32),
  });
  await new Promise((resolve) => kServer.listen(0, '127.0.0.1', resolve));
  t.after(() => {
    kFleet.close();
    return new Promise((resolve) => kServer.close(resolve));
  });
  const kPrepRes = await fetch(`http://127.0.0.1:${kServer.address().port}/v1/apps/kakao/send`, {
    method: 'POST',
    headers: { 'content-type': 'application/json', authorization: `Bearer ${'a'.repeat(32)}` },
    body: JSON.stringify({ udid: 'PHONE-A', room: 'Room A', message: 'hello' }),
  });
  const kPrep = await kPrepRes.json();
  const kConfRes = await fetch(
    `http://127.0.0.1:${kServer.address().port}/v1/apps/kakao/confirmations/${kPrep.confirmation.confirmationId}/confirm`,
    {
      method: 'POST',
      headers: {
        'content-type': 'application/json',
        authorization: `Bearer ${'a'.repeat(32)}`,
        'x-confirm-token': 'b'.repeat(32),
      },
      body: JSON.stringify({ approve: true, expectedRoom: 'Room A', expectedMessage: 'hello' }),
    },
  );
  const kConf = await kConfRes.json();
  assert.equal(kConfRes.status, 409);
  assert.equal(kConf.state, 'needs_user_control');
  assert.equal(kConf.confirmation.state, 'unknown');
  assert.equal(kPause.status('PHONE-A').reason, 'User OTP');

  const { handleMessage, fleet, pauseController: mPause } = createAppApiMcpHandler({
    confirmToken: 'human-secret-42',
    fleetOptions: { ...tempState(t), captureScreenshotOnStuck: false },
    runner: {
      async runRecipe(recipe) {
        if (recipe === 'kakao-send-prepare') {
          return { ok: true, outputs: { prepared: true, room: 'Room A', message: 'hello', typedValue: 'hello', wroteDraft: true } };
        }
        mPause.pause('PHONE-A', { reason: 'User OTP' });
        return pausedFailure;
      },
    },
  });
  t.after(() => fleet.close());
  const call = async (name, args) => {
    const res = await handleMessage({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name, arguments: args } });
    return JSON.parse(res.result.content[0].text);
  };
  const prep = await call('kakao_send_prepare', { udid: 'PHONE-A', room: 'Room A', message: 'hello' });
  const conf = await call('kakao_send_confirm', {
    confirmation_id: prep.confirmation.confirmationId,
    expected_room: 'Room A',
    expected_message: 'hello',
    approve: true,
    confirm_token: 'human-secret-42',
  });
  assert.equal(conf.state, 'needs_user_control');
  assert.notEqual(conf.confirmation.state, 'sent');
  assert.equal(conf.confirmation.state, 'unknown');
  assert.equal(mPause.status('PHONE-A').reason, 'User OTP');
});

test('global resume cannot bypass unknown-outcome protection on Fleet, unnamed Kakao confirm, or unnamed SoM', async (t) => {
  // 1. Fleet: global pause during job 1 + unknown outcome must pin a per-device pause so global resume cannot start job 2.
  const runs = [];
  const fleet = new FleetManager({
    ...tempState(t),
    captureScreenshotOnStuck: false,
    runner: {
      async runRecipe(_recipe, args) {
        runs.push(args.step);
        fleet.pauseController.pause(null, { reason: 'Global OTP' });
        return {
          ok: false,
          exitCode: 2,
          outcome: 'unknown',
          reason: { code: 'paused_for_human', message: 'paused' },
          error: { code: 'script_failed', message: 'paused' },
        };
      },
    },
  });
  t.after(() => fleet.close());
  const j1 = fleet.enqueue({ device: 'PHONE-A', workflow: steps('first') }).jobId;
  const j2 = fleet.enqueue({ device: 'PHONE-A', workflow: steps('second') }).jobId;
  await until(() => fleet.getJob(j1).state === 'paused_stuck');
  assert.equal(fleet.pauseController.status('PHONE-A').paused, true);
  assert.equal(fleet.pauseController.status('PHONE-A').reason, 'Global OTP');
  fleet.handleExternalResume(null);
  await settle();
  assert.deepEqual(runs, ['first']);
  assert.equal(fleet.getJob(j1).stuckOutcomeUnknown, true);
  assert.equal(fleet.getJob(j2).state, 'queued');
  assert.throws(() => fleet.resumeDevice('PHONE-A'), { code: 'unknown_outcome_confirmation_required' });

  // 2. Unnamed Kakao confirm with unknown outcome while PHONE-A is individually paused must still pause default (blocking PHONE-B).
  const { handleMessage, fleet: kFleet, pauseController: kPause } = createAppApiMcpHandler({
    confirmToken: 'human-secret-42',
    fleetOptions: { ...tempState(t), captureScreenshotOnStuck: false },
    runner: {
      async runRecipe(recipe) {
        if (recipe === 'kakao-send-prepare') {
          return { ok: true, outputs: { prepared: true, room: 'Room A', message: 'hello', typedValue: 'hello', wroteDraft: true } };
        }
        kPause.pause('PHONE-A', { reason: 'Phone A only' });
        return {
          ok: false,
          exitCode: 2,
          outcome: 'unknown',
          reason: { code: 'paused_for_human', message: 'paused' },
          error: { code: 'script_failed', message: 'paused' },
        };
      },
    },
  });
  t.after(() => kFleet.close());
  const call = async (name, args) => {
    const res = await handleMessage({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name, arguments: args } });
    return JSON.parse(res.result.content[0].text);
  };
  const prep = await call('kakao_send_prepare', { room: 'Room A', message: 'hello' });
  const conf = await call('kakao_send_confirm', {
    confirmation_id: prep.confirmation.confirmationId,
    expected_room: 'Room A',
    expected_message: 'hello',
    approve: true,
    confirm_token: 'human-secret-42',
  });
  assert.equal(conf.confirmation.state, 'unknown');
  assert.equal(kPause.status(null).paused, true);
  assert.equal(kPause.status(null).persistent, true);
  const blockedB = await call('coupang_search', { udid: 'PHONE-B', query: 'soap' });
  assert.equal(blockedB.error.code, 'paused_for_human');

  // 3. Unnamed SoM type with unknown outcome while PHONE-A is individually paused must still pause default (blocking PHONE-B).
  const somPause = new PauseController();
  const somServices = createAppServices({
    pauseController: somPause,
    fleetOptions: { ...tempState(t), captureScreenshotOnStuck: false },
    runner: {
      async typeText() {
        somPause.pause('PHONE-A', { reason: 'Phone A only' });
        return { ok: false, exitCode: 2, outcome: 'unknown', error: { code: 'input_failed', message: 'lost' } };
      },
    },
  });
  t.after(() => somServices.fleet.close());
  await somServices.somController.type({ text: 'hello' });
  assert.equal(somPause.status(null).paused, true);
  assert.equal(somPause.status(null).persistent, true);
  assert.ok(somPause.activePause('PHONE-B'));
});

test('HTTP paused_for_human with unknown outcome pins exact-scope persistent locks', async (t) => {
  const { readFileSync } = await import('node:fs');
  // 1. Unnamed HTTP call paused by PHONE-A -> pins persistent default lock; resuming PHONE-A leaves next request blocked (also after restart).
  const dir1 = mkdtempSync(join(tmpdir(), 'ifa-http-pin-1-'));
  t.after(() => rmSync(dir1, { recursive: true, force: true }));
  let httpCalls = 0;
  let pause1;
  const runner1 = {
    async runRecipe() {
      httpCalls += 1;
      if (httpCalls === 1) {
        pause1.pause('PHONE-A', { reason: 'Phone A OTP' });
        return {
          ok: false,
          exitCode: 2,
          outcome: 'unknown',
          inputs_sent: 2,
          failed_call: { cmd: 'type', outcome: 'not_sent' },
          reason: { code: 'paused_for_human', message: 'paused' },
          error: { code: 'script_failed', message: 'paused' },
        };
      }
      return { ok: true, outputs: { ok: true } };
    },
  };
  const { server: srv1, fleet: fleet1, pauseController: pc1 } = createAppApiServer({
    apiToken: 'agent-secret',
    confirmToken: 'confirm-secret',
    fleetOptions: { stateDir: dir1, captureScreenshotOnStuck: false },
    runner: runner1,
  });
  pause1 = pc1;
  t.after(() => { srv1.close(); fleet1.close(); });
  await new Promise((resolve) => srv1.listen(0, '127.0.0.1', resolve));
  const base1 = `http://127.0.0.1:${srv1.address().port}`;
  const hdrs = { authorization: 'Bearer agent-secret', 'content-type': 'application/json' };

  const r1 = await fetch(`${base1}/v1/apps/coupang/search`, { method: 'POST', headers: hdrs, body: JSON.stringify({ query: 'soap' }) });
  assert.equal(r1.status, 409);
  assert.equal(pc1.status(null).paused, true);
  assert.equal(pc1.status(null).persistent, true);
  fleet1.handleExternalResume('PHONE-A');
  const r2 = await fetch(`${base1}/v1/apps/coupang/search`, { method: 'POST', headers: hdrs, body: JSON.stringify({ query: 'soap' }) });
  assert.equal(r2.status, 409);
  assert.equal(httpCalls, 1);

  // Restart Fleet on the same stateDir: persistent default pause must survive.
  srv1.close();
  fleet1.close();
  const restarted1 = new FleetManager({ stateDir: dir1, captureScreenshotOnStuck: false, runner: runner1 });
  t.after(() => restarted1.close());
  assert.equal(restarted1.pauseController.status(null).paused, true);
  assert.equal(restarted1.pauseController.status(null).persistent, true);

  // 2. Named HTTP call (PHONE-A) paused globally -> pins PHONE-A lock; global resume leaves PHONE-A blocked (also after restart).
  const dir2 = mkdtempSync(join(tmpdir(), 'ifa-http-pin-2-'));
  t.after(() => rmSync(dir2, { recursive: true, force: true }));
  let httpCalls2 = 0;
  let pause2;
  const runner2 = {
    async runRecipe() {
      httpCalls2 += 1;
      if (httpCalls2 === 1) {
        pause2.pause(null, { reason: 'Global Face ID' });
        return {
          ok: false,
          exitCode: 2,
          outcome: 'unknown',
          inputs_sent: 2,
          failed_call: { cmd: 'type', outcome: 'not_sent' },
          reason: { code: 'paused_for_human', message: 'paused' },
          error: { code: 'script_failed', message: 'paused' },
        };
      }
      return { ok: true, outputs: { ok: true } };
    },
  };
  const { server: srv2, fleet: fleet2, pauseController: pc2 } = createAppApiServer({
    apiToken: 'agent-secret',
    confirmToken: 'confirm-secret',
    fleetOptions: { stateDir: dir2, captureScreenshotOnStuck: false },
    runner: runner2,
  });
  pause2 = pc2;
  t.after(() => { srv2.close(); fleet2.close(); });
  await new Promise((resolve) => srv2.listen(0, '127.0.0.1', resolve));
  const base2 = `http://127.0.0.1:${srv2.address().port}`;

  const r3 = await fetch(`${base2}/v1/apps/coupang/search`, {
    method: 'POST', headers: hdrs, body: JSON.stringify({ udid: 'PHONE-A', query: 'soap' }),
  });
  assert.equal(r3.status, 409);
  assert.equal(pc2.status('PHONE-A').paused, true);
  assert.equal(pc2.status('PHONE-A').reason, 'Global Face ID');
  fleet2.handleExternalResume(null);
  const r4 = await fetch(`${base2}/v1/apps/coupang/search`, {
    method: 'POST', headers: hdrs, body: JSON.stringify({ udid: 'PHONE-A', query: 'soap' }),
  });
  assert.equal(r4.status, 409);
  assert.equal(httpCalls2, 1);

  const saved2 = JSON.parse(readFileSync(join(dir2, 'state.json'), 'utf8'));
  assert.equal(saved2.paused['phone-a']?.paused, true);
});

test('Fleet and standalone pause fail closed on corrupted or malformed state.json without overwriting', async (t) => {
  const { readFileSync } = await import('node:fs');
  const { StandalonePauseController } = await import('../lib/pause.mjs');

  for (const raw of ['{broken json', '{"version":1,"paused":null}', '{"version":1,"paused":{"other":{}}}']) {
    const dir = mkdtempSync(join(tmpdir(), 'ifa-corrupt-state-'));
    t.after(() => rmSync(dir, { recursive: true, force: true }));
    const statePath = join(dir, 'state.json');
    writeFileSync(statePath, raw, 'utf8');

    let ran = 0;
    const fleet = new FleetManager({
      stateDir: dir,
      captureScreenshotOnStuck: false,
      runner: { async runRecipe() { ran += 1; return { ok: true }; } },
    });
    t.after(() => fleet.close());

    assert.equal(fleet.pauseController.status(null).paused, true, `raw=${raw}`);
    assert.throws(() => fleet.enqueue({ device: 'PHONE-A', workflow: steps('first') }), { code: 'fleet_state_corrupted' });
    assert.throws(() => fleet.handleExternalResume(null), { code: 'fleet_state_corrupted' });
    assert.equal(ran, 0);
    assert.equal(readFileSync(statePath, 'utf8'), raw, `state.json must not be overwritten for raw=${raw}`);

    const standalone = new StandalonePauseController();
    standalone.stateDir = dir;
    standalone.statePath = statePath;
    assert.equal(standalone.activePause('PHONE-A')?.paused, true, `standalone must fail closed for raw=${raw}`);
  }

  // Runtime corruption after Fleet startup must not be overwritten or allow jobs/resumes.
  for (const raw of ['{broken runtime', '{"version":1,"paused":null}', '{"version":1,"paused":{"other":{}}}']) {
    const dir = mkdtempSync(join(tmpdir(), 'ifa-corrupt-runtime-'));
    t.after(() => rmSync(dir, { recursive: true, force: true }));
    let ran = 0;
    const fleet = new FleetManager({
      stateDir: dir,
      captureScreenshotOnStuck: false,
      runner: { async runRecipe() { ran += 1; return { ok: true }; } },
    });
    t.after(() => fleet.close());
    fleet.registerDevice({ udid: 'PHONE-A', alias: 'phone-a' });
    const statePath = join(dir, 'state.json');
    writeFileSync(statePath, raw, 'utf8');

    assert.throws(() => fleet.enqueue({ device: 'PHONE-A', workflow: steps('first') }), { code: 'fleet_state_corrupted' });
    assert.throws(() => fleet.handleExternalResume(null), { code: 'fleet_state_corrupted' });
    assert.equal(ran, 0);
    assert.equal(readFileSync(statePath, 'utf8'), raw, `runtime corruption must stay untouched for raw=${raw}`);
  }

  // Per-device pause entry without inner udid field must survive Fleet restart (using map key).
  const dirKey = mkdtempSync(join(tmpdir(), 'ifa-key-only-pause-'));
  t.after(() => rmSync(dirKey, { recursive: true, force: true }));
  writeFileSync(
    join(dirKey, 'state.json'),
    JSON.stringify({ version: 1, paused: { 'phone-a': { paused: true, reason: 'OTP' } } }),
    'utf8',
  );
  const fleetKey = new FleetManager({ stateDir: dirKey, captureScreenshotOnStuck: false, runner: recordingRunner() });
  t.after(() => fleetKey.close());
  assert.equal(fleetKey.pauseController.status('PHONE-A').paused, true);
  assert.equal(fleetKey.pauseController.status('PHONE-A').reason, 'OTP');
});

test('Kakao confirm during pause, Kakao prepare/cancel unknown, SoM focus unknown, and Fleet verify pause all fail closed', async (t) => {
  // 1. Kakao confirm returning succeeded while pause activated mid-send must record unknown, never sent.
  const { handleMessage: hConfirm, fleet: fConfirm, pauseController: pConfirm } = createAppApiMcpHandler({
    confirmToken: 'human-secret-42',
    fleetOptions: { ...tempState(t), captureScreenshotOnStuck: false },
    runner: {
      async runRecipe(recipe) {
        if (recipe === 'kakao-send-prepare') {
          return { ok: true, outputs: { prepared: true, room: 'Room A', message: 'hello', typedValue: 'hello', wroteDraft: true } };
        }
        pConfirm.pause('PHONE-A', { reason: 'Paused during send' });
        return { ok: true, outputs: { sent: true, room: 'Room A', message: 'hello' } };
      },
    },
  });
  t.after(() => fConfirm.close());
  const callConfirm = async (name, args) => {
    const res = await hConfirm({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name, arguments: args } });
    return JSON.parse(res.result.content[0].text);
  };
  const prep1 = await callConfirm('kakao_send_prepare', { udid: 'PHONE-A', room: 'Room A', message: 'hello' });
  const conf1 = await callConfirm('kakao_send_confirm', {
    confirmation_id: prep1.confirmation.confirmationId,
    expected_room: 'Room A',
    expected_message: 'hello',
    approve: true,
    confirm_token: 'human-secret-42',
  });
  assert.equal(conf1.confirmation.state, 'unknown');
  assert.equal(conf1.state, 'needs_user_control');
  assert.equal(pConfirm.status('PHONE-A').reason, 'Paused during send');

  // 2. Kakao prepare (HTTP) + Kakao cancel unknown pin exact-scope locks.
  const dirPrep = mkdtempSync(join(tmpdir(), 'ifa-kakao-prep-pin-'));
  t.after(() => rmSync(dirPrep, { recursive: true, force: true }));
  let prepPause;
  const { server: sPrep, fleet: fPrep, pauseController: pcPrep } = createAppApiServer({
    apiToken: 'agent-secret',
    confirmToken: 'confirm-secret',
    fleetOptions: { stateDir: dirPrep, captureScreenshotOnStuck: false },
    runner: {
      async runRecipe(recipe) {
        if (recipe === 'kakao-send-prepare') {
          prepPause.pause('PHONE-A', { reason: 'Phone A OTP' });
          return {
            ok: false, exitCode: 2, outcome: 'unknown',
            reason: { code: 'paused_for_human', message: 'paused' },
            error: { code: 'paused_for_human', message: 'paused' },
          };
        }
        return { ok: true, outputs: {} };
      },
    },
  });
  prepPause = pcPrep;
  t.after(() => { sPrep.close(); fPrep.close(); });
  await new Promise((resolve) => sPrep.listen(0, '127.0.0.1', resolve));
  const prepRes = await fetch(`http://127.0.0.1:${sPrep.address().port}/v1/apps/kakao/send`, {
    method: 'POST',
    headers: { authorization: 'Bearer agent-secret', 'content-type': 'application/json' },
    body: JSON.stringify({ room: 'Room A', message: 'hello' }),
  });
  assert.equal(prepRes.status, 409);
  assert.equal(pcPrep.status(null).paused, true);
  assert.equal(pcPrep.status(null).persistent, true);

  // 3. Kakao cancel unknown pins exact-scope lock.
  const { handleMessage: hCancel, fleet: fCancel, pauseController: pCancel } = createAppApiMcpHandler({
    confirmToken: 'human-secret-42',
    fleetOptions: { ...tempState(t), captureScreenshotOnStuck: false },
    runner: {
      async runRecipe(recipe) {
        if (recipe === 'kakao-send-prepare') {
          return { ok: true, outputs: { prepared: true, room: 'Room A', message: 'hello', typedValue: 'hello', wroteDraft: true } };
        }
        pCancel.pause('PHONE-A', { reason: 'Phone A OTP' });
        return {
          ok: false, exitCode: 2, outcome: 'unknown',
          reason: { code: 'paused_for_human', message: 'paused' },
          error: { code: 'paused_for_human', message: 'paused' },
        };
      },
    },
  });
  t.after(() => fCancel.close());
  const callCancel = async (name, args) => {
    const res = await hCancel({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name, arguments: args } });
    return JSON.parse(res.result.content[0].text);
  };
  const prepC = await callCancel('kakao_send_prepare', { room: 'Room A', message: 'hello', stage: 'draft' });
  const canc = await callCancel('kakao_send_cancel', { confirmation_id: prepC.confirmation.confirmationId });
  assert.equal(canc.confirmation.cleanupStatus, 'unknown');
  assert.equal(pCancel.status(null).paused, true);
  assert.equal(pCancel.status(null).persistent, true);

  // 4. SoM focus tap unknown pins exact-scope lock.
  const somPause = new PauseController();
  const somServices = createAppServices({
    pauseController: somPause,
    fleetOptions: { ...tempState(t), captureScreenshotOnStuck: false },
    runner: {
      async readScreen() {
        return {
          ok: true,
          screen: { width: 400, height: 800, apps: [{ bundle_id: 'com.test', name: 'Test' }] },
          elements: [{ id: '1', role: 'text_field', label: 'Search', frame: { x: 20, y: 100, w: 200, h: 40 }, enabled: true }],
        };
      },
      async tapPoint() {
        somPause.pause('PHONE-A', { reason: 'Phone A OTP' });
        return { ok: false, exitCode: 2, outcome: 'unknown', error: { code: 'paused_for_human', message: 'paused' } };
      },
    },
  });
  t.after(() => somServices.fleet.close());
  const obs = await somServices.somController.observe({ ocr: false });
  assert.equal(obs.state, 'succeeded');
  const typedRes = await somServices.somController.type({ target: '@e1', text: 'hello' });
  assert.equal(typedRes.error.outcome, 'unknown');
  assert.equal(somPause.status(null).paused, true);
  assert.equal(somPause.status(null).persistent, true);

  // 5. Fleet verify recipe returning paused_for_human + not_sent does not retry and preserves user pause reason.
  let verifyCalls = 0;
  const fVerify = new FleetManager({
    ...tempState(t),
    captureScreenshotOnStuck: false,
    runner: {
      async runRecipe() {
        verifyCalls += 1;
        fVerify.pauseController.pause('PHONE-A', { reason: 'User OTP' });
        return {
          ok: false, exitCode: 1, outcome: 'not_sent',
          reason: { code: 'paused_for_human', message: 'paused' },
          error: { code: 'paused_for_human', message: 'paused' },
        };
      },
    },
  });
  t.after(() => fVerify.close());
  fVerify.registerDevice({ udid: 'PHONE-A', alias: 'phone-a' });
  const jv = fVerify.enqueue({
    device: 'PHONE-A',
    workflow: {
      name: 'verify-pause',
      steps: [{ id: 'v1', kind: 'verify', recipe: 'coupang-search', args: { query: 'soap' }, retries: 2, delayMs: 10 }],
    },
  }).jobId;
  await until(() => fVerify.getJob(jv).state === 'paused_stuck');
  await settle();
  assert.equal(verifyCalls, 1, 'verify step must not retry after paused_for_human');
  assert.equal(fVerify.pauseController.status('PHONE-A').reason, 'User OTP');
});

test('Fleet merges external disk pauses, rejects invalid UTF-8 / mismatched udid, and disk-only pause stops Kakao confirm sent', async (t) => {
  const { readFileSync } = await import('node:fs');

  // 1. External disk pause written during step 1 of a 2-step job must NOT be wiped by _saveState and must block step 2.
  for (const key of ['phone-a', 'default']) {
    const dir = mkdtempSync(join(tmpdir(), `ifa-disk-merge-${key}-`));
    t.after(() => rmSync(dir, { recursive: true, force: true }));
    const ran = [];
    const fleet = new FleetManager({
      stateDir: dir,
      captureScreenshotOnStuck: false,
      runner: {
        async runRecipe(_recipe, args) {
          ran.push(args.step);
          if (args.step === 'one') {
            const statePath = join(dir, 'state.json');
            const cur = JSON.parse(readFileSync(statePath, 'utf8'));
            cur.paused[key] = key === 'default'
              ? { udid: null, paused: true, reason: 'External disk pause', persistent: true }
              : { udid: 'PHONE-A', paused: true, reason: 'External disk pause' };
            writeFileSync(statePath, JSON.stringify(cur), 'utf8');
          }
          return { ok: true, outputs: { step: args.step } };
        },
      },
    });
    t.after(() => fleet.close());
    fleet.registerDevice({ udid: 'PHONE-A', alias: 'phone-a' });
    const job = fleet.enqueue({
      device: 'PHONE-A',
      workflow: {
        name: 'two-step',
        steps: [
          { id: 's1', kind: 'script', recipe: 'coupang-search', args: { step: 'one' } },
          { id: 's2', kind: 'script', recipe: 'coupang-search', args: { step: 'two' } },
        ],
      },
    });
    await until(() => fleet.getJob(job.jobId).state === 'paused_stuck');
    await settle();
    assert.deepEqual(ran, ['one'], `step 2 must not run after external disk pause (${key})`);
    const onDisk = JSON.parse(readFileSync(join(dir, 'state.json'), 'utf8'));
    assert.equal(onDisk.paused[key]?.paused, true, `external disk pause (${key}) must survive _saveState`);
    assert.equal(onDisk.paused[key]?.reason, 'External disk pause');
  }

  // 2. Invalid UTF-8 bytes, mismatched udid, and non-string udid fail closed without overwriting or throwing in constructor.
  const badFiles = [
    Buffer.from([0x7b, 0x22, 0x70, 0x61, 0x75, 0x73, 0x65, 0x64, 0x22, 0x3a, 0x7b, 0x7d, 0x2c, 0x22, 0x78, 0x22, 0x3a, 0x22, 0xff, 0xfe, 0x22, 0x7d]),
    Buffer.from('{"version":1}'),
    Buffer.from('{"version":1,"paused":{"phone-a":{"udid":"PHONE-B","paused":true}}}'),
    Buffer.from('{"version":1,"paused":{"phone-a":{"udid":123,"paused":true}}}'),
  ];
  for (const rawBuf of badFiles) {
    const dir = mkdtempSync(join(tmpdir(), 'ifa-bad-utf8-udid-'));
    t.after(() => rmSync(dir, { recursive: true, force: true }));
    const statePath = join(dir, 'state.json');
    writeFileSync(statePath, rawBuf);
    const fleet = new FleetManager({ stateDir: dir, captureScreenshotOnStuck: false, runner: recordingRunner() });
    t.after(() => fleet.close());
    assert.equal(fleet.pauseController.status(null).paused, true);
    assert.throws(() => fleet.enqueue({ device: 'PHONE-A', workflow: steps('x') }), { code: 'fleet_state_corrupted' });
    assert.ok(readFileSync(statePath).equals(rawBuf), 'corrupted state.json must stay byte-identical');
  }

  // 3. Disk-only pause written during kakao_send_confirm prevents confirmation.state='sent' and strips answer.sent.
  const dirK = mkdtempSync(join(tmpdir(), 'ifa-disk-kakao-'));
  t.after(() => rmSync(dirK, { recursive: true, force: true }));
  const { handleMessage, fleet: fk } = createAppApiMcpHandler({
    confirmToken: 'human-secret-42',
    fleetOptions: { stateDir: dirK, captureScreenshotOnStuck: false },
    runner: {
      async runRecipe(recipe) {
        if (recipe === 'kakao-send-prepare') {
          return { ok: true, outputs: { prepared: true, room: 'Room A', message: 'hello', typedValue: 'hello', wroteDraft: true } };
        }
        writeFileSync(
          join(dirK, 'state.json'),
          JSON.stringify({ version: 1, paused: { 'phone-a': { udid: 'PHONE-A', paused: true, reason: 'Disk OTP' } } }),
          'utf8',
        );
        return { ok: true, outputs: { sent: true, room: 'Room A', message: 'hello' } };
      },
    },
  });
  t.after(() => fk.close());
  const callK = async (name, args) => {
    const res = await handleMessage({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name, arguments: args } });
    return JSON.parse(res.result.content[0].text);
  };
  const prep = await callK('kakao_send_prepare', { udid: 'PHONE-A', room: 'Room A', message: 'hello' });
  const conf = await callK('kakao_send_confirm', {
    confirmation_id: prep.confirmation.confirmationId,
    expected_room: 'Room A',
    expected_message: 'hello',
    approve: true,
    confirm_token: 'human-secret-42',
  });
  assert.equal(conf.confirmation.state, 'unknown');
  assert.equal(conf.state, 'needs_user_control');
  assert.equal(conf.answer, null, 'answer.sent must not leak on unknown outcome');
  assert.equal(fk.pauseController.status('PHONE-A').reason, 'Disk OTP');

  // 4. Separate PauseController snapshot with same ownerPid written during step 1 is merged by Fleet and blocks step 2.
  const dirPid = mkdtempSync(join(tmpdir(), 'ifa-same-pid-pause-'));
  t.after(() => rmSync(dirPid, { recursive: true, force: true }));
  const pidRan = [];
  const otherPc = new PauseController();
  const fleetPid = new FleetManager({
    stateDir: dirPid,
    captureScreenshotOnStuck: false,
    runner: {
      async runRecipe(_recipe, args) {
        pidRan.push(args.step);
        if (args.step === 'first') {
          otherPc.pause(null, { reason: 'Same-PID global pause' });
          const statePath = join(dirPid, 'state.json');
          const cur = JSON.parse(readFileSync(statePath, 'utf8'));
          cur.paused = otherPc.snapshot();
          writeFileSync(statePath, JSON.stringify(cur), 'utf8');
        }
        return { ok: true, outputs: {} };
      },
    },
  });
  t.after(() => fleetPid.close());
  fleetPid.registerDevice({ udid: 'PHONE-A', alias: 'phone-a' });
  const jPid = fleetPid.enqueue({
    device: 'PHONE-A',
    workflow: {
      name: 'same-pid',
      steps: [
        { id: 's1', kind: 'script', recipe: 'coupang-search', args: { step: 'first' } },
        { id: 's2', kind: 'script', recipe: 'coupang-search', args: { step: 'second' } },
      ],
    },
  });
  await until(() => fleetPid.getJob(jPid.jobId).state === 'paused_stuck');
  await settle();
  assert.deepEqual(pidRan, ['first']);
  assert.equal(JSON.parse(readFileSync(join(dirPid, 'state.json'), 'utf8')).paused.default?.paused, true);

  // 5. MCP coupang_search paused globally + unknown pins PHONE-A (survives global resume); kakao_send_prepare ax_timeout unknown pins lock.
  let mcpSearchCalls = 0;
  const { handleMessage: hMcp, fleet: fMcp, pauseController: pMcp } = createAppApiMcpHandler({
    confirmToken: 'human-secret-42',
    fleetOptions: { ...tempState(t), captureScreenshotOnStuck: false },
    runner: {
      async runRecipe(recipe) {
        if (recipe === 'coupang-search') {
          mcpSearchCalls += 1;
          pMcp.pause(null, { reason: 'Global OTP' });
          return {
            ok: false, exitCode: 2, outcome: 'unknown',
            reason: { code: 'paused_for_human', message: 'paused' },
            error: { code: 'paused_for_human', message: 'paused' },
          };
        }
        return { ok: false, exitCode: 2, outcome: 'unknown', error: { code: 'ax_timeout', message: 'ax stalled' } };
      },
    },
  });
  t.after(() => fMcp.close());
  const callMcp = async (name, args) => {
    const res = await hMcp({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name, arguments: args } });
    return JSON.parse(res.result.content[0].text);
  };
  await callMcp('coupang_search', { udid: 'PHONE-A', query: 'soap' });
  assert.equal(pMcp.status('PHONE-A').paused, true);
  fMcp.handleExternalResume(null);
  const blockedAgain = await callMcp('coupang_search', { udid: 'PHONE-A', query: 'soap' });
  assert.equal(blockedAgain.error.code, 'paused_for_human');
  assert.equal(mcpSearchCalls, 1);

  await callMcp('kakao_send_prepare', { udid: 'PHONE-B', room: 'Room A', message: 'hello', stage: 'draft' });
  assert.equal(pMcp.status('PHONE-B').paused, true);

  // 6. ELOOP symlink loop, named udid:null, uppercase key + persistent dead-PID default on Standalone,
  //    persistent upgrade on Fleet save, and MCP device_pause({udid:"default"}) -> device_resume({}).
  const { symlinkSync, lstatSync } = await import('node:fs');
  const { StandalonePauseController } = await import('../lib/pause.mjs');

  const dirLoop = mkdtempSync(join(tmpdir(), 'ifa-eloop-'));
  t.after(() => rmSync(dirLoop, { recursive: true, force: true }));
  const loopPath = join(dirLoop, 'state.json');
  symlinkSync(loopPath, loopPath);
  const fLoop = new FleetManager({ stateDir: dirLoop, captureScreenshotOnStuck: false, runner: recordingRunner() });
  t.after(() => fLoop.close());
  assert.equal(fLoop.pauseController.status(null).paused, true);
  assert.throws(() => fLoop.enqueue({ device: 'PHONE-A', workflow: steps('x') }), { code: 'fleet_state_corrupted' });
  assert.equal(lstatSync(loopPath).isSymbolicLink(), true, 'ELOOP symlink must not be overwritten');
  const spLoop = new StandalonePauseController();
  spLoop.stateDir = dirLoop;
  spLoop.statePath = loopPath;
  assert.equal(spLoop.activePause('PHONE-A')?.paused, true);

  // Named key with udid:null fails closed; uppercase key and dead-PID persistent default are honored by Standalone.
  const dirNorm = mkdtempSync(join(tmpdir(), 'ifa-standalone-norm-'));
  t.after(() => rmSync(dirNorm, { recursive: true, force: true }));
  const spNorm = new StandalonePauseController();
  spNorm.stateDir = dirNorm;
  spNorm.statePath = join(dirNorm, 'state.json');
  writeFileSync(spNorm.statePath, '{"version":1,"paused":{"phone-a":{"udid":null,"paused":true}}}');
  assert.equal(spNorm.activePause('PHONE-B')?.paused, true, 'named udid:null must fail closed');
  writeFileSync(spNorm.statePath, '{"version":1,"paused":{"PHONE-A":{"udid":"PHONE-A","paused":true,"reason":"Upper"}}}');
  assert.equal(spNorm.activePause('phone-a')?.paused, true);
  writeFileSync(spNorm.statePath, '{"version":1,"paused":{"default":{"udid":null,"paused":true,"persistent":true,"ownerPid":999999,"reason":"Perm"}}}');
  assert.equal(spNorm.activePause('phone-a')?.paused, true);

  // Memory non-persistent default upgraded to persistent:true when disk has persistent:true.
  const dirUp = mkdtempSync(join(tmpdir(), 'ifa-persist-up-'));
  t.after(() => rmSync(dirUp, { recursive: true, force: true }));
  const fUp = new FleetManager({ stateDir: dirUp, captureScreenshotOnStuck: false, runner: recordingRunner() });
  t.after(() => fUp.close());
  fUp.pauseController.pause(null, { reason: 'Non-persistent' });
  const curUp = JSON.parse(readFileSync(join(dirUp, 'state.json'), 'utf8'));
  curUp.paused.default.persistent = true;
  writeFileSync(join(dirUp, 'state.json'), JSON.stringify(curUp));
  fUp._saveState();
  assert.equal(JSON.parse(readFileSync(join(dirUp, 'state.json'), 'utf8')).paused.default?.persistent, true);

  // MCP device_pause({udid:"default"}) -> device_resume({}) works cleanly.
  const { handleMessage: hDef, fleet: fDef } = createAppApiMcpHandler({
    fleetOptions: { ...tempState(t), captureScreenshotOnStuck: false },
    runner: recordingRunner(),
  });
  t.after(() => fDef.close());
  const callDef = async (name, args) => {
    const res = await hDef({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name, arguments: args } });
    return JSON.parse(res.result.content[0].text);
  };
  const dp = await callDef('device_pause', { udid: 'default', reason: 'Global' });
  assert.equal(dp.ok, true);
  assert.equal(dp.control.udid, null);
  const dr = await callDef('device_resume', {});
  assert.equal(dr.ok, true);
  assert.equal(dr.control.wasPaused, true);

  // 7. External live ownerPid & pausedAt preserved on Fleet save; invalid ownerPid/persistent rejected;
  //    MCP coupang_orders unknown tap locks the phone.
  const dirExt = mkdtempSync(join(tmpdir(), 'ifa-ext-owner-'));
  t.after(() => rmSync(dirExt, { recursive: true, force: true }));
  const extPausedAt = '2026-12-24T01:02:03.456Z';
  const parentPid = process.ppid > 1 ? process.ppid : process.pid + 1;
  writeFileSync(
    join(dirExt, 'state.json'),
    JSON.stringify({
      version: 1,
      paused: {
        default: { udid: null, paused: true, reason: 'Parent takeover', pausedAt: extPausedAt, ownerPid: parentPid },
      },
    }),
  );
  const fExt = new FleetManager({ stateDir: dirExt, captureScreenshotOnStuck: false, runner: recordingRunner() });
  t.after(() => fExt.close());
  fExt.pauseController.pause('PHONE-Z', { reason: 'Other phone' });
  const savedExt = JSON.parse(readFileSync(join(dirExt, 'state.json'), 'utf8'));
  assert.equal(savedExt.paused.default.ownerPid, parentPid, 'external ownerPid must not be overwritten');
  assert.equal(savedExt.paused.default.pausedAt, extPausedAt, 'external pausedAt must not be overwritten');

  // Invalid ownerPid / persistent metadata fail closed without overwriting state.json.
  for (const bad of [
    '{"version":1,"paused":{"default":{"paused":true,"ownerPid":"invalid"}}}',
    '{"version":1,"paused":{"default":{"paused":true,"ownerPid":0}}}',
    '{"version":1,"paused":{"default":{"paused":true,"persistent":"true","ownerPid":999999}}}',
  ]) {
    const dirBad = mkdtempSync(join(tmpdir(), 'ifa-bad-meta-'));
    t.after(() => rmSync(dirBad, { recursive: true, force: true }));
    const pBad = join(dirBad, 'state.json');
    writeFileSync(pBad, bad);
    const fBad = new FleetManager({ stateDir: dirBad, captureScreenshotOnStuck: false, runner: recordingRunner() });
    t.after(() => fBad.close());
    assert.equal(fBad.pauseController.status(null).paused, true, `Fleet must fail closed on ${bad}`);
    assert.throws(() => fBad.enqueue({ device: 'PHONE-A', workflow: steps('x') }), { code: 'fleet_state_corrupted' });
    assert.equal(readFileSync(pBad, 'utf8'), bad, `Fleet must not overwrite ${bad}`);
    const spBad = new StandalonePauseController();
    spBad.stateDir = dirBad;
    spBad.statePath = pBad;
    assert.equal(spBad.activePause('PHONE-A')?.paused, true, `Standalone must fail closed on ${bad}`);
  }

  // MCP coupang_orders with unknown tap outcome locks the phone and blocks retry.
  let ordersCalls = 0;
  const { handleMessage: hOrd, fleet: fOrd, pauseController: pOrd } = createAppApiMcpHandler({
    fleetOptions: { ...tempState(t), captureScreenshotOnStuck: false },
    runner: {
      async runRecipe(recipe) {
        if (recipe === 'coupang-orders') {
          ordersCalls += 1;
          return {
            ok: false,
            exitCode: 2,
            outcome: 'unknown',
            inputs_sent: 2,
            failed_call: { cmd: 'tap', outcome: 'unknown' },
            reason: { code: 'input_failed', message: 'tap uncertain' },
            error: { code: 'script_failed', message: 'tap uncertain', outcome: 'unknown' },
          };
        }
        return { ok: true, outputs: {} };
      },
    },
  });
  t.after(() => fOrd.close());
  const callOrd = async (name, args) => {
    const res = await hOrd({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name, arguments: args } });
    return JSON.parse(res.result.content[0].text);
  };
  const ord1 = await callOrd('coupang_orders', { udid: 'PHONE-C', limit: 5 });
  assert.equal(ord1.state, 'failed');
  assert.equal(pOrd.status('PHONE-C').paused, true, 'MCP coupang_orders unknown tap must lock phone');
  const ord2 = await callOrd('coupang_orders', { udid: 'PHONE-C', limit: 5 });
  assert.equal(ord2.error.code, 'paused_for_human');
  assert.equal(ordersCalls, 1, 'second coupang_orders call must be blocked by lock');

  // 8. Round 9 regressions (P1-8, P1-9, P1-10):
  //    a) Dangling symlink fails closed without overwriting; trailing-space key rejected; ownerPid:1 treated as alive.
  const dirDang = mkdtempSync(join(tmpdir(), 'ifa-dangling-'));
  t.after(() => rmSync(dirDang, { recursive: true, force: true }));
  const dangPath = join(dirDang, 'state.json');
  symlinkSync(join(dirDang, 'missing-target.json'), dangPath);
  const fDang = new FleetManager({ stateDir: dirDang, captureScreenshotOnStuck: false, runner: recordingRunner() });
  t.after(() => fDang.close());
  assert.equal(fDang.pauseController.status(null).paused, true, 'dangling symlink must fail closed in Fleet');
  assert.throws(() => fDang.enqueue({ device: 'PHONE-A', workflow: steps('x') }), { code: 'fleet_state_corrupted' });
  assert.equal(lstatSync(dangPath).isSymbolicLink(), true, 'dangling symlink must not be overwritten');
  const spDang = new StandalonePauseController();
  spDang.stateDir = dirDang;
  spDang.statePath = dangPath;
  assert.equal(spDang.activePause('PHONE-A')?.paused, true, 'dangling symlink must fail closed in Standalone');

  for (const badKey of ['{"version":1,"paused":{"phone-a ":{"paused":true}}}', '{"version":1,"paused":{"default ":{"paused":true}}}']) {
    const dirKey = mkdtempSync(join(tmpdir(), 'ifa-bad-key-'));
    t.after(() => rmSync(dirKey, { recursive: true, force: true }));
    const pKey = join(dirKey, 'state.json');
    writeFileSync(pKey, badKey);
    const fKey = new FleetManager({ stateDir: dirKey, captureScreenshotOnStuck: false, runner: recordingRunner() });
    t.after(() => fKey.close());
    assert.equal(fKey.pauseController.status(null).paused, true);
    assert.equal(readFileSync(pKey, 'utf8'), badKey);
    const spKey = new StandalonePauseController();
    spKey.stateDir = dirKey;
    spKey.statePath = pKey;
    assert.equal(spKey.activePause('PHONE-B')?.paused, true);
  }

  const dirPid1 = mkdtempSync(join(tmpdir(), 'ifa-pid1-'));
  t.after(() => rmSync(dirPid1, { recursive: true, force: true }));
  const pPid1 = join(dirPid1, 'state.json');
  writeFileSync(pPid1, '{"version":1,"paused":{"default":{"udid":null,"paused":true,"ownerPid":1,"reason":"init"}}}');
  const fPid1 = new FleetManager({ stateDir: dirPid1, captureScreenshotOnStuck: false, runner: recordingRunner() });
  t.after(() => fPid1.close());
  assert.equal(fPid1.pauseController.status(null).paused, true, 'ownerPid:1 must remain active in Fleet');
  fPid1._saveState();
  assert.equal(JSON.parse(readFileSync(pPid1, 'utf8')).paused.default?.ownerPid, 1);
  const spPid1 = new StandalonePauseController();
  spPid1.stateDir = dirPid1;
  spPid1.statePath = pPid1;
  assert.equal(spPid1.activePause('PHONE-A')?.paused, true, 'ownerPid:1 must remain active in Standalone');

  //    b) In-memory global pause adopts newer live external ownerPid written on disk before saving another phone.
  const dirMerge = mkdtempSync(join(tmpdir(), 'ifa-ext-merge-'));
  t.after(() => rmSync(dirMerge, { recursive: true, force: true }));
  const fMerge = new FleetManager({ stateDir: dirMerge, captureScreenshotOnStuck: false, runner: recordingRunner() });
  t.after(() => fMerge.close());
  fMerge.pauseController.pause(null, { reason: 'Child initial global' });
  const parentPausedAt = '2026-12-24T05:06:07.890Z';
  const curMerge = JSON.parse(readFileSync(join(dirMerge, 'state.json'), 'utf8'));
  curMerge.paused.default = { udid: null, paused: true, reason: 'Parent global', pausedAt: parentPausedAt, ownerPid: parentPid };
  writeFileSync(join(dirMerge, 'state.json'), JSON.stringify(curMerge));
  fMerge.pauseController.pause('PHONE-Y', { reason: 'Other phone' });
  const savedMerge = JSON.parse(readFileSync(join(dirMerge, 'state.json'), 'utf8'));
  assert.equal(savedMerge.paused.default.ownerPid, parentPid, 'must adopt live external ownerPid over child in-memory pause');
  assert.equal(savedMerge.paused.default.pausedAt, parentPausedAt);

  //    c) coupang-orders script_timeout (inputs_sent:2, no failed_call) locks phone on BOTH MCP and HTTP (skipping AI fallback).
  let ordToMcp = 0;
  const timeoutResp = {
    ok: false,
    exitCode: 2,
    outcome: 'unknown',
    inputs_sent: 2,
    error: { code: 'script_timeout', message: 'the script ran longer than it is allowed to' },
  };
  const { handleMessage: hTo, fleet: fTo, pauseController: pTo } = createAppApiMcpHandler({
    fleetOptions: { ...tempState(t), captureScreenshotOnStuck: false },
    runner: {
      async runRecipe() {
        ordToMcp += 1;
        return timeoutResp;
      },
    },
  });
  t.after(() => fTo.close());
  const callTo = async (name, args) => {
    const res = await hTo({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name, arguments: args } });
    return JSON.parse(res.result.content[0].text);
  };
  await callTo('coupang_orders', { udid: 'PHONE-T', limit: 5 });
  assert.equal(pTo.status('PHONE-T').paused, true);
  const to2 = await callTo('coupang_orders', { udid: 'PHONE-T', limit: 5 });
  assert.equal(to2.error.code, 'paused_for_human');
  assert.equal(ordToMcp, 1);

  let ordToHttp = 0;
  let aiToHttp = 0;
  const httpTo = createAppApiServer({
    apiToken: 'tok-a',
    confirmToken: 'tok-b',
    fleetOptions: { ...tempState(t), captureScreenshotOnStuck: false },
    runner: {
      async runRecipe() {
        ordToHttp += 1;
        return timeoutResp;
      },
    },
    aiFallback: async () => {
      aiToHttp += 1;
      return { ok: true, answer: { orders: [] } };
    },
  });
  await new Promise((resolve) => httpTo.server.listen(0, '127.0.0.1', resolve));
  t.after(() => {
    httpTo.server.closeAllConnections?.();
    httpTo.server.close();
    httpTo.fleet.close();
  });
  const toPort = httpTo.server.address().port;
  const postTo = async () => {
    const r = await fetch(`http://127.0.0.1:${toPort}/v1/apps/coupang/orders`, {
      method: 'POST',
      headers: {
        authorization: 'Bearer tok-a',
        'content-type': 'application/json',
      },
      body: JSON.stringify({ udid: 'PHONE-T', limit: 5 }),
    });
    return { status: r.status, body: await r.json() };
  };
  const h1 = await postTo();
  assert.equal(h1.status, 502);
  assert.equal(h1.body.path, 'recipe');
  assert.equal(aiToHttp, 0, 'HTTP must not run AI fallback after coupang-orders script_timeout with inputs_sent=2');
  const h2 = await postTo();
  assert.equal(h2.body.error.code, 'paused_for_human');
  assert.equal(ordToHttp, 1);

  // 9. Round 10 regressions (P1-16, P1-17):
  //    a) Standalone pinUnknownOutcome does not crash if state.json was corrupted mid-run, and leaves file untouched.
  const dirMidCorrupt = mkdtempSync(join(tmpdir(), 'ifa-mid-corrupt-'));
  t.after(() => rmSync(dirMidCorrupt, { recursive: true, force: true }));
  const spMid = new StandalonePauseController();
  spMid.stateDir = dirMidCorrupt;
  spMid.statePath = join(dirMidCorrupt, 'state.json');
  writeFileSync(spMid.statePath, '{"version":1,"paused":{}}');
  const midRes = await spMid.withWriteLock('PHONE-A', async () => {
    writeFileSync(spMid.statePath, '{corrupt mid-run');
    spMid.pinUnknownOutcome('PHONE-A', 'Interrupted', { preserveReason: true });
    return { state: 'needs_user_control', error: { code: 'paused_for_human', outcome: 'unknown' } };
  });
  assert.equal(midRes.error.code, 'paused_for_human');
  assert.equal(readFileSync(spMid.statePath, 'utf8'), '{corrupt mid-run', 'corrupt file must be preserved untouched');

  //    b) UTF-8 BOM and float-syntax ownerPid (999999.0, 1e5) fail closed in Fleet & Standalone without overwriting (matches Rust).
  for (const rawBuf of [
    Buffer.concat([Buffer.from([0xef, 0xbb, 0xbf]), Buffer.from('{"version":1,"paused":{}}')]),
    Buffer.from('{"version":1,"paused":{"default":{"paused":true,"ownerPid":999999.0}}}'),
    Buffer.from('{"version":1,"paused":{"default":{"paused":true,"ownerPid":1e5}}}'),
  ]) {
    const dirParity = mkdtempSync(join(tmpdir(), 'ifa-parity-'));
    t.after(() => rmSync(dirParity, { recursive: true, force: true }));
    const pParity = join(dirParity, 'state.json');
    writeFileSync(pParity, rawBuf);
    const fParity = new FleetManager({ stateDir: dirParity, captureScreenshotOnStuck: false, runner: recordingRunner() });
    t.after(() => fParity.close());
    assert.equal(fParity.pauseController.status(null).paused, true);
    fParity.pauseController.pause('PHONE-OTHER', { reason: 'Should not overwrite' });
    assert.deepEqual(readFileSync(pParity), rawBuf, 'Fleet must not overwrite BOM or float-ownerPid state');
    const spParity = new StandalonePauseController();
    spParity.stateDir = dirParity;
    spParity.statePath = pParity;
    assert.equal(spParity.activePause('PHONE-A')?.paused, true);
  }

  // 10. Round 11 regressions (P1-18, P1-19, P1-20):
  //     a) P1-18: expired global pause replaced by live external ownerPid with identical pausedAt must not be dropped.
  const dirExp = mkdtempSync(join(tmpdir(), 'ifa-exp-same-ts-'));
  t.after(() => rmSync(dirExp, { recursive: true, force: true }));
  const sameTs = '2026-12-24T09:00:00.000Z';
  const pExp = join(dirExp, 'state.json');
  writeFileSync(
    pExp,
    JSON.stringify({
      version: 1,
      paused: { default: { udid: null, paused: true, reason: 'Stale own', pausedAt: sameTs, ownerPid: 999_999_999 } },
    }),
  );
  const fExp = new FleetManager({ stateDir: dirExp, captureScreenshotOnStuck: false, runner: recordingRunner() });
  t.after(() => fExp.close());
  assert.equal(fExp.pauseController.status(null).paused, false);
  writeFileSync(
    pExp,
    JSON.stringify({
      version: 1,
      paused: { default: { udid: null, paused: true, reason: 'Live external', pausedAt: sameTs, ownerPid: parentPid } },
    }),
  );
  fExp.pauseController.pause('PHONE-W', { reason: 'Other phone' });
  const savedExp = JSON.parse(readFileSync(pExp, 'utf8'));
  assert.equal(savedExp.paused.default?.ownerPid, parentPid, 'live external owner with same pausedAt must survive save');

  //     b) P1-19 & P1-20: lone surrogate, non-finite number (1e999), and non-string reason ({toString:null}) fail closed
  //        without overwriting state.json and without crashing standalone pinUnknownOutcome.
  for (const badJson of [
    '{"version":1,"paused":{"phone-b":{"paused":false,"reason":"\\ud800"}}}',
    '{"version":1,"paused":{"phone-b":{"paused":false,"pausedAt":1e999}}}',
    '{"version":1,"paused":{"phone-a":{"paused":true,"reason":{"toString":null}}}}',
  ]) {
    const dirBad2 = mkdtempSync(join(tmpdir(), 'ifa-json-parity-'));
    t.after(() => rmSync(dirBad2, { recursive: true, force: true }));
    const pBad2 = join(dirBad2, 'state.json');
    writeFileSync(pBad2, badJson);
    const fBad2 = new FleetManager({ stateDir: dirBad2, captureScreenshotOnStuck: false, runner: recordingRunner() });
    t.after(() => fBad2.close());
    assert.equal(fBad2.pauseController.status(null).paused, true, `Fleet must fail closed on ${badJson}`);
    fBad2.pauseController.pause('PHONE-OTHER', { reason: 'No overwrite' });
    assert.equal(readFileSync(pBad2, 'utf8'), badJson, `Fleet must preserve ${badJson}`);

    const spBad2 = new StandalonePauseController();
    spBad2.stateDir = dirBad2;
    spBad2.statePath = pBad2;
    assert.equal(spBad2.activePause('PHONE-A')?.paused, true, `Standalone must fail closed on ${badJson}`);
    const resBad2 = await spBad2.withWriteLock('PHONE-A', async () => {
      spBad2.pinUnknownOutcome('PHONE-A', 'Fallback', { preserveReason: true });
      return { ok: false, error: { code: 'paused_for_human', outcome: 'unknown' } };
    });
    assert.equal(resBad2.error.code, 'paused_for_human');
    assert.equal(readFileSync(pBad2, 'utf8'), badJson);
  }

  // 11. Round 12 regressions (P1-22, P1-23, P1-24, P1-25):
  //     a) P1-22 & P1-23: 127 nested arrays, duplicate-key lone surrogate, Kelvin sign UDID, and case-colliding keys
  //        all fail closed in Fleet & Standalone without overwriting state.json (matching Rust).
  const deep127 = `{"paused":{},"x":${'['.repeat(127)}${']'.repeat(127)}}`;
  for (const badParity of [
    deep127,
    '{"paused":{"phone-b":{"paused":false,"reason":"\\ud800","reason":"ok"}}}',
    '{"paused":{"k":{"udid":"\\u212a","paused":false}}}',
    '{"paused":{"default":{"paused":true,"ownerPid":1},"DEFAULT":{"paused":true,"ownerPid":1}}}',
    '{"paused":{"phone-a":{"paused":false},"PHONE-A":{"paused":false}}}',
    '{"paused":{"phone-a":{"paused":true},"phone-a":{"paused":false}}}',
    '{"paused":{"phone-a":{"paused":true,"paused":false}}}',
    '{"paused":{},"x":1.7976931348623158e308}',
  ]) {
    const dirP22 = mkdtempSync(join(tmpdir(), 'ifa-p22-'));
    t.after(() => rmSync(dirP22, { recursive: true, force: true }));
    const p22 = join(dirP22, 'state.json');
    writeFileSync(p22, badParity);
    const f22 = new FleetManager({ stateDir: dirP22, captureScreenshotOnStuck: false, runner: recordingRunner() });
    t.after(() => f22.close());
    assert.equal(f22.pauseController.status(null).paused, true, `Fleet must fail closed on ${badParity.slice(0, 60)}`);
    f22.pauseController.pause('PHONE-C', { reason: 'No overwrite' });
    assert.equal(readFileSync(p22, 'utf8'), badParity, 'Fleet must not overwrite rejected state');
    const sp22 = new StandalonePauseController();
    sp22.stateDir = dirP22;
    sp22.statePath = p22;
    assert.equal(sp22.activePause('PHONE-A')?.paused, true);
  }

  //     b) P1-24 & P1-28: lone-surrogate reasons/object keys are sanitized and excessive metadata nesting is rejected (400).
  const { handleMessage: hEmoji, fleet: fEmoji } = createAppApiMcpHandler({
    fleetOptions: { ...tempState(t), captureScreenshotOnStuck: false },
    runner: recordingRunner(),
  });
  t.after(() => fEmoji.close());
  const callEmoji = async (name, args) => {
    const res = await hEmoji({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name, arguments: args } });
    return JSON.parse(res.result.content[0].text);
  };
  const ep = await callEmoji('device_pause', { udid: 'PHONE-E', reason: '🙂'.slice(0, 1) });
  assert.equal(ep.ok, true);
  const er = await callEmoji('device_resume', { udid: 'PHONE-E' });
  assert.equal(er.ok, true, `device_resume must succeed after lone-surrogate reason: ${JSON.stringify(er)}`);
  assert.equal(er.control.wasPaused, true);

  fEmoji.registerDevice({ udid: 'PHONE-META', alias: 'm' });
  let deepMeta = 1;
  for (let i = 0; i < 40; i += 1) deepMeta = [deepMeta];
  assert.throws(
    () => fEmoji.enqueue({ device: 'PHONE-META', workflow: steps('x'), metadata: { deep: deepMeta } }),
    { code: 'invalid_request' },
  );
  fEmoji.enqueue({ device: 'PHONE-META', workflow: steps('x'), metadata: { ['🙂'.slice(0, 1)]: 'ok' } });
  const erMeta = await callEmoji('device_resume', { udid: 'PHONE-META' });
  assert.equal(erMeta.ok, true, 'sanitized object key in metadata must keep state.json valid');

  //     c) P1-25: read-only/unwritable stateDir never corrupts existing state.json or crashes standalone/MCP result reporting,
  //        and P1-30: MCP preserves inputs_sent and clipboard_restored on unknown error responses.
  const { chmodSync } = await import('node:fs');
  const dirRo = mkdtempSync(join(tmpdir(), 'ifa-ro-state-'));
  t.after(() => {
    try { chmodSync(dirRo, 0o700); } catch { /* ignore */ }
    rmSync(dirRo, { recursive: true, force: true });
  });
  const spRo = new StandalonePauseController();
  spRo.stateDir = dirRo;
  spRo.statePath = join(dirRo, 'state.json');
  const originalRo = '{"version":1,"paused":{}}';
  writeFileSync(spRo.statePath, originalRo);
  const roRes = await spRo.withWriteLock('PHONE-R', async () => {
    chmodSync(dirRo, 0o500);
    spRo.pinUnknownOutcome('PHONE-R', 'Interrupted', { preserveReason: true });
    return { ok: false, exitCode: 2, outcome: 'unknown', error: { code: 'paused_for_human', outcome: 'unknown' } };
  });
  assert.equal(roRes.outcome, 'unknown');
  assert.equal(readFileSync(spRo.statePath, 'utf8'), originalRo, 'failed atomic save must never truncate existing state.json');
  // Unwritable lock dir returns structured failure instead of throwing uncaught exception.
  const spRo2 = new StandalonePauseController();
  spRo2.stateDir = dirRo;
  spRo2.statePath = spRo.statePath;
  const lockFail = await spRo2.withWriteLock('PHONE-R2', async () => ({ ok: true }));
  chmodSync(dirRo, 0o700);
  assert.equal(lockFail.state, 'failed');
  assert.equal(lockFail.path, 'pause');

  // P1-30: MCP preserves inputs_sent and clipboard_restored on unknown error responses.
  const { handleMessage: hClip, fleet: fClip } = createAppApiMcpHandler({
    fleetOptions: { ...tempState(t), captureScreenshotOnStuck: false },
    runner: {
      async runRecipe() {
        return {
          ok: false,
          exitCode: 2,
          outcome: 'unknown',
          inputs_sent: 2,
          clipboard_restored: false,
          failed_call: { cmd: 'type', outcome: 'unknown' },
          reason: { code: 'paused_for_human', message: 'paused' },
          error: { code: 'paused_for_human', message: 'paused', outcome: 'unknown' },
        };
      },
    },
  });
  t.after(() => fClip.close());
  const clipRes = await hClip({
    jsonrpc: '2.0',
    id: 1,
    method: 'tools/call',
    params: { name: 'coupang_search', arguments: { udid: 'PHONE-CLIP', query: 'soap' } },
  });
  const clipBody = JSON.parse(clipRes.result.content[0].text);
  assert.equal(clipBody.error.inputs_sent, 2);
  assert.equal(clipBody.error.clipboard_restored, false);

  // 12. Round 14 regressions (P1-31, P1-32, P1-33):
  //     a) P1-31: if persisting `running` state fails before first step, Fleet blocks execution (0 runner calls).
  const dirNoRun = mkdtempSync(join(tmpdir(), 'ifa-norun-'));
  t.after(() => {
    try { chmodSync(dirNoRun, 0o700); } catch { /* ignore */ }
    rmSync(dirNoRun, { recursive: true, force: true });
  });
  let noRunCalls = 0;
  const fNoRun = new FleetManager({
    stateDir: dirNoRun,
    captureScreenshotOnStuck: false,
    runner: {
      async runRecipe() {
        noRunCalls += 1;
        return { ok: true, outputs: {} };
      },
    },
  });
  t.after(() => fNoRun.close());
  fNoRun.registerDevice({ udid: 'PHONE-NR', alias: 'nr' });
  fNoRun._saveState();
  // Enqueue succeeds while writable, then stateDir turns read-only before _executeJob persists `running`.
  const origSaveNr = fNoRun._saveState.bind(fNoRun);
  let nrSaves = 0;
  fNoRun._saveState = (opts) => {
    nrSaves += 1;
    const ok = origSaveNr(opts);
    if (nrSaves === 1) chmodSync(dirNoRun, 0o500);
    return ok;
  };
  const jobNr = fNoRun.enqueue({ device: 'PHONE-NR', workflow: steps('first') });
  await new Promise((r) => setTimeout(r, 80));
  chmodSync(dirNoRun, 0o700);
  assert.equal(noRunCalls, 0, 'Fleet must not execute any input if persisting running state fails');
  assert.equal(fNoRun.getJob(jobNr.jobId).state, 'paused_stuck');

  //     b) P1-32: MCP device_pause returns ok:false when state.json cannot be persisted to disk.
  const dirNoPause = mkdtempSync(join(tmpdir(), 'ifa-nopause-'));
  t.after(() => {
    try { chmodSync(dirNoPause, 0o700); } catch { /* ignore */ }
    rmSync(dirNoPause, { recursive: true, force: true });
  });
  const { handleMessage: hNp, fleet: fNp } = createAppApiMcpHandler({
    fleetOptions: { stateDir: dirNoPause, captureScreenshotOnStuck: false },
    runner: recordingRunner(),
  });
  t.after(() => fNp.close());
  chmodSync(dirNoPause, 0o500);
  const npRes = await hNp({
    jsonrpc: '2.0',
    id: 1,
    method: 'tools/call',
    params: { name: 'device_pause', arguments: { udid: 'PHONE-NP', reason: 'OTP' } },
  });
  chmodSync(dirNoPause, 0o700);
  const npBody = JSON.parse(npRes.result.content[0].text);
  assert.equal(npBody.ok, false, 'device_pause must fail explicitly when disk persistence fails');

  //     c) P1-33: existing valid state.json with 101-level nested job metadata can still be re-saved with a new pause lock.
  const dir101 = mkdtempSync(join(tmpdir(), 'ifa-depth101-'));
  t.after(() => rmSync(dir101, { recursive: true, force: true }));
  let nest101 = 1;
  for (let i = 0; i < 101; i += 1) nest101 = [nest101];
  writeFileSync(
    join(dir101, 'state.json'),
    JSON.stringify({
      version: 1,
      jobs: [{ jobId: 'job_old', udid: 'PHONE-101', state: 'done', metadata: nest101 }],
      deviceQueues: {},
      activeJobs: {},
      paused: {},
      canaries: [],
    }),
  );
  const f101 = new FleetManager({ stateDir: dir101, captureScreenshotOnStuck: false, runner: recordingRunner() });
  t.after(() => f101.close());
  f101.pauseController.pinUnknownOutcome('PHONE-101', 'Unverified input');
  const saved101 = JSON.parse(readFileSync(join(dir101, 'state.json'), 'utf8'));
  assert.equal(saved101.paused['phone-101']?.paused, true, '101-deep legacy job must not prevent saving new pause locks');

  // 13. Round 15 regressions (P1-33 124-deep, P1-34, P1-35, P1-36, P1-37):
  //     a) P1-33: 124-deep array wrapping a number in legacy job metadata (total container depth 127 < 128) re-saves cleanly.
  const dir124 = mkdtempSync(join(tmpdir(), 'ifa-depth124-'));
  t.after(() => rmSync(dir124, { recursive: true, force: true }));
  let nest124 = 1;
  for (let i = 0; i < 124; i += 1) nest124 = [nest124];
  writeFileSync(
    join(dir124, 'state.json'),
    JSON.stringify({
      version: 1,
      jobs: [{ jobId: 'job_124', udid: 'PHONE-124', state: 'done', metadata: nest124 }],
      deviceQueues: {},
      activeJobs: {},
      paused: {},
      canaries: [],
    }),
  );
  const f124 = new FleetManager({ stateDir: dir124, captureScreenshotOnStuck: false, runner: recordingRunner() });
  t.after(() => f124.close());
  f124.pauseController.pinUnknownOutcome('PHONE-124', 'Unverified input');
  assert.equal(JSON.parse(readFileSync(join(dir124, 'state.json'), 'utf8')).paused['phone-124']?.paused, true);

  //     b) P1-34: in-memory pause from failed disk write is still persisted by subsequent pinUnknownOutcome once writable.
  const dirP34 = mkdtempSync(join(tmpdir(), 'ifa-p34-'));
  t.after(() => {
    try { chmodSync(dirP34, 0o700); } catch { /* ignore */ }
    rmSync(dirP34, { recursive: true, force: true });
  });
  const f34 = new FleetManager({ stateDir: dirP34, captureScreenshotOnStuck: false, runner: recordingRunner() });
  t.after(() => f34.close());
  f34._saveState();
  chmodSync(dirP34, 0o500);
  assert.throws(() => f34.pauseAndPersist('PHONE-34', { reason: 'OTP' }));
  chmodSync(dirP34, 0o700);
  f34.pauseController.pinUnknownOutcome('PHONE-34', 'Fallback', { preserveReason: true });
  const saved34 = JSON.parse(readFileSync(join(dirP34, 'state.json'), 'utf8'));
  assert.equal(saved34.paused['phone-34']?.paused, true, 'pinUnknownOutcome must persist previously unsaved memory pause');
  assert.equal(saved34.paused['phone-34']?.reason, 'OTP');

  //     c) P1-35: restart crash-recovery of a `running` job persists `paused_stuck` and the per-phone pause to state.json.
  const dirP35 = mkdtempSync(join(tmpdir(), 'ifa-p35-'));
  t.after(() => rmSync(dirP35, { recursive: true, force: true }));
  writeFileSync(
    join(dirP35, 'state.json'),
    JSON.stringify({
      version: 1,
      jobs: [{ jobId: 'job_crash', udid: 'PHONE-35', state: 'running', updatedAt: new Date().toISOString() }],
      deviceQueues: {},
      activeJobs: { 'phone-35': 'job_crash' },
      paused: {},
      canaries: [],
    }),
  );
  const f35 = new FleetManager({ stateDir: dirP35, captureScreenshotOnStuck: false, runner: recordingRunner() });
  f35.close();
  const sp35 = new StandalonePauseController();
  sp35.stateDir = dirP35;
  sp35.statePath = join(dirP35, 'state.json');
  assert.equal(sp35.activePause('PHONE-35')?.paused, true, 'crash-recovered pause must be persisted to disk on startup');

  //     d) P1-36: runCanary refuses doctor on unwritable stateDir (0 calls) and pins lock if doctor returns unknown.
  const dirP36 = mkdtempSync(join(tmpdir(), 'ifa-p36-'));
  t.after(() => {
    try { chmodSync(dirP36, 0o700); } catch { /* ignore */ }
    rmSync(dirP36, { recursive: true, force: true });
  });
  let docCalls = 0;
  const f36 = new FleetManager({
    stateDir: dirP36,
    captureScreenshotOnStuck: false,
    runner: {
      async doctor() {
        docCalls += 1;
        return { ok: false, exitCode: 2, outcome: 'unknown', error: { code: 'input_failed', message: 'stalled' } };
      },
      async runRecipe() {
        return { ok: true, outputs: {} };
      },
    },
  });
  t.after(() => f36.close());
  f36.registerDevice({ udid: 'PHONE-36', alias: 'c36' });
  chmodSync(dirP36, 0o500);
  const roCanary = await f36.runCanary({ device: 'PHONE-36', workflow: steps('w') });
  chmodSync(dirP36, 0o700);
  assert.equal(roCanary.ok, false);
  assert.equal(docCalls, 0, 'runCanary must not run doctor on unwritable stateDir');
  const unkCanary = await f36.runCanary({ device: 'PHONE-36', workflow: steps('w') });
  assert.equal(unkCanary.ok, false);
  assert.equal(docCalls, 1);
  assert.equal(f36.pauseController.status('PHONE-36').paused, true, 'unknown doctor outcome must lock phone');

  //     e) P1-37: non-pause ownerPid:0 in job metadata and recipe args survives restart & save intact.
  const dirP37 = mkdtempSync(join(tmpdir(), 'ifa-p37-'));
  t.after(() => rmSync(dirP37, { recursive: true, force: true }));
  const f37a = new FleetManager({ stateDir: dirP37, captureScreenshotOnStuck: false, runner: recordingRunner() });
  f37a.registerDevice({ udid: 'PHONE-37', alias: 'p37' });
  f37a.pauseAndPersist('PHONE-37', { reason: 'Hold' });
  const j37 = f37a.enqueue({
    device: 'PHONE-37',
    workflow: { name: 'w37', steps: [{ id: 's1', kind: 'script', recipe: 'coupang-orders', args: { ownerPid: 0 } }] },
    metadata: { ownerPid: 0 },
  });
  f37a.close();
  const f37b = new FleetManager({ stateDir: dirP37, captureScreenshotOnStuck: false, runner: recordingRunner() });
  t.after(() => f37b.close());
  const loaded37 = f37b.getJob(j37.jobId);
  assert.strictEqual(loaded37.metadata.ownerPid, 0, 'job metadata ownerPid:0 must survive restart');
  assert.strictEqual(loaded37.workflow.steps[0].args.ownerPid, 0, 'recipe args ownerPid:0 must survive restart');

  // 14. Round 16 regressions (P1-38 Fleet mid-job save failure, P1-39 HTTP/MCP pre-input write check & persist error):
  //     a) P1-38: 2-step canary whose stateDir becomes unwritable during step 1 stops before step 2 and never returns ok:true.
  const dirP38 = mkdtempSync(join(tmpdir(), 'ifa-p38-'));
  t.after(() => {
    try { chmodSync(dirP38, 0o700); } catch { /* ignore */ }
    rmSync(dirP38, { recursive: true, force: true });
  });
  let step1Calls = 0;
  let step2Calls = 0;
  const f38 = new FleetManager({
    stateDir: dirP38,
    captureScreenshotOnStuck: false,
    runner: {
      async doctor() {
        return { ok: true, ready: true };
      },
      async runRecipe(recipe) {
        if (recipe === 'coupang-orders') {
          step1Calls += 1;
          chmodSync(dirP38, 0o500);
          return { ok: true, outputs: { orders: [] } };
        }
        step2Calls += 1;
        return { ok: true, outputs: { accounts: [] } };
      },
    },
  });
  t.after(() => f38.close());
  f38.registerDevice({ udid: 'PHONE-38', alias: 'c38' });
  const canaryP38 = await f38.runCanary({
    device: 'PHONE-38',
    workflow: {
      name: 'two-step',
      steps: [
        { id: 's1', kind: 'script', recipe: 'coupang-orders' },
        { id: 's2', kind: 'script', recipe: 'toss-accounts' },
      ],
    },
  });
  chmodSync(dirP38, 0o700);
  assert.equal(canaryP38.ok, false, 'canary must fail when step 1 state persistence fails');
  assert.equal(step1Calls, 1);
  assert.equal(step2Calls, 0, 'step 2 must never run after step 1 save failure');
  assert.equal(canaryP38.job?.state, 'paused_stuck');
  assert.equal(f38.canaries.size, 0);

  //     b) P1-39: HTTP and MCP refuse inputs BEFORE calling runner when stateDir is already unwritable,
  //        and surface pause_persisted:false if storage turns unwritable mid-input on an unknown outcome.
  const dirP39 = mkdtempSync(join(tmpdir(), 'ifa-p39-'));
  t.after(() => {
    try { chmodSync(dirP39, 0o700); } catch { /* ignore */ }
    rmSync(dirP39, { recursive: true, force: true });
  });
  let p39TypeCalls = 0;
  let flipReadOnlyMidType = false;
  const p39Runner = {
    async typeText() {
      p39TypeCalls += 1;
      if (flipReadOnlyMidType) chmodSync(dirP39, 0o500);
      return { ok: false, exitCode: 2, outcome: 'unknown', error: { code: 'input_failed', message: 'lost' } };
    },
    async readScreen() {
      return { ok: true, elements: [] };
    },
  };
  const { server: srv39, fleet: flt39 } = createAppApiServer({
    apiToken: 'tok-p39',
    confirmToken: 'cfm-p39',
    host: '127.0.0.1',
    runner: p39Runner,
    fleetOptions: { stateDir: dirP39, captureScreenshotOnStuck: false },
  });
  await new Promise((resolve) => srv39.listen(0, '127.0.0.1', resolve));
  t.after(() => {
    srv39.closeAllConnections?.();
    srv39.close();
    flt39.close();
  });
  const base39 = `http://127.0.0.1:${srv39.address().port}`;
  chmodSync(dirP39, 0o500);
  const roHttp = await fetch(`${base39}/v1/som/type`, {
    method: 'POST',
    headers: { authorization: 'Bearer tok-p39', 'content-type': 'application/json' },
    body: JSON.stringify({ udid: 'PHONE-39', text: 'hi' }),
  });
  const roHttpBody = await roHttp.json();
  assert.equal(roHttp.status, 502);
  assert.equal(roHttpBody.state, 'failed');
  assert.equal(p39TypeCalls, 0, 'HTTP som/type must not send input when stateDir is unwritable');

  const mcp39 = createAppApiMcpHandler({
    runner: p39Runner,
    fleet: flt39,
  });
  const roMcp = await mcp39.handleMessage({
    jsonrpc: '2.0',
    id: 1,
    method: 'tools/call',
    params: { name: 'som_type', arguments: { udid: 'PHONE-39', text: 'hi' } },
  });
  assert.equal(roMcp.result?.isError, true);
  assert.equal(p39TypeCalls, 0, 'MCP som_type must not send input when stateDir is unwritable');

  // Now make writable before input, turn read-only mid-input, and verify pause_persisted:false is reported.
  chmodSync(dirP39, 0o700);
  flipReadOnlyMidType = true;
  const midHttp = await fetch(`${base39}/v1/som/type`, {
    method: 'POST',
    headers: { authorization: 'Bearer tok-p39', 'content-type': 'application/json' },
    body: JSON.stringify({ udid: 'PHONE-39', text: 'hi' }),
  });
  const midHttpBody = await midHttp.json();
  chmodSync(dirP39, 0o700);
  assert.equal(p39TypeCalls, 1);
  assert.equal(midHttpBody.state, 'failed');
  assert.equal(midHttpBody.error?.outcome, 'unknown');
  assert.equal(midHttpBody.error?.pause_persisted, false, 'failed lock persistence must be surfaced to caller');
  assert.equal(flt39.pauseController.status('PHONE-39').paused, true);

  // 15. Round 17 regressions (P1-38 final done save, P1-39 scroll unknown, P1-41..P1-44):
  //     a) P1-38: failure on final `done` commit keeps job out of `done` (transitions to paused_stuck) and fails canary.
  const dirP38b = mkdtempSync(join(tmpdir(), 'ifa-p38b-'));
  t.after(() => rmSync(dirP38b, { recursive: true, force: true }));
  const f38b = new FleetManager({
    stateDir: dirP38b,
    captureScreenshotOnStuck: false,
    runner: {
      async doctor() { return { ok: true, ready: true }; },
      async runRecipe() { return { ok: true, outputs: { accounts: [] } }; },
    },
  });
  t.after(() => f38b.close());
  f38b.registerDevice({ udid: 'PHONE-38B', alias: 'c38b' });
  const origSave38b = f38b._saveState.bind(f38b);
  f38b._saveState = (opts = {}) => {
    if (opts.finalizeJob) {
      f38b.lastSaveError = Object.assign(new Error('ENOSPC'), { code: 'ENOSPC' });
      return false;
    }
    return origSave38b(opts);
  };
  const canary38b = await f38b.runCanary({
    device: 'PHONE-38B',
    workflow: { name: 'one-step', steps: [{ id: 's1', kind: 'script', recipe: 'toss-accounts' }] },
  });
  assert.equal(canary38b.ok, false, 'canary must fail if final done save fails');
  assert.equal(canary38b.job?.state, 'paused_stuck');
  assert.equal(f38b.canaries.size, 0);

  //     b) P1-39: unknown scroll inside toss-accounts pins pause lock over both HTTP and MCP without AI fallback.
  const dirP39b = mkdtempSync(join(tmpdir(), 'ifa-p39b-'));
  t.after(() => rmSync(dirP39b, { recursive: true, force: true }));
  let scrollCalls = 0;
  let aiCalls = 0;
  const scrollRunner = {
    async runRecipe() {
      scrollCalls += 1;
      return {
        ok: false,
        exitCode: 2,
        outcome: 'unknown',
        inputs_sent: 2,
        failed_call: { cmd: 'scroll', outcome: 'unknown' },
        error: { code: 'input_failed', message: 'lost scroll' },
      };
    },
  };
  const { server: srv39b, fleet: flt39b } = createAppApiServer({
    apiToken: 'tok-p39b',
    confirmToken: 'cfm-p39b',
    host: '127.0.0.1',
    runner: scrollRunner,
    aiFallback: async () => { aiCalls += 1; return { ok: true, answer: {} }; },
    fleetOptions: { stateDir: dirP39b, captureScreenshotOnStuck: false },
  });
  await new Promise((resolve) => srv39b.listen(0, '127.0.0.1', resolve));
  t.after(() => {
    srv39b.closeAllConnections?.();
    srv39b.close();
    flt39b.close();
  });
  const base39b = `http://127.0.0.1:${srv39b.address().port}`;
  const r39b = await fetch(`${base39b}/v1/apps/toss/accounts`, {
    method: 'POST',
    headers: { authorization: 'Bearer tok-p39b', 'content-type': 'application/json' },
    body: JSON.stringify({ udid: 'PHONE-39B' }),
  });
  assert.equal(r39b.status, 502);
  assert.equal(aiCalls, 0, 'unknown scroll must not fall back to AI');
  assert.equal(flt39b.pauseController.status('PHONE-39B').paused, true);
  assert.equal(JSON.parse(readFileSync(join(dirP39b, 'state.json'), 'utf8')).paused['phone-39b']?.paused, true);
  const r39b2 = await fetch(`${base39b}/v1/apps/toss/accounts`, {
    method: 'POST',
    headers: { authorization: 'Bearer tok-p39b', 'content-type': 'application/json' },
    body: JSON.stringify({ udid: 'PHONE-39B' }),
  });
  assert.equal(r39b2.status, 409);
  assert.equal(scrollCalls, 1);

  //     c) P1-41: standalone CLI treats a crashed `running` job in state.json (no live lock) as paused.
  const dirP41 = mkdtempSync(join(tmpdir(), 'ifa-p41-'));
  t.after(() => rmSync(dirP41, { recursive: true, force: true }));
  writeFileSync(
    join(dirP41, 'state.json'),
    JSON.stringify({
      version: 1,
      jobs: [{ jobId: 'job_crashed', udid: 'PHONE-41', state: 'running', updatedAt: new Date().toISOString() }],
      deviceQueues: {},
      activeJobs: { 'phone-41': 'job_crashed' },
      paused: {},
      canaries: [],
    }),
  );
  const sp41 = new StandalonePauseController();
  sp41.stateDir = dirP41;
  sp41.statePath = join(dirP41, 'state.json');
  assert.equal(sp41.activePause('PHONE-41')?.paused, true);
  let p41Ran = 0;
  const p41Res = await sp41.withWriteLock('PHONE-41', async () => {
    p41Ran += 1;
    return { state: 'succeeded' };
  });
  assert.equal(p41Ran, 0);
  assert.equal(p41Res.error?.code, 'paused_for_human');

  //     d) P1-42: standalone withWriteLock and Fleet doctor/job surface pause_persisted:false on mid-input EACCES.
  const dirP42 = mkdtempSync(join(tmpdir(), 'ifa-p42-'));
  t.after(() => {
    try { chmodSync(dirP42, 0o700); } catch { /* ignore */ }
    rmSync(dirP42, { recursive: true, force: true });
  });
  const sp42 = new StandalonePauseController();
  sp42.stateDir = dirP42;
  sp42.statePath = join(dirP42, 'state.json');
  const sp42Res = await sp42.withWriteLock('PHONE-42', async () => {
    chmodSync(dirP42, 0o500);
    sp42.pinUnknownOutcome('PHONE-42', 'Unverified input');
    return { ok: false, state: 'failed', error: { code: 'input_failed', outcome: 'unknown' } };
  });
  chmodSync(dirP42, 0o700);
  assert.equal(sp42Res.error?.pause_persisted, false, 'standalone must surface failed lock persistence');

  const f42 = new FleetManager({
    stateDir: dirP42,
    captureScreenshotOnStuck: false,
    runner: {
      async doctor() {
        chmodSync(dirP42, 0o500);
        return { ok: false, exitCode: 2, outcome: 'unknown', error: { code: 'input_failed', message: 'lost' } };
      },
      async runRecipe() {
        chmodSync(dirP42, 0o500);
        return { ok: false, exitCode: 2, outcome: 'unknown', error: { code: 'input_failed', message: 'lost' } };
      },
    },
  });
  t.after(() => f42.close());
  f42.registerDevice({ udid: 'PHONE-42D', alias: 'd42' });
  const c42 = await f42.runCanary({
    device: 'PHONE-42D',
    workflow: { name: 'w42', steps: [{ id: 's1', kind: 'script', recipe: 'toss-accounts' }] },
  });
  chmodSync(dirP42, 0o700);
  assert.equal(c42.ok, false);
  assert.equal(c42.error?.pause_persisted, false, 'Fleet doctor must surface failed lock persistence');

  //     e) P1-43: standalone SoM type stops before typing if stateDir turns read-only after focus tap;
  //        Fleet vision recovery and retry also stop if stateDir turns read-only.
  const dirP43 = mkdtempSync(join(tmpdir(), 'ifa-p43-'));
  t.after(() => {
    try { chmodSync(dirP43, 0o700); } catch { /* ignore */ }
    rmSync(dirP43, { recursive: true, force: true });
  });
  let p43TapCalls = 0;
  let p43TypeCalls = 0;
  const sp43 = new StandalonePauseController();
  sp43.stateDir = dirP43;
  sp43.statePath = join(dirP43, 'state.json');
  const { SomStore } = await import('../lib/som.mjs');
  const { SomController } = await import('../lib/som-controller.mjs');
  const store43 = new SomStore({ defaultTtlMs: 60_000 });
  store43.save({
    udid: 'PHONE-43',
    observation: {
      screen: { width: 390, height: 844 },
      marks: [{ id: '@e1', index: 1, label: 'Search', role: 'TextField', center: { x: 100, y: 100 }, guarded: false }],
    },
  });
  const som43 = new SomController({
    pauseController: sp43,
    somStore: store43,
    runner: {
      async tapPoint() {
        p43TapCalls += 1;
        chmodSync(dirP43, 0o500);
        return { ok: true, screen_changed: true };
      },
      async typeText() {
        p43TypeCalls += 1;
        return { ok: true, value: 'hi', verified: true };
      },
    },
  });
  const p43Res = await sp43.withWriteLock('PHONE-43', () =>
    som43.type({ udid: 'PHONE-43', target: '@e1', text: 'hi', settleMs: 0 }),
  );
  chmodSync(dirP43, 0o700);
  assert.equal(p43Res.state, 'failed');
  assert.equal(p43TapCalls, 1, 'focus tap must run first');
  assert.equal(p43TypeCalls, 0, 'standalone SoM type must not send text after stateDir becomes read-only');

  let p43VisionCalls = 0;
  const f43 = new FleetManager({
    stateDir: dirP43,
    captureScreenshotOnStuck: false,
    runner: {
      async runRecipe() {
        chmodSync(dirP43, 0o500);
        return { ok: false, outcome: 'not_sent', error: { code: 'not_found', message: 'missing' } };
      },
    },
    visionHandler: async () => {
      p43VisionCalls += 1;
      return { ok: true, retryStep: true };
    },
  });
  t.after(() => f43.close());
  f43.registerDevice({ udid: 'PHONE-43F', alias: 'f43' });
  const j43 = f43.enqueue({
    device: 'PHONE-43F',
    workflow: { name: 'w43', steps: [{ id: 's1', kind: 'script', recipe: 'toss-accounts', fallback: 'vision' }] },
  });
  const final43 = await f43.waitForJob(j43.jobId, { timeoutMs: 5000 });
  chmodSync(dirP43, 0o700);
  assert.equal(final43.state, 'paused_stuck');
  assert.equal(p43VisionCalls, 0, 'Fleet vision fallback must not run when stateDir turned unwritable');

  //     f) P1-44: persist failure on Phone A must never corrupt parallel Phone B's succeeded result.
  const pc44 = new PauseController({
    onChange: (key) => (key === 'phone-a' ? false : true),
  });
  const q44 = new CallQueue({ pauseController: pc44 });
  let releaseB;
  const bGate = new Promise((resolve) => { releaseB = resolve; });
  const pA = q44.enqueue({ app: 'som', action: 'type', udid: 'PHONE-A' }, async () => {
    pc44.pinUnknownOutcome('PHONE-A', 'lost');
    releaseB();
    return { state: 'failed', error: { code: 'input_failed', outcome: 'unknown' } };
  });
  const pB = q44.enqueue({ app: 'kakao', action: 'send_confirm', udid: 'PHONE-B' }, async () => {
    await bGate;
    return { state: 'succeeded', answer: { sent: true }, confirmation: { state: 'sent' } };
  });
  const [resA, resB] = await Promise.all([pA, pB]);
  assert.equal(resA.error?.pause_persisted, false);
  assert.equal(resB.state, 'succeeded', 'Phone A persist error must not flip Phone B sent result to failed');
  assert.equal(resB.error, null);

  // 16. Round 18 regressions (P1-45 concurrent writers, P1-46 immutable state.json, P1-47 enqueue save failure):
  //     a) P1-45: external writer replacing state.json mid-save is detected via statStamp & re-merged, never overwritten.
  const dirP45 = mkdtempSync(join(tmpdir(), 'ifa-p45-'));
  t.after(() => rmSync(dirP45, { recursive: true, force: true }));
  let p45Step2Calls = 0;
  const f45 = new FleetManager({
    stateDir: dirP45,
    captureScreenshotOnStuck: false,
    runner: {
      async runRecipe(recipe) {
        if (recipe === 'coupang-orders') {
          // Simulate an external writer (not sharing fleet.lock) persisting a pause on disk during step 1.
          const fExt = new FleetManager({ stateDir: dirP45, autoStartWorkers: false, captureScreenshotOnStuck: false, runner: recordingRunner() });
          try {
            fExt.pauseAndPersist('PHONE-45', { reason: 'External human takeover' });
          } finally {
            fExt.close();
          }
          return { ok: true, outputs: {} };
        }
        p45Step2Calls += 1;
        return { ok: true, outputs: {} };
      },
    },
  });
  t.after(() => f45.close());
  f45.registerDevice({ udid: 'PHONE-45', alias: 'p45' });
  const j45 = f45.enqueue({
    device: 'PHONE-45',
    workflow: {
      name: 'two-step-p45',
      steps: [
        { id: 's1', kind: 'script', recipe: 'coupang-orders' },
        { id: 's2', kind: 'script', recipe: 'toss-accounts' },
      ],
    },
  });
  const final45 = await f45.waitForJob(j45.jobId, { timeoutMs: 5000 });
  assert.equal(p45Step2Calls, 0, 'step 2 must not run after external writer paused PHONE-45');
  assert.equal(final45.state, 'paused_stuck');
  assert.equal(JSON.parse(readFileSync(join(dirP45, 'state.json'), 'utf8')).paused['phone-45']?.paused, true);

  //     b) P1-46: standalone ensureWritable catches an immutable state.json (macOS uchg -> EPERM on renameSync).
  if (process.platform === 'darwin') {
    const { execFileSync } = await import('node:child_process');
    const dirP46 = mkdtempSync(join(tmpdir(), 'ifa-p46-'));
    const st46 = join(dirP46, 'state.json');
    writeFileSync(st46, JSON.stringify({ version: 1, paused: {} }));
    t.after(() => {
      try { execFileSync('chflags', ['nouchg', st46]); } catch { /* ignore */ }
      rmSync(dirP46, { recursive: true, force: true });
    });
    const sp46 = new StandalonePauseController();
    sp46.stateDir = dirP46;
    sp46.statePath = st46;
    const store46 = new SomStore({ defaultTtlMs: 60_000 });
    store46.save({
      udid: 'PHONE-46',
      observation: {
        screen: { width: 390, height: 844 },
        marks: [{ id: '@e1', index: 1, label: 'Search', role: 'TextField', center: { x: 100, y: 100 }, guarded: false }],
      },
    });
    let p46TapCalls = 0;
    let p46TypeCalls = 0;
    const som46 = new SomController({
      pauseController: sp46,
      somStore: store46,
      runner: {
        async tapPoint() {
          p46TapCalls += 1;
          execFileSync('chflags', ['uchg', st46]);
          return { ok: true, screen_changed: true };
        },
        async typeText() {
          p46TypeCalls += 1;
          return { ok: true, value: 'hi', verified: true };
        },
      },
    });
    const r46 = await sp46.withWriteLock('PHONE-46', () =>
      som46.type({ udid: 'PHONE-46', target: '@e1', text: 'hi', settleMs: 0 }),
    );
    execFileSync('chflags', ['nouchg', st46]);
    assert.equal(p46TapCalls, 1);
    assert.equal(p46TypeCalls, 0, 'standalone must block typeText when state.json is immutable (EPERM)');
    assert.equal(r46.state, 'failed');
  }

  //     c) P1-47: enqueue rolls back and returns HTTP 500 when state.json cannot be persisted.
  const dirP47 = mkdtempSync(join(tmpdir(), 'ifa-p47-'));
  t.after(() => {
    try { chmodSync(dirP47, 0o700); } catch { /* ignore */ }
    rmSync(dirP47, { recursive: true, force: true });
  });
  const { server: srv47, fleet: flt47 } = createAppApiServer({
    apiToken: 'tok-p47',
    confirmToken: 'cfm-p47',
    host: '127.0.0.1',
    runner: recordingRunner(),
    fleetOptions: { stateDir: dirP47, captureScreenshotOnStuck: false },
  });
  await new Promise((resolve) => srv47.listen(0, '127.0.0.1', resolve));
  t.after(() => {
    srv47.closeAllConnections?.();
    srv47.close();
    flt47.close();
  });
  flt47.registerDevice({ udid: 'PHONE-47', alias: 'p47' });
  flt47.pauseAndPersist('PHONE-47', { reason: 'Hold' });
  chmodSync(dirP47, 0o500);
  const base47 = `http://127.0.0.1:${srv47.address().port}`;
  const r47 = await fetch(`${base47}/v1/fleet/jobs`, {
    method: 'POST',
    headers: { authorization: 'Bearer tok-p47', 'content-type': 'application/json' },
    body: JSON.stringify({
      device: 'PHONE-47',
      workflow: { name: 'w47', steps: [{ id: 's1', kind: 'script', recipe: 'toss-accounts' }] },
    }),
  });
  chmodSync(dirP47, 0o700);
  assert.equal(r47.status, 500, 'HTTP /v1/fleet/jobs must return 500 when enqueue persistence fails');
  assert.equal(flt47.listJobs().length, 0, 'failed enqueue must roll back job from memory');

  //     d) P1-48: failed lock creation under RLIMIT_FSIZE/ENOSPC never leaves an empty .wlock that blocks recovery.
  const dirP48 = mkdtempSync(join(tmpdir(), 'ifa-p48-'));
  t.after(() => rmSync(dirP48, { recursive: true, force: true }));
  const { spawnSync } = await import('node:child_process');
  const limitRes = spawnSync(
    'sh',
    [
      '-c',
      'ulimit -f 0 && node -e "import(\'./app-api/lib/fleet-store.mjs\').then(m => m.withStateWriteLock(process.argv[1], () => {}))" "$1"',
      '_',
      join(dirP48, 'state.json'),
    ],
    { encoding: 'utf8' },
  );
  assert.notEqual(limitRes.status, 0);
  const f48 = new FleetManager({ stateDir: dirP48, captureScreenshotOnStuck: false, runner: recordingRunner() });
  t.after(() => f48.close());
  assert.equal(f48.pauseAndPersist('PHONE-48', { reason: 'Recovered' }).paused, true);

  // 17. Round 19 regressions (post-save pause re-check, external manager preserving running jobs,
  //     chmod 0444 state.json refusal, maxStoredJobs preservation on failed enqueue, failed resume HTTP 500):
  //     a) External pause merged during _saveState() inside _runLockedStep stops the step before runner executes.
  const dirR19a = mkdtempSync(join(tmpdir(), 'ifa-r19a-'));
  t.after(() => rmSync(dirR19a, { recursive: true, force: true }));
  let r19aStep2Calls = 0;
  const fR19a = new FleetManager({
    stateDir: dirR19a,
    captureScreenshotOnStuck: false,
    runner: {
      async runRecipe(recipe) {
        if (recipe === 'coupang-orders') return { ok: true, outputs: {} };
        r19aStep2Calls += 1;
        return { ok: true, outputs: {} };
      },
    },
  });
  t.after(() => fR19a.close());
  fR19a.registerDevice({ udid: 'PHONE-19A', alias: 'p19a' });
  const origSave19a = fR19a._saveState.bind(fR19a);
  let saves19a = 0;
  fR19a._saveState = (opts) => {
    saves19a += 1;
    // Right before step 2's pre-step _saveState merges disk state, write an external pause to state.json.
    if (saves19a === 5) {
      const disk = JSON.parse(readFileSync(join(dirR19a, 'state.json'), 'utf8'));
      disk.paused['phone-19a'] = { udid: 'PHONE-19A', paused: true, reason: 'External pause during wlock wait' };
      writeFileSync(join(dirR19a, 'state.json'), JSON.stringify(disk));
    }
    return origSave19a(opts);
  };
  const j19a = fR19a.enqueue({
    device: 'PHONE-19A',
    workflow: {
      name: 'w19a',
      steps: [
        { id: 's1', kind: 'script', recipe: 'coupang-orders' },
        { id: 's2', kind: 'script', recipe: 'toss-accounts' },
      ],
    },
  });
  const final19a = await fR19a.waitForJob(j19a.jobId, { timeoutMs: 5000 });
  assert.equal(r19aStep2Calls, 0, 'step 2 must not run when _saveState merged an external pause');
  assert.equal(final19a.state, 'paused_stuck');

  //     b) Pre-existing external FleetManager pausing Phone B preserves Phone A's running job on disk.
  const dirR19b = mkdtempSync(join(tmpdir(), 'ifa-r19b-'));
  t.after(() => rmSync(dirR19b, { recursive: true, force: true }));
  const fExtB = new FleetManager({ stateDir: dirR19b, autoStartWorkers: false, captureScreenshotOnStuck: false, runner: recordingRunner() });
  t.after(() => fExtB.close());
  let releaseA;
  const gateA = new Promise((resolve) => { releaseA = resolve; });
  let startedA;
  const onStartA = new Promise((resolve) => { startedA = resolve; });
  const fMainA = new FleetManager({
    stateDir: dirR19b,
    captureScreenshotOnStuck: false,
    runner: {
      async runRecipe() {
        startedA();
        await gateA;
        return { ok: true, outputs: {} };
      },
    },
  });
  t.after(() => fMainA.close());
  fMainA.registerDevice({ udid: 'PHONE-19A1', alias: 'a1' });
  const jobA = fMainA.enqueue({ device: 'PHONE-19A1', workflow: steps('run-a') });
  await onStartA;
  fExtB.pauseAndPersist('PHONE-19B1', { reason: 'Pause B' });
  const disk19b = JSON.parse(readFileSync(join(dirR19b, 'state.json'), 'utf8'));
  assert.equal(disk19b.jobs.some((j) => j.jobId === jobA.jobId && j.state === 'running'), true, 'pausing B must preserve A running job');
  assert.equal(disk19b.activeJobs['phone-19a1'], jobA.jobId);
  assert.equal(disk19b.paused['phone-19b1']?.paused, true);
  releaseA();
  await fMainA.waitForJob(jobA.jobId, { timeoutMs: 5000 });

  //     c) chmod 0444 state.json refuses standalone input (does not replace read-only file with 0600).
  const dirR19c = mkdtempSync(join(tmpdir(), 'ifa-r19c-'));
  const st19c = join(dirR19c, 'state.json');
  writeFileSync(st19c, JSON.stringify({ version: 1, paused: {} }));
  chmodSync(st19c, 0o444);
  t.after(() => {
    try { chmodSync(st19c, 0o600); } catch { /* ignore */ }
    rmSync(dirR19c, { recursive: true, force: true });
  });
  const sp19c = new StandalonePauseController();
  sp19c.stateDir = dirR19c;
  sp19c.statePath = st19c;
  let ran19c = 0;
  const res19c = await sp19c.withWriteLock('PHONE-19C', async () => {
    ran19c += 1;
    return { state: 'succeeded' };
  });
  assert.equal(ran19c, 0, 'standalone must refuse input when state.json is chmod 0444');
  assert.equal(res19c.state, 'failed');
  assert.equal(res19c.error?.code, 'EACCES');

  //     d) Failed enqueue at maxStoredJobs:1 must not evict the existing completed job.
  const dirR19d = mkdtempSync(join(tmpdir(), 'ifa-r19d-'));
  t.after(() => {
    try { chmodSync(join(dirR19d, 'state.json'), 0o600); } catch { /* ignore */ }
    rmSync(dirR19d, { recursive: true, force: true });
  });
  const f19d = new FleetManager({ stateDir: dirR19d, maxStoredJobs: 1, captureScreenshotOnStuck: false, runner: recordingRunner() });
  t.after(() => f19d.close());
  f19d.registerDevice({ udid: 'PHONE-19D', alias: 'p19d' });
  const first19d = f19d.enqueue({ device: 'PHONE-19D', workflow: steps('first') });
  await f19d.waitForJob(first19d.jobId, { timeoutMs: 5000 });
  chmodSync(join(dirR19d, 'state.json'), 0o444);
  assert.throws(() => f19d.enqueue({ device: 'PHONE-19D', workflow: steps('second') }));
  chmodSync(join(dirR19d, 'state.json'), 0o600);
  assert.ok(f19d.getJob(first19d.jobId), 'failed enqueue must not evict existing completed job');
  f19d._saveState();
  assert.equal(JSON.parse(readFileSync(join(dirR19d, 'state.json'), 'utf8')).jobs.some((j) => j.jobId === first19d.jobId), true);

  //     e) Both HTTP resume endpoints return 500 and keep pause active when state.json is read-only.
  const dirR19e = mkdtempSync(join(tmpdir(), 'ifa-r19e-'));
  t.after(() => {
    try { chmodSync(join(dirR19e, 'state.json'), 0o600); } catch { /* ignore */ }
    rmSync(dirR19e, { recursive: true, force: true });
  });
  const { server: srv19e, fleet: flt19e } = createAppApiServer({
    apiToken: 'tok-19e',
    confirmToken: 'cfm-19e',
    host: '127.0.0.1',
    runner: recordingRunner(),
    fleetOptions: { stateDir: dirR19e, captureScreenshotOnStuck: false },
  });
  await new Promise((resolve) => srv19e.listen(0, '127.0.0.1', resolve));
  t.after(() => {
    srv19e.closeAllConnections?.();
    srv19e.close();
    flt19e.close();
  });
  flt19e.registerDevice({ udid: 'PHONE-19E', alias: 'p19e' });
  flt19e.pauseAndPersist('PHONE-19E', { reason: 'OTP' });
  chmodSync(join(dirR19e, 'state.json'), 0o444);
  const base19e = `http://127.0.0.1:${srv19e.address().port}`;
  const resDev19e = await fetch(`${base19e}/v1/devices/PHONE-19E/resume`, {
    method: 'POST',
    headers: { authorization: 'Bearer tok-19e', 'content-type': 'application/json' },
    body: '{}',
  });
  const resFlt19e = await fetch(`${base19e}/v1/fleet/devices/PHONE-19E/resume`, {
    method: 'POST',
    headers: { authorization: 'Bearer tok-19e', 'content-type': 'application/json' },
    body: '{}',
  });
  chmodSync(join(dirR19e, 'state.json'), 0o600);
  assert.equal(resDev19e.status, 500, '/v1/devices/:udid/resume must fail when state.json cannot be updated');
  assert.equal(resFlt19e.status, 500, '/v1/fleet/devices/:id/resume must fail when state.json cannot be updated');
  assert.equal(flt19e.pauseController.status('PHONE-19E').paused, true);

  // 18. Round 20 regressions (stale external manager preserving newer activeJobs, atomic resume rollback):
  //     a) External manager loaded during Job 1 must not overwrite Job 2 (paused_stuck, unknown) when pausing Phone B.
  const dirR20a = mkdtempSync(join(tmpdir(), 'ifa-r20a-'));
  t.after(() => rmSync(dirR20a, { recursive: true, force: true }));
  let releaseJ1;
  const gateJ1 = new Promise((resolve) => { releaseJ1 = resolve; });
  let startedJ1;
  const onStartJ1 = new Promise((resolve) => { startedJ1 = resolve; });
  let jCount20a = 0;
  const fMain20a = new FleetManager({
    stateDir: dirR20a,
    captureScreenshotOnStuck: false,
    runner: {
      async runRecipe() {
        jCount20a += 1;
        if (jCount20a === 1) {
          startedJ1();
          await gateJ1;
          return { ok: true, outputs: {} };
        }
        return { ok: false, exitCode: 2, outcome: 'unknown', error: { code: 'input_failed', message: 'lost' } };
      },
    },
  });
  t.after(() => fMain20a.close());
  fMain20a.registerDevice({ udid: 'PHONE-20A', alias: 'a20' });
  const j1 = fMain20a.enqueue({ device: 'PHONE-20A', workflow: steps('j1') });
  await onStartJ1;
  // External manager starts while j1 is still running (caches activeJobs['phone-20a'] = j1.jobId).
  const fStale = new FleetManager({ stateDir: dirR20a, autoStartWorkers: false, captureScreenshotOnStuck: false, runner: recordingRunner() });
  t.after(() => fStale.close());
  releaseJ1();
  await fMain20a.waitForJob(j1.jobId, { timeoutMs: 5000 });
  const j2 = fMain20a.enqueue({ device: 'PHONE-20A', workflow: steps('j2') });
  const j2Done = await fMain20a.waitForJob(j2.jobId, { timeoutMs: 5000 });
  assert.equal(j2Done.state, 'paused_stuck');
  assert.equal(j2Done.stuckOutcomeUnknown, true);
  // Stale manager pauses Phone B — must NOT revert activeJobs['phone-20a'] to completed j1.
  fStale.pauseAndPersist('PHONE-20B', { reason: 'Pause B' });
  const disk20a = JSON.parse(readFileSync(join(dirR20a, 'state.json'), 'utf8'));
  assert.equal(disk20a.activeJobs['phone-20a'], j2.jobId, 'stale manager must keep newer paused_stuck activeJob');

  //     b) Failed resume save (0444) leaves paused_stuck + stuckOutcomeUnknown intact so subsequent abort never re-runs input.
  const dirR20b = mkdtempSync(join(tmpdir(), 'ifa-r20b-'));
  t.after(() => {
    try { chmodSync(join(dirR20b, 'state.json'), 0o600); } catch { /* ignore */ }
    rmSync(dirR20b, { recursive: true, force: true });
  });
  let r20bCalls = 0;
  const f20b = new FleetManager({
    stateDir: dirR20b,
    captureScreenshotOnStuck: false,
    runner: {
      async runRecipe() {
        r20bCalls += 1;
        return { ok: false, exitCode: 2, outcome: 'unknown', error: { code: 'input_failed', message: 'lost' } };
      },
    },
  });
  t.after(() => f20b.close());
  f20b.registerDevice({ udid: 'PHONE-20R', alias: 'r20' });
  const jr20 = f20b.enqueue({ device: 'PHONE-20R', workflow: steps('unk') });
  await f20b.waitForJob(jr20.jobId, { timeoutMs: 5000 });
  assert.equal(r20bCalls, 1);
  chmodSync(join(dirR20b, 'state.json'), 0o444);
  assert.throws(() => f20b.resumeDevice('PHONE-20R', { action: 'retry', confirmUnknown: true }));
  chmodSync(join(dirR20b, 'state.json'), 0o600);
  // In-memory job must remain paused_stuck with stuckOutcomeUnknown:true.
  const afterFail20b = f20b.getJob(jr20.jobId);
  assert.equal(afterFail20b.state, 'paused_stuck', 'failed resume must not mutate job state to queued');
  assert.equal(afterFail20b.stuckOutcomeUnknown, true, 'failed resume must preserve stuckOutcomeUnknown');
  assert.equal(f20b.pauseController.status('PHONE-20R').paused, true);
  // Now abort — must mark failed without re-running the job!
  f20b.resumeDevice('PHONE-20R', { action: 'abort' });
  await new Promise((r) => setTimeout(r, 80));
  assert.equal(f20b.getJob(jr20.jobId).state, 'failed');
  assert.equal(r20bCalls, 1, 'abort after failed retry must never re-run input');

  // 19. Round 21 regressions (pause-only patching + stale manager preserving activeJobs, queues, and resumed pauses):
  //     a) P1-1: Manager 1 finishes Job 1 -> Manager 2 has Job 2 paused_stuck (unknown) + Job 3 queued -> Manager 1 pauses B -> Job 2 activeJob stays intact!
  const dirR21a = mkdtempSync(join(tmpdir(), 'ifa-r21a-'));
  t.after(() => rmSync(dirR21a, { recursive: true, force: true }));
  const m21a1 = new FleetManager({ stateDir: dirR21a, captureScreenshotOnStuck: false, runner: recordingRunner() });
  t.after(() => m21a1.close());
  m21a1.registerDevice({ udid: 'PHONE-21A', alias: 'a21' });
  const j21_1 = m21a1.enqueue({ device: 'PHONE-21A', workflow: steps('j1') });
  await m21a1.waitForJob(j21_1.jobId, { timeoutMs: 5000 });
  const m21a2 = new FleetManager({
    stateDir: dirR21a,
    captureScreenshotOnStuck: false,
    runner: {
      async runRecipe() {
        return { ok: false, exitCode: 2, outcome: 'unknown', error: { code: 'input_failed', message: 'lost' } };
      },
    },
  });
  t.after(() => m21a2.close());
  m21a2.registerDevice({ udid: 'PHONE-21A', alias: 'a21' });
  const j21_2 = m21a2.enqueue({ device: 'PHONE-21A', workflow: steps('j2') });
  await m21a2.waitForJob(j21_2.jobId, { timeoutMs: 5000 });
  const j21_3 = m21a2.enqueue({ device: 'PHONE-21A', workflow: steps('j3') });
  m21a1.pauseAndPersist('PHONE-21B', { reason: 'Pause B' });
  const disk21a = JSON.parse(readFileSync(join(dirR21a, 'state.json'), 'utf8'));
  assert.equal(disk21a.activeJobs['phone-21a'], j21_2.jobId, 'pausing B from old manager must keep A activeJob j2');
  assert.deepEqual(disk21a.deviceQueues['phone-21a'], [j21_3.jobId], 'pausing B from old manager must keep A queue j3');

  //     b) P1-2: External manager created while Job 1 is active pauses B after Job 1 is re-queued -> queue keeps Job 1!
  const dirR21b = mkdtempSync(join(tmpdir(), 'ifa-r21b-'));
  t.after(() => rmSync(dirR21b, { recursive: true, force: true }));
  const m21bMain = new FleetManager({
    stateDir: dirR21b,
    captureScreenshotOnStuck: false,
    runner: {
      async runRecipe() {
        return { ok: false, exitCode: 2, outcome: 'unknown', error: { code: 'input_failed', message: 'lost' } };
      },
    },
  });
  t.after(() => m21bMain.close());
  m21bMain.registerDevice({ udid: 'PHONE-21Q', alias: 'q21' });
  const j21q = m21bMain.enqueue({ device: 'PHONE-21Q', workflow: steps('q1') });
  await m21bMain.waitForJob(j21q.jobId, { timeoutMs: 5000 });
  const m21bExt = new FleetManager({ stateDir: dirR21b, autoStartWorkers: false, captureScreenshotOnStuck: false, runner: recordingRunner() });
  t.after(() => m21bExt.close());
  m21bMain.pauseAndPersist(null, { reason: 'Global hold' });
  m21bMain.resumeDevice('PHONE-21Q', { action: 'retry', confirmUnknown: true });
  m21bExt.pauseAndPersist('PHONE-21B2', { reason: 'Pause B2' });
  const disk21b = JSON.parse(readFileSync(join(dirR21b, 'state.json'), 'utf8'));
  assert.equal(disk21b.deviceQueues['phone-21q']?.includes(j21q.jobId), true, 'pausing B2 must not drop re-queued job');

  //     c) P1-3: External manager that saw an old pause on A pauses B after main manager resumed A -> A must stay unpaused!
  const dirR21c = mkdtempSync(join(tmpdir(), 'ifa-r21c-'));
  t.after(() => rmSync(dirR21c, { recursive: true, force: true }));
  const m21cMain = new FleetManager({ stateDir: dirR21c, captureScreenshotOnStuck: false, runner: recordingRunner() });
  t.after(() => m21cMain.close());
  m21cMain.registerDevice({ udid: 'PHONE-21C', alias: 'c21' });
  m21cMain.pauseAndPersist('PHONE-21C', { reason: 'Old pause' });
  const m21cExt = new FleetManager({ stateDir: dirR21c, autoStartWorkers: false, captureScreenshotOnStuck: false, runner: recordingRunner() });
  t.after(() => m21cExt.close());
  m21cMain.resumeDevice('PHONE-21C');
  m21cExt.pauseAndPersist('PHONE-21D', { reason: 'Pause D' });
  const disk21c = JSON.parse(readFileSync(join(dirR21c, 'state.json'), 'utf8'));
  assert.equal(disk21c.paused['phone-21c'], undefined, 'pausing D from stale manager must not resurrect resumed pause on C');
  assert.equal(disk21c.paused['phone-21d']?.paused, true);

  // 20. Round 22 regressions (disk-authoritative full save, queue order, unknown confirm check, aborted job skip):
  //     a) P1-1: Finalizing J1 must not remove J2 (paused_stuck, unknown) from disk activeJobs[phone-a].
  const dirR22a = mkdtempSync(join(tmpdir(), 'ifa-r22a-'));
  t.after(() => rmSync(dirR22a, { recursive: true, force: true }));
  let releaseNet22;
  const netGate22 = new Promise((resolve) => { releaseNet22 = resolve; });
  let enteredEndNet22;
  const onEndNet22 = new Promise((resolve) => { enteredEndNet22 = resolve; });
  const m22a1 = new FleetManager({
    stateDir: dirR22a,
    captureScreenshotOnStuck: false,
    runner: recordingRunner(),
    networkChecker: async ({ stage }) => {
      if (stage === 'end') {
        enteredEndNet22();
        await netGate22;
      }
      return { ip: '1.2.3.4', region: 'KR' };
    },
  });
  t.after(() => m22a1.close());
  m22a1.registerDevice({ udid: 'PHONE-22A', alias: 'a22', network: { expectedRegion: 'KR' } });
  const j22_1 = m22a1.enqueue({
    device: 'PHONE-22A',
    workflow: { name: 'w22_1', checkNetwork: true, steps: [{ id: 's1', kind: 'script', recipe: 'toss-accounts' }] },
  });
  await onEndNet22;
  const m22a2 = new FleetManager({
    stateDir: dirR22a,
    captureScreenshotOnStuck: false,
    runner: {
      async runRecipe() {
        return { ok: false, exitCode: 2, outcome: 'unknown', error: { code: 'input_failed', message: 'lost' } };
      },
    },
  });
  t.after(() => m22a2.close());
  m22a2.registerDevice({ udid: 'PHONE-22A', alias: 'a22' });
  const j22_2 = m22a2.enqueue({ device: 'PHONE-22A', workflow: steps('j22_2') });
  await m22a2.resumeDevice('PHONE-22A', { action: 'abort' });
  await m22a2.waitForJob(j22_2.jobId, { timeoutMs: 5000 });
  releaseNet22();
  await m22a1.waitForJob(j22_1.jobId, { timeoutMs: 5000 });
  const disk22a = JSON.parse(readFileSync(join(dirR22a, 'state.json'), 'utf8'));
  assert.equal(disk22a.activeJobs['phone-22a'], j22_2.jobId, 'finalizing J1 must not erase newer J2 activeJob');

  //     b) P1-2: Disk queue order [J1, J2] is preserved (not reversed to [J2, J1]) on another manager's full save.
  const dirR22b = mkdtempSync(join(tmpdir(), 'ifa-r22b-'));
  t.after(() => rmSync(dirR22b, { recursive: true, force: true }));
  const m22b1 = new FleetManager({ stateDir: dirR22b, captureScreenshotOnStuck: false, runner: recordingRunner() });
  t.after(() => m22b1.close());
  m22b1.registerDevice({ udid: 'PHONE-22Q', alias: 'q22' });
  m22b1.registerDevice({ udid: 'PHONE-22B', alias: 'b22' });
  m22b1.pauseAndPersist('PHONE-22Q', { reason: 'Hold' });
  const q1 = m22b1.enqueue({ device: 'PHONE-22Q', workflow: steps('q1') });
  const q2 = m22b1.enqueue({ device: 'PHONE-22Q', workflow: steps('q2') });
  const m22b2 = new FleetManager({ stateDir: dirR22b, autoStartWorkers: false, captureScreenshotOnStuck: false, runner: recordingRunner() });
  t.after(() => m22b2.close());
  // Reorder queue on disk to [q2, q1] as if retried, then trigger full save from m22b2.
  const disk22bPre = JSON.parse(readFileSync(join(dirR22b, 'state.json'), 'utf8'));
  disk22bPre.deviceQueues['phone-22q'] = [q2.jobId, q1.jobId];
  writeFileSync(join(dirR22b, 'state.json'), JSON.stringify(disk22bPre));
  m22b2._saveState();
  const disk22bPost = JSON.parse(readFileSync(join(dirR22b, 'state.json'), 'utf8'));
  assert.deepEqual(disk22bPost.deviceQueues['phone-22q'], [q2.jobId, q1.jobId], 'full save must preserve disk queue order');

  //     c) Extra 1: Stale manager remembering not_sent must still require confirmUnknown when disk updated to unknown.
  const dirR22c = mkdtempSync(join(tmpdir(), 'ifa-r22c-'));
  t.after(() => rmSync(dirR22c, { recursive: true, force: true }));
  let attempt22c = 0;
  const m22c1 = new FleetManager({
    stateDir: dirR22c,
    captureScreenshotOnStuck: false,
    runner: {
      async runRecipe() {
        attempt22c += 1;
        return attempt22c === 1
          ? { ok: false, outcome: 'not_sent', error: { code: 'not_found', message: 'missing' } }
          : { ok: false, exitCode: 2, outcome: 'unknown', error: { code: 'input_failed', message: 'lost' } };
      },
    },
  });
  t.after(() => m22c1.close());
  m22c1.registerDevice({ udid: 'PHONE-22U', alias: 'u22' });
  const ju22 = m22c1.enqueue({ device: 'PHONE-22U', workflow: steps('u22') });
  await m22c1.waitForJob(ju22.jobId, { timeoutMs: 5000 });
  const m22cStale = new FleetManager({ stateDir: dirR22c, autoStartWorkers: false, captureScreenshotOnStuck: false, runner: recordingRunner() });
  t.after(() => m22cStale.close());
  m22cStale.registerDevice({ udid: 'PHONE-22U', alias: 'u22' });
  // Main manager retries and hits unknown.
  m22c1.resumeDevice('PHONE-22U', { action: 'retry' });
  await new Promise((r) => setTimeout(r, 80));
  assert.equal(m22c1.getJob(ju22.jobId).stuckOutcomeUnknown, true);
  // Stale manager must reject plain retry without confirmUnknown:true.
  assert.throws(
    () => m22cStale.resumeDevice('PHONE-22U', { action: 'retry' }),
    { code: 'unknown_outcome_confirmation_required' },
  );

  //     d) Extra 2: Manager with stale queued J1 must never re-run J1 after another manager aborted it on disk.
  const dirR22d = mkdtempSync(join(tmpdir(), 'ifa-r22d-'));
  t.after(() => rmSync(dirR22d, { recursive: true, force: true }));
  let r22dCalls = [];
  const m22d1 = new FleetManager({
    stateDir: dirR22d,
    captureScreenshotOnStuck: false,
    runner: {
      async runRecipe(name) {
        r22dCalls.push(name);
        return { ok: false, exitCode: 2, outcome: 'unknown', error: { code: 'input_failed', message: 'lost' } };
      },
    },
  });
  t.after(() => m22d1.close());
  m22d1.registerDevice({ udid: 'PHONE-22D', alias: 'd22' });
  m22d1.pauseAndPersist('PHONE-22D', { reason: 'Hold' });
  const jd1 = m22d1.enqueue({ device: 'PHONE-22D', workflow: { name: 'w1', steps: [{ id: 's1', kind: 'script', recipe: 'coupang-orders' }] } });
  const m22d2 = new FleetManager({
    stateDir: dirR22d,
    captureScreenshotOnStuck: false,
    runner: {
      async runRecipe(name) {
        r22dCalls.push(`m2:${name}`);
        return { ok: true, outputs: {} };
      },
    },
  });
  t.after(() => m22d2.close());
  m22d2.registerDevice({ udid: 'PHONE-22D', alias: 'd22' });
  // Let m22d2's initial startup loop observe the pause and go idle while still keeping jd1 in its queue.
  await new Promise((r) => setTimeout(r, 20));
  // m22d1 runs jd1 -> unknown -> operator aborts jd1.
  m22d1.resumeDevice('PHONE-22D');
  await m22d1.waitForJob(jd1.jobId, { timeoutMs: 5000 });
  m22d1.resumeDevice('PHONE-22D', { action: 'abort' });
  assert.equal(m22d1.getJob(jd1.jobId).state, 'failed');
  // Now m22d2 (which still had jd1 in its initial deviceQueues) enqueues jd2 -> must NOT re-run aborted jd1!
  const jd2 = m22d2.enqueue({ device: 'PHONE-22D', workflow: { name: 'w2', steps: [{ id: 's1', kind: 'script', recipe: 'toss-accounts' }] } });
  await m22d2.waitForJob(jd2.jobId, { timeoutMs: 5000 });
  assert.deepEqual(r22dCalls, ['coupang-orders', 'm2:toss-accounts'], 'aborted J1 must never be re-run by stale manager');

  // 21. Round 23 regressions (R2 multi-restart held order, R4 in-flight pause/resume ref preservation,
  //     R5 post-startup external resume, R6/R7 lock-time resume validation, R8 skip progress sync, R10 timer liveness):
  //     a) R4: single manager with enforceProcessLock:true pausing+resuming while input is in flight still records unknown.
  const dirR23a = mkdtempSync(join(tmpdir(), 'ifa-r23a-'));
  t.after(() => rmSync(dirR23a, { recursive: true, force: true }));
  let startR4;
  const startedR4 = new Promise((resolve) => { startR4 = resolve; });
  let releaseR4;
  const gateR4 = new Promise((resolve) => { releaseR4 = resolve; });
  const mR4 = new FleetManager({
    stateDir: dirR23a,
    enforceProcessLock: true,
    captureScreenshotOnStuck: false,
    runner: {
      async runRecipe() {
        startR4();
        await gateR4;
        return { ok: false, exitCode: 2, outcome: 'unknown', error: { code: 'input_failed', message: 'lost' } };
      },
    },
  });
  t.after(() => mR4.close());
  mR4.registerDevice({ udid: 'PHONE-R4', alias: 'r4' });
  const jR4 = mR4.enqueue({ device: 'PHONE-R4', workflow: steps('pay') });
  await startedR4;
  mR4.pauseDevice('PHONE-R4');
  mR4.resumeDevice('PHONE-R4');
  releaseR4();
  await mR4.waitForJob(jR4.jobId, { timeoutMs: 5000 });
  const diskR4 = JSON.parse(readFileSync(join(dirR23a, 'state.json'), 'utf8'));
  const diskJobR4 = diskR4.jobs.find((j) => j.jobId === jR4.jobId);
  assert.equal(diskJobR4.state, 'paused_stuck');
  assert.equal(diskJobR4.stuckOutcomeUnknown, true);
  assert.throws(() => mR4.resumeDevice('PHONE-R4'), { code: 'unknown_outcome_confirmation_required' });

  //     b) R2: globally held job remains first across two restarts.
  const dirR23b = mkdtempSync(join(tmpdir(), 'ifa-r23b-'));
  t.after(() => rmSync(dirR23b, { recursive: true, force: true }));
  const r2Calls = [];
  const makeR2 = (tag, fn) => new FleetManager({
    stateDir: dirR23b,
    enforceProcessLock: true,
    captureScreenshotOnStuck: false,
    runner: {
      async runRecipe(_r, args) {
        r2Calls.push(`${tag}:${args.step}`);
        return fn ? fn(args.step) : { ok: true, outputs: {} };
      },
    },
  });
  const mR2a = makeR2('A', (s) => {
    if (s === 'first') mR2a.pauseController.pause(null, { persistent: true });
    return { ok: true, outputs: {} };
  });
  mR2a.registerDevice({ udid: 'PHONE-R2', alias: 'r2' });
  const jr2_1 = mR2a.enqueue({
    device: 'PHONE-R2',
    workflow: {
      name: 'r2w1',
      steps: [
        { id: 'first', kind: 'script', recipe: 'coupang-search', args: { step: 'first' } },
        { id: 'second', kind: 'script', recipe: 'coupang-search', args: { step: 'second' } },
      ],
    },
  });
  mR2a.enqueue({
    device: 'PHONE-R2',
    workflow: { name: 'r2w2', steps: [{ id: 'third', kind: 'script', recipe: 'coupang-search', args: { step: 'third' } }] },
  });
  await mR2a.waitForJob(jr2_1.jobId, { timeoutMs: 5000 });
  mR2a.close();
  const mR2b = makeR2('B');
  await new Promise((r) => setTimeout(r, 20));
  mR2b.close();
  const mR2c = makeR2('C');
  t.after(() => mR2c.close());
  mR2c.handleExternalResume(null);
  await mR2c.waitForJob(jr2_1.jobId, { timeoutMs: 5000 });
  await new Promise((r) => setTimeout(r, 40));
  assert.deepEqual(r2Calls, ['A:first', 'C:second', 'C:third']);

  //     c) R5 & R8: external resume honors post-startup device unknown lock, and stale queued job syncs skipped step index from disk.
  const dirR23c = mkdtempSync(join(tmpdir(), 'ifa-r23c-'));
  t.after(() => rmSync(dirR23c, { recursive: true, force: true }));
  const r8Calls = [];
  const mR5 = new FleetManager({ stateDir: dirR23c, autoStartWorkers: false, captureScreenshotOnStuck: false, runner: recordingRunner() });
  t.after(() => mR5.close());
  const mR8a = new FleetManager({
    stateDir: dirR23c,
    captureScreenshotOnStuck: false,
    runner: {
      async runRecipe(_r, args) {
        r8Calls.push(`A:${args.step}`);
        return args.step === 'pay'
          ? { ok: false, exitCode: 2, outcome: 'unknown', error: { code: 'input_failed', message: 'lost' } }
          : { ok: true, outputs: {} };
      },
    },
  });
  t.after(() => mR8a.close());
  mR8a.registerDevice({ udid: 'PHONE-R8', alias: 'r8' });
  mR8a.pauseDevice('PHONE-R8');
  const jR8 = mR8a.enqueue({
    device: 'PHONE-R8',
    workflow: {
      name: 'r8',
      steps: [
        { id: 'open', kind: 'script', recipe: 'coupang-search', args: { step: 'open' } },
        { id: 'pay', kind: 'script', recipe: 'coupang-search', args: { step: 'pay' } },
        { id: 'check', kind: 'script', recipe: 'coupang-search', args: { step: 'check' } },
      ],
    },
  });
  const mR8b = new FleetManager({
    stateDir: dirR23c,
    captureScreenshotOnStuck: false,
    runner: {
      async runRecipe(_r, args) {
        r8Calls.push(`B:${args.step}`);
        return { ok: true, outputs: {} };
      },
    },
  });
  t.after(() => mR8b.close());
  await new Promise((r) => setTimeout(r, 20));
  mR8a.resumeDevice('PHONE-R8');
  await mR8a.waitForJob(jR8.jobId, { timeoutMs: 5000 });
  assert.throws(() => mR5.handleExternalResume('PHONE-R8'), { code: 'unknown_outcome_confirmation_required' });
  mR8a.pauseAndPersist(null, { reason: 'hold' });
  mR8a.resumeDevice('PHONE-R8', { action: 'skip' });
  mR8b.handleExternalResume(null);
  await new Promise((r) => setTimeout(r, 80));
  assert.deepEqual(r8Calls, ['A:open', 'A:pay', 'B:check']);

  // 22. Round 24 regressions (device registry preservation, canary abort refusal, live disk owner unstranding):
  const dirR24 = mkdtempSync(join(tmpdir(), 'ifa-r24-'));
  t.after(() => rmSync(dirR24, { recursive: true, force: true }));
  const m24b = new FleetManager({ stateDir: dirR24, captureScreenshotOnStuck: false, runner: recordingRunner() });
  t.after(() => m24b.close());
  const m24a = new FleetManager({
    stateDir: dirR24,
    captureScreenshotOnStuck: false,
    runner: {
      async runRecipe() {
        return { ok: false, exitCode: 2, outcome: 'unknown', error: { code: 'input_failed', message: 'lost' } };
      },
    },
  });
  t.after(() => m24a.close());
  m24a.registerDevice({ udid: 'PHONE-24A', alias: 'main24', network: { expectedRegion: 'KR' } });
  m24a.registerDevice({ udid: 'PHONE-24B', alias: 'backup24' });
  const j24 = m24a.enqueue({ device: 'PHONE-24A', workflow: steps('pay') });
  await m24a.waitForJob(j24.jobId, { timeoutMs: 5000 });
  const devBefore24 = JSON.parse(readFileSync(join(dirR24, 'devices.json'), 'utf8')).devices;
  assert.throws(() => m24b.handleExternalResume('PHONE-24A'), { code: 'unknown_outcome_confirmation_required' });
  const devAfter24 = JSON.parse(readFileSync(join(dirR24, 'devices.json'), 'utf8')).devices;
  assert.deepEqual(devAfter24, devBefore24, 'rejected external resume must not erase devices.json entries');

  // Late canary finalize must return ok:false and 0 canaries if another manager aborted the job during end network check.
  const dirR24c = mkdtempSync(join(tmpdir(), 'ifa-r24c-'));
  t.after(() => rmSync(dirR24c, { recursive: true, force: true }));
  let endHit24;
  const onEnd24 = new Promise((resolve) => { endHit24 = resolve; });
  let releaseEnd24;
  const endGate24 = new Promise((resolve) => { releaseEnd24 = resolve; });
  const m24cA = new FleetManager({
    stateDir: dirR24c,
    captureScreenshotOnStuck: false,
    runner: recordingRunner(),
    networkChecker: async ({ stage }) => {
      if (stage === 'end') {
        endHit24();
        await endGate24;
      }
      return { ip: '192.0.2.42', region: 'KR' };
    },
  });
  t.after(() => m24cA.close());
  m24cA.registerDevice({ udid: 'PHONE-24C', alias: 'c24', network: { expectedRegion: 'KR' } });
  const pendingCanary24 = m24cA.runCanary({
    device: 'PHONE-24C',
    runDoctor: false,
    workflow: { name: 'c24w', checkNetwork: true, steps: [{ id: 's1', kind: 'script', recipe: 'toss-accounts' }] },
  });
  await onEnd24;
  const m24cB = new FleetManager({ stateDir: dirR24c, captureScreenshotOnStuck: false, runner: recordingRunner() });
  t.after(() => m24cB.close());
  m24cB.resumeDevice('PHONE-24C', { action: 'abort' });
  releaseEnd24();
  const canaryRes24 = await pendingCanary24;
  assert.equal(canaryRes24.ok, false);
  assert.equal(canaryRes24.job?.state, 'failed');
  assert.equal(JSON.parse(readFileSync(join(dirR24c, 'state.json'), 'utf8')).canaries.length, 0);

  // Concurrent device pin registration is preserved when another manager pauses a different device.
  const dirR25 = mkdtempSync(join(tmpdir(), 'ifa-r25-'));
  t.after(() => rmSync(dirR25, { recursive: true, force: true }));
  const m25a = new FleetManager({ stateDir: dirR25, captureScreenshotOnStuck: false, runner: recordingRunner() });
  t.after(() => m25a.close());
  m25a.registerDevice({ udid: 'PHONE-25A' });
  const m25b = new FleetManager({ stateDir: dirR25, captureScreenshotOnStuck: false, runner: recordingRunner() });
  t.after(() => m25b.close());
  m25a.registerDevice({ udid: 'PHONE-25A', alias: 'op25', network: { expectedRegion: 'KR' } });
  m25b.pauseDevice('PHONE-25B');
  const saved25 = JSON.parse(readFileSync(join(dirR25, 'devices.json'), 'utf8')).devices.find((d) => d.udid === 'PHONE-25A');
  assert.deepEqual([saved25.alias, saved25.network?.expectedRegion], ['op25', 'KR']);

  // Atomic pause+unknown write never exposes paused[key] while the job is still running, and a stale worker stops after skip/abort.
  const dirR25w = mkdtempSync(join(tmpdir(), 'ifa-r25w-'));
  t.after(() => rmSync(dirR25w, { recursive: true, force: true }));
  const calls25 = [];
  let releaseGate25;
  const gate25 = new Promise((resolve) => { releaseGate25 = resolve; });
  let stepStarted25;
  const onStepStart25 = new Promise((resolve) => { stepStarted25 = resolve; });
  const m25wA = new FleetManager({
    stateDir: dirR25w,
    captureScreenshotOnStuck: false,
    runner: {
      async runRecipe(_recipe, args) {
        calls25.push(`A:${args.step}`);
        if (args.step === 'open') {
          stepStarted25();
          await gate25;
        }
        return { ok: true, outputs: {} };
      },
    },
  });
  t.after(() => m25wA.close());
  m25wA.enqueue({ device: 'PHONE-25W', workflow: steps('open', 'pay') });
  await onStepStart25;
  const m25wB = new FleetManager({
    stateDir: dirR25w,
    captureScreenshotOnStuck: false,
    runner: {
      async runRecipe(_recipe, args) {
        calls25.push(`B:${args.step}`);
        return { ok: true, outputs: {} };
      },
    },
  });
  t.after(() => m25wB.close());
  m25wB.resumeDevice('PHONE-25W', { action: 'skip' });
  await new Promise((r) => setImmediate(r));
  await Promise.all(m25wB._workers.values());
  releaseGate25();
  await Promise.all(m25wA._workers.values());
  assert.deepEqual(calls25, ['A:open', 'B:pay']);

  // Idle former owner syncs a newer unknown job written by another manager and can abort it cleanly.
  const dirR25o = mkdtempSync(join(tmpdir(), 'ifa-r25o-'));
  t.after(() => rmSync(dirR25o, { recursive: true, force: true }));
  const unknownRunner = {
    async runRecipe() {
      return { ok: false, exitCode: 2, outcome: 'unknown', error: { code: 'input_failed', message: 'lost' } };
    },
  };
  const m25oA = new FleetManager({ stateDir: dirR25o, captureScreenshotOnStuck: false, enforceProcessLock: true, runner: unknownRunner });
  t.after(() => m25oA.close());
  const j25o1 = m25oA.enqueue({ device: 'PHONE-25O', workflow: steps('s1') });
  await m25oA.waitForJob(j25o1.jobId, { timeoutMs: 5000 });
  const m25oB = new FleetManager({ stateDir: dirR25o, captureScreenshotOnStuck: false, runner: unknownRunner });
  t.after(() => m25oB.close());
  m25oB.resumeDevice('PHONE-25O', { action: 'abort' });
  const j25o2 = m25oB.enqueue({ device: 'PHONE-25O', workflow: steps('s2') });
  await m25oB.waitForJob(j25o2.jobId, { timeoutMs: 5000 });
  const aborted25 = m25oA.handleExternalResume('PHONE-25O', { action: 'abort' });
  assert.equal(aborted25.job?.state, 'failed');

  // Same-process live-locked manager's global pause survives a second manager; offline syncDevices preserves alias/network;
  // live owner executes disk-queued jobs in strict FIFO order.
  const dirR26 = mkdtempSync(join(tmpdir(), 'ifa-r26-'));
  t.after(() => rmSync(dirR26, { recursive: true, force: true }));
  const r26Calls = [];
  const m26a = new FleetManager({
    stateDir: dirR26,
    captureScreenshotOnStuck: false,
    enforceProcessLock: true,
    runner: {
      async runRecipe(_recipe, args) {
        r26Calls.push(args.step);
        return { ok: true, outputs: {} };
      },
    },
  });
  t.after(() => m26a.close());
  m26a.registerDevice({ udid: 'PHONE-26A', alias: 'old26', network: { expectedIp: '192.0.2.1' } });
  const m26b = new FleetManager({
    stateDir: dirR26,
    captureScreenshotOnStuck: false,
    runner: {
      async listDevices() {
        return { ok: true, devices: [] };
      },
      async runRecipe(_recipe, args) {
        r26Calls.push(`B:${args.step}`);
        return { ok: true, outputs: {} };
      },
    },
  });
  t.after(() => m26b.close());
  m26a.registerDevice({ udid: 'PHONE-26A', alias: 'new26', network: { expectedIp: '192.0.2.2' } });
  await m26b.syncDevices();
  const dev26 = JSON.parse(readFileSync(join(dirR26, 'devices.json'), 'utf8')).devices.find((d) => d.udid === 'PHONE-26A');
  assert.deepEqual([dev26.alias, dev26.network?.expectedIp], ['new26', '192.0.2.2']);
  m26a.pauseAndPersist(null, { reason: 'Face ID' });
  const m26c = new FleetManager({
    stateDir: dirR26,
    captureScreenshotOnStuck: false,
    runner: {
      async runRecipe(_recipe, args) {
        r26Calls.push(`C:${args.step}`);
        return { ok: true, outputs: {} };
      },
    },
  });
  t.after(() => m26c.close());
  m26c.enqueue({ device: 'PHONE-26A', workflow: steps('blocked') });
  await new Promise((r) => setImmediate(r));
  await Promise.all(m26c._workers.values());
  assert.deepEqual(r26Calls, [], 'same-process second manager must not expire live-locked global pause');

  // Round 27 regressions: default-lock same-process global pause, global resume picking up a new device,
  // thrown unknown error pinning pause, and adopted job honoring latest devices.json network pin.
  const dirR27 = mkdtempSync(join(tmpdir(), 'ifa-r27-'));
  t.after(() => rmSync(dirR27, { recursive: true, force: true }));
  const r27Calls = [];
  const m27a = new FleetManager({
    stateDir: dirR27,
    captureScreenshotOnStuck: false,
    runner: {
      async runRecipe(_recipe, args) {
        r27Calls.push(args.step);
        return { ok: true, outputs: {} };
      },
    },
  });
  t.after(() => m27a.close());
  m27a.pauseAndPersist(null, { reason: 'Face ID' });
  const m27b = new FleetManager({
    stateDir: dirR27,
    captureScreenshotOnStuck: false,
    runner: {
      async runRecipe(_recipe, args) {
        r27Calls.push(`B:${args.step}`);
        return { ok: true, outputs: {} };
      },
    },
  });
  m27b.enqueue({ device: 'PHONE-27-NEW', workflow: steps('new-dev') });
  await new Promise((r) => setImmediate(r));
  assert.deepEqual(r27Calls, [], 'default-lock same-process manager must honor live global pause');
  m27b.close();
  m27a.handleExternalResume(null);
  await new Promise((r) => setImmediate(r));
  await Promise.all(m27a._workers.values());
  assert.deepEqual(r27Calls, ['new-dev'], 'global resume must drain disk-queued job for a newly added device');

  const dirR27q = mkdtempSync(join(tmpdir(), 'ifa-r27q-'));
  t.after(() => rmSync(dirR27q, { recursive: true, force: true }));
  const m27q = new FleetManager({ stateDir: dirR27q, captureScreenshotOnStuck: false, runner: recordingRunner() });
  t.after(() => m27q.close());
  let qCalls = 0;
  const firstThrown = await m27q.callQueue.enqueue({ app: 'coupang', action: 'orders', udid: 'PHONE-27Q' }, async () => {
    qCalls += 1;
    throw Object.assign(new Error('link lost'), { code: 'input_failed', outcome: 'unknown' });
  });
  assert.equal(firstThrown.error?.outcome, 'unknown');
  const secondAfterThrow = await m27q.callQueue.enqueue({ app: 'coupang', action: 'orders', udid: 'PHONE-27Q' }, async () => {
    qCalls += 1;
    return { state: 'succeeded', answer: {} };
  });
  assert.equal(secondAfterThrow.state, 'needs_user_control');
  assert.equal(qCalls, 1);

  // Round 28 regressions: trailing-slash stateDir global pause, canary doctor throwing unknown,
  // resumed job checking updated network pin BEFORE step 2, individual resume draining disk-queued job & marking resumed.
  const dirR28 = mkdtempSync(join(tmpdir(), 'ifa-r28-'));
  t.after(() => rmSync(dirR28, { recursive: true, force: true }));
  const r28Calls = [];
  const m28a = new FleetManager({
    stateDir: dirR28,
    captureScreenshotOnStuck: false,
    runner: {
      async runRecipe(_recipe, args) {
        r28Calls.push(args.step);
        return { ok: true, outputs: {} };
      },
      async doctor() {
        throw Object.assign(new Error('touch lost'), { code: 'input_failed', outcome: 'unknown' });
      },
    },
  });
  t.after(() => m28a.close());
  m28a.pauseAndPersist(null, { reason: 'Face ID' });
  const m28b = new FleetManager({
    stateDir: `${dirR28}/`,
    captureScreenshotOnStuck: false,
    runner: {
      async runRecipe(_recipe, args) {
        r28Calls.push(`B:${args.step}`);
        return { ok: true, outputs: {} };
      },
    },
  });
  m28b.enqueue({ device: 'PHONE-28A', workflow: steps('blocked') });
  await new Promise((r) => setImmediate(r));
  assert.deepEqual(r28Calls, [], 'stateDir trailing slash must not expire live global pause');
  m28b.close();
  m28a.handleExternalResume(null);
  await new Promise((r) => setImmediate(r));
  await Promise.all(m28a._workers.values());
  assert.deepEqual(r28Calls, ['blocked']);

  // Canary doctor throwing unknown must pin the phone pause.
  const canary28 = await m28a.runCanary({ device: 'PHONE-28A', workflow: steps('after-doc') });
  assert.equal(canary28.ok, false);
  assert.equal(m28a.pauseController.status('PHONE-28A').paused, true);

  // Individual resume must drain a disk-queued job left by a closed manager and write resumed[key].
  const dirR28i = mkdtempSync(join(tmpdir(), 'ifa-r28i-'));
  t.after(() => rmSync(dirR28i, { recursive: true, force: true }));
  const r28iCalls = [];
  const m28iA = new FleetManager({
    stateDir: dirR28i,
    captureScreenshotOnStuck: false,
    runner: {
      async runRecipe(_recipe, args) {
        r28iCalls.push(args.step);
        return { ok: true, outputs: {} };
      },
    },
  });
  t.after(() => m28iA.close());
  m28iA.pauseDevice('PHONE-28I');
  const m28iB = new FleetManager({ stateDir: dirR28i, captureScreenshotOnStuck: false, runner: recordingRunner() });
  m28iB.enqueue({ device: 'PHONE-28I', workflow: steps('queued-by-b') });
  m28iB.close();
  m28iA.resumeDevice('PHONE-28I');
  await new Promise((r) => setImmediate(r));
  await Promise.all(m28iA._workers.values());
  assert.deepEqual(r28iCalls, ['queued-by-b']);
  const diskR28i = JSON.parse(readFileSync(join(dirR28i, 'state.json'), 'utf8'));
  assert.equal(typeof diskR28i.resumed?.['phone-28i'], 'string');

  // Resuming a held multi-step job after network pin changes must check updated pin BEFORE running step 2.
  const dirR28n = mkdtempSync(join(tmpdir(), 'ifa-r28n-'));
  t.after(() => rmSync(dirR28n, { recursive: true, force: true }));
  const r28nCalls = [];
  const m28nA = new FleetManager({
    stateDir: dirR28n,
    captureScreenshotOnStuck: false,
    networkChecker: async () => ({ ip: '192.0.2.5', region: 'KR' }),
    runner: {
      async runRecipe(_recipe, args) {
        r28nCalls.push(args.step);
        if (args.step === 's1') m28nA.pauseAndPersist(null, { reason: 'hold' });
        return { ok: true, outputs: {} };
      },
    },
  });
  t.after(() => m28nA.close());
  m28nA.registerDevice({ udid: 'PHONE-28N', network: { expectedRegion: 'KR' } });
  const j28n = m28nA.enqueue({
    device: 'PHONE-28N',
    workflow: { name: 'net28', checkNetwork: true, steps: steps('s1', 's2').steps },
  });
  await m28nA.waitForJob(j28n.jobId, { timeoutMs: 5000 });
  m28nA.registerDevice({ udid: 'PHONE-28N', network: { expectedRegion: 'JP' } });
  m28nA.handleExternalResume(null);
  await new Promise((r) => setImmediate(r));
  await Promise.all(m28nA._workers.values());
  assert.deepEqual(r28nCalls, ['s1'], 'step 2 must not run before checking updated network pin');
  assert.equal(m28nA.getJob(j28n.jobId).error?.code, 'region_mismatch');

  // Round 32: stale manager doing an intervening enqueue + close must NOT overwrite or delete a newer same-PID global pause.
  const dirR32 = mkdtempSync(join(tmpdir(), 'ifa-r32-'));
  t.after(() => rmSync(dirR32, { recursive: true, force: true }));
  const r32Calls = [];
  const r32Runner = {
    async runRecipe(_recipe, args) {
      r32Calls.push(args.step);
      return { ok: true, outputs: {} };
    },
  };
  const m32A = new FleetManager({ stateDir: dirR32, captureScreenshotOnStuck: false, runner: r32Runner });
  const m32B = new FleetManager({ stateDir: dirR32, captureScreenshotOnStuck: false, runner: r32Runner });
  t.after(() => {
    m32A.close();
    m32B.close();
  });
  m32A.pauseAndPersist(null, { reason: 'A' });
  m32B.handleExternalResume(null);
  m32B.pauseAndPersist(null, { reason: 'B' });
  m32A.enqueue({ device: 'PHONE-32A', workflow: steps('from-a') });
  m32A.close();
  const diskR32 = JSON.parse(readFileSync(join(dirR32, 'state.json'), 'utf8'));
  assert.equal(diskR32.paused?.default?.paused, true, 'newer same-PID global pause B must survive A enqueue+close');
  assert.equal(diskR32.paused?.default?.reason, 'B');
  const j32B = m32B.enqueue({ device: 'PHONE-32B', workflow: steps('from-b') });
  await new Promise((r) => setTimeout(r, 80));
  assert.equal(m32B.getJob(j32B.jobId).state, 'queued');
  assert.deepEqual(r32Calls, []);

  // Round 33: overlapping same-PID global pauses (A pause -> B pause without resume -> A close) keep B paused (both close orders!).
  for (const closeOrder of ['A-first', 'B-first']) {
    const dirR33 = mkdtempSync(join(tmpdir(), `ifa-r33-${closeOrder}-`));
    t.after(() => rmSync(dirR33, { recursive: true, force: true }));
    const r33Calls = [];
    const r33Runner = {
      async runRecipe(_recipe, args) {
        r33Calls.push(args.step);
        return { ok: true, outputs: {} };
      },
    };
    const m33A = new FleetManager({ stateDir: dirR33, captureScreenshotOnStuck: false, runner: r33Runner });
    const m33B = new FleetManager({ stateDir: dirR33, captureScreenshotOnStuck: false, runner: r33Runner });
    t.after(() => {
      m33A.close();
      m33B.close();
    });
    m33A.pauseAndPersist(null, { reason: 'overlap' });
    m33B.pauseAndPersist(null, { reason: 'overlap' });
    const survivor = closeOrder === 'A-first' ? m33B : m33A;
    if (closeOrder === 'A-first') m33A.close();
    else m33B.close();
    const diskR33 = JSON.parse(readFileSync(join(dirR33, 'state.json'), 'utf8'));
    assert.equal(diskR33.paused?.default?.paused, true, `${closeOrder}: surviving manager's pause must remain`);
    const j33 = survivor.enqueue({ device: 'PHONE-33', workflow: steps('must-wait') });
    await new Promise((r) => setTimeout(r, 80));
    assert.equal(survivor.getJob(j33.jobId).state, 'queued');
    assert.deepEqual(r33Calls, []);
    survivor.close();
    const diskAfterBoth = JSON.parse(readFileSync(join(dirR33, 'state.json'), 'utf8'));
    assert.equal(diskAfterBoth.paused?.default, undefined, `${closeOrder}: pause clears only after last owner closes`);
  }

  // Round 34: shared CallQueue, in-flight worker after both managers close, and resumed persistent pause replaced by temp pause.
  const dirR34s = mkdtempSync(join(tmpdir(), 'ifa-r34-shared-'));
  t.after(() => rmSync(dirR34s, { recursive: true, force: true }));
  const r34sRuns = [];
  const sharedQueue = new CallQueue();
  const r34sRunner = {
    async runRecipe(_recipe, args) {
      r34sRuns.push(args.step);
      return { ok: true, outputs: {} };
    },
  };
  const m34sA = new FleetManager({ stateDir: dirR34s, callQueue: sharedQueue, captureScreenshotOnStuck: false, runner: r34sRunner });
  const m34sB = new FleetManager({ stateDir: dirR34s, callQueue: sharedQueue, captureScreenshotOnStuck: false, runner: r34sRunner });
  t.after(() => {
    m34sA.close();
    m34sB.close();
  });
  m34sA.pauseAndPersist(null, { reason: 'A' });
  m34sB.pauseAndPersist(null, { reason: 'B' });
  const j34s1 = m34sA.enqueue({ device: 'PHONE-34S', workflow: steps('s1') });
  await new Promise((r) => setTimeout(r, 60));
  m34sB.close();
  const j34s2 = m34sA.enqueue({ device: 'PHONE-34S', workflow: steps('s2') });
  await new Promise((r) => setTimeout(r, 80));
  assert.equal(m34sA.getJob(j34s1.jobId).state, 'queued');
  assert.equal(m34sA.getJob(j34s2.jobId).state, 'queued');
  assert.deepEqual(r34sRuns, [], 'shared CallQueue must keep A paused after B closes');
  m34sA.close();

  for (const order of ['A-first', 'B-first']) {
    const dirR34i = mkdtempSync(join(tmpdir(), `ifa-r34-inflight-${order}-`));
    t.after(() => rmSync(dirR34i, { recursive: true, force: true }));
    let runs34i = 0;
    const entered = Promise.withResolvers();
    const finish = Promise.withResolvers();
    const mk34i = () =>
      new FleetManager({
        stateDir: dirR34i,
        captureScreenshotOnStuck: false,
        runner: {
          async runRecipe() {
            runs34i += 1;
            entered.resolve();
            await finish.promise;
            return { ok: true, outputs: {} };
          },
        },
      });
    const a = mk34i();
    const b = mk34i();
    t.after(() => {
      a.close();
      b.close();
    });
    a.enqueue({ device: 'PHONE-34I', workflow: steps('work') });
    await entered.promise;
    a.pauseAndPersist(null, { reason: 'same' });
    b.pauseAndPersist(null, { reason: 'same' });
    if (order === 'A-first') {
      a.close();
      b.close();
    } else {
      b.close();
      a.close();
    }
    finish.resolve();
    await new Promise((r) => setTimeout(r, 80));
    const disk34i = JSON.parse(readFileSync(join(dirR34i, 'state.json'), 'utf8'));
    assert.equal(disk34i.paused?.default, undefined, `${order}: in-flight settle must not resurrect closed global pause`);
    const c = mk34i();
    t.after(() => c.close());
    const jc = c.enqueue({ device: 'PHONE-34C', workflow: steps('after') });
    await c.waitForJob(jc.jobId, { timeoutMs: 2000 });
    assert.equal(c.getJob(jc.jobId).state, 'done');
    assert.equal(runs34i, 2);
  }

  const dirR34p = mkdtempSync(join(tmpdir(), 'ifa-r34-persist-'));
  t.after(() => rmSync(dirR34p, { recursive: true, force: true }));
  let runs34p = 0;
  const mk34p = () =>
    new FleetManager({
      stateDir: dirR34p,
      captureScreenshotOnStuck: false,
      runner: {
        async runRecipe() {
          runs34p += 1;
          return { ok: true, outputs: {} };
        },
      },
    });
  const m34pA = mk34p();
  const m34pB = mk34p();
  t.after(() => {
    m34pA.close();
    m34pB.close();
  });
  m34pA.pauseController.pinUnknownOutcome(null, 'A');
  m34pB.handleExternalResume(null);
  m34pB.pauseAndPersist(null, { reason: 'B' });
  m34pA.enqueue({ device: 'PHONE-34P', workflow: steps('queued-under-b') });
  m34pA.close();
  m34pB.close();
  const disk34p = JSON.parse(readFileSync(join(dirR34p, 'state.json'), 'utf8'));
  assert.equal(disk34p.paused?.default, undefined, 'resumed persistent pause must not overwrite newer temp pause');
  const m34pC = mk34p();
  t.after(() => m34pC.close());
  const j34pC = m34pC.enqueue({ device: 'PHONE-34PC', workflow: steps('runs-now') });
  await m34pC.waitForJob(j34pC.jobId, { timeoutMs: 2000 });
  assert.equal(m34pC.getJob(j34pC.jobId).state, 'done');
  assert.equal(runs34p >= 1, true);

  // Round 35a: late unknown outcome finishing AFTER server.close() must still persist pause to state.json!
  const dirR35a = mkdtempSync(join(tmpdir(), 'ifa-r35-late-'));
  t.after(() => rmSync(dirR35a, { recursive: true, force: true }));
  const r35Entered = Promise.withResolvers();
  const r35Finish = Promise.withResolvers();
  const r35TypeCalls = [];
  const r35Runner = {
    async typeText({ text }) {
      r35TypeCalls.push(text);
      if (r35TypeCalls.length === 1) {
        r35Entered.resolve();
        await r35Finish.promise;
        return { ok: true, exitCode: 0, verified: false, value: null, warning: { code: 'value_unreadable' } };
      }
      return { ok: true, exitCode: 0, verified: true, value: text };
    },
  };
  const srv35a = createAppApiServer({
    host: '127.0.0.1',
    apiToken: 'r35-tok',
    confirmToken: 'r35-confirm',
    runner: r35Runner,
    fleetOptions: { stateDir: dirR35a, enforceProcessLock: true },
  });
  await new Promise((resolve) => srv35a.server.listen(0, '127.0.0.1', resolve));
  const addr35a = srv35a.server.address();
  const first35 = await fetch(`http://127.0.0.1:${addr35a.port}/v1/som/type`, {
    method: 'POST',
    headers: { authorization: 'Bearer r35-tok', 'content-type': 'application/json', connection: 'close' },
    body: JSON.stringify({ udid: 'MOCK-35', text: 'sample', waitMs: 0 }),
  }).then((r) => r.json());
  await r35Entered.promise;
  await new Promise((resolve, reject) => srv35a.server.close((e) => (e ? reject(e) : resolve())));
  r35Finish.resolve();
  await srv35a.drainAndClose();
  assert.equal(srv35a.queue.getCall(first35.callId).error.outcome, 'unknown');
  const disk35a = JSON.parse(readFileSync(join(dirR35a, 'state.json'), 'utf8'));
  assert.equal(disk35a.paused?.['mock-35']?.paused, true, 'late unknown after close must persist pause to disk');
  const srv35b = createAppApiServer({
    host: '127.0.0.1',
    apiToken: 'r35-tok',
    confirmToken: 'r35-confirm',
    runner: r35Runner,
    fleetOptions: { stateDir: dirR35a, enforceProcessLock: true },
  });
  await new Promise((resolve) => srv35b.server.listen(0, '127.0.0.1', resolve));
  t.after(() => new Promise((resolve) => srv35b.server.close(resolve)));
  const addr35b = srv35b.server.address();
  const second35 = await fetch(`http://127.0.0.1:${addr35b.port}/v1/som/type`, {
    method: 'POST',
    headers: { authorization: 'Bearer r35-tok', 'content-type': 'application/json', connection: 'close' },
    body: JSON.stringify({ udid: 'MOCK-35', text: 'sample', waitMs: 1000 }),
  }).then((r) => r.json());
  assert.equal(second35.error?.code, 'paused_for_human');
  assert.deepEqual(r35TypeCalls, ['sample'], 'restarted server must block duplicate input after late unknown');

  // Round 35b: closed worker finishing in-flight job must NOT claim the next queued job as running.
  const dirR35b = mkdtempSync(join(tmpdir(), 'ifa-r35-claim-'));
  t.after(() => rmSync(dirR35b, { recursive: true, force: true }));
  const r35bStart = Promise.withResolvers();
  const r35bFinish = Promise.withResolvers();
  const r35bCalls = [];
  const mk35b = (opts = {}) =>
    new FleetManager({
      stateDir: dirR35b,
      captureScreenshotOnStuck: false,
      ...opts,
      runner: {
        async runRecipe(_recipe, args) {
          r35bCalls.push(args.step);
          if (args.step === 'inflight') {
            r35bStart.resolve();
            await r35bFinish.promise;
          }
          return { ok: true, outputs: {} };
        },
      },
    });
  const m35bA = mk35b({ enforceProcessLock: true });
  const m35bB = mk35b();
  const j35b1 = m35bA.enqueue({ device: 'PHONE-35B', workflow: steps('inflight') });
  await r35bStart.promise;
  m35bA.pauseAndPersist(null, { reason: 'A' });
  m35bB.pauseAndPersist(null, { reason: 'B' });
  m35bA.enqueue({ device: 'PHONE-35B', workflow: steps('second') });
  m35bA.close();
  m35bB.close();
  r35bFinish.resolve();
  await m35bA.waitForJob(j35b1.jobId, { timeoutMs: 2000 });
  await new Promise((r) => setTimeout(r, 30));
  const disk35b = JSON.parse(readFileSync(join(dirR35b, 'state.json'), 'utf8'));
  assert.equal(disk35b.jobs[1].state, 'queued', 'closed worker must leave second job queued, never running');
  const m35bC = mk35b({ enforceProcessLock: true });
  t.after(() => m35bC.close());
  const j35b3 = m35bC.enqueue({ device: 'PHONE-35B', workflow: steps('next') });
  await m35bC.waitForJob(j35b3.jobId, { timeoutMs: 2000 });
  assert.deepEqual(r35bCalls, ['inflight', 'second', 'next']);

  // Round 35c: shared CallQueue must share synced pause keys so resumed persistent pause does not resurrect after aux closes.
  const dirR35c = mkdtempSync(join(tmpdir(), 'ifa-r35-sync-'));
  t.after(() => rmSync(dirR35c, { recursive: true, force: true }));
  const q35c = new CallQueue();
  const r35cCalls = [];
  const mk35c = (useShared) =>
    new FleetManager({
      stateDir: dirR35c,
      ...(useShared ? { callQueue: q35c } : {}),
      captureScreenshotOnStuck: false,
      runner: {
        async runRecipe(_recipe, args) {
          r35cCalls.push(args.step);
          return { ok: true, outputs: {} };
        },
      },
    });
  const m35cA = mk35c(true);
  const m35cAux = mk35c(true);
  const m35cB = mk35c(false);
  m35cA.pauseController.pinUnknownOutcome(null, 'A');
  m35cAux.close();
  assert.equal(m35cB.handleExternalResume(null).wasPaused, true);
  m35cB.pauseAndPersist(null, { reason: 'B' });
  m35cA.enqueue({ device: 'PHONE-35C', workflow: steps('pending') });
  m35cA.close();
  m35cB.close();
  const m35cC = mk35c(false);
  t.after(() => m35cC.close());
  const j35c2 = m35cC.enqueue({ device: 'PHONE-35C', workflow: steps('next') });
  await m35cC.waitForJob(j35c2.jobId, { timeoutMs: 2000 });
  assert.deepEqual(r35cCalls, ['pending', 'next']);

  // Round 36a: multi-step job when owning manager closes during step 1 must requeue cleanly at step 2 (not paused_stuck).
  const dirR36a = mkdtempSync(join(tmpdir(), 'ifa-r36-multi-'));
  t.after(() => rmSync(dirR36a, { recursive: true, force: true }));
  const r36aStart = Promise.withResolvers();
  const r36aFinish = Promise.withResolvers();
  const r36aCalls = [];
  const mk36a = (opts = {}) =>
    new FleetManager({
      stateDir: dirR36a,
      captureScreenshotOnStuck: false,
      ...opts,
      runner: {
        async runRecipe(_recipe, args) {
          r36aCalls.push(args.step);
          if (args.step === 'step1') {
            r36aStart.resolve();
            await r36aFinish.promise;
          }
          return { ok: true, outputs: {} };
        },
      },
    });
  const m36aA = mk36a({ enforceProcessLock: true });
  const m36aB = mk36a();
  m36aA.enqueue({ device: 'PHONE-36A', workflow: steps('step1', 'step2') });
  await r36aStart.promise;
  m36aA.pauseAndPersist(null, { reason: 'A' });
  m36aB.pauseAndPersist(null, { reason: 'B' });
  m36aA.enqueue({ device: 'PHONE-36A', workflow: steps('second') });
  m36aA.close();
  m36aB.close();
  r36aFinish.resolve();
  await new Promise((r) => setTimeout(r, 80));
  const disk36a = JSON.parse(readFileSync(join(dirR36a, 'state.json'), 'utf8'));
  assert.equal(disk36a.jobs[0].state, 'queued');
  assert.equal(disk36a.jobs[0].currentStepIndex, 1);
  const m36aC = mk36a({ enforceProcessLock: true });
  t.after(() => m36aC.close());
  const j36a3 = m36aC.enqueue({ device: 'PHONE-36A', workflow: steps('next') });
  await m36aC.waitForJob(j36a3.jobId, { timeoutMs: 2000 });
  assert.deepEqual(r36aCalls, ['step1', 'step2', 'second', 'next']);

  // Round 36b: shared CallQueue with trailing slash on stateDir AND late aux creation after B's temp pause.
  const dirR36b = mkdtempSync(join(tmpdir(), 'ifa-r36-slash-'));
  t.after(() => rmSync(dirR36b, { recursive: true, force: true }));
  const q36b = new CallQueue();
  const r36bCalls = [];
  const mk36b = (stateDir, useShared) =>
    new FleetManager({
      stateDir,
      ...(useShared ? { callQueue: q36b } : {}),
      captureScreenshotOnStuck: false,
      runner: {
        async runRecipe(_recipe, args) {
          r36bCalls.push(args.step);
          return { ok: true, outputs: {} };
        },
      },
    });
  const m36bA = mk36b(dirR36b, true);
  const m36bAux1 = mk36b(`${dirR36b}/`, true);
  const m36bB = mk36b(dirR36b, false);
  m36bA.pauseController.pinUnknownOutcome(null, 'A');
  m36bAux1.close();
  assert.equal(m36bB.handleExternalResume(null).wasPaused, true);
  m36bB.pauseAndPersist(null, { reason: 'B' });
  const m36bAux2 = mk36b(`${dirR36b}/`, true);
  m36bAux2.close();
  m36bA.enqueue({ device: 'PHONE-36B', workflow: steps('pending') });
  m36bA.close();
  m36bB.close();
  const disk36b = JSON.parse(readFileSync(join(dirR36b, 'state.json'), 'utf8'));
  assert.equal(disk36b.paused?.default, undefined);
  const m36bC = mk36b(dirR36b, false);
  t.after(() => m36bC.close());
  const j36b2 = m36bC.enqueue({ device: 'PHONE-36B', workflow: steps('next') });
  await m36bC.waitForJob(j36b2.jobId, { timeoutMs: 2000 });
  assert.deepEqual(r36bCalls, ['pending', 'next']);

  // Round 37a: draining server.close keeps global pause active for queued calls AND holds fleet.lock until drain finishes.
  const dirR37a = mkdtempSync(join(tmpdir(), 'ifa-r37-drain-'));
  t.after(() => rmSync(dirR37a, { recursive: true, force: true }));
  const r37Entered = Promise.withResolvers();
  const r37Finish = Promise.withResolvers();
  const r37Calls = [];
  const srv37 = createAppApiServer({
    host: '127.0.0.1',
    apiToken: 'r37-tok',
    confirmToken: 'r37-confirm',
    fleetOptions: { stateDir: dirR37a, enforceProcessLock: true },
    runner: {
      async typeText({ text }) {
        r37Calls.push(text);
        if (r37Calls.length === 1) {
          r37Entered.resolve();
          await r37Finish.promise;
        }
        return { ok: true, exitCode: 0, verified: true, value: text };
      },
    },
  });
  await new Promise((resolve) => srv37.server.listen(0, '127.0.0.1', resolve));
  const port37 = srv37.server.address().port;
  const post37 = (p, body) =>
    fetch(`http://127.0.0.1:${port37}/v1/${p}`, {
      method: 'POST',
      headers: { authorization: 'Bearer r37-tok', 'content-type': 'application/json', connection: 'close' },
      body: JSON.stringify(body),
    }).then((r) => r.json());
  await post37('som/type', { udid: 'MOCK-37', text: 'first', waitMs: 0 });
  await r37Entered.promise;
  const q37 = await post37('som/type', { udid: 'MOCK-37', text: 'queued', waitMs: 0 });
  await post37('devices/default/pause', { reason: 'Face ID' });
  await new Promise((resolve, reject) => srv37.server.close((e) => (e ? reject(e) : resolve())));
  assert.equal(existsSync(join(dirR37a, 'fleet.lock')), true, 'fleet.lock must stay held while queue drains');
  assert.equal(
    JSON.parse(readFileSync(join(dirR37a, 'state.json'), 'utf8')).paused?.default?.paused,
    true,
    'global pause must stay active while queued call drains',
  );
  r37Finish.resolve();
  await srv37.drainAndClose();
  assert.deepEqual(r37Calls, ['first'], 'queued call must NOT execute while shutting down under global pause');
  assert.equal(srv37.queue.getCall(q37.callId).error?.code, 'paused_for_human');

  // Round 37b: verify retry during manager close must requeue cleanly at verify step (not paused_stuck).
  const dirR37b = mkdtempSync(join(tmpdir(), 'ifa-r37-verify-'));
  t.after(() => rmSync(dirR37b, { recursive: true, force: true }));
  const r37bEntered = Promise.withResolvers();
  const r37bFinish = Promise.withResolvers();
  const r37bCalls = [];
  const mk37b = (lock) =>
    new FleetManager({
      stateDir: dirR37b,
      enforceProcessLock: lock,
      captureScreenshotOnStuck: false,
      runner: {
        async runRecipe(_recipe, args) {
          r37bCalls.push(args.step);
          return { ok: true, outputs: {} };
        },
        async readScreen() {
          r37bCalls.push('read');
          r37bEntered.resolve();
          await r37bFinish.promise;
          return { ok: true, elements: [] };
        },
      },
    });
  const m37bA = mk37b(true);
  const m37bB = mk37b(false);
  m37bA.enqueue({
    device: 'PHONE-37B',
    workflow: {
      name: 'ver37',
      steps: [
        { id: 'step1', kind: 'script', recipe: 'coupang-search', args: { step: 'step1' } },
        { id: 'step2', kind: 'verify', expectText: 'ready', retries: 1, delayMs: 20 },
      ],
    },
  });
  await r37bEntered.promise;
  m37bA.pauseAndPersist(null, { reason: 'A' });
  m37bB.pauseAndPersist(null, { reason: 'B' });
  m37bA.enqueue({ device: 'PHONE-37B', workflow: steps('second') });
  m37bA.close();
  m37bB.close();
  r37bFinish.resolve();
  await m37bA.drainWorkers();
  const disk37b = JSON.parse(readFileSync(join(dirR37b, 'state.json'), 'utf8'));
  assert.equal(disk37b.jobs[0].state, 'queued');
  assert.equal(disk37b.jobs[0].currentStepIndex, 1);
  assert.equal(disk37b.jobs[0].stuckOutcomeUnknown, false);

  // Round 38: verify recipe returning paused_for_human/not_sent after manager closes must requeue cleanly without sticking queue.
  const dirR38 = mkdtempSync(join(tmpdir(), 'ifa-r38-verify-'));
  t.after(() => rmSync(dirR38, { recursive: true, force: true }));
  const r38Entered = Promise.withResolvers();
  const r38Finish = Promise.withResolvers();
  const r38Calls = [];
  let r38VerifyCount = 0;
  const mk38 = (lock) =>
    new FleetManager({
      stateDir: dirR38,
      enforceProcessLock: lock,
      captureScreenshotOnStuck: false,
      runner: {
        async runRecipe(recipe, args) {
          r38Calls.push(args.step || recipe);
          if (args.step === 'verify-check') {
            r38VerifyCount += 1;
            if (r38VerifyCount === 1) {
              r38Entered.resolve();
              await r38Finish.promise;
              return {
                ok: false,
                outcome: 'not_sent',
                exitCode: 1,
                error: { code: 'paused_for_human', message: 'Paused during verify' },
              };
            }
            return { ok: true, outputs: { verified: true } };
          }
          return { ok: true, outputs: {} };
        },
      },
    });
  const m38A = mk38(true);
  m38A.enqueue({
    device: 'PHONE-38',
    workflow: {
      name: 'ver38',
      steps: [
        { id: 'step1', kind: 'script', recipe: 'coupang-search', args: { step: 'step1' } },
        { id: 'step2', kind: 'verify', recipe: 'coupang-search', args: { step: 'verify-check' }, retries: 1, delayMs: 10 },
      ],
    },
  });
  await r38Entered.promise;
  m38A.pauseAndPersist(null, { reason: 'Face ID' });
  m38A.enqueue({ device: 'PHONE-38', workflow: steps('second') });
  m38A.close();
  r38Finish.resolve();
  await m38A.drainWorkers();
  const disk38 = JSON.parse(readFileSync(join(dirR38, 'state.json'), 'utf8'));
  assert.equal(disk38.jobs[0].state, 'queued');
  assert.equal(disk38.jobs[0].currentStepIndex, 1);
  assert.equal(disk38.jobs[0].stuckOutcomeUnknown, false);
  assert.equal(disk38.paused?.['phone-38'], undefined);
  const m38C = mk38(true);
  t.after(() => m38C.close());
  const j38C = m38C.enqueue({ device: 'PHONE-38', workflow: steps('third') });
  await m38C.waitForJob(j38C.jobId, { timeoutMs: 2000 });
  assert.deepEqual(r38Calls, ['step1', 'verify-check', 'verify-check', 'second', 'third']);
});

test('explicit default resume writes resumed.default without clearing per-phone pauses, and daemon_paused syncs HTTP and MCP control state', async (t) => {
  // R1: default resume writes resumed.default even when no default pause was stored, preserving named pauses & tokens.
  const dirR1 = mkdtempSync(join(tmpdir(), 'ifa-fl-r1-'));
  t.after(() => rmSync(dirR1, { recursive: true, force: true }));
  const mR1 = new FleetManager({ stateDir: dirR1, captureScreenshotOnStuck: false, runner: {} });
  t.after(() => mR1.close());
  mR1.pauseAndPersist('PHONE-A', { reason: 'OTP' });
  mR1.handleExternalResume('PHONE-B');
  const beforeDisk = JSON.parse(readFileSync(join(dirR1, 'state.json'), 'utf8'));
  const prevPhoneBToken = beforeDisk.resumed?.['phone-b'];
  assert.equal(typeof prevPhoneBToken, 'string');
  assert.equal(beforeDisk.resumed?.default, undefined);
  const resDefault = mR1.handleExternalResume(null);
  assert.equal(resDefault.wasPaused, false);
  const afterDisk = JSON.parse(readFileSync(join(dirR1, 'state.json'), 'utf8'));
  assert.equal(typeof afterDisk.resumed?.default, 'string', 'explicit default resume must persist resumed.default');
  assert.equal(afterDisk.resumed?.['phone-b'], prevPhoneBToken, 'existing per-phone resume token must be preserved');
  assert.equal(afterDisk.paused?.['phone-a']?.paused, true, 'existing per-phone pause must be preserved');

  // R2 + R4 (HTTP): daemon_paused=true syncs control state even when failed_call is wait_for/not_sent or inputs_sent===1.
  for (const [label, path, body, runnerResult] of [
    [
      'toss-accounts-wait-timeout',
      'apps/toss/accounts',
      { udid: 'PHONE-R2', unlockTimeoutMs: 2000 },
      {
        ok: false,
        exitCode: 2,
        outcome: 'unknown',
        inputs_sent: 1,
        daemon_paused: true,
        failed_call: { cmd: 'wait_for', outcome: 'not_sent' },
        error: { code: 'script_failed', message: 'auth wait timed out' },
      },
    ],
    [
      'coupang-product-no-failed-call',
      'apps/coupang/product-details',
      { udid: 'PHONE-R4', query: 'water' },
      {
        ok: false,
        exitCode: 2,
        outcome: 'unknown',
        inputs_sent: 1,
        daemon_paused: true,
        error: { code: 'script_failed', message: 'search input not found' },
      },
    ],
  ]) {
    const dirHttp = mkdtempSync(join(tmpdir(), `ifa-fl-${label}-`));
    t.after(() => rmSync(dirHttp, { recursive: true, force: true }));
    let aiCalls = 0;
    const srv = createAppApiServer({
      host: '127.0.0.1',
      apiToken: 'tok-fl',
      confirmToken: 'confirm-fl',
      fleetOptions: { stateDir: dirHttp },
      runner: { async runRecipe() { return runnerResult; } },
      aiFallback: async () => { aiCalls += 1; return { ok: true, answer: {} }; },
    });
    await new Promise((resolve) => srv.server.listen(0, '127.0.0.1', resolve));
    t.after(() => new Promise((resolve) => srv.server.close(resolve)));
    const base = `http://127.0.0.1:${srv.server.address().port}`;
    const headers = { authorization: 'Bearer tok-fl', 'content-type': 'application/json', connection: 'close' };
    const resp = await fetch(`${base}/v1/${path}`, { method: 'POST', headers, body: JSON.stringify(body) }).then((r) => r.json());
    assert.equal(resp.path, 'recipe', `${label}: daemon_paused must skip AI fallback`);
    assert.equal(aiCalls, 0);
    const ctrl = await fetch(`${base}/v1/devices/${body.udid}/control`, { headers }).then((r) => r.json());
    assert.equal(ctrl.paused, true, `${label}: HTTP /control must report paused=true when daemon_paused=true`);
  }

  // R3 + R4 (MCP): daemon_paused=true syncs device_control_status for toss_accounts, toss_transactions, and coupang_product.
  for (const [tool, toolArgs, runnerResult] of [
    [
      'toss_transactions',
      { udid: 'PHONE-R3A', limit: 5 },
      {
        ok: false,
        exitCode: 2,
        outcome: 'unknown',
        inputs_sent: 1,
        daemon_paused: true,
        failed_call: { cmd: 'wait_for', outcome: 'not_sent' },
        error: { code: 'script_failed', message: 'auth wait timed out' },
      },
    ],
    [
      'coupang_product',
      { udid: 'PHONE-R3B', query: 'water' },
      {
        ok: false,
        exitCode: 2,
        outcome: 'unknown',
        inputs_sent: 1,
        daemon_paused: true,
        error: { code: 'script_failed', message: 'search input not found' },
      },
    ],
  ]) {
    const dirMcp = mkdtempSync(join(tmpdir(), `ifa-fl-mcp-${tool}-`));
    t.after(() => rmSync(dirMcp, { recursive: true, force: true }));
    const mcp = createAppApiMcpHandler({
      fleetOptions: { stateDir: dirMcp },
      runner: { async runRecipe() { return runnerResult; } },
    });
    t.after(() => mcp.fleet.close());
    await mcp.handleMessage({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name: tool, arguments: toolArgs } });
    const statusRpc = await mcp.handleMessage({
      jsonrpc: '2.0',
      id: 2,
      method: 'tools/call',
      params: { name: 'device_control_status', arguments: { udid: toolArgs.udid } },
    });
    const parsed = JSON.parse(statusRpc.result.content[0].text);
    assert.equal(parsed.control.paused, true, `${tool}: MCP device_control_status must report paused=true when daemon_paused=true`);
  }
});
