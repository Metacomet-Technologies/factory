#!/usr/bin/env python3
"""Fail closed on non-additive v1 contracts and rewritten/destructive SQL.

Compare with DE-19 and the change's base, so later additions become protected
too. Runtime contract/migration tests run in the rust group. This is a
conservative release guard, not a proof about arbitrary Rust handler behavior.
"""
import json
import os
from pathlib import Path
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parent.parent
BASELINE = "48d79d7f277d4c211a92a32da164456e7061157d"
DOC_KEYS = {"description", "summary", "example", "examples", "title", "externalDocs"}
EXTENSIBLE = {"paths", "schemas", "properties", "responses", "content", "headers", "securitySchemes"}


def contract(old, new, path=()):
    if isinstance(old, dict):
        if not isinstance(new, dict):
            raise ValueError(f"{'/'.join(path)} changed type")
        for key, value in old.items():
            if key in DOC_KEYS or path[-1:] == ("info",) and key == "version":
                continue
            if key not in new:
                raise ValueError(f"{'/'.join((*path, key))} removed")
            contract(value, new[key], (*path, key))
        added = set(new) - set(old) - DOC_KEYS
        if not (path and path[-1] in EXTENSIBLE) and added:
            raise ValueError(f"{'/'.join(path)} added contract constraints: {sorted(added)}")
    elif isinstance(old, list) and path[-1:] == ("parameters",):
        existing = {(p.get("in"), p.get("name")): p for p in old}
        current = {(p.get("in"), p.get("name")): p for p in new}
        for key, value in existing.items():
            if key not in current:
                raise ValueError(f"{path}: parameter {key} removed")
            contract(value, current[key], (*path, str(key)))
        for key in current.keys() - existing.keys():
            if current[key].get("required"):
                raise ValueError(f"{path}: new required parameter {key}")
    elif old != new:
        raise ValueError(f"{'/'.join(path)} changed from {old!r} to {new!r}")


def additive_sql(sql):
    sql = re.sub(r"--[^\n]*|/\*.*?\*/", "", sql, flags=re.S)
    # New migrations may create tables/indexes or add nullable/defaulted columns.
    # Rebuilds, data rewrites, triggers and opaque scripts require an explicit
    # versioned rollout rather than silently weakening this guard.
    for statement in sql.split(";"):
        statement = statement.strip()
        if not statement:
            continue
        if re.match(r"CREATE\s+TABLE\b|CREATE\s+INDEX\b", statement, re.I):
            continue
        if re.match(r"ALTER\s+TABLE\s+\w+\s+ADD\s+(?:COLUMN\s+)?\w+\s+", statement, re.I):
            if re.search(r"\b(PRIMARY|UNIQUE|REFERENCES|CHECK)\b", statement, re.I):
                raise ValueError("New column constrains old rows")
            if re.search(r"\bNOT\s+NULL\b", statement, re.I) and not re.search(r"\bDEFAULT\s+(?:[-+]?\d+\b|'(?:[^']|'')*')", statement, re.I):
                raise ValueError("NOT NULL column needs a non-NULL default")
            continue
        raise ValueError(f"Non-additive SQL: {statement[:100]}")


def relay_contract(old, new):
    routes = lambda text: set(re.findall(r'\.route\(\s*"([^"]+)"\s*,\s*(get|post|put|delete|patch)\(', text))
    if not routes(old) <= routes(new):
        raise ValueError("Existing relay route/method removed or changed")
    # Keep existing wire fields/types and serde annotations; new optional fields
    # are allowed. End-to-end relay tests cover the actual serialized responses.
    structs = lambda text: dict(re.findall(r"(?:pub\s+)?struct\s+(\w+)(?:<[^{}]+>)?\s*\{([^{}]*)\}", text, re.S))
    before, after = structs(old), structs(new)
    for name, body in before.items():
        if "pub " not in body and "Deserialize" not in old[max(0, old.find("struct " + name) - 150):old.find("struct " + name)]:
            continue
        if name not in after:
            raise ValueError(f"Relay type {name} removed")
        fields = lambda text: dict(re.findall(r"(?:pub\s+)?(\w+)\s*:\s*([^,\n]+)", text))
        a, b = fields(body), fields(after[name])
        for field, value in a.items():
            if b.get(field) != value:
                raise ValueError(f"Relay field {name}.{field} removed or changed")
        for field in b.keys() - a.keys():
            if not b[field].strip().startswith("Option<"):
                raise ValueError(f"Relay field {name}.{field} must be optional")
        if re.findall(r"#\[serde\([^\n]+", body) != re.findall(r"#\[serde\([^\n]+", after[name]):
            raise ValueError(f"Relay serialization annotations changed: {name}")


def git(*args):
    return subprocess.check_output(["git", *args], cwd=ROOT, text=True).strip()


def check(base):
    paths = git("ls-tree", "-r", "--name-only", base).splitlines()
    for name in ("factory-api/openapi.json", "meter/openapi.json"):
        contract(json.loads(git("show", f"{base}:{name}")), json.loads((ROOT / name).read_text()), (name,))
    roots = ("factory-api/", "meter/", "relay-pull/", "factory-db/")
    old_sql = {p for p in paths if p.startswith(roots) and p.endswith(".sql")}
    for name in old_sql:
        original = subprocess.check_output(["git", "show", f"{base}:{name}"], cwd=ROOT)
        if not (ROOT / name).is_file() or (ROOT / name).read_bytes() != original:
            raise ValueError(f"Historical SQL must remain immutable: {name}")
    current = {str(p.relative_to(ROOT)) for root in roots for p in (ROOT / root).rglob("*.sql")}
    for name in current - old_sql:
        additive_sql((ROOT / name).read_text())
    for name in ("relay-pull/src/api.rs", "relay-pull/src/lib.rs", "relay-pull/src/dispatch.rs", "relay-pull/src/store.rs"):
        relay_contract(git("show", f"{base}:{name}"), (ROOT / name).read_text())


def main():
    try:
        bases = {BASELINE}
        base = os.environ.get("COMPAT_BASE") or git("merge-base", "HEAD", "origin/main")
        if base == git("rev-parse", "HEAD"):
            base = git("rev-parse", "HEAD^")
        if subprocess.run(["git", "merge-base", "--is-ancestor", BASELINE, base], cwd=ROOT).returncode == 0:
            bases.add(base)
        for base in sorted(bases):
            check(base)
        print("compat: OpenAPI, relay routes/wire types and immutable/additive SQL passed")
    except (ValueError, OSError, subprocess.CalledProcessError) as error:
        sys.exit(f"Compatibility check failed: {error}. Full git history is required; fetch origin/main if missing.")


if __name__ == "__main__":
    main()
