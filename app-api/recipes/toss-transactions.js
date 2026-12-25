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

const TOP_Y = 120; // rows above this sit under the app's top bar and are not read
const newTransactions = createListReader(TOP_Y);
const transactions = [];
let scrolls = 0;

for (;;) {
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
    const amountNum = Number(wm[1].replace(/[\s,]/g, ''));
    const merchant = text
      .replace(WON_RE, '')
      .replace(DATE_RE, '')
      .replace(/[,\s]+$/g, '')
      .replace(/^[,\s]+/g, '')
      .trim();

    rows.push({
      y: el.frame.y,
      h: el.frame.h,
      item: {
        date: dm ? dm[1] : pageDate,
        merchant: merchant || text,
        amount: Number.isFinite(amountNum) ? amountNum : null,
        amountText: `${wm[1].replace(/\s+/g, '')}원`,
        rawLabel: text,
      },
    });
  }
  const added = newTransactions(rows, screenSize(cur).height, pageDate);
  transactions.push(...added.slice(0, limit - transactions.length));
  const stuck = rows.length > 0 && added.length === 0 && !newTransactions.isHolding();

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
