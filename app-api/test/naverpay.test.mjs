import assert from 'node:assert/strict';
import { test } from 'node:test';
import vm from 'node:vm';
import { mkdtempSync, readFileSync, readdirSync, rmSync, statSync, utimesSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { bankMonths, collectBank, collectCards, listedCards, privateStore, run } from '../naverpay.mjs';

const source = readFileSync(new URL('../recipes/naverpay-spending.js', import.meta.url), 'utf8');
const name = 'Test card';
const inventory = { complete: true, expected: 1, members: [{ name, closed: false, type: 'credit' }] };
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
  const retained = phone({ 1: [detail(1, [...row(370, { status: '부분취소' }),
    ...row(460, { status: '결제취소' })], '106 원')] }).result.cards[0];
  assert.equal(retained.transactions[0].kind, 'purchase');
  assert.equal(retained.transactions[0].partialCancellation, true);
  assert.equal(retained.transactions[1].kind, 'cancelled');
  assert.equal(retained.complete, true);
  assert.throws(() => phone({}, {}, { start: 'slow' }), /requested a pause/);
});
test('atomic private checkpoints survive interruption and skip only finished past months', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'ifa-test-'));
  try {
    const store = privateStore(dir);
    const calls = [];
    let fail = true;
    const execute = async args => {
      if (args.inventory) return inventory;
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
    const saved = store.get('card-2021-01', name);
    assert.equal(saved.id, 'card-1');
    assert.equal(saved.closed, false);
    assert.equal(saved.last4, null);
    assert.equal(saved.cards[0].id, saved.id);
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

test('a silent accessibility service stops before another tree request or any input', async () => {
  const calls = [];
  await assert.rejects(run({}, ([op]) => {
    calls.push(op);
    return { ready: false, failing: ['accessibility'] };
  }, async () => {}), /Timed out reading accessibility/);
  assert.deepEqual(calls, ['ready']);
});

test('the full list keeps closed and repeated products and refuses a short or unreconciled preview', () => {
  const charge = (y, number, closed = false) => [el('image', 'Logo', y), el('text', 'Test card', y + 4),
    ...(closed ? [el('text', '해지', y + 21)] : []), el('text', number + '원', y + 4),
    el('link', '카드 사용내역 상세페이지로 이동', y + 23)];
  const read = (count, total) => {
    const pages = [
      [el('header', '내 자산', 190), el('button', '카드 상세로 이동', 621)],
      [el('header', '카드', 82), el('button', '월 사용금액', 130)],
      [el('header', '카드', 82), el('button', '월 사용금액 선택', 130), el('header', '1월', 190),
        el('header', total + ' 원', 220), el('text', '신용카드 ' + count, 380),
        ...charge(460, 120), ...charge(535, 0, true), nav],
      [...charge(200, 120), ...charge(275, 0, true), ...charge(350, 0, true), nav],
    ];
    let i = 0;
    const sandbox = { args: { inventory: true }, launch: () => ({ pid: 1 }),
      Date: class extends Date { static now() { return Date.parse('2027-01-04T00:00:00Z'); } },
      read: () => ({ apps: [{ pid: 1 }], elements: pages[i], screen: { height: 900, width: 400 } }),
      screenSize: r => r.screen, centerOf: e => ({ y: e.frame.y + 8 }),
      tap(e) { assert.equal(e.label, ['카드 상세로 이동', '월 사용금액'][i++]); return {}; },
      scroll() { i = Math.min(i + 1, 3); return { verified: true }; }, sleep() {},
    };
    return vm.runInNewContext('(function(args){"use strict";\n' + source + '\n})(args)', sandbox);
  };
  const list = read(3, 120);
  assert.equal(list.complete, true);
  assert.equal(list.members.filter(r => r.closed).length, 2);
  assert.equal(new Set(listedCards(list).map(r => r.key)).size, 3);
  assert.throws(() => listedCards(read(4, 120)), /Incomplete card list/);
  assert.throws(() => listedCards(read(3, 121)), /Incomplete card list/);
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

function viewGroup(args, group, detail) {
  let open = false;
  const sandbox = { args, launch: () => ({ pid: 1 }),
    Date: class extends Date { static now() { return Date.parse('2025-12-30T00:00:00Z'); } },
    read: () => ({ apps: [{ pid: 1 }], screen: { height: 900, width: 400 },
      elements: open ? [el('header', group, 85), ...detail, nav] :
        [el('header', '내 자산', 350), el('button', group + ' 상세로 이동', 575)] }),
    screenSize: r => r.screen, centerOf: e => ({ y: e.frame.y + 8 }),
    tap(e) { assert.equal(e.label, group + ' 상세로 이동'); open = true; return {}; },
    scroll() { return { verified: true }; }, sleep() {},
  };
  return vm.runInNewContext('(function(args){"use strict";\n' + source + '\n})(args)', sandbox);
}
test('expanded bank list includes closed accounts but the displayed balance excludes them', () => {
  const list = [el('header', '150 원', 224), el('link', '은행 연결', 87),
    el('image', 'Test icon', 310, 20), el('text', 'Account', 320), el('text', '잔액', 320),
    el('text', '150원', 320), el('button', '계좌번호 012345678', 359), el('button', '송금', 359),
    el('link', '상세보기', 305), el('image', 'Test icon', 430, 20), el('text', 'Old', 440),
    el('text', '잔액', 440), el('text', '24원', 440), el('link', '상세보기', 425),
    el('text', '해지된 계좌입니다.', 480), el('button', '관리', 480)];
  const result = viewGroup({ bankInventory: true }, '은행', list);
  assert.equal(result.complete, true);
  assert.equal(result.accounts.length, 2);
  assert.equal(result.accounts[1].id, 'bank-2');
  assert.equal(result.accounts[0].last4, '5678');
  assert.equal(result.accounts[1].closed, true);
  assert.doesNotMatch(JSON.stringify(result), /012345/);
  list[0].label = '174 원';
  assert.equal(viewGroup({ bankInventory: true }, '은행', list).complete, false);
});
test('upcoming bills use the weekday at New Year and stop before past statements', () => {
  const bills = viewGroup({ bills: true }, '카드', [
    el('header', '결제예정 금액', 190), el('header', '30 원', 221), el('text', '1월 1일 (목)', 310),
    el('link', 'Test card 확정 20원', 365), el('link', 'Demo 10원', 420),
    el('header', '이전 명세서', 530), el('link', 'Demo 40원', 610),
  ]);
  assert.equal(bills.complete, true);
  assert.equal(bills.bills.length, 2);
  assert.equal(bills.bills[0].dueOn, '2026-01-01');
  assert.equal(bills.bills[0].card, 'Test card');
  assert.equal(bills.bills[1].status, '예정');
});

test('a running month is refreshed after year end, with ten full days for late postings and legacy mtime', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'ifa-cache-'));
  try {
    let clock = '2025-12-10T12:00:00+09:00';
    const now = () => Date.parse(clock);
    const store = privateStore(dir, now);
    const m = '2025-12';
    let n = 1;
    const execute = async req => req.inventory ? inventory :
      { cards: [{ month: m, name, complete: true, count: n }] };
    const read = async () => (await collectCards({ from: m, to: m, store, execute, now, report() {} }))[0].count;
    assert.equal(await read(), 1);
    assert.equal(store.get('card-' + m, name).readAt, '2025-12-10T12:00:00.000+09:00');
    n = 5;
    clock = '2026-01-10T23:59:59+09:00';
    assert.equal(await read(), 5);
    clock = '2026-02-02T00:00:00+09:00';
    n = 6;
    assert.equal(await read(), 6);
    n = 7;
    assert.equal(await read(), 6);
    const file = join(dir, readdirSync(dir)[0]);
    writeFileSync(file, JSON.stringify(await execute({})));
    const legacy = new Date('2026-01-11T00:00:00+09:00');
    utimesSync(file, legacy, legacy);
    n = 8;
    assert.equal(await read(), 7);
    clock = '2026-01-31T12:00:00+09:00';
    assert.equal(await read(), 8);
  } finally { rmSync(dir, { recursive: true }); }
});

test('the bank cache also refreshes the previous month and retains a settled historical file', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'ifa-bank-'));
  try {
    let clock = '2025-12-10T00:00:00+09:00';
    const now = () => Date.parse(clock);
    const store = privateStore(dir, now);
    const target = { name, group: 'bank', balance: 20 };
    let amount = 10;
    const key = JSON.stringify([name, 'Demo', '4321']);
    const execute = async (_args, _call, _delay, page) => page({ account: name, bank: 'Demo', last4: '4321',
      footer: { start: '2025-12-01', end: '2025-12-31' }, bankTransactions: [
        { date: '2025-12-01', balanceAfter: 20, amount }] }, true);
    const read = async () => {
      await collectBank({ from: '2025-12', to: '2025-12', target, store, execute, now });
      return store.get('bank-2025-12', key).bankTransactions[0].amount;
    };
    assert.equal(await read(), 10);
    clock = '2026-01-22T00:00:00+09:00';
    amount = 11;
    assert.equal(await read(), 11);
    clock = '2026-02-01T00:00:00+09:00';
    amount = 12;
    assert.equal(await read(), 11);
  } finally { rmSync(dir, { recursive: true }); }
});

test('balance continuity includes cross-month transfers, missing balances and the older boundary', () => {
  const identity = { account: 'Test', bank: 'Test institution', last4: '9999' };
  const rows = [
    { date: '2025-03-01', balanceAfter: 130, amount: 40, category: '입금' },
    { date: '2025-02-28', balanceAfter: 90, amount: -10, category: '카드대금' },
    { date: '2025-02-28', balanceAfter: 100, amount: 25, category: '이체' },
  ];
  const months = (prior, join) => bankMonths({ balance: 130 }, identity, rows, '2025-01', '2025-03', prior, join);
  assert.deepEqual(months(false).map(x => x.status), ['not_available', 'partial', 'complete']);
  assert.deepEqual(months(true, true).map(x => x.status), ['empty', 'complete', 'complete']);
  assert.equal(months(true, false)[1].complete, false);
  assert.deepEqual(months(false)[1].bankTransactions.map(t => t.amount), [-10, 25]);
  rows[0].amount = 10;
  assert.deepEqual(months(false).map(x => x.breaks), [0, 1, 1]);
  rows[1].balanceAfter = null;
  assert.equal(months(true, true)[1].complete, false);
});

test('bank reads keep both directions and hide the account number, without tapping any switch', () => {
  const target = { name: 'Test account', group: 'bank', balance: 95, currency: 'KRW' };
  const holding = [...assets, el('tab', '보유∙투자', 124), el('header', '보유∙투자', 187),
    el('link', '은행 95원', 230), el('button', 'Test account 95원 상세로 이동', 290)];
  function record(y, day, description, amount, balance) {
    return [['거래일자', day], ['통장인자내용', description], ['거래시간', '10:25'],
      ['거래구분', '이체'], ['거래금액', amount], ['거래 후 잔액', balance]].flatMap(([k, v], i) =>
      [el('text', k, y, i * 40), el('text', v, y + 1, i * 40 + 1)]);
  }
  const detail = [el('button', '계좌번호 Demo 987654321', 140), el('switch', '전체', 230),
    ...record(310, '01.03', 'Demo 555555555', '-5원', '95원'),
    ...record(390, '01.01', 'Own account', '+20원', '100원'),
    ...record(470, '12.31', 'Older', '+10원', '80원')];
  let open = false;
  const sandbox = {
    args: { bankTarget: target, from: '2027-01', to: '2027-01' },
    Date: class extends Date { static now() { return Date.parse('2027-01-04T00:00:00Z'); } },
    screenSize: r => r.screen, centerOf: e => ({ y: e.frame.y + 8 }),
    launch: () => ({ pid: 42 }), read: () => ({ apps: [{ pid: 42 }], elements: open ? detail : holding,
      screen: { height: 900, width: 400 } }),
    tap(e) { assert.equal(e.label, 'Test account 95원 상세로 이동'); open = true; return {}; },
  };
  const result = vm.runInNewContext('(function(args){"use strict";\n' + source + '\n})(args)', sandbox);
  assert.equal(result.priorJoined, true);
  assert.equal(result.bankTransactions.length, 2);
  assert.equal(result.bankTransactions[0].category, '이체');
  assert.equal(result.bankTransactions[0].amount, -5);
  assert.equal(result.bankTransactions[1].amount, 20);
  assert.equal(result.last4, '4321');
  assert.equal(result.bank, 'Demo');
  assert.doesNotMatch(JSON.stringify(result), /98765|55555/);
  open = false;
  sandbox.args = { bankTarget: target, from: '2026-12', to: '2026-12' };
  detail.push(...record(550, '11.30', 'Earlier', '-10원', '70원'));
  const december = vm.runInNewContext('(function(args){"use strict";\n' + source + '\n})(args)', sandbox);
  assert.equal(december.opening, 80);
  assert.equal(december.bankTransactions.length, 1);
  assert.equal(december.bankTransactions[0].date, '2026-12-31');
  assert.equal(december.priorJoined, true);
});
