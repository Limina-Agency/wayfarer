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

## Across a border

`cross-border/run.py <wayfarer> <first.osm.pbf> <second.osm.pbf>` compiles two
countries' extracts into one package and routes across their border: with
Geofabrik's Małopolskie and Slovakia, clipped to `cross-border/tatras.geojson`,
from Zakopane to Starý Smokovec. It checks that both orders give the same
bytes, that neither extract alone has the route, that the clipped package's
car route is the one on both extracts whole, and that a compile leaves nothing
behind; then it prints each compile's time, peak memory and scratch size.
`.github/workflows/cross-border.yml` runs it every Monday and on pull requests
that change the cut and merge. `--clip`, `--from`, `--to` and `--car-km` take
another border.

On a GitHub-hosted runner (4 cores), 2026-12-25, with that day's extracts
(Małopolskie 205 MB, Slovakia 351 MB); the memory in brackets leaves out
mapped files, which the system can drop:

| Compile | Time | Peak memory | Peak scratch | Package | Nodes |
|---|---|---|---|---|---|
| both, clipped | 6.9 s | 452 MiB (112 MiB) | 15 MiB | 15 MiB | 68,610 |
| both, clipped, other order | 6.6 s | 451 MiB (105 MiB) | 15 MiB | 15 MiB | 68,610 |
| Małopolskie alone, clipped | 2.5 s | 286 MiB (76 MiB) | 6 MiB | 6 MiB | 26,535 |
| Slovakia alone, clipped | 4.4 s | 448 MiB (97 MiB) | 10 MiB | 10 MiB | 45,073 |
| both, whole | 41.0 s | 1,351 MiB (1,319 MiB) | 551 MiB | 551 MiB | 2,625,906 |

The scratch directory never held more than the package's own size. The car's
route is 59.7 km and 57 minutes, the walk 40.5 km.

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

## Numbers for 1.0

Measured on 2026-12-13 on `main` at 6200ec8, the code of 0.8.0 (#175
changed only versions, the changelog and two dependency pins): one 4-core
cloud machine (Intel Xeon at 2.3 GHz, 15.7 GiB, no swap), release binaries,
default options unless stated. Wall time and peak are the process's
(`/usr/bin/time -v`, `ru_maxrss`). Extracts from download.openstreetmap.fr:
Poland and Germany of 2026-12-13, Europe of 2026-12-03 (41,436,661,312
bytes); Małopolskie is the gate's `malopolskie-261118.osm.pbf`. The
README's numbers come from here.

### Compiles

| Extract | Nodes, edges | Package | Without stored potentials | Compile | CPU | Peak |
|---|---|---|---|---|---|---|
| Małopolskie (194 MiB) | 1,069,327, 2,570,724 | 230,798,912 B (220.1 MiB) | 169.7 MiB | 15.8–16.3 s | 30–31 s | 0.50 GiB |
| Poland (2.27 GiB) | 10,594,198, 27,367,523 | 2,532,108,224 B (2.36 GiB) | 1.74 GiB | 3:29–3:44 | 440–467 s | 4.81 GiB |
| Germany (5.55 GiB) | 23,657,653, 60,539,173 | 5,884,228,160 B (5.48 GiB) | 4.04 GiB | 9:19 | 1,248 s | 12.57 GiB |

Poland's compiles overlapped a download (a few percent on wall time).
Without stored potentials Germany peaks at 11.75 GiB and Poland at 4.37 GiB.

### Open and first routes

`wayfarer/examples/open_memory.rs`, Desktop profile, warm page cache, two
runs; Poland's default routes, Germany Hamburg–Munich (774 km), Berlin–Cologne
(570 km) and a 2 km walk in Berlin. Full against trusted opens:
`PackageFile::open` against `open_with(PackageValidation::Trusted)` with
the token of `PackageFile::verify`, warm, 3 to 5 runs.

| | Małopolskie | Poland | Germany |
|---|---|---|---|
| verify | 0.38–0.44 s | 4.8–4.9 s | 11.8 s |
| full open | 36–45 ms | 365–383 ms | 893–918 ms |
| trusted open | 1.5–2.2 ms | 24–28 ms | 95–102 ms |
| engine open (`open_memory`) | | 398–414 ms | 846–869 ms |
| first drive | | 42–45 ms (813 km), +20 MiB heap | 46–50 ms (774 km), +24 MiB |
| next drives | | 24–28 ms (337–460 km) | 42–43 ms (570 km) |
| first walk (customizes on_foot) | | 2.0–2.1 s, +919 MiB | 5.5–5.6 s, +2.14 GiB |

On the Mobile profile Poland's first drive keeps 10.5 MiB and its first walk
369 MiB (918 MiB at its peak).

The tables above are of packages with the topology and the drive metric
(0.8.0). With the CCH search arcs of both profiles instead (the default
since; `docs/design/stored-potentials.md` section 11), both sides built and
run one after the other on one 4-core machine, warm page cache:

| | Małopolskie, before | after | Poland, before | after |
|---|---:|---:|---:|---:|
| package | 220.1 MiB | 203.8 MiB | 2,418.8 MiB | 2,188.9 MiB |
| engine open | 71 ms | 54 ms | 707 ms | 437 ms |
| first drive | | | 24 ms | 24 ms |
| first walk | 243 ms, +96 MiB | 17 ms, +17 MiB | 3,058 ms, +977 MiB | 25 ms, +15 MiB |
| first `tracked` route | 597 ms | 799 ms | 6.4 s | 6.6 s |

Cold, 25 drives of 322 km on average on Poland, the file dropped from the
page cache before each: with the system's read-ahead a drive reads 92.5 MiB
instead of 113.0 in 791 major faults instead of 967, and without it
(`MADV_RANDOM`, what it needs) 14.2 MiB instead of 19.8, 265 ms instead of
315.

With the edges packed as well (`docs/design/packed-edges.md`; the search arcs
now count turns, which made the package a little larger), on Poland, builds
before and after run in turn on one 4-core machine (2026-12-24): the package
is 1,870.6 MiB instead of 2,302.5 (Małopolskie 173.1 instead of 213.5), and
the same 25 cold drives read 69.8 MiB instead of 92.0 in 591 major faults
instead of 785, or without the system's read-ahead 11.2 MiB instead of 13.7.
Warm drives, walks and matrices take as long as before.

### Requests on Małopolskie

`nightly.sh` with `REGION=malopolskie`: the gate passes (324 cases, every
cost and visited count as in the baseline). Per corpus case the median of 5
to 7 runs, then p50 and p95 over the cases of a class, in four to six runs; "two
alternatives" is the corpus again with endpoint hints and two alternatives
(route_response_dump's phase bench run over the hinted cases):

| Class | Cases | p50 ms | p95 ms |
|---|---:|---:|---:|
| drive | 47 | 2.4–2.5 | 5.9–7.7 |
| walk | 15 | 1.2–1.3 | 5.2–6.4 |
| drive, two alternatives | 47 | 19–20 | 33–37 |
| walk, two alternatives | 15 | 14–16 | 26–27 |

Cold first request (`paged_probe --cold --mobile`, five runs): the open
reads 171.8–171.9 MiB of file pages in 122–247 ms, and the first drive
(krakow-local-core) reads 0.80–0.83 MiB more, grows the heap by 2.25–2.27
MiB and takes 14–25 ms; cold reads on this machine's disk vary run to run.

### Matrices on Małopolskie

`matrix/matrix.sh`, the default cases, 4 threads, nothing prepared, each case
in a process of its own, so every time includes preparing whatever the matrix
decided to (2026-12-23). "Before" is the same case's wall time before
matrices prepared themselves (2026-12-13, 0.8.0, during a download on the same
disk):

| Case | Cells | Before s | Wall s | CPU s | Peak RSS MiB | Reachable | Beyond limit |
|---|---:|---:|---:|---:|---:|---:|---:|
| 100x100-wheeled | 10,000 | 4.0 | 1.5 | 4.9 | 847 | 10,000 | 0 |
| 100x100-on_foot | 10,000 | 17.1 | 2.6 | 9.2 | 1150 | 10,000 | 0 |
| 1000x1000-wheeled | 1,000,000 | 347.5 | 3.6 | 11.1 | 1401 | 991,020 | 0 |
| 1000x1000-on_foot | 1,000,000 | 205.0 | 3.4 | 11.4 | 1415 | 999,000 | 0 |
| 2000x300-wheeled | 600,000 | 229.1 | 2.6 | 8.3 | 983 | 595,908 | 0 |
| 2000x300-on_foot | 600,000 | 108.6 | 3.2 | 10.9 | 1294 | 599,700 | 0 |
| 2000x75-wheeled | 150,000 | 57.6 | 1.9 | 6.3 | 939 | 149,475 | 0 |
| 2000x75-on_foot | 150,000 | 28.7 | 2.9 | 10.3 | 1219 | 149,925 | 0 |
| 2000x75-wheeled-30min | 150,000 | 27.1 | 1.9 | 6.0 | 869 | 7,980 | 141,720 |
| 2000x75-on_foot-30min | 150,000 | 1.6 | 0.1 | 0.2 | 394 | 84 | 149,841 |
| 2000x300-wheeled-30min | 600,000 | 107.9 | 2.3 | 7.2 | 980 | 33,026 | 565,774 |
| 2000x300-on_foot-30min | 600,000 | 1.1 | 0.2 | 0.5 | 513 | 334 | 599,366 |
| 1000x1000-wheeled-10km | 1,000,000 | 6.8 | 2.4 | 7.0 | 1037 | 7,067 | 987,939 |

A matrix whose search would take longer than building turn potentials builds
them first (1 to 2.5 s of the times above) and keeps them, so later ones are
faster: a second 1,000 x 1,000 takes about 1 s by car and 0.6 s on foot
(`MATRIX_REPEAT=<n>` for `n` more from other sources to the same targets).
`MATRIX_PREPARATION_MIB=0` keeps a matrix from preparing anything, and
`MATRIX_TURNS=1` prepares ahead with `prepare_turn_potentials`. The 10 km
case reports 146 more reachable cells than before, which were wrongly beyond
the cut-off (`CHANGELOG.md`).

### Europe as a bundle

The whole pipeline in an 8 GiB memory cgroup (v1, page cache included), on
4 cores. The tools read cgroup v2 limits only, so the run passed what they
would choose under 8 GiB: `--nodes-per-pass 100000000` (five locate passes)
and `--memory-gib 6`. The extract was deleted once the split stopped reading
it, and each input once its container compiled, to fit 70 GB of disk.

```sh
wayfarer partition europe-latest.osm.pbf -o map.json --container-edges 2000000 \
  --keep-roads roads --nodes-per-pass 100000000
wayfarer split europe-latest.osm.pbf --map map.json --roads roads -o inputs
wayfarer compile-bundle --inputs inputs --map map.json -o bundle --memory-gib 6
```

| Step | Wall | CPU | Peak anonymous | Notes |
|---|---|---|---|---|
| partition, keeping the roads | 42:33 | 1:57 h | 5.9 GiB | reading 3.5 min, locating 25 min, dissecting 12.6 min; 13.9 GB of kept roads |
| split from the kept roads | 11:30 | 43 min | 6.9 GiB | 8,322,659,507 bytes of inputs, as before |
| compile-bundle | 28:51 | 1:43 h | 2.8 GiB | four at a time; 1 min for the manifest and the move |
| **total** | **1:22:54** | | | 297 containers, 448.5 M edges, 50,467,148,928 bytes, no unmatched portals |

The map, the inputs and the packages match the earlier runs on this extract
(bundle id `a4a3aa27…`, 445,851 map exceptions, and per container the same
input bytes, package bytes and edges). The last measured Europe build,
europe-6 (2026-12-07, a 4-core GitHub runner under `MemoryMax=8G`, before
the split reused the partition's roads), took 2:17 h: partition 52:23, split
53:37, compile 30:57.

Routing across it (`experimental-regions`), car profile, single-threaded,
with a harness over `Bundle::open_with`, `Bundle::snap_in` and
`Bundle::route` (not in the repository). Endpoints: the point's container
and its neighbours, snapped within 1 km. Pairs: 18 named long routes (run
once after dropping the page cache, then again warm), 250 random pairs (200
at least 1,000 km apart) and 50 local pairs of 5 to 150 km. Every route is
the same as in the landmark pull request's runs (#173): cost, edges and
settled edges.

| | Result |
|---|---|
| `Bundle::verify` (297 packages, cold) | 69 s, reading 52.8 GB |
| trusted open, cold | 4.3–7.3 s, reading 2.9–6.2 GB |
| trusted open, warm | 0.28 s |
| full open, cold | 39.7 s, reading 41.5 GB |
| landmarks (`prepare_overlay`, car) | 1.2–1.4 s, 18.3 MB |

| | Routed | Route ms p50 / p95 | Overlay ms p50 | Search ms p50 |
|---|---|---|---|---|
| named, cold (first pass after dropping the page cache) | 18/18 | 843 / 1,780 | 106 | 633 |
| named, warm | 18/18 | 199–208 / 297–353 | 62–71 | 117–131 |
| random | 241/250 | 157–161 / 439–498 | 29–30 | 118–122 |
| random, first pass after a cold open | 241/250 | 246 / 682 | 38 | 190 |
| local, first pass | 48/50 | 47 / 107 | 10 | 26 |
| local, warm | 48/50 | 18 / 54 | 6 | 11 |

Since then a trusted open leaves each container's checks and portal sources
to the first route that reaches it. On the same map and extract (2026-12-23,
the same kind of machine, a faster disk), alternating the builds from a cold
page cache unless stated (eight rounds of opens, the last three for routes):

| | Before | After |
|---|---|---|
| trusted open, cold | 3.1–4.4 s, reading 6.2 GB | 0.10–0.13 s, reading 0.19 GB |
| trusted open, warm | 0.29–0.38 s | 0.04–0.06 s |
| first long route after it | 2.2–2.4 s | 2.7–2.8 s |
| the 17 long routes after that, mean | 468–496 ms | 574–606 ms |
| the open and all 18 routes | 13.6–14.1 s | 12.5–13.2 s |

With the landmarks stored beside the manifest (`Bundle::store_landmarks`,
18 MB a column) the first long route takes 1.7–1.8 s and the open and all 18
routes 12.0–12.6 s. Reading them takes 16–20 ms; measuring them took 1.8 s
for a car and 3.0 s on foot.

With search arcs and bounds that count turns (`examples/store_search_arcs`
run on the 297 containers for the car and walking columns, about 9 GB more), and
then with the portals stored as well (`Bundle::store_portals`, 3 MB) and the
containers a route will cross prepared side by side. Three rounds of
alternating builds from a cold page cache, all on these containers, landmarks
stored but for the first build, which measures them. This was another machine
than in the tables above, so compare within this table only:

| | 0.8 before all of this | Search arcs and one-ended search | Portals stored too |
|---|---|---|---|
| trusted open, cold | 3.5–3.8 s | 0.13–0.18 s | 0.14–0.18 s |
| first long route after it | 2.3–2.5 s | 1.3–1.5 s | 0.43–0.53 s |
| the 17 long routes after that, mean | 501–553 ms | 350–389 ms | 178–192 ms |
| the open and all 18 routes | 14.6–15.5 s | 7.4–8.3 s | 3.6–3.9 s |
| the same routes in memory, median of repeats | 174–176 ms | 53–55 ms | 49–50 ms |
| short routes, the first after a cold open | 1,223–1,262 ms | 186–197 ms | 90–92 ms |
| short routes, the next 47, mean | 59–62 ms | 59–61 ms | 30–31 ms |
| short routes in memory, median of repeats | 11.8–11.9 ms | 2.6–2.7 ms | 2.7–2.8 ms |

The last two builds give the same routes and settle the same edges on 336 car
pairs (named, random and local) and 90 walks. Against the build before them
the car routes cost the same within one part in ten million, and 6 of the 325
take another way of that cost.

The 9 random pairs and 2 local pairs that fail are the same as in earlier
runs: an endpoint on a small one-way pocket, on an island without a ferry,
or with no car road within 1 km. The production endpoint policy, which
`Bundle::snap_in` plus `Bundle::route` don't apply, routes most of them.
Over the 250 random routes the process's anonymous memory ends at 0.8 GiB
with glibc's allocator, and the bundle keeps 63 MiB of route state (its 64
MiB budget).

The bundle was then built a second time from the extract with the same map
(`wayfarer split` reading the extract: 36:42 instead of 11:30 from the kept
roads; compile-bundle 26:21), and all 297 packages came out byte-identical
to the landmark pull request's. On that bundle main and the pull request's
branch (c6d4fd4) ran alternately, three rounds each, on warm caches: the
same routes, and the same times within the run-to-run spread (warm named
routes 182–199 ms on average against 173–193 ms, random pairs 157–161 ms at
the median against 149–155 ms, overlay 29–30 ms against 27–30 ms). The pull
request's own figures (160 ms for the named routes, 197 ms for the random
median) came from another machine.

On Poland as 247 containers (`wayfarer partition pl.mrt --container-edges
170000`, compile-bundle 3:10 at a 5.2 GiB peak), 1,000 random pairs, car and
on foot alternating, against the single package: every routed pair (979) has
the single package's cost (978 also its edges), the overlay takes 6.2 ms a
route on average (5.0 at the median) and a route 121 ms (31 at the median);
the single package's search takes 86 ms on average.

## Turn CCH memory at country scale

`examples/turn_cch_memory` measures what the edge-based (turn) CCH costs on
one package, phase by phase: open, node potentials,
`prepare_turn_potentials(profiles)`, random routes per profile and a
1,000 x 1,000 vehicle matrix, run twice. Each phase reports its time, the live heap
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

Measured on main 9569119 (2026-12-14) and, for "topology alone", "car" and
"car and foot", with the pushing customization that followed it
(2026-12-23), 4 cores (Xeon 2.1 GHz), 15.7 GiB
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
| Małopolskie | 74 | 542 | 794 / 433 | 1,408 / 1,091 | 1,321 / 856 |
| Czechia | 255 | 1,915 | 2,934 / 1,647 | 5,277 / 4,129 | 3,786 / 2,658 |
| Poland | 918 | 8,246 (before) | 10,495 / 5,621 | projected 19 GiB / 15 GiB | projected 13 GiB / 9.3 GiB |
| Germany | 2,139 | stopped past 12.5 GiB; projected 18 GiB | projected 23 GiB / 13 GiB | projected 42 GiB / 34 GiB | projected 30 GiB / 21 GiB |

"Car" is `prepare_turn_potentials(&[Wheeled])`, which customizes two
metrics (routes' and strict matrix passes'); "car and foot" adds `OnFoot`'s
two. "Kept" is the heap once preparing returns: the topology is dropped,
the compact metrics stay. The matrix's "kept after" adds the metric's
unpacking (triangles), built by the first large matrix and kept.

Memory follows the arc count, at the same bytes per arc on all three
packages measured: the topology alone peaks 13 to 14 bytes per arc above
the node potentials; preparing the car profile peaks 21 above them (33.5
before the pushing customization) and keeps 10 to 11; car and foot peak at
40 (53 before) and keep 31; the unpacking keeps 7 to 10 more and a matrix
peaks 16 to 24 above what is kept before it.
The arcs grow faster than the edges (13.7 per edge on Małopolskie, 17.3 on
Czechia, 17.8 on Poland, about 6 per turn at country scale); the
projections above take Poland's measured arcs, and 18 per edge (1.1 B
arcs) for Germany, which stays under the 31-bit arc ids (2.1 B, about
120 M edges).

Per package edge at country scale, with the mapped file (about 90 bytes
per edge) and allocator slack, preparing the car profile needs about 550
bytes of memory per edge and car and foot about 900; serving afterwards
needs about 230 per edge for the car profile, 360 once a large matrix has
run. So on one machine:

| RAM | Car prepare fits | Car and foot fits |
|---|---|---|
| 8 GB | up to about 13 M edges (Czechia) | up to about 8 M edges (Czechia) |
| 16 GB | up to about 27 M edges (Poland, barely) | up to about 17 M edges |
| 32 GB | up to about 55 M edges (Poland) | up to about 34 M edges (Poland) |
| 64 GB | up to about 110 M edges (Germany) | up to about 68 M edges (Germany) |

The peak is the preparation, not the serving: the topology (about 5
bytes per arc) and a metric's full customization (8 bytes per arc) are held
beside the finished metrics, about twice what stays for the car profile.
A package that stores turn metrics (`docs/design/stored-turn-metrics.md`)
skips both: Poland then answers a 300 x 300 car matrix with 2.3 GiB of its
own memory at the peak, under 0.7 GiB kept. One accounting gap remains:
`RoutingPackage::memory_stats` does not count the turn CCH (its
`potential_bytes` are the node potentials' alone), only the targets its
matrices keep (`matrix_target_bytes`, up to 64 MiB a metric; added after
the measurements above).
`TurnPotentialStats::heap_bytes` includes the matrix's triangles once built.
Those a matrix prepared for itself are counted (`matrix_turn_bytes`): it
builds one metric, or two if both of its passes need one, in at most 420
bytes per edge (260 measured for a car on Małopolskie, 355 on foot) and only
within `set_matrix_preparation_limit`.

Times (quiet, 4 threads): preparing the car profile takes 2.7 s on
Małopolskie, 11.3 s on Czechia and 38 s on Poland;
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
