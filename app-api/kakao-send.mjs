#!/usr/bin/env node
/**
 * Interactive 2-step KakaoTalk send CLI helper.
 *
 * Usage:
 *   node app-api/kakao-send.mjs --room "엄마" --message "지금 출발해요"
 *   node app-api/kakao-send.mjs --room "엄마" --message "지금 출발해요" --stage draft --udid <UDID>
 *
 * Step 1: Runs `kakao-send-prepare` (default stage=verify: does NOT open the send UI yet!)
 *         and displays the room header, recent messages, and message to send.
 * Step 2: Prompts the user to type `y` / `yes` in the terminal before running `kakao-send-confirm`.
 */
import readline from 'node:readline/promises';
import { stdin as input, stdout as output } from 'node:process';
import { createIfaRunner, runCheckedRecipe } from './lib/ifa-runner.mjs';
import { pausedCall, StandalonePauseController } from './lib/pause.mjs';

function parseArgs(argv) {
  const opts = { room: '', message: '', stage: 'verify', udid: null };
  for (let i = 0; i < argv.length; i += 1) {
    const a = argv[i];
    if (a === '--room' && argv[i + 1]) opts.room = argv[++i];
    else if (a === '--message' && argv[i + 1]) opts.message = argv[++i];
    else if (a === '--stage' && argv[i + 1]) opts.stage = argv[++i];
    else if (a === '--udid' && argv[i + 1]) opts.udid = argv[++i];
    else if (a === '-h' || a === '--help') opts.help = true;
  }
  return opts;
}

const opts = parseArgs(process.argv.slice(2));
if (opts.help || !opts.room || !opts.message) {
  console.error('Usage: node app-api/kakao-send.mjs --room "<채팅방>" --message "<메시지>" [--stage verify|draft] [--udid <UDID>]');
  process.exit(opts.help ? 0 : 1);
}

const runner = createIfaRunner();
const pauseController = new StandalonePauseController();

async function run(action, options) {
  const { udid, room, message, stage } = opts;
  const refused = pausedCall(pauseController, udid);
  const result = refused || await runCheckedRecipe(runner, 'kakao-send-' + action, { room, message, stage, ...options }, { udid });
  if (!result.ok) {
    console.error(JSON.stringify(result, null, 2));
    process.exit(result.exitCode || 1);
  }
  return result;
}

console.log(`\n[1/2] 카카오톡 채팅방 확인 중... (stage=${opts.stage}, 아직 보내기 기능은 열지 않습니다)`);
const { outputs: preview } = await run('prepare');
console.log('\n================ 전송 전 확인 ================');
console.log(`채팅방 (요청): ${opts.room}`);
console.log(`채팅방 (화면): ${preview.verifiedHeader || '(미확인)'}`);
console.log(`보내기 UI 열림: ${preview.sendUiOpened ? '예 (초안 입력됨)' : '아니오 (읽기 전용 확인)'}`);
if (Array.isArray(preview.recentMessages) && preview.recentMessages.length > 0) {
  console.log('최근 대화:');
  for (const m of preview.recentMessages) {
    console.log(`  - ${m}`);
  }
}
console.log(`보낼 메시지: ${opts.message}`);
console.log('==============================================\n');

const rl = readline.createInterface({ input, output });
const answer = (await rl.question('이 내용으로 카카오톡 전송을 실행할까요? [y/N]: ')).trim().toLowerCase();
rl.close();

if (answer !== 'y' && answer !== 'yes') {
  console.log('\n[취소됨] 메시지를 보내지 않았습니다.');
  if (opts.stage === 'draft' && preview.wroteDraft === true) {
    await run('cancel', { clearInput: true });
  }
  process.exit(0);
}

console.log('\n[2/2] 승인 확인됨 — 카카오톡 전송 실행 중...');
const sent = await run('confirm', { confirmed: true });
console.log(JSON.stringify(sent, null, 2));
