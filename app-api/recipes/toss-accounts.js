// 토스 앱(읽기 전용)에서 계좌·자산 잔액 목록을 JSON으로 읽습니다 (송금·결제 조작 없음)
const maxScrolls = Math.max(0, Math.min(6, args.maxScrolls !== undefined ? Number(args.maxScrolls) : 3));
const unlockTimeoutMs = Math.max(2000, Math.min(30000, Number(args.unlockTimeoutMs) || 12000));
const app = typeof args.app === 'string' && args.app.trim() ? args.app.trim() : 'com.vivarepublica.cash';

const WON_RE = /(-?[0-9]{1,3}(?:,[0-9]{3})+|-?[0-9]+)\s*원/;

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

const { items: accounts, scrolls } = readScrollingList({ maxScrolls, parseRow: parseAccountLabel });

log(`토스 자산/계좌 ${accounts.length}건 읽기 완료 (읽기 전용)`);
return {
  app: 'toss',
  readOnly: true,
  count: accounts.length,
  scrolls,
  accounts,
};
