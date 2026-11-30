#!/usr/bin/env python3
"""Check the Rust integration catalog against contracts/integration-tools.json.

Trace: TOOL-01. Criterion C1 (G5): every ported action must match the
upstream-derived contract field by field, and every upstream action of a
ported module must exist in Rust. Missing modules are reported as coverage,
not silently skipped.

Usage (from the hive_rust repository root):
    uv run --no-project python scripts/check-tool-coverage.py [--require-complete]

Exit codes:
    0  every ported tool matches the contract (and, with --require-complete,
       the whole catalog is ported)
    1  drift between Rust and the contract, or incomplete coverage with
       --require-complete
"""

from __future__ import annotations

import json
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
RUST = ROOT / "rust"
CONTRACT = ROOT / "contracts" / "integration-tools.json"


def rust_catalog() -> dict:
    result = subprocess.run(
        ["cargo", "run", "-q", "-p", "hive-integrations", "--example", "dump-catalog"],
        cwd=RUST,
        check=True,
        capture_output=True,
        text=True,
    )
    return json.loads(result.stdout)


def contract_actions(contract: dict) -> dict[str, dict]:
    return {action["name"]: action for action in contract["tools"]}


def compare(rust_tool: dict, action: dict) -> list[str]:
    problems: list[str] = []
    name = rust_tool["name"]
    if rust_tool["module"] != action["module"]:
        problems.append(f"{name}: module {rust_tool['module']} != {action['module']}")
    if rust_tool["description"] != action["description"]:
        problems.append(f"{name}: description differs")
    expected = action["params"]
    actual = rust_tool["params"]
    if len(expected) != len(actual):
        problems.append(
            f"{name}: parameter count {len(actual)} != {len(expected)}"
        )
        return problems
    for want, got in zip(expected, actual):
        if want["name"] != got["name"]:
            problems.append(f"{name}: param name {got['name']} != {want['name']}")
            continue
        if want["type"] != got["type"]:
            problems.append(
                f"{name}.{want['name']}: type {got['type']} != {want['type']}"
            )
        if bool(want["required"]) != bool(got["required"]):
            problems.append(
                f"{name}.{want['name']}: required {got['required']} != {want['required']}"
            )
        if want["default"] != got["default"]:
            problems.append(
                f"{name}.{want['name']}: default {got['default']!r} != {want['default']!r}"
            )
    return problems


def main() -> int:
    require_complete = "--require-complete" in sys.argv
    contract = json.loads(CONTRACT.read_text(encoding="utf-8"))
    catalog = rust_catalog()
    actions = contract_actions(contract)
    ported_modules = set(catalog["ported_modules"])

    problems: list[str] = []
    rust_names: set[str] = set()
    for tool in catalog["tools"]:
        rust_names.add(tool["name"])
        action = actions.get(tool["name"])
        if action is None:
            problems.append(f"{tool['name']}: not in the contract")
            continue
        problems.extend(compare(tool, action))

    missing_in_ported: list[str] = []
    for name, action in actions.items():
        if action["module"] in ported_modules and name not in rust_names:
            missing_in_ported.append(f"{action['module']}::{name}")

    total_actions = len(actions)
    total_modules = len({action["module"] for action in actions.values()})
    covered = len(rust_names)
    print(
        f"integration-tools: {covered}/{total_actions} actions "
        f"({len(ported_modules)}/{total_modules} modules ported)"
    )
    if ported_modules:
        print(f"ported modules: {', '.join(sorted(ported_modules))}")
    for problem in problems:
        print(f"DRIFT {problem}", file=sys.stderr)
    for missing in missing_in_ported:
        print(f"MISSING {missing}", file=sys.stderr)

    if problems or missing_in_ported:
        return 1
    if require_complete and covered != total_actions:
        print(
            f"incomplete: {total_actions - covered} actions are not ported yet",
            file=sys.stderr,
        )
        return 1
    print("integration-tools: PASS")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
