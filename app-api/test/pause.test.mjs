import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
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
