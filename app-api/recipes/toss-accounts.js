// 토스 홈의 계좌·자산 잔액 읽기
const maxScrolls = Math.max(0, Math.min(16, Number(args.maxScrolls ?? 16) || 0));
const { current, homePage, move } = openTossHome(args);
const accounts = [];
const newAccounts = createListReader(0, 'name');
let scrolls = 0;
let cur = current;
for (;;) {
  const rows = [];
  for (const el of cur.elements) {
    const item = tossAccount(el);
    if (item) rows.push({ y: el.frame.y, h: el.frame.h, item });
  }
  accounts.push(...newAccounts(rows, cur.height));
  if (scrolls >= maxScrolls || cur.elements.some((e) => /월에\s*쓴\s*돈/.test(e.label))) break;
  scrolls++;
  if (!move('down')) break;
  cur = homePage();
}
log('토스 자산/계좌 ' + accounts.length + '건 읽기 완료');
return { app: 'toss', readOnly: true, count: accounts.length, scrolls, accounts };
