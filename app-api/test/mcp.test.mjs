import test from 'node:test';
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { heldRunner } from './held-runner.mjs';
import { CallQueue } from '../lib/queue.mjs';
import { PauseController } from '../lib/pause.mjs';
import { createAppApiMcpHandler, MCP_TOOLS } from '../lib/mcp.mjs';

const __dirname = dirname(fileURLToPath(import.meta.url));
const MCP_SERVER_BIN = resolve(__dirname, '..', 'mcp-server.mjs');
const FLEET_MODULE_URL = pathToFileURL(resolve(__dirname, '..', 'lib', 'fleet.mjs')).href;

function spawnMcpServer(stateDir, bin, extraEnv = {}) {
  return spawn(process.execPath, [MCP_SERVER_BIN], {
    env: { ...process.env, IFA_FLEET_STATE_DIR: stateDir, IFA_BIN: bin || join(stateDir, 'unused-ifa'), ...extraEnv },
    stdio: ['pipe', 'pipe', 'pipe'],
  });
}

function collect(stream) {
  const out = { text: '' };
  stream.on('data', (c) => {
    out.text += c.toString('utf8');
  });
  return out;
}

function waitForExit(child) {
  return new Promise((resolveExit) => child.on('close', (code) => resolveExit(code)));
}

async function waitFor(check, what, timeoutMs = 10000) {
  const deadline = Date.now() + timeoutMs;
  while (!check()) {
    if (Date.now() > deadline) throw new Error(`timed out waiting for ${what}`);
    await new Promise((r) => setTimeout(r, 25));
  }
}

test('MCP handler exposes all 26 tools, returns inline PNG on som_observe/som_tap, and enforces KakaoTalk confirm gate', async (t) => {
  const taps = [];
  let screen = 'home';

  const runner = {
    async readScreen() {
      if (screen === 'home') {
        return {
          ok: true,
          screen: { width: 390, height: 844 },
          apps: [{ pid: 1, name: '토스' }],
          elements: [
            { id: 'c1', role: 'cell', label: '소비 내역', frame: { x: 20, y: 160, w: 220, h: 48 } },
            { id: 'g1', role: 'button', label: '송금', frame: { x: 290, y: 164, w: 80, h: 40 } },
          ],
        };
      }
      return {
        ok: true,
        screen: { width: 390, height: 844 },
        apps: [{ pid: 1, name: '토스' }],
        elements: [{ id: 'd1', role: 'cell', label: '스타벅스 -5,600원', frame: { x: 20, y: 180, w: 350, h: 48 } }],
      };
    },
    async screenshot() {
      return { ok: false };
    },
    async tapPoint({ x, y }) {
      taps.push({ x, y });
      screen = 'detail';
      return { ok: true, outcome: 'done', screen_changed: true };
    },
    async runRecipe(recipe, args) {
      if (recipe === 'coupang-search') {
        return { ok: true, outcome: 'done', outputs: { query: args.query, count: 1, results: [{ title: '생수', price: 8900 }] } };
      }
      if (recipe === 'kakao-send-prepare') {
        return {
          ok: true,
          outcome: 'done',
          outputs: { prepared: true, sent: false, room: args.room, verifiedHeader: args.room, message: args.message, recentMessages: ['안녕'] },
        };
      }
      if (recipe === 'kakao-send-confirm') {
        return { ok: true, outcome: 'done', outputs: { sent: true, room: args.room, message: args.message } };
      }
      return { ok: true, outcome: 'done', outputs: {} };
    },
  };

  // Default handler: confirmToken=null, allowMcpConfirm=false (blocks AI self-approval!).
  const stateDir1 = mkdtempSync(join(tmpdir(), 'ifa-mcp-tools-1-'));
  const stateDir2 = mkdtempSync(join(tmpdir(), 'ifa-mcp-tools-2-'));
  t.after(() => {
    rmSync(stateDir1, { recursive: true, force: true });
    rmSync(stateDir2, { recursive: true, force: true });
  });
  const mcp = createAppApiMcpHandler({
    runner,
    allowWireframeFallback: true,
    settleMs: 0,
    confirmToken: null,
    fleetOptions: { stateDir: stateDir1 },
  });
  t.after(() => mcp.fleet.close());

  const init = await mcp.handleMessage({ jsonrpc: '2.0', id: 1, method: 'initialize', params: { protocolVersion: '2025-06-18' } });
  assert.equal(init.result.serverInfo.name, 'ifa-app-api');

  const list = await mcp.handleMessage({ jsonrpc: '2.0', id: 2, method: 'tools/list' });
  assert.equal(list.result.tools.length, MCP_TOOLS.length);
  assert.equal(list.result.tools.length, 26);

  // som_observe returns compact JSON + inline PNG image content block!
  const obsReply = await mcp.handleMessage({
    jsonrpc: '2.0',
    id: 3,
    method: 'tools/call',
    params: { name: 'som_observe', arguments: { include_image: true } },
  });
  assert.equal(obsReply.result.isError, false);
  assert.equal(obsReply.result.content.length, 2);
  assert.equal(obsReply.result.content[0].type, 'text');
  assert.equal(obsReply.result.content[1].type, 'image');
  assert.equal(obsReply.result.content[1].mimeType, 'image/png');
  const obsJson = JSON.parse(obsReply.result.content[0].text);
  assert.equal(obsJson.answer.count, 2);
  assert.equal(obsJson.answer.marks[1].guarded, true);

  // Tapping guarded @e2 (송금) returns isError=true without calling runner.
  const guardedTap = await mcp.handleMessage({
    jsonrpc: '2.0',
    id: 4,
    method: 'tools/call',
    params: { name: 'som_tap', arguments: { target: '@e2' } },
  });
  assert.equal(guardedTap.result.isError, true);
  assert.equal(taps.length, 0);

  // device_pause blocks som_tap @e1 until device_resume.
  await mcp.handleMessage({ jsonrpc: '2.0', id: 5, method: 'tools/call', params: { name: 'device_pause', arguments: { reason: 'OTP' } } });
  const blockedByPause = await mcp.handleMessage({
    jsonrpc: '2.0',
    id: 6,
    method: 'tools/call',
    params: { name: 'som_tap', arguments: { target: '@e1' } },
  });
  assert.equal(blockedByPause.result.isError, true);
  await mcp.handleMessage({ jsonrpc: '2.0', id: 7, method: 'tools/call', params: { name: 'device_resume', arguments: {} } });

  // som_tap @e1 with observe_after=true taps and attaches fresh inline PNG!
  const tapOk = await mcp.handleMessage({
    jsonrpc: '2.0',
    id: 8,
    method: 'tools/call',
    params: { name: 'som_tap', arguments: { target: '@e1', observe_after: true, include_image: true } },
  });
  assert.equal(tapOk.result.isError, false);
  assert.equal(taps.length, 1);
  assert.equal(tapOk.result.content.length, 2);
  assert.equal(tapOk.result.content[1].type, 'image');

  // App recipe tool works directly.
  const cp = await mcp.handleMessage({
    jsonrpc: '2.0',
    id: 9,
    method: 'tools/call',
    params: { name: 'coupang_search', arguments: { query: '생수' } },
  });
  assert.equal(cp.result.isError, false);
  assert.equal(JSON.parse(cp.result.content[0].text).answer.results[0].price, 8900);

  // KakaoTalk 2-step send: prepare works, direct confirm is DISABLED by default to block AI self-approval!
  const prep = await mcp.handleMessage({
    jsonrpc: '2.0',
    id: 10,
    method: 'tools/call',
    params: { name: 'kakao_send_prepare', arguments: { room: '엄마', message: '도착!' } },
  });
  assert.equal(prep.result.isError, false);
  const cfmId = JSON.parse(prep.result.content[0].text).confirmation.confirmationId;

  const selfConfirm = await mcp.handleMessage({
    jsonrpc: '2.0',
    id: 11,
    method: 'tools/call',
    params: {
      name: 'kakao_send_confirm',
      arguments: { confirmation_id: cfmId, approve: true, expected_room: '엄마', expected_message: '도착!' },
    },
  });
  assert.equal(selfConfirm.result.isError, true);
  assert.equal(JSON.parse(selfConfirm.result.content[0].text).error.code, 'confirm_disabled_in_mcp');

  // When confirmToken IS configured, matching token + approve=true succeeds!
  const gatedMcp = createAppApiMcpHandler({
    runner,
    confirmToken: 'human-secret-42',
    fleetOptions: { stateDir: stateDir2 },
  });
  t.after(() => gatedMcp.fleet.close());
  const prep2 = await gatedMcp.handleMessage({
    jsonrpc: '2.0',
    id: 12,
    method: 'tools/call',
    params: { name: 'kakao_send_prepare', arguments: { room: '엄마', message: '도착!' } },
  });
  const cfmId2 = JSON.parse(prep2.result.content[0].text).confirmation.confirmationId;

  const badTok = await gatedMcp.handleMessage({
    jsonrpc: '2.0',
    id: 13,
    method: 'tools/call',
    params: {
      name: 'kakao_send_confirm',
      arguments: { confirmation_id: cfmId2, approve: true, expected_room: '엄마', expected_message: '도착!', confirm_token: 'wrong' },
    },
  });
  assert.equal(badTok.result.isError, true);

  const okConfirm = await gatedMcp.handleMessage({
    jsonrpc: '2.0',
    id: 14,
    method: 'tools/call',
    params: {
      name: 'kakao_send_confirm',
      arguments: { confirmation_id: cfmId2, approve: true, expected_room: '엄마', expected_message: '도착!', confirm_token: 'human-secret-42' },
    },
  });
  assert.equal(okConfirm.result.isError, false);
  assert.equal(JSON.parse(okConfirm.result.content[0].text).answer.sent, true);
});

test('stdio mcp-server.mjs process answers initialize and tools/list, holds fleet.lock while running, and removes it on exit', async () => {
  const stateDir = mkdtempSync(join(tmpdir(), 'ifa-mcp-lock-free-'));
  const lockPath = join(stateDir, 'fleet.lock');
  const child = spawnMcpServer(stateDir);
  try {
    const out = collect(child.stdout);
    const err = collect(child.stderr);
    const exited = waitForExit(child);

    child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'initialize', params: {} })}\n`);
    child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', id: 2, method: 'tools/list' })}\n`);
    await waitFor(() => out.text.trim().split('\n').length >= 2, `two replies (stderr: ${err.text})`);

    const lines = out.text.trim().split('\n').map((l) => JSON.parse(l));
    assert.equal(lines[0].result.serverInfo.name, 'ifa-app-api');
    assert.equal(lines[1].jsonrpc, '2.0');
    assert.equal(lines[1].id, 2);
    assert.equal(lines[1].result.tools.length, 26);
    assert.equal(JSON.parse(readFileSync(lockPath, 'utf8')).pid, child.pid);

    child.stdin.end();
    assert.equal(await exited, 0);
    assert.equal(existsSync(lockPath), false);
  } finally {
    if (child.exitCode === null && child.signalCode === null) child.kill('SIGKILL');
    rmSync(stateDir, { recursive: true, force: true });
  }
});

test('stdio mcp-server.mjs refuses with fleet_state_locked and leaves state.json untouched when another process owns the fleet state', async () => {
  const stateDir = mkdtempSync(join(tmpdir(), 'ifa-mcp-lock-held-'));
  const statePath = join(stateDir, 'state.json');
  const ownerScript = `
    import { FleetManager } from ${JSON.stringify(FLEET_MODULE_URL)};
    const fleet = new FleetManager({ stateDir: process.env.IFA_FLEET_STATE_DIR, enforceProcessLock: true, autoStartWorkers: false });
    fleet.registerDevice({ udid: 'IPHONE-OWNER-01', alias: 'owner-01', ready: true });
    fleet.pauseDevice('owner-01', { reason: 'owner pause' });
    const job = fleet.enqueue({ device: 'owner-01', workflow: { name: 'owner-job', recipe: 'noop' } });
    process.stdout.write(JSON.stringify({ ready: true, jobId: job.jobId }) + '\\n');
    process.stdin.resume();
    process.stdin.on('end', () => { fleet.close(); process.exit(0); });
  `;
  const owner = spawn(process.execPath, ['--input-type=module', '-e', ownerScript], {
    env: { ...process.env, IFA_FLEET_STATE_DIR: stateDir },
    stdio: ['pipe', 'pipe', 'pipe'],
  });
  const ownerOut = collect(owner.stdout);
  const ownerErr = collect(owner.stderr);
  const ownerExited = waitForExit(owner);
  try {
    await waitFor(() => ownerOut.text.includes('\n'), `lock owner ready (stderr: ${ownerErr.text})`);
    const { jobId } = JSON.parse(ownerOut.text.trim());
    const before = readFileSync(statePath);
    const seeded = JSON.parse(before.toString('utf8'));
    assert.ok(JSON.stringify(seeded).includes(jobId), 'owner job is in state.json');
    assert.equal(JSON.parse(readFileSync(join(stateDir, 'fleet.lock'), 'utf8')).pid, owner.pid);

    const mcp = spawnMcpServer(stateDir);
    const err = collect(mcp.stderr);
    mcp.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/list' })}\n`);
    mcp.stdin.end();
    const code = await waitForExit(mcp);

    assert.notEqual(code, 0);
    assert.match(err.text, /fleet_state_locked/);
    assert.equal(JSON.parse(err.text.trim().split('\n').at(-1)).error.ownerPid, owner.pid);
    assert.ok(readFileSync(statePath).equals(before), 'state.json is byte-identical');
    assert.equal(JSON.parse(readFileSync(join(stateDir, 'fleet.lock'), 'utf8')).pid, owner.pid);
  } finally {
    owner.stdin.end();
    setTimeout(() => owner.kill('SIGKILL'), 5000).unref();
    await ownerExited;
    rmSync(stateDir, { recursive: true, force: true });
  }
});

test('MCP kakao_send_confirm leaves the confirmation in state unknown when kakao-send-confirm outcome is unknown', async (t) => {
  const stateDir = mkdtempSync(join(tmpdir(), 'ifa-mcp-unknown-'));
  t.after(() => rmSync(stateDir, { recursive: true, force: true }));
  const runner = {
    async runRecipe(recipe, args) {
      if (recipe === 'kakao-send-prepare') {
        return { ok: true, outcome: 'done', outputs: { prepared: true, sent: false, room: args.room, message: args.message } };
      }
      if (recipe === 'kakao-send-confirm') {
        return { ok: false, outcome: 'unknown', error: { code: 'script_failed', message: '보내기 후 화면 확인 실패' } };
      }
      return { ok: true, outcome: 'done', outputs: {} };
    },
  };
  const mcp = createAppApiMcpHandler({ runner, confirmToken: 'human-secret-42', fleetOptions: { stateDir } });
  const call = (id, name, args) => mcp.handleMessage({ jsonrpc: '2.0', id, method: 'tools/call', params: { name, arguments: args } });

  const prep = await call(1, 'kakao_send_prepare', { room: '엄마', message: '도착!' });
  const cfmId = JSON.parse(prep.result.content[0].text).confirmation.confirmationId;
  const confirm = await call(2, 'kakao_send_confirm', {
    confirmation_id: cfmId,
    approve: true,
    expected_room: '엄마',
    expected_message: '도착!',
    confirm_token: 'human-secret-42',
  });
  assert.equal(confirm.result.isError, true);
  const result = JSON.parse(confirm.result.content[0].text);
  assert.equal(result.confirmation.state, 'unknown');
  assert.equal(mcp.confirmations.get(cfmId).state, 'unknown');
  const status = await call(3, 'call_status', { callId: result.callId });
  assert.equal(status.result.isError, true);
  assert.equal(JSON.parse(status.result.content[0].text).outcomeUnknown, true);
});

function heldMcpServer(t) {
  const stateDir = mkdtempSync(join(tmpdir(), 'ifa-mcp-pause-'));
  const runner = heldRunner(stateDir);
  const child = spawnMcpServer(stateDir, runner.bin);
  const exited = waitForExit(child);
  const out = collect(child.stdout);
  const err = collect(child.stderr);
  t.after(async () => {
    runner.release();
    if (!child.stdin.writableEnded) child.stdin.end();
    await exited;
    rmSync(stateDir, { recursive: true, force: true });
  });
  const send = (id, name, args) => child.stdin.write(JSON.stringify({
    jsonrpc: '2.0', id, method: 'tools/call', params: { name, arguments: args },
  }) + '\n');
  const readReplies = () => out.text.split('\n').slice(0, -1).map((line) => JSON.parse(line));
  return { runner, child, exited, readReplies, err, send };
}

test('stdio controls keep a later pause in force across a held request and EOF', async (t) => {
  const { runner, child, exited, readReplies, err, send } = heldMcpServer(t);
  const udid = 'phone-a';
  send(1, 'toss_accounts', { udid });
  await runner.waitForStart();
  send(2, 'device_resume', { udid });
  send(3, 'device_pause', { udid });
  send(4, 'som_scroll', { udid, observe_after: false });
  send(5, 'device_control_status', { udid });
  child.stdin.end();
  await waitFor(() => readReplies().some((r) => r.id === 3), 'pause while request is held');
  runner.release();
  assert.equal(await exited, 0, err.text);
  const replies = readReplies();
  const result = (id) => JSON.parse(replies.find((r) => r.id === id).result.content[0].text);
  assert.equal(result(3).control.paused, true);
  assert.equal(result(4).error?.code, 'paused_for_human');
  assert.equal(result(5).control.paused, true);
  assert.equal(runner.calls().length, 1);
  assert.deepEqual(replies.map((r) => r.id), [2, 3, 1, 4, 5]);
});

test('stdio fleet_resume cannot clear a later device_pause across a held request', async (t) => {
  const { runner, child, exited, readReplies, err, send } = heldMcpServer(t);
  const device = 'phone-a';
  send(1, 'toss_accounts', { udid: device });
  await runner.waitForStart();
  send(2, 'fleet_resume', { device });
  send(3, 'device_pause', { udid: device, reason: 'manual control' });
  send(4, 'device_control_status', { udid: device });
  send(5, 'som_scroll', { udid: device, observe_after: false });
  child.stdin.end();
  await waitFor(() => readReplies().some((r) => r.id === 3), 'pause while request is held');
  runner.release();
  assert.equal(await exited, 0, err.text);
  const replies = readReplies();
  const result = (id) => JSON.parse(replies.find((r) => r.id === id).result.content[0].text);
  assert.equal(result(2).ok, true);
  assert.equal(result(3).control.paused, true);
  assert.equal(result(4).control.paused, true);
  assert.equal(result(5).error?.code, 'paused_for_human');
  assert.equal(runner.calls().length, 1);
  assert.deepEqual(replies.map((r) => r.id), [2, 3, 1, 4, 5]);
});

test('stdio drains a pause followed by a resume on EOF in arrival order', async (t) => {
  const { child, exited, readReplies, err, send } = heldMcpServer(t);
  send(1, 'device_pause', { udid: 'phone-a' });
  send(2, 'device_resume', { udid: 'phone-a' });
  child.stdin.end();
  assert.equal(await exited, 0, err.text);
  const replies = readReplies();
  assert.deepEqual(replies.map((r) => r.id), [1, 2]);
  assert.equal(JSON.parse(replies[0].result.content[0].text).control.paused, true);
  assert.equal(JSON.parse(replies[1].result.content[0].text).control.wasPaused, true);
});

test('stdio device_pause interrupts fleet_enqueue wait and EOF drains the remaining replies in order', async (t) => {
  const { runner, child, exited, readReplies, err, send } = heldMcpServer(t);
  const udid = 'phone-a';
  const workflow = { steps: [{ recipe: 'first' }, { recipe: 'second' }] };
  send(1, 'fleet_enqueue', { device: udid, workflow, wait_ms: 8000 });
  await runner.waitForStart();
  send(2, 'fleet_status', {});
  send(3, 'device_pause', { udid });
  child.stdin.end('{broken\n');
  await waitFor(() => readReplies().length, 'pause while step 1 is held', 2000);
  const [first] = readReplies();
  assert.equal(first.id, 3);
  assert.equal(JSON.parse(first.result.content[0].text).control.paused, true);
  runner.release();
  assert.equal(await exited, 0, err.text);
  const replies = readReplies();
  assert.deepEqual(replies.map((r) => r.id), [3, 1, 2, null]);
  assert.equal(replies.at(-1).error.code, -32700);
  assert.equal(JSON.parse(replies[1].result.content[0].text).job.heldByPause, true);
  assert.equal(runner.calls().length, 1);
  assert.match(runner.calls()[0], /first/);
});

test('MCP pending queue snapshots can be polled to completion without repeating the input', async (t) => {
  const stateDir = mkdtempSync(join(tmpdir(), 'ifa-mcp-status-'));
  t.after(() => rmSync(stateDir, { recursive: true, force: true }));
  const pauseController = new PauseController();
  const queue = new CallQueue({ pauseController, maxStoredCalls: 1 });
  const enqueue = queue.enqueue.bind(queue);
  queue.enqueue = (meta, work) => enqueue({ ...meta, waitMs: 10 }, work);
  let release;
  const held = new Promise((resolve) => { release = resolve; });
  let runs = 0;
  const runner = {
    async typeText() {
      runs++;
      await held;
      return { ok: true, verified: true, value: 'hello' };
    },
  };
  const { handleMessage } = createAppApiMcpHandler({ runner, pauseController, queue, fleetOptions: { stateDir } });
  const call = async (name, args) => {
    const { result } = await handleMessage({ id: 1, method: 'tools/call', params: { name, arguments: args } });
    return { isError: result.isError, ...JSON.parse(result.content[0].text) };
  };
  const poll = (callId) => call('call_status', { callId });
  const running = await call('som_type', { udid: 'phone-a', text: 'hello' });
  const queued = await call('som_type', { udid: 'phone-a', text: 'hello' });
  for (const [snapshot, state] of [[running, 'running'], [queued, 'queued']]) {
    assert.equal(snapshot.isError, false);
    assert.equal(snapshot.pending, true);
    assert.match(snapshot.hint, /call_status.*callId/);
    const status = await poll(snapshot.callId);
    assert.equal(status.isError, false);
    assert.equal(status.state, state);
    assert.equal(status.pending, true);
  }
  release();
  await queue.runExclusive('phone-a', () => {});
  const done = await poll(queued.callId);
  assert.equal(done.state, 'succeeded');
  assert.equal(done.isError, false);
  assert.equal(done.answer.typed, 'hello');
  assert.equal(runs, 2);

  for (const outcome of ['not_sent', 'unknown']) {
    const failed = await enqueue({ app: 'som', action: 'tap' }, () => ({ state: 'failed', error: { code: 'tap_failed', outcome } }));
    const status = await poll(failed.callId);
    assert.equal(status.isError, true);
    assert.equal(status.state, 'failed');
    assert.equal(status.error.outcome, outcome);
    if (outcome === 'unknown') {
      assert.equal(status.outcomeUnknown, true);
      assert.match(status.hint, /before retry/i);
    }
  }
  const expired = await poll(running.callId);
  assert.equal(expired.isError, true);
  assert.equal(expired.error.code, 'call_not_found');
  assert.match(expired.error.message, /may have (already )?(run|executed)/i);
});

function kakaoTools(t, runner, options = {}) {
  const stateDir = mkdtempSync(join(tmpdir(), 'ifa-kakao-'));
  const mcp = createAppApiMcpHandler({
    runner, confirmToken: null, allowMcpConfirm: true, fleetOptions: { stateDir }, ...options,
  });
  t.after(() => {
    mcp.fleet.close();
    rmSync(stateDir, { recursive: true, force: true });
  });
  const call = async (name, args = {}) => {
    const { result } = await mcp.handleMessage({ id: 1, method: 'tools/call', params: { name, arguments: args } });
    return { isError: result.isError, ...JSON.parse(result.content[0].text) };
  };
  const { confirmationId } = mcp.confirmations.createPending({
    room: 'Room A', message: 'hello', stage: 'draft', preview: { wroteDraft: true },
  });
  const cancel = () => call('kakao_send_cancel', { confirmation_id: confirmationId });
  return { call, cancel, confirmationId, store: mcp.confirmations, queue: mcp.queue };
}

test('MCP exposes real cleanup failures, skipped results and unknown outcomes without repeating cleanup', async (t) => {
  for (const out of [
    { ok: false, error: { code: 'script_failed', message: 'test message' } },
    { ok: false, outcome: 'unknown', error: { code: 'script_failed', message: 'test message' } },
    { ok: true, outputs: { cleared: false, outcome: 'unknown' } },
    { ok: true, outputs: { cleared: false, skippedReason: 'room_mismatch' } },
    { ok: true, outputs: { cleared: false, skippedReason: 'draft_mismatch' } },
  ]) {
    let attempts = 0;
    const { cancel } = kakaoTools(t, { async runRecipe() { attempts++; return out; } });
    for (let i = 0; i < 2; i++) {
      const result = await cancel();
      assert.equal(result.confirmation.state, 'cancelled');
      assert.notEqual(result.clearResult.state, 'succeeded');
      if (out.error) assert.equal(result.error.code, out.error.code);
      if (out.outputs) {
        assert.equal(result.clearResult.answer.cleared, false);
        assert.equal(result.clearResult.answer.skippedReason, out.outputs.skippedReason);
      }
      if (out.outcome || out.outputs?.outcome) {
        assert.equal(result.isError, true);
        assert.equal(result.outcomeUnknown, true);
        assert.equal(result.clearResult.error.outcome, 'unknown');
      }
    }
    assert.equal(attempts, 1);
  }
});

test('MCP cancelled while paused defers owned cleanup until one explicit retry, including concurrent calls', async (t) => {
  let value = 'hello';
  let attempts = 0;
  const { call, cancel, store, confirmationId } = kakaoTools(t, {
    async runRecipe(name, args) {
      attempts++;
      assert.equal(name, 'kakao-send-cancel');
      assert.equal(args.message, value);
      value = '';
      return { ok: true, outputs: { cleared: true } };
    },
  });
  await call('device_pause');
  const paused = await cancel();
  assert.equal(paused.error.code, 'paused_for_human');
  assert.equal(store.get(confirmationId).state, 'cancelled');
  assert.equal(value, 'hello');
  assert.equal(attempts, 0);
  await call('device_resume');
  assert.equal(attempts, 0);
  const [retry] = await Promise.all([cancel(), cancel()]);
  assert.equal(retry.clearResult.answer.cleared, true);
  assert.equal(value, '');
  await cancel();
  assert.equal(attempts, 1);
});

test('MCP queued cleanup remains pollable and cannot be queued twice', async (t) => {
  const pauseController = new PauseController();
  const queue = new CallQueue({ pauseController });
  const enqueue = queue.enqueue.bind(queue);
  queue.enqueue = (meta, worker) => enqueue({ ...meta, waitMs: 0 }, worker);
  let attempts = 0;
  const { cancel, call } = kakaoTools(t, {
    async runRecipe() { attempts++; return { ok: true, outputs: { cleared: true } }; },
  }, { queue, pauseController });
  const { promise, resolve } = Promise.withResolvers();
  const held = queue.runExclusive(null, () => promise);
  const first = await cancel();
  const duplicate = await cancel();
  resolve();
  await held;
  await queue.runExclusive(null, () => {});
  assert.equal(first.pending, true);
  assert.equal(duplicate.callId, first.callId);
  assert.equal(duplicate.pending, true);
  const polled = await call('call_status', { callId: first.callId });
  assert.equal(polled.answer.cleared, true);
  assert.equal(attempts, 1);
});

test('MCP never treats unknown recipe outputs as a verified prepare or send', async (t) => {
  let calls = 0;
  const unknownRunner = {
    async runRecipe() {
      calls++;
      return { ok: true, outcome: 'done', outputs: { prepared: false, sent: false, outcome: 'unknown' } };
    },
  };
  const { call: callPrep, store: prepStore } = kakaoTools(t, unknownRunner);
  const prep = await callPrep('kakao_send_prepare', { room: 'Room A', message: 'hello', stage: 'draft' });
  assert.equal(prep.isError, true);
  assert.equal(prep.error.outcome, 'unknown');
  assert.equal(prepStore.list().length, 1);

  const { call: callConfirm, confirmationId } = kakaoTools(t, unknownRunner);
  const confirm = await callConfirm('kakao_send_confirm', {
    confirmation_id: confirmationId, approve: true, expected_room: 'Room A', expected_message: 'hello',
  });
  assert.equal(confirm.isError, true);
  assert.equal(confirm.confirmation.state, 'unknown');
  assert.equal(confirm.error.outcome, 'unknown');
  assert.equal(calls, 2);
});

for (const udid of ['phone-a', undefined]) {
  test(`stdio unverified send pauses ${udid || 'every phone'} until an explicit resume, also after a restart`, async (t) => {
    // Real case: an agent retries over MCP after the approved send ended without delivery evidence.
    const stateDir = mkdtempSync(join(tmpdir(), 'ifa-mcp-unverified-'));
    const ifa = heldRunner(stateDir);
    const confirmToken = 'throwaway-confirm';
    let server;
    const start = () => {
      const child = spawnMcpServer(stateDir, ifa.bin, { APP_API_CONFIRM_TOKEN: confirmToken });
      server = { child, exited: waitForExit(child), out: collect(child.stdout), err: collect(child.stderr) };
    };
    const stop = async () => {
      server.child.stdin.end();
      assert.equal(await server.exited, 0, server.err.text);
    };
    t.after(async () => {
      ifa.release();
      server.child.kill('SIGKILL');
      await server.exited;
      rmSync(stateDir, { recursive: true, force: true });
    });
    let nextId = 0;
    const call = async (name, args) => {
      const id = ++nextId;
      const { child, out, err } = server;
      child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', id, method: 'tools/call', params: { name, arguments: args } })}\n`);
      const reply = () => out.text.split('\n').slice(0, -1).map((line) => JSON.parse(line)).find((r) => r.id === id);
      await waitFor(reply, `${name} reply (stderr: ${err.text})`);
      return JSON.parse(reply().result.content[0].text);
    };
    const scroll = (phone) => call('som_scroll', { udid: phone, observe_after: false });
    const letter = { udid, room: 'Room A', message: 'hello' };

    start();
    ifa.release();
    const { confirmation } = await call('kakao_send_prepare', { ...letter, stage: 'preview_only' });
    const sent = await call('kakao_send_confirm', {
      confirmation_id: confirmation.confirmationId, approve: true, confirm_token: confirmToken,
      expected_room: letter.room, expected_message: letter.message,
    });
    assert.equal(sent.confirmation.state, 'unknown');
    assert.equal(sent.outcomeUnknown, true);
    assert.equal((await call('kakao_send_prepare', letter)).error?.code, 'paused_for_human');
    assert.equal(ifa.calls().length, 1);
    assert.equal((await scroll('phone-b')).error?.code, udid ? undefined : 'paused_for_human');
    const before = ifa.calls().length;
    assert.equal(before, udid ? 2 : 1);

    await stop();
    start();
    assert.equal((await scroll(udid)).error?.code, 'paused_for_human');
    assert.equal(ifa.calls().length, before);
    await call('device_resume', { udid });
    assert.equal((await scroll(udid)).state, 'succeeded');
    assert.equal(ifa.calls().length, before + 1);
    await stop();
  });
}
