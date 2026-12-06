// 쿠팡에서 상품을 열고 상세 정보(가격·로켓배송·도착예정·판매자·평점)를 JSON으로 읽습니다
const query = typeof args.query === 'string' ? args.query.trim() : '';
const titleContains = typeof args.titleContains === 'string' ? args.titleContains.trim() : '';
const position = Math.max(1, Number(args.position) || 1);
const maxScrolls = Math.max(0, Math.min(6, args.maxScrolls !== undefined ? Number(args.maxScrolls) : 2));
const app = typeof args.app === 'string' && args.app.trim() ? args.app.trim() : 'com.coupang.Coupang';

const PRICE_RE = /([0-9]{1,3}(?:,[0-9]{3})+|[0-9]{3,})\s*원/;
const RATING_RE = /(?:별점|평점)?\s*([0-5]\.[0-9])\s*(?:점)?/;
const REVIEW_RE = /\(([0-9,]+)\)|([0-9,]+)\s*개\s*상품평|리뷰\s*([0-9,]+)/;

function centerOf(el) {
  return { x: Math.round(el.frame.x + el.frame.w / 2), y: Math.round(el.frame.y + el.frame.h / 2) };
}

function findSearchTrigger(elements) {
  return (
    elements.find((e) => e.on_screen !== false && e.frame && (e.role === 'search_field' || e.role === 'text_field') && e.frame.y < 240) ||
    elements.find((e) => e.on_screen !== false && e.frame && e.frame.y < 240 && typeof e.label === 'string' && /쿠팡에서 검색|검색/.test(e.label))
  );
}

launch(app, { restart: args.restart === true || args.restart === 'true' });
sleep(700);

if (query) {
  const s = read();
  const trigger = findSearchTrigger(s.elements || []);
  if (!trigger) throw new Error('쿠팡 검색창을 찾을 수 없습니다');
  tap(centerOf(trigger), { timeout_ms: 0 });
  sleep(350);
  type(query, { clear: true, submit: true });
  sleep(1500);
}

// Pick target product card from the current list if query or position/titleContains was requested.
const listScreen = read();
const cards = (listScreen.elements || [])
  .filter((e) => e.on_screen !== false && e.frame && e.frame.y >= 110 && typeof e.label === 'string' && PRICE_RE.test(e.label))
  .sort((a, b) => a.frame.y - b.frame.y || a.frame.x - b.frame.x);

const openResult = args.openResult !== false && args.openResult !== 'false';
if (cards.length > 0 && (query || titleContains || openResult)) {
  let target = null;
  if (titleContains) {
    target = cards.find((c) => c.label.toLowerCase().includes(titleContains.toLowerCase()));
  }
  if (!target) {
    target = cards[Math.min(position - 1, cards.length - 1)];
  }
  if (target) {
    tap(centerOf(target), { timeout_ms: 0 });
    sleep(1200);
  }
}

const collected = [];
const seenText = new Set();
let scrolls = 0;

for (;;) {
  const cur = read();
  const els = (cur.elements || [])
    .filter((e) => e.on_screen !== false && typeof e.label === 'string' && e.label.trim() !== '')
    .sort((a, b) => (a.frame ? a.frame.y : 0) - (b.frame ? b.frame.y : 0));
  for (const el of els) {
    const txt = el.label.trim();
    if (!seenText.has(txt)) {
      seenText.add(txt);
      collected.push(txt);
    }
  }
  if (scrolls >= maxScrolls) break;
  const moved = scroll('down');
  scrolls += 1;
  if (!moved.screen_changed) break;
  sleep(350);
}

const joined = collected.join('\n');
const priceMatch = joined.match(PRICE_RE);
const ratingMatch = joined.match(RATING_RE);
const reviewMatch = joined.match(REVIEW_RE);
const deliveryLine = collected.find((l) => /도착\s*보장|도착\s*예정|내일|모레|무료배송|배송비/.test(l)) || null;
const sellerLine = collected.find((l) => /판매자|로켓배송|쿠팡\(주\)/.test(l)) || null;
const stockLine = collected.find((l) => /품절|일시품절|재고|남음/.test(l)) || null;
const titleLine =
  collected.find((l) => l.length >= 8 && !PRICE_RE.test(l) && !/^(뒤로|공유|검색|장바구니|홈|찜)$/.test(l)) ||
  collected[0] ||
  null;

return {
  app: 'coupang',
  title: titleLine,
  price: priceMatch ? Number(priceMatch[1].replace(/,/g, '')) : null,
  priceText: priceMatch ? `${priceMatch[1]}원` : null,
  rocket: /로켓배송|로켓와우|로켓프레시|로켓직구/.test(joined),
  delivery: deliveryLine,
  seller: sellerLine,
  stock: stockLine ? (/품절/.test(stockLine) ? 'out_of_stock' : stockLine) : 'in_stock',
  rating: ratingMatch ? Number(ratingMatch[1]) : null,
  reviewCount: reviewMatch ? Number((reviewMatch[1] || reviewMatch[2] || reviewMatch[3]).replace(/,/g, '')) : null,
  lines: collected.slice(0, 40),
};
