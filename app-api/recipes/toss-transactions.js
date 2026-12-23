// 토스 앱(읽기 전용)에서 이번 달 소비 또는 특정 계좌의 거래 내역을 JSON으로 읽습니다
const account = typeof args.account === 'string' ? args.account.trim() : '';
const limit = Math.max(1, Math.min(40, Number(args.limit) || 20));
const maxScrolls = Math.max(0, Math.min(8, args.maxScrolls !== undefined ? Number(args.maxScrolls) : 3));
const unlockTimeoutMs = Math.max(2000, Math.min(30000, Number(args.unlockTimeoutMs) || 12000));
const app = typeof args.app === 'string' && args.app.trim() ? args.app.trim() : 'com.vivarepublica.cash';

const WON_RE = /([+-]?\s*[0-9]{1,3}(?:,[0-9]{3})+|[+-]?\s*[0-9]+)\s*원/;
const DATE_RE = /(\d{1,2}월\s*\d{1,2}일|\d{4}\.\d{1,2}\.\d{1,2}|오늘|어제)/;
const SUMMARY_RE = /^(이번\s*달\s*쓴\s*금액|총\s*소비|잔액|총\s*잔액|합계)/;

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

// A sticky heading can move independently of its transactions, or end a page
// before its first charge appears. Carry its date in screen order across reads.
let headerDate = null;
const { items: transactions, scrolls } = readScrollingList({
  maxScrolls,
  limit,
  top: 120, // rows above this sit under the app's top bar
  parseRow(rawLabel) {
    const dm = rawLabel.match(DATE_RE);
    const wm = rawLabel.match(WON_RE);
    if (!wm) {
      if (dm && rawLabel.length <= 20) headerDate = dm[1];
      return null;
    }
    if (SUMMARY_RE.test(rawLabel)) return null;

    const amount = Number(wm[1].replace(/[\s,]/g, ''));
    const merchant = rawLabel
      .replace(WON_RE, '')
      .replace(DATE_RE, '')
      .replace(/[,\s]+$/g, '')
      .replace(/^[,\s]+/g, '')
      .trim();
    return {
      date: dm ? dm[1] : headerDate,
      merchant: merchant || rawLabel,
      amount: Number.isFinite(amount) ? amount : null,
      amountText: `${wm[1].replace(/\s+/g, '')}원`,
      rawLabel,
    };
  },
});

log(`토스 거래/소비 내역 ${transactions.length}건 읽기 완료 (읽기 전용)`);
return {
  app: 'toss',
  readOnly: true,
  account: account || openedTarget,
  count: transactions.length,
  scrolls,
  transactions,
};
