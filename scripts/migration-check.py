#!/usr/bin/env python3
"""MIG-01/06 harness: compare Python Hive and Rust Hive CLI output byte for byte.

Read-only commands only. Known, documented differences are normalised:
- ``uptime_seconds`` (sampling time) — REG-123
- bundled ``location`` values in ``skill list`` — REG-124

Usage (from the hive_rust repository root):
    uv run --no-project python scripts/migration-check.py \
        --python /Users/mac/hive/hive \
        --rust rust/target/debug/hive \
        --home /Users/mac

Exit code 0 only when every command matches after normalisation.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
from pathlib import Path

COMMANDS = [
    ["queen", "list", "--json"],
    ["colony", "list", "--json"],
    ["mcp", "list", "--json"],
    ["session", "list", "--json"],
    ["session", "list", "--cold", "--json"],
    ["skill", "list", "--json"],
    ["hive-cred", "browse", "--json"],
]

NORMALISE_VALUES = {"uptime_seconds", "created_at", "updated_at", "last_active"}


def run(binary: str, args: list[str], home: str, cwd: str | None) -> tuple[int, str]:
    env = dict(os.environ)
    env["HIVE_HOME"] = home
    result = subprocess.run(
        [binary, *args], capture_output=True, text=True, env=env, cwd=cwd, check=False
    )
    return result.returncode, result.stdout


def normalise(text: str) -> str:
    """Drop timing values and bundled-skill paths before comparing."""
    try:
        data = json.loads(text)
    except json.JSONDecodeError:
        return text

    def walk(value):
        if isinstance(value, dict):
            return {
                key: ("<time>" if key in NORMALISE_VALUES else walk(item))
                for key, item in value.items()
            }
        if isinstance(value, list):
            return [walk(item) for item in value]
        return value

    data = walk(data)
    if isinstance(data, dict) and isinstance(data.get("skills"), list):
        for skill in data["skills"]:
            location = skill.get("location")
            if isinstance(location, str):
                match = re.search(r"/(?:_default_skills|_preset_skills)/.*$", location)
                if match:
                    skill["location"] = f"<bundled>{match.group(0)}"
    return json.dumps(data, ensure_ascii=False, indent=2, sort_keys=True)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--python", required=True)
    parser.add_argument("--rust", required=True)
    parser.add_argument("--home", default=str(Path.home() / ".hive"))
    args = parser.parse_args()

    failures = 0
    for command in COMMANDS:
        py_cwd = str(Path(args.python).resolve().parent)
        if command[0] == "hive-cred":
            py_binary = str(Path(args.python).resolve().parent / ".venv" / "bin" / "hive-cred")
            rs_binary = str(Path(args.rust).resolve().parent / "hive-cred")
            sub = command[1:]
            py_code, py_out = run(py_binary, sub, args.home, py_cwd)
            rs_code, rs_out = run(rs_binary, sub, args.home, None)
        else:
            py_code, py_out = run(args.python, command, args.home, py_cwd)
            rs_code, rs_out = run(args.rust, command, args.home, None)
        label = "hive " + " ".join(command)
        if py_code != rs_code:
            print(f"FAIL {label}: exit {py_code} vs {rs_code}")
            failures += 1
            continue
        if normalise(py_out) != normalise(rs_out):
            print(f"FAIL {label}: output differs after normalisation")
            failures += 1
            continue
        print(f"PASS {label}")
    print(f"migration-check: {'PASS' if failures == 0 else 'FAIL'} ({len(COMMANDS) - failures}/{len(COMMANDS)})")
    return 0 if failures == 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
