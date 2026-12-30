import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { createAppApiMcpHandler } from '../lib/mcp.mjs';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const RECIPES_DIR = path.resolve(__dirname, '..', 'recipes');

/**
 * Helper matching real IFA `read()` output shape (`src/actions.rs:262`):
 * `{ screen: { width, height }, elements: [...] }`.
 */
function makeReading(elements, width = 390, height = 844) {
  return { screen: { width, height }, elements };
}

function runRecipeMock(recipeName, args, phone) {
  const code = fs.readFileSync(path.join(RECIPES_DIR, `${recipeName}.js`), 'utf8');
  const calls = phone.calls ?? [];
  const logs = [];
  const outputs = {};

  const record = (cmd, payload) => calls.push({ cmd, payload });

  const sandbox = {
    args: args || {},
    launch(app, opts = {}) {
      record('launch', { app, opts });
      if (phone.onLaunch) phone.onLaunch(app, opts);
      return { ok: true, outcome: 'done', foreground: true, app, pid: 73 };
    },
    read(opts = {}) {
      record('read', opts);
      const reading = phone.currentScreen();
      return { ok: true, outcome: 'done', apps: [{ pid: 73 }], ...reading };
    },
    tap(target, opts = {}) {
      record('tap', { target, opts });
      if (phone.onTap) {
        const res = phone.onTap(target, opts);
        if (res) return { ok: true, outcome: 'done', ...res };
      }
      return { ok: true, outcome: 'done', screen_changed: true };
    },
    type(text, opts = {}) {
      record('type', { text, opts });
      if (phone.onType) {
        const res = phone.onType(text, opts);
        if (res) return { ok: true, outcome: 'done', ...res };
      }
      return { ok: true, outcome: 'done', value: text, value_changed: true };
    },
    key(name, opts = {}) {
      record('key', { name, opts });
      if (phone.onKey) {
        const res = phone.onKey(name, opts);
        if (res) return { ok: true, outcome: 'done', ...res };
      }
      return { ok: true, outcome: 'done', key: name, screen_changed: true };
    },
    scroll(direction, opts = {}) {
      record('scroll', { direction, opts });
      const changed = phone.onScroll ? phone.onScroll(direction, opts) : false;
      return { ok: true, outcome: 'done', screen_changed: Boolean(changed) };
    },
    waitFor(selector, opts = {}) {
      record('wait_for', { selector, opts });
      if (phone.onWaitFor) phone.onWaitFor(selector, opts);
      return { ok: true, outcome: 'done', element: { id: 'w1', role: 'text', label: 'ok' } };
    },
    sleep() {},
    log(...xs) {
      logs.push(xs.map((x) => (typeof x === 'string' ? x : JSON.stringify(x))).join(' '));
    },
    output(k, v) {
      outputs[String(k)] = v === undefined ? null : v;
    },
    console: {
      log(...xs) {
        logs.push(xs.join(' '));
      },
    },
  };

  const context = vm.createContext(sandbox);
  for (const name of ['coupang.js', 'kakao-rooms.js', 'list-overlap.js', 'toss.js', 'prelude.js']) {
    const source = fs.readFileSync(path.resolve(RECIPES_DIR, '../../src/script', name), 'utf8');
    vm.runInContext(source, context, { filename: name });
  }
  const wrapped = `(function(args) { "use strict";\n${code}\n})(args)`;
  const result = vm.runInContext(wrapped, context, { filename: `${recipeName}.js` });
  const merged = result && typeof result === 'object' ? { ...outputs, ...result } : outputs;
  return { outputs: merged, calls, logs };
}

test('coupang-search dismisses popup, searches, and parses product cards', () => {
  let state = 'popup';
  const screens = {
    popup: makeReading([
      { id: 'p1', role: 'button', label: '닫기', frame: { x: 320, y: 120, w: 40, h: 40 } },
      { id: 's1', role: 'search_field', label: '쿠팡에서 검색하세요', frame: { x: 20, y: 100, w: 300, h: 40 } },
    ]),
    home: makeReading([
      { id: 's1', role: 'search_field', label: '쿠팡에서 검색하세요', frame: { x: 20, y: 100, w: 300, h: 40 } },
    ]),
    results: makeReading([
      {
        id: 'r1',
        role: 'cell',
        label: '탐사수 무라벨 생수 2L 12개, 8,900원, 로켓배송, 별점 4.9 (124,500)',
        frame: { x: 12, y: 180, w: 366, h: 120 },
      },
      {
        id: 'r2',
        role: 'cell',
        label: '광고, 프리미엄 미네랄 워터 2L 6개, 12,500원, 로켓와우, 별점 4.7 (312)',
        frame: { x: 12, y: 320, w: 366, h: 120 },
      },
    ]),
  };

  const { outputs, calls } = runRecipeMock(
    'coupang-search',
    { query: '생수 2L', limit: 5, maxScrolls: 1 },
    {
      currentScreen: () => screens[state],
      onTap(target) {
        if (state === 'popup' && target.x >= 320) state = 'home';
      },
      onType(text, opts) {
        assert.equal(text, '생수 2L');
        assert.equal(opts.submit, false);
      },
      onKey(name) {
        assert.equal(name, 'Return');
        state = 'results';
      },
      onScroll: () => false,
    },
  );

  assert.equal(outputs.app, 'coupang');
  assert.equal(outputs.count, 2);
  assert.equal(outputs.results[0].title, '탐사수 무라벨 생수 2L 12개');
  assert.equal(outputs.results[0].price, 8900);
  assert.equal(outputs.results[0].rocket, true);
  assert.equal(outputs.results[0].rating, 4.9);
  assert.equal(outputs.results[0].reviewCount, 124500);
  assert.equal(outputs.results[0].sponsored, false);
  assert.equal(outputs.results[1].sponsored, true);
  assert.equal(calls.filter((c) => c.cmd === 'launch').length, 1);
});

test('coupang-search submits an existing query once when only the change is unverified', () => {
  const query = '생수 2L';
  const field = { role: 'search_field', value: query, frame: { x: 20, y: 100, w: 300, h: 40 } };
  for (const code of ['value_unchanged', 'value_change_unknown']) {
    const { outputs, calls } = runRecipeMock('coupang-search', { query, maxScrolls: 0 }, {
      currentScreen: () => makeReading([field]),
      onType: () => ({ ok: true, verified: false, value: query, warning: { code } }),
    });
    assert.equal(outputs.query, query);
    assert.deepEqual(calls.filter((c) => c.cmd === 'key').map((c) => c.payload.name), ['Return'], code);
  }
});

test('coupang-search refuses Return for unreadable, empty or wrong text or an unknown outcome', () => {
  const query = '생수 2L';
  const field = { role: 'search_field', frame: { x: 20, y: 100, w: 300, h: 40 } };
  for (const typed of [
    { ok: true, verified: false, value: null, warning: { code: 'value_unreadable' } },
    { value: '' },
    { value: '생수 1L' },
    { value: query, outcome: 'unknown' },
  ]) {
    const phone = { calls: [], currentScreen: () => makeReading([field]), onType: () => typed };
    assert.throws(() => runRecipeMock('coupang-search', { query }, phone), /검색어 입력/);
    assert.equal(phone.calls.some((c) => c.cmd === 'key' || c.payload.opts?.submit), false);
  }
});

test('coupang-product opens first result and respects openResult="false" string arg', () => {
  let state = 'list';
  const screens = {
    list: makeReading([
      { id: 'c1', role: 'cell', label: '로지텍 무소음 마우스 M331, 24,900원, 로켓배송', frame: { x: 10, y: 200, w: 370, h: 100 } },
    ]),
    detail: makeReading([
      { id: 't1', role: 'text', label: '로지텍 무소음 무선 마우스 M331 블랙', frame: { x: 16, y: 150, w: 350, h: 40 } },
      { id: 't2', role: 'text', label: '24,900원', frame: { x: 16, y: 210, w: 120, h: 30 } },
      { id: 't3', role: 'text', label: '내일(일) 새벽 도착 보장 로켓배송', frame: { x: 16, y: 260, w: 280, h: 24 } },
      { id: 't4', role: 'text', label: '판매자: 쿠팡(주)', frame: { x: 16, y: 300, w: 200, h: 24 } },
      { id: 't5', role: 'text', label: '별점 4.8 (8,410)', frame: { x: 16, y: 340, w: 160, h: 24 } },
    ]),
  };

  // String "false" from CLI --arg openResult=false must NOT tap the card.
  const noTap = runRecipeMock(
    'coupang-product',
    { openResult: 'false', maxScrolls: 0 },
    { currentScreen: () => screens.detail },
  );
  assert.equal(noTap.calls.filter((c) => c.cmd === 'tap').length, 0);

  const { outputs } = runRecipeMock(
    'coupang-product',
    { position: 1, maxScrolls: 0 },
    {
      currentScreen: () => screens[state],
      onTap() {
        state = 'detail';
      },
    },
  );

  assert.equal(outputs.price, 24900);
  assert.equal(outputs.rocket, true);
  assert.equal(outputs.rating, 4.8);
  assert.equal(outputs.reviewCount, 8410);
  assert.equal(outputs.stock, 'in_stock');
});

test('coupang-orders reads order history without touching purchase buttons', () => {
  const screen = makeReading([
    { id: 'd1', role: 'text', label: '2026. 12. 03 주문', frame: { x: 16, y: 140, w: 200, h: 24 } },
    { id: 'o1', role: 'cell', label: '배송완료, 탐사수 2L 12개, 8,900원', frame: { x: 16, y: 180, w: 350, h: 80 } },
  ]);

  const { outputs } = runRecipeMock(
    'coupang-orders',
    { limit: 5, maxScrolls: 0 },
    { currentScreen: () => screen },
  );

  assert.equal(outputs.count, 1);
  assert.equal(outputs.orders[0].status, '배송완료');
  assert.equal(outputs.orders[0].price, 8900);
});

function tossHome(rows, selected = true) {
  return makeReading([...rows, { ...listElement('홈', 780, 54, 'tab'), value: selected ? '1' : '0', selected }]);
}

test('Toss waits for authentication, selects Home, and reads the final balance only', () => {
  const rows = [
    listElement('예시금고, 별통장 +이자 123원, 45,600원', 180, 56, 'button'),
    listElement('예시금고, 달통장 -1.2%, 7,890원', 280, 56, 'button'),
    listElement('채우기', 300, 56, 'button'),
    listElement('8,900,원, 카드값, 내역', 400, 56, 'button'),
    listElement('4,500,원, 5월에 쓴 돈, 내역', 490, 56, 'button'),
  ];
  let selected = false;
  const { outputs, calls } = runRecipeMock('toss-accounts', { unlockTimeoutMs: 45000 }, {
    currentScreen: () => tossHome(selected ? rows : [], selected),
    onTap(target) {
      assert.deepEqual(plain(target), { role: 'tab', label: '홈' });
      selected = true;
    },
  });
  assert.equal(calls[0].payload.opts.foreground_timeout_ms, 45000);
  assert.deepEqual(plain(outputs.accounts.map((a) => [a.name, a.balance, a.balanceText])), [
    ['예시금고, 별통장', 45600, '45,600원'], ['예시금고, 달통장', 7890, '7,890원'],
  ]);
  assert.deepEqual(calls.filter((c) => ['type', 'key', 'tap'].includes(c.cmd)).map((c) => c.cmd), ['tap']);
});

function readTossAccount(account, rows) {
  const target = listElement(account + ', 500원', 160);
  let screen = tossHome([target]);
  return plain(runRecipeMock('toss-transactions', { account, maxScrolls: 0 }, {
    currentScreen: () => screen,
    onTap(hit) {
      assert.deepEqual(plain(hit), { role: target.role, label: target.label });
      screen = makeReading(rows.map((text, i) => listElement(text, 160 + i * 70)));
    },
  }).outputs.transactions);
}

test('Toss lists and targets accounts with action words in their names but skips summaries and actions', () => {
  const names = ['카드값 통장', '급여이체 통장', '생활비 결제통장', '송금 모임', '내역 보관', '보내기 저금통'];
  const rows = names.map((name, i) => listElement(name + ', 500원', 130 + i * 60));
  rows.push(listElement('이체', 500), listElement('송금, 500원', 550), listElement('500원, 카드값, 내역', 610),
    listElement('500원, 5월에 쓴 돈, 내역', 670), listElement('이번 달 쓴 금액 500원', 730));
  assert.deepEqual(readList('toss-accounts', [rows]).accounts.map((a) => a.name), names);
  for (const name of names) assert.equal(readTossAccount(name, ['예시상점, -100원']).length, 1);
});

test('Toss returns from an account detail without a spending title only when it is in front', () => {
  for (const covered of [false, true]) {
    const calls = [];
    let screen = makeReading([listElement('뒤로 가기', 40, 44, 'button'), listElement('별통장', 100, 40, 'header')]);
    if (covered) screen.apps = [{ pid: 98 }];
    const run = () => runRecipeMock('toss-accounts', { maxScrolls: 0 }, {
      calls, currentScreen: () => screen,
      onTap() { screen = tossHome([listElement('별통장, 500원', 180)]); },
    });
    if (covered) assert.throws(run, /맨 앞/);
    else assert.equal(run().outputs.count, 1);
    assert.deepEqual(plain(calls.filter((c) => c.cmd === 'tap').map((c) => c.payload.target)),
      covered ? [] : [{ role: 'button', label: '뒤로 가기' }]);
  }
});

test('Toss preserves unsigned account amounts without guessing their kind', () => {
  const [unknown, debit, credit, refund] = readTossAccount('별통장',
    ['예시상점, 1,200원', '예시상점, −300원', '예시입금처, +400원', '달가게, 환불, 500원']);
  assert.equal(unknown.amount, 1200);
  assert.equal(Object.hasOwn(unknown, 'kind'), false);
  assert.deepEqual([debit, credit, refund].map((t) => [t.amount, t.kind]),
    [[-300, 'purchase'], [400, 'incoming'], [500, 'refund']]);
});

test('Toss reads relative dates as separate words and keeps merchant prefixes intact', () => {
  const rows = ['어제', '오늘의별가게, 500원', '어제의달가게, 600원', '오늘, 별가게, 700원'];
  const { transactions } = readList('toss-transactions', [rows.map((s, i) => listElement(s, 160 + i * 75))]);
  assert.deepEqual(transactions.map((t) => [t.date, t.merchant, t.amount]), [
    ['어제', '오늘의별가게', -500], ['어제', '어제의달가게', -600], ['오늘', '별가게', -700],
  ]);
});

test('Toss never reads the unchanged home as spending or presses a different history row', () => {
  const bill = listElement('9,000,원, 카드값, 내역', 170, 56, 'button');
  const summary = listElement('4,500,원, 5월에 쓴 돈, 내역', 460, 56, 'button');
  for (const hasSummary of [false, true]) {
    const calls = [];
    const home = tossHome([bill, listElement('송금 내역', 250), listElement('확인', 320), ...(hasSummary ? [summary] : [])]);
    assert.throws(() => runRecipeMock('toss-transactions', {}, {
      calls, currentScreen: () => home, onTap: () => ({ screen_changed: false }),
    }), hasSummary ? /전환되지/ : /찾을 수 없습니다/);
    assert.deepEqual(plain(calls.filter((c) => c.cmd === 'tap').map((c) => c.payload.target)),
      hasSummary ? [{ role: 'button', label: summary.label }] : []);
  }
});

test('Toss keeps repeated purchases separate from cancellations, refunds and deposits', () => {
  const rows = ['5월 4일', '별가게, 1,200,원', '별가게, 1,200,원', '달가게, 결제 취소, 700원',
    '예시상점, 환불, +300원', '예시입금처, +900원'];
  const readTwice = () => readList('toss-transactions', [rows.map((text, i) => listElement(text, 160 + i * 75))]);
  const a = readTwice();
  assert.deepEqual(a, readTwice());
  assert.equal(a.count, 5);
  assert.ok(a.transactions.every((t) => t.date === '5월 4일'));
  assert.deepEqual(a.transactions.map((t) => [t.merchant, t.amount, t.kind]), [
    ['별가게', -1200, 'purchase'], ['별가게', -1200, 'purchase'], ['달가게', 0, 'cancelled'],
    ['예시상점', 300, 'refund'], ['예시입금처', 900, 'incoming'],
  ]);
});

test('Toss leaves a covered or unselected Home screen alone after a failed navigation', () => {
  for (const covered of [true, false]) {
    const calls = [];
    const screen = tossHome([listElement('확인', 200, 44, 'button')], false);
    if (covered) screen.apps = [{ pid: 98 }];
    assert.throws(() => runRecipeMock('toss-accounts', {}, {
      calls, currentScreen: () => screen, onTap: () => ({ screen_changed: false }),
    }), covered ? /맨 앞/ : /선택되지/);
    assert.deepEqual(plain(calls.filter((c) => c.cmd === 'tap').map((c) => c.payload.target)),
      covered ? [] : [{ role: 'tab', label: '홈' }]);
    assert.ok(!calls.some((c) => ['type', 'key', 'scroll'].includes(c.cmd)));
  }
});

test('Toss day headers with totals do not create purchases', () => {
  const result = readList('toss-transactions', [[
    listElement('7일 월요일, 3,400원', 154, 40, 'header'),
    listElement('예시상점, 3,400원', 230, 60, 'button'),
  ]]);
  assert.equal(result.count, 1);
  assert.equal(result.transactions[0].date, '7일');
  assert.equal(result.transactions[0].amount, -3400);
});

test('toss-accounts is strictly read-only and toss-transactions fails cleanly if target row missing', () => {
  const home = tossHome([
    { id: 'a1', role: 'cell', label: '토스뱅크 통장, 1,234,500원', frame: { x: 16, y: 200, w: 358, h: 64 } },
    { id: 'a2', role: 'button', label: '송금', frame: { x: 310, y: 210, w: 60, h: 36 } },
    { id: 'a3', role: 'cell', label: 'KB국민 주거래 통장, 450,000원', frame: { x: 16, y: 280, w: 358, h: 64 } },
  ]);

  const { outputs, calls } = runRecipeMock(
    'toss-accounts',
    { maxScrolls: 0 },
    { currentScreen: () => home },
  );
  assert.equal(outputs.readOnly, true);
  assert.equal(outputs.count, 2);
  assert.equal(calls.filter((c) => c.cmd === 'tap' || c.cmd === 'type').length, 0);

  // Must NOT silently parse home balances as transactions when account row isn't found.
  assert.throws(
    () => runRecipeMock('toss-transactions', { account: '없는통장', maxScrolls: 0 }, { currentScreen: () => home }),
    /찾을 수 없습니다/,
  );

  let state = 'home';
  const screens = {
    home: tossHome([
      { id: 'c1', role: 'cell', label: '이번 달 쓴 금액 320,000원', frame: { x: 16, y: 400, w: 358, h: 64 } },
    ]),
    spending: makeReading([
      { id: 'd1', role: 'text', label: '12월 5일', frame: { x: 16, y: 160, w: 120, h: 20 } },
      { id: 't1', role: 'cell', label: '스타벅스, -5,600원', frame: { x: 16, y: 200, w: 358, h: 56 } },
      { id: 't2', role: 'cell', label: '스타벅스, -5,600원', frame: { x: 16, y: 270, w: 358, h: 56 } },
    ]),
  };
  const tx = runRecipeMock(
    'toss-transactions',
    { maxScrolls: 0 },
    {
      currentScreen: () => screens[state],
      onTap() {
        state = 'spending';
      },
    },
  );
  assert.equal(tx.outputs.count, 2);
});

function tossScrollFixture({ page2Same = false } = {}) {
  const page1 = makeReading([
    { id: 'd1', role: 'text', label: '12월 5일', frame: { x: 16, y: 160, w: 120, h: 20 } },
    { id: 't1', role: 'cell', label: '스타벅스, -5,600원', frame: { x: 16, y: 200, w: 358, h: 56 } },
    { id: 't2', role: 'cell', label: '이마트, -32,000원', frame: { x: 16, y: 300, w: 358, h: 56 } },
    { id: 't3', role: 'cell', label: '김밥천국, -8,000원', frame: { x: 16, y: 600, w: 358, h: 56 } },
    { id: 't4', role: 'cell', label: '교보문고, -15,000원', frame: { x: 16, y: 700, w: 358, h: 56 } },
  ]);
  // After a short scroll the 12월 5일 header is gone but its last two rows are still on screen.
  const page2 = makeReading([
    { id: 't3', role: 'cell', label: '김밥천국, -8,000원', frame: { x: 16, y: 300, w: 358, h: 56 } },
    { id: 't4', role: 'cell', label: '교보문고, -15,000원', frame: { x: 16, y: 400, w: 358, h: 56 } },
    { id: 'd2', role: 'text', label: '12월 4일', frame: { x: 16, y: 480, w: 120, h: 20 } },
    { id: 't5', role: 'cell', label: 'GS25, -3,200원', frame: { x: 16, y: 520, w: 358, h: 56 } },
    { id: 't6', role: 'cell', label: 'GS25, -3,200원', frame: { x: 16, y: 600, w: 358, h: 56 } },
  ]);
  const home = tossHome([
    { id: 'c1', role: 'cell', label: '이번 달 쓴 금액 320,000원', frame: { x: 16, y: 400, w: 358, h: 64 } },
  ]);
  let state = 'home';
  let scrollCalls = 0;
  const phone = {
    currentScreen: () => ({ home, page1, page2: page2Same ? page1 : page2 })[state],
    onTap() {
      state = 'page1';
    },
    onScroll(direction) {
      if (direction === 'up') return false;
      scrollCalls += 1;
      if (page2Same) return true; // screen reported changed but nothing moved
      if (state === 'page1') {
        state = 'page2';
        return true;
      }
      return false;
    },
  };
  return { phone, scrollCalls: () => scrollCalls };
}

// JSON round-trip: recipe objects come from the vm realm, so strict deepEqual sees other prototypes.
const plain = (x) => JSON.parse(JSON.stringify(x));
const pick = (tx) => plain(tx.transactions.map((t) => ({ date: t.date, rawLabel: t.rawLabel })));

test('toss-transactions keeps rows still visible after a scroll once and keeps distinct identical purchases', () => {
  const { phone } = tossScrollFixture();
  const { outputs, calls } = runRecipeMock('toss-transactions', { maxScrolls: 3 }, phone);
  assert.equal(outputs.count, 6);
  assert.deepEqual(pick(outputs), [
    { date: '12월 5일', rawLabel: '스타벅스, -5,600원' },
    { date: '12월 5일', rawLabel: '이마트, -32,000원' },
    { date: '12월 5일', rawLabel: '김밥천국, -8,000원' },
    { date: '12월 5일', rawLabel: '교보문고, -15,000원' },
    { date: '12월 4일', rawLabel: 'GS25, -3,200원' },
    { date: '12월 4일', rawLabel: 'GS25, -3,200원' },
  ]);
  assert.equal(calls.filter((c) => c.cmd === 'tap' || c.cmd === 'type').length, 1);
});

test('toss-transactions limit counts only distinct purchases across pages', () => {
  const { phone } = tossScrollFixture();
  const { outputs } = runRecipeMock('toss-transactions', { maxScrolls: 3, limit: 5 }, phone);
  assert.equal(outputs.count, 5);
  const last = outputs.transactions[4];
  assert.equal(last.date, '12월 4일');
  assert.equal(last.rawLabel, 'GS25, -3,200원');
  assert.equal(last.amount, -3200);
});

test('toss-transactions adds nothing when a scroll reports a change but shows the same page', () => {
  const { phone, scrollCalls } = tossScrollFixture({ page2Same: true });
  const { outputs } = runRecipeMock('toss-transactions', { maxScrolls: 3 }, phone);
  assert.equal(outputs.count, 4);
  assert.deepEqual(
    plain(outputs.transactions.map((t) => t.rawLabel)),
    ['스타벅스, -5,600원', '이마트, -32,000원', '김밥천국, -8,000원', '교보문고, -15,000원'],
  );
  assert.equal(outputs.scrolls, 1);
  assert.equal(scrollCalls(), 1);
});

test('toss-transactions keeps a new identical purchase that lands next to the overlap (scroll distance breaks the tie)', () => {
  const home = tossHome([
    { id: 'c1', role: 'cell', label: '이번 달 쓴 금액 320,000원', frame: { x: 16, y: 400, w: 358, h: 64 } },
  ]);
  const page1 = makeReading([
    { id: 'd1', role: 'text', label: '12월 4일', frame: { x: 16, y: 150, w: 120, h: 20 } },
    { id: 't1', role: 'cell', label: '이마트, -32,000원', frame: { x: 16, y: 190, w: 358, h: 56 } },
    { id: 't2', role: 'cell', label: 'GS25, -3,200원', frame: { x: 16, y: 390, w: 358, h: 56 } },
    { id: 't3', role: 'cell', label: 'GS25, -3,200원', frame: { x: 16, y: 590, w: 358, h: 56 } },
  ]);
  // Moved up 300px (~0.36h): only the GS25 at 590 is still visible; the one at 490 is a third purchase.
  const page2 = makeReading([
    { id: 't3', role: 'cell', label: 'GS25, -3,200원', frame: { x: 16, y: 290, w: 358, h: 56 } },
    { id: 't4', role: 'cell', label: 'GS25, -3,200원', frame: { x: 16, y: 490, w: 358, h: 56 } },
    { id: 't5', role: 'cell', label: '교보문고, -15,000원', frame: { x: 16, y: 690, w: 358, h: 56 } },
  ]);
  let state = 'home';
  const phone = {
    currentScreen: () => ({ home, page1, page2 })[state],
    onTap() {
      state = 'page1';
    },
    onScroll() {
      if (state !== 'page1') return false;
      state = 'page2';
      return true;
    },
  };
  const { outputs } = runRecipeMock('toss-transactions', { maxScrolls: 3 }, phone);
  assert.deepEqual(
    plain(outputs.transactions.map((t) => `${t.date} ${t.rawLabel}`)),
    ['12월 4일 이마트, -32,000원', '12월 4일 GS25, -3,200원', '12월 4일 GS25, -3,200원', '12월 4일 GS25, -3,200원', '12월 4일 교보문고, -15,000원'],
  );
});

// Page 1 ends with two GS25 charges; the final scroll hits the end of the list and moves only 220px.
function tossShortFinalScrollFixture({ page2KeepsKimbap = false, width = 390, height = 844 } = {}) {
  const home = tossHome([
    { id: 'c1', role: 'cell', label: '이번 달 쓴 금액 320,000원', frame: { x: 16, y: 400, w: 358, h: 64 } },
  ]);
  const page1 = makeReading([
    { id: 'd1', role: 'text', label: '12월 4일', frame: { x: 16, y: 150, w: 120, h: 20 } },
    { id: 't1', role: 'cell', label: '이마트, -32,000원', frame: { x: 16, y: 190, w: 358, h: 56 } },
    { id: 't2', role: 'cell', label: '김밥천국, -8,000원', frame: { x: 16, y: 400, w: 358, h: 56 } },
    { id: 't3', role: 'cell', label: 'GS25, -3,200원', frame: { x: 16, y: 600, w: 358, h: 56 } },
    { id: 't4', role: 'cell', label: 'GS25, -3,200원', frame: { x: 16, y: 700, w: 358, h: 56 } },
  ], width, height);
  const page2 = makeReading([
    ...(page2KeepsKimbap
      ? [{ id: 't2', role: 'cell', label: '김밥천국, -8,000원', frame: { x: 16, y: 180, w: 358, h: 56 } }]
      : []),
    { id: 't3', role: 'cell', label: 'GS25, -3,200원', frame: { x: 16, y: 380, w: 358, h: 56 } },
    { id: 't4', role: 'cell', label: 'GS25, -3,200원', frame: { x: 16, y: 480, w: 358, h: 56 } },
    { id: 't5', role: 'cell', label: '교보문고, -15,000원', frame: { x: 16, y: 580, w: 358, h: 56 } },
  ], width, height);
  let state = 'home';
  return {
    currentScreen: () => ({ home, page1, page2 })[state],
    onTap() {
      state = 'page1';
    },
    onScroll() {
      if (state !== 'page1') return false;
      state = 'page2';
      return true;
    },
  };
}

const SHORT_SCROLL_EXPECTED = [
  '12월 4일 이마트, -32,000원',
  '12월 4일 김밥천국, -8,000원',
  '12월 4일 GS25, -3,200원',
  '12월 4일 GS25, -3,200원',
  '12월 4일 교보문고, -15,000원',
];

test('toss-transactions reads each charge once when the last scroll moves less than one step', () => {
  // Real case: Toss app history list where the last scroll hits the end of the list and moves only 220px
  const { outputs } = runRecipeMock('toss-transactions', { maxScrolls: 3 }, tossShortFinalScrollFixture());
  assert.deepEqual(plain(outputs.transactions.map((t) => `${t.date} ${t.rawLabel}`)), SHORT_SCROLL_EXPECTED);
});

test('toss-transactions limit is not filled by a re-read charge after a short last scroll', () => {
  // Real case: Toss app history list where the last scroll hits the end of the list and moves only 220px
  const { outputs } = runRecipeMock('toss-transactions', { maxScrolls: 3, limit: 5 }, tossShortFinalScrollFixture());
  assert.equal(outputs.count, 5);
  assert.equal(outputs.transactions[4].rawLabel, '교보문고, -15,000원');
});

test('toss-transactions short last scroll on a taller screen still reads each charge once', () => {
  // Real case: Toss app history list where the last scroll hits the end of the list and moves only 220px
  // On 430x932 one step is ~335px, so the wrong 320px match fits within a step and the shift alone cannot tell.
  const phone = tossShortFinalScrollFixture({ width: 430, height: 932 });
  const { outputs } = runRecipeMock('toss-transactions', { maxScrolls: 3, limit: 5 }, phone);
  assert.deepEqual(plain(outputs.transactions.map((t) => `${t.date} ${t.rawLabel}`)), SHORT_SCROLL_EXPECTED);
});

test('toss-transactions short last scroll that keeps an older row on screen still reads each charge once', () => {
  // Real case: Toss app history list where the last scroll hits the end of the list and moves only 220px
  const phone = tossShortFinalScrollFixture({ page2KeepsKimbap: true });
  const { outputs } = runRecipeMock('toss-transactions', { maxScrolls: 3 }, phone);
  assert.deepEqual(plain(outputs.transactions.map((t) => `${t.date} ${t.rawLabel}`)), SHORT_SCROLL_EXPECTED);
});

function listElement(label, y, h = 56, role = 'cell') {
  return { role, label, frame: { x: 16, y, w: 358, h } };
}

function readList(recipe, pages) {
  let page = recipe === 'toss-transactions' ? -1 : 0;
  const home = tossHome([listElement('9,900,원, 5월에 쓴 돈, 내역', 200)]);
  const { outputs } = runRecipeMock(recipe, { limit: 40, maxScrolls: 6 }, {
    currentScreen: () => page < 0 ? home : recipe === 'toss-accounts' ? tossHome(pages[page]) : makeReading(pages[page]),
    onTap() { page = 0; },
    onScroll(direction) { return direction === 'down' && ++page < pages.length; },
  });
  return plain(outputs);
}

test('toss-transactions counts two identical charges once each on a 100pt final scroll', () => {
  const charge = 'GS25, -3,200원';
  const book = '교보문고, -15,000원';
  for (const before of [[], [listElement('가게 A, -1,000원', 190)]]) {
    const result = readList('toss-transactions', [
      [listElement('오늘', 150, 40, 'text'), ...before, listElement(charge, 390), listElement(charge, 590)],
      [listElement(charge, 290), listElement(charge, 490), listElement(book, 770)],
    ]);
    const labels = [...before.map((e) => e.label), charge, charge, book];
    assert.deepEqual(pick(result), labels.map((rawLabel) => ({ date: '오늘', rawLabel })));
  }
});

const bus = '버스, -1,500원';
const cafe = '카페, -4,500원';
const days = ['오늘', '어제', '12월 1일', '11월 30일'];

test('a new line above the overlap does not change the estimated 100pt final scroll', () => {
  const top = '가게 A, -1,000원';
  const { transactions } = readList('toss-transactions', [
    [listElement(bus, 390), listElement(bus, 590)],
    [listElement(top, 150), listElement(bus, 290), listElement(bus, 490), listElement(cafe, 770)],
  ]);
  assert.deepEqual(transactions.map((t) => t.rawLabel), [bus, bus, top, cafe]);
});

test('only a consistent upward shift within one step can join identical charges', () => {
  const run = (ys, next) => readList('toss-transactions', [
    ys.map((y) => listElement(bus, y)), next.map((y) => listElement(bus, y)),
  ]).count;
  assert.equal(run([390, 590], [290, 510]), 3); // 100 and 80 cannot describe the same scroll
  assert.equal(run([290], [390]), 2);
  assert.equal(run([300, 420, 640], [320, 540]), 3); // 100 fits, 320 exceeds a step
});

test('an identical order with a new date is a new row even at the same y', () => {
  const product = listElement('배송완료, 상품 A, 8,900원', 220);
  const dates = ['2026.12.12', '2026.12.11'];
  const pages = dates.map((date) => [listElement(date, 180, 40, 'text'), product]);
  assert.deepEqual(readList('coupang-orders', pages).orders.map((order) => order.date), dates);
});

test('coupang-orders ignores a priced bottom tab as dated rows scroll past it', () => {
  const tab = listElement('장바구니, 9,900원', 740, 48, 'tab');
  const product = '배송완료, 상품 A, 8,900원';
  const rows = [
    listElement('2026.12.12', 180, 40, 'text'), listElement(product, 680), listElement(product, 766),
    listElement('2026.12.11', 900, 40, 'text'), listElement(product, 1066), listElement(product, 1366),
  ];
  const pages = [0, 300, 600].map((offset) => [tab, ...visibleList(rows, offset, 0)]);
  const { orders } = readList('coupang-orders', pages);
  assert.deepEqual(orders.map((order) => order.date), ['2026.12.12', '2026.12.12', '2026.12.11', '2026.12.11']);
});

function datedList(groups, nextHeight, endY = Infinity) {
  const elements = [];
  const expected = [];
  let y = 200;
  for (const [date, labels] of groups) {
    elements.push(listElement(date, y, 40, 'text'));
    y += 40;
    for (const rawLabel of labels) {
      if (y >= endY) return { elements, expected };
      const h = nextHeight();
      elements.push(listElement(rawLabel, y, h));
      expected.push({ date, rawLabel });
      y += h;
    }
  }
  return { elements, expected };
}

function visibleList(elements, offset, top = 120, bottom = 844, sticky = false) {
  const page = elements
    .map(({ label, frame, role }) => listElement(label, frame.y - offset, frame.h, role))
    .filter(({ frame }) => frame.y >= top && frame.y < bottom);
  if (sticky) {
    const header = elements.findLast((e) => e.role === 'text' && e.frame.y - offset <= top);
    if (header && header.frame.y - offset < top) page.unshift(listElement(header.label, top, 40, 'text'));
  }
  return page;
}

const listRecipes = [
  ['toss-transactions', 'transactions'],
  ['toss-accounts', 'accounts'],
  ['coupang-orders', 'orders'],
];

test('toss-transactions does not mistake a mid-list card gap or trailing date header for list end', () => {
  const spaced = Array.from({ length: 14 }, (_, i) => listElement('카페, 1,000원', 140 + (76 + 16) * i, 76));
  const spacedPages = [0, 304, 568].map((offset) => visibleList(spaced, offset));
  assert.equal(readList('toss-transactions', spacedPages).count, 14);

  const header = (label, y) => ({ label, value: null, type: 'StaticText', frame: { x: 20, y, w: 350, h: 24 } });
  const dated = [
    header('오늘', 219),
    ...Array.from({ length: 9 }, (_, i) => listElement('카페, 1,000원', 219 + 24 + 96 * i, 96)),
    header('어제', 219 + 24 + 96 * 9),
    ...Array.from({ length: 2 }, (_, i) => listElement('카페, 1,000원', 219 + 24 + 96 * 9 + 24 + 96 * i, 96)),
  ];
  const datedPages = [0, 303, 511].map((offset) => visibleList(dated, offset));
  assert.equal(readList('toss-transactions', datedPages).count, 11);

  // When a date header scrolls off above the viewport, its 24pt gap must not trigger an end-of-list match.
  const busShort = [
    header('오늘', 200),
    ...Array.from({ length: 3 }, (_, i) => listElement(bus, 224 + 62 * i, 62)),
    header('어제', 410),
    ...Array.from({ length: 8 }, (_, i) => listElement(bus, 434 + 62 * i, 62)),
  ];
  assert.equal(readList('toss-transactions', [0, 304].map((o) => visibleList(busShort, o))).count, 11);

  const busLong = [
    header('오늘', 234),
    ...Array.from({ length: 6 }, (_, i) => listElement(bus, 274 + 65 * i, 65)),
    header('어제', 664),
    ...Array.from({ length: 10 }, (_, i) => listElement(bus, 688 + 65 * i, 65)),
  ];
  assert.equal(readList('toss-transactions', [0, 305, 605, 705].map((o) => visibleList(busLong, o))).count, 16);

  // Uneven spacing (status + price rows per order) must not mistake mid-list gaps for list end.
  const coupangUneven = [
    listElement('2025. 12. 3', 126, 24, 'text'),
    ...Array.from({ length: 7 }, (_, i) => [
      listElement('배송완료', 156 + 212 * i, 40),
      listElement('생수 2L, 8,900원', 156 + 212 * i + 40, 110),
    ]).flat(),
  ];
  const coupangPages = [0, 304, 608].map((o) => visibleList(coupangUneven, o));
  let coupangPage = 0;
  const { outputs: coupangDefault } = runRecipeMock('coupang-orders', {}, {
    currentScreen: () => makeReading(coupangPages[coupangPage]),
    onScroll() { return ++coupangPage < coupangPages.length; },
  });
  assert.equal(plain(coupangDefault).count, 10);

  // Mid-list 16pt card gap on 16 identical rows must keep all 16 across all three recipes.
  const gapped = Array.from({ length: 16 }, (_, i) => listElement('카페, 1,000원', 152 + 76 * i + (i >= 13 ? 16 : 0), 76));
  const gappedPages = [0, 304, 556].map((o) => visibleList(gapped, o));
  for (const [recipe] of listRecipes) assert.equal(readList(recipe, gappedPages).count, 16);

  // Mid-list 16pt card gap with a 6pt resized first row (both unclipped and viewport-clipped) must keep all 16.
  const gappedResized = Array.from({ length: 16 }, (_, i) => listElement('카페, 1,000원', 120 + 72 * i + (i >= 14 ? 16 : 0), 72));
  for (const clip of [false, true]) {
    const gappedResizedPages = [0, 304, 404].map((o, idx) => {
      let p = visibleList(gappedResized, o);
      if (idx >= 1) {
        p[0].frame.h += 6;
        for (const row of p.slice(1)) row.frame.y += 6;
        if (clip) p = p.filter((row) => row.frame.y < 844);
      }
      return p;
    });
    for (const [recipe] of listRecipes) assert.equal(readList(recipe, gappedResizedPages).count, 16);
  }
});

for (const [recipe, key] of listRecipes) {
  test(`${recipe} counts the overlap once when its first row grows by 6pt`, () => {
    const rows = [...'ABCDEFGHIJ'].map((name, i) => listElement(`${name}, 1,000원`, 200 + 100 * i, 100));
    const first = visibleList(rows, 0);
    rows[3].frame.h += 6;
    for (const row of rows.slice(4)) row.frame.y += 6;
    const items = readList(recipe, [first, visibleList(rows, 300)])[key];
    assert.equal(items.map((item) => item.rawLabel[0]).join(''), 'ABCDEFGHIJ');

    // Only two rows overlap when cards are taller; a 6pt resize leaves a single exact anchor.
    const tall = [...'ABCDEF'].map((name, i) => listElement(`${name}, 1,000원`, 200 + 180 * i, 180));
    const tallFirst = visibleList(tall, 0);
    tall[2].frame.h += 6;
    for (const row of tall.slice(3)) row.frame.y += 6;
    const tallItems = readList(recipe, [tallFirst, visibleList(tall, 300)])[key];
    assert.equal(tallItems.map((item) => item.rawLabel[0]).join(''), 'ABCDEF');
  });
}

test('Toss and Coupang preserve display order across a forward scroll even with reversed input', () => {
  const rows = Array.from({ length: 10 }, (_, i) => listElement(`항목 ${i}, 1,000원`, 200 + 100 * i));
  // Only the accessibility tree order changes. All visible rows move up together.
  const pages = [visibleList(rows, 0), visibleList(rows, 300).reverse()];
  for (const [recipe, key] of listRecipes) {
    const items = readList(recipe, pages)[key];
    assert.deepEqual(items.map((item) => item.rawLabel), rows.map((row) => row.label), recipe);
  }
});

test('toss-transactions returns all ten dated fares and purchases after a final 60pt scroll', () => {
  const groups = days.map((date, i) => [date, i === 3 ? [bus] : [bus, cafe, bus]]);
  const { elements, expected } = datedList(groups, () => 56);
  const result = readList('toss-transactions', [0, 60].map((offset) => visibleList(elements, offset)));
  assert.equal(result.count, 10);
  assert.deepEqual(pick(result), expected);
});

test('a charge every fourth row at the same y after a 304pt scroll belongs to the moving list', () => {
  const labels = Array.from({ length: 16 }, (_, i) => i % 4 === 0 ? bus : `가게 ${i}, -1,000원`);
  const { elements, expected } = datedList([['오늘', labels]], () => 76);
  const pages = [0, 304, 608].map((offset) => visibleList(elements, offset));
  assert.deepEqual(pick(readList('toss-transactions', pages)), expected);
});

test('two 300pt scrolls keep every charge in a long identical same-day run', () => {
  for (const count of [12, 16]) {
    const { elements, expected } = datedList([['오늘', Array(count).fill(bus)]], () => 76);
    const pages = [0, 300, 600].map((offset) => visibleList(elements, offset));
    assert.deepEqual(pick(readList('toss-transactions', pages)), expected, `${count} charges`);
  }
});

test('one different charge inside a short scroll leaves its exact neighbors paired', () => {
  const labels = ['가게 A, -1,000원', '가게 B, -2,000원', '가게 C, -3,000원', bus, cafe, bus];
  const changed = '카페, -5,000원';
  // The last bus fare also fits a 300pt shift, but five rows moved together by 100pt.
  const pages = [0, 100].map((offset) => labels.map((label, i) =>
    listElement(offset && label === cafe ? changed : label, 250 + 100 * i - offset)));
  const { transactions } = readList('toss-transactions', pages);
  assert.deepEqual(transactions.map((t) => t.rawLabel), [...labels, changed]);
});

test('toss-accounts counts a pinned bar once with accounts visible past either edge', () => {
  const names = Array.from({ length: 14 }, (_, i) => `통장 ${i}`);
  const rows = names.map((name, i) => listElement(`${name}, 1,000원`, 130 + 72 * i));
  for (const y of [60, 740]) {
    const expected = names.slice();
    expected.splice(rows.filter((row) => row.frame.y < y).length, 0, '총 자산');
    for (let step = 285; step <= 304; step++) {
      const pages = [0, step].map((offset) => [
        listElement('총 자산 9,999,999원', y), ...visibleList(rows, offset, 1 - 56),
      ]);
      const { accounts } = readList('toss-accounts', pages);
      assert.deepEqual(accounts.map((account) => account.name), expected, `bar ${y}, step ${step}`);
    }
  }
});

test('toss-accounts keeps each account once across a live balance update', () => {
  const rows = Array.from({ length: 13 }, (_, i) => listElement(`통장 ${i}, ${i + 1},000원`, 140 + 72 * i));
  const next = rows.with(6, listElement('통장 6, 1,001원', rows[6].frame.y));
  // Also include 통장 3 when the bottom of its 56pt frame peeks below the top bar.
  for (const top of [100, 100 - 56 + 1]) {
    const pages = [visibleList(rows, 0, top, 740), visibleList(next, 300, top, 740)];
    const { accounts } = readList('toss-accounts', pages);
    assert.deepEqual(accounts.map((account) => account.name), Array.from({ length: 13 }, (_, i) => `통장 ${i}`));
  }
});

function accountRows(count) {
  return Array.from({ length: count }, (_, i) => listElement(`통장 ${i}, 1,000원`, 140 + 72 * i));
}

test('toss-accounts skips accounts returning from above on rebound', () => {
  const rows = accountRows(12);
  const pages = [0, 294, 264].map((offset) => visibleList(rows, offset, 0));
  const { accounts } = readList('toss-accounts', pages);
  assert.deepEqual(accounts.map((a) => a.rawLabel), rows.map((row) => row.label));
});

test('toss-accounts ignores a changed balance below the last exact match on rebound', () => {
  const rows = accountRows(4);
  rows.push(listElement(rows[3].label, 428));
  const rebound = rows.with(4, listElement('통장 3, 2,000원', 428));
  const forward = visibleList(rows, 30, 0);
  const { accounts } = readList('toss-accounts', [rows, forward, rebound, forward]);
  assert.deepEqual(accounts.map((a) => a.rawLabel), rows.map((row) => row.label));
});

test('coupang-orders keeps nine dated orders once after a 30pt rebound', () => {
  const labels = Array.from({ length: 9 }, (_, i) => `배송완료, 상품 ${i}, 8,900원`);
  const { elements, expected } = datedList([['2026.12.12', labels]], () => 96);
  const pages = [0, 200, 170].map((offset) => visibleList(elements, offset));
  const { orders } = readList('coupang-orders', pages);
  assert.deepEqual(orders.map(({ date, rawLabel }) => ({ date, rawLabel })), expected);
});

test('toss-accounts adds nothing when only a balance changes on a stationary page', () => {
  const rows = accountRows(8);
  const next = rows.with(3, listElement('통장 3, 2,000원', rows[3].frame.y));
  const { accounts } = readList('toss-accounts', [rows, next]);
  assert.deepEqual(accounts.map((a) => a.rawLabel), rows.map((row) => row.label));
});

test('toss-accounts keeps both accounts once when a transfer changes both balances', () => {
  const before = [listElement('통장 A, 3,000원', 350), listElement('통장 B, 1,000원', 422)];
  for (const [a, b] of [[100, 100], [100, 102], [0, 0], [-30, -30]]) {
    const after = [listElement('통장 A, 2,500원', 350 - a), listElement('통장 B, 1,500원', 422 - b)];
    const { accounts } = readList('toss-accounts', [before, after]);
    assert.deepEqual(accounts.map((a) => a.rawLabel), before.map((row) => row.label));
  }
});

test('toss-accounts needs distinct names moving together to match without an unchanged balance', () => {
  for (const [names, shifts] of [
    [['A'], [0]],
    [['A'], [100]],
    [['A', 'A'], [100, 100]],
    [['A', 'B'], [100, 80]],
    [['A', 'B'], [311, 314]], // Only the first shift is within one step plus rounding.
  ]) {
    const pages = [0, 1].map((page) => names.map((name, i) =>
      listElement(`통장 ${name}, ${1000 + page}원`, 350 + 72 * i - page * shifts[i])));
    assert.equal(readList('toss-accounts', pages).count, 2 * names.length);
  }
});

for (const shift of [100, 0]) {
  for (const [description, names] of [
    ['with one exact match', ['통장 A', '통장 B']],
    ['beside a same-name account', ['통장 A', '통장 A', '통장 B', '통장 C']],
  ]) {
    test(`toss-accounts pairs a balance change ${description} after a ${shift}pt scroll`, () => {
      const pages = [0, shift].map((offset, page) => names.map((name, i) =>
        listElement(`${name}, ${page && i === 0 ? 1100 : 1000}원`, 350 + 72 * i - offset)));
      const { count, accounts } = readList('toss-accounts', pages);
      assert.equal(count, names.length);
      assert.deepEqual(accounts.map((a) => a.name), names);
    });
  }
}

test('toss-accounts keeps distinct same-name accounts separate when balances stay unchanged', () => {
  for (const [letters, startY, stride, h, offsets] of [
    ['ABABAB', 276, 89, 86, [0, 63, 33]],
    ['ABABABABBA', 244, 100, 93, [0, 311, 493]],
  ]) {
    const rows = Array.from(letters, (ch, i) => listElement(`통장 ${ch}, ${(i + 1) * 1000}원`, startY + stride * i, h));
    const pages = offsets.map((offset) => visibleList(rows, offset));
    const { accounts } = readList('toss-accounts', pages);
    assert.deepEqual(accounts.map((a) => a.rawLabel), rows.map((row) => row.label));
  }
  // Two unique accounts updating together must not pair duplicate-name accounts that also changed balances,
  // even when an unrelated exact-match account D is present.
  const beforeDup = [
    listElement('통장 A, 3,000원', 148), listElement('통장 B, 1,000원', 220),
    listElement('통장 D, 4,000원', 370),
    listElement('통장 C, 5,000원', 544), listElement('통장 C, 6,000원', 696),
  ];
  const afterDup = [
    listElement('통장 A, 2,500원', 148), listElement('통장 B, 1,500원', 220),
    listElement('통장 D, 4,000원', 370),
    listElement('통장 C, 7,000원', 544), listElement('통장 C, 8,000원', 696),
  ];
  assert.equal(readList('toss-accounts', [beforeDup, afterDup]).count, 7);

  // A 300pt balance-changed candidate must not suppress the 302pt candidate that aligns all three rows.
  const shiftBefore = [listElement('통장 A, 3,000원', 440), listElement('통장 B, 1,000원', 512), listElement('통장 C, 2,000원', 584)];
  const shiftAfter = [listElement('통장 A, 2,500원', 140), listElement('통장 B, 1,000원', 210), listElement('통장 C, 2,000원', 280)];
  assert.equal(readList('toss-accounts', [shiftBefore, shiftAfter]).count, 3);

  // An exact match whose actual displacement exceeds maxShift (314 > 312.28 on 844pt screen) cannot anchor a 311pt shift.
  const overBefore = [listElement('통장 A, 3,000원', 480), listElement('통장 B, 1,000원', 552)];
  const overAfter = [listElement('통장 A, 2,500원', 169), listElement('통장 B, 1,000원', 238)];
  assert.equal(readList('toss-accounts', [overBefore, overAfter]).count, 4);
});

test('toss-accounts keeps the last nonempty page across a blank reading', () => {
  const rows = accountRows(8);
  const { accounts } = readList('toss-accounts', [rows, [], rows]);
  assert.deepEqual(accounts.map((a) => a.rawLabel), rows.map((row) => row.label));
});

// Generate the source list before clipping it into phone readings. The oracle is the list itself.
function* scrollCases(count = 500) {
  let seed = 0x20261224;
  function between(low, high) {
    seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
    return low + Math.floor((seed / 2 ** 32) * (high - low + 1));
  }
  for (let i = 0; i < count; i++) {
    const h = [76, 56, 96][i] ?? between(56, 96);
    const step = [304, 295, 312][i] ?? between(295, 312);
    const last = [60, 100, 220, 40][i] ?? between(40, 220);
    const nextHeight = i % 5 === 4 ? () => between(56, 96) : () => h;
    const offsets = [0, step, 2 * step, 2 * step + last];
    yield { i, nextHeight, offsets, description: `case ${i}, scrolls ${step} + ${step} + ${last}` };
  }
}

for (const [recipe, key] of listRecipes) {
  test(`Real case: a person whose list ends 100pt into a scroll gets no extra equal row from ${recipe}`, () => {
    const shop = '가게 A, -1,000원';
    const result = readList(recipe, [
      [listElement(shop, 200), ...[400, 600, 800].map((y) => listElement(bus, y))],
      [300, 500, 700].map((y) => listElement(bus, y)),
    ]);
    assert.equal(result.count, 4);
    assert.deepEqual(result[key].map((item) => item.rawLabel), [shop, bus, bus, bus]);
  });

  for (const [count, spacing] of [[9, 76], [5, 152]]) {
    test(`Real case: a person whose list is stuck on ${count} equal rows gets each row once from ${recipe}`, () => {
      const page = Array.from({ length: count }, (_, i) => listElement(bus, 164 + spacing * i));
      // One page per reading at maxScrolls 6, so every scroll reports a change.
      const result = readList(recipe, Array(7).fill(page));
      assert.equal(result.count, count);
      assert.equal(result.scrolls, 6);
    });
  }

  test(`Real case: a commuter with 20 equal fares still gets the shops below them from ${recipe}`, () => {
    const labels = [...Array(20).fill(bus), '가게 A, -1,000원', '가게 B, -2,000원', '가게 C, -3,000원'];
    const rows = labels.map((label, i) => listElement(label, 164 + 76 * i));
    // The last scroll ends with the last shop at 772.
    const pages = [0, 304, 608, 912, 1064].map((offset) => visibleList(rows, offset));
    // coupang-orders returns at most 20 rows.
    const expected = recipe === 'coupang-orders' ? labels.slice(0, 20) : labels;
    assert.deepEqual(readList(recipe, pages)[key].map((item) => item.rawLabel), expected);
  });

  test(`Real case: a commuter with 11 fares 96pt apart still gets the shop below them from ${recipe}`, () => {
    const labels = [...Array(11).fill(bus), '가게 A, -1,000원'];
    const rows = labels.map((label, i) => listElement(label, 164 + 96 * i));
    const items = readList(recipe, [0, 300, 600].map((offset) => visibleList(rows, offset)))[key];
    assert.equal(items.at(-1).rawLabel, labels.at(-1));
    // Without a known top edge the other recipes miss some of these repeats.
    if (recipe === 'toss-transactions') assert.deepEqual(items.map((item) => item.rawLabel), labels);
    else assert.ok(items.length >= 9, `${items.length} rows`);
  });
}

test('Real case: a person scrolling a full step past a shop keeps the new equal fare below it', () => {
  const shop = '가게 A, -1,000원';
  // A 100pt scroll also fits the fares, but would leave the shop visible at 140.
  const { transactions } = readList('toss-transactions', [
    [listElement(shop, 240), ...[340, 540, 740].map((y) => listElement(bus, y))],
    [240, 440, 640].map((y) => listElement(bus, y)),
  ]);
  assert.deepEqual(transactions.map((t) => t.rawLabel), [shop, bus, bus, bus, bus]);
});

for (const [recipe, key] of listRecipes) {
  test(`${recipe} keeps a new repeat at the same y across a blank page and 600pt of scrolling`, () => {
    const rows = Array.from({ length: 18 }, (_, i) =>
      listElement(`${i === 3 || i === 11 ? '카페' : '항목 ' + i}, 1,000원`, 140 + 75 * i, 75));
    const pages = [visibleList(rows, 0), [], visibleList(rows, 600)];
    const result = readList(recipe, pages);
    assert.equal(result.count, 18);
    assert.deepEqual(result[key].map((item) => item.rawLabel), rows.map((row) => row.label));
  });

  test(`${recipe} does not count an unconfirmed final repeat across two 304pt scrolls at 76pt spacing`, () => {
    const rows = Array.from({ length: 16 }, (_, i) => listElement('카페, 1,000원', 240 + 76 * i, 76));
    const pages = [0, 304, 608].map((offset) => visibleList(rows, offset));
    assert.equal(readList(recipe, pages).count, 12);
  });

  test(`${recipe} reads 12 identical rows once after a 304pt scroll and a short final scroll`, () => {
    const rows = Array.from({ length: 12 }, (_, i) => listElement('카페, 1,000원', 240 + 76 * i, 76));
    for (const finalOffset of [404, 388]) {
      const pages = [0, 304, finalOffset].map((offset) => visibleList(rows, offset));
      assert.equal(readList(recipe, pages).count, 12);

      // The first visible row grows, but nothing enters the space below the last row.
      const last = pages[2];
      last[0].frame.h += 6;
      for (const row of last.slice(1)) row.frame.y += 6;
      assert.equal(readList(recipe, pages).count, 12);
    }
  });

  test(`${recipe} counts an unchanged page of identical rows once across a blank reading`, () => {
    const page = Array.from({ length: 9 }, (_, i) => listElement('카페, 1,000원', 164 + 76 * i, 76));
    assert.equal(readList(recipe, [page, [], page]).count, page.length);
  });

  test(`${recipe} prefers a short final scroll that accounts for both identical rows`, () => {
    const rows = [450, 650].map((y) => listElement('카페, 1,000원', y));
    const pages = [0, 104].map((offset) => visibleList(rows, offset));
    assert.equal(readList(recipe, pages).count, 2);
  });

  test(`${recipe} reads 18 rows once across a blank page and 600pt of scrolling`, () => {
    const rows = Array.from({ length: 18 }, (_, i) => listElement(`항목 ${i}, 1,000원`, 140 + 72 * i, 72));
    const pages = [visibleList(rows, 0), [], visibleList(rows, 600)];
    assert.deepEqual(readList(recipe, pages)[key].map((item) => item.rawLabel), rows.map((row) => row.label));
  });

  test(`${recipe} preserves 300 lists with a blank page mid-scroll`, () => {
    const labels = Array.from({ length: 20 }, (_, i) => `항목 ${i}, 1,000원`);
    for (const { nextHeight, offsets, description } of scrollCases(300)) {
      const { elements, expected } = datedList([['오늘', labels]], nextHeight, 844 + offsets.at(-1));
      const pages = offsets.map((offset, i) => i === 1 ? [] : visibleList(elements, offset));
      const items = readList(recipe, pages)[key];
      assert.deepEqual(items.map((item) => item.rawLabel), expected.map((row) => row.rawLabel), description);
    }
  });
}

test('500 account lists resume from the furthest page after a rebound', () => {
  for (const { nextHeight, offsets, description } of scrollCases()) {
    const rows = [];
    for (let y = 140; y < 844 + offsets.at(-1);) {
      const h = nextHeight();
      rows.push(listElement(`통장 ${rows.length}, 1,000원`, y, h));
      y += h;
    }
    offsets.splice(2, 0, offsets[1] - 30);
    const pages = offsets.map((offset) => visibleList(rows, offset, 0));
    const { accounts } = readList('toss-accounts', pages);
    assert.deepEqual(accounts.map((a) => a.rawLabel), rows.map((row) => row.label), description);
  }
});

test('500 dated transaction lists preserve repeated fares with sticky and scrolling headers', () => {
  const dates = [...days, '11월 29일', '11월 28일', '11월 27일', '11월 26일', '11월 25일', '11월 24일'];
  for (const { i, nextHeight, offsets, description } of scrollCases()) {
    const labels = i % 2 ? [bus, bus] : [bus, cafe, bus];
    const { elements, expected } = datedList(dates.map((date) => [date, labels]), nextHeight, 844 + offsets.at(-1));
    const pages = offsets.map((offset) => visibleList(elements, offset, 120, 844, i % 4 < 2));
    assert.deepEqual(readList('toss-transactions', pages).transactions, expected.map((row) => ({
      ...row,
      merchant: row.rawLabel === bus ? '버스' : '카페',
      kind: 'purchase',
      amount: row.rawLabel === bus ? -1500 : -4500,
      amountText: row.rawLabel === bus ? '-1,500원' : '-4,500원',
    })), description);
  }
});

test('500 order lists keep repeat purchases on the same and different dates', () => {
  const product = '배송완료, 상품 A, 8,900원';
  const groups = Array.from({ length: 6 }, (_, i) => [`2026.12.${20 - i}`, [product, product, product]]);
  for (const { i, nextHeight, offsets, description } of scrollCases()) {
    const { elements, expected } = datedList(groups, nextHeight, 844 + offsets.at(-1));
    const pages = offsets.map((offset) => visibleList(elements, offset, 120, 844, i % 2 === 0));
    assert.deepEqual(readList('coupang-orders', pages).orders, expected.map((row) => ({
      ...row, status: '배송완료', price: 8900, priceText: '8,900원',
    })), description);
  }
});

function accountItem(i) {
  const name = i % 3 === 0 ? `통장 ${i}` : '통장 A';
  return { name, balance: 1000, balanceText: '1,000원', rawLabel: `${name}, 1,000원` };
}

test('500 toss-accounts lists keep distinct rows and count pinned top and bottom bars once', () => {
  for (const { i, nextHeight, offsets, description } of scrollCases()) {
    const top = i % 4 < 2 ? [accountItem(90)] : [];
    const bottom = i % 2 === 0 ? [accountItem(99)] : [];
    const rows = [];
    for (let y = 160; y < 704 + offsets.at(-1);) {
      const h = nextHeight();
      rows.push(listElement(accountItem(rows.length).rawLabel, y, h));
      y += h;
    }
    const pages = offsets.map((offset) => [
      ...top.map((bar) => listElement(bar.rawLabel, 96, 40)),
      ...visibleList(rows, offset, 140, 704),
      ...bottom.map((bar) => listElement(bar.rawLabel, 710, 36)),
    ]);
    const expected = rows.map((_, index) => accountItem(index));
    expected.splice(rows.filter((row) => row.frame.y < 704).length, 0, ...bottom);
    assert.deepEqual(readList('toss-accounts', pages).accounts, [...top, ...expected], description);
  }
});

test('kakao-chats keeps same-name rooms on the same date and skips a repeated row after scrolling', () => {
  const first = '모임, 공지, 어제, 읽지 않은 메시지 1';
  const second = '모임, 일정, 어제, 읽지 않은 메시지 2';
  const { chats } = readList('kakao-chats', [
    [listElement(first, 500)],
    [listElement(first, 180), listElement(second, 260)],
  ]);
  assert.deepEqual(chats.map((chat) => chat.rawLabel), [first, second]);
});

test('kakao-send-prepare and kakao-send-confirm enforce exact room matching (never partial match)', () => {
  const wrongRoomScreen = makeReading([
    { id: 'h1', role: 'header', label: '엄마 모임 4', frame: { x: 120, y: 54, w: 150, h: 28 } },
    { id: 'm1', role: 'text', label: '엄마', frame: { x: 20, y: 118, w: 60, h: 24 } },
    { id: 'in1', role: 'text_field', label: '메시지 입력', value: '', frame: { x: 20, y: 760, w: 280, h: 40 } },
    { id: 's1', role: 'button', label: '보내기', frame: { x: 312, y: 760, w: 66, h: 40 } },
  ]);

  // "엄마" must NOT match "엄마 모임 4" header or a message bubble saying "엄마" at y=118!
  assert.throws(
    () => runRecipeMock('kakao-send-prepare', { room: '엄마', message: '안녕' }, { currentScreen: () => wrongRoomScreen }),
    /찾을 수 없습니다/,
  );
  assert.throws(
    () =>
      runRecipeMock(
        'kakao-send-confirm',
        { confirmed: true, room: '엄마', message: '안녕' },
        { currentScreen: () => wrongRoomScreen },
      ),
    /유일하게 찾을 수 없어/,
  );
});

test('kakao-send-prepare verify vs draft, overwrite protection, KakaoPay block, and post-send check', () => {
  let drafted = '';
  let clearedOnSend = true;
  const makeRoom = () =>
    makeReading([
      { id: 'h1', role: 'header', label: '엄마', frame: { x: 150, y: 54, w: 90, h: 28 } },
      { id: 'm1', role: 'text', label: '집에 도착했어?', frame: { x: 20, y: 220, w: 240, h: 40 } },
      { id: 'in1', role: 'text_field', label: '메시지 입력', value: drafted, frame: { x: 20, y: 760, w: 280, h: 40 } },
      { id: 's1', role: 'button', label: '보내기', frame: { x: 312, y: 760, w: 66, h: 40 } },
    ]);

  // Verify stage: never touches input or send button.
  const verify = runRecipeMock('kakao-send-prepare', { room: '엄마', message: '도착했어요' }, { currentScreen: makeRoom });
  assert.equal(verify.outputs.sendUiOpened, false);
  assert.equal(verify.outputs.sent, false);
  assert.equal(verify.calls.filter((c) => c.cmd === 'type' || c.cmd === 'tap').length, 0);

  // Draft stage refuses to overwrite an existing different draft unless overwriteDraft=true.
  drafted = '사람이 쓰고 있던 글';
  assert.throws(
    () => runRecipeMock('kakao-send-prepare', { room: '엄마', message: '새 메시지', stage: 'draft' }, { currentScreen: makeRoom }),
    /이미 작성 중인 초안/,
  );

  // Draft with overwriteDraft=true succeeds without tapping Send.
  const draftRes = runRecipeMock(
    'kakao-send-prepare',
    { room: '엄마', message: '새 메시지', stage: 'draft', overwriteDraft: true },
    {
      currentScreen: makeRoom,
      onType(text, opts) {
        assert.equal(opts.submit, false);
        drafted = text;
        return { value: drafted };
      },
    },
  );
  assert.equal(draftRes.outputs.typedValue, '새 메시지');
  assert.equal(draftRes.calls.some((c) => c.cmd === 'tap' && c.payload.target.x >= 310), false);

  // Cancel refuses to wipe if draft doesn't match expected message.
  const skipCancel = runRecipeMock(
    'kakao-send-cancel',
    { room: '엄마', message: '다른 메시지' },
    { currentScreen: makeRoom },
  );
  assert.equal(skipCancel.outputs.cleared, false);
  assert.equal(skipCancel.outputs.skippedReason, 'draft_mismatch');

  // Minimal KakaoPay confirmation sheet ("50,000원을 보낼까요?") is blocked in both prepare and confirm.
  const kakaopayMinimal = makeReading([
    { id: 'h1', role: 'header', label: '엄마', frame: { x: 150, y: 54, w: 90, h: 28 } },
    { id: 'q', role: 'text', label: '홍길동님에게 50,000원을 보낼까요?', frame: { x: 30, y: 200, w: 300, h: 40 } },
    { id: 's1', role: 'button', label: '보내기', frame: { x: 312, y: 760, w: 66, h: 40 } },
  ]);
  assert.throws(
    () => runRecipeMock('kakao-send-confirm', { confirmed: true, room: '엄마', message: 'hi' }, { currentScreen: () => kakaopayMinimal }),
    /안전 차단/,
  );

  // A tap without evidence of delivery is terminal and uncertain.
  drafted = '도착했어요!';
  clearedOnSend = false;
  const uncertain = runRecipeMock(
    'kakao-send-confirm',
    { confirmed: true, room: '엄마', message: drafted },
    { currentScreen: makeRoom, onTap: () => ({ screen_changed: false }) },
  );
  assert.equal(uncertain.outputs.outcome, 'unknown');
  assert.equal(uncertain.outputs.sent, false);

  // Happy path confirm clears input and reports sent: true.
  clearedOnSend = true;
  const sent = runRecipeMock(
    'kakao-send-confirm',
    { confirmed: true, room: '엄마', message: '도착했어요!' },
    {
      currentScreen: makeRoom,
      onTap(target) {
        if (target.x >= 310 && clearedOnSend) drafted = '';
        return { screen_changed: true };
      },
    },
  );
  assert.equal(sent.outputs.sent, true);
  assert.equal(sent.outputs.inputCleared, true);
});

test('kakao-send-confirm never overwrites an unapproved draft, types only into an empty composer, and sends an already-drafted approved message as-is', () => {
  let drafted = '';
  const makeRoom = () =>
    makeReading([
      { id: 'h1', role: 'header', label: '엄마', frame: { x: 150, y: 54, w: 90, h: 28 } },
      { id: 'in1', role: 'text_field', label: '메시지 입력', value: drafted, frame: { x: 20, y: 760, w: 280, h: 40 } },
      { id: 's1', role: 'button', label: '보내기', frame: { x: 312, y: 760, w: 66, h: 40 } },
    ]);
  const phone = (calls) => ({
    currentScreen: makeRoom,
    onType(text, opts) {
      calls.push({ cmd: 'type', text, opts });
      drafted = opts.clear ? text : drafted + text;
      return { value: drafted };
    },
    onTap(target) {
      calls.push({ cmd: 'tap', target });
      if (target.x >= 310) drafted = '';
      return { screen_changed: true };
    },
  });

  // 1. A different, unapproved draft is in the composer: confirm aborts before any type or Send tap.
  drafted = '사람이 쓰고 있던 글';
  const prep = runRecipeMock('kakao-send-prepare', { room: '엄마', message: '지금 출발해요' }, { currentScreen: makeRoom });
  assert.equal(prep.outputs.sent, false);
  const seen = [];
  assert.throws(
    () => runRecipeMock('kakao-send-confirm', { confirmed: true, room: '엄마', message: '지금 출발해요' }, phone(seen)),
    (err) => /작성 중인 다른 글/.test(err.message) && err.message.includes('사람이 쓰고 있던 글'),
  );
  assert.equal(seen.filter((c) => c.cmd === 'type').length, 0);
  assert.equal(seen.some((c) => c.cmd === 'tap' && c.target.x >= 310), false);
  assert.equal(drafted, '사람이 쓰고 있던 글');

  // 2. Empty composer: types the approved message once (no submit), taps Send, reports sent.
  drafted = '';
  const emptyCalls = [];
  const typed = runRecipeMock('kakao-send-confirm', { confirmed: true, room: '엄마', message: '도착했어요!' }, phone(emptyCalls));
  const typeCalls = typed.calls.filter((c) => c.cmd === 'type');
  assert.equal(typeCalls.length, 1);
  assert.equal(typeCalls[0].payload.text, '도착했어요!');
  assert.equal(typeCalls[0].payload.opts.submit, false);
  assert.equal(typed.calls.some((c) => c.cmd === 'tap' && c.payload.target.x >= 310), true);
  assert.equal(typed.outputs.sent, true);

  // 3. Composer already holds exactly the approved message (draft-stage prepare): no typing, sends.
  drafted = '';
  runRecipeMock('kakao-send-prepare', { room: '엄마', message: '지금 출발해요', stage: 'draft' }, phone([]));
  assert.equal(drafted, '지금 출발해요');
  const asIs = runRecipeMock('kakao-send-confirm', { confirmed: true, room: '엄마', message: '지금 출발해요' }, phone([]));
  assert.equal(asIs.calls.filter((c) => c.cmd === 'type').length, 0);
  assert.equal(asIs.calls.some((c) => c.cmd === 'tap' && c.payload.target.x >= 310), true);
  assert.equal(asIs.outputs.sent, true);
});

const draftArgs = { room: 'Room A', message: 'hello', stage: 'draft' };
const approved = { room: 'Room A', message: 'hello', confirmed: true };

function chat(value = '') {
  return {
    calls: [], room: 'Room A', value, history: [],
    currentScreen() {
      const elements = [
        { role: 'header', label: this.room, frame: { x: 120, y: 54, w: 150, h: 28 } },
        { role: 'button', label: 'Send', frame: { x: 312, y: 760, w: 66, h: 40 } },
        ...this.history.map((label, i) => ({ role: 'text', label, frame: { x: 30, y: 220 + i * 50, w: 240, h: 40 } })),
      ];
      if (!this.missing) elements.push({
        role: 'text_field', label: '메시지 입력', value: this.value, focused: this.focused,
        frame: { x: 20, y: 760, w: 280, h: 40 },
      });
      return makeReading(elements);
    },
    onType(text) { this.value = text; },
    onTap(target) { if (target.x > 310) this.value = ''; },
    writes() { return this.calls.filter((c) => c.cmd === 'type'); },
    sends() { return this.calls.filter((c) => c.cmd === 'tap' && c.payload.target.x > 310); },
  };
}

test('a matching bubble below a different button title cannot authorize a send', () => {
  const phone = chat('hello');
  phone.room = 'Room B';
  const read = phone.currentScreen.bind(phone);
  const bubble = listElement('Room A', 96, 30, 'text');
  phone.currentScreen = () => {
    const screen = read();
    screen.elements[0].role = 'button';
    screen.elements.unshift(bubble, listElement('Back', 48, 40, 'button'));
    return screen;
  };
  assert.throws(() => runRecipeMock('kakao-send-confirm', approved, phone), /유일하게/);
  bubble.frame.y = 84;
  assert.equal(runRecipeMock('kakao-send-cancel', draftArgs, phone).outputs.skippedReason, 'room_mismatch');
  assert.equal(phone.calls.some((c) => c.cmd === 'tap' || c.cmd === 'type'), false);
  assert.equal(phone.value, 'hello');
  phone.room = 'Room A';
  assert.equal(runRecipeMock('kakao-send-confirm', approved, phone).outputs.sent, true);
});

test('room digits belong to the name unless separated as a member count', () => {
  const phone = chat('hello');
  phone.room = 'RoomA2';
  const args = { ...approved, room: 'RoomA' };
  assert.throws(() => runRecipeMock('kakao-send-confirm', args, phone));
  assert.throws(() => runRecipeMock('kakao-send-prepare', { ...args, stage: 'draft' }, phone));
  assert.equal(runRecipeMock('kakao-send-cancel', args, phone).outputs.skippedReason, 'room_mismatch');
  assert.equal(phone.calls.some((c) => c.cmd === 'tap'), false);
  for (const header of ['RoomA 3', 'RoomA (4)']) {
    phone.room = header;
    assert.equal(runRecipeMock('kakao-send-prepare', args, phone).outputs.verifiedHeader, header);
  }
  phone.history = ['12,000원'];
  assert.equal(runRecipeMock('kakao-read', args, phone).outputs.hasMoneyUi, true);
});

test('cancel leaves a pre-existing identical draft alone when prepare did not write it', () => {
  const phone = chat('hello');
  const { wroteDraft } = runRecipeMock('kakao-send-prepare', draftArgs, phone).outputs;
  assert.equal(wroteDraft, false);
  for (const flag of [wroteDraft, String(wroteDraft)]) {
    const { outputs } = runRecipeMock('kakao-send-cancel', { ...draftArgs, wroteDraft: flag }, phone);
    assert.equal(outputs.cleared, false);
    assert.equal(outputs.skippedReason, 'not_owned');
    assert.equal(phone.value, 'hello');
    assert.equal(phone.writes().length, 0);
  }
});

test('cancel requires a room and exact expected message before any phone command', () => {
  const phone = chat('hello');
  for (const args of [{}, { room: 'Room A' }, { message: 'hello' }, { ...approved, room: ' ' },
    { ...approved, message: '\n' }, { ...approved, expectedMessage: ' ' }, { ...approved, expectedMessage: 1 }]) {
    assert.throws(() => runRecipeMock('kakao-send-cancel', args, phone), /required/);
    assert.equal(phone.calls.length, 0);
    assert.equal(phone.value, 'hello');
  }
  assert.equal(runRecipeMock('kakao-send-cancel', { clearInput: false }, phone).outputs.cleared, false);
  assert.equal(runRecipeMock('kakao-send-cancel', { ...approved, expectedMessage: 'hello ' }, phone).outputs.skippedReason, 'draft_mismatch');
  assert.equal(phone.writes().length, 0);
  assert.equal(runRecipeMock('kakao-send-cancel', { room: 'Room A', expectedMessage: 'hello' }, phone).outputs.cleared, true);
  assert.equal(phone.value, '');
});

for (const action of ['prepare', 'cancel', 'confirm']) {
  test('kakao-send-' + action + ' rechecks room, focus and exact value after tapping', () => {
    for (const change of [{ value: 'test message' }, { value: '\n' }, { value: null }, { missing: true },
      { room: 'Room A2' }, { focused: false }]) {
      const phone = chat(action === 'cancel' ? 'hello' : '');
      phone.onTap = () => { Object.assign(phone, change); };
      const run = () => runRecipeMock('kakao-send-' + action, action === 'confirm' ? approved : draftArgs, phone);
      if (action === 'cancel') {
        const { outputs } = run();
        assert.equal(outputs.cleared, false);
        assert.equal(outputs.skippedReason, change.room ? 'room_mismatch' : 'draft_mismatch');
      } else {
        assert.throws(run);
      }
      assert.equal(phone.writes().length, 0);
      assert.equal(phone.sends().length, 0);
    }
  });
}

test('prepare and confirm never clear an empty field or silently normalize a draft', () => {
  for (const [recipe, args] of [['kakao-send-prepare', draftArgs], ['kakao-send-confirm', approved]]) {
    const phone = chat();
    const message = ' hello\n';
    runRecipeMock(recipe, { ...args, message }, phone);
    assert.equal(phone.writes()[0].payload.text, message);
    assert.notEqual(phone.writes()[0].payload.opts.clear, true);
    const edited = chat('hello\n');
    assert.throws(() => runRecipeMock(recipe, args, edited));
    assert.equal(edited.writes().length + edited.sends().length, 0);
  }
});

test('cancel requires an observed empty field in the same room without a clear warning', () => {
  for (const change of [{ value: 'hello' }, { value: ' ' }, { missing: true }, { value: null },
    { room: 'Room A2', value: '' }, { warning: { code: 'clear_not_observed' }, value: '' }]) {
    const phone = chat('hello');
    phone.onType = () => { Object.assign(phone, change); return change; };
    const { outputs } = runRecipeMock('kakao-send-cancel', draftArgs, phone);
    assert.equal(outputs.cleared, false);
    assert.equal(outputs.outcome, 'unknown');
    assert.equal(phone.writes().length, 1);
  }
});

test('confirm requires exact fresh pre-send evidence for typed and previously present drafts', () => {
  for (const change of [{ value: '' }, { missing: true }, { value: null }, { value: 'hello\n' }, { room: 'Room A2' }]) {
    for (const existing of [true, false]) {
      const phone = chat(existing ? 'hello' : '');
      const read = phone.currentScreen.bind(phone);
      let reads = 0;
      phone.currentScreen = () => {
        if (existing ? ++reads > 1 : phone.writes().length) Object.assign(phone, change);
        return read();
      };
      assert.throws(() => runRecipeMock('kakao-send-confirm', approved, phone));
      assert.equal(phone.sends().length, 0);
    }
  }
});

test('a matching incoming message cannot prove delivery with a nonempty composer', () => {
  for (const screen_changed of [false, true]) {
    const phone = chat('hello');
    phone.onTap = () => {
      phone.history.push('hello');
      return { screen_changed };
    };
    const { outputs } = runRecipeMock('kakao-send-confirm', approved, phone);
    assert.equal(outputs.sent, false);
    assert.equal(outputs.outcome, 'unknown');
    assert.equal(outputs.error.code, 'send_unverified');
    assert.equal(phone.value, 'hello');
    assert.equal(phone.sends().length, 1);
  }
});

test('an unreadable composer needs both a changed screen and a new transcript entry', () => {
  for (const screen_changed of [false, true]) {
    const phone = chat('hello');
    phone.onTap = () => {
      phone.value = null;
      phone.history.push('hello');
      return { screen_changed };
    };
    const { outputs } = runRecipeMock('kakao-send-confirm', approved, phone);
    assert.equal(outputs.sent, screen_changed);
    if (!screen_changed) assert.equal(outputs.outcome, 'unknown');
  }
});

test('confirm requires composer clearance or a new exact transcript entry in the approved room', () => {
  for (const change of [{ missing: true }, { value: null }, { value: 'hello' }, { value: ' ' },
    { value: '', room: 'Room A2' }, { missing: true, history: ['hello', 'hello'] }]) {
    const phone = chat('hello');
    phone.history = ['hello'];
    phone.onTap = () => { Object.assign(phone, change); return { screen_changed: !change.missing }; };
    const { outputs } = runRecipeMock('kakao-send-confirm', approved, phone);
    assert.equal(outputs.sent, Boolean(change.history));
    if (!outputs.sent) assert.equal(outputs.outcome, 'unknown');
    assert.equal(phone.sends().length, 1);
  }
});

function chatMcp(phone) {
  const runner = {
    async runRecipe(name, args) {
      try {
        return { ok: true, outcome: 'done', outputs: runRecipeMock(name, args, phone).outputs };
      } catch (err) {
        return { ok: false, outcome: err.outcome, error: { message: err.message } };
      }
    },
  };
  const mcp = createAppApiMcpHandler({ runner, fleet: {}, allowMcpConfirm: true, confirmToken: null });
  const call = async (name, args) => {
    const { result } = await mcp.handleMessage({ id: 1, method: 'tools/call', params: { name, arguments: args } });
    return JSON.parse(result.content[0].text);
  };
  return { call, store: mcp.confirmations };
}

test('failed or unreadable paste cannot create a confirmation even with a successful type response', async () => {
  for (const change of [{ value: '', warning: { code: 'value_unchanged' } }, { missing: true },
    { value: null }, { value: 'hello\n' }, { value: 'hello', room: 'Room A2' }]) {
    const phone = chat();
    phone.onType = () => { Object.assign(phone, change); return { value: 'hello', warning: change.warning }; };
    const { call, store } = chatMcp(phone);
    const result = await call('kakao_send_prepare', draftArgs);
    assert.equal(result.state, 'failed');
    assert.equal(store.list().length, 0);
  }
});

test('money text is blocked before launch, leaves no confirmation, and does not poison the next draft', async () => {
  const phone = chat();
  const { call, store } = chatMcp(phone);
  const args = { ...draftArgs, message: '12,000원' };
  assert.equal((await call('kakao_send_prepare', args)).state, 'failed');
  assert.throws(() => runRecipeMock('kakao-send-confirm', { ...args, confirmed: true }, phone), /안전 차단/);
  assert.equal(phone.calls.length, 0);
  assert.equal(phone.value, '');
  assert.equal(store.list().length, 0);
  assert.equal(runRecipeMock('kakao-send-prepare', { ...args, stage: 'verify' }, phone).outputs.prepared, true);
  const next = await call('kakao_send_prepare', draftArgs);
  assert.equal(next.confirmation.wroteDraft, true);
  assert.equal(phone.value, 'hello');
});

test('pre-existing identical text is never retyped or owned by the confirmation', async () => {
  const phone = chat('hello');
  const { call } = chatMcp(phone);
  const { confirmation } = await call('kakao_send_prepare', draftArgs);
  assert.equal(confirmation.preview.wroteDraft, false);
  assert.equal(confirmation.wroteDraft, false);
  assert.equal(phone.writes().length, 0);
  const before = phone.calls.length;
  const result = await call('kakao_send_cancel', { confirmation_id: confirmation.confirmationId });
  assert.equal(result.confirmation.state, 'cancelled');
  assert.equal(phone.calls.length, before);
  assert.equal(phone.value, 'hello');
});

for (const recipe of ['coupang-search', 'coupang-product']) {
  test(recipe + ' preserves manual input made during focus and never clears an empty field', () => {
    const field = { role: 'search_field', value: '', frame: { x: 20, y: 100, w: 300, h: 40 } };
    const args = { query: 'soap', maxScrolls: 0 };
    const phone = {
      calls: [], currentScreen: () => makeReading([field]),
      onTap() { field.value = 'manual entry'; },
      onType(text) { field.value = text; },
    };
    assert.throws(() => runRecipeMock(recipe, args, phone), /검색/);
    assert.equal(field.value, 'manual entry');
    assert.equal(phone.calls.some((c) => ['type', 'key'].includes(c.cmd)), false);

    field.value = '';
    const { calls } = runRecipeMock(recipe, args, { currentScreen: phone.currentScreen });
    assert.equal(calls.find((c) => c.cmd === 'type').payload.opts.clear, false);
    assert.equal(calls.filter((c) => c.cmd === 'key' || c.payload.opts?.submit).length, 1);
  });

  test(recipe + ' requires a search field before writing and submitting', () => {
    const field = { role: 'text_field', value: 'test message', frame: { x: 20, y: 150, w: 300, h: 40 } };
    const search = { ...field, placeholder: '검색' };
    const run = (phone) => runRecipeMock(recipe, { query: 'hello', maxScrolls: 0 }, phone);
    for (const start of [field, search]) {
      const phone = {
        calls: [], field: start, currentScreen() { return makeReading([this.field]); },
        onTap() { this.field = field; },
      };
      assert.throws(() => run(phone), /검색/);
      assert.equal(phone.calls.filter((c) => ['type', 'key'].includes(c.cmd)).length, 0);
    }
    const valid = run({ currentScreen: () => makeReading([search]) });
    assert.ok(valid.calls.some((c) => c.cmd === 'type' && c.payload.text === 'hello'));
    if (recipe === 'coupang-product') {
      assert.equal(valid.calls.find((c) => c.cmd === 'type').payload.opts.submit, true);
      assert.equal(valid.calls.some((c) => c.cmd === 'key'), false);
    }
  });
}

test('coupang-product resubmits an existing query without a paste that would withhold Return', () => {
  const field = { role: 'search_field', value: 'soap', frame: { x: 20, y: 100, w: 300, h: 40 } };
  const { calls } = runRecipeMock('coupang-product', { query: 'soap', maxScrolls: 0 }, {
    currentScreen: () => makeReading([field]),
  });
  assert.equal(calls.some((c) => c.cmd === 'type'), false);
  assert.deepEqual(calls.filter((c) => c.cmd === 'key').map((c) => c.payload.name), ['Return']);
});

test('a read failure after clear or send leaves the outcome unknown without repeating input', () => {
  for (const action of ['cancel', 'confirm']) {
    const phone = chat('hello');
    const read = phone.currentScreen.bind(phone);
    phone.currentScreen = () => {
      if (phone.writes().length || phone.sends().length) throw new Error('read failed');
      return read();
    };
    const result = runRecipeMock('kakao-send-' + action, approved, phone);
    assert.equal(result.outputs.outcome, 'unknown');
    assert.equal(result.outputs.sent, false);
    if (action === 'cancel') assert.equal(result.outputs.cleared, false);
    assert.equal(phone.writes().length + phone.sends().length, 1);
  }
});

test('confirm never recreates an approved draft that was removed after preparation', async () => {
  const phone = chat();
  const { call } = chatMcp(phone);
  const { confirmation } = await call('kakao_send_prepare', draftArgs);
  phone.value = '';
  const result = await call('kakao_send_confirm', {
    confirmation_id: confirmation.confirmationId, approve: true, expected_room: 'Room A', expected_message: 'hello',
  });
  assert.equal(result.state, 'failed');
  assert.equal(phone.writes().length, 1);
  assert.equal(phone.sends().length, 0);
});

test('Coupang refuses Return if focus moves away from search after typing', () => {
  const search = { role: 'search_field', frame: { x: 20, y: 100, w: 300, h: 40 } };
  const unrelated = { role: 'text_field', value: 'test message', focused: true, frame: { x: 20, y: 150, w: 300, h: 40 } };
  const phone = {
    calls: [], currentScreen() { return makeReading(this.typed ? [search, unrelated] : [search]); },
    onType() { this.typed = true; },
  };
  assert.throws(() => runRecipeMock('coupang-search', { query: 'hello' }, phone), /검색/);
  assert.equal(phone.calls.some((c) => c.cmd === 'key' || c.payload.opts?.submit), false);
});
