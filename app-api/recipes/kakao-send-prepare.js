// [1단계 확인 준비] 카카오톡 채팅방과 최근 대화를 확인합니다. 보내기 버튼은 절대 누르지 않습니다.
const room = typeof args.room === 'string' ? args.room.trim() : '';
const message = typeof args.message === 'string' ? args.message.trim() : '';
if (!room) throw new Error('args.room is required');
if (!message) throw new Error('args.message is required');

// stage: 'verify' (기본값: 보내기/입력창을 아예 열지 않고 채팅방·최근 대화만 읽기 전용 확인)
//        'draft'  (입력창에 초안만 입력하고 보내기는 누르지 않고 대기)
const stage = args.stage === 'draft' ? 'draft' : 'verify';
const overwriteDraft = args.overwriteDraft === true || args.overwriteDraft === 'true';
const contextLimit = Math.max(1, Math.min(10, Number(args.contextLimit) || 5));
const app = typeof args.app === 'string' && args.app.trim() ? args.app.trim() : 'com.iwilab.KakaoTalk';

const MONEY_SCREEN_RE = /카카오페이|kakaopay|송금|이체|보낼까요|보낼\s*금액|얼마를\s*보낼까요|받는\s*분|받는\s*사람|결제|선물하기|정산하기|계좌번호|잔액|\d\s*원|₩\s*\d|\$\s*\d|\d\s*krw/i;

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

function assertNotMoneyScreen(screen) {
  const hit = (screen.elements || []).find((e) => {
    if (e.on_screen === false || e.role === 'application') return false;
    const text = [e.label, e.value, e.hint].filter((x) => typeof x === 'string').join(' ');
    return MONEY_SCREEN_RE.test(text);
  });
  if (hit) {
    throw new Error(`안전 차단: 금융/카카오페이 화면이 감지되어 전송 준비를 중단합니다 (${hit.label || hit.value || ''})`);
  }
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

function openRoom(targetRoom) {
  let screen = read();
  if (headerMatchesRoom(screen, targetRoom)) {
    return screen;
  }
  const { height } = screenSize(screen);
  const chatTab = (screen.elements || []).find(
    (e) => e.on_screen !== false && e.frame && e.frame.y > height - 120 && typeof e.label === 'string' && /^채팅/.test(e.label.trim()),
  );
  if (chatTab) {
    tap(centerOf(chatTab), { timeout_ms: 0 });
    sleep(400);
  }
  const wanted = norm(targetRoom);
  for (let i = 0; i < 4; i += 1) {
    screen = read();
    const { height: curH } = screenSize(screen);
    const matches = (screen.elements || [])
      .filter((e) => e.on_screen !== false && e.frame && e.frame.y >= 90 && e.frame.y <= curH - 95)
      .filter((e) => e.role === 'cell' || e.role === 'button' || (e.traits || []).includes('button'))
      .filter((e) => typeof e.label === 'string' && norm(rowRoomName(e.label)) === wanted);
    if (matches.length > 1) {
      throw new Error(`"${targetRoom}" 이름의 채팅방이 ${matches.length}개 있어 안전상 중단합니다`);
    }
    if (matches.length === 1) {
      tap(centerOf(matches[0]), { timeout_ms: 0 });
      sleep(700);
      return read();
    }
    const moved = scroll('down');
    if (!moved.screen_changed) break;
    sleep(300);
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

const roomScreen = openRoom(room);
assertNotMoneyScreen(roomScreen);

const headerEl = headerMatchesRoom(roomScreen, room);
if (!headerEl) {
  throw new Error(`열린 채팅방 상단 헤더에서 "${room}"을 정확히 확인할 수 없습니다`);
}

const recentMessages = extractRecentMessages(roomScreen, contextLimit);
let typedValue = null;
let sendUiOpened = false;

if (stage === 'draft') {
  const inputEl = findInputField(roomScreen);
  if (!inputEl) {
    throw new Error('카카오톡 메시지 입력창을 찾을 수 없습니다');
  }
  const existing = typeof inputEl.value === 'string' ? inputEl.value.trim() : '';
  if (existing && existing !== message && !overwriteDraft) {
    throw new Error(`입력창에 이미 작성 중인 초안이 있습니다("${existing.slice(0, 30)}"). 덮어쓰려면 overwriteDraft=true를 지정하세요.`);
  }
  tap(centerOf(inputEl), { timeout_ms: 0 });
  sleep(300);
  // NEVER submit during prepare step!
  const typed = type(message, { clear: true, submit: false });
  sleep(300);
  const after = read();
  assertNotMoneyScreen(after);
  const inputAfter = findInputField(after);
  typedValue = (inputAfter && inputAfter.value) || typed.value || message;
  sendUiOpened = true;
}

log(`카카오톡 전송 준비 완료 (${stage}): "${room}" ← "${message.slice(0, 30)}" (미전송)`);
return {
  app: 'kakao',
  prepared: true,
  sent: false,
  stage,
  sendUiOpened,
  room,
  verifiedHeader: headerEl.label.trim(),
  message,
  typedValue,
  recentMessages,
};
