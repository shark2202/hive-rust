#!/usr/bin/env python3
"""Generate the credential-spec catalog from the upstream Python sources.

Trace: G5/TOOL-04, MIG-03. Upstream: `tools/src/aden_tools/credentials/*.py`
(`CREDENTIAL_SPECS` built from `CredentialSpec(...)` calls).

Outputs:
- `contracts/credential-specs.json` — machine-readable catalog (source of truth)
- `rust/crates/hive-credentials/src/specs_generated.rs` — static table for the
  Rust crates (`hive-cli` browse/inspect, server credentials endpoint)

Usage (from the hive_rust repository root):
    uv run --no-project python scripts/gen-credential-specs.py [--check]
"""

from __future__ import annotations

import ast
import json
import sys
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parent.parent
REPO_ROOT = ROOT.parent
CREDS_ROOT = REPO_ROOT / "tools" / "src" / "aden_tools" / "credentials"
JSON_OUT = ROOT / "contracts" / "credential-specs.json"
RUST_OUT = ROOT / "rust" / "crates" / "hive-credentials" / "src" / "specs_generated.rs"

# CredentialSpec fields in upstream dataclass order (defaults applied).
FIELDS: list[tuple[str, Any]] = [
    ("env_var", ""),
    ("tools", []),
    ("node_types", []),
    ("required", True),
    ("startup_required", False),
    ("help_url", ""),
    ("description", ""),
    ("aden_supported", False),
    ("aden_provider_name", ""),
    ("direct_api_key_supported", True),
    ("api_key_instructions", ""),
    ("health_check_endpoint", ""),
    ("health_check_method", "GET"),
    ("credential_id", ""),
    ("credential_key", "access_token"),
    ("credential_group", ""),
]

SKIP = {"__init__.py", "base.py", "browser.py", "health_check.py"}


def module_constants(tree: ast.Module) -> dict[str, Any]:
    constants: dict[str, Any] = {}
    for node in tree.body:
        if isinstance(node, ast.Assign) and len(node.targets) == 1 and isinstance(
            node.targets[0], ast.Name
        ):
            try:
                constants[node.targets[0].id] = ast.literal_eval(node.value)
            except (ValueError, SyntaxError):
                continue
    return constants


def literal(node: ast.AST | None, default: Any, constants: dict[str, Any] | None = None) -> Any:
    if node is None:
        return default
    if isinstance(node, ast.Name) and constants and node.id in constants:
        return constants[node.id]
    try:
        return ast.literal_eval(node)
    except (ValueError, SyntaxError):
        return default


def imported_modules() -> set[str]:
    """Modules merged by `credentials/__init__.py` (`from .x import ...`)."""
    init = (CREDS_ROOT / "__init__.py").read_text(encoding="utf-8")
    modules: set[str] = set()
    for line in init.splitlines():
        line = line.strip()
        if line.startswith("from .") and " import " in line:
            module = line[len("from .") :].split(" import ", 1)[0].strip()
            if module and not module.startswith(("base", "health_check", "browser")):
                modules.add(module)
    return modules


def collect() -> list[dict[str, Any]]:
    specs: dict[str, dict[str, Any]] = {}
    merged = imported_modules()
    for path in sorted(CREDS_ROOT.glob("*.py")):
        if path.name in SKIP or path.stem not in merged:
            continue
        try:
            tree = ast.parse(path.read_text(encoding="utf-8"))
        except (SyntaxError, UnicodeDecodeError):
            continue
        module = path.stem
        constants = module_constants(tree)
        for node in ast.walk(tree):
            if not isinstance(node, ast.Assign):
                continue
            target = node.targets[0] if node.targets else None
            if not isinstance(target, ast.Name) or not target.id.endswith("_CREDENTIALS"):
                continue
            value = node.value
            if isinstance(value, ast.Call) and getattr(value.func, "id", "") == "dict":
                entries = []
                for keyword in value.keywords:
                    entries.append((keyword.arg, keyword.value))
            elif isinstance(value, ast.Dict):
                entries = list(zip(value.keys, value.values))
            else:
                continue
            for key_node, spec_node in entries:
                if not isinstance(key_node, ast.Constant) or not isinstance(spec_node, ast.Call):
                    continue
                name = key_node.value
                if getattr(spec_node.func, "id", "") != "CredentialSpec":
                    continue
                kwargs = {kw.arg: kw.value for kw in spec_node.keywords}
                spec = {"name": name, "module": module}
                for field, default in FIELDS:
                    value = literal(kwargs.get(field), default, constants)
                    # `None` is meaningful for the optional fields; keep it.
                    if value is None and field not in (
                        "aden_provider_name",
                        "health_check_endpoint",
                        "health_check_method",
                        "credential_group",
                    ):
                        value = default
                    spec[field] = value
                spec.setdefault("credential_id", name)
                specs[name] = spec
    return [specs[key] for key in sorted(specs)]


def render_json(specs: list[dict[str, Any]]) -> str:
    document = {
        "schema": "hive-rust/credential-specs@1",
        "reference": "tools/src/aden_tools/credentials/*.py",
        "count": len(specs),
        "specs": specs,
    }
    return json.dumps(document, indent=2, ensure_ascii=False) + "\n"


def rust_str(value: str) -> str:
    return json.dumps(value, ensure_ascii=False)


def render_rust(specs: list[dict[str, Any]]) -> str:
    lines = [
        "// Generated by scripts/gen-credential-specs.py — do not edit.",
        "//",
        "// Trace: G5/TOOL-04, MIG-03. Upstream: tools/src/aden_tools/credentials/*.py",
        "",
        "use crate::catalog::{CredentialSpec, NamedSpec};",
        "",
        "/// Upstream `aden_tools.credentials.CREDENTIAL_SPECS` as a `NamedSpec` list.",
        "pub fn upstream_specs() -> Vec<NamedSpec> {",
        "    vec![",
    ]
    for spec in specs:
        tools = ", ".join(rust_str(item) for item in spec["tools"])
        node_types = ", ".join(rust_str(item) for item in spec["node_types"])
        lines.append("        NamedSpec::new(")
        lines.append(f"            {rust_str(spec['name'])!s},")
        lines.append("            CredentialSpec {")
        lines.append(
            f"                credential_id: Some({rust_str(spec['credential_id'])}.to_string()),"
        )
        lines.append(
            "                aden_provider_name: "
            + (
                "None,"
                if spec["aden_provider_name"] is None
                else f"Some({rust_str(spec['aden_provider_name'])}.to_string()),"
            )
        )
        lines.append(f"                description: {rust_str(spec['description'])}.to_string(),")
        lines.append(f"                env_var: {rust_str(spec['env_var'])}.to_string(),")
        lines.append(f"                help_url: {rust_str(spec['help_url'])}.to_string(),")
        lines.append(
            f"                api_key_instructions: {rust_str(spec['api_key_instructions'])}.to_string(),"
        )
        lines.append(f"                tools: vec![{tools}].into_iter().map(str::to_string).collect(),")
        lines.append(
            f"                node_types: vec![{node_types}].into_iter().map(str::to_string).collect(),"
        )
        lines.append(
            f"                aden_supported: {str(bool(spec['aden_supported'])).lower()},"
        )
        lines.append(
            "                direct_api_key_supported: "
            f"{str(bool(spec['direct_api_key_supported'])).lower()},"
        )
        lines.append(f"                credential_key: {rust_str(spec['credential_key'])}.to_string(),")
        group = spec.get("credential_group")
        lines.append(
            "                credential_group: "
            + ("None," if not group else f"Some({rust_str(group)}.to_string()),")
        )
        lines.append(
            "                health_check_endpoint: "
            + (
                "None,"
                if spec["health_check_endpoint"] is None
                else f"Some({rust_str(spec['health_check_endpoint'])}.to_string()),"
            )
        )
        lines.append(
            "                health_check_method: "
            + (
                "None,"
                if spec["health_check_method"] is None
                else f"Some({rust_str(spec['health_check_method'])}.to_string()),"
            )
        )
        lines.append(f"                required: {str(bool(spec['required'])).lower()},")
        lines.append("            },")
        lines.append("        ),")
    lines.append("    ]")
    lines.append("}")
    return "\n".join(lines) + "\n"


def main() -> int:
    specs = collect()
    json_text = render_json(specs)
    rust_text = render_rust(specs)
    if "--check" in sys.argv:
        ok = True
        if not JSON_OUT.exists() or JSON_OUT.read_text() != json_text:
            print(f"stale: {JSON_OUT}", file=sys.stderr)
            ok = False
        if not RUST_OUT.exists() or RUST_OUT.read_text() != rust_text:
            print(f"stale: {RUST_OUT}", file=sys.stderr)
            ok = False
        if ok:
            print(f"credential-specs: up to date ({len(specs)} specs)")
        return 0 if ok else 1
    JSON_OUT.write_text(json_text, encoding="utf-8")
    RUST_OUT.write_text(rust_text, encoding="utf-8")
    print(f"wrote {len(specs)} credential specs")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
