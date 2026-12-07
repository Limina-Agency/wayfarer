#!/usr/bin/env python3
"""Main's bundle against this branch's, compiled from the same inputs.

    scripts/ferry-compare.py pick COMPILE_JSON N   # the N packages most above
                                                   # the median bytes per edge
    scripts/ferry-compare.py compare WORK_DIR      # markdown for the summary
"""

import json
import pathlib
import statistics
import sys


def per_edge(container):
    return container["byteLen"] / max(container["edgeCount"], 1)


if sys.argv[1] == "pick":
    containers = json.loads(pathlib.Path(sys.argv[2]).read_text())["containers"]
    for container in sorted(containers, key=per_edge, reverse=True)[: int(sys.argv[3])]:
        print(container["package"])
    sys.exit(0)

work = pathlib.Path(sys.argv[2])
main = json.loads((work / "compile-main.json").read_text())["containers"]
new = json.loads((work / "compile.json").read_text())["containers"]
name = lambda c: pathlib.Path(c["package"]).name
new_by = {name(c): c for c in new}
print("\n## Main against this branch\n")
total_main = sum(c["byteLen"] for c in main)
total_new = sum(c["byteLen"] for c in new)
print(f"- bundle: {total_main / 1e9:.3f} GB on main, {total_new / 1e9:.3f} GB here ({(total_new - total_main) / 1e6:+.1f} MB)")
same_counts = all(
    name(c) in new_by
    and (c["edgeCount"], c["nodeCount"]) == (new_by[name(c)]["edgeCount"], new_by[name(c)]["nodeCount"])
    for c in main
)
print(f"- same containers, edge and node counts: {same_counts and len(main) == len(new)}")
changed = [c for c in main if name(c) in new_by and new_by[name(c)]["byteLen"] != c["byteLen"]]
print(f"- packages whose length changed: {len(changed)} of {len(main)}")
print(f"- median bytes per edge: {statistics.median(per_edge(c) for c in main):.1f} on main, "
      f"{statistics.median(per_edge(c) for c in new):.1f} here")
print("\n| container | edges | main MB | here MB | main B/edge | here B/edge | main s | here s |")
print("|---|---|---|---|---|---|---|---|")
for c in sorted(changed, key=lambda c: c["byteLen"] - new_by[name(c)]["byteLen"], reverse=True)[:25]:
    n = new_by[name(c)]
    print(f"| {name(c)} | {c['edgeCount']} | {c['byteLen'] / 1e6:.1f} | {n['byteLen'] / 1e6:.1f} | "
          f"{per_edge(c):.0f} | {per_edge(n):.0f} | {c['ms'] / 1e3:.0f} | {n['ms'] / 1e3:.0f} |")
parity = work / "parity.jsonl"
if parity.exists():
    print("\n### Lookups (grid_parity)\n")
    for line in parity.read_text().splitlines():
        print(f"- `{line}`")
