// [전송 취소] 승인 대상 방과 초안이 모두 일치할 때만 입력창을 비웁니다.
const { readDraft, changeDraft } = kakaoRooms;
const app = typeof args.app === 'string' && args.app.trim() ? args.app.trim() : 'com.iwilab.KakaoTalk';
const room = typeof args.room === 'string' ? args.room.trim() : '';
const expectedMessage = args.expectedMessage ?? args.message;
const clearInput = args.clearInput !== false && args.clearInput !== 'false';
const result = { app: 'kakao', cancelled: true, sent: false, cleared: false, skippedReason: null };
if (args.wroteDraft === false || args.wroteDraft === 'false') return { ...result, skippedReason: 'not_owned' };
if (clearInput && !room) throw new Error('args.room is required');
if (clearInput && (typeof expectedMessage !== 'string' || !expectedMessage.trim())) {
  throw new Error('args.expectedMessage or args.message is required');
}

launch(app, { restart: false });
sleep(300);

if (!clearInput) return result;
const before = readDraft(room, expectedMessage);
const changed = changeDraft(room, before, '');
if (!changed.draft) return { ...result, ...changed };
return { ...result, cleared: true };
