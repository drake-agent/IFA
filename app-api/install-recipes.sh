#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SRC_DIR="$SCRIPT_DIR/recipes"
CONFIG_DIR="${IFA_CONFIG_DIR:-$HOME/.config/ifa}"
DEST_DIR="$CONFIG_DIR/scripts"

mkdir -p "$DEST_DIR"
cp "$SRC_DIR"/*.js "$DEST_DIR/"

echo "Installed $(ls -1 "$SRC_DIR"/*.js | wc -l | tr -d ' ') IFA recipes into: $DEST_DIR"
ls -1 "$DEST_DIR"/*.js
