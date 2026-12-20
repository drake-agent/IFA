// QuickJS recipe helpers. Phone commands resolve against the installed script globals at call time.
(function (root) {
  'use strict';

  function screenSize(s) {
    return {
      width: (s && s.screen && s.screen.width) || (s && s.width) || 390,
      height: (s && s.screen && s.screen.height) || (s && s.height) || 844,
    };
  }

  function centerOf(el) {
    return { x: Math.round(el.frame.x + el.frame.w / 2), y: Math.round(el.frame.y + el.frame.h / 2) };
  }

  function norm(s) {
    return String(s || '').replace(/\s+/g, '').toLowerCase();
  }

  function cleanHeaderTitle(label) {
    return String(label || '')
      .trim()
      .replace(/\s*(?:\(\d+\)|\d+)$/, '')
      .trim();
  }

  function rowRoomName(label) {
    return cleanHeaderTitle(String(label || '').split(',')[0].trim());
  }

  function headerMatchesRoom(screen, targetRoom) {
    const wanted = norm(targetRoom);
    return (screen.elements || []).find((e) => {
      if (e.on_screen === false || !e.frame || typeof e.label !== 'string') return false;
      const isTopBar = e.role === 'header' || e.frame.y < 105;
      if (!isTopBar) return false;
      return norm(e.label) === wanted || norm(cleanHeaderTitle(e.label)) === wanted;
    });
  }

  function openRoom(targetRoom, ambiguous = '모호합니다') {
    let screen = root.read();
    if (headerMatchesRoom(screen, targetRoom)) {
      return screen;
    }
    const { height } = screenSize(screen);
    const chatTab = (screen.elements || []).find(
      (e) => e.on_screen !== false && e.frame && e.frame.y > height - 120 && typeof e.label === 'string' && /^채팅/.test(e.label.trim()),
    );
    if (chatTab) {
      root.tap(centerOf(chatTab), { timeout_ms: 0 });
      root.sleep(400);
    }
    const wanted = norm(targetRoom);
    for (let i = 0; i < 4; i += 1) {
      screen = root.read();
      const { height: curH } = screenSize(screen);
      const matches = (screen.elements || [])
        .filter((e) => e.on_screen !== false && e.frame && e.frame.y >= 90 && e.frame.y <= curH - 95)
        .filter((e) => e.role === 'cell' || e.role === 'button' || (e.traits || []).includes('button'))
        .filter((e) => typeof e.label === 'string' && norm(rowRoomName(e.label)) === wanted);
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

  function findInputField(screen) {
    const { height } = screenSize(screen);
    return (
      (screen.elements || []).find(
        (e) =>
          e.on_screen !== false &&
          e.frame &&
          e.frame.y > height * 0.4 &&
          (e.role === 'text_field' || e.role === 'search_field' || (e.traits || []).includes('text_field')),
      ) ||
      (screen.elements || []).find(
        (e) => e.on_screen !== false && e.frame && e.frame.y > height * 0.4 && typeof e.label === 'string' && /메시지\s*입력|입력창/.test(e.label),
      )
    );
  }

  root.kakaoRooms = { findInputField, screenSize, centerOf, norm, rowRoomName, headerMatchesRoom, openRoom };
})(globalThis);
