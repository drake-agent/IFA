// [2단계 승인 후 전송] 사용자가 명시적으로 확인한 뒤에만 카카오톡 메시지를 실제로 전송합니다
const confirmed = args.confirmed === true || args.confirmed === 'true';
if (!confirmed) {
  throw new Error('확인되지 않은 전송 요청입니다: args.confirmed = true 가 필요합니다');
}
const room = typeof args.room === 'string' ? args.room.trim() : '';
const message = typeof args.message === 'string' ? args.message.trim() : '';
if (!room) throw new Error('args.room is required');
if (!message) throw new Error('args.message is required');

const app = typeof args.app === 'string' && args.app.trim() ? args.app.trim() : 'com.iwilab.KakaoTalk';
const MONEY_SCREEN_RE = /카카오페이|kakaopay|송금|이체|보낼까요|보낼\s*금액|얼마를\s*보낼까요|받는\s*분|받는\s*사람|결제|선물하기|정산하기|계좌번호|잔액|\d\s*원|₩\s*\d|\$\s*\d|\d\s*krw/i;
const SAFE_SEND_LABELS = new Set(['전송', '메시지 전송', '보내기', 'send']);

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
    throw new Error(`안전 차단: 금융/카카오페이 화면이 감지되어 전송을 중단합니다 (${hit.label || hit.value || ''})`);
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

function findSafeSendButton(screen) {
  const { width, height } = screenSize(screen);
  return (screen.elements || []).find((e) => {
    if (e.on_screen === false || !e.frame || typeof e.label !== 'string') return false;
    const lbl = e.label.trim().toLowerCase();
    if (!SAFE_SEND_LABELS.has(lbl)) return false;
    const isBtn = e.role === 'button' || e.role === 'key' || (e.traits || []).includes('button');
    return isBtn && e.frame.y > height * 0.35 && e.frame.x > width * 0.55;
  });
}

launch(app, { restart: false });
sleep(400);

let screen = read();
assertNotMoneyScreen(screen);

// Verify we are in the exact approved room (if not, open it and verify exact header).
let headerEl = headerMatchesRoom(screen, room);
if (!headerEl) {
  const { height } = screenSize(screen);
  const wanted = norm(room);
  const matches = (screen.elements || [])
    .filter((e) => e.on_screen !== false && e.frame && e.frame.y >= 90 && e.frame.y <= height - 95)
    .filter((e) => e.role === 'cell' || e.role === 'button' || (e.traits || []).includes('button'))
    .filter((e) => typeof e.label === 'string' && norm(rowRoomName(e.label)) === wanted);
  if (matches.length !== 1) {
    throw new Error(`승인된 채팅방 "${room}"을 유일하게 찾을 수 없어 안전상 전송을 중단합니다 (일치 ${matches.length}개)`);
  }
  tap(centerOf(matches[0]), { timeout_ms: 0 });
  sleep(700);
  screen = read();
  assertNotMoneyScreen(screen);
  headerEl = headerMatchesRoom(screen, room);
  if (!headerEl) {
    throw new Error(`채팅방 상단 헤더에서 "${room}"을 정확히 확인할 수 없어 전송을 중단합니다`);
  }
}

const inputEl = findInputField(screen);
if (!inputEl) {
  throw new Error('카카오톡 메시지 입력창을 찾을 수 없습니다');
}

const currentDraft = typeof inputEl.value === 'string' ? inputEl.value.trim() : '';
if (currentDraft && currentDraft !== message) {
  throw new Error(
    `입력창에 작성 중인 다른 글("${currentDraft.slice(0, 30)}")이 있어 아무것도 입력하거나 전송하지 않고 중단합니다. ` +
      '그 글을 지우거나 보낸 뒤 다시 승인해 주세요.',
  );
}
if (!currentDraft) {
  tap(centerOf(inputEl), { timeout_ms: 0 });
  sleep(250);
  type(message, { clear: true, submit: false });
  sleep(350);
  screen = read();
  assertNotMoneyScreen(screen);
}

// Re-verify exact room header and exact input text immediately before tapping Send.
headerEl = headerMatchesRoom(screen, room);
if (!headerEl) {
  throw new Error(`전송 직전 채팅방 헤더가 "${room}"에서 바뀌어 전송을 중단합니다`);
}
const inputBeforeSend = findInputField(screen);
const textBeforeSend = inputBeforeSend && typeof inputBeforeSend.value === 'string' ? inputBeforeSend.value.trim() : '';
if (textBeforeSend && textBeforeSend !== message) {
  throw new Error(`전송 직전 입력창 내용("${textBeforeSend.slice(0, 30)}")이 승인된 메시지와 달라 전송을 중단합니다`);
}

const sendBtn = findSafeSendButton(screen);
if (!sendBtn) {
  throw new Error('카카오톡 전송 버튼을 찾을 수 없습니다 (전송/보내기/Send)');
}

const tapped = tap(centerOf(sendBtn), {
  timeout_ms: 0,
  hint: '카카오톡 보내기 버튼이 머니 가드에 막혔다면 ~/.config/ifa/config.toml의 [guard]에 allow_chat_send_apps = ["com.iwilab.KakaoTalk", "카카오톡"]을 추가한 뒤 `ifa stop`으로 재시작하세요.',
});

// Post-send verification: confirm screen changed or composer cleared.
sleep(300);
const afterSend = read();
const inputAfter = findInputField(afterSend);
const remaining = inputAfter && typeof inputAfter.value === 'string' ? inputAfter.value.trim() : '';
const inputCleared = remaining === '';
if (!tapped.screen_changed && !inputCleared) {
  throw new Error('전송 버튼을 눌렀으나 화면 변화나 입력창 비움이 확인되지 않았습니다. 카톡 화면을 직접 확인하세요.');
}

log(`카카오톡 전송 완료: "${room}" ← "${message.slice(0, 30)}"`);
return {
  app: 'kakao',
  sent: true,
  room,
  verifiedHeader: headerEl.label.trim(),
  message,
  sendButtonLabel: sendBtn.label.trim(),
  screenChanged: tapped.screen_changed === true,
  inputCleared,
};
