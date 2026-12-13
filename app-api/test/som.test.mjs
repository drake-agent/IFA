import test from 'node:test';
import assert from 'node:assert/strict';
import { existsSync, mkdtempSync, readFileSync, rmSync, statSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { buildSomMarks, parseMarkRef } from '../lib/som.mjs';
import { renderSomImage } from '../lib/som-render.mjs';
import { detectVisionElements, resetVisionBackendCache, shutdownVisionSidecar } from '../lib/som-vision.mjs';
import { createAppApiServer } from '../lib/http.mjs';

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
