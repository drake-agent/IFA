import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createIfaRunner } from '../lib/ifa-runner.mjs';
import { CallQueue } from '../lib/queue.mjs';
import { PauseController } from '../lib/pause.mjs';
import { ConfirmationStore, TRANSITIONS, confirmAndSend, runKakaoAction } from '../lib/confirmations.mjs';

test('confirmation store enforces explicit approve, exact match, single-use, queue-time expiry, and safe cancel', () => {
  let now = 1_700_000_000_000;
  const store = new ConfirmationStore({ defaultTtlMs: 60_000, now: () => now });

  const c1 = store.createPending({ room: '엄마', message: '도착했어요', stage: 'verify' });
  assert.equal(c1.state, 'pending');
  assert.match(c1.confirmationId, /^cfm_/);

  // Empty/missing approve rejected without consuming token.
  assert.equal(store.claimForConfirm(c1.confirmationId, {}).status, 400);
  assert.equal(store.claimForConfirm(c1.confirmationId, { approve: true, expectedRoom: '다른방', expectedMessage: '도착했어요' }).status, 400);
  assert.equal(store.get(c1.confirmationId).state, 'pending');

  // Claim succeeds atomically once with explicit approve + exact room & message.
  const claimed = store.claimForConfirm(c1.confirmationId, {
    approve: true,
    expectedRoom: '엄마',
    expectedMessage: '도착했어요',
  });
  assert.equal(claimed.ok, true);
  assert.equal(claimed.item.state, 'confirming');
  assert.equal(store.checkValidBeforeSend(c1.confirmationId).ok, true);

  // Second concurrent claim is rejected (prevents double-send).
  assert.equal(
    store.claimForConfirm(c1.confirmationId, { approve: true, expectedRoom: '엄마', expectedMessage: '도착했어요' }).status,
    409,
  );

  // Cannot cancel while confirming or after sent.
  assert.equal(store.cancel(c1.confirmationId).ok, false);
  const sent = store.markSent(c1.confirmationId, { sent: true });
  assert.equal(sent.state, 'sent');
  assert.equal(store.cancel(c1.confirmationId).ok, false);

  // Queue-time expiry check aborts execution if TTL lapsed after claim.
  const c2 = store.createPending({ room: '팀', message: '안녕', ttlMs: 15_000 });
  assert.equal(store.claimForConfirm(c2.confirmationId, { approve: true, expectedRoom: '팀', expectedMessage: '안녕' }).ok, true);
  now += 20_000;
  const preSend = store.checkValidBeforeSend(c2.confirmationId);
  assert.equal(preSend.ok, false);
  assert.equal(preSend.code, 'confirmation_expired');
  assert.equal(store.get(c2.confirmationId).state, 'expired');
  // Cannot overwrite expired with cancel.
  assert.equal(store.cancel(c2.confirmationId).status, 409);

  // Cancel works while pending, and second cancel is idempotent (alreadyCancelled=true).
  const c3 = store.createPending({ room: '친구', message: '취소 테스트' });
  const cancel1 = store.cancel(c3.confirmationId);
  assert.equal(cancel1.ok, true);
  assert.equal(cancel1.alreadyCancelled, false);
  const cancel2 = store.cancel(c3.confirmationId);
  assert.equal(cancel2.ok, true);
  assert.equal(cancel2.alreadyCancelled, true);
});

const STATES = ['pending', 'confirming', 'sent', 'unknown', 'failed', 'expired', 'cancelled'];
const EXPECTED_TRANSITIONS = {
  pending: ['confirming', 'expired', 'cancelled', 'failed'],
  confirming: ['sent', 'unknown', 'failed', 'expired'],
  sent: [],
  unknown: [],
  failed: [],
  expired: [],
  cancelled: [],
};

test('TRANSITIONS is the frozen confirmation state table', () => {
  assert.deepEqual(
    Object.fromEntries(Object.entries(TRANSITIONS).map(([from, tos]) => [from, [...tos]])),
    EXPECTED_TRANSITIONS,
  );
  assert.equal(Object.isFrozen(TRANSITIONS), true);
  for (const tos of Object.values(TRANSITIONS)) assert.equal(Object.isFrozen(tos), true);
});

test('_to allows exactly the table pairs and leaves the state alone on every other pair', () => {
  for (const from of STATES) {
    for (const to of STATES) {
      const store = new ConfirmationStore();
      const { confirmationId } = store.createPending({ room: '방', message: '글' });
      const item = store.items.get(confirmationId);
      item.state = from;
      if (EXPECTED_TRANSITIONS[from].includes(to)) {
        store._to(item, to);
        assert.equal(item.state, to, `${from} -> ${to} should be allowed`);
      } else {
        assert.throws(() => store._to(item, to), /confirmation state/, `${from} -> ${to} should throw`);
        assert.equal(item.state, from, `${from} -> ${to} must leave the state as it was`);
      }
    }
  }
});

/** Body of the `_to(item, next) { ... }` method in confirmations.mjs, braces balanced. */
function methodBody(src, signature) {
  const start = src.indexOf(signature);
  assert.notEqual(start, -1, `${signature} not found`);
  let depth = 0;
  for (let i = src.indexOf('{', start); i < src.length; i += 1) {
    if (src[i] === '{') depth += 1;
    if (src[i] === '}') depth -= 1;
    if (depth === 0) return { start, end: i + 1 };
  }
  throw new Error(`unbalanced braces after ${signature}`);
}

test('confirmations.mjs assigns `.state =` only inside _to', () => {
  const src = readFileSync(new URL('../lib/confirmations.mjs', import.meta.url), 'utf8');
  const body = methodBody(src, '_to(item, next) {');
  const writes = [...src.matchAll(/\.state\s*=(?!=)/g)].map((m) => m.index);
  assert.ok(writes.length >= 1, 'expected the state write inside _to');
  const outside = writes.filter((i) => i < body.start || i >= body.end);
  assert.deepEqual(outside, [], 'a `.state =` write outside _to');
});

test('HTTP and MCP confirm surfaces call confirmAndSend, never the store send steps', () => {
  for (const file of ['http.mjs', 'mcp.mjs']) {
    const src = readFileSync(new URL(`../lib/${file}`, import.meta.url), 'utf8');
    assert.doesNotMatch(src, /claimForConfirm|checkValidBeforeSend|markSent|markUnknown|markFailed/, file);
    assert.match(src, /confirmAndSend\(/, file);
  }
});

function harness({ paused = false, queueDelayMs = 0, sendResult }) {
  let now = 1_700_000_000_000;
  const store = new ConfirmationStore({ defaultTtlMs: 60_000, now: () => now });
  const { confirmationId } = store.createPending({ room: '엄마', message: '도착했어요' });
  const queue = {
    pauseController: new PauseController(),
    enqueue: async (_meta, worker) => {
      now += queueDelayMs;
      return worker();
    },
  };
  if (paused) queue.pauseController.pause();
  const sends = [];
  const send = async (pending) => {
    sends.push(pending);
    return sendResult;
  };
  const run = (approval = { approve: true, expectedRoom: '엄마', expectedMessage: '도착했어요' }) =>
    confirmAndSend({ store, queue, confirmationId, approval, send });
  return { store, confirmationId, run, sends };
}

test('confirmAndSend marks sent, unknown (top level or in error) and failed once per send result', async () => {
  const ok = harness({ sendResult: { state: 'succeeded', path: 'recipe', answer: { sent: true } } });
  const okRes = await ok.run();
  assert.equal(okRes.ok, true);
  assert.equal(okRes.call.confirmation.state, 'sent');
  assert.deepEqual(ok.store.get(ok.confirmationId).result, { sent: true });

  for (const sendResult of [
    { state: 'failed', path: 'recipe', outcome: 'unknown', error: { code: 'script_failed' } },
    { state: 'failed', path: 'recipe', error: { code: 'script_failed', outcome: 'unknown' } },
  ]) {
    const h = harness({ sendResult });
    const res = await h.run();
    assert.equal(res.call.confirmation.state, 'unknown');
    assert.equal(h.store.get(h.confirmationId).state, 'unknown');
    assert.equal('outcome' in res.call, false, 'outcome is read, not echoed at the top level');
  }

  const failed = harness({ sendResult: { state: 'failed', path: 'recipe', outcome: 'not_sent', error: { code: 'x' } } });
  assert.equal((await failed.run()).call.confirmation.state, 'failed');
});

for (const [scenario, script, expected] of [
  ['SIGKILL', 'kill -KILL $$', 'unknown'],
  ['SIGTERM', 'kill -TERM $$', 'unknown'],
  ['exit 2', 'exit 2', 'unknown'],
  ['panic', 'exit 101', 'unknown'],
  ['empty stdout', 'exit 0', 'unknown'],
  ['invalid stdout', 'echo invalid', 'unknown'],
  ['missing outcome on panic', `echo '{"ok":false}'; exit 101`, 'unknown'],
  ['explicit uncertainty', `echo '{"ok":false,"outcome":"unknown"}'; exit 1`, 'unknown'],
  ['clean failure', 'echo failed >&2; exit 1', 'not_sent'],
]) {
  test(`ifa confirm with ${scenario} reports ${expected} to the runner and store`, async (t) => {
    const dir = mkdtempSync(join(tmpdir(), 'ifa-confirm-'));
    t.after(() => rmSync(dir, { recursive: true, force: true }));
    const bin = join(dir, 'fake-ifa');
    writeFileSync(bin, `#!/bin/sh\n${script}\n`, { mode: 0o755 });
    const runner = createIfaRunner({ bin });
    const store = new ConfirmationStore();
    const { confirmationId } = store.createPending({ room: 'room-a', message: 'test' });
    let raw;
    const { call } = await confirmAndSend({
      store, queue: new CallQueue(), confirmationId,
      approval: { approve: true, expectedRoom: 'room-a', expectedMessage: 'test' },
      send: (pending) => runKakaoAction({
        runRecipe: async (...args) => (raw = await runner.runRecipe(...args)),
      }, 'confirm', pending),
    });
    assert.equal(raw.outcome, expected);
    assert.equal(call.error.outcome, expected);
    assert.equal(store.get(confirmationId).state, expected === 'unknown' ? 'unknown' : 'failed');
  });
}

test('confirmAndSend stops before sending on a bad claim, a pause or an expiry in the queue', async () => {
  const bad = harness({ sendResult: null });
  const rejected = await bad.run({ approve: true, expectedRoom: '다른방', expectedMessage: '도착했어요' });
  assert.equal(rejected.ok, false);
  assert.equal(rejected.claim.code, 'confirmation_mismatch');
  assert.equal(bad.store.get(bad.confirmationId).state, 'pending');

  const paused = harness({ paused: true, sendResult: null });
  const p = await paused.run();
  assert.equal(p.call.state, 'needs_user_control');
  assert.equal(p.call.error.code, 'paused_for_human');
  assert.equal(paused.store.get(paused.confirmationId).state, 'failed');

  const late = harness({ queueDelayMs: 120_000, sendResult: null });
  const l = await late.run();
  assert.equal(l.ok, true);
  assert.equal(l.call.state, 'failed');
  assert.equal(l.call.path, 'confirmation');
  assert.equal(l.call.error.code, 'confirmation_expired');
  assert.equal(l.call.confirmation.state, 'expired');

  for (const h of [bad, paused, late]) assert.equal(h.sends.length, 0);
});

test('approval during a pause never queues behind a held call, and a later pause still blocks execution', async () => {
  for (const initiallyPaused of [true, false]) {
    const store = new ConfirmationStore();
    const pause = new PauseController();
    const queue = new CallQueue({ pauseController: pause });
    const { confirmationId } = store.createPending({ room: 'Room A', message: 'hello' });
    const { promise, resolve } = Promise.withResolvers();
    const held = queue.runExclusive(null, () => promise);
    let sends = 0;
    if (initiallyPaused) pause.pause();
    const approval = { approve: true, expectedRoom: 'Room A', expectedMessage: 'hello' };
    const result = await confirmAndSend({
      store, queue, confirmationId, approval, waitMs: 0,
      send: async () => { sends++; return { state: 'succeeded', answer: { sent: true } }; },
    });
    const claimed = store.get(confirmationId);
    if (initiallyPaused) pause.resume();
    else pause.pause();
    resolve();
    await held;
    await queue.runExclusive(null, () => {});
    if (initiallyPaused) {
      assert.equal(result.call.state, 'needs_user_control');
      assert.equal(result.call.error.code, 'paused_for_human');
      assert.equal(claimed.state, 'failed');
      assert.equal(queue.listCalls().length, 0);
    } else {
      assert.equal(result.call.state, 'queued');
      assert.equal(queue.getCall(result.call.callId).error.code, 'paused_for_human');
    }
    assert.equal(store.get(confirmationId).state, 'failed');
    assert.equal(sends, 0);
  }
});

test('unverified send responses cannot become sent even if the script completed', async () => {
  for (const answer of [{}, { sent: false }, { sent: true, outcome: 'unknown' }, { sent: true, error: { outcome: 'unknown' } }]) {
    const h = harness({ sendResult: { state: 'succeeded', path: 'recipe', answer } });
    const { call } = await h.run();
    assert.equal(call.state, 'failed');
    assert.equal(call.error.outcome, 'unknown');
    assert.equal(call.confirmation.state, 'unknown');
    assert.equal((await h.run()).claim.code, 'confirmation_not_pending');
    assert.equal(h.sends.length, 1);
  }
});

test('every unverified send shape pauses the phone of the confirmation before its turn ends', async () => {
  // Real case: the confirm recipe reports unknown, finishes without evidence, or its runner throws.
  for (const recipe of [
    async () => ({ ok: false, outcome: 'unknown', error: { code: 'script_failed' } }),
    async () => ({ ok: true, outputs: {} }),
    async () => { throw new Error('runner crashed'); },
  ]) {
    for (const udid of ['phone-a', null]) {
      const store = new ConfirmationStore();
      const queue = new CallQueue();
      const { confirmationId } = store.createPending({ udid, room: 'Room A', message: 'hello' });
      const { call } = await confirmAndSend({
        store, queue, confirmationId,
        approval: { approve: true, expectedRoom: 'Room A', expectedMessage: 'hello' },
        send: (pending) => runKakaoAction({ runRecipe: recipe }, 'confirm', pending),
      });
      assert.equal(call.confirmation.state, 'unknown');
      const pause = queue.pauseController.status(udid);
      assert.equal(pause.paused, true);
      assert.match(pause.reason, /could not be verified.*Check the phone before resuming/);
      assert.equal(queue.pauseController.activePause('phone-b') === null, udid !== null);
    }
  }
});

test('a pause while cleanup is queued leaves a single explicit retry available after resume', async () => {
  const store = new ConfirmationStore();
  const pause = new PauseController();
  const queue = new CallQueue({ pauseController: pause });
  const { confirmationId } = store.createPending({
    stage: 'draft', room: 'Room A', message: 'hello', preview: { wroteDraft: true },
  });
  const { promise, resolve } = Promise.withResolvers();
  const held = queue.runExclusive(null, () => promise);
  let runs = 0;
  const runner = { async runRecipe() { runs++; return { ok: true, outputs: { cleared: true } }; } };
  const cancel = (waitMs) => store.cancelAndClear(confirmationId, { runner, queue, waitMs });
  const { call } = await cancel(0);
  pause.pause();
  resolve();
  await held;
  await queue.runExclusive(null, () => {});
  assert.equal(queue.getCall(call.callId).error.code, 'paused_for_human');
  assert.equal(store.get(confirmationId).cleanupStatus, 'pending');
  pause.resume();
  assert.equal(runs, 0);
  assert.equal((await cancel()).call.confirmation.cleanupStatus, 'cleared');
  assert.equal((await cancel()).call.confirmation.state, 'cancelled');
  assert.equal(runs, 1);
});

test('cleanup requires explicit authorship and respects an initial opt-out', async () => {
  for (const preview of [null, { wroteDraft: false }, { wroteDraft: true }]) {
    const store = new ConfirmationStore();
    const queue = new CallQueue();
    const { confirmationId } = store.createPending({ room: 'Room A', message: 'hello', stage: 'draft', preview });
    const options = { queue, clearInput: !preview?.wroteDraft };
    await store.cancelAndClear(confirmationId, options);
    const again = await store.cancelAndClear(confirmationId, { ...options, clearInput: true });
    assert.equal(again.call.confirmation.cleanupStatus, 'not_needed');
    assert.equal(queue.listCalls().length, 0);
  }
});
