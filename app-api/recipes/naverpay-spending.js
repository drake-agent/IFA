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
function observe(options = {}) {
  for (let attempt = 0; ; attempt++) {
    try { return read(options); }
    catch (e) {
      if (attempt >= 2 || e.code !== 'ax_timeout' || e.outcome !== 'not_sent' || e.result?.phone_locked) throw e;
      sleep(1200);
    }
  }
}
function page(initial) {
  let deadline;
  for (;;) {
    const r = initial?.elements ? initial : observe();
    initial = null;
    const rows = r.elements.filter(e => e.on_screen !== false && e.frame && e.label?.trim());
    if (rows.some(e => /잠시 후 다시|접근이? 제한|요청이 많|비정상적인 접근|이용이 제한|일시적으로 차단|너무 많은 요청|로그인해 주세요|다시 로그인|로그아웃되었습니다|보안상 제한/.test(e.label))) {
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
  if (!assets(p) && !home(p) && !notice(p) && back(p) && find(p, 'button', /^홈$/)) {
    p = wait(press(p, find(p, 'button', /^홈$/)), q => home(q) || notice(q), 'Home not shown');
  }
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
    // A partial cancellation shows the retained charge. Only a fully
    // cancelled payment drops out of the displayed monthly amount.
    const partialCancellation = /부분\s*취소/.test(status);
    const kind = !partialCancellation && /취소/.test(status) ? 'cancelled' :
      /환불|환급/.test(status) || paid.amount < 0 ? 'refund' : 'purchase';
    const rawLabel = labels.join(' | ');
    if (!date) partial = true;
    entries.push({ y, item: { date, time, merchant, ...paid, installment, kind,
      ...(partialCancellation && { partialCancellation }), rawLabel } });
  }
  return { entries, partial };
}
function shown(p, m) {
  const match = monthButton(p)?.label.match(MONTH);
  return match && (!match[1] || match[1] === m.slice(0, 4)) && pad(match[2]) === m.slice(5);
}
function checkCard(p, name, month) {
  if (!cardPage(p) || !shown(p, month) || !p.rows.some(e => e.role === 'link' && text(e.label) === text(name))) {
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
function advance(p, reuse = false) {
  // A vertical drag stops under the finger, leaving several rows in common.
  const x = Math.round(p.width / 2);
  const r = swipe({ from: [x, Math.round(p.height * 0.79)], to: [x, Math.round(p.height * 0.21)],
    duration_ms: 620, drag: true });
  if (r.verified === false) {
    // Dense lists can outlast the swipe observer. Read anew, never replay
    // the gesture. The caller still requires a contiguous overlapping page.
    const fresh = page();
    const a = reuse ? bankFields(p) : [];
    const b = reuse ? bankFields(fresh) : [];
    if (!overlap(a, b) || (Math.abs(a[0].y - b[0].y) < 2 && a[0].item.rawLabel === b[0].item.rawLabel)) {
      throw Error('Unverified list movement');
    }
    return fresh;
  }
  sleep(400);
  return reuse ? page(observe({ max_age_ms: 1250 })) : page();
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
function collect(p, name, cursor, member = args.member) {
  if (args.resume) {
    const readout = readMonth(p, name, months[0], args.resume);
    if (readout.resume) return readout;
    cards.push(readout.card);
    return readout.p;
  }
  let month = cursor || today;
  if (!cursor) p = member ? openMember(p, member) : catalog(openAssets(p), name);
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
  if (member) {
    if (args.piece && p) return p;
    p ||= page();
    return press(p, back(p));
  }
  if (args.piece && p) return p;
  return returnToAssets(p || page());
}

const HOLDINGS = /^(?:보유|계좌)[∙·]투자$/;
const ASSET_ROW = /^(.+?)\s+([+−-]?[\d,]+(?:\.\d+)?\s*(?:원|[A-Z]{3}))\s+상세로 이동$/;
const bankList = p => find(p, 'text', /^거래금액$/) && find(p, 'text', /^통장인자내용$/);
const maskNumber = s => s.replace(/(?:\d[- ]?){5,}\d/g, v => '****' + v.replace(/\D/g, '').slice(-4));
function holdings(p) {
  if (bankList(p)) p = returnToAssets(p);
  p = openAssets(p);
  const aligned = q => assets(q) && find(q, 'header', HOLDINGS)?.frame.y >= 164 && find(q, 'link', /^은행\s/);
  if (!aligned(p)) {
    press(p, find(p, 'tab', HOLDINGS));
    sleep(650);
    p = wait(page(), aligned, 'Holdings section not found');
  }
  return p;
}
function accountRows(p, group) {
  const rows = [];
  for (const e of p.rows) {
    if (e.role === 'link') {
      if (/^은행\s/.test(e.label)) group = 'bank';
      else if (/^증권\s/.test(e.label)) group = 'securities';
      else if (/^포인트[∙·]머니\s/.test(e.label)) group = 'points';
    }
    if (e.role === 'header' && e.label === '소비') break;
    const match = e.role === 'button' && e.label?.match(ASSET_ROW);
    if (match && group) {
      const parsed = money(match[2]);
      if (parsed) rows.push({ e, item: { name: maskNumber(match[1]), group,
        balance: parsed.amount, currency: parsed.currency } });
    }
  }
  return rows;
}
function balances(p) {
  const result = [];
  let group;
  const fresh = createListReader(0, 'name');
  for (let i = 0; i < 18 && assets(p); i++) {
    const rows = accountRows(p, group);
    const entries = rows.map(({ e, item }) => ({ y: e.frame.y, h: e.frame.h, item: { ...item, rawLabel: e.label } }));
    result.push(...fresh(entries, p.height).map(({ name, group, currency, balance }) =>
      ({ name, group, currency, balance })));
    if (find(p, 'header', /^소비$/)) return { result, p };
    group = rows.at(-1)?.item.group ?? group;
    p = move();
  }
  throw Error('Holdings list incomplete');
}
function institutionRows(p, group) {
  const entries = [];
  for (const [i, e] of p.rows.entries()) {
    if (e.role !== 'image' || e.frame.x > p.width * 0.1 || e.frame.y < 0 ||
        e.frame.y + 95 > (back(p)?.frame.y ?? p.height)) continue;
    const rest = p.rows.slice(i + 1, i + 11);
    const stop = rest.findIndex(x => x.role === 'image' || x.role === 'link');
    if (stop < 1 || rest[stop].label !== '상세보기') continue;
    const fields = rest.slice(0, stop);
    const element = fields[0];
    const paid = fields.filter(x => x.role === 'text').map(x => money(x.label)).find(Boolean);
    const account = fields.find(x => x.role === 'button' && /^계좌\S*\s+[\d-]+$/.test(x.label));
    const closed = /^해지.*계좌입니다/.test(rest[stop + 1]?.label);
    if (!paid || element.role !== 'text' || !fields.some(x => x.label === '잔액') || !account && !closed) continue;
    const name = maskNumber(text(element.label));
    const last4 = account?.label.replace(/\D/g, '').match(/\d{4}$/)?.[0] ?? null;
    const item = { name, group, last4, closed, institutionIcon: e.label, balance: paid.amount, currency: paid.currency };
    entries.push({ y: e.frame.y, element, item: { ...item, rawLabel: JSON.stringify(item) } });
  }
  return entries;
}
function openRow(p, element) {
  const same = p.rows.filter(x => x.role === 'text' && x.label === element.label);
  const index = same.indexOf(element);
  if (index < 0 || element.enabled === false || /송금|결제|충전|신청|동의|연결|확인|인증|비밀번호/.test(element.label)) {
    throw Error('Invalid list row');
  }
  const result = tap({ role: 'text', label: element.label, index }, { timeout_ms: 0 });
  if (result.verified === false) throw Error('Unverified navigation');
  return page(result);
}
function institutionGroup(p, group, target) {
  if (!['bank', 'securities'].includes(group)) throw Error('Invalid account group');
  p = groupHome(p, group === 'bank' ? '은행' : '증권');
  const total = p.rows.filter(e => e.role === 'header').map(e => money(e.label)).find(Boolean)?.amount;
  const accounts = [];
  let before = [];
  for (let i = 0; i < 40; i++) {
    const entries = institutionRows(p, group);
    const shared = overlap(before, entries);
    if (!entries.length || before.length && !shared) break;
    if (shared && entries.length === shared && before.length === shared && Math.abs(entries[0].y - before[0].y) < 2) {
      if (target) break;
      const sum = accounts.filter(a => !a.closed && a.currency === 'KRW').reduce((n, a) => n + a.balance, 0);
      return { accounts, complete: total === sum };
    }
    const base = accounts.length - shared;
    for (const [j, entry] of entries.entries()) {
      const { rawLabel, ...item } = entry.item;
      const position = base + j;
      if (target?.position === position) {
        if (item.name !== target.name || item.last4 !== target.last4 || item.institutionIcon !== target.institutionIcon) {
          throw Error('Account list changed during pause');
        }
        if (entry.y >= 164 && entry.y + 95 < p.height * 0.91) return openRow(p, entry.element);
      }
      if (j >= shared) accounts.push({ ...item, position, id: group + '-' + (position + 1) });
    }
    before = entries;
    p = move();
  }
  if (target) throw Error('Account not visible');
  return { accounts, complete: false };
}
function bankPage(p, target) {
  if (Number.isInteger(target.position)) {
    const q = institutionGroup(p, 'bank', target);
    return wait(q, r => bankList(r) || r.rows.some(e => EMPTY.test(e.label)), 'No account detail');
  }
  p = holdings(p);
  const rows = accountRows(p).filter(r => r.item.group === target.group && r.item.name === target.name);
  if (rows.length !== 1 || rows[0].e.frame.y + rows[0].e.frame.h > p.height * 0.91) throw Error('Account not visible');
  const q = press(p, rows[0].e, 164);
  return wait(q, r => bankList(r) || find(r, 'button', /^계좌\S*\s+.+\s+[\d-]+$/) ||
    r.rows.some(e => EMPTY.test(e.label)), 'No account detail');
}
function bankFields(p) {
  const rows = p.rows.filter(e => e.role === 'text');
  const entries = [];
  const edge = back(p)?.frame.y ?? p.height;
  for (const e of rows.filter(e => e.label === '거래금액')) {
    const y = e.frame.y;
    if (y < 8 || y + 51 > edge) continue;
    const band = rows.filter(x => x.frame.y >= y - 6 && x.frame.y <= y + 45);
    const fields = band.slice(band.findIndex(x => x.label === '거래일자'));
    function field(label) {
      const i = fields.findIndex(x => x.label === label);
      if (i < 0 || !fields[i + 1]) return null;
      const { x, y } = fields[i].frame;
      const value = fields[i + 1];
      if (Math.abs(value.frame.x - x - 1) > 3 || Math.abs(value.frame.y - y - 1) > 3) return null;
      return text(value.label);
    }
    const day = field('거래일자');
    const time = field('거래시간');
    const description = maskNumber(field('통장인자내용') || '');
    const category = field('거래구분');
    const paid = money(field('거래금액'));
    const after = money(field('거래 후 잔액'));
    if (!day || !description || !paid) throw Error('Incomplete bank row');
    const rawLabel = fields.map(x => money(x.label) ? text(x.label) : maskNumber(text(x.label))).join(' | ');
    entries.push({ y, item: { day, time, description, category, ...paid,
      balanceAfter: after?.currency === paid.currency ? after.amount : null, rawLabel } });
  }
  return entries;
}
function bankPeriod(p) {
  const label = find(p, 'text', /^\d{4}\.\d{2}\.\d{2}\.?\s*~\s*\d{4}\.\d{2}\.\d{2}\.?$/)?.label;
  if (!label) return null;
  const [start, end] = label.match(/\d{4}\.\d{2}\.\d{2}/g).map(s => s.replace(/\./g, '-'));
  return { start, end };
}
function moreHistory(p, button) {
  const point = centerOf(button);
  const layers = p.rows.filter(e => {
    const f = e.frame;
    return e.role !== 'application' && f.x <= point.x && f.x + f.w >= point.x &&
      f.y <= point.y && f.y + f.h >= point.y;
  });
  if (layers.length !== 1 || layers[0] !== button || point.y >= (back(p)?.frame.y ?? p.height)) {
    throw Error('Covered bank pagination control');
  }
  const old = bankPeriod(p);
  let q = press(p, button, 164);
  for (let i = 0; i < 5; i++) {
    if (!find(q, 'button', /^이전 내역 더보기$/) || bankPeriod(q)?.start !== old?.start) break;
    sleep(3000);
    q = page();
  }
  return q;
}
function readBank(p, target, from, to, resume) {
  const bankTransactions = [];
  let before = [];
  let account, bank, last4;
  let expected;
  let lastDay = today + '-31';
  if (args.bankAnchor && !resume) {
    ({ account, bank, last4, lastDay, expected } = args.bankAnchor);
    const entries = bankFields(p);
    const labels = args.bankAnchor.labels;
    if (pid !== args.bankAnchor.pid || account !== maskNumber(target.name) || labels.length < 3 ||
        entries.length < labels.length || !labels.every((s, i) => entries[i].item.rawLabel === s) ||
        (entries.length > labels.length && entries[labels.length].item.balanceAfter !== expected)) {
      throw Error('Bank checkpoint does not join');
    }
    before = entries.slice(0, labels.length);
    if (entries.length === labels.length) p = advance(p, true);
  } else if (resume) {
    ({ before, account, bank, last4, lastDay, expected } = resume);
    const entries = bankFields(p);
    if (pid !== resume.pid || maskNumber(target.name) !== account || !entries.length || entries.length !== before.length ||
        overlap(before, entries) !== before.length || Math.abs(before[0].y - entries[0].y) > 2) {
      throw Error('Account list changed during pause');
    }
    p = advance(p, true);
  } else {
    p = bankPage(p, target);
    const number = find(p, 'button', /^계좌\S*\s+.+\s+[\d-]+$/)?.label.match(/^계좌\S*\s+(.+)\s+([\d-]+)$/);
    account = maskNumber(target.name);
    bank = number ? maskNumber(number[1]) : null;
    last4 = number?.[2].replace(/-/g, '').match(/\d{4}$/)?.[0] ?? null;
    if (target.last4 && target.last4 !== last4) throw Error('Account identity not verified');
  }
  // The list starts today even for a historical request. Carry the balance
  // through the newer rows before checking the first row in range.
  const identity = { account, bank, last4, opening: resume ? resume.opening : target.balance };
  let footer = resume?.footer;
  let olderRequested;
  for (;;) {
    let entries, shared;
    for (let attempt = 0; attempt < 3; attempt++) {
      if (attempt) { sleep(600); p = page(); }
      if (!bankList(p)) continue;
      try {
        entries = bankFields(p);
      } catch (error) {
        if (error.message !== 'Incomplete bank row') throw error;
        entries = [];
      }
      shared = overlap(before, entries);
      if (entries.length && (!before.length || shared)) break;
    }
    if (!bankList(p) && p.rows.some(e => EMPTY.test(e.label))) break;
    if (!entries?.length || before.length && !shared) {
      return { ...identity, bankTransactions, stopped: entries?.length ? 'overlap' : 'fields' };
    }
    const stationary = shared && entries.length === before.length && shared === before.length &&
      Math.abs(entries[0].y - before[0].y) < 2;
    for (const { item } of entries.slice(shared)) {
      const { day, ...transaction } = item;
      const parts = day.match(/^(?:(\d{4})[.-])?(\d{1,2})[.-](\d{1,2})$/);
      if (!parts) return { ...identity, bankTransactions, stopped: 'date' };
      const year = parts[1] ?? (Number(lastDay.slice(0, 4)) - Number(pad(parts[2]) > lastDay.slice(5, 7)));
      const date = dateOf(day, year + '-' + pad(parts[2]));
      if (!date || date > lastDay) return { ...identity, bankTransactions, stopped: 'order' };
      lastDay = date;
      if (date.slice(0, 7) < from) return { ...identity, bankTransactions, reachedPrior: true,
        priorJoined: expected != null && transaction.balanceAfter === expected };
      expected = transaction.balanceAfter == null ? null : transaction.balanceAfter - transaction.amount;
      if (date.slice(0, 7) > to) identity.opening = expected;
      else bankTransactions.push({ account, bank, last4, date, ...transaction });
    }
    before = entries;
    const period = bankPeriod(p);
    const more = find(p, 'button', /^이전 내역 더보기$/);
    if (period) {
      footer = { start: period.start, end: footer?.end ?? period.end };
      if (period.start.slice(0, 7) <= from || !more || olderRequested === period.start) break;
      olderRequested = period.start;
      p = moreHistory(p, more);
      continue;
    }
    if (stationary && !olderRequested) break;
    olderRequested = null;
    if (args.checkpoint && Date.now() - began > 75000) {
      return { ...identity, bankTransactions, resume: { pid, before, lastDay, expected, footer, ...identity } };
    }
    p = advance(p, true);
  }
  return { ...identity, bankTransactions, reachedPrior: false, footer };
}

const usageLink = e => e.role === 'link' && e.label === '카드 사용내역 상세페이지로 이동';
const groupMonth = p => find(p, 'header', /^\d{1,2}월$/);
const cardGroup = p => find(p, 'header', /^카드$/) && find(p, 'button', /^월 사용금액/);
function groupHome(p, group) {
  if (notice(p)) p = wait(press(p, notice(p)), q => !notice(q), 'Notice still visible');
  if (!home(p)) p = wait(press(p, find(p, 'button', /^홈$/)), home, 'Home not shown');
  const row = p.rows.find(e => e.role === 'button' && e.label === group + ' 상세로 이동');
  if (!row || row.frame.y + row.frame.h >= p.height * 0.91) throw Error('Group not visible');
  return wait(press(p, row, 124), q => q.rows.some(e => e.role === 'header' && e.label === group),
    'Group did not open');
}
function monthlyGroup(p, target, cursor) {
  if (cursor) {
    for (let i = 0; i < 8 && !(groupMonth(p)?.frame.y >= 164); i++) {
      if (!p.rows.some(usageLink)) throw Error('Left card group');
      const r = swipe('down', { duration_ms: 210 });
      if (!r.verified || !r.screen_changed) throw Error('Cannot return to card group');
      p = page();
    }
  } else {
    if (!cardGroup(p)) p = groupHome(p, '카드');
    if (!groupMonth(p)) p = wait(press(p, find(p, 'button', /^월 사용금액$/)), groupMonth, 'No monthly list');
  }
  for (let m = cursor || today; ; m = prior(m)) {
    if (!cardGroup(p) || pad(parseInt(groupMonth(p)?.label, 10)) !== m.slice(5)) throw Error('Wrong group month');
    if (m === target) return p;
    if (m < target) throw Error('Cannot step forward');
    const prev = find(p, 'button', PREV);
    if (!prev || prev.enabled === false || prev.traits?.includes('not_enabled')) return null;
    p = press(p, prev, 164);
    sleep(500);
    p = wait(page(), q => groupMonth(q) && pad(parseInt(groupMonth(q).label, 10)) !== m.slice(5),
      'Group month did not change');
  }
}
function cardGroupRows(p) {
  const items = [];
  for (const [i, e] of p.rows.entries()) {
    if (e.role !== 'image' || e.frame.y < 0 || e.frame.y + e.frame.h > (back(p)?.frame.y ?? p.height)) continue;
    const fields = p.rows.slice(i + 1, i + 7);
    const end = fields.findIndex(x => x.role === 'image' || x.role === 'link');
    if (end < 0 || !usageLink(fields[end])) continue;
    const cells = fields.slice(0, end).filter(x => x.role === 'text');
    const amount = money(cells.at(-1)?.label);
    if (!amount || amount.currency !== 'KRW' || cells.length < 2) continue;
    const name = text(cells[0].label);
    const closed = cells.some(x => x.label === '해지');
    const item = { name, closed, totalKRW: amount.amount, rawLabel: JSON.stringify([name, closed, amount.amount]) };
    items.push({ y: e.frame.y, item, element: cells[0] });
  }
  return items;
}
function openMember(p, member) {
  // The summary preview omits most cards. Navigate the full group from
  // the top, verifying each overlapping page and the selected occurrence.
  p = monthlyGroup(groupHome(p, '카드'), today);
  let seen = 0;
  let before = [];
  for (let i = 0; i < 30; i++) {
    const rows = cardGroupRows(p);
    const shared = overlap(before, rows);
    if (!rows.length || before.length && !shared) break;
    for (let j = 0; j < rows.length; j++) {
      const { y, item, element } = rows[j];
      if (seen - shared + j !== member.position) continue;
      if (member.name !== item.name || member.closed !== item.closed || member.totalKRW !== item.totalKRW) {
        throw Error('Listed card changed');
      }
      if (y < 165 || y + 55 > p.height * 0.89) continue;
      return wait(openRow(p, element), cardPage, 'Card did not open');
    }
    if (shared && shared === rows.length && shared === before.length && Math.abs(before[0].y - rows[0].y) < 2) break;
    seen += rows.length - shared;
    before = rows;
    p = move();
  }
  throw Error('Listed card unavailable');
}
function inspectGroup(p, month) {
  if (!p) return { month, status: 'not_available', members: [] };
  const total = p.rows.filter(e => e.role === 'header').map(e => money(e.label)).find(Boolean)?.amount;
  const counts = {};
  const members = [];
  let before = [];
  let end = false;
  let intact = true;
  for (let i = 0; i < 30; i++) {
    for (const e of p.rows) {
      const m = e.role === 'text' && e.label.match(/^(신용카드|체크카드)\s+(\d+)$/);
      if (m) counts[m[1]] = Number(m[2]);
    }
    const entries = cardGroupRows(p);
    const shared = overlap(before, entries);
    if (shared && shared === entries.length && shared === before.length && Math.abs(before[0].y - entries[0].y) < 2) {
      end = true;
      break;
    }
    if (!entries.length || before.length && !shared) { intact = false; break; }
    for (const { item } of entries.slice(shared)) {
      const { name, closed, totalKRW } = item;
      const type = members.length < (counts['신용카드'] || 0) ? 'credit' : 'debit';
      members.push({ name, closed, totalKRW, type });
    }
    before = entries;
    p = move();
  }
  const expected = Object.values(counts).reduce((sum, n) => sum + n, 0);
  const sum = members.reduce((s, r) => s + r.totalKRW, 0);
  const complete = intact && end && expected > 0 && expected === members.length && total === sum;
  return { month, expected, members, totalKRW: total, sumKRW: sum, complete, status: complete ? 'complete' : 'partial' };
}
function upcomingBills(p) {
  const heading = find(p, 'header', /^결제예정 금액$/);
  if (!heading) throw Error('Expected upcoming bills');
  const total = p.rows.filter(e => e.role === 'header' && e.frame.y > heading.frame.y)
    .map(e => money(e.label)).find(Boolean)?.amount;
  const bills = [];
  const now = new Date(Date.now() + 9 * 3600000).toISOString().slice(0, 10);
  let dueOn;
  for (const row of p.rows) {
    if (row.role === 'header' && row.label.startsWith('이전')) break;
    const day = row.role === 'text' && row.label.match(/^(\d+)월\s*(\d+)일\s*\(([일월화수목금토])\)$/);
    if (day) {
      const year = Number(now.slice(0, 4));
      dueOn = [year, year + 1].map(y => dateOf(day[1] + '.' + day[2], y + '-' + pad(day[1])))
        .find(date => date && date >= now && '일월화수목금토'[new Date(date).getUTCDay()] === day[3]);
    }
    const match = row.role === 'link' && row.label.match(/^(.+?)\s+([\d,]+원)$/);
    if (!match) continue;
    if (!dueOn) throw Error('Unverified bill date');
    const [card, status] = match[1].split(/\s+(?=확정|미확정|예상)/);
    bills.push({ card: maskNumber(card), dueOn, amount: money(match[2]).amount, status: status ?? '예정' });
  }
  const complete = bills.length > 0 && bills.reduce((n, bill) => n + bill.amount, 0) === total;
  return { app: 'naverpay', readOnly: true, bills, complete };
}
const { pid } = launch(BUNDLE, { foreground_timeout_ms: timeout });
const cards = [];
const accounts = [];
let inventoryComplete = false;
try {
  let current = page();
  if (args.bills) return upcomingBills(groupHome(current, '카드'));
  if (args.cardOverview) return inspectGroup(monthlyGroup(current, months[0], args.cursor), months[0]);
  if (args.bankInventory) return institutionGroup(current, 'bank');
  if (args.securitiesInventory) return institutionGroup(current, 'securities');
  if (args.balances) {
    const banks = institutionGroup(current, 'bank');
    const securities = institutionGroup(page(), 'securities');
    const points = balances(holdings(page())).result.filter(a => a.group === 'points')
      .map((item, i) => ({ ...item, id: 'points-' + (i + 1), closed: false, last4: null }));
    return { app: 'naverpay', readOnly: true, accounts: [...banks.accounts, ...securities.accounts, ...points],
      complete: banks.complete && securities.complete, ...waits };
  }
  if (args.bankTarget) return { ...readBank(current, args.bankTarget, months.at(-1), months[0], args.resume), ...waits };
  if (args.inventory) return inspectGroup(monthlyGroup(groupHome(current, '카드'), today), today);
  if (args.piece) {
    const finished = collect(current, args.piece, args.cursor);
    if (finished.resume) return finished;
  } else {
    current = openAssets(current);
    if (find(current, 'tab', HOLDINGS)) {
      const snapshot = balances(holdings(current));
      current = snapshot.p;
      if (find(current, 'button', /^홈$/)) {
        accounts.push(...snapshot.result.filter(a => a.group === 'points'));
        for (const group of ['bank', 'securities']) {
          const list = institutionGroup(current, group);
          accounts.push(...list.accounts);
          if (!list.complete) return { app: 'naverpay', readOnly: true, accounts, cards, complete: false,
            inventoryComplete, incompleteGroup: group, ...waits };
          current = page();
        }
      } else accounts.push(...snapshot.result);
    }
    if (find(current, 'button', /^홈$/)) {
      const list = inspectGroup(monthlyGroup(groupHome(current, '카드'), today), today);
      if (!list.complete) return { app: 'naverpay', readOnly: true, accounts, cards, inventoryComplete,
        complete: false, expected: list.expected, observed: list.members.length, ...waits };
      inventoryComplete = true;
      for (const [position, row] of list.members.entries()) {
        current = collect(page(), row.name, null, { ...row, position });
      }
    } else {
      const names = catalog(current);
      for (const name of names) current = collect(page(), name);
    }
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
return { app: 'naverpay', readOnly: true, accounts, cards, coverage, ...(!args.piece && {
  inventoryComplete, complete: inventoryComplete && cards.every(c => c.complete),
}), ...waits };
