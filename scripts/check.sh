#!/usr/bin/env bash
# The one check loop: CI (linux, macos, app-api jobs) and agents run this.
#   scripts/check.sh rust      cargo fmt, clippy, nextest (profile ci) and doctests
#   scripts/check.sh app-api   node --check on every app-api .mjs file, then the app-api Node tests
#   scripts/check.sh deps      cargo machete (unused Cargo dependencies); needs cargo-machete, so only on request
#   scripts/check.sh baselines the dead-code baselines only shrink: fails on a line the base revision
#                              (BASELINE_BASE, default HEAD^1: a pull request's target tip in CI) does not have
#   scripts/check.sh           rust then app-api (not deps, not baselines)
# The first failing step stops the script with its exit status.
set -euo pipefail

usage() {
  echo "usage: scripts/check.sh [rust|app-api|deps|baselines]" >&2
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

BASELINES=(dead-pub-baseline.txt app-api/test/dead-exports-baseline.txt)

# A baseline's entries: comments and blank lines dropped, spacing normalised, sorted.
entries() {
  sed 's/#.*//' | awk 'NF { $1 = $1; print }' | LC_ALL=C sort -u
}

check_baselines() {
  local base=${BASELINE_BASE:-HEAD^1} file added failed=0
  echo "+ baselines against $base" >&2
  if ! git rev-parse --verify --quiet "$base^{commit}" > /dev/null; then
    echo "baselines: base revision $base does not resolve" >&2
    return 1
  fi
  for file in "${BASELINES[@]}"; do
    # A baseline the base does not have yet is being seeded.
    git cat-file -e "$base:$file" 2> /dev/null || continue
    added=$(LC_ALL=C comm -13 <(git show "$base:$file" | entries) <(entries < "$file"))
    if [ -n "$added" ]; then
      echo "$file only shrinks; these lines are not in $base (make the item private, delete it or use it instead):" >&2
      printf '%s\n' "$added" | sed 's/^/  /' >&2
      failed=1
    fi
  done
  return "$failed"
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
  baselines) check_baselines ;;
  all)
    check_rust
    check_app_api
    ;;
  *) usage ;;
esac
