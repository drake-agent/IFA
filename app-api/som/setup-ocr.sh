#!/usr/bin/env bash
set -euo pipefail

echo "=== IFA SoM OCR / Vision Setup ==="
echo "Default OCR priority: Apple Vision (macOS) -> PaddleOCR (Korean ONNX) -> Tesseract"
echo ""
echo "1) Apple Vision (macOS primary — native Neural Engine ko-KR + en-US OCR):"
if [[ "$(uname -s)" == "Darwin" ]] && command -v swiftc >/dev/null 2>&1; then
  echo "OK: swiftc available (auto-used first on macOS; falls back if headless/sandboxed)."
else
  echo "Not available on this OS."
fi

echo ""
echo "2) PaddleOCR (secondary fallback — Korean PP-OCRv5/v4 via rapidocr ONNX or paddleocr):"
if python3 -c "import rapidocr, onnxruntime" 2>/dev/null; then
  echo "OK: rapidocr + onnxruntime installed (PaddleOCR Korean ONNX ready)."
elif python3 -c "import paddleocr" 2>/dev/null; then
  echo "OK: paddleocr installed."
else
  echo "Install with:  pip install rapidocr onnxruntime"
fi

echo ""
echo "3) Tesseract (last-resort fallback):"
if command -v tesseract >/dev/null 2>&1; then
  if tesseract --list-langs 2>&1 | grep -qx "kor"; then
    echo "OK: Korean + English Tesseract OCR is ready."
  else
    echo "Korean pack ('kor') missing. Install: brew install tesseract-lang (macOS) or apt install tesseract-ocr-kor (Linux)."
  fi
else
  echo "tesseract not found."
fi
