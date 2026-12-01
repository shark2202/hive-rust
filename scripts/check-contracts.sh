#!/usr/bin/env bash
# Contract and traceability gate. Exit non-zero on any violation.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

fail=0
say() { printf '%s\n' "$*"; }
bad() { printf 'FAIL: %s\n' "$*"; fail=1; }

# 1. OpenAPI: 226 operations / 181 paths (frozen contract).
uv run --no-project python - <<'PY' || fail=1
import json, sys
d = json.load(open("contracts/openapi.json"))
ops = sum(1 for v in d.get("paths", {}).values() for m in v if m.lower() in {"get","post","put","patch","delete","head","options"})
paths = len(d.get("paths", {}))
print(f"openapi: {paths} paths, {ops} operations")
if (paths, ops) != (181, 226):
    print("FAIL: openapi contract drift (expected 181/226)")
    sys.exit(1)
PY

# 2. CLI surface contract present.
uv run --no-project python - <<'PY' || fail=1
import json, sys
d = json.load(open("contracts/cli-surface.json"))
clis = d.get("clis")
if not isinstance(clis, dict) or not clis:
    print("FAIL: cli-surface.json has no clis")
    sys.exit(1)
print("cli-surface: " + ", ".join(sorted(clis)))
PY

# 3. Traceability: one row per reference Python file, no empty mapping.
if [ -d reference ]; then
  if ! uv run --no-project python - <<'PY'
import csv, sys
from pathlib import Path
rows = list(csv.DictReader(open("TRACEABILITY.csv")))
ref = len(list(Path("reference").rglob("*.py")))
empty = [r for r in rows if not r["unit_id"] or not r["rust_target"] or not r["status"]]
print(f"traceability: {len(rows)} rows, {ref} reference files, {len(empty)} incomplete")
if len(rows) != ref or empty:
    sys.exit(1)
PY
  then bad "traceability coverage"; fi
else
  # CI has no reference snapshot; validate the committed ledger against the pinned count.
  if ! uv run --no-project python - <<'PY'
import csv, sys
EXPECTED = 536
rows = list(csv.DictReader(open("TRACEABILITY.csv")))
empty = [r for r in rows if not r["unit_id"] or not r["rust_target"] or not r["status"]]
print(f"traceability (committed): {len(rows)} rows, expected {EXPECTED}, {len(empty)} incomplete")
if len(rows) != EXPECTED or empty:
    sys.exit(1)
PY
  then bad "traceability ledger"; fi
fi

# 4. Traceability must never contain TODO targets marked done without evidence.
if ! uv run --no-project python - <<'PY'
import csv, sys
rows = list(csv.DictReader(open("TRACEABILITY.csv")))
bad = [r for r in rows if r["status"] == "done" and r["evidence"] in ("", "-")]
if bad:
    print(f"FAIL: {len(bad)} rows marked done without evidence")
    sys.exit(1)
PY
then bad "done rows need evidence"; fi

# 5. No unsafe / no stubs in Rust sources.
if grep -rn --include='*.rs' -E '\bunsafe[[:space:]]*(\{|fn\b|impl\b|extern\b)' rust 2>/dev/null \
  | grep -v '/target' | grep -v 'forbid(unsafe_code)' | grep -vE '^[^:]+:[0-9]+:[[:space:]]*//' >/dev/null; then
  bad "unsafe code found (see scripts/check-contracts.sh)"
fi
if grep -rn --include='*.rs' -E '\b(todo!|unimplemented!)' rust 2>/dev/null >/dev/null; then
  bad "todo!/unimplemented! found (see scripts/check-no-stubs.sh)"
fi

# 6. G5 integration tool contract: the generated catalog is current and the
#    Rust registry matches it field by field (TOOL-01 / ADR-019).
if [ -f contracts/integration-tools.json ]; then
  if ! uv run --no-project python scripts/gen-integration-tools.py --check; then
    bad "integration-tools contract is stale"
  fi
  if ! uv run --no-project python scripts/check-tool-coverage.py; then
    bad "integration-tools coverage drift"
  fi
fi

# 7. Credential specs: generated from the upstream AST (ADR-026 / MIG-03).
if [ -f contracts/credential-specs.json ]; then
  if ! uv run --no-project python scripts/gen-credential-specs.py --check; then
    bad "credential-specs catalog is stale"
  fi
fi

if [ "$fail" -ne 0 ]; then
  say "contracts: FAIL"
  exit 1
fi
say "contracts: PASS"
