import { randomUUID } from 'node:crypto';
import { phoneKey } from './ifa-runner.mjs';

const CONTROL_ROLES = new Set([
  'button',
  'link',
  'switch',
  'adjustable',
  'key',
  'tab',
  'cell',
  'text_field',
  'search_field',
  'header',
]);

// Mirror IFA's money guard keywords so SoM visually tags guarded elements before an agent taps them.
const GUARD_KO_MONEY = [
  '송금',
  '이체',
  '결제',
  '구매',
  '주문',
  '충전',
  '출금',
  '환전',
  '매수',
  '매도',
  '납부',
  '후원',
  '기부',
  '대출신청',
  '보내기',
  '보낼게요',
  '보내요',
  '선물하기',
  '구독',
];
const GUARD_KO_VIEW = [
  '내역',
  '기록',
  '목록',
  '수단',
  '방법',
  '정보',
  '상세',
  '일시',
  '날짜',
  '번호',
  '영수증',
  '한도',
  '현황',
  '조회',
  '관리',
  '설정',
  '금액',
  '합계',
  '명세',
  '예정일',
];
const GUARD_EN_MONEY = new Set([
  'pay',
  'send',
  'transfer',
  'purchase',
  'buy',
  'order',
  'checkout',
  'withdraw',
  'donate',
  'subscribe',
  'tip',
  'reorder',
]);
const GUARD_EN_VIEW = new Set([
  'history',
  'list',
  'activity',
  'receipt',
  'receipts',
  'details',
  'statement',
  'statements',
  'status',
  'method',
  'methods',
  'settings',
]);

function squash(s) {
  return String(s || '').replace(/\s+/g, '').toLowerCase();
}

export function isGuardedLabel(text) {
  const sq = squash(text);
  if (!sq) return false;
  for (const verb of GUARD_KO_MONEY) {
    let from = 0;
    while (true) {
      const idx = sq.indexOf(verb, from);
      if (idx === -1) break;
      const rest = sq.slice(idx + verb.length);
      if (!GUARD_KO_VIEW.some((v) => rest.startsWith(v))) return true;
      from = idx + verb.length;
    }
  }
  const words = String(text)
    .split(/[^A-Za-z0-9]+/)
    .filter(Boolean)
    .map((w) => w.toLowerCase());
  for (let i = 0; i < words.length; i += 1) {
    if (GUARD_EN_MONEY.has(words[i]) && !GUARD_EN_VIEW.has(words[i + 1] || '')) {
      return true;
    }
  }
  return false;
}

export function extractScreenSize(reading) {
  return {
    width: (reading?.screen && Number(reading.screen.width)) || Number(reading?.width) || 390,
    height: (reading?.screen && Number(reading.screen.height)) || Number(reading?.height) || 844,
  };
}

export function isControlElement(el) {
  if (!el) return false;
  if (CONTROL_ROLES.has(String(el.role || '').toLowerCase())) return true;
  const traits = Array.isArray(el.traits) ? el.traits : [];
  return traits.some((t) => /button|link|adjustable|search|text_field|tab/i.test(String(t)));
}

export function rectArea(r) {
  return Math.max(0, r.w) * Math.max(0, r.h);
}

export function computeIoU(a, b) {
  const x1 = Math.max(a.x, b.x);
  const y1 = Math.max(a.y, b.y);
  const x2 = Math.min(a.x + a.w, b.x + b.w);
  const y2 = Math.min(a.y + a.h, b.y + b.h);
  const inter = Math.max(0, x2 - x1) * Math.max(0, y2 - y1);
  if (inter <= 0) return 0;
  const union = rectArea(a) + rectArea(b) - inter;
  return union > 0 ? inter / union : 0;
}

export function centerInside(inner, outer) {
  const cx = inner.x + inner.w / 2;
  const cy = inner.y + inner.h / 2;
  return cx >= outer.x && cx <= outer.x + outer.w && cy >= outer.y && cy <= outer.y + outer.h;
}

function clampRect(frame, width, height) {
  const x = Math.max(0, Math.min(width, Number(frame.x) || 0));
  const y = Math.max(0, Math.min(height, Number(frame.y) || 0));
  const x2 = Math.max(x, Math.min(width, (Number(frame.x) || 0) + (Number(frame.w) || 0)));
  const y2 = Math.max(y, Math.min(height, (Number(frame.y) || 0) + (Number(frame.h) || 0)));
  return { x, y, w: x2 - x, h: y2 - y };
}

function classifyRoleTag(el, hasText) {
  const role = String(el.role || '').toLowerCase();
  if (role === 'text_field' || role === 'search_field') return 'INPUT';
  if (role === 'switch') return 'SWITCH';
  if (role === 'adjustable') return 'SLIDER';
  if (role === 'tab') return 'TAB';
  if (role === 'header') return 'HDR';
  if (role === 'link') return 'LINK';
  if (role === 'key') return 'KEY';
  if (role === 'cell') return 'CELL';
  if (role === 'button' || (Array.isArray(el.traits) && el.traits.some((t) => /button/i.test(t)))) {
    return hasText ? 'BTN' : 'ICON';
  }
  if (role === 'image' || role === 'icon') return 'ICON';
  return hasText ? 'TEXT' : 'ICON';
}

/**
 * Build Set-of-Mark targets (`0001..00NN`, `@e1..@eN`) by combining iOS AX elements
 * with optional Vision/OCR/OmniParser detections.
 *
 * Each vision detection has `{ frame: {x, y, w, h} (screen points) OR normFrame: {x, y, w, h} (0..1),
 *   text?, kind?: 'ocr'|'icon'|'vision', confidence? }`.
 */
export function buildSomMarks({
  reading,
  visionDetections = [],
  includeStaticText = true,
  maxMarks = 120,
  iouDedupThreshold = 0.82,
} = {}) {
  const screen = extractScreenSize(reading);
  const screenArea = screen.width * screen.height;
  const rawElements = Array.isArray(reading?.elements) ? reading.elements : [];

  // 1. Collect valid on-screen AX candidates.
  const candidates = [];
  for (const el of rawElements) {
    if (!el || el.on_screen === false || !el.frame) continue;
    const role = String(el.role || '').toLowerCase();
    if (role === 'application') continue;

    const rect = clampRect(el.frame, screen.width, screen.height);
    if (rect.w < 6 || rect.h < 6) continue;
    // Skip giant background wrappers (> 85% of the whole screen) unless explicitly a control.
    const areaRatio = rectArea(rect) / Math.max(1, screenArea);
    const control = isControlElement(el);
    if (areaRatio > 0.85 && !control) continue;

    const label = typeof el.label === 'string' ? el.label.trim() : '';
    const value = typeof el.value === 'string' ? el.value.trim() : '';
    const hint = typeof el.hint === 'string' ? el.hint.trim() : '';
    const displayText = label || value || '';

    if (!control && (!includeStaticText || !displayText)) continue;

    candidates.push({
      source: 'ax',
      axId: el.id || null,
      identifier: el.identifier || null,
      role: role || 'element',
      traits: Array.isArray(el.traits) ? el.traits : [],
      control,
      label: label || null,
      value: value || null,
      hint: hint || null,
      ocrText: null,
      frame: rect,
      roleTag: classifyRoleTag(el, Boolean(displayText)),
      guarded: [label, value, hint].some((t) => t && isGuardedLabel(t)),
    });
  }

  // 2. Deduplicate heavily overlapping AX boxes (keep controls over passive wrappers, smaller over giant).
  candidates.sort((a, b) => {
    if (a.control !== b.control) return a.control ? -1 : 1;
    const aNamed = Boolean(a.label || a.value);
    const bNamed = Boolean(b.label || b.value);
    if (aNamed !== bNamed) return aNamed ? -1 : 1;
    return rectArea(a.frame) - rectArea(b.frame);
  });

  const fused = [];
  for (const c of candidates) {
    const dup = fused.find((existing) => computeIoU(existing.frame, c.frame) >= iouDedupThreshold);
    if (dup) {
      // Enrich existing kept box if the duplicate had a label/value we lacked.
      if (!dup.label && c.label) dup.label = c.label;
      if (!dup.value && c.value) dup.value = c.value;
      if (c.guarded) dup.guarded = true;
      continue;
    }
    fused.push(c);
  }

  // 3. Spatial fusion with Vision / OCR / OmniParser detections.
  for (const det of Array.isArray(visionDetections) ? visionDetections : []) {
    if (!det) continue;
    let rect = null;
    if (det.frame && typeof det.frame === 'object') {
      rect = clampRect(det.frame, screen.width, screen.height);
    } else if (det.normFrame && typeof det.normFrame === 'object') {
      rect = clampRect(
        {
          x: det.normFrame.x * screen.width,
          y: det.normFrame.y * screen.height,
          w: det.normFrame.w * screen.width,
          h: det.normFrame.h * screen.height,
        },
        screen.width,
        screen.height,
      );
    }
    if (!rect || rect.w < 6 || rect.h < 6) continue;
    // Skip iOS status-bar OCR/icon noise (clock, 5G, battery icons in top ~46pt).
    if (rect.y + rect.h <= 46) continue;

    const text = typeof det.text === 'string' ? det.text.trim() : '';
    const kind = det.kind === 'icon' ? 'vision' : det.kind || (text ? 'ocr' : 'vision');

    // Find best overlapping AX element (IoU >= 0.35 or vision center inside a compact AX control).
    let bestMatch = null;
    let bestScore = 0;
    for (const item of fused) {
      const iou = computeIoU(rect, item.frame);
      const insideCompact = centerInside(rect, item.frame) && rectArea(item.frame) <= screenArea * 0.15;
      const score = iou > 0 ? iou : insideCompact ? 0.25 : 0;
      if (score > bestScore && (iou >= 0.35 || insideCompact)) {
        bestScore = score;
        bestMatch = item;
      }
    }

    if (bestMatch) {
      if (text) {
        bestMatch.ocrText = bestMatch.ocrText ? `${bestMatch.ocrText} ${text}` : text;
        if (!bestMatch.label) {
          bestMatch.label = text;
          if (bestMatch.roleTag === 'ICON' && bestMatch.control) {
            bestMatch.roleTag = 'BTN';
          }
        }
        if (isGuardedLabel(text)) bestMatch.guarded = true;
      }
      if (bestMatch.source === 'ax') bestMatch.source = 'ax+vision';
      continue;
    }

    // No matching AX element: add as Vision/OCR mark so icons/webview buttons become directly tappable!
    fused.push({
      source: kind,
      axId: null,
      identifier: null,
      role: kind === 'vision' ? 'icon' : 'ocr_text',
      traits: [],
      control: kind === 'vision',
      label: text || null,
      value: null,
      hint: null,
      ocrText: text || null,
      confidence: typeof det.confidence === 'number' ? Number(det.confidence.toFixed(3)) : null,
      frame: rect,
      roleTag: kind === 'vision' ? 'ICON' : 'OCR',
      guarded: text ? isGuardedLabel(text) : false,
    });
  }

  // 4. Sort in natural reading order: row-band top-to-bottom (16pt band), then left-to-right.
  fused.sort((a, b) => {
    const bandA = Math.round(a.frame.y / 16);
    const bandB = Math.round(b.frame.y / 16);
    if (bandA !== bandB) return bandA - bandB;
    return a.frame.x - b.frame.x || a.frame.y - b.frame.y;
  });

  // 5. Assign sequential 0001..00NN / @e1..@eN marks.
  const limited = fused.slice(0, Math.max(1, maxMarks));
  const marks = limited.map((item, idx) => {
    const index = idx + 1;
    const code = String(index).padStart(4, '0');
    const ref = `@e${index}`;
    const cx = Number((item.frame.x + item.frame.w / 2).toFixed(1));
    const cy = Number((item.frame.y + item.frame.h / 2).toFixed(1));
    const shortLabel = (item.label || item.value || '').slice(0, 24);
    const badge = item.guarded
      ? `${code} GUARD`
      : shortLabel && item.roleTag !== 'ICON'
        ? `${code} ${shortLabel.slice(0, 12)}.${item.roleTag}`
        : `${code} ${item.roleTag}`;

    return {
      index,
      code,
      ref,
      badge,
      source: item.source,
      role: item.role,
      roleTag: item.roleTag,
      control: item.control,
      guarded: item.guarded,
      axId: item.axId,
      identifier: item.identifier,
      label: item.label,
      value: item.value,
      hint: item.hint,
      ocrText: item.ocrText,
      frame: {
        x: Number(item.frame.x.toFixed(1)),
        y: Number(item.frame.y.toFixed(1)),
        w: Number(item.frame.w.toFixed(1)),
        h: Number(item.frame.h.toFixed(1)),
      },
      center: { x: cx, y: cy },
    };
  });

  return {
    screen,
    frontApp: Array.isArray(reading?.apps) && reading.apps[0] ? reading.apps[0] : null,
    count: marks.length,
    guardedCount: marks.filter((m) => m.guarded).length,
    visionCount: marks.filter((m) => m.source !== 'ax').length,
    marks,
  };
}

/**
 * Parse a SoM target reference: `@e4`, `e4`, `0004`, `4` -> 1-based index, or null.
 */
export function parseMarkRef(target) {
  if (typeof target === 'number' && Number.isInteger(target) && target >= 1) return target;
  if (typeof target !== 'string') return null;
  const trimmed = target.trim();
  const m = trimmed.match(/^@?e?0*([1-9]\d*)$/i);
  if (!m) return null;
  return Number(m[1]);
}

/**
 * Per-phone store of the latest Set-of-Mark snapshot so `@eN` taps stay fresh and safe.
 */
export class SomStore {
  constructor({ defaultTtlMs = 60_000, now = () => Date.now() } = {}) {
    this.defaultTtlMs = defaultTtlMs;
    this.now = now;
    this.byDevice = new Map();
  }

  save({ udid = null, observation, imagePath = null, ttlMs } = {}) {
    const snapshotId = `som_${randomUUID()}`;
    const nowMs = this.now();
    const effectiveTtl = Math.max(5_000, Math.min(10 * 60 * 1000, Number(ttlMs) || this.defaultTtlMs));
    const entry = {
      snapshotId,
      udid,
      imagePath,
      ...observation,
      createdAt: new Date(nowMs).toISOString(),
      expiresAt: new Date(nowMs + effectiveTtl).toISOString(),
      expiresAtMs: nowMs + effectiveTtl,
    };
    this.byDevice.set(phoneKey(udid), entry);
    return entry;
  }

  getLatest(udid = null) {
    const entry = this.byDevice.get(phoneKey(udid)) || null;
    if (!entry) return null;
    if (this.now() >= entry.expiresAtMs) return null;
    return entry;
  }

  invalidate(udid = null) {
    // An unnamed observation or input can refer to any connected phone.
    if (!udid) {
      this.byDevice.clear();
      return;
    }
    this.byDevice.delete(phoneKey(udid));
    this.byDevice.delete(phoneKey(null));
  }

  resolveSnapshot(udid = null) {
    const entry = this.byDevice.get(phoneKey(udid));
    if (!entry) {
      return {
        ok: false,
        status: 409,
        code: 'no_active_snapshot',
        message: 'No active SoM snapshot for this device. Call observe first.',
      };
    }
    if (this.now() >= entry.expiresAtMs) {
      this.byDevice.delete(phoneKey(udid));
      return {
        ok: false,
        status: 409,
        code: 'stale_snapshot',
        message: 'The SoM snapshot expired. Call observe again.',
      };
    }
    return { ok: true, snapshot: entry };
  }

  resolveTarget({ udid = null, target, snapshotId = null } = {}) {
    const index = parseMarkRef(target);
    if (!index) {
      return {
        ok: false,
        status: 400,
        code: 'invalid_target',
        message: `Target "${target}" must be a SoM reference like "@e4" or "0004".`,
      };
    }
    const resolved = this.resolveSnapshot(udid);
    if (!resolved.ok) return resolved;
    const entry = resolved.snapshot;
    if (snapshotId && entry.snapshotId !== snapshotId) {
      return {
        ok: false,
        status: 409,
        code: 'snapshot_mismatch',
        message: `Requested snapshotId "${snapshotId}" is stale (latest is "${entry.snapshotId}").`,
      };
    }
    const mark = entry.marks.find((m) => m.index === index);
    if (!mark) {
      return {
        ok: false,
        status: 404,
        code: 'target_not_found',
        message: `Target "@e${index}" not found in snapshot ${entry.snapshotId} (${entry.marks.length} marks).`,
      };
    }
    return { ok: true, snapshot: entry, mark };
  }
}
