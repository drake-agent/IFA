import assert from 'node:assert/strict';
import { test } from 'node:test';
import vm from 'node:vm';
import { mkdtempSync, readFileSync, readdirSync, rmSync, statSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { collectCards, privateStore, run } from '../naverpay.mjs';

const source = readFileSync(new URL('../recipes/naverpay-spending.js', import.meta.url), 'utf8');
const name = 'Test card';
const el = (role, label, y, x = 40) => ({ role, label, frame: { x, y, w: 32, h: 16 } });
const assets = [el('header', '자산홈', 82), el('tab', '소비', 132)];
const spending = [...assets, el('button', 'Covered 55원 상세로 이동', 123),
  el('header', '소비', 180), el('link', '카드 212원', 250), el('text', name, 305),
  el('button', name + ' 212원 상세로 이동', 300), el('link', '결제예정', 400)];
const nav = el('button', '뒤로가기', 830);
function row(y, { date = '01.03', time = '09:52', amount = '106원', status = '일시불' } = {}) {
  return [['거래일자', date, 20, y + 3], ['거래처', 'Example store', 70, y],
    ['승인시간', time, 70, y + 24], ['이용금액', amount, 252, y], ['할부개월', status, 330, y + 24]]
    .flatMap(([k, v, x, top]) => v ? [el('link', k, top, x), el('link', v, top + 1, x + 1)] : []);
}
function detail(month, rows, total = '212 원') {
  return [el('button', month + '월 사용금액', 140), el('button', '이전 월 조회', 140),
    el('link', name, 200), el('text', total, 230), el('text', '9999********456', 260),
    el('switch', '해외', 300), ...rows, nav];
}
function phone(pages, args = {}, { start = 'notice', jump = false, slow = false } = {}) {
  let state = start;
  let index = 0;
  let auth = 0;
  let m = 1;
  const calls = [];
  let elapsed = 0;
  const screen = () => {
    if (state === 'auth' && ++auth === 3) state = 'assets';
    const elements = {
      notice: [el('button', '창닫기', 82, 318), el('button', '확인', 410)],
      home: [el('header', '내 자산', 320), el('link', '전체보기', 320, 299), el('text', '전체보기', 320, 299)],
      auth: [el('header', '비밀번호 입력', 120), el('button', 'Face ID', 360)],
      assets, spending, card: pages[m]?.[index],
      slow: [el('header', '요청이 많습니다. 잠시 후 다시 시도', 120)],
    }[state];
    return { apps: [{ pid: 42 }], elements, screen: { height: 900, width: 400 } };
  };
  const sandbox = {
    args, read: screen, log() {}, sleep() {},
    Date: class extends Date { static now() { return Date.parse('2027-01-05T01:01:01Z') + elapsed; } },
    launch(app) { assert.equal(app, 'com.naverfin.payapp'); return { pid: 42 }; },
    screenSize: r => r.screen, centerOf: e => ({ x: e.frame.x + 16, y: e.frame.y + 8 }),
    tap({ role, label }) {
      calls.push([role, label]);
      assert.ok(screen().elements.some(e => e.role === role && e.label === label));
      if (label === '창닫기') state = 'home';
      else if (label === '전체보기') state = 'auth';
      else if (role === 'tab' && label === '소비') state = 'spending';
      else if (label === name + ' 212원 상세로 이동') state = 'card';
      else if (label === '뒤로가기') state = 'spending';
      else if (label === '이전 월 조회') { m = jump ? 11 : 12; index = 0; }
      else assert.fail('unapproved target');
      return {};
    },
    swipe({ from, to, drag }) {
      assert.equal(from[0], to[0]);
      assert.ok(drag && from[1] > to[1]);
      if (slow) elapsed += 185000;
      if (index < pages[m].length - 1) index++;
      return { verified: true };
    },
  };
  const result = vm.runInNewContext('(function(args){"use strict";\n' + source + '\n})(args)', sandbox);
  return { result: JSON.parse(JSON.stringify(result)), calls };
}
test('notice, duplicate web text, manual authentication and the sticky assets bar', () => {
  const { result, calls } = phone({ 1: [detail(1, [...row(380), ...row(460)])] });
  assert.deepEqual(calls, [['button', '창닫기'], ['link', '전체보기'], ['tab', '소비'],
    ['button', name + ' 212원 상세로 이동'], ['button', '뒤로가기']]);
  assert.equal(result.prompts, 1);
  assert.equal(result.cards[0].count, 2);
  assert.equal(result.cards[0].complete, true);
  assert.equal(result.cards[0].last4, null);
  assert.equal(result.cards[0].sumKRW, 212);
  assert.equal(result.cards[0].matchesKRW, true);
});
test('a repeated day, equal purchases, overlapped scroll, foreign currency and a visible suffix', () => {
  const first = detail(1, [...row(450), ...row(540)]);
  first[4].label = '8888********1234';
  const next = detail(1, [...row(180), ...row(270), ...row(380, { amount: '1,234 VND', status: '할부 3개월' })]);
  const { result } = phone({ 1: [first, next] });
  const c = result.cards[0];
  assert.equal(c.last4, '1234');
  assert.equal(c.count, 3);
  assert.equal(c.complete, true);
  assert.deepEqual(c.transactions.map(t => [t.currency, t.amount]), [['KRW', 106], ['KRW', 106], ['VND', 1234]]);
  assert.equal(c.transactions[1].date, '2027-01-03');
  assert.equal(c.transactions[1].time, '09:52');
  assert.equal(c.transactions[1].installment, '일시불');
  assert.equal(c.transactions[2].installment, '할부 3개월');
});
test('only a verified January to December step rolls the year back; a jump is unavailable', () => {
  const pages = { 1: [detail(1, [...row(410), ...row(520)])],
    12: [detail(12, row(420, { date: '12.09' }), '106 원')], 11: [detail(11, [])] };
  const { result } = phone(pages, { months: 2 });
  assert.deepEqual(result.cards.map(c => c.month), ['2026-12', '2027-01']);
  assert.equal(result.cards[0].transactions[0].date, '2026-12-09');
  const jumped = phone(pages, { from: '2026-11', to: '2026-12' }, { jump: true });
  assert.deepEqual(jumped.result.coverage.map(c => c.status), ['not_available', 'not_available']);
  assert.equal(jumped.calls.filter(([, label]) => label === '이전 월 조회').length, 1);
  assert.throws(() => phone({ 1: pages[12] }), /month not verified/);
});
test('a short list, unknown date and explicit empty list stay distinct', () => {
  const read = p => phone({ 1: [p] }).result.cards[0];
  const short = read(detail(1, row(420)));
  assert.equal(short.status, 'partial');
  assert.equal(short.matchesKRW, false);
  assert.equal(short.totalKRW, 212);
  assert.equal(short.sumKRW, 106);
  const missing = read(detail(1, [...row(420), ...row(520, { date: null })]));
  assert.equal(missing.transactions[1].date, null);
  assert.equal(missing.complete, false);
  assert.equal(read(detail(1, [el('text', '이용내역이 없습니다', 480)], '0원')).status, 'empty');
  assert.equal(read(detail(1, [], '0원')).status, 'partial');
});
test('cancelled rows and refunds stay separate, and rate limits stop input', () => {
  const { result } = phone({ 1: [detail(1, [...row(370), ...row(460, { status: '취소' }),
    ...row(550, { status: '환불' })], '0원')] });
  assert.deepEqual(result.cards[0].transactions.map(t => t.kind), ['purchase', 'cancelled', 'refund']);
  assert.equal(result.cards[0].sumKRW, 0);
  assert.throws(() => phone({}, {}, { start: 'slow' }), /requested a pause/);
});
test('atomic private checkpoints survive interruption and skip only finished past months', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'ifa-test-'));
  try {
    const store = privateStore(dir);
    const calls = [];
    let fail = true;
    const execute = async args => {
      if (args.inventory) return { names: [name] };
      calls.push(args.from);
      if (fail && calls.length === 2) throw Error('interrupted');
      return { cards: [{ name, month: args.from, status: 'complete', complete: true }] };
    };
    const options = { from: '2021-01', to: '2021-02', store, execute, report() {} };
    await assert.rejects(collectCards(options), /interrupted/);
    fail = false;
    const all = await collectCards(options);
    assert.deepEqual(calls, ['2021-02', '2021-01', '2021-01']);
    assert.deepEqual(all.map(c => c.month), ['2021-01', '2021-02']);
    assert.equal(statSync(dir).mode & 0o777, 0o700);
    for (const f of readdirSync(dir)) assert.equal(statSync(join(dir, f)).mode & 0o777, 0o600);
  } finally {
    rmSync(dir, { recursive: true });
  }
});

test('a lock or password mid-month waits with reads only and reopens the same month from a known start', async () => {
  const calls = [];
  let scripts = 0;
  let reads = 0;
  const options = { piece: name, from: '2022-04', to: '2022-04', cursor: '2022-05' };
  const result = await run(options, ([op], script) => {
    calls.push(op);
    if (op === 'ready') return calls.length === 3 ? { ready: false, failing: ['unlocked'] } : { ready: true };
    if (op === 'read') return { ok: true, elements: ++reads === 1 ? [el('header', '비밀번호 입력', 90)] : assets };
    assert.equal(op, 'script');
    if (++scripts === 1) return { ok: true, outputs: { needsOwner: true } };
    assert.ok(script.includes('"from":"2022-04"'));
    assert.ok(!script.includes('"cursor":'));
    return { ok: true, outputs: { prompts: 0 } };
  }, async () => {});
  assert.equal(result.prompts, 1);
  assert.deepEqual(calls, ['ready', 'script', 'ready', 'ready', 'read', 'ready', 'read', 'script']);
});

test('unknown outcomes are never retried', async () => {
  const calls = [];
  await assert.rejects(run({}, ([op]) => {
    calls.push(op);
    return op === 'ready' ? { ready: true } : { ok: false, outcome: 'unknown' };
  }), /Unknown outcome/);
  assert.deepEqual(calls, ['ready', 'script']);
});

test('long lists resume only from the same visible rows, without counting the overlap twice', () => {
  const options = { checkpoint: true, piece: name };
  const a = detail(1, row(610));
  const b = detail(1, [...row(260), ...row(360, { time: '09:51' })]);
  const { resume } = phone({ 1: [a, b] }, options, { start: 'spending', slow: true }).result;
  assert.equal(resume.transactions.length, 2);
  const { result } = phone({ 1: [b] }, { ...options, resume }, { start: 'card' });
  assert.equal(result.cards[0].count, 2);
  assert.equal(result.cards[0].complete, true);
  assert.throws(() => phone({ 1: [a] }, { ...options, resume }, { start: 'card' }), /changed between reads/);
});
