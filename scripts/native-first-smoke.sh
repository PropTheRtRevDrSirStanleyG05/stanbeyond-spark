#!/usr/bin/env bash
# Bounded native-first confidence checks for the STANBEYOND Spark workspace.
# This does not cross-compile, launch Android/browser builds, exercise a real
# audio device, or create release packages.
set -uo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}"

failures=0
run_check() {
  printf '\n==> '
  printf '%q ' "$@"
  printf '\n'
  if "$@"; then
    printf 'PASS: %s\n' "$*"
  else
    status=$?
    printf 'FAIL (exit %s): %s\n' "$status" "$*" >&2
    failures=$((failures + 1))
  fi
}

run_check cargo fmt --all -- --check
run_check cargo test -p engine-core --no-fail-fast
run_check cargo test -p physics --no-fail-fast
run_check cargo test -p importers --no-fail-fast
run_check cargo test -p softbody --no-fail-fast
run_check cargo test -p renderer --no-fail-fast
run_check cargo test -p sfx --no-fail-fast
run_check cargo test -p sfx --features kira-output --no-fail-fast
run_check cargo test -p stanbeyond-engine --lib --no-default-features --no-fail-fast
run_check cargo test -p stanbeyond-engine --lib --no-default-features --features native-audio --no-fail-fast

if (( failures > 0 )); then
  printf '\nNative-first smoke checks: %d check(s) failed.\n' "$failures" >&2
  exit 1
fi
printf '\nNative-first smoke checks: all checks passed.\n'
