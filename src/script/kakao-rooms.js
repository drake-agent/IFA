// QuickJS recipe helpers. Phone commands resolve against the installed script globals at call time.
(function (root) {
  'use strict';

  function norm(s) {
    return String(s || '').trim().replace(/\s+/g, ' ').toLowerCase();
  }

  function cleanHeaderTitle(label) {
    return label.trim().replace(/(?:\s*\(\d+\)|\s+\d+)$/, '').trim();
  }

  function rowRoomName(label) {
    return cleanHeaderTitle(label.split(',')[0]);
  }

  const CHAT_ROWS_TOP = 90;

  function headerMatchesRoom(screen, targetRoom) {
    const wanted = norm(targetRoom);
    const elements = (screen.elements || []).filter((e) => e.on_screen !== false);
    const matches = (e) => e.frame && typeof e.label === 'string' &&
      (norm(e.label) === wanted || norm(cleanHeaderTitle(e.label)) === wanted);
    const headers = elements.filter((e) => e.role === 'header');
    if (headers.length) return headers.find(matches);

    // Without a header role, only the top title above the chat rows can identify the room.
    const titles = elements.filter((e) => e.frame?.y < CHAT_ROWS_TOP &&
      ['button', 'text', 'static_text'].includes(e.role) && typeof e.label === 'string' && e.label.trim() &&
      !/^(뒤로|검색|메뉴|더보기|back|search|menu|more)$/i.test(e.label.trim()));
    titles.sort((a, b) => a.frame.y - b.frame.y);
    const title = titles[0];
    return title && matches(title) ? title : undefined;
  }

  function matchingRows(screen, targetRoom) {
    const { height } = screenSize(screen);
    const wanted = norm(targetRoom);
    return (screen.elements || [])
      .filter((e) => e.on_screen !== false && e.frame && e.frame.y >= CHAT_ROWS_TOP && e.frame.y <= height - 95)
      .filter((e) => e.role === 'cell' || e.role === 'button' || (e.traits || []).includes('button'))
      .filter((e) => typeof e.label === 'string' && norm(rowRoomName(e.label)) === wanted);
  }

  function openChatsTab(screen) {
    const { height } = screenSize(screen);
    const tab = (screen.elements || []).find((e) =>
      e.on_screen !== false && e.frame && e.frame.y > height - 120 &&
      typeof e.label === 'string' && /^채팅(\s*\d+)?$/.test(e.label.trim()),
    );
    if (tab) {
      root.tap(centerOf(tab), { timeout_ms: 0 });
      root.sleep(400);
    }
  }

  function openRoom(targetRoom, ambiguous = '모호합니다') {
    let screen = root.read();
    if (headerMatchesRoom(screen, targetRoom)) {
      return screen;
    }
    openChatsTab(screen);
    for (let i = 0; i < 4; i += 1) {
      screen = root.read();
      const matches = matchingRows(screen, targetRoom);
      if (matches.length > 1) {
        throw new Error(`"${targetRoom}" 이름의 채팅방이 ${matches.length}개 있어 ${ambiguous}`);
      }
      if (matches.length === 1) {
        root.tap(centerOf(matches[0]), { timeout_ms: 0 });
        root.sleep(700);
        return root.read();
      }
      const moved = root.scroll('down');
      if (!moved.screen_changed) break;
      root.sleep(300);
    }
    throw new Error(`카카오톡 채팅방 "${targetRoom}"을 찾을 수 없습니다`);
  }

  const MONEY_SCREEN_RE = /카카오페이|kakaopay|송금|이체|보낼까요|보낼\s*금액|얼마를\s*보낼까요|받는\s*분|받는\s*사람|결제|선물하기|정산하기|계좌번호|잔액|\d\s*원|₩\s*\d|\$\s*\d|\d\s*krw/i;

  function moneyElement(screen) {
    return (screen.elements || []).find((e) => {
      if (e.on_screen === false || e.role === 'application') return false;
      const text = [e.label, e.value, e.hint].filter((x) => typeof x === 'string').join(' ');
      return MONEY_SCREEN_RE.test(text);
    });
  }

  function assertNotMoneyScreen(screen) {
    const hit = moneyElement(screen);
    if (hit) {
      throw new Error(`안전 차단: 금융/카카오페이 화면이 감지되어 작업을 중단합니다 (${hit.label || hit.value || ''})`);
    }
  }

  function assertSafeMessage(message) {
    if (MONEY_SCREEN_RE.test(message)) {
      throw new Error('안전 차단: 금융 관련 메시지는 입력할 수 없습니다');
    }
  }

  function findInputField(screen) {
    const { height } = screenSize(screen);
    const fields = (screen.elements || []).filter((e) =>
      e.on_screen !== false && e.frame && e.frame.y > height * 0.4 && e.role !== 'search_field' &&
      (e.role === 'text_field' || (e.traits || []).includes('text_field') || /메시지\s*입력|입력창/.test(e.label || '')),
    );
    return fields.length === 1 ? fields[0] : null;
  }

  // A missing field or unreadable value is never evidence of an empty composer.
  function inspectDraft(screen, room, expected) {
    const header = headerMatchesRoom(screen, room);
    const input = findInputField(screen);
    const value = typeof input?.value === 'string' ? input.value : null;
    let mismatch = null;
    if (!header) mismatch = 'room_mismatch';
    else if (value === null || (expected !== undefined && value !== expected)) mismatch = 'draft_mismatch';
    return { screen, header, input, value, mismatch };
  }

  function readDraft(room, expected) {
    let screen;
    try {
      screen = root.read();
    } catch {
      return { mismatch: 'draft_mismatch' };
    }
    return inspectDraft(screen, room, expected);
  }

  function unknown(code, message) {
    return { outcome: 'unknown', error: { code, message } };
  }

  function changeDraft(room, before, text) {
    if (before.mismatch) return { skippedReason: before.mismatch };
    assertNotMoneyScreen(before.screen);
    root.tap(centerOf(before.input), { timeout_ms: 0 });
    root.sleep(300);
    const focused = readDraft(room, before.value);
    if (focused.mismatch) return { skippedReason: focused.mismatch };
    if (focused.input.focused === false || (focused.screen.elements || []).some((e) => e.focused && e !== focused.input)) {
      return { skippedReason: 'draft_mismatch' };
    }
    assertNotMoneyScreen(focused.screen);
    const typed = root.type(text, { clear: before.value !== '', submit: false });
    root.sleep(300);
    const after = readDraft(room, text);
    const warning = typeof typed.warning === 'string' ? typed.warning : typed.warning?.code;
    if (after.mismatch || typed.warning || typed.verified === false || typed.outcome === 'unknown') {
      return unknown(warning || 'draft_unverified', '입력 후 같은 채팅방에서 입력창 내용을 확인하지 못했습니다.');
    }
    assertNotMoneyScreen(after.screen);
    return { draft: after };
  }

  function ensureDraft(screen, room, message, { overwrite = false, confirming = false, requireExisting = false } = {}) {
    const before = inspectDraft(screen, room);
    if (before.mismatch) throw new Error('카카오톡 채팅방 또는 메시지 입력창을 확인할 수 없습니다');
    if (before.value === message) {
      const current = readDraft(room, message);
      if (current.mismatch) throw new Error('채팅방 또는 입력창 내용이 바뀌었습니다');
      assertNotMoneyScreen(current.screen);
      return { draft: current, wroteDraft: false };
    }
    if (before.value !== '' && !overwrite) {
      const sample = before.value.slice(0, 30);
      throw new Error(confirming
        ? `입력창에 작성 중인 다른 글("${sample}")이 있어 전송을 중단합니다.`
        : `입력창에 이미 작성 중인 초안이 있습니다("${sample}"). 덮어쓰려면 overwriteDraft=true를 지정하세요.`);
    }
    if (requireExisting) throw new Error('승인된 초안이 입력창에 없습니다');
    const result = changeDraft(room, before, message);
    if (result.skippedReason) throw new Error('채팅방 또는 입력창 내용이 바뀌었습니다');
    if (result.error) throw Object.assign(new Error(result.error.message), { outcome: result.outcome, code: result.error.code });
    return { draft: result.draft, wroteDraft: true };
  }

  root.kakaoRooms = {
    headerMatchesRoom, matchingRows, openRoom, openChatsTab,
    moneyElement, assertSafeMessage, assertNotMoneyScreen, readDraft, changeDraft, ensureDraft, unknown,
  };
})(globalThis);
