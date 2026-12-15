import { spawn } from 'node:child_process';
import { existsSync, mkdirSync, readFileSync, statSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { env, LIMITS } from './settings.mjs';

const __dirname = dirname(fileURLToPath(import.meta.url));
const SWIFT_OCR_SRC = resolve(__dirname, '..', 'som', 'apple-vision-ocr.swift');
const SIDECAR_SCRIPT = resolve(__dirname, '..', 'som', 'vision_sidecar.py');
const CACHE_DIR = join(env('XDG_CACHE_HOME'), 'ifa-som');
const SWIFT_OCR_BIN = join(CACHE_DIR, 'apple-vision-ocr');

function execFilePromise(bin, args, { stdinText = null, timeoutMs, shell = false } = {}) {
  return new Promise((resolvePromise, rejectPromise) => {
    const child = spawn(bin, args, { shell, stdio: [stdinText !== null ? 'pipe' : 'ignore', 'pipe', 'pipe'] });
    let stdout = '';
    let stderr = '';
    let settled = false;

    const timer = setTimeout(() => {
      if (settled) return;
      settled = true;
      child.kill('SIGTERM');
      rejectPromise(new Error(`Vision sidecar timed out after ${timeoutMs}ms`));
    }, timeoutMs);

    child.stdout.on('data', (c) => {
      stdout += c.toString('utf8');
    });
    child.stderr.on('data', (c) => {
      stderr += c.toString('utf8');
    });
    child.on('error', (err) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      rejectPromise(err);
    });
    child.on('close', (code) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      if (code !== 0) {
        rejectPromise(new Error(stderr.trim() || `Process exited with code ${code}`));
        return;
      }
      resolvePromise({ stdout, stderr });
    });

    if (stdinText !== null) {
      child.stdin.write(stdinText);
      child.stdin.end();
    }
  });
}

function readPngDimensions(imagePath) {
  const buf = readFileSync(imagePath);
  if (buf.length >= 24 && buf[0] === 137 && buf[1] === 80 && buf[2] === 78 && buf[3] === 71) {
    return { width: buf.readUInt32BE(16), height: buf.readUInt32BE(20) };
  }
  return null;
}

/**
 * Parse `tesseract <img.png> stdout tsv` output and group words into line bounding boxes.
 */
export function parseTesseractTsv(tsv, imgWidth, imgHeight) {
  const lines = tsv.split(/\r?\n/);
  const byLine = new Map();
  let pageW = imgWidth || 0;
  let pageH = imgHeight || 0;

  for (let i = 1; i < lines.length; i += 1) {
    const cols = lines[i].split('\t');
    if (cols.length < 12) continue;
    const level = Number(cols[0]);
    const left = Number(cols[6]);
    const top = Number(cols[7]);
    const width = Number(cols[8]);
    const height = Number(cols[9]);
    const conf = Number(cols[10]);
    const text = cols.slice(11).join('\t').trim();

    if (level === 1 && width > 0 && height > 0) {
      pageW = pageW || width;
      pageH = pageH || height;
      continue;
    }
    if (level !== 5 || !text || conf < 30 || width <= 0 || height <= 0) continue;

    const lineKey = `${cols[1]}:${cols[2]}:${cols[3]}:${cols[4]}`;
    const existing = byLine.get(lineKey);
    if (!existing) {
      byLine.set(lineKey, {
        words: [text],
        x1: left,
        y1: top,
        x2: left + width,
        y2: top + height,
        confSum: conf,
        count: 1,
      });
    } else {
      existing.words.push(text);
      existing.x1 = Math.min(existing.x1, left);
      existing.y1 = Math.min(existing.y1, top);
      existing.x2 = Math.max(existing.x2, left + width);
      existing.y2 = Math.max(existing.y2, top + height);
      existing.confSum += conf;
      existing.count += 1;
    }
  }

  if (!pageW || !pageH) return [];
  const detections = [];
  for (const line of byLine.values()) {
    detections.push({
      text: line.words.join(' '),
      confidence: Number((line.confSum / line.count / 100).toFixed(3)),
      kind: 'ocr',
      normFrame: {
        x: Math.max(0, Math.min(1, line.x1 / pageW)),
        y: Math.max(0, Math.min(1, line.y1 / pageH)),
        w: Math.max(0, Math.min(1, (line.x2 - line.x1) / pageW)),
        h: Math.max(0, Math.min(1, (line.y2 - line.y1) / pageH)),
      },
    });
  }
  return detections;
}

let compilePromise = null;
let appleVisionUnavailableUntil = 0;
let sidecarWorker = null;
let sidecarQueue = Promise.resolve();

export function resetVisionBackendCache() {
  appleVisionUnavailableUntil = 0;
}

export function shutdownVisionSidecar() {
  if (sidecarWorker && !sidecarWorker.killed) {
    try {
      sidecarWorker.kill('SIGTERM');
    } catch {}
  }
  sidecarWorker = null;
}

function getOrStartSidecar(pythonBin) {
  if (sidecarWorker && sidecarWorker.exitCode === null && !sidecarWorker.killed && sidecarWorker._pythonBin === pythonBin) {
    return sidecarWorker;
  }
  shutdownVisionSidecar();
  const child = spawn(pythonBin, [SIDECAR_SCRIPT, '--serve'], {
    stdio: ['pipe', 'pipe', 'pipe'],
  });
  child._pythonBin = pythonBin;
  child._buf = '';
  child._pending = null;
  child.stdout.on('data', (chunk) => {
    child._buf += chunk.toString('utf8');
    let nl;
    while ((nl = child._buf.indexOf('\n')) !== -1) {
      const line = child._buf.slice(0, nl).trim();
      child._buf = child._buf.slice(nl + 1);
      if (line && child._pending) {
        const pending = child._pending;
        child._pending = null;
        pending.resolve(line);
      }
    }
  });
  child.on('error', (err) => {
    if (child._pending) {
      const pending = child._pending;
      child._pending = null;
      pending.reject(err);
    }
    if (sidecarWorker === child) sidecarWorker = null;
  });
  child.on('close', (code) => {
    if (child._pending) {
      const pending = child._pending;
      child._pending = null;
      pending.reject(new Error(`vision_sidecar exited unexpectedly (code ${code})`));
    }
    if (sidecarWorker === child) sidecarWorker = null;
  });
  // Drain stderr so long-lived OCR workers never block on a full OS pipe buffer.
  child.stderr.resume();
  // Allow short-lived CLI / test processes to exit cleanly when no OCR request is in flight.
  child.unref();
  child.stdin.unref?.();
  child.stdout.unref?.();
  child.stderr.unref?.();
  sidecarWorker = child;
  return child;
}

function sendSidecarRequest(pythonBin, payload, timeoutMs = 45_000) {
  const run = () =>
    new Promise((resolvePromise, rejectPromise) => {
      const child = getOrStartSidecar(pythonBin);
      let settled = false;
      const timer = setTimeout(() => {
        if (settled) return;
        settled = true;
        child._pending = null;
        shutdownVisionSidecar();
        rejectPromise(new Error(`Vision sidecar timed out after ${timeoutMs}ms`));
      }, timeoutMs);

      child._pending = {
        resolve: (line) => {
          if (settled) return;
          settled = true;
          clearTimeout(timer);
          resolvePromise(line);
        },
        reject: (err) => {
          if (settled) return;
          settled = true;
          clearTimeout(timer);
          rejectPromise(err);
        },
      };

      try {
        child.stdin.write(`${JSON.stringify(payload)}\n`);
      } catch (err) {
        if (!settled) {
          settled = true;
          clearTimeout(timer);
          child._pending = null;
          shutdownVisionSidecar();
          rejectPromise(err);
        }
      }
    });

  const resultPromise = sidecarQueue.then(run, run);
  sidecarQueue = resultPromise.catch(() => {});
  return resultPromise;
}

async function ensureAppleVisionBinary() {
  mkdirSync(CACHE_DIR, { recursive: true, mode: 0o700 });
  const needsBuild =
    !existsSync(SWIFT_OCR_BIN) ||
    statSync(SWIFT_OCR_SRC).mtimeMs > statSync(SWIFT_OCR_BIN).mtimeMs;
  if (!needsBuild) return SWIFT_OCR_BIN;
  if (!compilePromise) {
    compilePromise = execFilePromise('swiftc', ['-O', SWIFT_OCR_SRC, '-o', SWIFT_OCR_BIN], { timeoutMs: 60_000 })
      .then(() => SWIFT_OCR_BIN)
      .finally(() => {
        compilePromise = null;
      });
  }
  return compilePromise;
}

async function runAppleVisionOcr({ imagePath, screen, icons, timeoutMs }) {
  const bin = await ensureAppleVisionBinary();
  const res = await execFilePromise(bin, [imagePath], { timeoutMs });
  const ocrDets = JSON.parse(res.stdout.trim() || '[]');
  const detections = Array.isArray(ocrDets) ? [...ocrDets] : [];
  let iconBackend = 'none';
  if (icons) {
    const excludeBoxes = detections.map((d) => d.normFrame).filter(Boolean);
    const ico = await runPythonSidecar({
      imagePath,
      screen,
      ocr: false,
      icons: true,
      ocrBackend: 'none',
      excludeBoxes,
    });
    iconBackend = ico.iconBackend;
    detections.push(...ico.detections);
  }
  return {
    backend: iconBackend !== 'none' ? `apple-vision+${iconBackend}` : 'apple-vision',
    ocrBackend: 'apple-vision',
    iconBackend,
    detections,
  };
}

async function runPythonSidecar({ imagePath, screen, ocr, icons, ocrBackend = 'auto', excludeBoxes = [] }) {
  const pythonBin = env('PYTHON_BIN');
  const line = await sendSidecarRequest(
    pythonBin,
    {
      imagePath,
      screen,
      ocr,
      icons,
      ocrBackend,
      excludeBoxes,
      paddleOcrLang: env('IFA_PADDLE_OCR_LANG'),
      tesseractBin: env('TESSERACT_BIN'),
    },
    45_000,
  );
  const parsed = JSON.parse(line || '{}');
  if (!parsed.ok) {
    throw new Error(parsed.error || 'vision_sidecar failed');
  }
  const parts = [];
  if (parsed.ocrBackend && parsed.ocrBackend !== 'none') parts.push(parsed.ocrBackend);
  if (parsed.iconBackend && parsed.iconBackend !== 'none') parts.push(parsed.iconBackend);
  return {
    backend: parts.join('+') || 'none',
    ocrBackend: parsed.ocrBackend || 'none',
    iconBackend: parsed.iconBackend || 'none',
    detections: Array.isArray(parsed.detections) ? parsed.detections : [],
  };
}

/**
 * Run optional Vision/OCR/Textless-Icon perception on a screenshot PNG.
 *
 * Modes:
 *   - 'auto' (default): custom `IFA_SOM_VISION_CMD` if set, else:
 *       1) macOS Apple Vision (`VNRecognizeTextRequest` ko-KR/en-US, fast timeout with fallback cooldown)
 *       2) PaddleOCR Korean (`rapidocr` PP-OCRv5/v4 Korean ONNX or native `paddleocr`)
 *       3) Tesseract (`kor+eng` / `eng`) as last-resort fallback
 *       (+ Pillow textless icon detector when `icons: true`).
 *   - 'apple-vision': force native macOS Vision.framework Korean+English OCR (+ optional icon pass).
 *   - 'paddleocr' / 'rapidocr' / 'tesseract': force specific OCR backend inside `vision_sidecar.py`.
 *   - 'icons': textless icon detection only (no OCR).
 *   - 'none': disabled.
 */
export async function detectVisionElements({
  imagePath,
  screen,
  mode = 'auto',
  ocr = true,
  icons = false,
  customCmd = env('IFA_SOM_VISION_CMD'),
  appleVisionTimeoutMs = Number(env('IFA_APPLE_VISION_TIMEOUT_MS')),
} = {}) {
  if (!imagePath || !existsSync(imagePath) || mode === 'none' || (!ocr && !icons && mode !== 'icons')) {
    return { backend: 'none', ocrBackend: 'none', iconBackend: 'none', detections: [] };
  }

  if (customCmd && (mode === 'auto' || mode === 'cmd')) {
    const res = await execFilePromise(customCmd, [], {
      shell: true,
      stdinText: JSON.stringify({ imagePath, screen, ocr, icons }),
      timeoutMs: LIMITS.visionCmdTimeoutMs,
    });
    const parsed = JSON.parse(res.stdout.trim() || '[]');
    const detections = Array.isArray(parsed) ? parsed : Array.isArray(parsed?.detections) ? parsed.detections : [];
    return { backend: 'custom', ocrBackend: 'custom', iconBackend: icons ? 'custom' : 'none', detections };
  }

  if (mode === 'apple-vision' && process.platform === 'darwin') {
    return runAppleVisionOcr({ imagePath, screen, icons, timeoutMs: Math.max(appleVisionTimeoutMs, 20_000) });
  }

  const wantOcr = mode === 'icons' ? false : ocr;
  const wantIcons = mode === 'icons' ? true : icons;

  // On macOS in 'auto' mode: try Apple Vision first, then fall back to PaddleOCR -> Tesseract.
  if (
    mode === 'auto' &&
    wantOcr &&
    process.platform === 'darwin' &&
    env('IFA_DISABLE_APPLE_VISION') !== '1' &&
    Date.now() >= appleVisionUnavailableUntil
  ) {
    try {
      return await runAppleVisionOcr({
        imagePath,
        screen,
        icons: wantIcons,
        timeoutMs: Math.max(500, appleVisionTimeoutMs),
      });
    } catch {
      // Headless/sandboxed XPC environments may block Vision; cool down for 5m and use PaddleOCR.
      appleVisionUnavailableUntil = Date.now() + 5 * 60_000;
    }
  }

  const ocrBackend =
    mode === 'paddleocr' || mode === 'tesseract' || mode === 'rapidocr' ? mode : 'auto';
  return runPythonSidecar({ imagePath, screen, ocr: wantOcr, icons: wantIcons, ocrBackend });
}
