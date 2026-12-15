#!/usr/bin/env python3
"""
Unified local Vision + OCR + Textless-Icon detection sidecar for IFA Set-of-Mark.

Reads JSON from stdin:
  {
    "imagePath": "/abs/path/to/shot.png",
    "screen": { "width": 390, "height": 844 },
    "ocr": true,
    "icons": true,
    "ocrBackend": "auto" | "paddleocr" | "rapidocr" | "tesseract" | "none",
    "excludeBoxes": [{ "x": 0.1, "y": 0.2, "w": 0.3, "h": 0.05 }]
  }

Outputs JSON to stdout:
  {
    "ok": true,
    "ocrBackend": "paddleocr:korean" | "rapidocr" | "tesseract:kor+eng" | "tesseract:eng" | "none",
    "iconBackend": "omniparser" | "pil-heuristic" | "none",
    "detections": [
      { "text": "...", "kind": "ocr" | "icon", "confidence": 0.95, "normFrame": { "x", "y", "w", "h" } }
    ]
  }
"""
import contextlib
import json
import os
import shutil
import subprocess
import sys
from collections import deque
from PIL import Image, ImageFilter


def _append_poly_detection(detections, box, text, score, img_w: int, img_h: int):
    text = str(text).strip()
    score = float(score)
    if not text or score < 0.35:
        return
    xs = [float(p[0]) for p in box]
    ys = [float(p[1]) for p in box]
    x1, x2 = max(0.0, min(xs)), min(float(img_w), max(xs))
    y1, y2 = max(0.0, min(ys)), min(float(img_h), max(ys))
    if x2 - x1 < 2 or y2 - y1 < 2:
        return
    detections.append({
        "text": text,
        "kind": "ocr",
        "confidence": round(score, 3),
        "normFrame": {
            "x": round(x1 / img_w, 5),
            "y": round(y1 / img_h, 5),
            "w": round((x2 - x1) / img_w, 5),
            "h": round((y2 - y1) / img_h, 5),
        },
    })


_PADDLE_CACHE = {}


def run_paddleocr(image_path: str, img_w: int, img_h: int, lang: str = "korean"):
    """
    Run PaddleOCR (Korean + English) locally.

    Preference order:
      1) `rapidocr` v3+ running official PaddleOCR PP-OCRv5/v4 Korean ONNX models (fast, lightweight).
      2) Official `paddleocr` Python package (`PaddleOCR(lang='korean')`).
    """
    lang_pref = (lang or "korean").strip().lower()

    # 1) RapidOCR v3+ (PaddleOCR ONNX with native Korean PP-OCRv5/v4 recognition models)
    try:
        from rapidocr import RapidOCR, LangRec, ModelType, OCRVersion  # type: ignore

        cache_key = ("rapidocr_v3", lang_pref)
        cached = _PADDLE_CACHE.get(cache_key)
        with contextlib.redirect_stdout(sys.stderr):
            if cached is not None:
                selected_ver, engine = cached
            else:
                lang_map = {
                    "korean": getattr(LangRec, "KOREAN", None),
                    "kor": getattr(LangRec, "KOREAN", None),
                    "ko": getattr(LangRec, "KOREAN", None),
                    "en": getattr(LangRec, "EN", None),
                    "ch": getattr(LangRec, "CH", None),
                }
                lang_rec = lang_map.get(lang_pref) or getattr(LangRec, "KOREAN", None)
                mobile_type = getattr(ModelType, "MOBILE", "mobile")
                candidates = []
                for ver_name in ("PPOCRV5", "PPOCRV4"):
                    ver = getattr(OCRVersion, ver_name, None)
                    if ver is not None:
                        p = {
                            "Global.use_cls": False,
                            "Rec.ocr_version": ver,
                            "Rec.model_type": mobile_type,
                        }
                        if lang_rec is not None:
                            p["Rec.lang_type"] = lang_rec
                        candidates.append((str(getattr(ver, "value", ver)).lower(), p))

                engine = None
                selected_ver = "ppocr"
                for ver_label, params in candidates:
                    try:
                        engine = RapidOCR(params=params)
                        selected_ver = ver_label
                        break
                    except Exception:
                        continue
                if engine is None:
                    engine = RapidOCR(params={"Global.use_cls": False})
                _PADDLE_CACHE[cache_key] = (selected_ver, engine)
            res = engine(image_path)

        detections = []
        boxes = getattr(res, "boxes", None)
        txts = getattr(res, "txts", None) or []
        scores = getattr(res, "scores", None) or []
        if boxes is not None and len(txts) > 0:
            for box, text, score in zip(boxes, txts, scores):
                _append_poly_detection(detections, box, text, score, img_w, img_h)
        elif isinstance(res, tuple) and res and res[0]:
            for item in res[0]:
                _append_poly_detection(detections, item[0], item[1], item[2], img_w, img_h)
        label = f"paddleocr:{lang_pref}:{selected_ver}"
        return (label, detections)
    except ImportError:
        pass
    except Exception as exc:
        sys.stderr.write(f"[vision_sidecar] rapidocr(paddleocr) failed: {exc}\n")

    # 2) Official `paddleocr` package fallback
    try:
        from paddleocr import PaddleOCR  # type: ignore

        cache_key = ("paddleocr_pkg", lang_pref)
        with contextlib.redirect_stdout(sys.stderr):
            ocr = _PADDLE_CACHE.get(cache_key)
            if ocr is None:
                ocr = PaddleOCR(lang=lang_pref, use_angle_cls=False, show_log=False)
                _PADDLE_CACHE[cache_key] = ocr
            raw = ocr.ocr(image_path, cls=False)
        detections = []
        for page in raw or []:
            for item in page or []:
                if not item or len(item) < 2:
                    continue
                box = item[0]
                rec = item[1]
                if isinstance(rec, (list, tuple)) and len(rec) >= 2:
                    _append_poly_detection(detections, box, rec[0], rec[1], img_w, img_h)
        return (f"paddleocr:{lang_pref}", detections)
    except ImportError:
        return None
    except Exception as exc:
        sys.stderr.write(f"[vision_sidecar] paddleocr failed: {exc}\n")
        return None


def run_rapidocr(image_path: str, img_w: int, img_h: int):
    try:
        from rapidocr_onnxruntime import RapidOCR  # type: ignore
    except Exception:
        return None
    with contextlib.redirect_stdout(sys.stderr):
        engine = RapidOCR()
        result, _ = engine(image_path)
    detections = []
    if result:
        for item in result:
            _append_poly_detection(detections, item[0], item[1], item[2], img_w, img_h)
    return ("rapidocr", detections)


def run_tesseract(image_path: str, img_w: int, img_h: int, tesseract_bin=None):
    bin_path = tesseract_bin or shutil.which("tesseract")
    if not bin_path:
        return None
    try:
        langs_out = subprocess.check_output([bin_path, "--list-langs"], stderr=subprocess.STDOUT, text=True, timeout=5)
        langs = {line.strip() for line in langs_out.splitlines() if line.strip()}
        lang = "kor+eng" if "kor" in langs else "eng"
    except Exception:
        lang = "eng"

    tsv = subprocess.check_output(
        [bin_path, image_path, "stdout", "-l", lang, "--psm", "11", "tsv"],
        stderr=subprocess.DEVNULL,
        text=True,
        timeout=15,
    )
    by_line = {}
    for line in tsv.splitlines()[1:]:
        cols = line.split("\t")
        if len(cols) < 12:
            continue
        level = int(cols[0])
        if level != 5:
            continue
        left, top, w, h = int(cols[6]), int(cols[7]), int(cols[8]), int(cols[9])
        conf = float(cols[10])
        text = "\t".join(cols[11:]).strip()
        if not text or conf < 30 or w <= 0 or h <= 0:
            continue
        key = (cols[1], cols[2], cols[3], cols[4])
        cur = by_line.get(key)
        if cur is None:
            by_line[key] = [left, top, left + w, top + h, [text], conf, 1]
        else:
            cur[0] = min(cur[0], left)
            cur[1] = min(cur[1], top)
            cur[2] = max(cur[2], left + w)
            cur[3] = max(cur[3], top + h)
            cur[4].append(text)
            cur[5] += conf
            cur[6] += 1

    detections = []
    for x1, y1, x2, y2, words, conf_sum, cnt in by_line.values():
        detections.append({
            "text": " ".join(words),
            "kind": "ocr",
            "confidence": round((conf_sum / cnt) / 100.0, 3),
            "normFrame": {
                "x": round(max(0.0, x1 / img_w), 5),
                "y": round(max(0.0, y1 / img_h), 5),
                "w": round(min(1.0, (x2 - x1) / img_w), 5),
                "h": round(min(1.0, (y2 - y1) / img_h), 5),
            },
        })
    return (f"tesseract:{lang}", detections)


def boxes_overlap(a, b, pad=0.0):
    return not (
        a["x"] + a["w"] + pad <= b["x"]
        or b["x"] + b["w"] + pad <= a["x"]
        or a["y"] + a["h"] + pad <= b["y"]
        or b["y"] + b["h"] + pad <= a["y"]
    )


def detect_textless_icons_pil(img: Image.Image, sw: float, sh: float, ocr_boxes):
    """
    Fast pure-Pillow detector for compact textless UI icons (search magnifier,
    gear, close X, back arrow, plus, bell, hamburger menu, composer buttons).

    Works on logical ~1x resolution (downscaled to max 390px wide) using edge
    contrast + connected components in high-signal UI chrome zones (top nav bar,
    bottom tab/composer bar) plus circular/compact badge-like shapes elsewhere.
    """
    target_w = max(180, min(390, int(round(sw))))
    scale = target_w / float(img.width)
    target_h = max(180, int(round(img.height * scale)))

    gray = img.convert("L").resize((target_w, target_h), Image.Resampling.BILINEAR)
    edges = gray.filter(ImageFilter.FIND_EDGES)
    epx = edges.load()
    gpx = gray.load()

    # Estimate edge threshold dynamically per row band (handles dark & light mode cleanly).
    # Build binary edge mask dilated by 1px so multi-stroke icons (e.g. hamburger 3 bars, gear) merge cleanly.
    mask = [[False] * target_w for _ in range(target_h)]
    # Skip status bar (top ~40pt) and home indicator (bottom ~16pt).
    y_min = int(round(40 * (target_h / sh)))
    y_max = int(round((sh - 16) * (target_h / sh)))
    nav_bottom = int(round(115 * (target_h / sh)))
    tab_top = int(round((sh - 120) * (target_h / sh)))

    for y in range(max(1, y_min), min(target_h - 1, y_max)):
        in_chrome = y <= nav_bottom or y >= tab_top
        thresh = 36 if in_chrome else 52
        row = mask[y]
        for x in range(1, target_w - 1):
            if epx[x, y] >= thresh:
                row[x] = True

    # Separable 1D dilation (radius 4pt) so multi-stroke icons (☰ hamburger, •••, 🔍, ⊕) merge into one component.
    rad = 4
    horiz = [[False] * target_w for _ in range(target_h)]
    for y in range(max(1, y_min), min(target_h - 1, y_max)):
        row = mask[y]
        hrow = horiz[y]
        last = -999
        for x in range(1, target_w - 1):
            if row[x]:
                last = x
            if x - last <= rad:
                hrow[x] = True
        last = 999999
        for x in range(target_w - 2, 0, -1):
            if row[x]:
                last = x
            if last - x <= rad:
                hrow[x] = True

    dilated = [[False] * target_w for _ in range(target_h)]
    for x in range(1, target_w - 1):
        last = -999
        for y in range(max(1, y_min), min(target_h - 1, y_max)):
            if horiz[y][x]:
                last = y
            if y - last <= rad:
                dilated[y][x] = True
        last = 999999
        for y in range(min(target_h - 2, y_max - 1), max(0, y_min - 1), -1):
            if horiz[y][x]:
                last = y
            if last - y <= rad:
                dilated[y][x] = True

    visited = [[False] * target_w for _ in range(target_h)]
    raw_icons = []

    pt_per_px_x = sw / target_w
    pt_per_px_y = sh / target_h

    for y in range(max(2, y_min), min(target_h - 2, y_max)):
        for x in range(2, target_w - 2):
            if not dilated[y][x] or visited[y][x]:
                continue
            q = deque([(x, y)])
            visited[y][x] = True
            min_x = max_x = x
            min_y = max_y = y
            edge_pixels = 0
            area_pixels = 0

            while q:
                cx, cy = q.popleft()
                area_pixels += 1
                if mask[cy][cx]:
                    edge_pixels += 1
                if cx < min_x:
                    min_x = cx
                if cx > max_x:
                    max_x = cx
                if cy < min_y:
                    min_y = cy
                if cy > max_y:
                    max_y = cy
                for nx, ny in ((cx - 1, cy), (cx + 1, cy), (cx, cy - 1), (cx, cy + 1)):
                    if 1 <= nx < target_w - 1 and y_min <= ny < y_max and dilated[ny][nx] and not visited[ny][nx]:
                        visited[ny][nx] = True
                        q.append((nx, ny))

            # Trim dilation padding back to true visual ink bounds.
            bx1 = max(0, min_x + rad)
            by1 = max(0, min_y + rad)
            bx2 = min(target_w - 1, max_x - rad)
            by2 = min(target_h - 1, max_y - rad)
            if bx2 <= bx1 or by2 <= by1:
                continue
            bw_pt = (bx2 - bx1 + 1) * pt_per_px_x
            bh_pt = (by2 - by1 + 1) * pt_per_px_y

            # Icon-sized geometry check: compact square-ish glyph (12..54pt).
            if bw_pt < 12 or bh_pt < 12 or bw_pt > 56 or bh_pt > 56:
                continue
            aspect = bw_pt / max(1.0, bh_pt)
            if aspect < 0.55 or aspect > 1.85:
                continue
            bbox_px = max(1, (bx2 - bx1 + 1) * (by2 - by1 + 1))
            edge_density = edge_pixels / bbox_px
            if edge_density < 0.05 or edge_density > 0.72:
                continue

            # Prefer chrome bars (nav bar + bottom bar/composer) or high-contrast floating icons.
            cy_pt = ((by1 + by2) / 2.0) * pt_per_px_y
            in_chrome = cy_pt <= 115 or cy_pt >= (sh - 120)
            if not in_chrome and edge_density < 0.14:
                continue

            # Verify actual luminance contrast against border neighborhood.
            border_vals = [
                gpx[max(0, bx1 - 2), max(0, by1 - 2)],
                gpx[min(target_w - 1, bx2 + 2), max(0, by1 - 2)],
                gpx[max(0, bx1 - 2), min(target_h - 1, by2 + 2)],
                gpx[min(target_w - 1, bx2 + 2), min(target_h - 1, by2 + 2)],
            ]
            bg = sum(border_vals) / 4.0
            center_val = gpx[(bx1 + bx2) // 2, (by1 + by2) // 2]
            if abs(center_val - bg) < 12 and edge_pixels < 18:
                continue

            norm_box = {
                "x": round(max(0.0, (bx1 - 2) / target_w), 5),
                "y": round(max(0.0, (by1 - 2) / target_h), 5),
                "w": round(min(1.0, (bx2 - bx1 + 5) / target_w), 5),
                "h": round(min(1.0, (by2 - by1 + 5) / target_h), 5),
            }

            # Skip boxes that overlap an already-recognized OCR text box (those are letters, not icons).
            if any(boxes_overlap(norm_box, ob, pad=0.005) for ob in ocr_boxes):
                continue

            raw_icons.append({
                "text": "",
                "kind": "icon",
                "confidence": round(min(0.95, 0.55 + edge_density), 3),
                "normFrame": norm_box,
            })

    return raw_icons[:40]


def handle_request(spec: dict) -> dict:
    image_path = spec.get("imagePath")
    if not image_path or not os.path.exists(image_path):
        return {"ok": False, "error": "imagePath missing or not found"}

    screen = spec.get("screen") or {}
    sw = float(screen.get("width") or 390.0)
    sh = float(screen.get("height") or 844.0)
    want_ocr = spec.get("ocr", True) is not False
    want_icons = spec.get("icons", True) is not False
    ocr_backend_pref = spec.get("ocrBackend", "auto")

    img = Image.open(image_path).convert("RGB")
    img_w, img_h = img.size

    detections = []
    ocr_backend = "none"
    ocr_boxes = [b for b in (spec.get("excludeBoxes") or []) if isinstance(b, dict)]

    if want_ocr and ocr_backend_pref != "none":
        res = None
        if ocr_backend_pref in ("auto", "paddleocr"):
            res = run_paddleocr(image_path, img_w, img_h, spec.get("paddleOcrLang") or "korean")
        if res is None and ocr_backend_pref in ("auto", "paddleocr", "rapidocr"):
            res = run_rapidocr(image_path, img_w, img_h)
        if res is None and ocr_backend_pref in ("auto", "tesseract"):
            res = run_tesseract(image_path, img_w, img_h, spec.get("tesseractBin"))
        if res is not None:
            ocr_backend, ocr_dets = res
            detections.extend(ocr_dets)
            ocr_boxes.extend(d["normFrame"] for d in ocr_dets)

    icon_backend = "none"
    if want_icons:
        icon_dets = detect_textless_icons_pil(img, sw, sh, ocr_boxes)
        icon_backend = "pil-heuristic"
        detections.extend(icon_dets)

    return {
        "ok": True,
        "ocrBackend": ocr_backend,
        "iconBackend": icon_backend,
        "detections": detections,
    }


def main():
    if "--serve" in sys.argv[1:]:
        for line in sys.stdin:
            line = line.strip()
            if not line:
                continue
            try:
                spec = json.loads(line)
                resp = handle_request(spec)
            except Exception as exc:
                resp = {"ok": False, "error": str(exc)}
            sys.stdout.write(json.dumps(resp) + "\n")
            sys.stdout.flush()
        return

    spec = json.loads(sys.stdin.read() or "{}")
    sys.stdout.write(json.dumps(handle_request(spec)) + "\n")


if __name__ == "__main__":
    main()
