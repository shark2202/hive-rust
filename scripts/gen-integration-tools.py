#!/usr/bin/env python3
"""Generate contracts/integration-tools.json from the upstream Python tools tree.

Trace: TOOL-01 (G5). Reference: `tools/src/aden_tools/**` and the Go port's
`go_hive/go-hive/internal/tools/integrations/gen_catalog.py`.

No imports of the upstream package: the sources are parsed with ``ast`` so the
catalog stays traceable to the exact upstream commit without booting Python
dependencies. Every ``@mcp.tool()``-decorated function becomes one *action*;
its positional parameters, JSON types, defaults and the first docstring
paragraph are captured verbatim (whitespace-normalised).

Usage (from the hive_rust repository root):
    uv run --no-project python scripts/gen-integration-tools.py [--check]

``--check`` exits non-zero when the checked-in contract differs from the
regenerated one (CI/parity gate).
"""

from __future__ import annotations

import ast
import json
import re
import subprocess
import sys
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parent.parent
REPO_ROOT = ROOT.parent  # /Users/mac/hive
TOOLS_SRC = REPO_ROOT / "tools" / "src"
OUT = ROOT / "contracts" / "integration-tools.json"

# Actions that cannot be ported without a native dependency. Recorded here so
# the gap is explicit in the contract instead of silently missing (R-021).
EXCLUDED_ACTIONS: dict[str, dict[str, str]] = {
    "csv_tool": {"csv_sql": "DuckDB-backed; needs a native DuckDB dependency"},
}

TYPE_MAP = {
    "str": "string",
    "int": "integer",
    "float": "number",
    "bool": "boolean",
    "list": "array",
    "dict": "object",
    "List": "array",
    "Dict": "object",
    "Any": "object",
}


def json_type(annotation: str) -> str:
    """Map a Python annotation to the first JSON-schema type in its union."""
    text = (annotation or "").strip()
    if not text:
        return "string"
    if text.startswith("Optional[") and text.endswith("]"):
        text = text[len("Optional[") : -1]
    if "|" in text:
        parts = [p.strip() for p in text.split("|") if p.strip() not in ("None",)]
        text = parts[0] if parts else "str"
    if text.startswith(("list[", "List[", "Sequence[", "tuple[", "Tuple[")):
        return "array"
    if text.startswith(("dict[", "Dict[", "Mapping[")):
        return "object"
    base = text.split("[", 1)[0]
    return TYPE_MAP.get(base, "string")


def clean_doc(text: str, limit: int = 400) -> str:
    """First docstring paragraph, whitespace-normalised and capped."""
    lines = [ln.strip() for ln in (text or "").strip().splitlines()]
    para: list[str] = []
    for ln in lines:
        if not ln and para:
            break
        if ln:
            para.append(ln)
    joined = re.sub(r"\s+", " ", " ".join(para)).strip()
    if len(joined) > limit:
        joined = joined[: limit - 3].rstrip() + "..."
    return joined


def module_constants(tree: ast.Module) -> dict[str, Any]:
    """Top-level ``NAME = <literal>`` assignments in one module."""
    constants: dict[str, Any] = {}
    for node in tree.body:
        if (
            isinstance(node, ast.Assign)
            and len(node.targets) == 1
            and isinstance(node.targets[0], ast.Name)
        ):
            try:
                constants[node.targets[0].id] = ast.literal_eval(node.value)
            except (ValueError, SyntaxError):
                continue
    return constants


def literal_default(node: ast.AST | None, constants: dict[str, Any] | None = None) -> Any:
    """Best-effort literal for a default value; ``None`` means required.

    Module-level constants used as defaults (e.g. ``timeout: int =
    DEFAULT_TIMEOUT``) are resolved so the contract carries what FastMCP
    exposes to the model, not a Python source expression.
    """
    if node is None:
        return None
    if isinstance(node, ast.Name) and constants and node.id in constants:
        return constants[node.id]
    try:
        return ast.literal_eval(node)
    except (ValueError, SyntaxError):
        return {"__python__": ast.unparse(node)}


def has_default_marker(node: ast.AST | None) -> bool:
    return node is not None


def collect_actions() -> tuple[list[dict[str, Any]], list[dict[str, str]], int]:
    """Collect actions, keeping the first definition of every tool name.

    Upstream registers some names twice (a factory stub in one file plus the
    real implementation, or a re-export). Downstream tool names are unique, so
    the catalog keeps the first definition and records every later one in
    ``excluded`` with the reason, rather than silently shadowing it.
    """
    actions: dict[str, dict[str, Any]] = {}
    excluded: list[dict[str, str]] = []
    entries = 0
    for path in sorted(TOOLS_SRC.rglob("*.py")):
        if "__pycache__" in path.parts:
            continue
        rel = path.relative_to(REPO_ROOT).as_posix()
        try:
            tree = ast.parse(path.read_text(encoding="utf-8"))
        except (SyntaxError, UnicodeDecodeError):
            continue
        constants = module_constants(tree)
        for node in ast.walk(tree):
            if not isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                continue
            decorators = [ast.unparse(d) for d in node.decorator_list]
            if not any("mcp.tool" in d for d in decorators):
                continue
            entries += 1
            module = path.parent.name
            reason = EXCLUDED_ACTIONS.get(module, {}).get(node.name)
            if reason:
                excluded.append(
                    {"module": module, "name": node.name, "source": rel, "reason": reason}
                )
                continue
            if node.name in actions:
                excluded.append(
                    {
                        "module": module,
                        "name": node.name,
                        "source": rel,
                        "reason": "duplicate tool name; the first definition wins",
                    }
                )
                continue
            positional = node.args.posonlyargs + node.args.args
            defaults: list[ast.AST | None] = [None] * (
                len(positional) - len(node.args.defaults)
            ) + list(node.args.defaults)
            params: list[dict[str, Any]] = []
            for arg, default in zip(positional, defaults):
                if arg.arg in ("self", "cls"):
                    continue
                annotation = ast.unparse(arg.annotation) if arg.annotation else ""
                value = literal_default(default, constants)
                params.append(
                    {
                        "name": arg.arg,
                        "type": json_type(annotation),
                        "annotation": annotation,
                        "required": not has_default_marker(default),
                        "default": value,
                    }
                )
            returns = ast.unparse(node.returns) if node.returns else ""
            actions[node.name] = {
                "module": module,
                "source": rel,
                "name": node.name,
                "description": clean_doc(ast.get_docstring(node) or ""),
                "returns": returns,
                "params": params,
            }
    ordered = sorted(actions.values(), key=lambda a: (a["module"], a["name"]))
    excluded.sort(key=lambda a: (a["module"], a["name"]))
    return ordered, excluded, entries


def git_commit(repo: Path) -> str:
    try:
        return subprocess.run(
            ["git", "-C", str(repo), "rev-parse", "HEAD"],
            check=True,
            capture_output=True,
            text=True,
        ).stdout.strip()
    except (subprocess.CalledProcessError, FileNotFoundError):
        return "unknown"


def build_contract() -> dict[str, Any]:
    actions, excluded, entries = collect_actions()
    modules = sorted({a["module"] for a in actions})
    files = sorted({a["source"] for a in actions})
    return {
        "schema": "hive-rust/integration-tools@1",
        "trace": "TOOL-01",
        "reference": {
            "path": "tools/src",
            "commit": git_commit(REPO_ROOT),
            "parity_source": "Python (ADR-003)",
        },
        "statistics": {
            "modules": len(modules),
            "actions": len(actions),
            "files": len(files),
            "entries": entries,
            "excluded": len(excluded),
        },
        "excluded": excluded,
        "tools": actions,
    }


def main() -> int:
    contract = build_contract()
    rendered = json.dumps(contract, indent=2, ensure_ascii=False, sort_keys=False) + "\n"
    if "--check" in sys.argv:
        current = OUT.read_text(encoding="utf-8") if OUT.exists() else ""
        if not current:
            print(f"integration-tools contract is missing: {OUT}", file=sys.stderr)
            return 1
        # The embedded commit is informational: the monorepo HEAD moves with
        # unrelated commits, so staleness is judged on the parsed content.
        checked = json.loads(current)
        regenerated = json.loads(rendered)
        checked_commit = (checked.get("reference") or {}).get("commit")
        regenerated_commit = (regenerated.get("reference") or {}).get("commit")
        for doc in (checked, regenerated):
            if isinstance(doc.get("reference"), dict):
                doc["reference"]["commit"] = ""
        if checked != regenerated:
            print(f"integration-tools contract is stale: {OUT}", file=sys.stderr)
            print("run: uv run --no-project python scripts/gen-integration-tools.py", file=sys.stderr)
            return 1
        if checked_commit != regenerated_commit:
            print(
                f"integration-tools contract: up to date (reference commit "
                f"{checked_commit}, upstream now {regenerated_commit})"
            )
        else:
            print("integration-tools contract: up to date")
        return 0
    OUT.write_text(rendered, encoding="utf-8")
    stats = contract["statistics"]
    print(
        f"wrote {OUT} ({stats['modules']} modules, {stats['actions']} actions, "
        f"{stats['files']} files, {stats['excluded']} excluded)"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
