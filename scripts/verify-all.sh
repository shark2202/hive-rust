#!/usr/bin/env bash
# Run the mechanical verifier over every crate and write a report.
set -uo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT="$ROOT/docs/verification/mechanical.md"
mkdir -p "$ROOT/docs/verification"
{
  echo "# Mechanical verification (all crates)"
  echo
  echo "- Date: $(date '+%Y-%m-%d %H:%M:%S')"
  echo "- Commit: $(git -C "$ROOT" rev-parse --short HEAD 2>/dev/null || echo unknown)"
  echo
} > "$OUT"

fail=0
for dir in "$ROOT"/rust/crates/*/; do
  crate="$(basename "$dir")"
  echo "## $crate" >> "$OUT"
  echo '```' >> "$OUT"
  if bash "$ROOT/scripts/verify-crate.sh" "$crate" >> "$OUT" 2>&1; then
    :
  else
    fail=1
  fi
  echo '```' >> "$OUT"
  echo >> "$OUT"
done

if [ "$fail" -eq 0 ]; then
  echo "MECHANICAL ALL: PASS -> $OUT"
  exit 0
fi
echo "MECHANICAL ALL: FAIL -> $OUT"
exit 1
