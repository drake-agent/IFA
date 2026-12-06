// 쿠팡 앱에서 상품을 검색하고 결과 목록(상품명·가격·배송·평점·광고 여부)을 JSON으로 반환합니다
const query = typeof args.query === 'string' ? args.query.trim() : '';
if (!query) {
  throw new Error('args.query is required');
}
const limit = Math.max(1, Math.min(30, Number(args.limit) || 10));
const maxScrolls = Math.max(0, Math.min(8, args.maxScrolls !== undefined ? Number(args.maxScrolls) : 2));
const app = typeof args.app === 'string' && args.app.trim() ? args.app.trim() : 'com.coupang.Coupang';
const restart = args.restart === true || args.restart === 'true';

const DISMISS_LABELS = ['닫기', '오늘 하루 보지 않기', '오늘 그만 보기', '나중에', '다음에', '건너뛰기', '괜찮아요', 'Close', 'Not now'];
const PRICE_RE = /([0-9]{1,3}(?:,[0-9]{3})+|[0-9]{3,})\s*원/;
const RATING_RE = /(?:별점|평점)?\s*([0-5]\.[0-9])\s*(?:점)?/;
const REVIEW_RE = /\(([0-9,]+)\)|리뷰\s*([0-9,]+)/;

function cleanText(s) {
  return String(s || '')
    .replace(/\uFFFC/g, '')
    .replace(/\s+/g, ' ')
    .replace(/\s+,/g, ',')
    .replace(/,\s*$/g, '')
    .trim();
}

function screenSize(s) {
  return {
    width: (s && s.screen && s.screen.width) || (s && s.width) || 390,
    height: (s && s.screen && s.screen.height) || (s && s.height) || 844,
  };
}

function centerOf(el) {
  return { x: Math.round(el.frame.x + el.frame.w / 2), y: Math.round(el.frame.y + el.frame.h / 2) };
}

function dismissPopups() {
  const screen = read({ full: true });
  const els = screen.elements || [];
  for (const label of DISMISS_LABELS) {
    const hit = els.find(
      (e) =>
        e.on_screen !== false &&
        e.frame &&
        (e.role === 'button' || (e.traits || []).includes('button')) &&
        typeof e.label === 'string' &&
        e.label.trim() === label,
    );
    if (hit) {
      log(`팝업 닫기: ${label}`);
      try {
        tap(centerOf(hit), { timeout_ms: 0 });
        sleep(400);
        return true;
      } catch (e) {
        if (e && e.outcome === 'unknown') throw e;
      }
    }
  }
  return false;
}

function findSearchTrigger(elements) {
  return (
    elements.find((e) => e.on_screen !== false && e.frame && e.identifier === 'CenterSearchTextField') ||
    elements.find(
      (e) =>
        e.on_screen !== false &&
        e.frame &&
        (e.role === 'search_field' || e.role === 'text_field') &&
        e.frame.y < 240,
    ) ||
    elements.find(
      (e) =>
        e.on_screen !== false &&
        e.frame &&
        e.frame.y < 240 &&
        typeof e.label === 'string' &&
        /쿠팡에서 검색|검색어|검색/.test(e.label),
    )
  );
}

function parsePrice(text) {
  const m = text.match(PRICE_RE);
  if (!m) return null;
  const amount = Number(m[1].replace(/,/g, ''));
  return Number.isFinite(amount) ? { amount, text: `${m[1]}원` } : null;
}

// Parse Coupang's real iOS structured `rds.product.*` grid/list elements.
function collectStructuredRdsProducts(screen, seen, out) {
  const { width, height } = screenSize(screen);
  const els = (screen.elements || []).filter((e) => e.on_screen !== false && e.frame && e.frame.y >= 110 && e.frame.y <= height - 70);
  const titles = els
    .filter((e) => e.identifier === 'rds.product.title.label' && typeof e.label === 'string' && e.label.trim())
    .sort((a, b) => a.frame.y - b.frame.y || a.frame.x - b.frame.x);

  if (titles.length === 0) return false;

  const midX = width / 2;
  const colOf = (el) => (el.frame.x + el.frame.w / 2 < midX ? 0 : 1);

  for (const titleEl of titles) {
    if (out.length >= limit) break;
    const col = colOf(titleEl);
    const sameColTitles = titles.filter((t) => colOf(t) === col && t.frame.y > titleEl.frame.y);
    const yStart = titleEl.frame.y - 8;
    const yEnd = sameColTitles.length > 0 ? sameColTitles[0].frame.y - 8 : Math.min(height - 70, titleEl.frame.y + 210);

    const cardEls = els.filter((e) => {
      if (e.frame.y < yStart || e.frame.y > yEnd) return false;
      // Full-width list view vs 2-column grid view.
      return titleEl.frame.w > width * 0.65 || colOf(e) === col;
    });

    const priceEls = cardEls.filter(
      (e) => e.identifier === 'rds.product.price.view' && typeof e.label === 'string' && PRICE_RE.test(e.label) && !/\(100|당\s*\d/.test(e.label),
    );
    // Main sale price has the largest font box height (e.g. h=24 vs strikeout h=14.3).
    priceEls.sort((a, b) => (b.frame.h || 0) - (a.frame.h || 0) || b.frame.y - a.frame.y);
    const mainPrice = priceEls[0] ? parsePrice(priceEls[0].label) : null;

    const pddEl = cardEls.find((e) => e.identifier === 'rds.product.pdd' && typeof e.label === 'string');
    const starEl = cardEls.find((e) => e.identifier === 'rds.starrating' && typeof e.label === 'string');
    // Skip promo/comparison banners that have neither price nor rating.
    if (!mainPrice && !starEl) continue;

    const adEl = cardEls.find((e) => typeof e.label === 'string' && /^(광고|AD)$/.test(cleanText(e.label)));
    const rocketText = cardEls.map((e) => e.label || '').join(' ');

    const title = cleanText(titleEl.label);
    const key = `${title.slice(0, 48)}|${mainPrice ? mainPrice.text : ''}`;
    if (seen.has(key)) continue;
    seen.add(key);

    const ratingMatch = starEl ? starEl.label.match(RATING_RE) : null;
    const reviewMatch = starEl ? starEl.label.match(REVIEW_RE) : null;
    const delivery = pddEl ? cleanText(pddEl.label) : null;

    out.push({
      position: out.length + 1,
      title,
      price: mainPrice ? mainPrice.amount : null,
      priceText: mainPrice ? mainPrice.text : null,
      rocket: /로켓|새벽\s*도착|오늘.*도착|내일.*도착/.test(`${rocketText} ${delivery || ''}`),
      delivery,
      rating: ratingMatch ? Number(ratingMatch[1]) : null,
      reviewCount: reviewMatch ? Number((reviewMatch[1] || reviewMatch[2]).replace(/,/g, '')) : null,
      sponsored: Boolean(adEl),
    });
  }
  return true;
}

function parseCardText(raw) {
  const clean = cleanText(raw);
  const price = parsePrice(clean);
  const ratingMatch = clean.match(RATING_RE);
  const reviewMatch = clean.match(REVIEW_RE);
  const rocket = /로켓배송|로켓와우|로켓프레시|로켓직구/.test(clean);
  const ad = /(^|\s)(광고|AD)(\s|,|$)/.test(clean);

  let title = clean;
  if (price) {
    const idx = title.indexOf(price.text);
    if (idx > 0) title = title.slice(0, idx);
  }
  title = title
    .replace(/^(광고|AD)[,\s]*/i, '')
    .replace(/,?\s*\d{1,2}%\s*할인.*$/, '')
    .replace(/,?\s*(로켓배송|로켓와우|로켓프레시|로켓직구).*$/, '')
    .replace(/[,\s]+$/, '')
    .trim();

  return {
    title: title || clean.slice(0, 100),
    price: price ? price.amount : null,
    priceText: price ? price.text : null,
    rocket,
    delivery: null,
    rating: ratingMatch ? Number(ratingMatch[1]) : null,
    reviewCount: reviewMatch ? Number((reviewMatch[1] || reviewMatch[2]).replace(/,/g, '')) : null,
    sponsored: ad,
    rawLabel: clean,
  };
}

function collectFallbackProducts(screen, seen, out) {
  const { height } = screenSize(screen);
  const els = (screen.elements || [])
    .filter((e) => e.on_screen !== false && e.frame && e.frame.y >= 110 && e.frame.y <= height - 70)
    .filter((e) => typeof e.label === 'string' && e.label.trim().length >= 6)
    .sort((a, b) => a.frame.y - b.frame.y || a.frame.x - b.frame.x);

  for (const el of els) {
    if (out.length >= limit) break;
    const text = el.label.trim();
    if (!PRICE_RE.test(text)) continue;
    if (/^(필터|정렬|쿠팡랭킹순|낮은가격순|높은가격순|판매량순)$/.test(text)) continue;
    const parsed = parseCardText(text);
    const key = `${parsed.title.slice(0, 48)}|${parsed.priceText || ''}`;
    if (seen.has(key)) continue;
    seen.add(key);
    out.push({
      position: out.length + 1,
      title: parsed.title,
      price: parsed.price,
      priceText: parsed.priceText,
      rocket: parsed.rocket,
      delivery: parsed.delivery,
      rating: parsed.rating,
      reviewCount: parsed.reviewCount,
      sponsored: parsed.sponsored,
      rawLabel: parsed.rawLabel,
    });
  }
}

launch(app, { restart });
sleep(800);
dismissPopups();

let screen = read({ full: true });
let searchEl = findSearchTrigger(screen.elements || []);
if (!searchEl) {
  dismissPopups();
  screen = read({ full: true });
  searchEl = findSearchTrigger(screen.elements || []);
}
if (!searchEl) {
  throw new Error('쿠팡 검색창을 찾을 수 없습니다 (ifa read --full로 셀렉터를 확인하세요)');
}

tap(centerOf(searchEl), { timeout_ms: 0 });
sleep(400);

screen = read({ full: true });
const activeField = (screen.elements || []).find(
  (e) =>
    e.on_screen !== false &&
    e.frame &&
    (e.identifier === 'CenterSearchTextField' || e.role === 'search_field' || e.role === 'text_field') &&
    e.frame.y < 220,
);
if (activeField) {
  tap(centerOf(activeField), { timeout_ms: 0 });
  sleep(200);
}

// Type with submit=false first so Coupang's autocomplete replaces "구매했던 상품" chips,
// then submit via Return (keeps IFA's money guard 100% intact).
type(query, { clear: true, submit: false });
sleep(500);
if (typeof key === 'function') {
  key('Return');
} else {
  type(query, { clear: true, submit: true });
}
sleep(1500);
dismissPopups();

const results = [];
const seen = new Set();
let scrolls = 0;

for (;;) {
  const cur = read({ full: true });
  const structured = collectStructuredRdsProducts(cur, seen, results);
  if (!structured) {
    collectFallbackProducts(cur, seen, results);
  }
  if (results.length >= limit || scrolls >= maxScrolls) break;
  const moved = scroll('down');
  scrolls += 1;
  if (!moved.screen_changed) break;
  sleep(450);
}

log(`쿠팡 "${query}" 검색 완료: ${results.length}건 (스크롤 ${scrolls}회)`);
return {
  app: 'coupang',
  query,
  count: results.length,
  scrolls,
  results,
};
