#!/usr/bin/env python3
"""
Render Set-of-Mark (SoM) bounding boxes and numbered badge pills onto an iPhone
screenshot PNG (or a dark-mode wireframe canvas when no screenshot is given).

Reads a JSON spec from stdin:
  {
    "inputPng": "/abs/path/to/shot.png" | null,
    "outputPng": "/abs/path/to/som.png",
    "screen": { "width": 390, "height": 844 },
    "marks": [ ... ],
    "wireframe": false
  }
"""
import json
import os
import sys
from PIL import Image, ImageDraw, ImageFont

FONT_CANDIDATES = [
    "/System/Library/Fonts/AppleSDGothicNeo.ttc",
    "/System/Library/Fonts/Supplemental/AppleGothic.ttf",
    "/System/Library/Fonts/SFNS.ttf",
    "/System/Library/Fonts/Helvetica.ttc",
    "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
]


def load_font(size: int):
    for path in FONT_CANDIDATES:
        if os.path.exists(path):
            try:
                return ImageFont.truetype(path, size=size)
            except Exception:
                continue
    return ImageFont.load_default()


def rects_overlap(a, b):
    return not (a[2] <= b[0] or a[0] >= b[2] or a[3] <= b[1] or a[1] >= b[3])


def pick_colors(mark):
    if mark.get("guarded"):
        return (220, 38, 38, 255), (185, 28, 28, 235), (220, 38, 38, 36)
    src = mark.get("source", "ax")
    if src in ("ocr", "vision"):
        return (8, 145, 178, 255), (14, 116, 144, 235), (8, 145, 178, 28)
    if src == "ax+vision":
        return (79, 70, 229, 255), (67, 56, 202, 235), (79, 70, 229, 26)
    return (37, 99, 235, 255), (29, 78, 216, 235), (37, 99, 235, 22)


def render(spec):
    screen = spec.get("screen") or {}
    sw = max(1.0, float(screen.get("width") or 390.0))
    sh = max(1.0, float(screen.get("height") or 844.0))
    marks = spec.get("marks") or []
    input_png = spec.get("inputPng")
    output_png = spec.get("outputPng")
    if not output_png:
        raise ValueError("outputPng is required")

    if input_png and os.path.exists(input_png):
        base = Image.open(input_png).convert("RGBA")
        scale_x = base.width / sw
        scale_y = base.height / sh
        wireframe = False
    else:
        scale = 2.0
        base = Image.new("RGBA", (int(round(sw * scale)), int(round(sh * scale))), (15, 23, 42, 255))
        scale_x = scale
        scale_y = scale
        wireframe = True

    overlay = Image.new("RGBA", base.size, (0, 0, 0, 0))
    draw = ImageDraw.Draw(overlay)

    avg_scale = (scale_x + scale_y) / 2.0
    border_w = max(2, int(round(1.5 * avg_scale)))
    font_size = max(12, int(round(10.5 * avg_scale)))
    pad_x = max(4, int(round(3.5 * avg_scale)))
    pad_y = max(2, int(round(2.0 * avg_scale)))
    font = load_font(font_size)
    wire_font = load_font(max(13, int(round(12 * avg_scale))))

    placed_pills = []

    for mark in marks:
        f = mark.get("frame") or {}
        x1 = int(round(float(f.get("x", 0)) * scale_x))
        y1 = int(round(float(f.get("y", 0)) * scale_y))
        x2 = int(round((float(f.get("x", 0)) + float(f.get("w", 0))) * scale_x))
        y2 = int(round((float(f.get("y", 0)) + float(f.get("h", 0))) * scale_y))
        x1 = max(0, min(base.width - 1, x1))
        y1 = max(0, min(base.height - 1, y1))
        x2 = max(x1 + 2, min(base.width - 1, x2))
        y2 = max(y1 + 2, min(base.height - 1, y2))

        stroke, pill_bg, fill_tint = pick_colors(mark)

        # Subtle box tint + crisp border.
        draw.rectangle([x1, y1, x2, y2], fill=fill_tint, outline=stroke, width=border_w)

        if wireframe:
            label = mark.get("label") or mark.get("value") or ""
            if label:
                draw.text((x1 + pad_x * 2, y1 + pad_y * 3), label[:26], fill=(226, 232, 240, 230), font=wire_font)

        # Compact tag pill: "0001 BTN" / "0004 ICON" / "0008 GUARD"
        code = str(mark.get("code") or str(mark.get("index", 0)).zfill(4))
        tag = "GUARD" if mark.get("guarded") else str(mark.get("roleTag") or "EL")
        pill_text = f"{code} {tag}"
        bbox = draw.textbbox((0, 0), pill_text, font=font)
        tw = bbox[2] - bbox[0]
        th = bbox[3] - bbox[1]
        pw = tw + pad_x * 2
        ph = th + pad_y * 2

        # Candidate pill positions: top-left outside, top-left inside, bottom-left outside, top-right inside.
        candidates = [
            (x1, max(0, y1 - ph - 1)),
            (x1, y1),
            (x1, min(base.height - ph, y2 + 1)),
            (max(0, x2 - pw), y1),
        ]
        chosen = None
        for cx, cy in candidates:
            cx = max(0, min(base.width - pw, cx))
            cy = max(0, min(base.height - ph, cy))
            rect = (cx, cy, cx + pw, cy + ph)
            if not any(rects_overlap(rect, p) for p in placed_pills):
                chosen = rect
                break
        if chosen is None:
            cx = max(0, min(base.width - pw, x1))
            cy = max(0, min(base.height - ph, max(0, y1 - ph - 1)))
            chosen = (cx, cy, cx + pw, cy + ph)

        placed_pills.append(chosen)
        draw.rectangle(list(chosen), fill=pill_bg)
        draw.text((chosen[0] + pad_x, chosen[1] + pad_y - bbox[1]), pill_text, fill=(255, 255, 255, 255), font=font)

    out = Image.alpha_composite(base, overlay).convert("RGB")
    parent = os.path.dirname(os.path.abspath(output_png))
    if parent:
        os.makedirs(parent, exist_ok=True)
    out.save(output_png, format="PNG", optimize=True)
    try:
        os.chmod(output_png, 0o600)
    except OSError:
        pass

    return {
        "ok": True,
        "outputPng": output_png,
        "width": out.width,
        "height": out.height,
        "scaleX": round(scale_x, 3),
        "scaleY": round(scale_y, 3),
        "marksRendered": len(marks),
        "wireframe": wireframe,
    }


def main():
    raw = sys.stdin.read()
    spec = json.loads(raw)
    result = render(spec)
    sys.stdout.write(json.dumps(result) + "\n")


if __name__ == "__main__":
    main()
