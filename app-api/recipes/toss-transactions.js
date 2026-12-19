// 토스 앱(읽기 전용)에서 이번 달 소비 또는 특정 계좌의 거래 내역을 JSON으로 읽습니다
const account = typeof args.account === 'string' ? args.account.trim() : '';
const limit = Math.max(1, Math.min(40, Number(args.limit) || 20));
const maxScrolls = Math.max(0, Math.min(8, args.maxScrolls !== undefined ? Number(args.maxScrolls) : 3));
const unlockTimeoutMs = Math.max(2000, Math.min(30000, Number(args.unlockTimeoutMs) || 12000));
const app = typeof args.app === 'string' && args.app.trim() ? args.app.trim() : 'com.vivarepublica.cash';

const WON_RE = /([+-]?\s*[0-9]{1,3}(?:,[0-9]{3})+|[+-]?\s*[0-9]+)\s*원/;
const DATE_RE = /(\d{1,2}월\s*\d{1,2}일|\d{4}\.\d{1,2}\.\d{1,2}|오늘|어제)/;
const SUMMARY_RE = /^(이번\s*달\s*쓴\s*금액|총\s*소비|잔액|총\s*잔액|합계)/;

function centerOf(el) {
  return { x: Math.round(el.frame.x + el.frame.w / 2), y: Math.round(el.frame.y + el.frame.h / 2) };
}

launch(app, { restart: args.restart === true || args.restart === 'true' });

waitFor(
  { label_regex: '원|홈|소비|내역|계좌' },
  { timeout_ms: unlockTimeoutMs, hint: '토스 잠금(Face ID/암호)을 폰에서 직접 풀어주세요.' },
);

// Open named account row or 소비/내역 row (named non-confirming row tap passes finance guard).
const targetPattern = account
  ? new RegExp(account.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'), 'i')
  : /소비|이번\s*달\s*쓴\s*금액|내역/;
let openedTarget = null;
for (let i = 0; i < 3; i += 1) {
  const cur = read();
  const hit = (cur.elements || []).find(
    (e) =>
      e.on_screen !== false &&
      e.frame &&
      typeof e.label === 'string' &&
      targetPattern.test(e.label) &&
      !/송금|이체|결제하기|보내기/.test(e.label),
  );
  if (hit) {
    openedTarget = hit.label.trim();
    tap(centerOf(hit), { timeout_ms: 0 });
    sleep(800);
    break;
  }
  const moved = scroll('down');
  if (!moved.screen_changed) break;
}

if (!openedTarget) {
  throw new Error(`토스에서 "${account || '소비/내역'}" 화면을 찾을 수 없습니다 (홈 화면을 거래 내역으로 오인하지 않도록 중단합니다)`);
}

// Rows still on screen after a scroll reappear at the top of the next page. Each page is an
// ordered list of (date, rawLabel); only rows after the previous-suffix == current-prefix
// overlap are new. Within one page every row is kept, so identical separate purchases both count.
const TOP_Y = 120; // rows above this sit under the app's top bar and are not read

function readPage() {
  const cur = read();
  const els = (cur.elements || [])
    .filter((e) => e.on_screen !== false && e.frame && e.frame.y >= TOP_Y && typeof e.label === 'string' && e.label.trim() !== '')
    .sort((a, b) => a.frame.y - b.frame.y || a.frame.x - b.frame.x);
  const rows = [];
  let pageDate = null; // null until a date header is seen on this page
  for (const el of els) {
    const text = el.label.trim();
    const dm = text.match(DATE_RE);
    if (dm && !WON_RE.test(text) && text.length <= 20) {
      pageDate = dm[1];
      continue;
    }
    if (SUMMARY_RE.test(text)) continue;
    const wm = text.match(WON_RE);
    if (!wm) continue;
    rows.push({ date: dm ? dm[1] : pageDate, text, wm, y: el.frame.y });
  }
  const height = (cur.screen && Number(cur.screen.height)) || 844;
  return { rows, lastHeaderDate: pageDate, height };
}

// Rows above this page's first date header have date null; they match on label alone.
function sameRow(prev, row) {
  return prev.text === row.text && (row.date === null || row.date === prev.date);
}

// When several overlap lengths match (a run of identical rows at the boundary), rank them by:
// 1. The previous-page row just before the overlap must have scrolled out of the read area; a
//    match that leaves it on screen, where nothing was read, ranks lower the lower it leaves it.
// 2. One scroll step drags from 0.68h to 0.32h (src/geometry.rs scroll_step), so rows move up
//    ~0.36h, or less when the list hits its end, never more: a longer shift ranks lower.
// 3. The shift closest to one step.
// A page that did not move is all overlap.
function overlapLength(prevRows, rows, stepShift, slack) {
  const unmoved =
    rows.length === prevRows.length && rows.every((r, i) => sameRow(prevRows[i], r) && Math.abs(prevRows[i].y - r.y) < 4);
  if (unmoved) return rows.length;
  let best = 0;
  let bestScore = null;
  for (let k = Math.min(prevRows.length, rows.length); k > 0; k -= 1) {
    let ok = true;
    let shift = 0;
    for (let i = 0; i < k && ok; i += 1) {
      const prev = prevRows[prevRows.length - k + i];
      ok = sameRow(prev, rows[i]);
      shift += prev.y - rows[i].y;
    }
    if (!ok) continue;
    const step = shift / k;
    const before = prevRows[prevRows.length - k - 1];
    const unreadY = before ? Math.max(TOP_Y, before.y - step) : TOP_Y;
    const score = [unreadY, step > stepShift + slack ? 1 : 0, Math.abs(step - stepShift)];
    if (bestScore === null || lexLess(score, bestScore)) {
      best = k;
      bestScore = score;
    }
  }
  return best;
}

function lexLess(a, b) {
  for (let i = 0; i < a.length; i += 1) if (a[i] !== b[i]) return a[i] < b[i];
  return false;
}

const transactions = [];
let prevRows = [];
let currentDate = null;
let scrolls = 0;

for (;;) {
  const { rows, lastHeaderDate, height } = readPage();
  const overlap = overlapLength(prevRows, rows, 0.36 * height, 0.01 * height);
  for (let i = 0; i < rows.length; i += 1) {
    const row = rows[i];
    if (i < overlap) row.date = prevRows[prevRows.length - overlap + i].date;
    else if (row.date === null) row.date = currentDate;
    currentDate = row.date;
    if (i < overlap || transactions.length >= limit) continue;

    const amountNum = Number(row.wm[1].replace(/[\s,]/g, ''));
    const merchant = row.text
      .replace(WON_RE, '')
      .replace(DATE_RE, '')
      .replace(/[,\s]+$/g, '')
      .replace(/^[,\s]+/g, '')
      .trim();

    transactions.push({
      date: row.date,
      merchant: merchant || row.text,
      amount: Number.isFinite(amountNum) ? amountNum : null,
      amountText: `${row.wm[1].replace(/\s+/g, '')}원`,
      rawLabel: row.text,
    });
  }
  if (lastHeaderDate !== null) currentDate = lastHeaderDate; // a header below the last row
  // A page made only of already-read rows means the list did not move: stop.
  const stuck = rows.length > 0 && overlap === rows.length;
  if (rows.length > 0) prevRows = rows;

  if (transactions.length >= limit || scrolls >= maxScrolls || stuck) break;
  const moved = scroll('down');
  scrolls += 1;
  if (!moved.screen_changed) break;
  sleep(350);
}

log(`토스 거래/소비 내역 ${transactions.length}건 읽기 완료 (읽기 전용)`);
return {
  app: 'toss',
  readOnly: true,
  account: account || openedTarget,
  count: transactions.length,
  scrolls,
  transactions,
};
