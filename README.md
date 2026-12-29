# Wayfarer

Offline routing for regional and country OpenStreetMap extracts: a compiler
that turns an `.osm.pbf` extract into one memory-mappable routing package
(`routing.mrt`), and an engine that answers route, matrix, trip and isochrone
requests on it, in Rust or through a C ABI. A continent compiles as a bundle
of such packages.

GIS analysts: see [Wayfarer for GIS work](docs/gis.md) for what fits a GIS
workflow, which tool to use (CLI, Python, QGIS, HTTP, WebAssembly) and the
limits to know before a study.

## Built for search and rescue

Wayfarer was designed around search-and-rescue (SAR) and disaster-response
work: teams in the field, on laptops, tablets and phones, with poor or no
connectivity, on roads that change by the hour.

- **Compile on the device.** Turn a fresh OSM extract into a routing package
  on the laptop or tablet that will use it, with no server and no network.
  The compiler is a library: it runs inside your app's process (from Rust, or
  `wayfarer_compile_*` in the C library), with progress, cancellation, a
  thread budget and a low-memory profile. A region the size of Małopolskie
  (194 MiB extract) compiles in about 16 s with a memory peak of about
  0.5 GiB on a 4-core cloud machine (0.2 took about 17 s and 1.2 GiB on an
  8-core laptop), and a country the size of Poland in about 3.5 minutes
  with 4.8 GiB (see Limits).
- **Everything in-process.** No routing server, no sidecar, no tile folder:
  one file, memory-mapped, and one library call per request. The same
  package works on every platform: packages are byte-identical wherever and
  however they're compiled, so a team can check them by hash. Releases carry
  the C library for Linux, macOS and Windows, an XCFramework for iOS and
  macOS and an AAR for Android.
- **A lean runtime.** The routing-only C library is about 4 MB (stripped,
  Linux x86-64) with 32 third-party crates, mimalloc as its allocator among
  them, and the compiler library prints nothing, reads no environment and
  installs no allocator. Typical requests take a few
  milliseconds: on Małopolskie on a 4-core cloud machine, over the gate's
  corpus, drives p95 6–8 ms, walks p95 5–6 ms, and two alternatives with
  endpoint hints p95 33–37 ms driving and 26–27 ms walking
  (`benchmarks/README.md`, "Numbers for 1.0"). Over random
  points of the whole region on 4 cores, a first 1,000×1,000 vehicle matrix takes
  about 4 s and a 2,000×300 walking catchment cut off at 30 minutes
  about 0.2 s, and larger matrices stream their cells (`benchmarks/matrix`).
  Searches are bounded by CCH potentials, and the package stores their
  topology and the drive metric, so the first drive reads them in place
  instead of building them. A first request reads only the pages it needs: on Małopolskie with a
  cold page cache, the first drive reads 0.8 MiB of the package and takes
  14–25 ms (17 MiB and 214 ms before the paged package). A package that
  `verify` has checked opens with its trust token without checking again (2
  ms instead of 40 ms on Małopolskie), and a memory budget bounds what a
  package keeps between requests (64 MiB by default on the Mobile profile).
  Packages are compact: Małopolskie's is 173 MiB with the stored potentials
  and 129 MiB without them, against 224 MiB of Valhalla tiles for the same
  region.
- **Change the roads per request.** Closures, blocked bridges, slow-go
  stretches, newly opened tracks and ad-hoc connectors are overlays on a
  request, not a recompile. Overlay sets bind to a package by its hash, so a
  team can share them.
- **SAR routing.** For vehicle profiles, off by default: a request can relax
  turn restrictions, legal and conditional closures, one-way rules, barriers
  and path-width limits at a stated cost, reach the last stretch off the
  network, and get every relaxed stretch reported. Emergency vehicles may cross private and
  destination-only roads; every route reports where its legal access is
  qualified. From Rust, the optional `terrain` feature prices a start or
  end on open ground by a least-cost search over a terrain surface the app
  compiles (`wayfarer::portals`, experimental), instead of a straight line
  to the road.

Route quality is checked against Valhalla on the same extract
(`benchmarks/valhalla/README.md`): median length and time within 1%, path
overlap 0.97.

## Limits

- **One package per region or country; a continent is a bundle.** Wayfarer
  is built and measured on regional and country extracts. On a 4-core cloud
  machine with 15 GiB:

  | Extract | Nodes, edges | Package | Compile | Peak memory |
  |---|---|---|---|---|
  | Małopolskie (194 MiB) | 1.07 M, 2.57 M | 173 MiB | about 16 s | 0.5 GiB |
  | Poland (2.3 GiB) | 10.6 M, 27.4 M | 1.83 GiB | about 3.5 min | 4.8 GiB |
  | Germany (5.5 GiB) | 23.7 M, 60.5 M | 5.48 GiB | about 9.5 min | 12.6 GiB |

  Packages include the stored CCH search arcs for driving and walking (the
  default; with `--stored-potentials none` Małopolskie's is 129 MiB and
  Poland's 1.32 GiB; `benchmarks/README.md` has the details). Germany was
  measured before the search arcs and the packed edges, which make it
  smaller.

  Compile memory grows
  with the road network, so a compile of Germany as one package needs about
  13 GiB free.

  A larger extract compiles as a bundle of containers, in bounded memory:
  `wayfarer partition` cuts the extract's road skeleton into containers,
  `wayfarer split` writes each container's input with a halo around it,
  and `wayfarer compile-bundle` compiles the containers, as many at once as
  their predicted peaks fit a memory budget, with a manifest that matches
  their portal edges (`wayfarer-cli/README.md`). Europe builds on a 4-core
  machine held to 8 GiB in 1 h 23 min (partition 43 min keeping the
  roads, split from them 12 min, compile 29 min, four containers at a
  time): 297 containers with 449 M edges and 50.5 GB of packages
  (`benchmarks/README.md`). Routing across a bundle is an
  experimental Rust prototype (`wayfarer::regions::Bundle`, feature
  `experimental-regions`): plain requests on a stored column, without
  overlays or SAR options, and not in the C ABI yet. On Europe a verified
  bundle opens in 4–7 s cold, and warm car routes across the continent take
  about 160–210 ms at the median.
- **First use of a profile.** A country package opens in under a second with
  a warm page cache (about 1.5 s cold on Poland, and 24 ms with a trust
  token). Its first drive and first walk read the stored potentials in
  place: about 25 ms and 15 MiB of heap kept on Poland (5 s and 1.5 GiB in
  0.7.0). `Tracked`, `Emergency` and SAR routes customize their own metric
  on first use, about 6.5 s and 1.9 GiB of heap on Poland, as does a
  profile whose search arcs the package doesn't store
  (`--stored-potentials`). Warm drives take tens of
  milliseconds: 24–28 ms for 340–460 km across Poland, 42–43 ms for 570 km
  across Germany (`wayfarer/examples/open_memory.rs` measures open and first
  routes).
- **Climbs are costed on foot, for bicycles and for trucks, in packages with
  elevation.** A package can store climb, descent and grades per segment
  (`--attributes elevation`), and the walking, bicycle and truck profiles
  read them. `Wheeled`, `Tracked` and `Emergency` ignore elevation, and OSM
  `incline` tags are stored but not costed. A host that cares can add cost
  overlays.
- **SAR is for vehicles.** The SAR relaxations apply to the `Default`,
  `Wheeled`, `Tracked` and `Emergency` profiles, not `OnFoot` or `Legged`.
- **Packages are compiled whole**: no incremental updates and no live
  traffic feed. Time-of-day speeds come per request instead (traffic
  speeds, below), and a request is evaluated at one time: its departure.
  Conditional restrictions (in the package's local time), overlay windows
  and traffic speeds don't change along the route.
- **Replacing an open package on FAT32 or exFAT leaves a file for a while.**
  Where Windows can't rename with POSIX semantics (FAT32, exFAT, some
  network shares), the open package is renamed aside to
  `<name>.replaced-<unique>` and deleted once nothing has it open, at the
  latest by the next replacement of the same path. On NTFS and ReFS, Linux
  and macOS it is replaced in place. A process that opened the package
  without delete sharing, outside Wayfarer, still blocks it.

## Crates

| Crate | What it is |
|---|---|
| `wayfarer-package` | The package format: open and verify `routing.mrt` files, read their sections, write them |
| `wayfarer-costing` | The edge-cost model packages are built and queried with |
| `wayfarer` | The engine: routes with alternatives, matrices, trip optimisation, isochrones (forward or reverse, from points or an area), map matching, turn-by-turn guidance in eleven languages ([docs/guidance-languages.md](docs/guidance-languages.md)), dynamic overlays |
| `wayfarer-service` | Routing sources, readiness checks and route workflows (waypoints, direct legs) over the engine |
| `wayfarer-sar` | Search and rescue planning over the engine: reach prediction (probability of area), likely routes, team assignment and track coverage |
| `wayfarer-ffi` | The C ABI (`include/wayfarer.h`): JSON requests and results |
| `wayfarer-wasm` | The engine as WebAssembly for browsers and Node: open a package from bytes, the same JSON requests as JavaScript objects ([README](wayfarer-wasm/README.md)) |
| `wayfarer-compiler` | The compiler library: `compile` a `CompileRequest`, with progress and cancellation, or poll a `CompileJob`; partition, split and compile a continent's bundle |
| `wayfarer-cli` | The `wayfarer` command line: `compile`, `info`, `verify`, `route`, `matrix`, `nearest`, `trip`, `isochrone`, `match`, `snap`, `export`, `pace`, `sar`, `terrain`, and `partition`, `split`, `compile-bundle` and `bundle` for bundles |

| `wayfarer-python` | The Python package (`wayfarer-routing` on PyPI, imported as `wayfarer`): the engine and compiler with GeoPandas and DuckDB helpers; a Cargo workspace of its own, built with maturin |

| `wayfarer-cli` | The `wayfarer` command line: `compile`, `info`, `verify`, `route`, `matrix`, `nearest`, `trip`, `isochrone`, `match`, `snap`, `pace`, `sar`, `terrain`, and `partition`, `split`, `compile-bundle` and `bundle` for bundles |
| `wayfarer-server` | Experimental, optional HTTP server: the JSON API the C ABI takes and a subset of OSRM's v1 API, for the QGIS OSRM plugin, Leaflet Routing Machine and other OSRM clients ([`docs/server.md`](docs/server.md)) |

| `wayfarer-road-graph`, `wayfarer-line-network` | The compiler's road graph and line network |
| `wayfarer-terrain`, `wayfarer-layer`, `wayfarer-terrain-compiler` | Experimental off-road terrain: terrain files and layers on a global lattice, fused into an incident surface for least-cost search, and the compiler of terrain files from elevation and land-cover tiles (`wayfarer terrain compile`) |

Beside the crates, `wayfarer-qgis/` is a QGIS plugin over the C library:
Processing tools (compile, routes, OD matrix, nearest facilities, service
areas, map matching, hazard impact, missing person reach) and a routing
panel, offline (`wayfarer-qgis/README.md`).

The compiler reads PBF through [`osm-pbf-ingest`](https://github.com/Limina-Agency/osm-pbf-ingest),
published from its own repository.

## Compile a package

```sh
cargo build --release -p wayfarer-cli
curl -LO https://download.geofabrik.de/europe/monaco-latest.osm.pbf
target/release/wayfarer compile monaco-latest.osm.pbf -o routing.mrt --country MC
target/release/wayfarer info routing.mrt
```

`--country` records the country and, where the country has one time zone,
the local time conditional restrictions are evaluated in; `--time-zone`
names another (an IANA zone such as `Europe/Warsaw`, or a POSIX TZ rule).

Several extracts compile into one package, for an area across a border, and
`--clip` keeps only the roads inside a GeoJSON polygon:

```sh
target/release/wayfarer compile malopolskie-latest.osm.pbf slovakia-latest.osm.pbf \
  --clip benchmarks/cross-border/tatras.geojson --country PL -o tatras.mrt
```

The [command line's README](wayfarer-cli/README.md#across-a-border-or-part-of-an-extract)
says what happens at the polygon's edge and where the extracts overlap.

By default a package stores the CCH search arcs of `wheeled` and `on_foot`, so
the first drive and walk don't build them. `--stored-potentials` picks what is
stored: `none`, or a comma-separated set of `topology`, `all` and profile
names (`wheeled,on_foot`). On Poland the car's search arcs add 165 MiB, the
walking ones 236 MiB and the topology 264 MiB. In a package with elevation the
walking arcs weigh the slopes and take about a seventh more. A profile without
search arcs, or with costs of its own, customizes a metric on its first route,
on the stored topology or one it builds. `verify` rebuilds what is stored and
compares it bit for bit.

`compile` prints progress on stderr and the result (size, dataset hash,
versions, counts) as JSON on stdout; `--low-memory` trades speed for memory
without changing the package's bytes. `verify` checks every section against
its checksum. From Rust, `wayfarer_compiler::compile` does the same in
your process.

`--attributes bicycle,truck,road-flags,lane-connectivity` (or `all`) also
stores cycle networks and lanes, `maxlength`, `hgv` and hazmat, HOV, indoor
and cash-only tolls, and lane connectivity. The `bicycle` and `truck` groups
also give the package the `bicycle` and `truck` profiles, which read them: a
bicycle type and speed and how much to use roads, and a truck's dimensions,
weight, axle load and hazardous load (`costing.bicycle`, `costing.truck` in a
request), which keep it off roads whose limits it exceeds. They add about
0.3 % to a package, are off by default, and `info` lists the groups a package
stores.

`--attributes elevation --terrain region.wtr` stores climb, descent and
grades per road segment, sampled from a terrain file made by
`wayfarer terrain compile` (Copernicus DEM). It is not part of `all`, adds
about 3 % to a package (7.7 MB on Małopolskie) and about 2 s to the compile,
and `info` names the terrain it came from. The bicycle and truck profiles
read it: climbs slow them and descents speed them up (by rider power, or by
truck weight and engine power), `costing.bicycle.useHills` prices climbs
beyond their time and `maxGradePct` closes steeper roads. On foot and for
legged robots, climbs and steep descents take longer, on a slope curve
fitted to 2,945 km of GPS tracks: 15 % longer up a 10 % grade, 44 % longer
up 20 %, 23 % longer down 20 %. Nothing in the request turns it on or off,
and no stretch takes less than its flat time. Routes report their total
ascent and descent (`elevation`).

## GIS files in and out

The query commands read point layers, GPS tracks and closure layers from
GeoJSON, CSV and GPX, and write their results as GeoJSON or CSV layers, so
QGIS, `ogr2ogr` and shell scripts can use them directly:

```sh
target/release/wayfarer matrix routing.mrt --sources sites.csv -o matrix.csv
target/release/wayfarer isochrone routing.mrt --origins stations.geojson --each \
    --minutes 10 --closures flood.geojson -o catchments.geojson
```

See [`wayfarer-cli`](wayfarer-cli/README.md#gis-files-in-and-out) for every
format, flag and output property.

## Hazard scenarios and critical roads

`wayfarer scenario` compares a matrix, nearest facilities or an isochrone
with and without a hazard (a flood extent, a fire perimeter, closed bridges)
and says, per trip, place or contour, what was cut off or slowed and by how
much; `wayfarer criticality` closes candidate roads one at a time (every
bridge in a box, say) and ranks them by what each closure costs a set of
trips. Both take the same JSON as the C ABI (`wayfarer_scenario`,
`wayfarer_criticality`) and closure layers:

```sh
target/release/wayfarer scenario routing.mrt --request hospitals.json \
    --closures flood.geojson -o after-the-flood.geojson
```

See [docs/hazard-scenarios.md](docs/hazard-scenarios.md) for a worked flood
example and how to share a scenario as an overlay set file.

## Time-of-day speeds

A traffic speeds document (JSON or CSV) gives roads a speed or a factor of
their speed by road class, area, edge or OSM way, in weekly time bands of
the package's local time, so the same package answers a peak-hour and an
off-peak question:

```sh
target/release/wayfarer isochrone routing.mrt --from 50.0614,19.9366 --minutes 15 \
    --speeds peak.json --depart-at 2026-12-08T08:00
```

Route, matrix, nearest, trip and isochrone requests take it
(`trafficSpeeds` in JSON, `with_traffic_speeds` in Rust), exact with the
CCH potentials. See [`docs/time-of-day.md`](docs/time-of-day.md) for a peak
versus off-peak study, the format and the limits.

`wayfarer raster` writes a travel-time GeoTIFF: minutes to the nearest
facility for every cell of a grid, over the roads and the ground between
them, with an optional band for which facility is nearest:

```sh
target/release/wayfarer raster routing.mrt --points hospitals.geojson \
    --max-minutes 60 --bbox 19.6,49.9,20.4,50.3 --cell-arcsec 3 \
    --band time --band facility -o er-access.tif
```

See [`docs/travel-time-rasters.md`](docs/travel-time-rasters.md) for the
off-road model, loading the file in QGIS and the limits.

## Route from Rust

(`wayfarer/examples/route.rs`)

```rust
use wayfarer::{GeoPoint, MobilityProfile, RouteRequest, RoutingEngine};

let engine = RoutingEngine::open("routing.mrt".as_ref())?;
let route = engine.route(RouteRequest::new(
    GeoPoint::new(43.7397, 7.4275),
    GeoPoint::new(43.7290, 7.4160),
    MobilityProfile::Wheeled,
))?;
println!("{:.0} m, {:.0} s", route.distance_m, route.duration_s);
```

## Route from C (or any language with a C FFI)

```sh
cargo build --release -p wayfarer-ffi
cc wayfarer-ffi/examples/route.c -Iwayfarer-ffi/include \
   target/release/libwayfarer_ffi.a -lpthread -ldl -lm -o route          # Linux
cc wayfarer-ffi/examples/route.c -Iwayfarer-ffi/include \
   target/release/libwayfarer_ffi.a -framework CoreFoundation -o route   # macOS
./route routing.mrt 43.7397 7.4275 43.7290 7.4160
```

Open a package, then send requests as JSON and get JSON back: routes through
two or more locations with closures and other overlays (as geometry or package
edges), matrices, trip optimisation, isochrones (forward or reverse, from a
point or from an area: `wayfarer_area_isochrone`), map matching, snapping a
point to the road, projecting geometry onto package edges, and hazard
scenarios and criticality scans (`wayfarer_scenario`, `wayfarer_criticality`), and
travel-time rasters written to a GeoTIFF (`wayfarer_travel_time_raster`). The open
options take a trust token from `wayfarer_verify` (`"validation"`) and a
memory budget (`"memoryBudgetBytes"`), the memory a large matrix may prepare
itself in (`"matrixPreparationBytes"`), and `wayfarer_info` reports which
checks the open ran and the memory the package holds. Errors are `{"code", "message"}` with a
status code. Every JSON key is camelCase and every enum value snake_case;
`schema/` has a JSON Schema for each request and result, to generate host types
from. Navigation progress runs on a route prepared once
(`wayfarer_navigation_route_new`). A cancel token
(`wayfarer_cancel_token_new`, optionally with a timeout) passed to a
request stops it from any thread with `WAYFARER_CANCELLED`;
`examples/cancel.c` cancels a worker thread's routes. The header,
`wayfarer.h` (ABI version 1), documents each call, thread safety, and
which strings and handles the caller frees.

## Export the network for GIS

```sh
target/release/wayfarer export routing.mrt -o network.geojson
target/release/wayfarer export routing.mrt --layer all --profile wheeled,on_foot -o qa.csv
```

`wayfarer export` writes the package's road network as the router sees it:
every edge as a line with its road class, length, names, OSM way and node
ids, bridge, tunnel, ferry and surface, climb and grades on packages with
elevation, and per profile its access, one-way, speed, travel time and cost,
keyed by the `edgeId` that route results and overlays use. The diagnostics
layers list what mappers can fix: each profile's islands (`components`), the
edges it can enter but not leave or the reverse (`unreachable`), and turn
and conditional restrictions flagged where they look inconsistent
(`restrictions`). Output is GeoJSON, a GeoJSON text sequence (RFC 8142),
newline-delimited GeoJSON or CSV with WKT, chosen by `--format` or the
extension of `-o`, optionally limited to a `--bbox`; features are streamed,
so Małopolskie's 2.6 M edges export in 9 to 15 s with about 24 MiB of heap.
From Rust the same layers are `RoutingEngine::network_edges` (an iterator),
`network_connectivity`, `network_restrictions` and `write_network`
(`wayfarer::network`), and from C `wayfarer_export_network` writes them to a
file. `docs/network-export.md` describes every field, how to load and style
the layers in QGIS, and how mappers can use the diagnostics.

## Serve over HTTP (experimental)

```sh
cargo build --release -p wayfarer-server
target/release/wayfarer-server --package routing.mrt
curl 'http://127.0.0.1:5000/route/v1/driving/7.4275,43.7397;7.4160,43.7290?steps=true'
```

An optional binary for tools that speak HTTP: `POST /v1/route` (and
`matrix`, `nearest`, `trip`, `isochrone`, `match`, `snap`) with the C ABI's
request JSON, and a subset of OSRM's v1 API (`route`, `table`, `nearest`,
`trip`, `match`), so the QGIS OSRM plugin and Leaflet Routing Machine can use
an offline package. It listens on localhost by default and is outside the
1.0 contract; [`docs/server.md`](docs/server.md) has the endpoints and the
OSRM compatibility table.

## Route from Python

```sh
pip install "wayfarer-routing[geo]"     # from source: wayfarer-python/README.md
```

```python
import wayfarer, wayfarer.geo as wg

wayfarer.compile("malopolskie-latest.osm.pbf", "malopolskie.mrt", country="PL")
engine = wayfarer.Engine("malopolskie.mrt")
route = engine.route_points([(50.0614, 19.9366), (50.0496, 19.9445)], profile="on_foot")

walksheds = wg.isochrones(engine, schools_gdf, minutes=[15], profile="on_foot")
od = wg.matrix(engine, schools_gdf, hospitals_gdf)   # originId, destinationId, durationS, distanceM
```

The Python package (`wayfarer-python/`) binds the engine and the compiler
in-process: requests and results are the C library's JSON shapes as dicts,
searches release the GIL, and `wayfarer.geo` and `wayfarer.duckdb` run
isochrones, matrices, nearest facilities, routes and map matching on
GeoDataFrames and from SQL. Wheels are abi3 (CPython 3.10 and later);
`wayfarer-python/README.md` has a notebook-style walkthrough.

## Route in the browser (WebAssembly)

```sh
scripts/wasm.sh                       # or: wasm-pack build --target web wayfarer-wasm
python3 -m http.server -d wayfarer-wasm 8000
# http://localhost:8000/examples/maplibre/: open a .mrt, click two points
```

`wayfarer-wasm` builds the engine for `wasm32-unknown-unknown`: a page opens
a package from its bytes (`Engine.fromBytes`, fetched once and kept in
IndexedDB or the origin private file system) and routes, computes matrices,
nearest targets, trips and isochrones, snaps and map-matches with no server.
Requests and results are the C ABI's JSON as JavaScript objects, typed from
`schema/`; failures throw a `WayfarerError` with the engine's error code. The
module is about 2.8 MB, 1.0 MB gzipped. See
[wayfarer-wasm/README.md](wayfarer-wasm/README.md).

## Compatibility

- **Package format.** An engine opens formats
  `MIN_READ_FORMAT_VERSION..=ROUTING_PACKAGE_FORMAT_VERSION` (2..=3 since
  0.6, which writes format 3; 0.2.0 dropped format 1, so recompile older
  packages). Engines before 0.6 don't open format 3, and engines of 0.8 and
  before don't open the packed edges packages have had since
  (`docs/design/packed-edges.md`): they say that the package is too new. A
  layout change bumps the format, or sets a layout flag that engines without
  it refuse, and keeps reading the previous one for at least a release;
  every readable format has a frozen package under
  `fixtures/routing/format-<N>/` that the tests open and route. New
  optional sections, such as the stored potentials, the cell directory or
  segment elevation, don't bump it: an engine skips optional sections it
  doesn't know, so a 0.7.0 engine opens a package with stored potentials
  and builds the potentials itself, as before. Adding them changes the
  package's content hash but not its dataset hash.
- **Costing model.** A package records the costing model its costs were baked
  with (`COSTING_MODEL_VERSION`). An engine opens packages of its own model and
  of older ones; an older model's package is re-costed from its stored costing
  inputs with the engine's model, so it routes like a recompiled package, only
  slower (each column is derived once) until it is recompiled, and with the
  speeds its own compiler inferred for roads without a posted limit. Readiness
  reports such a package with a warning. A newer model is `TooNew`.
- **Determinism.** A compiler of one release writes the same bytes for the
  same input on every platform, in debug and release builds and at any thread
  count, so packages can be checked by hash wherever they were compiled.
  Everything float-derived that reaches a package uses IEEE arithmetic and the
  pure-Rust `libm` crate, never the platform's C math library
  (`wayfarer_package::math`; `clippy.toml` enforces it). Bytes still
  change between releases when the format, the costing or the compiler's
  output changes; the changelog says so.

## Data licensing

Packages compiled from OpenStreetMap are derived databases under the Open
Database License 1.0. If you distribute them, credit "© OpenStreetMap
contributors" and offer them under the ODbL
(https://www.openstreetmap.org/copyright).

## Development

```sh
scripts/check.sh
```

runs what CI runs: formatting, clippy (warnings are errors), tests, the Monaco
package built, verified and described with the release CLI (checked against
`fixtures/monaco-info.json`), a route, matrix, nearest, trip and isochrone through
the CLI, a route and cancelled routes through the C ABI
(`wayfarer-ffi/examples/route.c` and `cancel.c`), and the Kraków centre regression gate. CI runs it on Linux
and macOS (Apple silicon), runs the tests and the Monaco package check on
Windows and a 32-bit Linux target, and builds the crates with the oldest Rust
they claim (`rust-version`). `scripts/wasm.sh` checks the WebAssembly build
(CI's `wasm` job): every call under Node, each answer equal to the native
CLI's.
`benchmarks/gates/` holds the change gates (byte-identical packages, identical
route, matrix and isochrone dumps, timings) on a Małopolskie extract; see
`benchmarks/README.md`. The nightly workflow runs them with the fuzz
targets, a cold-open memory probe (`wayfarer/examples/paged_probe.rs`), and
a Monaco route through the XCFramework in an iOS simulator and through the
AAR in an Android emulator.

## License

Copyright 2026 Limina. Licensed under the Apache License, Version 2.0
(`LICENSE`).
