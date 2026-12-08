"""Generates python/wayfarer/types.py, the TypedDicts of the requests and
results, from the JSON Schemas in the repository's schema/ directory.

    python scripts/generate_types.py           # rewrite types.py
    python scripts/generate_types.py --check   # fail if types.py is stale

The tests run the check, so a change to schema/ (regenerated from the Rust
types with UPDATE_SCHEMA=1) shows up here too.

A definition that appears in several schemas with different shapes (a
request's and a result's view of one type) is merged: every property of
either, required only where both require it.
"""

from __future__ import annotations

import argparse
import json
import keyword
import re
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
SCHEMA_DIR = HERE.parent.parent / "schema"
OUTPUT = HERE.parent / "python" / "wayfarer" / "types.py"

HEADER = '''"""TypedDicts of Wayfarer's requests and results.

Generated from the JSON Schemas in the repository's ``schema/`` directory by
``wayfarer-python/scripts/generate_types.py``; do not edit by hand.

Each schema's root type is here under its Rust name (``RouteWorkflowRequest``)
and under the schema file's name (``RouteRequest`` for
``route-request.json``). Keys are camelCase and enum values snake_case, as on
the wire. Fields the schema does not require are ``NotRequired``; the engine
fills in their defaults.
"""

# ruff: noqa: E501
# No `from __future__ import annotations`: TypedDict reads Required and
# NotRequired at run time (`__required_keys__`) only from evaluated
# annotations, so names defined further down are quoted instead.
import sys
from typing import Any, Literal, Union

if sys.version_info >= (3, 11):
    from typing import NotRequired, Required, TypedDict
else:  # pragma: no cover
    from typing_extensions import NotRequired, Required, TypedDict

'''


def pascal(name: str) -> str:
    return "".join(part[:1].upper() + part[1:] for part in re.split(r"[-_\s]+", name) if part)


class Generator:
    def __init__(self) -> None:
        self.defs: dict[str, dict] = {}
        self.order: list[str] = []
        self.aliases: list[tuple[str, str]] = []
        self.out: list[str] = []
        self.emitted: set[str] = set()

    # Collect -----------------------------------------------------------------

    def add_def(self, name: str, schema: dict) -> None:
        schema = {k: v for k, v in schema.items() if k not in ("$defs", "$schema", "title")}
        if name not in self.defs:
            self.defs[name] = schema
            self.order.append(name)
            return
        old = self.defs[name]
        if old == schema:
            return
        if "properties" in old and "properties" in schema:
            properties = dict(old["properties"])
            for key, value in schema["properties"].items():
                properties.setdefault(key, value)
            merged = dict(old)
            merged["properties"] = properties
            merged["required"] = sorted(
                set(old.get("required", [])) & set(schema.get("required", []))
            )
            self.defs[name] = merged
        # Otherwise (enums with different descriptions) the first one stays.

    def load(self, directory: Path) -> None:
        for path in sorted(directory.glob("*.json")):
            schema = json.loads(path.read_text(encoding="utf-8"))
            for name, definition in schema.get("$defs", {}).items():
                self.add_def(name, definition)
            title = schema["title"]
            self.add_def(title, schema)
            alias = pascal(path.stem)
            if alias != title:
                self.aliases.append((alias, title))

    # Types -------------------------------------------------------------------

    def ref(self, schema: dict) -> str:
        return schema["$ref"].rsplit("/", 1)[-1]

    def type_of(self, schema: dict | bool, context: str) -> str:
        """A type expression for ``schema``, with bare names (``emit``
        quotes them, so they may be defined later in the module)."""
        if schema is True or schema == {}:
            return "Any"
        assert isinstance(schema, dict)
        if "$ref" in schema:
            return self.ref(schema)
        if "const" in schema:
            return f"Literal[{json.dumps(schema['const'])}]"
        if "enum" in schema:
            values = ", ".join(json.dumps(v) for v in schema["enum"] if v is not None)
            literal = f"Literal[{values}]"
            return f"Union[{literal}, None]" if None in schema["enum"] else literal
        for key in ("oneOf", "anyOf"):
            if key in schema:
                members = [
                    self.type_of(member, f"{context}Variant{index}")
                    for index, member in enumerate(schema[key])
                ]
                return self.union(members)
        if "allOf" in schema and len(schema["allOf"]) == 1:
            return self.type_of(schema["allOf"][0], context)
        kind = schema.get("type")
        if isinstance(kind, list):
            members = [self.type_of({**schema, "type": k}, context) for k in kind]
            return self.union(members)
        if kind == "string":
            return "str"
        if kind == "integer":
            return "int"
        if kind == "number":
            return "float"
        if kind == "boolean":
            return "bool"
        if kind == "null":
            return "None"
        if kind == "array":
            items = schema.get("items", True)
            return f"list[{self.type_of(items, context + 'Item')}]"
        if kind == "object" or "properties" in schema:
            if schema.get("properties"):
                self.inline(context, schema)
                return context
            values = schema.get("additionalProperties")
            if isinstance(values, dict):
                return f"dict[str, {self.type_of(values, context + 'Value')}]"
            patterns = schema.get("patternProperties")
            if patterns:
                (value,) = patterns.values()
                return f"dict[str, {self.type_of(value, context + 'Value')}]"
            return "dict[str, Any]"
        return "Any"

    def union(self, members: list[str]) -> str:
        unique: list[str] = []
        for member in members:
            if member not in unique:
                unique.append(member)
        literals = [m for m in unique if m.startswith("Literal[")]
        others = [m for m in unique if not m.startswith("Literal[")]
        if len(literals) > 1:
            merged = "Literal[" + ", ".join(m[len("Literal[") : -1] for m in literals) + "]"
            unique = [merged, *others]
        if len(unique) == 1:
            return unique[0]
        return "Union[" + ", ".join(unique) + "]"

    # Output ------------------------------------------------------------------

    def inline(self, name: str, schema: dict) -> None:
        if name not in self.defs:
            self.defs[name] = schema
        self.emit(name)

    def docstring(self, schema: dict, indent: str) -> list[str]:
        description = (schema.get("description") or "").strip()
        if not description:
            return []
        first = description.split("\n\n", 1)[0].replace('"""', "'''").replace("\\", "\\\\")
        lines = first.splitlines()
        if len(lines) == 1:
            return [f'{indent}"""{lines[0]}"""']
        return [
            f'{indent}"""{lines[0]}',
            *(f"{indent}{line}" for line in lines[1:]),
            f'{indent}"""',
        ]

    def emit(self, name: str) -> None:
        if name in self.emitted:
            return
        self.emitted.add(name)
        schema = self.defs[name]
        if schema.get("properties"):
            required = set(schema.get("required", []))
            fields = []
            for key, value in schema["properties"].items():
                annotation = self.type_of(value, name + pascal(key))
                wrapper = "Required" if key in required else "NotRequired"
                fields.append((key, quote_names(f"{wrapper}[{annotation}]")))
            if all(key.isidentifier() and not keyword.iskeyword(key) for key, _ in fields):
                lines = [f"class {name}(TypedDict, total=False):"]
                lines += self.docstring(schema, "    ")
                lines += [f"    {key}: {annotation}" for key, annotation in fields]
            else:
                lines = [f"{name} = TypedDict("]
                lines.append(f"    {json.dumps(name)},")
                lines.append("    {")
                lines += [f"        {json.dumps(key)}: {annotation}," for key, annotation in fields]
                lines.append("    },")
                lines.append("    total=False,")
                lines.append(")")
        else:
            expression = self.type_of(schema, name)
            lines = [f"{name} = {quote_names(expression)}"]
        self.out.append("\n".join(lines))

    def render(self) -> str:
        for name in list(self.order):
            self.emit(name)
        body = "\n\n\n".join(self.out)
        aliases = "\n".join(f"{alias} = {title}" for alias, title in self.aliases)
        names = sorted(self.emitted | {alias for alias, _ in self.aliases})
        exports = "__all__ = [\n" + "".join(f'    "{n}",\n' for n in names) + "]\n"
        return (
            HEADER
            + exports
            + "\n\n"
            + body
            + "\n\n\n# The schema files' names for their root types.\n"
            + aliases
            + "\n"
        )


def quote_names(expression: str) -> str:
    """Quotes the defined names in an alias's expression, so aliases may
    refer to classes defined later in the module."""
    builtin = {
        "Any",
        "Literal",
        "Union",
        "None",
        "str",
        "int",
        "float",
        "bool",
        "list",
        "dict",
        "Required",
        "NotRequired",
    }

    def replace(match: re.Match[str]) -> str:
        word = match.group(0)
        return word if word in builtin else f'"{word}"'

    # Literal values are JSON strings; leave quoted text alone.
    parts = re.split(r'("(?:[^"\\]|\\.)*")', expression)
    return "".join(
        part if part.startswith('"') else re.sub(r"\b[A-Za-z_][A-Za-z0-9_]*\b", replace, part)
        for part in parts
    )


def generate(directory: Path = SCHEMA_DIR) -> str:
    generator = Generator()
    generator.load(directory)
    return generator.render()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--check", action="store_true", help="fail if types.py is stale")
    args = parser.parse_args()
    text = generate()
    if args.check:
        if OUTPUT.read_text(encoding="utf-8") != text:
            print(f"{OUTPUT} is stale: run scripts/generate_types.py", file=sys.stderr)
            return 1
        return 0
    OUTPUT.write_text(text, encoding="utf-8")
    return 0


if __name__ == "__main__":
    sys.exit(main())
