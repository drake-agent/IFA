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
      return { ok: true, outcome: 'done', foreground: true, app };
    },
    read(opts = {}) {
      record('read', opts);
      const reading = phone.currentScreen();
      return { ok: true, outcome: 'done', ...reading };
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
  for (const name of ['coupang.js', 'kakao-rooms.js', 'list-overlap.js', 'prelude.js']) {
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

test('toss-accounts is strictly read-only and toss-transactions fails cleanly if target row missing', () => {
  const home = makeReading([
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
    home: makeReading([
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
  const home = makeReading([
    { id: 'c1', role: 'cell', label: '이번 달 쓴 금액 320,000원', frame: { x: 16, y: 400, w: 358, h: 64 } },
  ]);
  let state = 'home';
  let scrollCalls = 0;
  const phone = {
    currentScreen: () => ({ home, page1, page2: page2Same ? page1 : page2 })[state],
    onTap() {
      state = 'page1';
    },
    onScroll() {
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

// No stable element IDs between reads. Only the ordered labels and frames identify the overlap.
function readList(recipe, args, ...pages) {
  let page = recipe === 'toss-transactions' ? -1 : 0;
  const phone = {
    currentScreen() {
      const rows = page < 0 ? [['소비 내역', 300]] : pages[page];
      return makeReading(rows.map(([label, y]) => ({ label, role: 'cell', frame: { x: 16, y, w: 350, h: 56 } })));
    },
    onTap() { page = 0; },
    onScroll() {
      if (page + 1 >= pages.length) return false;
      page += 1;
      return true;
    },
  };
  return plain(runRecipeMock(recipe, args, phone).outputs);
}

// Two scrolls move the list by one row each. Fixed controls can drift a pixel between reads.
function pinnedPages(labels, fixed) {
  return [0, 1, 2].map((page) => [
    ...fixed.map(([label, y]) => [label, y + page]),
    ...labels.slice(page, page + 3).map((label, i) => [label, 200 + i * 220]),
  ]);
}

test('toss-transactions keeps each charge once under a pinned date header', () => {
  const labels = [1, 2, 3, 4, 5].map((n) => `가게 ${n}, -100원`);
  const result = readList('toss-transactions', {}, ...pinnedPages(labels, [['오늘', 130]]));
  assert.equal(result.count, labels.length);
  assert.deepEqual(pick(result), labels.map((rawLabel) => ({ date: '오늘', rawLabel })));
});

test('toss-transactions follows sticky date headers as they move, pin and replace one another', () => {
  const labels = Array.from({ length: 8 }, (_, i) => `가게 ${i}, -100원`);
  const [a, b, c, d, e, f, g, h] = labels;
  const result = readList('toss-transactions', {},
    [['오늘', 160], [a, 220], [b, 350], [c, 490], ['어제', 610], [d, 670], [e, 790]],
    [['오늘', 120], [c, 190], ['어제', 310], [d, 370], [e, 490], [f, 650], ['12월 1일', 780]],
    [['어제', 120], [e, 190], [f, 350], ['12월 1일', 480], [g, 540], [h, 700]],
  );
  const dates = ['오늘', '오늘', '오늘', '어제', '어제', '어제', '12월 1일', '12월 1일'];
  assert.equal(result.count, labels.length);
  assert.deepEqual(pick(result), labels.map((rawLabel, i) => ({ date: dates[i], rawLabel })));
});

test('toss-transactions carries a trailing date past the overlapping rows on the next page', () => {
  const a = '가게 A, -100원';
  const b = '가게 B, -200원';
  const result = readList('toss-transactions', {},
    [[a, 600], ['오늘', 150], ['어제', 800]],
    [[a, 300], [b, 620]],
  );
  assert.deepEqual(pick(result), [{ date: '오늘', rawLabel: a }, { date: '어제', rawLabel: b }]);
});

test('toss-transactions keeps every fourth identical charge at the same y after a 304pt scroll', () => {
  const labels = Array.from({ length: 17 }, (_, i) => i > 0 && i % 4 === 0 ? '버스, -1,500원' : `가게 ${i}, -100원`);
  const pages = [0, 304, 608].map((offset) => labels
    .map((label, i) => [label, 180 + i * 76 - offset])
    .filter(([, y]) => y >= 120 && y <= 844));
  const result = readList('toss-transactions', { limit: 40 }, ...pages);
  assert.equal(result.count, labels.length);
  assert.deepEqual(result.transactions.map((row) => row.rawLabel), labels);
});

for (const [position, y] of [['top', 100], ['bottom', 780]]) {
  test(`toss-accounts counts a pinned ${position} bar and scrolling accounts once`, () => {
    const labels = [1, 2, 3, 4, 5].map((n) => `예금 ${n}, 100원`);
    const total = '합계 500원';
    const result = readList('toss-accounts', {}, ...pinnedPages(labels, [[total, y]]));
    const expected = labels.slice();
    expected.splice(position === 'top' ? 0 : 3, 0, total);
    assert.equal(result.count, expected.length);
    assert.deepEqual(result.accounts.map((row) => row.rawLabel), expected);
  });
}

test('kakao-chats keeps pinned folder chips and each scrolling room once', () => {
  const labels = [1, 2, 3, 4, 5].map((n) => `모임 ${n}, 공지, 어제`);
  const result = readList('kakao-chats', {}, ...pinnedPages(labels, [['전체', 100], ['즐겨찾기', 100]]));
  assert.equal(result.count, 7);
  assert.deepEqual(result.chats.map((row) => row.rawLabel), ['전체', '즐겨찾기', ...labels]);
});

test('toss-transactions keeps both repeated charges once after a 100px final scroll, including at the limit', () => {
  const charge = '가게 A, -3,200원';
  const next = '가게 B, -5,000원';
  for (const args of [{}, { limit: 3 }]) {
    const result = readList('toss-transactions', args,
      [[charge, 390], [charge, 590]],
      [[charge, 290], [charge, 490], [next, 770]],
    );
    assert.deepEqual(result.transactions.map((row) => row.rawLabel), [charge, charge, next]);
    assert.equal(result.count, 3);
  }
});

test('coupang-orders counts identical purchases on the same day and under different date headings', () => {
  const product = '배송완료, 상품 A, 8,900원';
  const result = readList('coupang-orders', { maxScrolls: 0, limit: 3 }, [
    ['2026. 12. 03 주문', 150], [product, 220], [product, 320],
    ['2026. 12. 02 주문', 420], [product, 490], ['배송중, 상품 B, 5,000원', 650],
  ]);
  assert.deepEqual(result.orders.map((o) => o.date), ['2026.12.03', '2026.12.03', '2026.12.02']);
  assert.ok(result.orders.every((o) => o.rawLabel === product));
});

test('coupang-orders skips the overlapping order before counting a repeat purchase on another day', () => {
  const product = '배송완료, 상품 A, 8,900원';
  const result = readList('coupang-orders', { limit: 2 },
    [['2026. 12. 03 주문', 150], [product, 550]],
    [[product, 250], ['2026. 12. 02 주문', 580], [product, 650]],
  );
  assert.deepEqual(result.orders.map((o) => o.date), ['2026.12.03', '2026.12.02']);
});

test('coupang-orders carries a trailing date heading to the first order on the next page', () => {
  const product = '배송완료, 상품 A, 8,900원';
  const result = readList('coupang-orders', { limit: 2 },
    [['2026. 12. 03 주문', 150], [product, 680], ['2026. 12. 02 주문', 780]],
    [[product, 600]],
  );
  assert.deepEqual(result.orders.map((o) => o.date), ['2026.12.03', '2026.12.02']);
});

test('coupang-orders matches a scrolled heading and its order in screen order and keeps a new same-day repeat', () => {
  const product = '배송완료, 상품 A, 8,900원';
  const date = '2026. 12. 02 주문';
  const result = readList('coupang-orders', { limit: 2 },
    [[product, 680], [date, 590]],
    [[product, 380], [date, 290], [product, 640]],
  );
  assert.deepEqual(result.orders.map((o) => o.date), ['2026.12.02', '2026.12.02']);
});

test('toss-accounts preserves identical deposits on one screen and only drops the one scrolled into view again', () => {
  const label = '은행 A 예금, 10,000,000원';
  const first = [[label, 170], [label, 460]];
  const account = { name: '은행 A 예금', balance: 10000000, balanceText: '10,000,000원', rawLabel: label };
  assert.deepEqual(readList('toss-accounts', { maxScrolls: 0 }, first), {
    app: 'toss', readOnly: true, count: 2, scrolls: 0, accounts: [account, account],
  });
  assert.deepEqual(readList('toss-accounts', { maxScrolls: 1 }, first, [[label, 160], [label, 690]]), {
    app: 'toss', readOnly: true, count: 3, scrolls: 1, accounts: [account, account, account],
  });
});

test('toss-accounts requires a consistent upward shift and only compares adjacent screens', () => {
  const a = '예금 A, 1,000원';
  const b = '예금 B, 2,000원';
  const result = readList('toss-accounts', { maxScrolls: 4 },
    [[a, 400], [b, 600]], [[a, 150], [b, 500]], [[b, 700]], [], [[b, 400]],
  );
  assert.deepEqual(result.accounts.map((row) => row.rawLabel), [a, b, a, b, b, b]);
});

test('kakao-chats applies the limit after keeping rooms with the same name and displayed day', () => {
  const result = readList('kakao-chats', { limit: 2 }, [
    ['모임, 공지, 어제', 160], ['모임, 일정, 어제, 읽지 않은 메시지 3', 280], ['동아리, 소식, 12월 1일', 400],
  ]);
  assert.deepEqual(result.chats.map((c) => [c.room, c.unreadCount]), [['모임', 0], ['모임', 3]]);
});

test('kakao-chats matches the normalized full label across a scroll before applying the limit', () => {
  const result = readList('kakao-chats', { limit: 3 },
    [['모임, 공지, 어제', 150], ['모임, 일정, 어제, 읽지 않은 메시지 3', 490]],
    [['모임,   일정, 어제, 읽지 않은 메시지 3', 190], ['모임, 자료, 어제, 읽지 않은 메시지 1', 650]],
  );
  assert.deepEqual(result.chats.map((c) => c.unreadCount), [0, 3, 1]);
});

test('kakao-chats does not match different messages just because the room and day match across pages', () => {
  const result = readList('kakao-chats', {}, [['모임, 공지, 어제', 490]], [['모임, 일정, 어제', 190]]);
  assert.deepEqual(result.chats.map((c) => c.lastMessage), ['공지', '일정']);
});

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
  assert.ok(outputs.scrolls <= 3);
  assert.ok(scrollCalls() <= 3);
});

test('toss-transactions keeps a new identical purchase that lands next to the overlap (scroll distance breaks the tie)', () => {
  const home = makeReading([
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
  const home = makeReading([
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
