#!/usr/bin/env python3
"""MIG-04 evidence: Python creates a tracker DB, Rust opens/writes it, Python reads back.

Usage (from hive_rust repository root):
    uv run --no-project python scripts/mig-tracker-roundtrip.py
"""

from __future__ import annotations

import sqlite3
import subprocess
import sys
import tempfile
from pathlib import Path

UPSTREAM = Path("/Users/mac/hive")


def python_create(colony: Path) -> Path:
    code = """
import sys
sys.path.insert(0, 'core')
from framework.host.tracker_db import ensure_tracker_db
from pathlib import Path
print(ensure_tracker_db(Path(sys.argv[1])))
"""
    result = subprocess.run(
        ["uv", "run", "--project", str(UPSTREAM), "python", "-c", code, str(colony)],
        cwd=UPSTREAM,
        check=True,
        capture_output=True,
        text=True,
    )
    db = Path(result.stdout.strip())
    connection = sqlite3.connect(db)
    connection.execute(
        "INSERT OR REPLACE INTO _tracker_meta(key, value, updated_at) VALUES('mig_python_key', ?, ?)",
        ("python-value", "2026-12-01T00:00:00+00:00"),
    )
    connection.commit()
    connection.close()
    return db


def python_verify(db: Path) -> None:
    connection = sqlite3.connect(db)
    row = connection.execute(
        "SELECT value FROM _tracker_meta WHERE key = 'mig_rust_key'"
    ).fetchone()
    note = connection.execute("SELECT note FROM mig_probe").fetchone()
    version = connection.execute("PRAGMA user_version").fetchone()[0]
    connection.close()
    assert version == 3, version
    assert row == ("rust-value",), row
    assert note == ("written-by-rust",), note
    print("python read-back ok: version=3, rust meta + probe row visible")


def main() -> int:
    with tempfile.TemporaryDirectory(prefix="mig-tracker-") as temp:
        colony = Path(temp) / "colony_1"
        colony.mkdir(parents=True)
        db = python_create(colony)
        subprocess.run(
            [
                "cargo",
                "run",
                "-q",
                "-p",
                "hive-tracker",
                "--example",
                "mig_roundtrip",
                "--",
                str(db),
            ],
            cwd=Path(__file__).resolve().parent.parent / "rust",
            check=True,
        )
        python_verify(db)
    print("mig-tracker-roundtrip: PASS")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
