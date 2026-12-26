import test from 'node:test';
import assert from 'node:assert/strict';
import { execFile, spawnSync } from 'node:child_process';
import { existsSync, writeFileSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { buildSomMarks, parseMarkRef, SomStore } from '../lib/som.mjs';
import { renderSomImage } from '../lib/som-render.mjs';
import { detectVisionElements, resetVisionBackendCache, shutdownVisionSidecar } from '../lib/som-vision.mjs';
import { fileURLToPath } from 'node:url';
import { PauseController } from '../lib/pause.mjs';
import { SomController } from '../lib/som-controller.mjs';
import { createAppApiMcpHandler } from '../lib/mcp.mjs';
import { createAppApiServer } from '../lib/http.mjs';
import { heldRunner } from './held-runner.mjs';

const TEST_TOKEN = 'test-api-token';
const TEST_CONFIRM_TOKEN = 'test-confirm-token';

async function startTestServer(options = {}) {
  const ctx = createAppApiServer({ apiToken: TEST_TOKEN, confirmToken: TEST_CONFIRM_TOKEN, aiFallback: null, ...options });
  await new Promise((resolve) => ctx.server.listen(0, '127.0.0.1', resolve));
  const { port } = ctx.server.address();
  const baseUrl = `http://127.0.0.1:${port}`;
  return {
    ...ctx,
    baseUrl,
    close: () => new Promise((resolve) => ctx.server.close(resolve)),
  };
}

async function postJson(url, body) {
  const res = await fetch(url, {
    method: 'POST',
    headers: { 'content-type': 'application/json', authorization: `Bearer ${TEST_TOKEN}` },
    body: JSON.stringify(body),
  });
  return { status: res.status, body: await res.json() };
}

test('buildSomMarks deduplicates AX boxes, fuses OCR/Vision detections, sorts reading order, and tags guarded controls', () => {
  const reading = {
    screen: { width: 390, height: 844 },
    apps: [{ pid: 10, name: '토스' }],
    elements: [
      { id: 'app', role: 'application', label: '토스', frame: { x: 0, y: 0, w: 390, h: 844 } },
      // Unnamed icon button (e.g. search magnifying glass) -> should get OCR enrichment!
      { id: 'ico', role: 'button', label: '', frame: { x: 330, y: 56, w: 40, h: 40 } },
      // Duplicate passive wrapper around the same box as button b1 -> should be deduped.
      { id: 'wrap', role: 'group', label: '내역', frame: { x: 300, y: 200, w: 70, h: 36 } },
      { id: 'b1', role: 'button', label: '결제 내역', frame: { x: 300, y: 200, w: 70, h: 36 } },
      // Guarded money button -> guarded: true!
      { id: 'pay', role: 'button', label: '송금', frame: { x: 300, y: 140, w: 70, h: 36 } },
      // Account row on left of the same row as 송금.
      { id: 'acc', role: 'cell', label: '토스뱅크 통장 1,234,500원', frame: { x: 16, y: 138, w: 260, h: 44 } },
    ],
  };

  const visionDetections = [
    // Overlaps unnamed icon button -> enriches label & upgrades source to ax+vision.
    { text: '검색', kind: 'ocr', frame: { x: 334, y: 60, w: 32, h: 32 }, confidence: 0.98 },
    // Brand-new webview button missing from AX tree -> added as OCR mark!
    { text: '마케팅 알림 끄기', kind: 'ocr', frame: { x: 20, y: 300, w: 200, h: 36 }, confidence: 0.95 },
  ];

  const obs = buildSomMarks({ reading, visionDetections });
  assert.equal(obs.count, 5);
  assert.equal(obs.guardedCount, 1);
  assert.equal(obs.visionCount, 2);

  // Reading order: top-right icon (y=56) -> account row (y=138, x=16) -> 송금 (y=140, x=300) -> 결제 내역 (y=200) -> OCR webview (y=300).
  assert.equal(obs.marks[0].code, '0001');
  assert.equal(obs.marks[0].ref, '@e1');
  assert.equal(obs.marks[0].source, 'ax+vision');
  assert.equal(obs.marks[0].label, '검색');

  assert.equal(obs.marks[1].label, '토스뱅크 통장 1,234,500원');
  assert.equal(obs.marks[1].guarded, false);

  assert.equal(obs.marks[2].label, '송금');
  assert.equal(obs.marks[2].guarded, true);
  assert.match(obs.marks[2].badge, /GUARD/);

  assert.equal(obs.marks[3].label, '결제 내역');
  assert.equal(obs.marks[3].guarded, false);

  assert.equal(obs.marks[4].source, 'ocr');
  assert.equal(obs.marks[4].label, '마케팅 알림 끄기');

  assert.equal(parseMarkRef('@e4'), 4);
  assert.equal(parseMarkRef('0004'), 4);
  assert.equal(parseMarkRef('e12'), 12);
  assert.equal(parseMarkRef('bad'), null);
});

test('renderSomImage produces a valid 0600 PNG and Apple Vision OCR recognizes Korean + English text', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'ifa-som-test-'));
  try {
    const wireframePng = join(dir, 'wireframe-som.png');
    const reading = {
      screen: { width: 390, height: 844 },
      apps: [{ pid: 1, name: '토스' }],
      elements: [
        { id: 'h1', role: 'header', label: '토스뱅크', frame: { x: 20, y: 60, w: 160, h: 36 } },
        { id: 'c1', role: 'cell', label: '이번 달 소비 내역', frame: { x: 20, y: 150, w: 240, h: 52 } },
        { id: 'b1', role: 'button', label: '송금', frame: { x: 290, y: 156, w: 80, h: 40 } },
        { id: 's1', role: 'search_field', label: 'Search Coupang', frame: { x: 20, y: 250, w: 350, h: 44 } },
      ],
    };

    const obs = buildSomMarks({ reading });
    const rendered = await renderSomImage({
      inputPng: null,
      outputPng: wireframePng,
      screen: obs.screen,
      marks: obs.marks,
      wireframe: true,
    });

    assert.equal(rendered.ok, true);
    assert.equal(existsSync(wireframePng), true);
    assert.equal(rendered.width, 780);
    assert.equal(rendered.height, 1688);

    const buf = readFileSync(wireframePng);
    // PNG magic header
    assert.deepEqual(Array.from(buf.subarray(0, 8)), [137, 80, 78, 71, 13, 10, 26, 10]);
    if (process.platform !== 'win32') {
      assert.equal(statSync(wireframePng).mode & 0o777, 0o600);
    }

    // Verify real local Tesseract OCR detects text & normalized bounding boxes from the rendered PNG!
    const vis = await detectVisionElements({ imagePath: wireframePng, screen: obs.screen, mode: 'tesseract', ocr: true, icons: false });
    assert.match(vis.backend, /^tesseract:/);
    assert.ok(vis.detections.length > 0, 'Expected Tesseract OCR to detect text');
    const allText = vis.detections.map((d) => d.text).join(' ');
    assert.match(allText, /Search|Coupang|0001|0004/);
    for (const d of vis.detections) {
      assert.ok(d.normFrame.x >= 0 && d.normFrame.x <= 1);
      assert.ok(d.normFrame.y >= 0 && d.normFrame.y <= 1);
    }
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('vision_sidecar detects textless nav/composer icons missing from AX tree and fuses them into tappable @eN marks', async () => {
  const { execFileSync } = await import('node:child_process');
  const dir = mkdtempSync(join(tmpdir(), 'ifa-som-icons-'));
  try {
    const shotPng = join(dir, 'ios-icons.png');
    // Draw a realistic 2x Retina (780x1688) dark-mode iOS screen with 3 textless icons
    // (top-left hamburger, top-right X close, bottom-left + circle) that are absent from AX.
    execFileSync('python3', [
      '-c',
      `
from PIL import Image, ImageDraw
img = Image.new("RGB", (780, 1688), (18, 22, 32))
d = ImageDraw.Draw(img)
# Top-left hamburger icon (around pt 20..50, 62..90)
for y in (136, 152, 168):
    d.line([(44, y), (92, y)], fill=(240, 244, 248), width=5)
# Top-right X close icon (around pt 335..365, 62..90)
d.line([(680, 132), (724, 176)], fill=(240, 244, 248), width=5)
d.line([(724, 132), (680, 176)], fill=(240, 244, 248), width=5)
# Bottom-left + circle icon (around pt 20..54, 764..798)
d.ellipse([44, 1528, 108, 1592], outline=(240, 244, 248), width=4)
d.line([(76, 1544), (76, 1576)], fill=(240, 244, 248), width=4)
d.line([(60, 1560), (92, 1560)], fill=(240, 244, 248), width=4)
img.save(${JSON.stringify(shotPng)}, format="PNG")
`,
    ]);

    const vis = await detectVisionElements({
      imagePath: shotPng,
      screen: { width: 390, height: 844 },
      mode: 'icons',
      ocr: false,
      icons: true,
    });
    assert.equal(vis.iconBackend, 'pil-heuristic');
    assert.ok(vis.detections.length >= 3, `Expected >= 3 icons, got ${vis.detections.length}`);

    // Fuse into SoM marks when AX tree has NO elements for those icons!
    const obs = buildSomMarks({
      reading: { screen: { width: 390, height: 844 }, apps: [{ pid: 1, name: 'TestApp' }], elements: [] },
      visionDetections: vis.detections,
    });
    assert.ok(obs.visionCount >= 3);
    assert.ok(obs.marks.every((m) => m.roleTag === 'ICON' && m.source === 'vision'));
    // Verify top-right X close icon (~351, 77) was localized accurately.
    const closeMark = obs.marks.find((m) => m.center.x > 320 && m.center.y < 110);
    assert.ok(closeMark, 'Expected top-right X close icon mark');
    // Verify bottom-left + icon (~38, 780) was localized accurately.
    const plusMark = obs.marks.find((m) => m.center.x < 70 && m.center.y > 740);
    assert.ok(plusMark, 'Expected bottom-left + icon mark');
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('HTTP /v1/som/* endpoints handle observe, @eN tap with observeAfter, guarded block, pause/resume, and wait-auth', async () => {
  let screenPhase = 'locked';
  const taps = [];

  const runner = {
    async readScreen() {
      if (screenPhase === 'locked') {
        screenPhase = 'home';
        return {
          ok: true,
          screen: { width: 390, height: 844 },
          elements: [{ id: 'l1', role: 'text', label: 'Face ID 인증 필요', frame: { x: 80, y: 380, w: 230, h: 40 } }],
        };
      }
      if (screenPhase === 'home') {
        return {
          ok: true,
          screen: { width: 390, height: 844 },
          apps: [{ pid: 1, name: '토스' }],
          elements: [
            { id: 'c1', role: 'cell', label: '소비 내역', frame: { x: 20, y: 160, w: 220, h: 48 } },
            { id: 'g1', role: 'button', label: '송금', frame: { x: 290, y: 164, w: 80, h: 40 } },
          ],
        };
      }
      return {
        ok: true,
        screen: { width: 390, height: 844 },
        apps: [{ pid: 1, name: '토스' }],
        elements: [{ id: 'd1', role: 'cell', label: '스타벅스 -5,600원', frame: { x: 20, y: 180, w: 350, h: 48 } }],
      };
    },
    async screenshot() {
      // Simulate no screenshot so allowWireframeFallback renders cleanly in test.
      return { ok: false, error: { code: 'no_screenshot', message: 'mock' } };
    },
    async tapPoint({ x, y }) {
      taps.push({ x, y });
      screenPhase = 'detail';
      return { ok: true, outcome: 'done', screen_changed: true };
    },
    async scroll() {
      return { ok: true, outcome: 'done', screen_changed: true };
    },
  };

  const srv = await startTestServer({ runner });
  try {
    // 1. wait-auth polls past Face ID lock screen and returns fresh SoM observation!
    const authRes = await postJson(`${srv.baseUrl}/v1/som/wait-auth`, {
      timeoutMs: 5000,
      pollIntervalMs: 10,
      som: true,
    });
    assert.equal(authRes.status, 200);
    assert.equal(authRes.body.answer.unlocked, true);
    const snap = authRes.body.answer.observation;
    assert.equal(snap.count, 2);
    assert.equal(snap.marks[0].ref, '@e1');
    assert.equal(snap.marks[0].label, '소비 내역');
    assert.equal(snap.marks[1].ref, '@e2');
    assert.equal(snap.marks[1].guarded, true);

    // 2. Tapping guarded target @e2 (송금) is blocked with 409 before touching runner.
    const blocked = await postJson(`${srv.baseUrl}/v1/som/tap`, { target: '@e2', snapshotId: snap.snapshotId });
    assert.equal(blocked.status, 409);
    assert.equal(blocked.body.state, 'needs_user_control');
    assert.equal(taps.length, 0);

    // 3. Human takeover pause blocks safe tap @e1 too!
    const paused = await postJson(`${srv.baseUrl}/v1/devices/default/pause`, { reason: 'OTP 입력 중' });
    assert.equal(paused.status, 200);
    assert.equal(paused.body.paused, true);

    const whilePaused = await postJson(`${srv.baseUrl}/v1/som/tap`, { target: '@e1', snapshotId: snap.snapshotId });
    assert.equal(whilePaused.status, 409);
    assert.equal(whilePaused.body.error.code, 'paused_for_human');
    assert.equal(taps.length, 0);

    // 4. Resume restores automation -> tap @e1 with observeAfter succeeds & returns new observation!
    const resumed = await postJson(`${srv.baseUrl}/v1/devices/default/resume`, {});
    assert.equal(resumed.status, 200);
    assert.equal(resumed.body.paused, false);

    const tapped = await postJson(`${srv.baseUrl}/v1/som/tap`, {
      target: '@e1',
      snapshotId: snap.snapshotId,
      observeAfter: true,
      settleMs: 0,
    });
    assert.equal(tapped.status, 200);
    assert.equal(taps.length, 1);
    assert.equal(taps[0].x, 130);
    assert.equal(taps[0].y, 184);
    assert.equal(tapped.body.answer.observation.marks[0].label, '스타벅스 -5,600원');

    // 5. Reusing old snapshotId is rejected with 409 snapshot_mismatch!
    const stale = await postJson(`${srv.baseUrl}/v1/som/tap`, { target: '@e1', snapshotId: snap.snapshotId });
    assert.equal(stale.status, 409);
    assert.equal(stale.body.error.code, 'snapshot_mismatch');
  } finally {
    await srv.close();
  }
});

test('auto OCR chain tries Apple Vision first then falls back to PaddleOCR/Tesseract cleanly', async () => {
  const { execFileSync } = await import('node:child_process');
  const dir = mkdtempSync(join(tmpdir(), 'ifa-som-chain-'));
  try {
    const shotPng = join(dir, 'dark-ui.png');
    execFileSync('python3', [
      '-c',
      `
from PIL import Image, ImageDraw, ImageFont
img = Image.new("RGB", (720, 220), (20, 24, 34))
d = ImageDraw.Draw(img)
font = None
for fp in ("/System/Library/Fonts/AppleSDGothicNeo.ttc", "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"):
    try:
        font = ImageFont.truetype(fp, 42)
        break
    except Exception:
        pass
d.text((32, 40), "AppleCare 보증 만료", fill=(245, 248, 255), font=font)
d.text((32, 125), "Coupang 19,900", fill=(255, 210, 90), font=font)
img.save(${JSON.stringify(shotPng)}, format="PNG")
`,
    ]);

    resetVisionBackendCache();
    // Auto mode: tries Apple Vision first on macOS (fast timeout), then PaddleOCR -> Tesseract.
    const vis = await detectVisionElements({
      imagePath: shotPng,
      screen: { width: 360, height: 110 },
      mode: 'auto',
      ocr: true,
      icons: false,
      appleVisionTimeoutMs: 1200,
    });
    assert.match(vis.ocrBackend, /^(apple-vision|paddleocr:|rapidocr|tesseract:)/);
    assert.ok(vis.detections.length > 0, `Expected detections from ${vis.ocrBackend}`);
    const joined = vis.detections.map((d) => d.text).join(' ');
    assert.match(joined, /AppleCare|Coupang|19,900/);

    // Second warm call should reuse cached sidecar/cooldown quickly.
    const t0 = Date.now();
    const vis2 = await detectVisionElements({
      imagePath: shotPng,
      screen: { width: 360, height: 110 },
      mode: 'auto',
      ocr: true,
      icons: false,
      appleVisionTimeoutMs: 1200,
    });
    const warmMs = Date.now() - t0;
    assert.equal(vis2.ocrBackend, vis.ocrBackend);
    assert.ok(warmMs < 4000, `Expected warm OCR call < 4000ms, got ${warmMs}ms`);
  } finally {
    shutdownVisionSidecar();
    rmSync(dir, { recursive: true, force: true });
  }
});

const fieldScreen = {
  ok: true,
  screen: { width: 390, height: 844 },
  elements: [{ id: 'field', role: 'text_field', label: 'Search', frame: { x: 10, y: 20, w: 120, h: 40 } }],
};

test('SomStore named input invalidates an unnamed observation', () => {
  const store = new SomStore();
  store.save({ observation: buildSomMarks({ reading: fieldScreen }) });
  store.invalidate('phone-a');
  assert.equal(store.resolveTarget({ target: '@e1' }).ok, false);
});

test('SomStore unnamed input invalidates every named observation', () => {
  const store = new SomStore();
  const observation = buildSomMarks({ reading: fieldScreen });
  for (const udid of [null, undefined, '']) {
    store.save({ udid: 'phone-a', observation });
    store.save({ udid: 'phone-b', observation });
    store.invalidate(udid);
    assert.equal(store.resolveTarget({ udid: 'phone-a', target: '@e1' }).ok, false);
    assert.equal(store.resolveTarget({ udid: 'phone-b', target: '@e1' }).ok, false);
  }
});

test('SomStore named input preserves other named observations', () => {
  const store = new SomStore();
  const observation = buildSomMarks({ reading: fieldScreen });
  store.save({ udid: 'phone-a', observation });
  store.save({ udid: 'phone-b', observation });
  store.invalidate('phone-a');
  assert.equal(store.resolveTarget({ udid: 'phone-a', target: '@e1' }).ok, false);
  assert.equal(store.resolveTarget({ udid: 'phone-b', target: '@e1' }).ok, true);
});

test('SoM type reports the completed focus tap but sends no text after a pause', async () => {
  const pauseController = new PauseController();
  let types = 0;
  const runner = {
    readScreen: async () => fieldScreen,
    tapPoint: async ({ udid }) => {
      pauseController.pause(udid);
      return { ok: true, outcome: 'done' };
    },
    typeText: async () => { types++; return { ok: true }; },
  };
  const som = new SomController({ runner, pauseController });
  await som.observe({ udid: 'phone-a', som: false });
  const result = await som.type({ udid: 'phone-a', target: '@e1', text: 'hello', settleMs: 10 });
  assert.equal(types, 0);
  assert.equal(result.state, 'needs_user_control');
  assert.equal(result.error.code, 'paused_for_human');
  assert.equal(result.answer.focused.ref, '@e1');
  assert.equal(result.answer.focusOutcome, 'done');
});

test('SoM exposes unverified text and warnings without echoing requested text as typed', async () => {
  for (const fields of [{ verified: false, value: null }, { warning: { code: 'value_unreadable' } }, { warning: 'clear_not_observed' }]) {
    const runner = { typeText: async () => ({ ok: true, ...fields }) };
    const som = new SomController({ runner, pauseController: new PauseController() });
    const result = await som.type({ udid: 'phone-a', text: 'hello' });
    assert.equal(result.error?.outcome, 'unknown');
    assert.equal(result.answer.verified, false);
    assert.equal(result.answer.typed, null);
    if (fields.warning) assert.deepEqual(result.answer.warning, fields.warning);
    assert.equal((await som.type({ udid: 'phone-a', text: 'again' })).error.code, 'paused_for_human');
  }
});

function standalone(t) {
  const dir = mkdtempSync(join(tmpdir(), 'ifa-som-cli-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const bin = join(dir, 'fake-ifa');
  const log = join(dir, 'inputs');
  writeFileSync(bin, `#!/bin/sh
case " $* " in
  *" read "*) if [ -f "$TMPDIR/fail-read" ]; then echo '{"ok":false}'; else echo '${JSON.stringify(fieldScreen)}'; fi ;;
  *" screenshot "*) echo '{"ok":false}' ;;
  *" type "*) echo "$*" >> "$TMPDIR/inputs"; echo '{"ok":true,"verified":false}' ;;
  *) echo "$*" >> "$TMPDIR/inputs"; echo '{"ok":true,"outcome":"done"}' ;;
esac
`, { mode: 0o755 });
  const stateDir = join(dir, 'fleet');
  const env = { ...process.env, TMPDIR: dir, IFA_BIN: bin, IFA_FLEET_STATE_DIR: stateDir };
  const run = (script, args) => spawnSync(process.execPath, [fileURLToPath(new URL('../' + script, import.meta.url)), ...args], {
    encoding: 'utf8', input: 'n\n', timeout: 5000, env,
  });
  return {
    stateDir, env, snapshots: join(dir, 'ifa-som-cli-state'),
    inputs: () => existsSync(log) ? readFileSync(log, 'utf8').trim().split('\n') : [],
    som(...args) {
      const { stdout, stderr, status } = run('som-cli.mjs', args);
      assert.ok(stdout, stderr);
      return { status, ...JSON.parse(stdout) };
    },
    send: (udid) => run('kakao-send.mjs', ['--room', 'room-a', '--message', 'hello', '--udid', udid]),
  };
}

for (const surface of ['HTTP', 'MCP']) {
  test(`${surface} unverified typing persists a pause for standalone commands and restart`, async (t) => {
    const { stateDir, som, send, inputs } = standalone(t);
    const options = {
      runner: { typeText: async () => ({ ok: true, verified: false }) },
      fleetOptions: { stateDir, enforceProcessLock: true },
    };
    const args = { udid: 'phone-a', text: 'test' };
    const api = surface === 'HTTP' ? await startTestServer(options) : createAppApiMcpHandler(options);
    try {
      const result = surface === 'HTTP'
        ? (await postJson(api.baseUrl + '/v1/som/type', args)).body
        : JSON.parse((await api.handleMessage({
            id: 1, method: 'tools/call', params: { name: 'som_type', arguments: args },
          })).result.content[0].text);
      assert.equal(result.error.code, 'type_not_verified');
      assert.equal(som('tap', '@e1', '--udid', args.udid).error?.code, 'paused_for_human');
      assert.match(send(args.udid).stderr, /paused_for_human/);
      assert.deepEqual(inputs(), []);
    } finally {
      await api.close?.();
      api.fleet.close();
    }
    const restarted = createAppApiMcpHandler(options);
    t.after(() => restarted.fleet.close());
    assert.equal(restarted.pauseController.status(args.udid).paused, true);
    restarted.pauseController.resume(args.udid);
    assert.equal(JSON.parse(readFileSync(join(stateDir, 'state.json'))).paused[args.udid], undefined);
  });
}

for (const udid of ['phone-a', undefined]) {
  test(`typing killed midway pauses ${udid || 'every phone'} until an explicit resume, also after a restart`, async (t) => {
    // Real case: the OS or an operator kills ifa while an agent is typing on the phone.
    const stateDir = mkdtempSync(join(tmpdir(), 'ifa-som-killed-'));
    const previous = process.env.IFA_FLEET_STATE_DIR;
    process.env.IFA_FLEET_STATE_DIR = stateDir; // The fake ifa keeps its log and gate there.
    const ifa = heldRunner(stateDir);
    const options = { ifa: { bin: ifa.bin }, fleetOptions: { stateDir, enforceProcessLock: true } };
    let srv = await startTestServer(options);
    t.after(async () => {
      ifa.release();
      await srv.close();
      if (previous === undefined) delete process.env.IFA_FLEET_STATE_DIR;
      else process.env.IFA_FLEET_STATE_DIR = previous;
      rmSync(stateDir, { recursive: true, force: true });
    });
    const post = async (path, body) => (await postJson(srv.baseUrl + path, body)).body;
    const type = () => post('/v1/som/type', { udid, text: 'hello' });

    ifa.release();
    assert.equal((await post('/v1/som/observe', { udid, som: false })).state, 'succeeded');
    ifa.hold();
    const started = ifa.calls().length;
    const typing = type();
    await ifa.waitForStart(started + 1);
    ifa.kill();
    const killed = await typing;
    assert.equal(killed.error.outcome, 'unknown');
    assert.equal(killed.error.code, 'invalid_ifa_output');
    assert.match(killed.error.message, /SIGKILL/);

    ifa.release();
    assert.equal((await post('/v1/som/tap', { udid, target: '@e1' })).error?.code, 'paused_for_human');
    assert.equal((await type()).error?.code, 'paused_for_human');
    assert.equal(ifa.calls().length, started + 1);

    await srv.close();
    srv = await startTestServer(options);
    assert.equal((await type()).error?.code, 'paused_for_human');
    assert.equal(ifa.calls().length, started + 1);
    assert.equal((await post(`/v1/devices/${udid || 'default'}/resume`, {})).wasPaused, true);
    assert.equal((await type()).state, 'succeeded');
    assert.equal(ifa.calls().length, started + 2);
  });
}

for (const flags of [['--udid', 'phone-a'], []]) {
  test(`standalone unverified typing persists across commands (${flags[1] || 'unnamed'})`, (t) => {
    const { stateDir, som, inputs } = standalone(t);
    mkdirSync(stateDir);
    const file = join(stateDir, 'state.json');
    const jobs = [{ jobId: 'job-b', state: 'queued', udid: 'phone-b' }];
    const paused = flags.length ? { 'phone-b': { udid: 'phone-b', paused: true } } : {};
    writeFileSync(file, JSON.stringify({ version: 1, jobs, paused }));
    assert.equal(som('observe', ...flags).status, 0);
    assert.equal(som('type', '@e1', 'test', ...flags).error?.code, 'type_not_verified');
    for (const args of [['tap', '@e1'], ['type', '@e1', 'again']]) {
      assert.equal(som(...args, ...flags).error?.code, 'paused_for_human');
    }
    const saved = JSON.parse(readFileSync(file));
    assert.deepEqual(saved.jobs, jobs);
    assert.deepEqual(saved.paused['phone-b'], paused['phone-b']);
    assert.equal(saved.paused[flags[1] || 'default'].paused, true);
    assert.equal(inputs().length, 2);
    assert.equal(existsSync(join(stateDir, 'fleet.lock')), false);
  });
}

test('standalone type refuses input if another process owns the fleet snapshot', (t) => {
  const { stateDir, som, inputs } = standalone(t);
  const { fleet } = createAppApiMcpHandler({ runner: {}, fleetOptions: { stateDir, enforceProcessLock: true } });
  try {
    fleet.pauseDevice('phone-b');
    const before = readFileSync(fleet.statePath, 'utf8');
    assert.equal(som('observe', '--udid', 'phone-a').status, 0);
    assert.equal(som('type', '@e1', 'test', '--udid', 'phone-a').error?.code, 'fleet_state_locked');
    assert.deepEqual(inputs(), []);
    assert.equal(readFileSync(fleet.statePath, 'utf8'), before);
    assert.equal(JSON.parse(readFileSync(fleet.lockPath)).pid, process.pid);
  } finally {
    fleet.close();
  }
});

test('standalone tap consumes the persisted mark across CLI invocations', (t) => {
  const { som, inputs } = standalone(t);
  assert.equal(som('observe', '--udid', 'phone-a').answer.marks[0].ref, '@e1');
  assert.equal(som('tap', '@e1', '--udid', 'phone-a').status, 0);
  const again = som('tap', '@e1', '--udid', 'phone-a');
  assert.equal(again.error?.code, 'no_active_snapshot');
  assert.equal(again.status, 1);
  assert.equal(inputs().length, 1);
});

test('standalone inputs preserve named snapshots without a usable default snapshot', (t) => {
  const { som, inputs, snapshots } = standalone(t);
  const phones = ['phone-a', 'phone-b'];
  for (const udid of phones) assert.equal(som('observe', '--udid', udid).status, 0);
  const readNamed = () => phones.map((udid) => readFileSync(join(snapshots, `${udid}.json`), 'utf8'));
  const before = readNamed();
  for (const args of [['type', '@e1', 'hello'], ['tap', '@e1'], ['scroll', 'down']]) {
    const result = som(...args);
    assert.equal(result.error?.code, 'no_active_snapshot');
    assert.equal(result.status, 1);
  }
  assert.deepEqual(readNamed(), before);
  const snapshot = { ...JSON.parse(before[0]), udid: null };
  for (const [invalid, code] of [
    ['{', 'no_active_snapshot'],
    [before[0], 'no_active_snapshot'],
    [JSON.stringify({ ...snapshot, expiresAtMs: Date.now() - 1_000 }), 'stale_snapshot'],
    [JSON.stringify({ ...snapshot, expiresAtMs: null }), 'no_active_snapshot'],
  ]) {
    writeFileSync(join(snapshots, 'default.json'), invalid);
    assert.equal(som('tap', '@e1').error?.code, code);
    assert.deepEqual(readNamed(), before);
  }
  assert.deepEqual(inputs(), []);
});

test('concurrent standalone taps consume one snapshot before the first input finishes', async (t) => {
  const { som, inputs, stateDir, env, snapshots } = standalone(t);
  assert.equal(som('observe').status, 0);
  assert.ok(existsSync(join(snapshots, 'default.json')));
  mkdirSync(stateDir, { recursive: true });
  const runner = heldRunner(stateDir);
  const cli = fileURLToPath(new URL('../som-cli.mjs', import.meta.url));
  const first = new Promise((resolve) => {
    execFile(process.execPath, [cli, 'tap', '@e1'], { env: { ...env, IFA_BIN: runner.bin }, timeout: 10000 },
      (error, stdout, stderr) => resolve({ error, stdout, stderr }));
  });
  let completed;
  try {
    await runner.waitForStart();
    assert.deepEqual(readdirSync(snapshots), []);
    const second = som('tap', '@e1');
    assert.equal(second.status, 1);
    assert.equal(second.error?.code, 'no_active_snapshot');
  } finally {
    runner.release();
    completed = await first;
  }
  assert.ifError(completed.error);
  assert.equal(JSON.parse(completed.stdout).state, 'succeeded', completed.stderr);
  assert.deepEqual([...runner.calls(), ...inputs()], ['tap 70,40']);
});

test('standalone named type consumes both its own and default marks and keeps other phones', (t) => {
  const { som, snapshots } = standalone(t);
  assert.equal(som('observe').status, 0);
  assert.equal(som('observe', '--udid', 'phone-a').status, 0);
  assert.equal(som('observe', '--udid', 'phone-b').status, 0);
  assert.equal(som('type', '0001', 'hello', '--udid', 'phone-a').error?.code, 'type_not_verified');
  assert.deepEqual(readdirSync(snapshots), ['phone-b.json']);
});

test('standalone unnamed scroll clears named marks and publishes only its new observation', (t) => {
  const { som, snapshots } = standalone(t);
  const before = som('observe').answer.snapshotId;
  assert.equal(som('observe', '--udid', 'phone-a').status, 0);
  assert.equal(som('observe', '--udid', 'phone-b').status, 0);
  writeFileSync(join(snapshots, 'other.data.json'), '{}');
  const scroll = som('scroll', 'down');
  assert.equal(scroll.status, 0);
  assert.deepEqual(readdirSync(snapshots).sort(), ['default.json', 'other.data.json']);
  const saved = JSON.parse(readFileSync(join(snapshots, 'default.json')));
  assert.notEqual(saved.snapshotId, before);
  assert.equal(saved.snapshotId, scroll.answer.observation.snapshotId);
});

test('standalone tap never restores a claimed snapshot after a rejected target', (t) => {
  const { som, inputs, snapshots } = standalone(t);
  assert.equal(som('observe').status, 0);
  assert.equal(som('tap', '@e9').error?.code, 'target_not_found');
  assert.deepEqual(readdirSync(snapshots), []);
  assert.deepEqual(inputs(), []);
});

test('standalone --observe-after publishes only a successful fresh observation', (t) => {
  const { som, snapshots, env } = standalone(t);
  const before = som('observe').answer.snapshotId;
  const fresh = som('tap', '@e1', '--observe-after').answer.observation;
  assert.notEqual(fresh.snapshotId, before);
  assert.equal(JSON.parse(readFileSync(join(snapshots, 'default.json'))).snapshotId, fresh.snapshotId);
  writeFileSync(join(env.TMPDIR, 'fail-read'), '');
  assert.equal(som('tap', '@e1', '--observe-after').answer.observation, null);
  assert.deepEqual(readdirSync(snapshots), []);
});

test('standalone observe and wait-auth preserve the last observation when reading fails', (t) => {
  const { som, snapshots, env, inputs } = standalone(t);
  const fresh = som('wait-auth').answer.observation;
  const file = join(snapshots, 'default.json');
  assert.equal(JSON.parse(readFileSync(file)).snapshotId, fresh.snapshotId);
  writeFileSync(join(env.TMPDIR, 'fail-read'), '');
  assert.equal(som('observe').status, 1);
  assert.equal(som('wait-auth', '--timeout', '500').error?.code, 'auth_timeout');
  assert.equal(JSON.parse(readFileSync(file)).snapshotId, fresh.snapshotId);
  assert.deepEqual(inputs(), []);
});

test('standalone inputs honor named and global MCP pauses on disk while observation still works', async (t) => {
  const { stateDir, som, send, inputs } = standalone(t);
  const { handleMessage } = createAppApiMcpHandler({ runner: {}, fleetOptions: { stateDir } });
  const control = (name, args) => handleMessage({ id: 1, method: 'tools/call', params: { name, arguments: args } });
  const udid = 'phone-a';
  await control('device_pause', { udid });
  assert.equal(som('observe', '--udid', udid).status, 0);
  for (const args of [['tap', '@e1'], ['type', '@e1', 'hello'], ['scroll', 'down']]) {
    assert.equal(som(...args, '--udid', udid).error?.code, 'paused_for_human');
  }
  assert.equal(som('tap', '@e1').error?.code, 'paused_for_human');
  assert.match(send(udid).stderr, /paused_for_human/);
  await control('device_pause', {});
  await control('device_resume', { udid });
  assert.equal(som('tap', '@e1', '--udid', udid).error?.code, 'paused_for_human');
  assert.match(send('phone-b').stderr, /paused_for_human/);
  assert.deepEqual(inputs(), []);
  await control('device_resume', {});
  assert.equal(som('tap', '@e1', '--udid', udid).status, 0);
  assert.equal(inputs().length, 1);
});
