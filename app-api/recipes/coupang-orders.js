// 쿠팡 앱의 마이쿠팡 > 주문목록(읽기 전용)에서 최근 주문 내역을 JSON으로 읽습니다
const limit = Math.max(1, Math.min(20, Number(args.limit) || 10));
const maxScrolls = Math.max(0, Math.min(6, args.maxScrolls !== undefined ? Number(args.maxScrolls) : 2));
const app = typeof args.app === 'string' && args.app.trim() ? args.app.trim() : 'com.coupang.Coupang';

const DATE_RE = /20\d{2}\.\s*\d{1,2}\.\s*\d{1,2}/;
const PRICE_RE = /([0-9]{1,3}(?:,[0-9]{3})+|[0-9]{3,})\s*원/;
const STATUS_RE = /(배송완료|배송중|배송준비중|결제완료|상품준비중|취소완료|반품완료)/;

function tryTap(pattern) {
  const screen = read();
  const hit = (screen.elements || []).find(
    (e) => e.on_screen !== false && e.frame && typeof e.label === 'string' && pattern.test(e.label.trim()),
  );
  if (!hit) return false;
  tap(centerOf(hit), { timeout_ms: 0 });
  sleep(700);
  return true;
}

launch(app, { restart: args.restart === true || args.restart === 'true' });
sleep(700);

// Open My Coupang tab (labeled or 4th bottom tab on iOS), then Order History.
if (!tryTap(/^(마이쿠팡|마이페이지|My 쿠팡)$/)) {
  const s = read({ full: true });
  const { width: sw, height: sh } = screenSize(s);
  const tabs = (s.elements || [])
    .filter((e) => e.on_screen !== false && e.frame && e.role === 'tab' && e.frame.y > sh - 120)
    .sort((a, b) => a.frame.x - b.frame.x);
  if (tabs.length >= 4) {
    tap(centerOf(tabs[3]), { timeout_ms: 0 });
    sleep(700);
  } else if (sw > 0) {
    tap({ x: Math.round(sw * 0.7), y: Math.round(sh - 56) }, { timeout_ms: 0 });
    sleep(700);
  }
}
tryTap(/^(주문목록|주문 내역|주문·배송)$/);

const { items: orders, scrolls } = readScrollingList({
  maxScrolls,
  limit,
  delayMs: 400,
  parseRow(rawLabel) {
    const dm = rawLabel.match(DATE_RE);
    const date = dm ? dm[0].replace(/\s+/g, '') : null;
    const pm = rawLabel.match(PRICE_RE);
    const sm = rawLabel.match(STATUS_RE);
    if (!pm && !sm) return date ? { rawLabel, date, isHeader: true } : null;
    return {
      date,
      status: sm ? sm[1] : null,
      price: pm ? Number(pm[1].replace(/,/g, '')) : null,
      priceText: pm ? `${pm[1]}원` : null,
      rawLabel,
    };
  },
});

log(`쿠팡 주문 내역 ${orders.length}건 조회 완료`);
return {
  app: 'coupang',
  count: orders.length,
  scrolls,
  orders,
};
