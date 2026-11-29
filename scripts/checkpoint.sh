#!/usr/bin/env bash
# Checkpoint: refresh measured artifacts and append the time ledger.
# Usage: scripts/checkpoint.sh [--fast]   (--fast skips per-crate mechanical runs)
set -uo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
FAST=0
[ "${1:-}" = "--fast" ] && FAST=1

DATE="$(date '+%Y-%m-%dT%H:%M:%S')"
COMMIT="$(git rev-parse --short HEAD 2>/dev/null || echo unknown)"

bash scripts/check-contracts.sh >/tmp/hive-contracts.log 2>&1
contracts=$?
bash scripts/check-no-stubs.sh >/tmp/hive-stubs.log 2>&1
stubs=$?

uv run --no-project python scripts/gen_traceability.py >>/tmp/hive-trace.log 2>&1

if [ "$FAST" -eq 0 ]; then
  bash scripts/verify-all.sh >/tmp/hive-verify-all.log 2>&1
  verify=$?
else
  verify="skipped"
fi

rows=$(uv run --no-project python - <<'PY'
import csv
print(sum(1 for _ in csv.DictReader(open('TRACEABILITY.csv'))))
PY
)
crates=$(find rust/crates -maxdepth 1 -mindepth 1 -type d | wc -l | tr -d ' ')
tests=$(bash scripts/parity-report.sh | sed -n 's/.*, \([0-9]*\) tests.*/\1/p')

{
  echo "$DATE,checkpoint,coordinator,\"commit=$COMMIT crates=$crates tests=$tests trace_rows=$rows contracts=$contracts stubs=$stubs verify=$verify\""
} >> TIME_EVENTS.csv

echo "checkpoint $DATE commit=$COMMIT crates=$crates tests=$tests contracts=$contracts stubs=$stubs verify=$verify"
[ "$contracts" -eq 0 ] && [ "$stubs" -eq 0 ] || exit 1
