#!/usr/bin/env python3
"""Generate TRACEABILITY.csv: one row per Python file in reference/.

Columns: python_path,loc,unit_id,rust_target,contract,tests,status,evidence

Mapping rules live in MAPPINGS below; the script fails if a file cannot be mapped, so coverage
cannot silently drop. Run with `uv run --no-project python scripts/gen_traceability.py`.
"""

from __future__ import annotations

import csv
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
REFERENCE = ROOT / "reference"
OUT = ROOT / "TRACEABILITY.csv"

# (path prefix, task id, rust target, contract, tests, status)
MAPPINGS: list[tuple[str, str, str, str, str, str]] = [
    ("framework/agent_loop/internals/", "RT-06", "rust/crates/hive-agentloop/src/internals/", "contracts/openapi.json", "todo", "todo"),
    ("framework/agent_loop/", "RT-05", "rust/crates/hive-agentloop/src/", "contracts/openapi.json", "todo", "todo"),
    ("framework/agents/queen/nodes/", "DATA-15", "rust/crates/hive-types/src/queen/nodes/", "contracts/queen-profile.schema.json", "todo", "todo"),
    ("framework/agents/queen/", "RT-10", "rust/crates/hive-agentloop/src/queen/", "contracts/queen-profile.schema.json", "todo", "todo"),
    ("framework/agents/", "DATA-01", "rust/crates/hive-types/src/agents/", "contracts/worker.schema.json", "todo", "todo"),
    ("framework/credentials/oauth2/", "DATA-11", "rust/crates/hive-credentials/src/oauth2/", "contracts/env-vars.json", "todo", "todo"),
    ("framework/credentials/local/", "DATA-10", "rust/crates/hive-credentials/src/local/", "contracts/config-keys.json", "todo", "todo"),
    ("framework/credentials/aden/", "DATA-10", "rust/crates/hive-credentials/src/aden/", "contracts/env-vars.json", "todo", "todo"),
    ("framework/credentials/", "DATA-09", "rust/crates/hive-credentials/src/", "contracts/config-keys.json", "todo", "todo"),
    ("framework/host/playbook/", "RT-18", "rust/crates/hive-colony/src/playbook/", "contracts/openapi.json", "todo", "todo"),
    ("framework/host/", "RT-11", "rust/crates/hive-colony/src/host/", "contracts/openapi.json", "todo", "todo"),
    ("framework/global_db/", "DATA-04", "rust/crates/hive-storage/src/global_db/", "contracts/config-keys.json", "todo", "todo"),
    ("framework/trackerdb/", "DATA-05", "rust/crates/hive-tracker/src/db/", "contracts/invariants.json", "todo", "todo"),
    ("framework/tracker/", "DATA-05", "rust/crates/hive-tracker/src/", "contracts/invariants.json", "todo", "todo"),
    ("framework/tasks/tools/", "DATA-06", "rust/crates/hive-tasks/src/tools/", "contracts/tool-definitions.json", "todo", "todo"),
    ("framework/tasks/", "DATA-06", "rust/crates/hive-tasks/src/", "contracts/invariants.json", "todo", "todo"),
    ("framework/schemas/", "DATA-02", "rust/crates/hive-schemas/src/", "contracts/openapi.json", "todo", "todo"),
    ("framework/storage/", "DATA-03", "rust/crates/hive-storage/src/", "contracts/invariants.json", "todo", "todo"),
    ("framework/skills/", "DATA-07", "rust/crates/hive-skills/src/", "contracts/tool-definitions.json", "todo", "todo"),
    ("framework/maintenance/", "RT-15", "rust/crates/hive-colony/src/maintenance/", "contracts/config-keys.json", "todo", "todo"),
    ("framework/sentinel/", "RT-14", "rust/crates/hive-colony/src/sentinel/", "contracts/openapi.json", "todo", "todo"),
    ("framework/pipeline/stages/", "RT-16", "rust/crates/hive-agentloop/src/pipeline/stages/", "contracts/openapi.json", "todo", "todo"),
    ("framework/pipeline/", "RT-16", "rust/crates/hive-agentloop/src/pipeline/", "contracts/openapi.json", "todo", "todo"),
    ("framework/observability/", "FND-09", "rust/crates/hive-foundation/src/observability/", "contracts/config-keys.json", "todo", "todo"),
    ("framework/llm/", "RT-02", "rust/crates/hive-llm/src/", "contracts/config-keys.json", "todo", "todo"),
    ("framework/loader/", "RT-23", "rust/crates/hive-agentloop/src/loader/", "contracts/tool-definitions.json", "todo", "todo"),
    ("framework/orchestrator/", "RT-13", "rust/crates/hive-agentloop/src/orchestrator/", "contracts/openapi.json", "todo", "todo"),
    ("framework/server/", "SRV-01", "rust/crates/hive-server/src/", "contracts/openapi.json;contracts/asyncapi.json", "todo", "todo"),
    ("framework/tools/queen_lifecycle/", "RT-09", "rust/crates/hive-agentloop/src/tools/queen_lifecycle/", "contracts/tool-definitions.json", "todo", "todo"),
    ("framework/tools/", "RT-07", "rust/crates/hive-agentloop/src/tools/", "contracts/tool-definitions.json", "todo", "todo"),
    ("framework/utils/", "FND-03", "rust/crates/hive-foundation/src/utils/", "contracts/env-vars.json", "todo", "todo"),
    ("framework/debugger/", "CLI-05", "rust/crates/hive-cli/src/debugger/", "contracts/cli-surface.json", "todo", "todo"),
    ("hive/", "DATA-01", "rust/crates/hive-types/src/public_api/", "contracts/openapi.json", "todo", "todo"),
    ("tests/", "QA-01", "tests/reference-only/", "contracts/openapi.json", "reference", "reference"),
    ("framework/", "FND-04", "rust/crates/hive-foundation/src/framework/", "contracts/config-keys.json", "todo", "todo"),
]

FILE_OVERRIDES: dict[str, tuple[str, str, str, str, str, str]] = {
    "framework/config.py": ("FND-05", "rust/crates/hive-conf/src/config.rs", "contracts/config-keys.json", "todo", "todo"),
    "framework/cli.py": ("CLI-01", "rust/crates/hive-cli/src/root.rs", "contracts/cli-surface.json", "todo", "todo"),
    "framework/__main__.py": ("CLI-01", "rust/crates/hive-cli/src/main_entry.rs", "contracts/cli-surface.json", "todo", "todo"),
    "framework/utils/python_env.py": ("FND-11", "rust/crates/hive-foundation/src/pyenv.rs", "contracts/env-vars.json", "todo", "todo"),
    "framework/rate_limiter.py": ("DATA-14", "rust/crates/hive-types/src/ratelimit.rs", "contracts/invariants.json", "todo", "todo"),
    "framework/credentials/cli.py": ("CLI-07", "rust/crates/hive-cli/src/credentials.rs", "contracts/cli-surface.json", "todo", "todo"),
    "framework/loader/cli.py": ("CLI-01", "rust/crates/hive-cli/src/loader.rs", "contracts/cli-surface.json", "todo", "todo"),
    "framework/loader/mcp_registry_cli.py": ("CLI-04", "rust/crates/hive-cli/src/mcp_registry.rs", "contracts/cli-surface.json", "todo", "todo"),
    "framework/skills/cli.py": ("CLI-03", "rust/crates/hive-cli/src/skills.rs", "contracts/cli-surface.json", "todo", "todo"),
    "framework/global_db/cli.py": ("CLI-08", "rust/crates/hive-cli/src/global_db.rs", "contracts/cli-surface.json", "todo", "todo"),
    "framework/maintenance/cli.py": ("CLI-06", "rust/crates/hive-cli/src/janitor.rs", "contracts/cli-surface.json", "todo", "todo"),
    "framework/debugger/cli.py": ("CLI-05", "rust/crates/hive-cli/src/debugger.rs", "contracts/cli-surface.json", "todo", "todo"),
    "antigravity_auth.py": ("CLI-07", "rust/crates/hive-credentials/src/antigravity_auth.rs", "contracts/env-vars.json", "todo", "todo"),
    "codex_oauth.py": ("CLI-07", "rust/crates/hive-credentials/src/codex_oauth.rs", "contracts/env-vars.json", "todo", "todo"),
    "hatch_build.py": ("REL-01", "rust/crates/hive-bin/build.rs", "contracts/cli-surface.json", "todo", "todo"),
    "conftest.py": ("QA-01", "tests/reference-only/conftest.py", "contracts/openapi.json", "reference", "reference"),
}


def mapped(rel: str) -> tuple[str, str, str, str, str, str]:
    if rel in FILE_OVERRIDES:
        return FILE_OVERRIDES[rel]
    for prefix, unit, target, contract, tests, status in MAPPINGS:
        if rel.startswith(prefix):
            return (unit, target, contract, tests, status)
    raise SystemExit(f"unmapped reference file: {rel} (add it to MAPPINGS/FILE_OVERRIDES)")


def load_overrides() -> dict[str, dict[str, str]]:
    path = ROOT / "docs" / "traceability-overrides.csv"
    if not path.is_file():
        return {}
    with path.open(newline="") as f:
        return {row["python_path"]: row for row in csv.DictReader(f)}


def load_prefix_overrides() -> list[dict[str, str]]:
    path = ROOT / "docs" / "traceability-prefix-overrides.csv"
    if not path.is_file():
        return []
    with path.open(newline="") as f:
        rows = [row for row in csv.DictReader(f) if row.get("prefix")]
    # Longest prefix wins.
    return sorted(rows, key=lambda row: len(row["prefix"]), reverse=True)


def apply_override(row: dict[str, str] | None, override: dict[str, str]) -> None:
    if row is None:
        return
    row["status"] = override.get("status") or row["status"]
    row["evidence"] = override.get("evidence") or row["evidence"]
    row["rust_target"] = override.get("rust_target") or row["rust_target"]
    row["contract"] = override.get("contract") or row["contract"]


def main() -> None:
    if not REFERENCE.is_dir():
        raise SystemExit("reference/ missing; run scripts/fetch-reference.sh first")
    overrides = load_overrides()
    prefix_overrides = load_prefix_overrides()
    rows = []
    for path in sorted(REFERENCE.rglob("*.py")):
        rel = path.relative_to(REFERENCE).as_posix()
        loc = sum(1 for _ in path.open("rb"))
        unit, target, contract, tests, status = mapped(rel)
        evidence = "-"
        row = {
            "status": status,
            "evidence": evidence,
            "rust_target": target,
            "contract": contract,
        }
        # Exact overrides win over prefix overrides; upstream tests stay
        # reference-only unless an exact row says otherwise.
        if "/tests/" in rel or rel.startswith("tests/"):
            row["status"] = "reference"
            row["evidence"] = "reference"
        for override in prefix_overrides:
            if rel.startswith(override["prefix"]):
                apply_override(row, override)
                break
        if rel in overrides:
            apply_override(row, overrides[rel])
        rows.append([rel, loc, unit, row["rust_target"], row["contract"], tests, row["status"], row["evidence"]])
    with OUT.open("w", newline="") as f:
        w = csv.writer(f)
        w.writerow(["python_path", "loc", "unit_id", "rust_target", "contract", "tests", "status", "evidence"])
        w.writerows(rows)
    total = sum(r[1] for r in rows)
    print(f"wrote {OUT}: {len(rows)} files, {total} lines")
    if len(rows) == 0:
        raise SystemExit(1)


if __name__ == "__main__":
    sys.exit(main())
