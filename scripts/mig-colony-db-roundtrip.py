#!/usr/bin/env python3
"""MIG-04 evidence: Python creates colony.db, Rust reads/writes, Python reads back."""

from __future__ import annotations

import subprocess
import sys
import tempfile
from pathlib import Path

UPSTREAM = Path("/Users/mac/hive")
ROOT = Path(__file__).resolve().parent.parent


def python_step(db: Path, code: str) -> None:
    script = f"""
import sys, json
sys.path.insert(0, 'core')
from pathlib import Path
from framework.host.colony_db import record_playbook_run, list_playbook_runs
db = Path({str(db)!r})
{code}
"""
    subprocess.run(
        ["uv", "run", "--project", str(UPSTREAM), "python", "-c", script],
        cwd=UPSTREAM,
        check=True,
    )


def main() -> int:
    with tempfile.TemporaryDirectory(prefix="mig-colony-db-") as temp:
        db = Path(temp) / "colony.db"
        python_step(
            db,
            "record_playbook_run(db, run_id='py-run', name='python', status='completed', dispatched=3)\n"
            "print('python wrote py-run')",
        )
        subprocess.run(
            [
                "cargo",
                "run",
                "-q",
                "-p",
                "hive-colony",
                "--example",
                "colony_db_roundtrip",
                "--",
                str(db),
            ],
            cwd=ROOT / "rust",
            check=True,
        )
        python_step(
            db,
            "runs = {r['run_id']: r for r in list_playbook_runs(db)}\n"
            "assert 'py-run' in runs and 'rust-run' in runs, runs\n"
            "assert runs['rust-run']['status'] == 'completed'\n"
            "print('python read-back ok:', sorted(runs))",
        )
    print("mig-colony-db-roundtrip: PASS")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
