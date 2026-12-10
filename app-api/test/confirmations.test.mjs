import test from 'node:test';
import assert from 'node:assert/strict';
import { ConfirmationStore } from '../lib/confirmations.mjs';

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
