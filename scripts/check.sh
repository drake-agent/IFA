#!/usr/bin/env bash
# The one check loop: CI (linux, macos, app-api jobs) and agents run this.
#   scripts/check.sh rust      cargo fmt, clippy, nextest (profile ci) and doctests
#   scripts/check.sh app-api   node --check on every app-api .mjs file, then the app-api Node tests
#   scripts/check.sh deps      cargo machete (unused Cargo dependencies); needs cargo-machete, so only on request
#   scripts/check.sh           rust then app-api (not deps)
# The first failing step stops the script with its exit status.
set -euo pipefail

usage() {
  echo "usage: scripts/check.sh [rust|app-api|deps]" >&2
  exit 2
}

# Print each check command before it runs, so a CI log shows which check ran.
step() {
  echo "+ $*" >&2
  "$@"
}

check_rust() {
  step cargo fmt --check
  step cargo clippy --all-targets --locked -- -D warnings
  step cargo nextest run --locked --profile ci
  step cargo test --doc --locked
}

check_deps() {
  step cargo machete
}

check_app_api() {
  work=$(mktemp -d)
  trap 'rm -rf "$work"' EXIT

  # List first, so a find error (an unreadable folder) fails the check instead of skipping files.
  find app-api -name node_modules -prune -o -name '*.mjs' -type f -print0 > "$work/mjs"
  local file
  while IFS= read -r -d '' file; do
    node --check "$file"
  done < "$work/mjs"

  # The tests start fleet managers; give them a fresh state folder so they never load or run an operator's jobs.
  mkdir "$work/fleet"
  step env IFA_FLEET_STATE_DIR="$work/fleet" node --test app-api/test/*.test.mjs
}

[ $# -le 1 ] || usage
CDPATH= cd -- "$(dirname "$0")/.."
case "${1:-all}" in
  rust) check_rust ;;
  app-api) check_app_api ;;
  deps) check_deps ;;
  all)
    check_rust
    check_app_api
    ;;
  *) usage ;;
esac
