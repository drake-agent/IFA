import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createAppApiMcpHandler } from '../lib/mcp.mjs';
import { createAppApiServer } from '../lib/http.mjs';
import { PauseController } from '../lib/pause.mjs';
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

test('a pause or call without a UDID covers every phone; named phones stay independent', () => {
  const pause = new PauseController();
  pause.pause('PHONE-A');
  assert.equal(pause.assertNotPaused('phone-a').ok, false);
  assert.equal(pause.assertNotPaused('PHONE-B').ok, true);
  assert.equal(pause.assertNotPaused().pause.udid, 'PHONE-A');
  pause.resume('PHONE-A');
  assert.equal(pause.assertNotPaused().ok, true);
  pause.pause();
  assert.equal(pause.assertNotPaused('PHONE-B').ok, false);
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
