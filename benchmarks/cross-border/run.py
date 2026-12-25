#!/usr/bin/env python3
"""Compiles two countries' extracts into one package and routes across the border.

    run.py <wayfarer> <first.osm.pbf> <second.osm.pbf>

By default the border is the Polish-Slovak one in the Tatras: with Geofabrik's
Malopolskie and Slovakia extracts, the area is tatras.geojson beside this
script and the route goes from Zakopane to Stary Smokovec. Run by
.github/workflows/cross-border.yml. It checks that

- the two extracts clipped to the area compile to the same bytes in either
  order, and the package records the clip;
- a car and a walker get across on that package, and not on either extract's
  own;
- the car's route is the one on the package of both extracts whole;
- a compile leaves nothing but its package;

and prints each compile's time, peak memory and largest scratch size as a
Markdown table (also to $GITHUB_STEP_SUMMARY).
"""

import argparse
import hashlib
import json
import os
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent


def tree_size(root):
    """The bytes allocated to the files under `root`, which may be vanishing."""
    total = 0
    for directory, _, names in os.walk(root):
        for name in names:
            try:
                total += os.lstat(os.path.join(directory, name)).st_blocks * 512
            except FileNotFoundError:
                pass
    return total


class Peaks:
    """Samples a compile until it ends: its scratch size, and its memory with
    and without the mapped files, which the system can drop."""

    def __init__(self, process, scratch):
        self.process, self.scratch = process, scratch
        self.scratch_bytes = self.rss_bytes = self.anonymous_bytes = 0

    def sample(self):
        self.scratch_bytes = max(self.scratch_bytes, tree_size(self.scratch))
        try:
            status = Path(f"/proc/{self.process.pid}/status").read_text()
        except (FileNotFoundError, ProcessLookupError):
            return
        fields = dict(line.split(":", 1) for line in status.splitlines() if ":" in line)
        kib = lambda key: int(fields.get(key, "0 kB").split()[0]) * 1024
        self.rss_bytes = max(self.rss_bytes, kib("VmHWM"))
        self.anonymous_bytes = max(self.anonymous_bytes, kib("RssAnon"))

    def run(self):
        while self.process.poll() is None:
            self.sample()
            time.sleep(0.02)


class Run:
    def __init__(self, wayfarer, work, options):
        self.wayfarer, self.work, self.options = wayfarer, work, options
        self.rows = []

    def compile(self, name, inputs, clip=None):
        """Compiles `inputs` and returns the package and the result."""
        directory = self.work / name.replace(" ", "-").replace(",", "")
        scratch = directory / "scratch"
        scratch.mkdir(parents=True)
        package = directory / "routing.mrt"
        command = [self.wayfarer, "compile", *inputs, "-o", package, "--scratch-dir", scratch]
        command += ["--country", self.options.country, "--graph-id", "cross-border"]
        if clip:
            command += ["--clip", clip]
        with open(directory / "log", "w+") as log:
            started = time.monotonic()
            process = subprocess.Popen(command, stdout=subprocess.PIPE, stderr=log, text=True)
            peaks = Peaks(process, scratch)
            sampler = threading.Thread(target=peaks.run)
            sampler.start()
            output = process.stdout.read()
            code = process.wait()
            seconds = time.monotonic() - started
            sampler.join()
            log.seek(0)
            if code != 0:
                sys.exit(f"{name}: the compile failed\n{log.read()}")
        result = json.loads(output)
        for warning in result.get("inputWarnings", []):
            print(f"{name}: warning: {warning}")
        left = sorted(path.name for path in directory.iterdir()) + list(scratch.iterdir())
        check(left == ["log", "routing.mrt", "scratch"], f"{name}: left behind: {left}")
        self.rows.append((name, seconds, peaks, package.stat().st_size, result["nodeCount"]))
        return package, result

    def route(self, package, profile):
        """The route from one side to the other, or `None` where there is none."""
        done = subprocess.run(
            [
                self.wayfarer,
                "route",
                package,
                "--from",
                self.options.origin,
                "--to",
                self.options.destination,
                "--profile",
                profile,
            ],
            check=False,
            capture_output=True,
            text=True,
        )
        if done.returncode != 0:
            print(f"{package.parent.name}, {profile}: {done.stderr.strip()}")
            return None
        return json.loads(done.stdout)

    def table(self):
        mib = lambda size: f"{size / (1 << 20):,.0f}"
        lines = [
            "| Compile | Time | Peak memory (without mapped files) | Peak scratch | Package | Nodes |",
            "|---|---|---|---|---|---|",
        ]
        for name, seconds, peaks, size, nodes in self.rows:
            lines.append(
                f"| {name} | {seconds:.1f} s | {mib(peaks.rss_bytes)} MiB "
                f"({mib(peaks.anonymous_bytes)} MiB) | {mib(peaks.scratch_bytes)} MiB "
                f"| {mib(size)} MiB | {nodes:,} |"
            )
        return "\n".join(lines)


def check(holds, message):
    if not holds:
        sys.exit(f"error: {message}")


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("wayfarer", type=Path)
    parser.add_argument("first", type=Path)
    parser.add_argument("second", type=Path)
    parser.add_argument("--clip", type=Path, default=HERE / "tatras.geojson")
    parser.add_argument(
        "--from", dest="origin", default="49.2945,19.9515", help="lat,lng in the first extract"
    )
    parser.add_argument(
        "--to", dest="destination", default="49.1393,20.2214", help="lat,lng in the second"
    )
    parser.add_argument(
        "--car-km",
        type=float,
        nargs=2,
        default=(35, 80),
        help="the car route's least and greatest length",
    )
    parser.add_argument("--country", default="PL")
    options = parser.parse_args()
    first, second = options.first, options.second

    with tempfile.TemporaryDirectory() as work:
        run = Run(options.wayfarer.resolve(), Path(work), options)
        joined, result = run.compile("both, clipped", [first, second], options.clip)
        swapped, _ = run.compile("both, clipped, other order", [second, first], options.clip)
        digests = [hashlib.sha256(path.read_bytes()).hexdigest() for path in (joined, swapped)]
        check(digests[0] == digests[1], f"the order of the extracts changes the package: {digests}")
        print(f"both orders: sha256 {digests[0]}, dataset {result['datasetHash']}")

        info = json.loads(subprocess.check_output([run.wayfarer, "info", joined]))
        check(info["region"]["cutRule"] == 1, f"no clip recorded: {info['region']}")
        check(int(info["region"]["boundaryHash"], 16) != 0, "no polygon hash recorded")
        subprocess.run([run.wayfarer, "verify", joined], check=True, stdout=subprocess.DEVNULL)

        for name, extract in (
            ("the first alone, clipped", first),
            ("the second alone, clipped", second),
        ):
            alone, _ = run.compile(name, [extract], options.clip)
            check(run.route(alone, "wheeled") is None, f"{name}: has a route across the border")

        routes = {profile: run.route(joined, profile) for profile in ("wheeled", "on_foot")}
        for profile, route in routes.items():
            check(route is not None, f"no {profile} route across the border")
            print(
                f"{profile}: {route['distanceM'] / 1000:.1f} km, {route['durationS'] / 60:.0f} min"
            )
        least, greatest = options.car_km
        length = routes["wheeled"]["distanceM"] / 1000
        check(least <= length <= greatest, f"the car's route is {length:.1f} km long")

        whole, _ = run.compile("both, whole", [first, second])
        route = run.route(whole, "wheeled")
        check(route is not None, "no route across the border on the whole extracts")
        for key in ("distanceM", "durationS"):
            clipped = routes["wheeled"][key]
            check(
                abs(route[key] - clipped) <= 1e-6 * clipped,
                f"the clipped package's route differs in {key}: {clipped}, whole {route[key]}",
            )

        table = run.table()
        print(table)
        if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
            with open(summary, "a") as out:
                out.write(f"{table}\n\nCar: {length:.1f} km across the border.\n")
    print("ok")


if __name__ == "__main__":
    main()
