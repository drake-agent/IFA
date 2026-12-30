// Read the Korean Naver Pay web view. The companion runner checkpoints one month per invocation.
const BUNDLE = 'com.naverfin.payapp';
const began = Date.now();
const MONTH = /^(?:(\d{4})년\s*)?(\d{1,2})월(?:\s*(?:사용금액|이용금액|조회))?$/;
const PREV = /^이전 (?:월|달) 조회$/;
const DATE = /^(?:거래|이용|승인)일자$/;
const SHOP = /^(?:거래처|가맹점)$/;
const CARD = /^(.+?)\s+[\d,]+\s*원\s+(?:상세로 이동|자세히 보기)$/;
const EMPTY = /(?:사용|이용|거래|조회|결제)\s*내역이?\s*(?:없|존재하지 않)/;
const pad = n => String(n).padStart(2, '0');
const today = new Date(Date.now() + 9 * 3600000).toISOString().slice(0, 7);
function prior(month) {
  const [y, m] = month.split('-').map(Number);
  return m === 1 ? (y - 1) + '-12' : y + '-' + pad(m - 1);
}
function range() {
  const count = Number(args.months ?? 1);
  if (!Number.isInteger(count) || count < 1 || count > 12) throw Error('Expected months=1..12');
  const to = args.to ?? today;
  const from = args.from ?? Array.from({ length: count - 1 }).reduce(prior, to);
  if (![from, to].every(m => /^\d{4}-(0[1-9]|1[0-2])$/.test(m)) || from > to || to > today) {
    throw Error('Expected a past or current YYYY-MM range');
  }
  const months = [];
  for (let m = to; m >= from; m = prior(m)) {
    if (months.length >= 12) throw Error('Read at most twelve months at a time');
    months.push(m);
  }
  return months;
}
const months = range();
const waits = { prompts: 0 };
const timeout = 600000;
const waitingForOwner = Error('Waiting for owner');
const find = (p, role, re) => p.rows.find(e => e.role === role && re.test(e.label));
const assets = p => find(p, 'header', /자산홈$/) && find(p, 'tab', /^소비$/);
const monthButton = p => find(p, 'button', MONTH);
const cardPage = p => monthButton(p) && find(p, 'button', PREV);
const notice = p => p.rows.find(e => e.role === 'button' && e.label === '창닫기' &&
  centerOf(e).x > p.width * 0.65 && centerOf(e).y < p.height * 0.25);
const home = p => find(p, 'header', /^내 자산$/);
const back = p => find(p, 'button', /^뒤로\s*가기$|^뒤로$/);
const text = s => s.replace(/\s+/g, ' ').trim();
function page(initial) {
  let deadline;
  for (;;) {
    const r = initial?.elements ? initial : read();
    initial = null;
    const rows = r.elements.filter(e => e.on_screen !== false && e.frame && e.label?.trim());
    if (rows.some(e => /잠시 후 다시|접근이? 제한|요청이 많|비정상적인 접근|이용이 제한|일시적으로 차단|너무 많은 요청/.test(e.label))) {
      throw Error('Naver Pay requested a pause');
    }
    const challenge = rows.some(e => /비밀번호\s*(?:입력|인증)|비밀번호를\s*입력|Face ID|잠금 해제/.test(e.label));
    if (pid && r.apps?.[0]?.pid === pid && !challenge) {
      return { rows, ...screenSize(r) };
    }
    if (args.checkpoint && (challenge || !r.apps?.[0]?.name && r.apps?.[0]?.pid !== pid)) throw waitingForOwner;
    if (!deadline) {
      waits.prompts++;
      deadline = Date.now() + timeout;
      log('Waiting for authentication on the phone');
    }
    if (Date.now() >= deadline) throw Error('Waiting for authentication timed out');
    sleep(2000);
  }
}
function wait(p, check, message) {
  for (let i = 0; i < 10; i++) {
    if (check(p)) return p;
    sleep(400);
    p = page();
  }
  throw Error(message);
}
function press(p, e, top = 0) {
  if (!e || e.enabled === false || centerOf(e).y <= top || centerOf(e).y >= p.height ||
      p.rows.filter(x => x.role === e.role && x.label === e.label).length !== 1 ||
      /송금|결제|충전|신청|동의|연결|확인|인증|비밀번호/.test(e.label)) {
    throw Error('Expected a unique visible navigation target');
  }
  const result = tap({ role: e.role, label: e.label }, { timeout_ms: 0 });
  if (result.verified === false) throw Error('Unverified navigation');
  return page(result);
}
function move() {
  const result = scroll('down');
  if (result.verified === false) throw Error('Unverified scroll');
  sleep(350);
  return page();
}
function returnToAssets(p) {
  return wait(press(p, back(p)), assets, 'Did not return to assets');
}
function openAssets(p) {
  const list = q => find(q, 'link', SHOP) && find(q, 'link', /^이용금액$/);
  p = wait(p, q => notice(q) || assets(q) || home(q) || cardPage(q) || list(q), 'Unknown Naver Pay page');
  if (notice(p)) p = wait(press(p, notice(p)), q => !notice(q) && (home(q) || assets(q)), 'Notice still visible');
  if (assets(p)) return p;
  if (cardPage(p) || list(p)) return returnToAssets(p);
  const heading = home(p);
  const target = p.rows.find(e => ['text', 'link', 'button'].includes(e.role) &&
    e.label === '전체보기' && centerOf(e).x > centerOf(heading).x &&
    Math.abs(centerOf(e).y - centerOf(heading).y) < 30);
  return wait(press(p, target), assets, 'Did not reach assets');
}
function cardRows(p) {
  const start = find(p, 'header', /^소비$/)?.frame.y ?? 0;
  const end = find(p, 'link', /^결제\s*예정/)?.frame.y ?? p.height;
  return p.rows.filter(e => e.role === 'button' && CARD.test(e.label) && e.frame.y > start && e.frame.y < end)
    .sort((a, b) => a.frame.y - b.frame.y);
}
function spending(p) {
  if (!assets(p)) throw Error('Expected assets');
  const aligned = q => assets(q) && find(q, 'header', /^소비$/)?.frame.y >= 164 &&
    find(q, 'link', /^카드\s+[\d,]+원/) && cardRows(q).length;
  if (!aligned(p)) {
    p = press(p, assets(p));
    sleep(650);
    p = wait(page(), aligned, 'Spending section did not settle');
  }
  return p;
}
function catalog(p, target) {
  p = spending(p);
  const names = [];
  for (let i = 0; i < 20 && assets(p); i++) {
    const rows = cardRows(p);
    for (const e of rows) {
      const name = e.label.match(CARD)[1];
      if (rows.filter(x => x.label.match(CARD)[1] === name).length !== 1) throw Error('Ambiguous card name');
      if (!names.includes(name)) names.push(name);
      if (target === name && e.frame.y > 164 && e.frame.y + e.frame.h < p.height * 0.91) {
        return wait(press(p, e, 164), cardPage, 'Card did not open');
      }
    }
    if (find(p, 'link', /^결제\s*예정/) || find(p, 'header', /^대출$/)) break;
    p = move();
  }
  if (target || !names.length || !assets(p)) throw Error('Card unavailable');
  return names;
}

function money(label) {
  const m = label?.trim().match(/^([+−-]?\s*\d+(?:,\d{3})*(?:\.\d+)?)\s*(원|[A-Z]{3})$/);
  if (!m) return null;
  const amount = Number(m[1].replace(/[\s,]/g, '').replace('−', '-'));
  if (!Number.isFinite(amount)) return null;
  return { amount, currency: m[2] === '원' ? 'KRW' : m[2] };
}
function dateOf(s, month) {
  const m = s?.match(/^(?:(\d{4})[.-])?(\d{1,2})[.-](\d{1,2})$/);
  if (!m || (m[1] && m[1] !== month.slice(0, 4)) || pad(m[2]) !== month.slice(5)) return null;
  const iso = month + '-' + pad(m[3]);
  const d = new Date(iso);
  return Number.isFinite(d.getTime()) && d.toISOString().startsWith(iso) ? iso : null;
}
// WebKit gives each field and its value nearly the same origin. On a
// repeated day the date moves onto the merchant, so use tree order too.
function payments(p, month) {
  const links = p.rows.filter(e => e.role === 'link');
  const entries = [];
  let partial = false;
  const edge = back(p)?.frame.y ?? p.height;
  const fields = links.filter(e => DATE.test(e.label) || SHOP.test(e.label) || e.label === '이용금액');
  const starts = [];
  for (const e of fields.sort((a, b) => a.frame.y - b.frame.y)) {
    if (!starts.length || e.frame.y - starts.at(-1) > 10) starts.push(e.frame.y);
  }
  for (const y of starts) {
    if (y < 8 || y + 65 > edge) continue;
    const band = links.filter(e => e.frame.y >= y - 2 && e.frame.y < y + 45);
    const row = band.slice(band.findIndex(e => DATE.test(e.label) || SHOP.test(e.label) || e.label === '이용금액'));
    const value = re => {
      const i = row.findIndex(e => re.test(e.label));
      if (i < 0) return null;
      const a = row[i].frame;
      const b = row[i + 1];
      return b && Math.abs(b.frame.x - a.x - 1) <= 3 && Math.abs(b.frame.y - a.y - 1) <= 3 ? text(b.label) : null;
    };
    const merchant = value(SHOP);
    const paid = money(value(/^이용금액$/));
    if (!merchant || !paid) { partial = true; continue; }
    const date = dateOf(value(DATE), month);
    const time = value(/^승인시간$/)?.match(/^(?:[01]\d|2[0-3]):[0-5]\d$/)?.[0] ?? null;
    const labels = row.map(e => text(e.label));
    const installment = labels.find(s => /^(일시불|(?:무이자\s*)?(?:할부\s*)?\d+\s*개월)$/.test(s)) ?? null;
    const status = labels.filter(s => s !== merchant).join(' ');
    const kind = /취소/.test(status) ? 'cancelled' : /환불|환급/.test(status) || paid.amount < 0 ? 'refund' : 'purchase';
    const rawLabel = labels.join(' | ');
    if (!date) partial = true;
    entries.push({ y, item: { date, time, merchant, ...paid, installment, kind, rawLabel } });
  }
  return { entries, partial };
}
function shown(p, m) {
  const match = monthButton(p)?.label.match(MONTH);
  return match && (!match[1] || match[1] === m.slice(0, 4)) && pad(match[2]) === m.slice(5);
}
function checkCard(p, name, month) {
  if (!cardPage(p) || !shown(p, month) || !p.rows.some(e => e.role === 'link' && e.label === name)) {
    throw Error('Card identity or month not verified');
  }
}
function previous(p, name, month) {
  checkCard(p, name, month);
  const e = find(p, 'button', PREV);
  if (e.enabled === false || e.traits?.includes('not_enabled')) return null;
  if (e.frame.y < 124) throw Error('Month navigation is covered');
  p = press(p, e, 124);
  for (let i = 0; i < 6; i++) {
    if (cardPage(p) && !shown(p, month)) {
      if (!shown(p, prior(month))) return null;
      checkCard(p, name, prior(month));
      return p;
    }
    sleep(450);
    p = page();
  }
  return null;
}
// Keep distinct occurrences, even when all their fields match. An overlap
// must be a whole suffix moving together onto the next page's prefix.
function overlap(before, after) {
  for (let n = Math.min(before.length, after.length); n > 0; n--) {
    const tail = before.slice(-n);
    const shift = tail[0].y - after[0].y;
    if (shift >= -2 && tail.every((r, i) => r.item.rawLabel === after[i].item.rawLabel &&
      Math.abs(r.y - after[i].y - shift) < 5)) return n;
  }
  return 0;
}
function advance(p) {
  // A vertical drag stops under the finger, leaving several rows in common.
  const x = Math.round(p.width / 2);
  const r = swipe({ from: [x, Math.round(p.height * 0.79)], to: [x, Math.round(p.height * 0.21)],
    duration_ms: 620, drag: true });
  if (r.verified === false) throw Error('Unverified list movement');
  sleep(400);
  return page();
}
function readMonth(p, name, month, resume) {
  let last4, totalKRW;
  const transactions = resume?.transactions ?? [];
  let before = resume?.before ?? [];
  let partial = resume?.partial ?? false;
  if (resume) {
    const { entries } = payments(p, month);
    if (pid !== resume.pid || name !== resume.name || month !== resume.month || !entries.length ||
        entries.length !== before.length || overlap(before, entries) !== before.length ||
        Math.abs(entries[0].y - before[0].y) >= 2) throw Error('Card list changed between reads');
    ({ last4, totalKRW } = resume);
    p = advance(p);
  } else {
    checkCard(p, name, month);
    last4 = p.rows.find(e => /^\d*[*•●]+(\d{4})$/.test(e.label))?.label.slice(-4) ?? null;
    totalKRW = p.rows.filter(e => e.role === 'text' && e.frame.y > monthButton(p).frame.y)
      .map(e => money(e.label)).find(v => v?.currency === 'KRW')?.amount ?? null;
  }
  let end = false;
  let empty = false;
  for (let i = resume?.step ?? 0; i <= 120; i++) {
    if (p.rows.some(e => EMPTY.test(e.label))) { empty = end = true; break; }
    if (!cardPage(p) && !find(p, 'link', SHOP)) throw Error('Left card history');
    const { entries, partial: missing } = payments(p, month);
    partial ||= missing;
    const shared = overlap(before, entries);
    if (shared && shared === entries.length && shared === before.length &&
        Math.abs(before[0].y - entries[0].y) < 2) { end = true; break; }
    if (before.length && !shared) partial = true;
    transactions.push(...entries.slice(shared).map(r => r.item));
    before = entries;
    if (i === 120 || !entries.length && i > 0) break;
    // Yield before the default five-minute script deadline. Only the
    // companion runner keeps this in memory. It is not a finished month.
    if (args.checkpoint && args.piece && entries.length && Date.now() - began > 180000) {
      return { resume: { pid, name, month, last4, totalKRW, transactions, before, partial, step: i + 1 } };
    }
    p = advance(p);
  }
  const sumKRW = transactions.filter(t => t.currency === 'KRW')
    .reduce((sum, t) => sum + (t.kind === 'cancelled' ? 0 : t.kind === 'refund' ? -Math.abs(t.amount) : t.amount), 0);
  const matchesKRW = totalKRW == null ? null : sumKRW === totalKRW;
  const complete = end && !partial && matchesKRW !== false &&
    (empty ? !transactions.length : transactions.length > 0);
  const status = complete ? (empty ? 'empty' : 'complete') : 'partial';
  return { p, card: { name, last4, month, totalKRW, sumKRW, matchesKRW, count: transactions.length,
    complete, status, transactions } };
}

function top(p, name, month) {
  for (let i = 0; i < 30; i++) {
    if (cardPage(p) && monthButton(p).frame.y >= 124) {
      checkCard(p, name, month);
      return p;
    }
    if (!cardPage(p) && !find(p, 'link', SHOP)) throw Error('Cannot locate card history');
    const r = swipe('down', { duration_ms: 210 });
    if (r.verified === false || r.screen_changed === false) throw Error('Cannot return to month navigation');
    p = page();
  }
  throw Error('Month navigation not found');
}
function unavailable(name, month) {
  return { name, month, status: 'not_available', complete: false, count: 0, last4: null,
    totalKRW: null, sumKRW: null, matchesKRW: null, transactions: [] };
}
function collect(p, name, cursor) {
  if (args.resume) {
    const readout = readMonth(p, name, months[0], args.resume);
    if (readout.resume) return readout;
    cards.push(readout.card);
    return readout.p;
  }
  let month = cursor || today;
  if (!cursor) p = catalog(openAssets(p), name);
  else p = top(p, name, month);
  checkCard(p, name, month);
  for (const target of months) {
    while (p && month > target) {
      p = previous(top(p, name, month), name, month);
      month = prior(month);
    }
    if (!p) {
      cards.push(unavailable(name, target));
      continue;
    }
    const readout = readMonth(p, name, target);
    if (readout.resume) return readout;
    cards.push(readout.card);
    p = readout.p;
  }
  if (args.piece && p) return p;
  return returnToAssets(p || page());
}

const { pid } = launch(BUNDLE, { foreground_timeout_ms: timeout });
const cards = [];
const accounts = [];
try {
  let current = page();
  if (args.inventory) return { names: catalog(openAssets(current)), ...waits };
  if (args.piece) {
    const finished = collect(current, args.piece, args.cursor);
    if (finished.resume) return finished;
  } else {
    current = openAssets(current);
    const names = catalog(current);
    for (const name of names) current = collect(page(), name);
  }
} catch (error) {
  // Hand the wait to the caller outside QuickJS's wall-clock budget. Never
  // retry an input whose delivery is unknown.
  if (args.checkpoint && (error === waitingForOwner ||
      (error.outcome === 'not_sent' && error.result?.phone_locked === true))) {
    return { needsOwner: true };
  }
  throw error;
}
cards.sort((a, b) => a.month.localeCompare(b.month));
const coverage = cards.map(({ name, month, status, totalKRW, sumKRW, matchesKRW }) =>
  ({ name, month, status, totalKRW, sumKRW, matchesKRW }));
return { app: 'naverpay', readOnly: true, accounts, cards, coverage, ...waits };
