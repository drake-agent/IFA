// The two read-only recipes share a single path to the selected Home tab.
globalThis.openTossHome = function (args) {
  'use strict';
  const app = typeof args.app === 'string' && args.app.trim() || 'com.vivarepublica.cash';
  const timeout = Math.floor(Math.max(2000, Math.min(600000, Number(args.unlockTimeoutMs) || 60000)));
  const { pid } = launch(app, {
    restart: args.restart === true || args.restart === 'true',
    foreground_timeout_ms: timeout,
    hint: '폰에서 직접 토스 인증을 완료해 주세요.',
  });

  function page() {
    const cur = read({ app: true });
    if (!pid || cur.apps?.[0]?.pid !== pid) throw new Error('토스가 화면 맨 앞에 없습니다.');
    const elements = cur.elements.filter((e) => e.on_screen !== false && e.frame && e.label?.trim())
      .sort((a, b) => a.frame.y - b.frame.y || a.frame.x - b.frame.x);
    const home = elements.find((e) => e.role === 'tab' && e.label.trim() === '홈');
    return { elements, home, height: screenSize(cur).height };
  }

  function selected(tab) {
    return tab && (tab.selected || tab.value === '1' || tab.traits?.includes('selected'));
  }

  function homePage() {
    const cur = page();
    if (!selected(cur.home)) throw new Error('토스 홈 탭이 선택되지 않았습니다.');
    return cur;
  }

  function move(direction) {
    const result = scroll(direction);
    if (result.verified === false) throw new Error('스크롤 후 화면을 확인하지 못했습니다.');
    return result.screen_changed;
  }

  // A previous run may have left a detail page open. Only a named Back button
  // can leave it. Never press an authentication or dismissal control.
  const first = read({ app: true });
  if (pid && first.apps?.[0]?.pid === pid &&
      !first.elements.some((e) => e.on_screen !== false && e.role === 'tab' && e.label?.trim() === '홈')) {
    const back = first.elements.find((e) => e.on_screen !== false && e.role === 'button' && /^(뒤로|뒤로 가기|Back)$/.test(e.label));
    if (back) tap({ role: 'button', label: back.label });
  }
  waitFor({ role: 'tab', label: '홈' }, { timeout_ms: timeout, hint: '폰에서 직접 토스 인증을 완료해 주세요.' });
  let current = page();
  if (!current.home) throw new Error('토스 홈 탭을 찾을 수 없습니다.');
  if (!selected(current.home)) {
    tap({ role: 'tab', label: '홈' });
    waitFor({ role: 'tab', label: '홈', value: '1' }, { timeout_ms: 5000 });
    current = homePage();
  }
  // Relaunching an already selected tab can preserve its previous scroll position.
  for (let i = 0; i < 16; i++) {
    if (!move('up')) return { current, homePage, page, move };
    current = homePage();
  }
  throw new Error('토스 홈의 첫 화면을 확인하지 못했습니다.');
};

globalThis.tossAccount = function (el) {
  if (!['button', 'cell'].includes(el.role)) return null;
  const rawLabel = el.label.replace(/\s+/g, ' ').trim();
  // History links end in 내역. For rows ending in a balance, check the whole name.
  const last = rawLabel.match(/([+−-]?\d+(?:,\d{3})*)\s*,?\s*원$/);
  if (!last) return null;
  const name = rawLabel.slice(0, last.index)
    .replace(/(?:[+−-]?\s*이자\s*[+−-]?\s*[\d,]+\s*원|[+−-]?\d+(?:\.\d+)?%)\s*,?\s*$/, '')
    .replace(/[,\s]+$/, '');
  if (/^(?:카드값|내역|송금|이체|채우기|결제|보내기|이번\s*달\s*쓴\s*금액)$/.test(name)) return null;
  const balance = Number(last[1].replace(/,/g, '').replace('−', '-'));
  return name && Number.isSafeInteger(balance) ? { name, balance, balanceText: last[1] + '원', rawLabel } : null;
};
