// [전송 취소] 대기 중이던 카카오톡 초안이 승인 대상 방·내용과 일치할 때만 비우고 전송하지 않습니다
const app = typeof args.app === 'string' && args.app.trim() ? args.app.trim() : 'com.iwilab.KakaoTalk';
const room = typeof args.room === 'string' ? args.room.trim() : '';
const expectedMessage = typeof args.message === 'string' ? args.message.trim() : '';
const clearInput = args.clearInput !== false && args.clearInput !== 'false';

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

function headerMatchesRoom(screen, targetRoom) {
  const wanted = norm(targetRoom);
  return (screen.elements || []).find((e) => {
    if (e.on_screen === false || !e.frame || typeof e.label !== 'string') return false;
    const isTopBar = e.role === 'header' || e.frame.y < 105;
    if (!isTopBar) return false;
    return norm(e.label) === wanted || norm(cleanHeaderTitle(e.label)) === wanted;
  });
}

launch(app, { restart: false });
sleep(300);

let cleared = false;
let skippedReason = null;
if (clearInput) {
  const screen = read();
  const { height } = screenSize(screen);
  if (room && !headerMatchesRoom(screen, room)) {
    skippedReason = 'room_mismatch';
  } else {
    const inputEl = (screen.elements || []).find(
      (e) =>
        e.on_screen !== false &&
        e.frame &&
        e.frame.y > height * 0.4 &&
        (e.role === 'text_field' || e.role === 'search_field' || (e.traits || []).includes('text_field')),
    );
    const current = inputEl && typeof inputEl.value === 'string' ? inputEl.value.trim() : '';
    if (inputEl && current !== '') {
      if (expectedMessage && current !== expectedMessage) {
        skippedReason = 'draft_mismatch';
      } else {
        tap(centerOf(inputEl), { timeout_ms: 0 });
        sleep(200);
        type('', { clear: true, submit: false });
        cleared = true;
      }
    }
  }
}

log(`카카오톡 전송 취소 완료 (초안 비움: ${cleared}${skippedReason ? `, 사유: ${skippedReason}` : ''})`);
return {
  app: 'kakao',
  cancelled: true,
  sent: false,
  cleared,
  skippedReason,
};
