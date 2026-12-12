#!/usr/bin/env python3
"""The continent bundle workflow's job summary: wall time and peak memory of
each step (from GNU time -v), the partition's and the bundle's sizes.

    scripts/continent-summary.py WORK_DIR >> "$GITHUB_STEP_SUMMARY"
"""

import json
import pathlib
import sys

work = pathlib.Path(sys.argv[1])


def timing(step):
    path = work / f"{step}.time"
    if not path.exists():
        return None
    wall, peak_kib, code = "?", 0, "?"
    for line in path.read_text().splitlines():
        line = line.strip()
        if line.startswith("Elapsed (wall clock) time"):
            wall = line.rsplit(" ", 1)[-1]
        elif line.startswith("Maximum resident set size"):
            peak_kib = int(line.rsplit(" ", 1)[-1])
        elif line.startswith("Exit status"):
            code = line.rsplit(" ", 1)[-1]
    return wall, peak_kib / 1048576, code


def peaks(step):
    """The sampler's peaks (scripts/peak-sample.sh), in GiB: anonymous,
    file-backed, total."""
    path = work / f"{step}.peak"
    try:
        found = dict(item.split("=") for item in path.read_text().split())
    except (OSError, ValueError):
        return None
    return tuple(int(found[key]) / 1048576 for key in ["peak_anon_kib", "peak_file_kib", "peak_total_kib"])


def load(name):
    path = work / name
    try:
        return json.loads(path.read_text())
    except (OSError, ValueError):
        return None


print("## Continent bundle\n")
env = work / "steps.env"
if env.exists():
    print(f"`{env.read_text().strip()}`\n")
print("| step | wall | peak RSS (GiB) | peak anonymous | peak file-backed | exit |")
print("|---|---|---|---|---|---|")
for step in ["partition", "split", "split-read", "compile"]:
    found = timing(step)
    if found:
        wall, peak, code = found
        sampled = peaks(step)
        anon, file = (f"{sampled[0]:.2f}", f"{sampled[1]:.2f}") if sampled else ("?", "?")
        print(f"| {step} | {wall} | {peak:.2f} | {anon} | {file} | {code} |")
partition = load("partition.json")
if partition:
    report = partition["report"]
    print("\n### Partition\n")
    for key in [
        "wayCount", "nodeCount", "skeletonNodeCount", "skeletonPairCount", "partCount",
        "containerCount", "cutPairCount", "cellRunCount", "exceptionCount",
        "readMs", "locateMs", "dissectMs", "mapMs",
    ]:
        print(f"- {key}: {report.get(key)}")
for name in ["split", "split-read"]:
  split = load(f"{name}.json")
  if split:
    inputs = sum(container["byteLen"] for container in split["containers"])
    print(f"\n### {name}\n\n- inputs: {len(split['containers'])}, {inputs / 1e9:.2f} GB")
    for key in ["wayCount", "nodeCount", "relationCount", "collectMs", "locateMs", "writeMs"]:
        print(f"- {key}: {split.get(key)}")
compiled = load("compile.json")
if compiled:
    containers = compiled["containers"]
    print("\n### Bundle\n")
    print(f"- containers: {len(containers)}, {sum(c['byteLen'] for c in containers) / 1e9:.2f} GB")
    print(f"- edges: {sum(c['edgeCount'] for c in containers)}")
    print(f"- concurrency: {compiled['concurrency']} x {compiled['threadsPerCompile']} threads")
    print(f"- compile: {compiled['compileMs'] / 1e3:.0f} s, manifest {compiled['manifestMs'] / 1e3:.0f} s")
    slowest = max(containers, key=lambda c: c["ms"])
    print(f"- slowest container: {slowest['ms'] / 1e3:.0f} s, {slowest['edgeCount']} edges")
    unmatched = compiled.get("unmatchedPortals", [])
    print(f"- unmatched portal edges listed: {len(unmatched)}")
    if unmatched:
        keys = list(unmatched[0].keys())
        print("\n| " + " | ".join(keys) + " |")
        print("|" + "---|" * len(keys))
        for portal in unmatched[:50]:
            print("| " + " | ".join(str(portal[key]) for key in keys) + " |")
manifest = load("manifest.json")
if manifest:
    print(f"\nManifest: {len(manifest['regions'])} regions; portals matched per column:\n")
    for column in manifest["overlay"]:
        print(f"- {json.dumps(column)}")
