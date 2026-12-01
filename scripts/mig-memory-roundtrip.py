#!/usr/bin/env python3
"""MIG-05 evidence: Python writes a queen memory log, Rust reads/appends, Python reads back."""

from __future__ import annotations

import json
import subprocess
import tempfile
from pathlib import Path

UPSTREAM = Path("/Users/mac/hive")
ROOT = Path(__file__).resolve().parent.parent


def python_step(memory_dir: Path, code: str) -> None:
    script = f"""
import json, sys
sys.path.insert(0, 'core')
from pathlib import Path
from framework.agents.queen import memory_log
dir = Path({str(memory_dir)!r})
{code}
"""
    subprocess.run(
        ["uv", "run", "--project", str(UPSTREAM), "python", "-c", script],
        cwd=UPSTREAM, check=True,
    )


def main() -> int:
    with tempfile.TemporaryDirectory(prefix="mig-memory-") as temp:
        memory_dir = Path(temp) / "memories"
        python_step(
            memory_dir,
            "memory_log.write(dir, 'notes.md', '# Notes\\nhello from python\\n', author='alice', reason='seed')\n"
            "print('python wrote notes.md')",
        )
        subprocess.run(
            ["cargo", "run", "-q", "-p", "hive-memory", "--example",
             "memory_log_roundtrip", "--", str(memory_dir)],
            cwd=ROOT / "rust", check=True,
        )
        python_step(
            memory_dir,
            "text = memory_log.author_of((dir / 'rust.md').read_text())\n"
            "assert text == 'queen', text\n"
            "lines = [json.loads(line) for line in (dir / 'log.jsonl').read_text().splitlines() if line.strip()]\n"
            "assert any(entry['file'] == 'rust.md' and entry['author'] == 'queen' for entry in lines), lines\n"
            "print('python read-back ok:', len(lines), 'entries')",
        )
    print("mig-memory-roundtrip: PASS")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
