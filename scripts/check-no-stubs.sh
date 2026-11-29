#!/usr/bin/env bash
# Fail on unimplemented paths. Every unimplemented capability must be an explicit, tested error.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

hits="$(grep -rn --include='*.rs' -E '\b(todo!|unimplemented!)' rust 2>/dev/null || true)"
if [ -n "$hits" ]; then
  printf '%s\n' "$hits"
  echo "FAIL: replace todo!/unimplemented! with an explicit error and a test"
  exit 1
fi
echo "no-stubs: PASS"
