// 토스 앱(읽기 전용)에서 계좌·자산 잔액 목록을 JSON으로 읽습니다 (송금·결제 조작 없음)
const maxScrolls = Math.max(0, Math.min(6, args.maxScrolls !== undefined ? Number(args.maxScrolls) : 3));
const unlockTimeoutMs = Math.max(2000, Math.min(30000, Number(args.unlockTimeoutMs) || 12000));
const app = typeof args.app === 'string' && args.app.trim() ? args.app.trim() : 'com.vivarepublica.cash';

const WON_RE = /(-?[0-9]{1,3}(?:,[0-9]{3})+|-?[0-9]+)\s*원/;
const SKIP_LABELS = /^(송금|이체|채우기|보내기|결제|홈|혜택|토스페이|주식|전체)$/;

function parseAccountLabel(raw) {
  const clean = raw.replace(/\s+/g, ' ').trim();
  const m = clean.match(WON_RE);
  if (!m) return null;
  const amount = Number(m[1].replace(/,/g, ''));
  const name = clean
    .replace(WON_RE, '')
    .replace(/\b(송금|채우기|이체|복사)\b/g, '')
    .replace(/[,\s]+$/g, '')
    .replace(/^[,\s]+/g, '')
    .trim();
  return {
    name: name || '계좌/자산',
    balance: Number.isFinite(amount) ? amount : null,
    balanceText: `${m[1]}원`,
    rawLabel: clean,
  };
}

launch(app, { restart: args.restart === true || args.restart === 'true' });

// Wait through Face ID / passcode screen if Toss asks for authentication.
waitFor(
  { label_regex: '원|홈|자산|계좌|소비' },
  { timeout_ms: unlockTimeoutMs, hint: '토스 잠금(Face ID/암호)을 폰에서 직접 풀어주세요.' },
);

const accounts = [];
const seen = new Set();
let scrolls = 0;

// Strictly read-only: only read() and vertical scroll('down'), respecting Toss finance guard.
for (;;) {
  const cur = read();
  const els = (cur.elements || [])
    .filter((e) => e.on_screen !== false && e.frame && typeof e.label === 'string' && e.label.trim() !== '')
    .sort((a, b) => a.frame.y - b.frame.y || a.frame.x - b.frame.x);

  for (const el of els) {
    const label = el.label.trim();
    if (SKIP_LABELS.test(label)) continue;
    if (!WON_RE.test(label)) continue;
    const parsed = parseAccountLabel(label);
    if (!parsed) continue;
    const key = `${parsed.name}|${parsed.balanceText}`;
    if (seen.has(key)) continue;
    seen.add(key);
    accounts.push(parsed);
  }

  if (scrolls >= maxScrolls) break;
  const moved = scroll('down');
  scrolls += 1;
  if (!moved.screen_changed) break;
  sleep(350);
}

log(`토스 자산/계좌 ${accounts.length}건 읽기 완료 (읽기 전용)`);
return {
  app: 'toss',
  readOnly: true,
  count: accounts.length,
  scrolls,
  accounts,
};
