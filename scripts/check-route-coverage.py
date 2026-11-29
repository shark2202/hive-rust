#!/usr/bin/env python3
"""Compare implemented axum routes with contracts/openapi.json.

Reads `route("<path>", <method-chain>)` calls under rust/crates/hive-server*,
normalizes `{param}` to `{}`, and reports coverage per method+path. The scan is
intentionally source-based: axum does not expose its route table, and this is a
coverage signal, not a substitute for the verifier's semantic checks.
"""
from __future__ import annotations

import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OPENAPI = ROOT / "contracts" / "openapi.json"
CRATES = sorted(ROOT.glob("rust/crates/hive-server*/src"))

METHODS = ("get", "post", "put", "patch", "delete", "head", "options")


def norm(path: str) -> str:
    return re.sub(r"\{[^}]+\}", "{}", path)


def implemented() -> set[tuple[str, str]]:
    found: set[tuple[str, str]] = set()
    for crate in CRATES:
        for path in crate.rglob("*.rs"):
            text = path.read_text(errors="replace")
            # Split on `.route(` so a chained method router
            # (`get(a).post(b).delete(c)`) is scanned as one segment.
            for segment in text.split(".route(")[1:]:
                end = segment.find(".route(")
                if end >= 0:
                    segment = segment[:end]
                path_match = re.search(r'"([^"]+)"', segment)
                if not path_match:
                    continue
                route_path = norm(path_match.group(1))
                for method in METHODS:
                    if re.search(rf"\b{method}\s*\(", segment):
                        found.add((method.upper(), route_path))
    return found


def main() -> int:
    spec = json.loads(OPENAPI.read_text())
    expected = {
        (method.upper(), norm(path))
        for path, item in spec.get("paths", {}).items()
        for method in item
        if method.lower() in METHODS
    }
    got = implemented()
    covered = expected & got
    missing = sorted(expected - got)
    extra = sorted(got - expected)
    print(f"operations: {len(covered)}/{len(expected)} covered")
    if missing:
        print("missing (first 40):")
        for method, path in missing[:40]:
            print(f"  {method:6} {path}")
    if extra:
        print("not in OpenAPI (first 20):")
        for method, path in extra[:20]:
            print(f"  {method:6} {path}")
    return 0 if len(covered) == len(expected) else 1


if __name__ == "__main__":
    sys.exit(main())
