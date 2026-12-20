// 카카오톡에서 지정한 채팅방을 열고 최근 메시지를 JSON으로 읽습니다 (읽기 전용)
const { screenSize, headerMatchesRoom, openRoom } = kakaoRooms;
const room = typeof args.room === 'string' ? args.room.trim() : '';
if (!room) {
  throw new Error('args.room is required');
}
const limit = Math.max(1, Math.min(50, Number(args.limit) || 20));
const app = typeof args.app === 'string' && args.app.trim() ? args.app.trim() : 'com.iwilab.KakaoTalk';

const MONEY_SCREEN_RE = /카카오페이|kakaopay|송금|이체|보낼까요|보낼\s*금액|얼마를\s*보낼까요|결제|정산하기|선물하기|\d\s*원|₩\s*\d|\$\s*\d|\d\s*krw/i;
const TIME_RE = /(오전|오후)\s*\d{1,2}(?::\d{2}|시\s*\d{1,2}분)/;

function extractMessages(screen, maxCount) {
  const { height } = screenSize(screen);
  const els = (screen.elements || [])
    .filter(
      (e) =>
        e.on_screen !== false &&
        e.frame &&
        e.frame.y >= 110 &&
        e.frame.y <= height - 100 &&
        typeof e.label === 'string' &&
        e.label.trim() !== '',
    )
    .filter((e) => !/^(뒤로|검색|메뉴|이모티콘|플러스|전송|보내기|Send|메시지 입력)$/.test(e.label.trim()))
    .sort((a, b) => a.frame.y - b.frame.y || a.frame.x - b.frame.x);

  const msgs = [];
  for (const el of els) {
    const raw = el.label.replace(/\s+/g, ' ').trim();
    if (el.role === 'text_field' || el.role === 'search_field') continue;
    const tm = raw.match(TIME_RE);
    msgs.push({
      text: raw,
      time: tm ? tm[0] : null,
      x: Math.round(el.frame.x),
      y: Math.round(el.frame.y),
    });
  }
  return msgs.slice(-maxCount);
}

launch(app, { restart: args.restart === true || args.restart === 'true' });
sleep(700);

const roomScreen = openRoom(room);
const hasMoneyUi = (roomScreen.elements || []).some(
  (e) => e.on_screen !== false && typeof e.label === 'string' && MONEY_SCREEN_RE.test(e.label),
);
const headerEl = headerMatchesRoom(roomScreen, room);
const messages = extractMessages(roomScreen, limit);

log(`카카오톡 "${room}" 최근 메시지 ${messages.length}건 읽기 완료`);
return {
  app: 'kakao',
  room,
  verifiedHeader: headerEl ? headerEl.label.trim() : null,
  hasMoneyUi,
  count: messages.length,
  messages,
};
