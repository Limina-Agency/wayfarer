#!/usr/bin/env python3
"""Generates types/schema.d.ts, the TypeScript request and result types of
the module's calls, from the JSON Schemas in schema/ (FFI-10).

    python3 wayfarer-wasm/types/generate.py          # rewrite the file
    python3 wayfarer-wasm/types/generate.py --check  # fail if it is stale

The schemas of the calls are merged into one: their definitions are shared
(the same Rust types), except where a request's form of a type differs from
a result's (serde defaults make a field optional on the way in), which keep
the request's name and get an `Output` suffix in results. The merged schema
goes through json-schema-to-typescript (run with npx, pinned below).
"""

import json
import os
import re
import subprocess
import sys
import tempfile

JSON2TS = "json-schema-to-typescript@16.0.0"

HERE = os.path.dirname(os.path.abspath(__file__))
SCHEMA = os.path.join(HERE, "..", "..", "schema")
OUTPUT = os.path.join(HERE, "schema.d.ts")

# The schemas of the module's calls: requests first, so a type both use is
# named after its request form.
REQUESTS = [
    "route-request",
    "matrix-request",
    "nearest-request",
    "optimize-trip-request",
    "isochrone-request",
    "area-isochrone-request",
    "snap-request",
    "map-match-request",
    "project-request",
]
RESULTS = [
    "route-result",
    "matrix-result",
    "nearest-result",
    "optimize-trip-result",
    "isochrone-result",
    "area-isochrone-result",
    "snap-result",
    "map-match-result",
    "project-result",
]

HEADER = """\
// The request and result types of the module's calls, generated from the
// JSON Schemas in schema/ by types/generate.py. Do not edit.
"""


def rename_refs(node, renames):
    """Points every `$ref` to a renamed definition at its new name."""
    if isinstance(node, dict):
        ref = node.get("$ref")
        if isinstance(ref, str) and ref.startswith("#/$defs/"):
            name = ref[len("#/$defs/"):]
            if name in renames:
                node["$ref"] = "#/$defs/" + renames[name]
        for value in node.values():
            rename_refs(value, renames)
    elif isinstance(node, list):
        for value in node:
            rename_refs(value, renames)


def wrap_extended_refs(node):
    """Moves a `$ref` that has sibling keywords (a field's own description
    or default) into an `allOf`, so the field's type is the definition's
    named type, not a numbered copy of it."""
    if isinstance(node, dict):
        for value in node.values():
            wrap_extended_refs(value)
        if "$ref" in node and len(node) > 1:
            node["allOf"] = [{"$ref": node.pop("$ref")}]
    elif isinstance(node, list):
        for value in node:
            wrap_extended_refs(value)


def merged_schema():
    defs = {}
    roots = []
    for name in REQUESTS + RESULTS:
        with open(os.path.join(SCHEMA, name + ".json"), encoding="utf-8") as f:
            schema = json.load(f)
        own = schema.pop("$defs", {})
        renames = {}
        for key, value in own.items():
            if key in defs and defs[key] != value:
                renames[key] = key + "Output"
        rename_refs(own, renames)
        rename_refs(schema, renames)
        for key, value in own.items():
            key = renames.get(key, key)
            if key in defs and defs[key] != value:
                sys.exit(f"error: {name}: two different definitions named {key}")
            defs[key] = value
        title = schema.pop("title")
        schema.pop("$schema", None)
        if title in defs:
            sys.exit(f"error: {name}: {title} is also a definition")
        defs[title] = schema
        roots.append(title)
    wrap_extended_refs(defs)
    return {
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "WayfarerSchemaTypes",
        "type": "object",
        "properties": {title: {"$ref": "#/$defs/" + title} for title in roots},
        "additionalProperties": False,
        "$defs": defs,
    }


def generate():
    with tempfile.TemporaryDirectory() as work:
        source = os.path.join(work, "wayfarer.json")
        with open(source, "w", encoding="utf-8") as f:
            json.dump(merged_schema(), f, indent=2)
        output = os.path.join(work, "schema.d.ts")
        subprocess.run(
            [
                "npx",
                "--yes",
                JSON2TS,
                "--input",
                source,
                "--output",
                output,
                "--bannerComment",
                "",
                "--additionalProperties",
                "false",
                "--unreachableDefinitions",
            ],
            check=True,
        )
        with open(output, encoding="utf-8") as f:
            text = f.read()
    # The wrapper type exists only to reach every root; drop it.
    start = text.find("export interface WayfarerSchemaTypes {")
    if start >= 0:
        end = text.index("\n}\n", start) + 3
        text = text[:start] + text[end:]
    # json-schema-to-typescript notes where each definition came from;
    # here that is always the merged wrapper.
    text = re.sub(
        r"(?:\n \*)?\n \* This interface was referenced by `WayfarerSchemaTypes`'s JSON-Schema"
        r"\n \* via the `definition` \"[A-Za-z0-9]+\".",
        "",
        text,
    )
    text = re.sub(r"/\*\*\n \*/\n", "", text)
    return HEADER + "\n" + text.lstrip("\n")


def main():
    text = generate()
    if "--check" in sys.argv[1:]:
        with open(OUTPUT, encoding="utf-8") as f:
            if f.read() != text:
                sys.exit(
                    "error: wayfarer-wasm/types/schema.d.ts is stale; run "
                    "python3 wayfarer-wasm/types/generate.py and commit it"
                )
        return
    with open(OUTPUT, "w", encoding="utf-8") as f:
        f.write(text)


if __name__ == "__main__":
    main()
