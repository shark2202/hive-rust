#!/usr/bin/env python3
"""Verify that status documents quote the measured numbers.

Trace: TOOL-08 / REG-066 / REG-067. The verifier repeatedly failed rounds
because STATUS text drifted from `cargo test` and coverage output. This gate
recomputes both and fails when the committed prose disagrees.

Usage (from the hive_rust repository root):
    uv run --no-project python scripts/check-doc-counts.py
"""

from __future__ import annotations

import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def run(cmd: list[str], cwd: Path) -> subprocess.CompletedProcess[str]:
    return subprocess.run(cmd, cwd=cwd, capture_output=True, text=True, check=False)


def main() -> int:
    tests = run(["cargo", "test", "-p", "hive-integrations"], ROOT / "rust")
    passed = sum(
        int(match.group(1))
        for match in re.finditer(r"^test result: ok\. (\d+) passed", tests.stdout, re.MULTILINE)
    )
    if tests.returncode != 0 or passed == 0:
        print("FAIL: cargo test -p hive-integrations did not pass", file=sys.stderr)
        print(tests.stdout[-2000:], file=sys.stderr)
        return 1

    coverage = run(
        ["uv", "run", "--no-project", "python", "scripts/check-tool-coverage.py"], ROOT
    )
    line = next(
        (text for text in coverage.stdout.splitlines() if text.startswith("integration-tools:")),
        "",
    )
    match = re.search(r"(\d+)/(\d+) actions \(([^)]+)\)", line)
    if coverage.returncode != 0 or not match:
        print("FAIL: check-tool-coverage.py did not report coverage", file=sys.stderr)
        print(coverage.stdout[-2000:], file=sys.stderr)
        return 1

    status = (ROOT / "STATUS.md").read_text(encoding="utf-8")
    problems: list[str] = []
    if f"**{passed} passed**" not in status:
        problems.append(f"STATUS.md does not state **{passed} passed**")
    if f"{match.group(1)}/{match.group(2)} actions" not in status:
        problems.append(
            f"STATUS.md does not state {match.group(1)}/{match.group(2)} actions"
        )
    if line not in coverage.stdout:
        problems.append("coverage line missing")

    if problems:
        for problem in problems:
            print(f"DRIFT {problem}", file=sys.stderr)
        print(f"measured: {passed} passed; {line}", file=sys.stderr)
        return 1

    print(f"doc-counts: PASS ({passed} passed; {line})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
