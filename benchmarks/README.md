# Benchmarks and gates

`gates/gates.sh` compares two builds on a regional extract:

| Command | Checks |
|---|---|
| `gates.sh build <bin_dir>` | Builds the release `wayfarer` binary and the harness examples into `bin_dir` |
| `gates.sh packages <bin_dir> <out_dir>` | Compiles Małopolskie and Monaco; prints sha256, size, time |
| `gates.sh dumps <bin_dir> <pkg_dir> <out_dir>` | Route, parity, matrix and isochrone dumps (deterministic) |
| `gates.sh compare <out_a> <out_b>` | Byte comparison of two dump directories |
| `gates.sh timing <bin_a> <bin_b> <pkg_dir> [runs]` | Alternating warm and cold request timings |
| `gates.sh tests <log>` | `cargo test --workspace` |

Set `CARGO_TARGET_DIR` (outside the repository) and `MALOPOLSKIE_PBF` to the
Geofabrik extract `europe/poland/malopolskie-latest.osm.pbf`. Run timings on a
quiet machine: other builds or simulators skew them by tens of percent.
`malopolskie-corpus.json` and `monaco-corpus.json` are the route corpora;
`normalize.py` drops or renames response keys when a change removes them on
purpose.

## Regional regression gate

`gates/regional.sh <region>` compiles a package from a regional extract,
routes the region's corpus (plain, and again with endpoint hints and
alternatives) and seeded random pairs on it with `route_response_dump`, and
compares every case with `gates/<region>-baseline.json` (`gates/regress.py`).
Unlike `gates.sh compare`, which wants identical dumps, it fails only on

- a case that newly fails, listed by error kind (`NoPath`, `NoCandidate`, …),
- a cost increase beyond the engine's tie window (1e-7 relative,
  `COST_TOLERANCE`),
- visited edges up by more than `VISITED_TOLERANCE` (default 0.25) and
  `VISITED_SLACK` edges (default 500),

and reports the opposite changes as improvements. Corpus cases and random pairs
are reported apart: random points outside the extract give `NoCandidate`, in
the baseline too.

| Region | Extract | Cases | Time | Run by |
|---|---|---|---|---|
| `krakow-centre` | `fixtures/krakow-centre.osm.pbf` (783 kB) | 22 corpus, 60 random | ~3 s | `scripts/check.sh` |
| `malopolskie` | `$MALOPOLSKIE_PBF` | 124 corpus, 200 random | ~1 min | on demand, on a cloud machine |

The `malopolskie` baseline is recorded on Geofabrik's
`malopolskie-261118.osm.pbf` (sha256 `777306c5c0bd2898…`, dataset hash
`e1d3a3f9…` with the 0.2 compiler). Map edits move costs and visited edges, so
on another extract the gate reports drift as well as engine changes: compare
two commits on the same extract (`ROUTE_DUMP` and `COMPILER` from
`gates.sh build`), and before re-recording on a new extract, check that the
previous release gives the same costs on it.

`PACKAGE=<routing.mrt>` skips the compile, `ROUTE_DUMP=<route_response_dump>`
(and `COMPILER`) gate binaries built elsewhere, for example by
`gates.sh build <bin_dir>` at another commit, and `UPDATE_BASELINE=1` records
the baseline after an intended change; commit it with the change. A changed
corpus requires a new baseline.

`valhalla/` compares Wayfarer with Valhalla on the same extract: graph
compilation (time, peak memory, size) and routes on the same pairs (path
overlap, length and time ratios, road-type shares, snapping).
`valhalla/bench.sh <region>` runs all of it into one report; see
`valhalla/README.md`.

## Large matrices

`matrix/matrix.sh` times origin-destination matrices on Małopolskie as a GIS
study runs them: random road points over the whole region (a fixed seed), no
edge ids, one request per case, through `examples/matrix_scale`. Each case
prints one JSON line (wall and process CPU seconds, threads, peak resident
memory, the result's JSON size, cells by status) and the run ends with a
Markdown table.

```sh
MALOPOLSKIE_PBF=malopolskie-latest.osm.pbf CARGO_TARGET_DIR=/tmp/wayfarer-target \
  benchmarks/matrix/matrix.sh                       # the default cases
PACKAGE=routing.mrt benchmarks/matrix/matrix.sh 2000x75-on_foot 5000x5000-on_foot-30min-stream
```

A case is `<sources>x<targets>-<profile>`, optionally followed by `-30min`
(`maxDurationS` 1800), `-10km` (`maxDistanceM` 10000) and `-stream` (the
cells through `RoutingEngine::matrix_for_each`, as matrices over 1,000,000
cells must). `MATRIX_SCALE=<binary>` times a harness built at another
commit, for before/after tables; the points are drawn in the same order, so
`100x1000` is the first tenth of `1000x1000`. The script is not part of the
pull-request checks or the nightly: the default cases take about 40 minutes on
4 cores. `MATRIX_DUMP=<file>` (harness only) writes the whole result, for
byte comparisons between two builds.

## Turn CCH memory at country scale

`examples/turn_cch_memory` measures what the edge-based (turn) CCH costs on
one package, phase by phase: open, node potentials,
`prepare_turn_potentials(profiles)`, random routes per profile and one
1,000 x 1,000 vehicle matrix. Each phase reports its time, the live heap
after it and its peak (a counting allocator over the system allocator), the
anonymous resident memory after it and its peak (sampled every 5 ms) and
the process's resident high-water mark. `profiles=none` builds the topology
alone (it is dropped after), so that phase's peak is the topology's.
`TURN_ANON_LIMIT_MIB` stops the run (exit code 3) once anonymous memory
passes the limit, to find where a package outgrows a machine without the
OOM killer.

```sh
cargo build --release -p wayfarer --example turn_cch_memory
TURN_BOX=12.09,48.55,18.86,51.06 TURN_ANON_LIMIT_MIB=12800 \
  target/release/examples/turn_cch_memory czechia.mrt wheeled 200 1000
```

Measured on main 9569119 (2026-12-14), 4 cores (Xeon 2.1 GHz), 15.7 GiB
of which 13.35 GiB usable (the container's memory cgroup); openstreetmap.fr
extracts of 2026-12-13 (Małopolskie: the gates' 2026-11-18 extract). Memory
is the live heap in MiB, process totals with the node potentials included,
not counting the mapped package file; anonymous resident memory runs 5 to
20 % above it with glibc's allocator.

| Package | Edges | Turns | Turn CCH arcs | Arcs per edge | Tree height | File |
|---|---|---|---|---|---|---|
| Małopolskie | 2.57 M | 7.26 M | 35.1 M | 13.7 | 1,728 | 220 MiB |
| Czechia | 7.59 M | 22.2 M | 131.3 M | 17.3 | 3,342 | 691 MiB |
| Poland | 27.4 M | 81.0 M | 486.1 M | 17.8 | 3,712 | 2,415 MiB |
| Germany | 60.5 M | | about 1.1 B (projected) | | | 5,612 MiB |

| Package | Node potentials | Topology alone, peak | Car: peak / kept | Car and foot: peak / kept | Car matrix 1,000 x 1,000: peak / kept after |
|---|---|---|---|---|---|
| Małopolskie | 74 | 638 | 1,199 / 443 | 1,857 / 1,101 | 1,321 / 856 |
| Czechia | 255 | 2,243 | 4,435 / 1,673 | 6,912 / 4,150 | 3,786 / 2,658 |
| Poland | 917 | 8,246 | stopped past 12.5 GiB; projected 16.1 GiB / 6.0 GiB | projected 25 GiB / 15 GiB | projected 13 GiB / 9.3 GiB |
| Germany | 2,139 | stopped past 12.5 GiB; projected 18 GiB | projected 36 GiB / 13.5 GiB | projected 56 GiB / 34 GiB | projected 30 GiB / 21 GiB |

"Car" is `prepare_turn_potentials(&[Wheeled])`, which customizes two
metrics (routes' and strict matrix passes'); "car and foot" adds `OnFoot`'s
two. "Kept" is the heap once preparing returns: the topology is dropped,
the compact metrics stay. The matrix's "kept after" adds the metric's
unpacking (triangles), built by the first large matrix and kept.

Memory follows the arc count, at the same bytes per arc on all three
packages measured: the topology takes 15.8 to 16.8 bytes per arc at its
peak; preparing the car profile peaks 33.5 bytes per arc above the node
potentials and keeps 11.2; car and foot peak at 53 and keep 31; the
unpacking keeps 7 to 10 more and a matrix peaks 16 to 24 above what is kept
before it.
The arcs grow faster than the edges (13.7 per edge on Małopolskie, 17.3 on
Czechia, 17.8 on Poland, about 6 per turn at country scale); the
projections above take Poland's measured arcs, and 18 per edge (1.1 B
arcs) for Germany, which stays under the 31-bit arc ids (2.1 B, about
120 M edges).

Per package edge at country scale, with the mapped file (about 90 bytes
per edge) and allocator slack, preparing the car profile needs about 750
bytes of memory per edge and car and foot about 1,100; serving afterwards
needs about 230 per edge for the car profile, 360 once a large matrix has
run. So on one machine:

| RAM | Car prepare fits | Car and foot fits |
|---|---|---|
| 8 GB | up to about 9 M edges (Czechia) | up to about 6 M edges |
| 16 GB | up to about 20 M edges (not Poland) | up to about 14 M edges |
| 32 GB | up to about 40 M edges (Poland) | up to about 28 M edges (Poland, barely) |
| 64 GB | up to about 80 M edges (Germany) | up to about 56 M edges (not Germany) |

The peak is the preparation, not the serving: the topology (16 bytes per
arc) and each metric's full customization (8 bytes per arc) are held
together, about three times what stays. Persisted compact metrics would
skip both: Poland would serve car routes in about 6 GiB (13 GiB at a large
matrix's peak) and Germany in about 13.5 GiB (30 GiB). Two accounting gaps go with this:
`RoutingPackage::memory_stats` does not count the turn CCH (its
`potential_bytes` are the node potentials' alone), and
`TurnPotentialStats::heap_bytes` leaves out the unpacking that the first
large matrix adds.

Times (quiet, 4 threads): preparing the car profile takes 3.9 s on
Małopolskie and 16.7 s on Czechia (the topology alone 16.3 s on Poland);
car route searches take 2.8 / 6.4 ms (p50 / p95) on Małopolskie and
6.8 / 20.9 ms on Czechia; the 1,000 x 1,000 car matrix takes 11 s on
Małopolskie and 87 s on Czechia.

## Gate and fuzz workflow

`.github/workflows/nightly.yml` ("Gate and fuzz") runs `gates/nightly.sh`
every night at 02:23 UTC on `main`, and when started by hand (Actions > Gate
and fuzz > Run workflow), on the in-repo fixtures only: the `krakow-centre`
gate, then latency by request class (route_response_dump's phase bench:
p50/p95 of the per-case medians, per profile and distance bucket) and
`gates.sh timing` against the last release's binaries on the same package.
The job summary shows the numbers; the artifact `nightly-gate-<run>` (kept 90
days) has them as `nightly.json`, with the gate report and route dump. Timings are recorded, not
judged: shared runners are too noisy for a threshold, so compare trends. The
same workflow fuzzes every target (30 minutes each by default) with overflow
checks (`scripts/fuzz-nightly.sh`) on corpora kept in the Actions cache.

The memory of a cold open and of the first request is judged, since those
counts repeat run to run. `examples/paged_probe` opens the gate's package
with the mobile profile, after dropping its pages from the page cache and
with readahead off. For each corpus request it reports the package file
pages it brings in (`mincore`) and the heap it grows (`RssAnon`). The
nightly fails when the open's file pages, the first request's file pages or
the first request's heap pass the region's bound (set in `nightly.sh`;
`PROBE_BOUNDS` overrides them). It runs on Linux only:

```sh
cargo run --release -p wayfarer --example paged_probe -- routing.mrt \
  benchmarks/gates/malopolskie-corpus.json --cold --mobile
```

The Małopolskie gate stays a run on a cloud machine with the extract:

```sh
CARGO_TARGET_DIR=/tmp/wayfarer-target benchmarks/gates/gates.sh build /tmp/bin
REGION=malopolskie MALOPOLSKIE_PBF=malopolskie-261118.osm.pbf \
  CARGO_TARGET_DIR=/tmp/wayfarer-target benchmarks/gates/nightly.sh /tmp/bin /tmp/nightly [/tmp/bin-release]
```
