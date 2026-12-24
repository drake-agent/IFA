// [1단계 확인 준비] 카카오톡 채팅방과 최근 대화를 확인합니다. 보내기 버튼은 절대 누르지 않습니다.
const { assertSafeMessage, assertNotMoneyScreen, ensureDraft, headerMatchesRoom, openRoom } = kakaoRooms;
const room = typeof args.room === 'string' ? args.room.trim() : '';
const message = typeof args.message === 'string' ? args.message : '';
if (!room) throw new Error('args.room is required');
if (!message.trim()) throw new Error('args.message is required');

// stage: 'verify' (기본값: 보내기/입력창을 아예 열지 않고 채팅방·최근 대화만 읽기 전용 확인)
//        'draft'  (입력창에 초안만 입력하고 보내기는 누르지 않고 대기)
const stage = args.stage === 'draft' ? 'draft' : 'verify';
const overwriteDraft = args.overwriteDraft === true || args.overwriteDraft === 'true';
const contextLimit = Math.max(1, Math.min(10, Number(args.contextLimit) || 5));
const app = typeof args.app === 'string' && args.app.trim() ? args.app.trim() : 'com.iwilab.KakaoTalk';

if (stage === 'draft') assertSafeMessage(message);

function extractRecentMessages(screen, maxCount) {
  const { height } = screenSize(screen);
  return (screen.elements || [])
    .filter(
      (e) =>
        e.on_screen !== false &&
        e.frame &&
        e.frame.y >= 110 &&
        e.frame.y <= height - 110 &&
        e.role !== 'text_field' &&
        e.role !== 'search_field' &&
        typeof e.label === 'string' &&
        e.label.trim() !== '' &&
        !/^(뒤로|검색|메뉴|이모티콘|플러스|전송|보내기|Send|메시지 입력)$/.test(e.label.trim()),
    )
    .sort((a, b) => a.frame.y - b.frame.y || a.frame.x - b.frame.x)
    .map((e) => e.label.replace(/\s+/g, ' ').trim())
    .slice(-maxCount);
}

launch(app, { restart: args.restart === true || args.restart === 'true' });
sleep(700);

const roomScreen = openRoom(room, '안전상 중단합니다');
assertNotMoneyScreen(roomScreen);

const headerEl = headerMatchesRoom(roomScreen, room);
if (!headerEl) {
  throw new Error(`열린 채팅방 상단 헤더에서 "${room}"을 정확히 확인할 수 없습니다`);
}

const recentMessages = extractRecentMessages(roomScreen, contextLimit);
const prepared = stage === 'draft' ? ensureDraft(roomScreen, room, message, { overwrite: overwriteDraft }) : null;

log(`카카오톡 전송 준비 완료 (${stage}): "${room}" ← "${message.slice(0, 30)}" (미전송)`);
return {
  app: 'kakao',
  prepared: true,
  sent: false,
  stage,
  sendUiOpened: prepared?.wroteDraft === true,
  wroteDraft: prepared?.wroteDraft === true,
  room,
  verifiedHeader: headerEl.label.trim(),
  message,
  typedValue: prepared?.draft.value ?? null,
  recentMessages,
};
