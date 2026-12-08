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
