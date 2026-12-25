// [2단계 승인 후 전송] 사용자가 명시적으로 확인한 뒤에만 카카오톡 메시지를 실제로 전송합니다
const {
  headerMatchesRoom, matchingRows, assertSafeMessage, assertNotMoneyScreen,
  ensureDraft, readDraft, unknown,
} = kakaoRooms;
const confirmed = args.confirmed === true || args.confirmed === 'true';
if (!confirmed) {
  throw new Error('확인되지 않은 전송 요청입니다: args.confirmed = true 가 필요합니다');
}
const room = typeof args.room === 'string' ? args.room.trim() : '';
const message = typeof args.message === 'string' ? args.message : '';
if (!room) throw new Error('args.room is required');
if (!message.trim()) throw new Error('args.message is required');

const app = typeof args.app === 'string' && args.app.trim() ? args.app.trim() : 'com.iwilab.KakaoTalk';
assertSafeMessage(message);
const SAFE_SEND_LABELS = new Set(['전송', '메시지 전송', '보내기', 'send']);

function transcriptCount(screen) {
  const { height } = screenSize(screen);
  return (screen.elements || []).filter((e) =>
    e.on_screen !== false && e.frame && e.frame.y >= 110 && e.frame.y <= height - 100 &&
    ['text', 'static_text', 'cell'].includes(e.role) && e.label === message,
  ).length;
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
if (!headerMatchesRoom(screen, room)) {
  const matches = matchingRows(screen, room);
  if (matches.length !== 1) {
    throw new Error(`승인된 채팅방 "${room}"을 유일하게 찾을 수 없어 안전상 전송을 중단합니다 (일치 ${matches.length}개)`);
  }
  tap(centerOf(matches[0]), { timeout_ms: 0 });
  sleep(700);
  screen = read();
  assertNotMoneyScreen(screen);
}

const { draft } = ensureDraft(screen, room, message, { confirming: true, requireExisting: args.stage === 'draft' });
const sendBtn = findSafeSendButton(draft.screen);
if (!sendBtn) {
  throw new Error('카카오톡 전송 버튼을 찾을 수 없습니다 (전송/보내기/Send)');
}

const tapped = tap(centerOf(sendBtn), {
  timeout_ms: 0,
  hint: '카카오톡 보내기 버튼이 머니 가드에 막혔다면 ~/.config/ifa/config.toml의 [guard]에 allow_chat_send_apps = ["com.iwilab.KakaoTalk", "카카오톡"]을 추가한 뒤 `ifa stop`으로 재시작하세요.',
});

sleep(300);
const after = readDraft(room, '');
const inputCleared = !after.mismatch;
// A vanished composer and a new transcript entry can show a change missed by the tap snapshot.
const transcriptVerified = after.header && after.value === null && (!after.input || tapped.screen_changed === true) &&
  transcriptCount(after.screen) > transcriptCount(draft.screen);
if (!inputCleared && !transcriptVerified) {
  return {
    app: 'kakao', sent: false, room, message,
    ...unknown('send_unverified', '전송 결과를 확인하지 못했습니다. 다시 보내기 전에 대화를 직접 확인하세요.'),
  };
}

log(`카카오톡 전송 완료: "${room}" ← "${message.slice(0, 30)}"`);
return {
  app: 'kakao',
  sent: true,
  room,
  verifiedHeader: draft.header.label.trim(),
  message,
  sendButtonLabel: sendBtn.label.trim(),
  screenChanged: tapped.screen_changed === true,
  inputCleared,
};
