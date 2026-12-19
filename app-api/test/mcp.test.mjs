import test from 'node:test';
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { createAppApiMcpHandler, MCP_TOOLS } from '../lib/mcp.mjs';

const __dirname = dirname(fileURLToPath(import.meta.url));
const MCP_SERVER_BIN = resolve(__dirname, '..', 'mcp-server.mjs');
const FLEET_MODULE_URL = pathToFileURL(resolve(__dirname, '..', 'lib', 'fleet.mjs')).href;

function spawnMcpServer(stateDir) {
  return spawn(process.execPath, [MCP_SERVER_BIN], {
    env: { ...process.env, IFA_FLEET_STATE_DIR: stateDir },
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

test('MCP handler exposes all 25 tools, returns inline PNG on som_observe/som_tap, and enforces KakaoTalk confirm gate', async () => {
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
  const mcp = createAppApiMcpHandler({ runner, allowWireframeFallback: true, settleMs: 0, confirmToken: null });

  const init = await mcp.handleMessage({ jsonrpc: '2.0', id: 1, method: 'initialize', params: { protocolVersion: '2025-06-18' } });
  assert.equal(init.result.serverInfo.name, 'ifa-app-api');

  const list = await mcp.handleMessage({ jsonrpc: '2.0', id: 2, method: 'tools/list' });
  assert.equal(list.result.tools.length, MCP_TOOLS.length);
  assert.equal(list.result.tools.length, 25);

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
  const gatedMcp = createAppApiMcpHandler({ runner, confirmToken: 'human-secret-42' });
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
    assert.equal(lines[1].result.tools.length, 25);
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

test('MCP kakao_send_confirm leaves the confirmation in state unknown when kakao-send-confirm outcome is unknown', async () => {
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
  const mcp = createAppApiMcpHandler({ runner, confirmToken: 'human-secret-42' });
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
  assert.equal(JSON.parse(confirm.result.content[0].text).confirmation.state, 'unknown');
  assert.equal(mcp.confirmations.get(cfmId).state, 'unknown');
});
