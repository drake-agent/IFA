#!/usr/bin/env bash
set -euo pipefail

echo "=== IFA SoM OCR / Vision Setup ==="
echo ""
echo "1) Check Tesseract + Korean language pack:"
if command -v tesseract >/dev/null 2>&1; then
  tesseract --list-langs
  if ! tesseract --list-langs 2>&1 | grep -qx "kor"; then
    echo ""
    echo "Korean OCR pack ('kor') is not installed yet."
    if [[ "$(uname -s)" == "Darwin" ]] && command -v brew >/dev/null 2>&1; then
      echo "Install with:  brew install tesseract-lang"
    else
      echo "Install with:  sudo apt-get install -y tesseract-ocr-kor"
    fi
  else
    echo "OK: Korean + English Tesseract OCR is ready."
  fi
else
  echo "tesseract not found. Install via 'brew install tesseract tesseract-lang' (macOS) or 'apt install tesseract-ocr tesseract-ocr-kor' (Linux)."
fi

echo ""
echo "2) Optional RapidOCR (ONNX Korean/English/CJK, fast on Linux & macOS):"
if python3 -c "import rapidocr_onnxruntime" 2>/dev/null; then
  echo "OK: rapidocr-onnxruntime is installed (vision_sidecar.py will auto-use it)."
else
  echo "Install with:  pip install rapidocr-onnxruntime"
fi

echo ""
echo "3) Optional macOS Apple Vision (native Korean+English Neural Engine OCR):"
if [[ "$(uname -s)" == "Darwin" ]] && command -v swiftc >/dev/null 2>&1; then
  echo "OK: swiftc available. Use mode='apple-vision' or --vision-mode apple-vision in a desktop terminal."
else
  echo "Not available on this OS."
fi
