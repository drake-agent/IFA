// 토스 홈에서 이번 달 소비 또는 지정한 계좌의 거래 내역 읽기
const account = typeof args.account === 'string' ? args.account.trim() : '';
const monthly = !account || account === '소비';
const limit = Math.max(1, Math.min(2000, Number(args.limit) || 2000));
const maxScrolls = Math.max(0, Math.min(100, Number(args.maxScrolls ?? 100) || 0));
const { current, homePage, page, move } = openTossHome(args);
const SPENDING = /^(?:[\d,]+\s*원\s*,\s*(?:\d{1,2}월에|이번\s*달)\s*쓴\s*돈\s*,\s*내역|이번\s*달\s*쓴\s*금액\s*[\d,]+\s*원)$/;
const WON = /([+−-]?\s*\d+(?:,\d{3})*)\s*,?\s*원/;
const DATE = /(\d{1,2}월\s*\d{1,2}일|\d{4}\.\d{1,2}\.\d{1,2}|(?:오늘|어제|^\d{1,2}일)(?=[,\s]|$))/;
const SUMMARY = /^(이번\s*달\s*쓴\s*금액|총\s*소비|잔액|총\s*잔액|합계)/;

function target(el) {
  if (!['button', 'cell'].includes(el.role)) return false;
  if (monthly) return SPENDING.test(el.label.trim());
  const item = tossAccount(el);
  return item && (item.name === account || item.name.split(/,\s*/).includes(account));
}

function openList() {
  let cur = current;
  for (let i = 0; i <= 16; i++) {
    const hits = cur.elements.filter(target);
    if (hits.length > 1) throw new Error('토스에서 내역을 열 행이 여러 개입니다.');
    const hit = hits[0];
    if (hit && centerOf(hit).y > 0 && centerOf(hit).y < cur.home.frame.y) {
      tap({ role: hit.role, label: hit.label }, { timeout_ms: 0 });
      // A tap can be delivered without navigating. Never read the home balances as purchases.
      for (let attempt = 0; attempt < 10; attempt++) {
        const next = page();
        if (!next.home && !next.elements.some(target) &&
            next.elements.some((e) => DATE.test(e.label) || WON.test(e.label) || /내역이 없/.test(e.label))) {
          return { next, label: hit.label.trim() };
        }
        sleep(250);
      }
      throw new Error('토스 거래 내역 화면으로 전환되지 않았습니다.');
    }
    if (i === 16 || !move('down')) break;
    cur = homePage();
  }
  throw new Error('토스에서 거래 내역을 찾을 수 없습니다.');
}

function transaction(text, date) {
  const wm = text.match(WON);
  if (!wm || SUMMARY.test(text)) return null;
  const amountText = wm[1].replace(/\s+/g, '').replace('−', '-') + '원';
  const magnitude = Math.abs(Number(amountText.slice(0, -1).replace(/,/g, '')));
  const rest = text.replace(WON, '').replace(DATE, '');
  const status = rest.match(/(?:^|[,\s])((?:결제\s*)?취소|환불|환급|입금|받은 돈)(?=[,\s]|$)/);
  let kind;
  if (status) kind = /취소/.test(status[1]) ? 'cancelled' : /환/.test(status[1]) ? 'refund' : 'incoming';
  else if (amountText.startsWith('+')) kind = 'incoming';
  else if (monthly || amountText.startsWith('-')) kind = 'purchase';
  const merchant = (status ? rest.replace(status[0], '') : rest).replace(/^[,\s]+|[,\s]+$/g, '');
  if (!merchant || !Number.isSafeInteger(magnitude)) return null;
  const amount = kind === 'cancelled' ? 0 : kind === 'purchase' ? -magnitude : magnitude;
  const item = { date, merchant, amount, amountText, rawLabel: text };
  if (kind) item.kind = kind;
  return item;
}

const { next, label } = openList();
const TOP_Y = 120;
const newTransactions = createListReader(TOP_Y);
const transactions = [];
let cur = next;
let scrolls = 0;
for (;;) {
  if (cur.home) throw new Error('토스 거래 내역 화면을 벗어났습니다.');
  const rows = [];
  let pageDate = null;
  for (const el of cur.elements) {
    if (el.frame.y < TOP_Y || el.role === 'tab') continue;
    const text = el.label.trim();
    const date = text.match(DATE)?.[1];
    if (date && ((!WON.test(text) && text.length <= 20) || el.role === 'header')) {
      pageDate = date;
      continue;
    }
    if (el.role === 'header') continue;
    const item = transaction(text, date || pageDate);
    if (item) rows.push({ y: el.frame.y, h: el.frame.h, item });
  }
  const added = newTransactions(rows, cur.height, pageDate);
  transactions.push(...added.slice(0, limit - transactions.length));
  const stuck = rows.length > 0 && added.length === 0 && !newTransactions.isHolding();
  if (transactions.length >= limit || scrolls >= maxScrolls || stuck) break;
  scrolls++;
  if (!move('down')) break;
  cur = page();
}
if (!transactions.length && !cur.elements.some((e) => /내역이 없/.test(e.label))) {
  throw new Error('토스 거래 내역의 금액과 가맹점을 확인하지 못했습니다.');
}
log('토스 거래/소비 내역 ' + transactions.length + '건 읽기 완료');
return { app: 'toss', readOnly: true, account: account || label, count: transactions.length, scrolls, transactions };
