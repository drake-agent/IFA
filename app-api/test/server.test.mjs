import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createAppApiServer } from '../lib/http.mjs';
import { heldRunner } from './held-runner.mjs';

const TEST_TOKEN = 'test-api-token';
const TEST_CONFIRM_TOKEN = 'test-confirm-token';

function tempState(t) {
  const stateDir = mkdtempSync(join(tmpdir(), 'ifa-server-'));
  t.after(() => rmSync(stateDir, { recursive: true, force: true }));
  return stateDir;
}

async function startTestServer(options = {}) {
  const ownStateDir = options.fleetOptions?.stateDir ? null : mkdtempSync(join(tmpdir(), 'ifa-server-'));
  const fleetOptions = ownStateDir ? { stateDir: ownStateDir, ...options.fleetOptions } : options.fleetOptions;
  const ctx = createAppApiServer({
    apiToken: TEST_TOKEN,
    confirmToken: TEST_CONFIRM_TOKEN,
    aiFallback: null,
    ...options,
    fleetOptions,
  });
  await new Promise((resolve) => ctx.server.listen(0, '127.0.0.1', resolve));
  const { port } = ctx.server.address();
  const baseUrl = `http://127.0.0.1:${port}`;
  return {
    ...ctx,
    baseUrl,
    close: () => new Promise((resolve) => ctx.server.close(() => {
      ctx.fleet.close();
      if (ownStateDir) rmSync(ownStateDir, { recursive: true, force: true });
      resolve();
    })),
  };
}

async function postJson(url, body, headers = {}) {
  const res = await fetch(url, {
    method: 'POST',
    headers: { 'content-type': 'application/json', authorization: `Bearer ${TEST_TOKEN}`, ...headers },
    body: JSON.stringify(body),
  });
  return { status: res.status, body: await res.json() };
}

test('UDID path traversal is rejected with 400 and script guarded_action maps to 409 needs_user_control', async () => {
  let runnerCalls = 0;
  const runner = {
    async runRecipe() {
      runnerCalls += 1;
      // Real IFA script failure shape: error.code="script_failed", reason.code="guarded_action".
      return {
        ok: false,
        outcome: 'not_sent',
        error: { code: 'script_failed', message: '`tap` failed: ifa does not press this: money action `구매`' },
        reason: { code: 'guarded_action', message: 'ifa does not press this: money action `구매`' },
      };
    },
  };

  const srv = await startTestServer({ runner });
  try {
    const badUdid = await postJson(`${srv.baseUrl}/v1/apps/coupang/search`, {
      query: '생수',
      udid: '../../etc/evil',
    });
    assert.equal(badUdid.status, 400);
    assert.equal(badUdid.body.error.code, 'invalid_request');
    assert.equal(runnerCalls, 0);

    const guarded = await postJson(`${srv.baseUrl}/v1/apps/coupang/search`, { query: '생수' });
    assert.equal(guarded.status, 409);
    assert.equal(guarded.body.state, 'needs_user_control');
    assert.equal(guarded.body.error.code, 'guarded_action');
  } finally {
    await srv.close();
  }
});

test('KakaoTalk 2-step send enforces separate confirm token, explicit approval, locked app, and idempotent cancel', async () => {
  const ran = [];
  const runner = {
    async runRecipe(recipe, args) {
      ran.push({ recipe, args });
      if (recipe === 'kakao-send-prepare') {
        return {
          ok: true,
          outcome: 'done',
          outputs: {
            prepared: true,
            sent: false,
            stage: args.stage,
            wroteDraft: args.stage === 'draft',
            typedValue: args.stage === 'draft' ? args.message : null,
            sendUiOpened: args.stage === 'draft',
            room: args.room,
            verifiedHeader: args.room,
            message: args.message,
            recentMessages: ['집에 도착했어?'],
          },
        };
      }
      if (recipe === 'kakao-send-confirm') {
        assert.equal(args.confirmed, true);
        return {
          ok: true,
          outcome: 'done',
          outputs: { sent: true, room: args.room, message: args.message, sendButtonLabel: '보내기' },
        };
      }
      if (recipe === 'kakao-send-cancel') {
        return { ok: true, outcome: 'done', outputs: { cancelled: true, sent: false, cleared: true } };
      }
      throw new Error(`Unexpected recipe ${recipe}`);
    },
  };

  const srv = await startTestServer({
    runner,
    apiToken: 'agent-read-token',
    confirmToken: 'human-confirm-secret',
  });
  const agentAuth = { authorization: 'Bearer agent-read-token' };
  const humanAuth = { authorization: 'Bearer agent-read-token', 'x-confirm-token': 'human-confirm-secret' };

  try {
    // Step 1: Prepare with agent token -> 202 needs_confirmation, never sends.
    const step1 = await postJson(`${srv.baseUrl}/v1/apps/kakao/send`, { room: '엄마', message: '도착했어요' }, agentAuth);
    assert.equal(step1.status, 202);
    assert.equal(step1.body.state, 'needs_confirmation');
    assert.equal(step1.body.answer.preview.sendUiOpened, false);
    const { confirmationId } = step1.body.confirmation;

    // Agent holding ONLY apiToken cannot self-approve (403 confirm_token_required).
    const selfApprove = await postJson(
      `${srv.baseUrl}/v1/apps/kakao/confirmations/${confirmationId}/confirm`,
      { approve: true, expectedRoom: '엄마', expectedMessage: '도착했어요' },
      agentAuth,
    );
    assert.equal(selfApprove.status, 403);
    assert.equal(selfApprove.body.error.code, 'confirm_token_required');

    // Empty body rejected even with human confirm token.
    const emptyBody = await postJson(
      `${srv.baseUrl}/v1/apps/kakao/confirmations/${confirmationId}/confirm`,
      {},
      humanAuth,
    );
    assert.equal(emptyBody.status, 400);

    // Overriding `app` during confirm is rejected.
    const appOverride = await postJson(
      `${srv.baseUrl}/v1/apps/kakao/confirmations/${confirmationId}/confirm`,
      { approve: true, expectedRoom: '엄마', expectedMessage: '도착했어요', app: 'com.other.app' },
      humanAuth,
    );
    assert.equal(appOverride.status, 400);

    // Explicit human confirmation succeeds.
    const step2 = await postJson(
      `${srv.baseUrl}/v1/apps/kakao/confirmations/${confirmationId}/confirm`,
      { approve: true, expectedRoom: '엄마', expectedMessage: '도착했어요' },
      humanAuth,
    );
    assert.equal(step2.status, 200);
    assert.equal(step2.body.answer.sent, true);
    assert.equal(step2.body.confirmation.state, 'sent');

    // Replay blocked with 409.
    const replay = await postJson(
      `${srv.baseUrl}/v1/apps/kakao/confirmations/${confirmationId}/confirm`,
      { approve: true, expectedRoom: '엄마', expectedMessage: '도착했어요' },
      humanAuth,
    );
    assert.equal(replay.status, 409);

    // Draft cancel clears once, and duplicate cancel does NOT re-run kakao-send-cancel.
    const drafted = await postJson(
      `${srv.baseUrl}/v1/apps/kakao/send`,
      { room: '엄마', message: '취소될 글', stage: 'draft' },
      agentAuth,
    );
    const cid = drafted.body.confirmation.confirmationId;
    const beforeCancelCount = ran.length;
    const c1 = await postJson(`${srv.baseUrl}/v1/apps/kakao/confirmations/${cid}/cancel`, {}, agentAuth);
    assert.equal(c1.status, 200);
    assert.equal(ran.length, beforeCancelCount + 1);
    assert.equal(ran.at(-1).args.room, '엄마');
    assert.equal(ran.at(-1).args.message, '취소될 글');

    const c2 = await postJson(`${srv.baseUrl}/v1/apps/kakao/confirmations/${cid}/cancel`, {}, agentAuth);
    assert.equal(c2.status, 200);
    assert.equal(ran.length, beforeCancelCount + 1);
  } finally {
    await srv.close();
  }
});

test('HTTP preserves uncertain input and the pause across restart without AI fallback', async (t) => {
  let calls = 0;
  let observations = 0;
  const options = {
    fleetOptions: { stateDir: tempState(t) },
    runner: { async runRecipe() {
      if (++calls > 1) return { ok: true, outputs: {} };
      return {
        ok: false, exitCode: 2, outcome: 'unknown', failed_call: { cmd: 'type' },
        error: { code: 'script_failed', message: 'Typing failed' },
      };
    } },
    aiFallback: async () => { observations++; return { ok: true, answer: {} }; },
  };
  let srv = await startTestServer(options);
  t.after(() => srv.close());
  const search = () => postJson(srv.baseUrl + '/v1/apps/coupang/search', { query: 'soap', udid: 'phone-a' });
  const result = await search();
  assert.equal(result.status, 502);
  assert.equal(result.body.error.outcome, 'unknown');
  assert.equal(result.body.path, 'recipe');
  assert.equal(observations, 0);
  assert.equal((await search()).body.error.code, 'paused_for_human');
  await srv.close();
  srv = await startTestServer(options);
  assert.equal((await search()).body.error.code, 'paused_for_human');
  assert.equal(calls, 1);
  await postJson(srv.baseUrl + '/v1/devices/phone-a/resume', {});
  assert.equal((await search()).status, 200);
  assert.equal(calls, 2);
});

test('HTTP distinguishes unknown input from launch and read-only scrolling', async (t) => {
  let failure;
  const srv = await startTestServer({
    fleetOptions: { stateDir: tempState(t) },
    runner: { async runRecipe() {
      return { ok: false, outcome: 'unknown', exitCode: 2, error: { code: 'script_failed' }, ...failure };
    } },
    aiFallback: async () => ({ ok: true, answer: {} }),
  });
  t.after(() => srv.close());
  for (const [path, fields, pause] of [
    ['coupang/search', { inputs_sent: 1, failed_call: { cmd: 'launch' } }, false],
    ['coupang/search', { inputs_sent: 1, failed_call: { cmd: 'launch', outcome: 'unknown' }, reason: { code: 'launch_not_verified' } }, true],
    ['coupang/search', { inputs_sent: 1 }, false],
    ['coupang/search', { inputs_sent: 1, failed_call: { cmd: 'tap', outcome: 'not_sent' } }, false],
    ['coupang/search', { inputs_sent: 4, failed_call: { cmd: 'scroll', outcome: 'unknown' } }, true],
    ['coupang/orders', { inputs_sent: 1, failed_call: { cmd: 'tap', outcome: 'not_sent' } }, false],
    ['toss/accounts', { inputs_sent: 1, failed_call: { cmd: 'scroll', outcome: 'not_sent' } }, false],
    ['toss/accounts', { inputs_sent: 3, failed_call: { cmd: 'scroll' } }, true],
    ['coupang/search', {}, true],
    ['coupang/product-details', { inputs_sent: 3 }, true],
    ['coupang/search', { failed_call: { cmd: 'key' } }, true],
    ['kakao/read', { failed_call: { cmd: 'tap' } }, true],
  ]) {
    failure = fields;
    const result = await postJson(srv.baseUrl + '/v1/apps/' + path, { query: 'soap', room: 'Room A' });
    assert.equal(result.body.path, pause ? 'recipe' : 'ai');
    assert.equal(srv.pauseController.status().paused, pause);
    if (pause) {
      assert.equal(srv.pauseController.snapshot().default.persistent, true);
      srv.pauseController.resume();
    }
  }
  failure = { inputs_sent: 1, failed_call: { cmd: 'tap', outcome: 'not_sent' }, error: { code: 'guarded_action' } };
  const guarded = await postJson(srv.baseUrl + '/v1/apps/toss/accounts', {});
  assert.equal(guarded.status, 409);
  assert.equal(srv.pauseController.status().paused, false);
});

test('read-only AI fallback recovers from real IFA outcome=unknown script_failed, and /ask blocks send/reply & bad schema', async () => {
  const runner = {
    async runRecipe() {
      // Realistic IFA script_failed after launch(): outcome is "unknown"!
      return {
        ok: false,
        outcome: 'unknown',
        error: { code: 'script_failed', message: '쿠팡 검색창을 찾을 수 없습니다' },
      };
    },
  };
  const aiFallback = async (payload) => {
    if (payload.action === 'search') {
      return { ok: true, answer: { results: [{ title: 'AI fallback item' }] } };
    }
    return { ok: true, answer: { title: 'USB-C 케이블', colors: ['Black'] } };
  };

  const srv = await startTestServer({ runner, aiFallback });
  try {
    const fb = await postJson(`${srv.baseUrl}/v1/apps/coupang/search`, { query: '케이블' });
    assert.equal(fb.status, 200);
    assert.equal(fb.body.path, 'ai');
    assert.equal(fb.body.answer.results[0].title, 'AI fallback item');

    // /ask blocks sneaky send/reply phrasings.
    for (const instr of ['엄마한테 답장 남겨줘', '엄마한테 보내 줘', 'reply to mom']) {
      const blocked = await postJson(`${srv.baseUrl}/v1/apps/kakao/ask`, { instruction: instr });
      assert.equal(blocked.status, 409, instr);
      assert.equal(blocked.body.state, 'needs_user_control', instr);
    }

    // Invalid enum schema rejected cleanly at 400 (not 500 during answer check).
    const badSchema = await postJson(`${srv.baseUrl}/v1/apps/coupang/ask`, {
      instruction: '색상 알려줘',
      answerShape: { type: 'string', enum: 'not-an-array' },
    });
    assert.equal(badSchema.status, 400);

    // Oversized body returns clean HTTP 413 instead of resetting the socket.
    const huge = await postJson(`${srv.baseUrl}/v1/apps/coupang/search`, { query: 'a'.repeat(70_000) });
    assert.equal(huge.status, 413);
  } finally {
    await srv.close();
  }
});

test('KakaoTalk /confirm leaves the confirmation in state unknown when kakao-send-confirm outcome is unknown', async (t) => {
  const runner = {
    async runRecipe(recipe, args) {
      if (recipe === 'kakao-send-prepare') {
        return { ok: true, outcome: 'done', outputs: { prepared: true, sent: false, room: args.room, message: args.message } };
      }
      if (recipe === 'kakao-send-confirm') {
        return { ok: false, outcome: 'unknown', error: { code: 'script_failed', message: '보내기 후 화면 확인 실패' } };
      }
      throw new Error(`Unexpected recipe ${recipe}`);
    },
  };
  const srv = await startTestServer({ runner, fleetOptions: { stateDir: tempState(t) } });
  const humanAuth = { 'x-confirm-token': TEST_CONFIRM_TOKEN };
  try {
    const prep = await postJson(`${srv.baseUrl}/v1/apps/kakao/send`, { room: '엄마', message: '도착했어요' });
    assert.equal(prep.status, 202);
    const { confirmationId } = prep.body.confirmation;

    const confirm = await postJson(
      `${srv.baseUrl}/v1/apps/kakao/confirmations/${confirmationId}/confirm`,
      { approve: true, expectedRoom: '엄마', expectedMessage: '도착했어요' },
      humanAuth,
    );
    assert.equal(confirm.status, 502);
    assert.equal(confirm.body.error.outcome, 'unknown');
    assert.equal(confirm.body.confirmation.state, 'unknown');
    assert.equal(srv.confirmations.get(confirmationId).state, 'unknown');
  } finally {
    await srv.close();
  }
});

test('HTTP rejection defers cleanup while paused and /cancel shares its terminal result', async () => {
  let runs = 0;
  const srv = await startTestServer({
    runner: {
      async runRecipe(recipe, args) {
        runs++;
        assert.equal(recipe, 'kakao-send-cancel');
        assert.equal(args.message, 'hello\n');
        return { ok: true, outputs: { cleared: false, outcome: 'unknown' } };
      },
    },
  });
  try {
    const draft = srv.confirmations.createPending({
      room: 'Room A', message: 'hello\n', stage: 'draft', preview: { wroteDraft: true },
    });
    const base = srv.baseUrl + '/v1/apps/kakao/confirmations/' + draft.confirmationId;
    srv.pauseController.pause();
    const reject = await postJson(base + '/confirm', { approve: false }, { 'x-confirm-token': TEST_CONFIRM_TOKEN });
    assert.equal(reject.status, 409);
    assert.equal(reject.body.confirmation.state, 'cancelled');
    assert.equal(reject.body.confirmation.cleanupStatus, 'pending');
    assert.equal(reject.body.clearResult.error.code, 'paused_for_human');
    srv.pauseController.resume();
    assert.equal(runs, 0);
    for (let attempt = 0; attempt < 2; attempt++) {
      const cleanup = await postJson(base + '/cancel', {});
      assert.equal(cleanup.status, 502);
      assert.equal(cleanup.body.confirmation.cleanupStatus, 'unknown');
      assert.equal(cleanup.body.clearResult.error.outcome, 'unknown');
      assert.equal(cleanup.body.clearResult.answer.cleared, false);
    }
    assert.equal(runs, 1);
  } finally {
    await srv.close();
  }
});

for (const udid of ['phone-a', undefined]) {
  test(`HTTP unverified send pauses ${udid || 'every phone'} for waiting, later and post-restart input`, async (t) => {
    // Real case: the owner approves a send whose recipe ends without delivery evidence while an agent keeps sending input.
    const stateDir = mkdtempSync(join(tmpdir(), 'ifa-server-'));
    const previous = process.env.IFA_FLEET_STATE_DIR;
    process.env.IFA_FLEET_STATE_DIR = stateDir; // The fake ifa keeps its log and gate there.
    const ifa = heldRunner(stateDir);
    const options = { ifa: { bin: ifa.bin }, fleetOptions: { stateDir, enforceProcessLock: true } };
    let srv = await startTestServer(options);
    t.after(async () => {
      ifa.release();
      await srv.close();
      if (previous === undefined) delete process.env.IFA_FLEET_STATE_DIR;
      else process.env.IFA_FLEET_STATE_DIR = previous;
      rmSync(stateDir, { recursive: true, force: true });
    });
    const post = (path, body) => postJson(srv.baseUrl + path, body, { 'x-confirm-token': TEST_CONFIRM_TOKEN });
    const scroll = (phone, extra) => post('/v1/som/scroll', { udid: phone, observeAfter: false, ...extra });
    const letter = { udid, room: 'Room A', message: 'hello' };

    const { body: { confirmation } } = await post('/v1/apps/kakao/send', { ...letter, stage: 'preview_only' });
    const sending = post(`/v1/apps/kakao/confirmations/${confirmation.confirmationId}/confirm`, {
      approve: true, expectedRoom: letter.room, expectedMessage: letter.message,
    });
    await ifa.waitForStart();
    const waiting = await scroll(udid, { waitMs: 0 });
    assert.equal(waiting.body.state, 'queued');
    ifa.release();

    const sent = await sending;
    assert.equal(sent.body.confirmation.state, 'unknown');
    assert.equal(sent.body.error.outcome, 'unknown');
    assert.equal((await post('/v1/apps/kakao/send', letter)).body.error?.code, 'paused_for_human');
    assert.equal(srv.queue.getCall(waiting.body.callId).error?.code, 'paused_for_human');
    assert.equal(ifa.calls().length, 1);

    const other = await scroll('phone-b');
    assert.equal(other.body.error?.code, udid ? undefined : 'paused_for_human');
    const before = ifa.calls().length;
    assert.equal(before, udid ? 2 : 1);

    await srv.close();
    srv = await startTestServer(options);
    assert.equal((await scroll(udid)).body.error?.code, 'paused_for_human');
    assert.equal(ifa.calls().length, before);
    assert.equal((await post(`/v1/devices/${udid || 'default'}/resume`, {})).body.wasPaused, true);
    assert.equal((await scroll(udid)).body.state, 'succeeded');
    assert.equal(ifa.calls().length, before + 1);
  });
}

test('HTTP input continues after a not_sent send, a not_sent typing run and a verified send', async (t) => {
  // Real case: ifa cannot reach the phone and says nothing was sent, then the owner simply tries again.
  const failure = { ok: false, outcome: 'not_sent', error: { code: 'no_device', message: 'phone not connected' } };
  let sendResult = failure;
  let scrolls = 0;
  const srv = await startTestServer({
    fleetOptions: { stateDir: tempState(t) },
    runner: {
      runRecipe: async () => sendResult,
      typeText: async () => failure,
      scroll: async () => { scrolls++; return { ok: true, outcome: 'done' }; },
    },
  });
  t.after(() => srv.close());
  const udid = 'phone-a';
  const post = (path, body) => postJson(srv.baseUrl + path, body, { 'x-confirm-token': TEST_CONFIRM_TOKEN });
  const send = async () => {
    const { body } = await post('/v1/apps/kakao/send', { udid, room: 'Room A', message: 'hello', stage: 'preview_only' });
    const approval = { approve: true, expectedRoom: 'Room A', expectedMessage: 'hello' };
    return (await post(`/v1/apps/kakao/confirmations/${body.confirmation.confirmationId}/confirm`, approval)).body;
  };
  const inputRuns = async () => {
    const before = scrolls;
    assert.equal(srv.pauseController.activePause(udid), null);
    assert.equal((await post('/v1/som/scroll', { udid, observeAfter: false })).body.state, 'succeeded');
    assert.equal(scrolls, before + 1);
  };

  assert.equal((await send()).confirmation.state, 'failed');
  await inputRuns();
  assert.equal((await post('/v1/som/type', { udid, text: 'hello' })).body.error.outcome, 'not_sent');
  await inputRuns();
  sendResult = { ok: true, outcome: 'done', outputs: { sent: true } };
  assert.equal((await send()).confirmation.state, 'sent');
  await inputRuns();
});
