# wayfarer-cli

The `wayfarer` command line: compiles OpenStreetMap `.osm.pbf` extracts into
offline routing packages (`routing.mrt`), inspects packages and routes on
them. The compiler
itself is the `wayfarer-compiler` library; this crate is its command
line.

```sh
cargo install wayfarer-cli

wayfarer compile monaco.osm.pbf -o routing.mrt --country MC
wayfarer info routing.mrt
wayfarer verify routing.mrt
wayfarer route routing.mrt --from 43.7397,7.4275 --to 43.7290,7.4160 --geojson > route.geojson
```

`wayfarer help <command>` describes every flag.

## `wayfarer compile`

```sh
wayfarer compile <input.osm.pbf> -o <routing.mrt> [--country CC] [--time-zone ZONE]
                 [--graph-id ID] [--scratch-dir DIR] [--low-memory] [--threads N]
                 [--profiles P,...] [--stored-potentials WHICH,...]
                 [--attributes GROUP,...] [--terrain FILE] [--container FILE]
wayfarer compile --request <request.json | ->
```

Compiles a package. Progress goes to stderr; the result goes to stdout as
JSON (`CompileResult`: the package's path, `byteLen`, `datasetHash`,
`formatVersion`, `costingModelVersion`, `graphId`, `country`, `nodeCount`,
`edgeCount` and the build `report`).

- `--country CC`: the ISO country code recorded in the package.
- `--time-zone ZONE`: the package's time zone, the local time its
  conditional restrictions are evaluated in: an IANA zone (`Europe/Warsaw`)
  or a POSIX TZ rule (default: the country's zone when it has one rule,
  else UTC).
- `--graph-id ID`: the package's graph id (default: the input's file name
  without `.osm.pbf`).
- `--scratch-dir DIR`: where scratch files go. The compile works in a fresh
  directory inside `DIR` and removes it when it ends (default: the output's
  directory).
- `--low-memory`: smaller ingest batches and queues, for memory-constrained
  machines; slower. The package's bytes are the same.
- `--threads N`: the compile's threads and the ingest's decode workers
  (default: all cores, at most two decode workers with `--low-memory`). The
  package's bytes are the same for any count.
- `--profiles P,...`: the profiles whose costs the package stores, a column
  each (`wheeled`, `on_foot`, `tracked`, `emergency`, `legged`; default
  `wheeled,on_foot`). The engine derives the others' costs when a profile is
  first used, so every profile routes on every package; storing one costs
  about 8 bytes an edge and its customization when the package opens, and
  saves computing and holding it on first use. The order doesn't matter.
- `--stored-potentials WHICH,...`: the CCH potentials the package stores,
  which the engine reads in place instead of building them on a profile's
  first route: `none`, or any of `topology`, `all` (every stored profile's
  metric) and profile names (the metric of the column that profile routes
  on), comma-separated; each comes with the topology (default `wheeled`).
  On Poland the topology adds about 263 MiB and each metric about 365 MiB.
- `--attributes GROUP,...`: optional attribute groups for future bicycle,
  truck and lane-level features: `all`, `none`, or any of `bicycle`,
  `truck`, `road-flags` and `lane-connectivity` (all four add about 0.3 %
  to a package). `elevation`, not part of `all`, stores climb, descent and
  grades per road segment sampled from `--terrain FILE`, a terrain file
  from `wayfarer terrain compile` (about 3.3 %). Default `none`; `info`
  lists the groups a package stores.
- `--container FILE`: compile one container of a bundle, as the
  `ContainerSpec` JSON in `FILE` says (the request's `container`). A
  container of a map from `wayfarer partition`:

  ```json
  {"map": "poland.map.json", "container": 3, "haloM": 2000}
  ```

  The input must hold the container whole and reach past its cut, for
  example `osmium extract -b` with the container's extent (in the map)
  buffered by `haloM`. Its nodes are the ones the map's cut pairs and
  anchors of the container reach without crossing the cut; every other node
  is a stub of the container that owns it, so a container has as many
  neighbours as it touches. Region and bundle ids come from the map. A
  container cut by a band along a border, with one neighbour:

  ```json
  {"boundary": "west.geojson", "regionId": "0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a",
   "neighbourId": "0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b", "bandM": 5000, "haloM": 10000}
  ```

  For a band cut the input must hold the container and a halo of `haloM`
  metres around its border, for example `osmium extract -p` with the border
  buffered by that much. Nodes inside the border and farther than `bandM` from it are the
  container's, nodes outside and farther are stubs of the neighbour, and the
  nodes in the band go to one side or the other by the band's minimum cut,
  which both containers of a pair draw alike from their own halo inputs.
  `bundleId` (default zero) and `frozenCut` (a package whose portal edges are
  the cut to keep, the neighbour's or this container's previous version) are
  optional. A container compile stores every column's CCH metric unless
  `--stored-potentials` says otherwise, and the portal bounds of each. The
  result's `report.container` gives the owned, stub and band node counts,
  the neighbours, the cut, the portal edges and the bound columns.
- `--request FILE` (or `-` for stdin): the compile as `CompileRequest` JSON
  instead of paths and flags, the same JSON the C ABI takes:

  ```json
  {"input": "monaco.osm.pbf", "output": "routing.mrt", "scratchDir": "/tmp",
   "graphId": "monaco", "country": "MC", "memory": "low", "threads": 2,
   "profiles": ["wheeled", "on_foot"]}
  ```

  Only `input` and `output` are required; `memory` is `"standard"` (default)
  or `"low"`. `schema/compile-request.json` in the repository describes it.

A package already at the output path is replaced only by a complete one.
Ctrl-C (or SIGTERM) cancels: the compile removes its scratch and partial files
and exits with status 130; a second signal exits at once. Other failures exit
with status 1 and a message on stderr.

## `wayfarer info` and `wayfarer verify`

`wayfarer info <routing.mrt>` prints the package's format (and the formats
this build reads), costing model, graph id, country, dataset hash, byte
length, counts and quality as JSON. `wayfarer verify <routing.mrt>` checks
every section against its checksum, rebuilds the stored potentials and the
cell directory to compare them, and prints the sections (name, byte length,
BLAKE3) as JSON with a `trustToken`. An app that keeps the token can open
the unchanged file without checking it again (the C ABI's
`"validation": {"trusted": "<token>"}`, `PackageFile::open_with` in Rust):
2 ms instead of 40 ms on Małopolskie, 24 ms instead of 380 ms on Poland.

`wayfarer virtual-seam <routing.mrt> -o <region.mrt> [--side 0|1]` writes the
package as one region of a virtual seam along the top cut of its own
dissection: side 0 owns the cut's first child, side 1 every other node, and
each side's other nodes become stubs, with the edges between them as portal
edges (`docs/design/format-3.md`, section 6). The package keeps every node and
edge and routes as before; it is a prototype of the region sections ahead of
bundles. `wayfarer info` then shows the stub count, portal edges and
neighbours under `region`.

`wayfarer match-portals <first.mrt> <second.mrt>` compares two neighbouring
containers' portal edges (compiled with `--container`): it prints how many
both hold in opposite directions, in the same direction, and in one only, and
exits with status 1 unless every portal edge matches.

`wayfarer partition <routing.mrt> -o map.json [--container-edges N]` cuts a
package compiled whole into the containers of a bundle along its own
dissection (cells of at most `N` edges, default 2,000,000) and writes the
container map that `--container` compiles each one by. It prints each
container's id, node and edge counts, extent and neighbours, and the cut's
size, as JSON. Given an extract instead (`wayfarer partition
<input.osm.pbf> -o map.json`), it cuts the extract's road skeleton without
compiling it, for a country or a continent: `--threads N`, `--temp-dir DIR`
for the road nodes' locations (8 bytes a node, default the map's
directory), `--nodes-per-pass N` road nodes located per read of the
extract (default: as many as six tenths of the available memory holds, about
20 bytes a node), and `--part-edges N` (default 40,000,000): a bigger skeleton is
first cut into parts of about that size, each dissected on its own.

`wayfarer split <input.osm.pbf> --map map.json -o DIR [--halo-m M]` writes
one input per container of the map (`DIR/c{index}.osm.pbf`): every road way
with a node within `M` metres (default 2000) of the container's cells,
whole, with its nodes and relations. `wayfarer compile-bundle <input.osm.pbf>
--map map.json -o DIR [--halo-m M] [--threads N] [--memory-gib G]
[--country CC] [--keep-inputs] [--inputs DIR]` splits the extract that way
(or takes the inputs `wayfarer split` wrote in `DIR`), compiles every
container by the map (biggest input first, as many at once as their peak
memory predicted from their inputs fits `G`, default three quarters of the
machine's), and writes
`DIR/c{index}.mrt` and `DIR/manifest.json`; it prints a report of the split
and each compile as JSON. The packages are compiled into a staging directory
in `DIR` and moved into place, then the manifest, only once every container
compiled: a bundle already in `DIR` stays whole when the compile fails or is
interrupted.

`wayfarer bundle <region.mrt>... -o manifest.json` writes a bundle's manifest:
each region's path (relative to the manifest), region id, dataset and content
hashes, border hash, neighbours, portal edge counts and the columns whose
portal bounds it stores, and per column how the regions' portal edges matched.
A container compile stores those portal bounds (lower bounds between its
entering and leaving portal edges) for every column whose CCH metric it
stores, and `wayfarer info` lists them under `region.portalBoundColumns`.

## Routing on a package

```sh
wayfarer route <routing.mrt> --from LAT,LNG [--via LAT,LNG ...] --to LAT,LNG
               [--profile wheeled|on_foot|tracked|emergency|legged] [--geojson]
wayfarer matrix <routing.mrt> --source LAT,LNG ... --target LAT,LNG ... [--profile P]
wayfarer nearest <routing.mrt> --source LAT,LNG --target LAT,LNG ... [-k N]
                 [--direction from_source|to_source] [--profile P]
wayfarer trip <routing.mrt> --stop LAT,LNG --stop LAT,LNG ... [--start first|any]
              [--end last|any|return_to_start] [--metric cost|time_seconds|distance_m]
              [--profile P]
wayfarer isochrone <routing.mrt> (--from LAT,LNG | --area LAT,LNG --area LAT,LNG --area LAT,LNG ...)
                   [--minutes N ...] [--distance-m M ...] [--reverse] [--profile P]
wayfarer snap <routing.mrt> --at LAT,LNG [--max-distance-m M] [--profile P]
wayfarer match <routing.mrt> --request <trace.json | ->
```

Each prints the engine's result as JSON on stdout (keys camelCase, as the C
ABI returns them). `route --geojson` prints a GeoJSON FeatureCollection
instead: the route's line and where each location snapped, ready for QGIS or
geojson.io. `nearest` returns the `k` targets (1 by default) cheapest to reach
from the source by route cost, cheapest first, each named by its index among
the `--target`s; with `--direction to_source`, the targets that reach the
source soonest. `trip` returns the order to visit 2 to 12 stops in that costs
least (exact over the matrix between them), each stop named by its index among
the `--stop`s, with every leg; by default it starts at the first stop and ends
at the last. `isochrone` takes travel-time contours (`--minutes`), distance
contours in metres along the cheapest path (`--distance-m`), or both, and
returns one bucket per contour; with `--reverse` it measures travel to
`--from` instead of from it (where could someone have come from). With
`--area` (one vertex each, at least 3) in place of `--from`, every road inside
the polygon starts at zero; with `--reverse` too, the buckets say how soon one
reaches the area from anywhere (how fast any team can reach a search area). Every command except `match` also takes `--request <file | ->`
with the request JSON the C ABI takes (`schema/` in the repository describes
each), which reaches what the flags don't: closures and other overlays,
overlay sets, costing options, alternatives. For example, a route around a
closed area:

```json
{"locations": [{"point": {"lat": 43.7397, "lng": 7.4275}},
               {"point": {"lat": 43.7290, "lng": 7.4160}}],
 "profile": "wheeled",
 "overlays": [{"geometryKind": "polygon", "policy": "no_go", "projectionDistanceM": 5,
               "points": [{"lat": 43.734, "lng": 7.418}, {"lat": 43.734, "lng": 7.424},
                          {"lat": 43.737, "lng": 7.424}, {"lat": 43.737, "lng": 7.418}]}]}
```

A request that cannot be answered (no road near a point, no path) exits with
status 1 and the error on stderr.

## The network as GIS layers: `wayfarer export`

```sh
wayfarer export <routing.mrt> [--layer edges|components|unreachable|restrictions|all ...]
                [--profile P ...] [--bbox MINLNG,MINLAT,MAXLNG,MAXLAT]
                [--format geojson|geojsonseq|geojsonl|csv] [-o FILE] [--request <file | ->]
```

Writes every edge (or those in the box) with what each profile sees on it,
and with `--layer` the diagnostics layers: each profile's islands, the edges
it can enter but not leave or the reverse, and suspect turn and conditional
restrictions. The format comes from `--format`, else `-o`'s extension
(`.geojson`, `.geojsons`, `.geojsonl`/`.ndjson`, `.csv`), else GeoJSON.
Several layers with `-o net.geojson` go to `net-edges.geojson`,
`net-components.geojson`, …; with `-o` a summary is printed as JSON. Features
are streamed, so a country exports in bounded memory. See
`docs/network-export.md` in the repository.

## Walking pace: `wayfarer pace`

```sh
wayfarer pace default
wayfarer pace calibrate <track.gpx> ... [--label TEXT] [--base model.json]
                        [--trail paved|track|path|mountain-path|alpine-path|steps|unknown]
                        [--no-curve] [-o model.json]
```

`default` prints the built-in walking pace model (`wayfarer_costing::pace`):
a slope curve, trail-type factors and P10/P50/P90 travel-time multipliers,
calibrated on OpenStreetMap public GPS traces in southern Poland. `calibrate`
fits a model to a team's own GPX tracks, which need timestamps and heights in
`<ele>`. It drops breaks, short pieces and pieces that are not walking, scales
the flat speed to the team's moving time, reshapes the slope curve per 5 % grade
bin (`--no-curve` keeps the base curve), and takes the team's own P10/P90 once
it has five walks of 1 km or more. It prints `{"model", "report"}`. With `-o` it
also writes the model alone, which a later `--base` or any pace option takes in place of the default.
`--trail` says what the tracks were walked on (most tracks mix types: `unknown`).

## Search and rescue planning: `wayfarer sar`

```sh
wayfarer sar reach <routing.mrt> --last-known LAT,LNG --hours H [--uncertainty-m M]
                   [--max-edges N] [--polygons] [--no-off-trail] [--geojson]
wayfarer sar reach <routing.mrt> --request reach.json [--max-edges N] [--polygons]
                   [--no-off-trail] [--geojson]
wayfarer sar teams <routing.mrt> --request teams.json
wayfarer sar coverage <routing.mrt> --request coverage.json
```

The planning steps of `wayfarer-sar` (`docs/design/sar-planning.md`). `reach`
predicts where a missing person could be from the last known position and the
time since: the paths a fast, typical and slow person could have reached, a
probability per path, the likely routes and the corridors they share. A request
file adds zones the person may avoid, destinations, distance statistics and a
team's pace model (`wayfarer pace calibrate -o`). A position off the paths pays the walk to them at the off-road pace
(`--no-off-trail` snaps it for free). `--polygons` draws each person's reach as
a polygon, `--max-edges` lists only the most probable paths (the rest is
`probability.unlisted`), and `--geojson` prints a map instead. `teams` plans teams onto search segments (taken as drawn) and `coverage` updates
the probability from the teams' GPS tracks and any search effort the host
measured (`efforts`: a probability of detection or seconds seen per path, grid
cell or polygon); both take a reach result's
`probability`. The requests and results are in `schema/sar-*.json`.

## The host protocol

An application that runs the compiler as a child process, rather than linking
the library, uses the host protocol (version 1):

```sh
wayfarer compile --protocol --request <request.json> [--parent-stdin]
```

The request is a file of JSON, a `CompileRequest` (above), the same JSON the
C ABI takes:

```json
{"input": "/data/monaco.osm.pbf", "output": "/data/routing.mrt",
 "scratchDir": "/tmp/wayfarer", "graphId": "monaco", "country": "MC", "threads": 4}
```

The protocol's own request is deprecated and will be removed before 1.0. It is
still read, with a warning on stderr, but takes none of the options added since
(`profiles`, ...):

```json
{"inputPbfPath": "/data/monaco.osm.pbf", "tempDir": "/tmp/wayfarer",
 "graphId": "monaco", "countryCode": "MC", "buildProfile": "desktop_full",
 "routeArchivePath": "/data/routing.mrt", "threads": 4}
```

Its fields map to the `CompileRequest`'s: `inputPbfPath` is `input`,
`routeArchivePath` `output`, `tempDir` `scratchDir`, `countryCode` `country`,
and `buildProfile` `"desktop_full"` / `"mobile_operational"` is `memory`
`"standard"` / `"low"`.

With `--parent-stdin` the host holds the child's stdin open for the life of
the job; when it closes (the host quit or crashed) the compile is cancelled,
cleans up and exits with status 130.

The child writes one JSON object per line on stdout; every event carries
`"protocolVersion": 1` and an `"event"`:

| `event` | Fields | When |
|---|---|---|
| `ingest` | `stage` (the ingest pass: `ingest_pass1_index`, `ingest_pass2_ways`, `ingest_pass2_relations`), `batchesRead`, `objectsRead`, `message`, `fraction` (of the pass, or `null`), `percent` | While reading the extract |
| `graph_progress` | `stage` (`finalize_graph`, `build_package`, `cch_order`, `write_package`), `rowsWritten`, `message`, `fraction` (of the stage, or `null`), `percent` | While building the graph and the package |
| `complete` | `graphNodeCount`, `directedEdgeCount`, `packageBytes`, `packageDatasetHash`, `packageContentHash` | Last, on success (exit status 0) |
| `error` | `message` | Last, on failure (exit status 1, or 130 when cancelled) |

`percent` is the share of the whole compile done, from 0 to 1; it never
decreases.

## License

Licensed under the Apache License, Version 2.0 (`LICENSE`). A package compiled
from OpenStreetMap data is a derived database under the Open Database License
1.0; see the `wayfarer-compiler` README.
