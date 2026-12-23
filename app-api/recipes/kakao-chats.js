// 카카오톡 채팅방 목록(방 이름·최근 메시지·시간·안 읽은 수)을 JSON으로 읽습니다
const limit = Math.max(1, Math.min(40, Number(args.limit) || 15));
const maxScrolls = Math.max(0, Math.min(6, args.maxScrolls !== undefined ? Number(args.maxScrolls) : 2));
const app = typeof args.app === 'string' && args.app.trim() ? args.app.trim() : 'com.iwilab.KakaoTalk';

const TIME_RE = /(오전|오후)\s*\d{1,2}(?::\d{2}|시\s*\d{1,2}분)|어제|\d{1,2}월\s*\d{1,2}일|\d{4}\.\d{1,2}\.\d{1,2}/;
const UNREAD_RE = /읽지\s*않은\s*메시지\s*(\d+)|안\s*읽은\s*메시지\s*(\d+)|(\d+)\s*개\s*안\s*읽음/;

function parseChatRow(raw) {
  const clean = raw.replace(/\s+/g, ' ').trim();
  const parts = clean.split(',').map((p) => p.trim()).filter(Boolean);
  const timeMatch = clean.match(TIME_RE);
  const unreadMatch = clean.match(UNREAD_RE);
  const unreadCount = unreadMatch ? Number(unreadMatch[1] || unreadMatch[2] || unreadMatch[3]) : 0;

  let room = parts[0] || clean;
  let lastMessage = parts.length > 1 ? parts.slice(1).join(', ') : '';
  if (timeMatch) {
    lastMessage = lastMessage.replace(timeMatch[0], '').trim();
  }
  if (unreadMatch) {
    lastMessage = lastMessage.replace(unreadMatch[0], '').trim();
  }
  lastMessage = lastMessage.replace(/^,\s*|,\s*$/g, '').trim();

  return {
    room,
    lastMessage: lastMessage || null,
    time: timeMatch ? timeMatch[0] : null,
    unreadCount: Number.isFinite(unreadCount) ? unreadCount : 0,
    rawLabel: clean,
  };
}

launch(app, { restart: args.restart === true || args.restart === 'true' });
sleep(700);
kakaoRooms.openChatsTab(read());

const { items: chats, scrolls } = readScrollingList({
  maxScrolls,
  limit,
  top: 90,
  bottomInset: 95,
  parseRow(label, el) {
    if (label.length < 2 || /^(채팅|친구|오픈채팅|쇼핑|더보기|검색|설정|새 채팅|뒤로)$/.test(label)) return null;
    const isRow =
      el.role === 'cell' ||
      el.role === 'button' ||
      (el.traits || []).includes('button') ||
      TIME_RE.test(label) ||
      label.includes(',');
    return isRow ? parseChatRow(label) : null;
  },
});

log(`카카오톡 채팅방 ${chats.length}개 조회 완료`);
return {
  app: 'kakao',
  count: chats.length,
  scrolls,
  chats,
};
