// 설정 › 일반 화면의 항목 이름을 위에서부터 args.until(또는 목록 끝)까지 모읍니다
const until = typeof args.until === 'string' && args.until !== '' ? args.until : 'VPN 및 기기 관리';
const max = args.max !== undefined && Number.isFinite(Number(args.max)) ? Number(args.max) : 10;

launch('com.apple.Preferences', { restart: true });
scroll('down', { until: '일반' });
tap('일반');

const names = [];
const seen = new Set();
let found = false;
let scrolls = 0;

const nameOf = (label) => label.split(',')[0].trim();
const top = (e) => (e.frame ? e.frame.y : 0);

for (;;) {
  const screen = read();
  const rows = (screen.elements || [])
    .filter((e) => e.role === 'button' && typeof e.label === 'string' && e.label !== '')
    .filter((e) => !(e.traits || []).includes('back_button'))
    .sort((p, q) => top(p) - top(q));
  for (const row of rows) {
    const name = nameOf(row.label);
    if (!seen.has(name)) {
      seen.add(name);
      names.push(name);
    }
    if (name === until) found = true;
  }
  if (found || scrolls >= max) break;
  const moved = scroll('down');
  scrolls += 1;
  if (!moved.screen_changed) break;
}

log(`항목 ${names.length}개, 스크롤 ${scrolls}번, "${until}" ${found ? '찾음' : '못 찾음'}`);
return { names, found, scrolls };
