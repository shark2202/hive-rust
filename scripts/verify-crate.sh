#!/usr/bin/env bash
# Mechanical verification for one crate (ADR-013). Verifier still owns the verdict.
# Usage: scripts/verify-crate.sh <crate> [timeout-seconds]
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CRATE="${1:?usage: verify-crate.sh <crate> [timeout-seconds]}"
TIMEOUT="${2:-180}"
cd "$ROOT/rust"
CLIPPY_LOG="$(mktemp -t verify-clippy.XXXXXX)"
TEST_LOG="$(mktemp -t verify-test.XXXXXX)"
trap 'rm -f "$CLIPPY_LOG" "$TEST_LOG"' EXIT

fail=0
say() { printf '%s\n' "$*"; }
mark() { if [ "$1" -eq 0 ]; then say "PASS  $2"; else say "FAIL  $2"; fail=1; fi; }

with_timeout() {
  perl -e '$SIG{ALRM}=sub{exit 124}; alarm shift; exec @ARGV' "$TIMEOUT" "$@"
}

say "# Verification: $CRATE"
say ""
say "- Date: $(date '+%Y-%m-%d %H:%M:%S')"
say "- Commit: $(git -C "$ROOT" rev-parse --short HEAD 2>/dev/null || echo unknown)"
say ""

# Workspace must load.
cargo metadata --no-deps --format-version 1 >/dev/null 2>&1
mark $? "V0 workspace metadata loads"

# V1 fmt + clippy.
cargo fmt -p "$CRATE" -- --check >/dev/null 2>&1
mark $? "V1a cargo fmt --check"

with_timeout cargo clippy -p "$CRATE" --all-targets -- -D warnings >"$CLIPPY_LOG" 2>&1
clippy_rc=$?
[ $clippy_rc -eq 124 ] && say "  (clippy timed out after ${TIMEOUT}s)"
mark $clippy_rc "V1b cargo clippy -D warnings"

# V2 tests under timeout.
start=$(date +%s)
with_timeout cargo test -p "$CRATE" >"$TEST_LOG" 2>&1
test_rc=$?
elapsed=$(( $(date +%s) - start ))
tests=$(grep -oE '[0-9]+ passed' "$TEST_LOG" | awk '{s+=$1} END {print s+0}')
[ "$tests" -gt 0 ] && test_rc_ok=0 || test_rc_ok=1
mark $test_rc "V2a cargo test (${tests} passed, ${elapsed}s)"
mark $test_rc_ok "V2b at least one test"
[ "$elapsed" -le "$TIMEOUT" ] || { say "FAIL  V2c suite finished within ${TIMEOUT}s"; fail=1; }
[ "$elapsed" -le "$TIMEOUT" ] && say "PASS  V2c suite finished within ${TIMEOUT}s"

# V3/V4 source hygiene.
src="$ROOT/rust/crates/$CRATE/src"
if [ "$CRATE" = "hive-app" ]; then
  src="$ROOT/rust/app/src"
fi
if [ -d "$src" ]; then
  stubs=$(grep -rnE '\b(todo!|unimplemented!)' "$src" 2>/dev/null || true)
  [ -z "$stubs" ] && mark 0 "V3 no todo!/unimplemented!" || { say "FAIL  V3 stubs:"; say "$stubs"; fail=1; }

  unsafe_hits=$(grep -rnE '\bunsafe[[:space:]]*(\{|fn\b|impl\b|extern\b)' "$src" 2>/dev/null | grep -v 'forbid(unsafe_code)' || true)
  [ -z "$unsafe_hits" ] && mark 0 "V4 no unsafe blocks" || { say "FAIL  V4 unsafe:"; say "$unsafe_hits"; fail=1; }

  trace_file="$src/lib.rs"
  [ -f "$trace_file" ] || trace_file="$(find "$src" -name '*.rs' | sort | head -1)"
  if head -40 "$trace_file" 2>/dev/null | grep -q '//! Trace:'; then
    say "PASS  V5 lib.rs carries a Trace header"
  else
    say "FAIL  V5 lib.rs carries a Trace header"; fail=1
  fi

  manifest="$ROOT/rust/crates/$CRATE/Cargo.toml"
  [ "$CRATE" = "hive-app" ] && manifest="$ROOT/rust/app/Cargo.toml"
  if grep -q 'workspace = true' "$manifest" 2>/dev/null; then
    say "PASS  V6 Cargo.toml inherits workspace settings"
  else
    say "FAIL  V6 Cargo.toml inherits workspace settings"; fail=1
  fi
else
  say "FAIL  V3-V6 src directory missing"; fail=1
fi

say ""
if [ "$fail" -eq 0 ]; then
  say "MECHANICAL VERDICT: PASS (semantic checks V7-V10 still required)"
  exit 0
fi
say "MECHANICAL VERDICT: FAIL"
exit 1
