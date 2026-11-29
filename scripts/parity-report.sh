#!/usr/bin/env bash
# Measured parity counts for STATUS.md. Read-only.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

py_files=0; py_loc=0
if [ -d reference ]; then
  py_files=$(find reference -name '*.py' | wc -l | tr -d ' ')
  py_loc=$(find reference -name '*.py' -print0 | xargs -0 cat | wc -l | tr -d ' ')
fi
rs_files=$(find rust -name '*.rs' 2>/dev/null | wc -l | tr -d ' ')
rs_loc=$(find rust -name '*.rs' -not -path '*/target/*' -print0 2>/dev/null | xargs -0 cat 2>/dev/null | wc -l | tr -d ' ')
tests=$(grep -rn --include='*.rs' '#\[test\]\|#\[tokio::test\]' rust 2>/dev/null | wc -l | tr -d ' ')

echo "python reference: ${py_files} files, ${py_loc} lines"
echo "rust: ${rs_files} files, ${rs_loc} lines, ${tests} tests"

if [ -f TRACEABILITY.csv ]; then
  uv run --no-project python - <<'PY'
import csv
rows = list(csv.DictReader(open("TRACEABILITY.csv")))
from collections import Counter
c = Counter(r["status"] for r in rows)
print("traceability: " + ", ".join(f"{k}={v}" for k, v in sorted(c.items())))
PY
fi

if [ -f contracts/openapi.json ]; then
  uv run --no-project python - <<'PY'
import json
d = json.load(open("contracts/openapi.json"))
ops = sum(1 for v in d.get("paths", {}).values() for m in v if m.lower() in {"get","post","put","patch","delete","head","options"})
print(f"openapi target: {ops} operations / {len(d.get('paths', {}))} paths")
PY
fi
