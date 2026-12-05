import { spawn } from 'node:child_process';
import { existsSync, mkdirSync, readFileSync, statSync } from 'node:fs';
import { homedir, tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const SWIFT_OCR_SRC = resolve(__dirname, '..', 'som', 'apple-vision-ocr.swift');
const SIDECAR_SCRIPT = resolve(__dirname, '..', 'som', 'vision_sidecar.py');
const CACHE_DIR = join(process.env.XDG_CACHE_HOME || join(homedir() || tmpdir(), '.cache'), 'ifa-som');
const SWIFT_OCR_BIN = join(CACHE_DIR, 'apple-vision-ocr');

function execFilePromise(bin, args, { stdinText = null, timeoutMs = 30_000, shell = false } = {}) {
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

async function runPythonSidecar({ imagePath, screen, ocr, icons, ocrBackend = 'auto' }) {
  const pythonBin = process.env.PYTHON_BIN || 'python3';
  const { stdout } = await execFilePromise(pythonBin, [SIDECAR_SCRIPT], {
    stdinText: JSON.stringify({ imagePath, screen, ocr, icons, ocrBackend }),
    timeoutMs: 25_000,
  });
  const parsed = JSON.parse(stdout.trim() || '{}');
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
 *   - 'auto' / 'sidecar': custom `IFA_SOM_VISION_CMD` if set, else `vision_sidecar.py`
 *     (RapidOCR -> Tesseract kor+eng/eng, plus Pillow textless icon detector when `icons: true`).
 *   - 'tesseract' / 'rapidocr': force specific OCR backend inside `vision_sidecar.py`.
 *   - 'apple-vision': native macOS Vision.framework Korean+English OCR (+ optional icon pass).
 *   - 'icons': textless icon detection only (no OCR).
 *   - 'none': disabled.
 */
export async function detectVisionElements({
  imagePath,
  screen,
  mode = 'auto',
  ocr = true,
  icons = false,
  customCmd = process.env.IFA_SOM_VISION_CMD || null,
} = {}) {
  if (!imagePath || !existsSync(imagePath) || mode === 'none' || (!ocr && !icons && mode !== 'icons')) {
    return { backend: 'none', ocrBackend: 'none', iconBackend: 'none', detections: [] };
  }

  if (customCmd && (mode === 'auto' || mode === 'cmd')) {
    const res = await execFilePromise(customCmd, [], {
      shell: true,
      stdinText: JSON.stringify({ imagePath, screen, ocr, icons }),
      timeoutMs: 30_000,
    });
    const parsed = JSON.parse(res.stdout.trim() || '[]');
    const detections = Array.isArray(parsed) ? parsed : Array.isArray(parsed?.detections) ? parsed.detections : [];
    return { backend: 'custom', ocrBackend: 'custom', iconBackend: icons ? 'custom' : 'none', detections };
  }

  if (mode === 'apple-vision' && process.platform === 'darwin') {
    const bin = await ensureAppleVisionBinary();
    const res = await execFilePromise(bin, [imagePath], { timeoutMs: 20_000 });
    const ocrDets = JSON.parse(res.stdout.trim() || '[]');
    const detections = Array.isArray(ocrDets) ? [...ocrDets] : [];
    let iconBackend = 'none';
    if (icons) {
      const ico = await runPythonSidecar({ imagePath, screen, ocr: false, icons: true, ocrBackend: 'none' });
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

  const wantOcr = mode === 'icons' ? false : ocr;
  const wantIcons = mode === 'icons' ? true : icons;
  const ocrBackend = mode === 'tesseract' || mode === 'rapidocr' ? mode : 'auto';
  return runPythonSidecar({ imagePath, screen, ocr: wantOcr, icons: wantIcons, ocrBackend });
}
