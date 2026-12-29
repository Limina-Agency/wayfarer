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
wayfarer compile <input.osm.pbf>... -o <routing.mrt> [--clip AREA] [--country CC] [--time-zone ZONE]
                 [--graph-id ID] [--scratch-dir DIR] [--low-memory] [--threads N]
                 [--profiles P,...] [--stored-potentials WHICH,...]
                 [--stored-turn-metrics P,...]
                 [--attributes GROUP,...] [--terrain FILE] [--container FILE]
wayfarer compile --request <request.json | ->
```

Compiles a package. Progress goes to stderr; the result goes to stdout as
JSON (`CompileResult`: the package's path, `byteLen`, `datasetHash`,
`formatVersion`, `costingModelVersion`, `graphId`, `country`, `nodeCount`,
`edgeCount` and the build `report`).

- Several inputs compile into one package, for an area across their borders;
  see [Across a border, or part of an extract](#across-a-border-or-part-of-an-extract).
- `--clip AREA`: compile only the roads inside the polygons of a GeoJSON file.
- `--country CC`: the ISO country code recorded in the package.
- `--time-zone ZONE`: the package's time zone, the local time its
  conditional restrictions are evaluated in: an IANA zone (`Europe/Warsaw`)
  or a POSIX TZ rule (default: the country's zone when it has one rule,
  else UTC).
- `--graph-id ID`: the package's graph id (default: the first input's file
  name without `.osm.pbf`).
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
  first route: `none`, or any of `all` (every stored profile's search arcs),
  profile names (the search arcs of the column that profile routes on) and
  `topology` (what a profile with costs of its own customizes on),
  comma-separated (default `wheeled,on_foot`). On Poland the car's search
  arcs add 165 MiB, the walking ones 236 MiB and the topology 264 MiB.
- `--stored-turn-metrics P,...`: the turn metrics the package stores, read
  in place: `none` (the default), or profiles with a stored column. A
  vehicle profile's answers its large matrices (from 100 cells) many times
  faster than cell by cell, without the engine building anything (which it
  does by itself only within a memory limit, by default up to about 5
  million edges; on Poland it needs 10.5 GiB); a walking profile's
  makes its long routes faster. Single car routes don't use them. The car's
  metric takes a package from 220 to 390 MiB on Małopolskie and from 2.4 to
  4.6 GiB on Poland, where the compile needs 7.8 GiB to build it.
- `--attributes GROUP,...`: optional attribute groups for future bicycle,
  truck and lane-level features: `all`, `none`, or any of `bicycle`,
  `truck`, `road-flags` and `lane-connectivity` (all four add about 0.3 %
  to a package). `elevation`, not part of `all`, stores climb, descent and
  grades per road segment sampled from `--terrain FILE`, a terrain file
  from `wayfarer terrain compile` (about 3.3 %); walking, bicycle and truck
  times then follow climbs and descents. Default `none`; `info`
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

  Only `input` and `output` are required. `additionalInputs` lists more
  extracts and `clip` names the GeoJSON file. `memory` is `"standard"` (default)
  or `"low"`. `schema/compile-request.json` in the repository describes it.

### Across a border, or part of an extract

A trip through the Tatras crosses from Poland into Slovakia, which are two
extracts. Compile both, cut to the area you need:

```sh
curl -LO https://download.geofabrik.de/europe/poland/malopolskie-latest.osm.pbf
curl -LO https://download.geofabrik.de/europe/slovakia-latest.osm.pbf
wayfarer compile malopolskie-latest.osm.pbf slovakia-latest.osm.pbf \
  --clip tatras.geojson --country PL -o tatras.mrt
wayfarer route tatras.mrt --from 49.2945,19.9515 --to 49.1393,20.2214 --geojson
```

`tatras.geojson` is a polygon drawn in a GIS or on geojson.io, in WGS 84
(`benchmarks/cross-border/tatras.geojson` in the repository is one). Its
geometries can be polygons with holes and multipolygons, in a feature or a
feature collection; where features overlap, the area is what any of them
covers.

- **At the edge of the area.** A road with any node inside is kept whole, so
  it can reach past the edge. A road or ferry that crosses the area without a
  node inside is left out. Draw the polygon a little larger than the area you
  route in.
- **Where extracts overlap**, a road both hold is taken from the newest
  extract, by the date in its header, so the order they are given in doesn't
  matter. When an extract has no
  date, the order given decides. Extracts more than a day apart get a
  warning: roads that changed in between may not join. Download them on the
  same day.
- **One country and time zone.** `--country` and `--time-zone` apply to the
  whole package. A speed limit tagged only as `urban` or `rural`, without a
  country, gets that country's value on both sides of the border; the result
  says so.
- **What the package records.** The polygon's hash is part of the package's
  dataset hash. It doesn't depend on where a ring starts, which way it runs
  or the order of the features. `wayfarer info` prints it as
  `region.boundaryHash`.
- **What an extract must be.** Sorted (as Geofabrik's and osmium's are) and
  without locations on ways. An extract with no roads in the area is a
  warning, and an error when none has any. `--container` takes neither
  several inputs nor `--clip`.

The warnings are printed on stderr and listed in the result's
`inputWarnings`. The cut files go to the scratch directory and are removed
once read. Małopolskie and Slovakia (556 MB) cut to the Tatras took 7 s,
452 MiB of memory (112 MiB of it not the mapped extracts) and 15 MiB of scratch
on a 4-core machine; both whole took 41 s, 1.3 GiB and 551 MiB
(`benchmarks/README.md`).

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
2 ms instead of 40 ms on Małopolskie, 24–28 ms instead of about 375 ms on
Poland and about 100 ms instead of 900 ms on Germany.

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
directory), `--nodes-per-pass N` road nodes located per pass over the
ways (default: as many as six tenths of the available memory holds; about
20 bytes a node when all fit in one pass, which reads the extract's nodes
into memory, otherwise about 10, the extract's nodes read once into a file
of the road nodes' locations), and `--part-edges N` (default 40,000,000): a bigger skeleton is
first cut into parts of about that size, each dissected on its own.
`--keep-roads DIR` keeps the extract's road ways (with their tags and
relations), road node ids, refs' locations and tagged road nodes in `DIR`,
about 15 bytes per way ref (Poland 0.75 GB), for `wayfarer split --roads
DIR` or `compile-bundle --roads DIR`.

`wayfarer split <input.osm.pbf> --map map.json -o DIR [--halo-m M]` writes
one input per container of the map (`DIR/c{index}.osm.pbf`): every road way
with a node within `M` metres (default 2000) of the container's cells,
whole, with its nodes and relations. With `--roads DIR`, the road extract
`wayfarer partition --keep-roads DIR` kept from the same extract, it doesn't
read the extract again (most of its time on a continent; only the
extract's length is checked) and writes the same inputs; remove `DIR`
afterwards.
`wayfarer compile-bundle <input.osm.pbf>
--map map.json -o DIR [--halo-m M] [--threads N] [--memory-gib G]
[--country CC] [--keep-inputs] [--inputs DIR] [--roads DIR]` splits the
extract that way
(or takes the inputs `wayfarer split` wrote in `DIR`), compiles every
container by the map (biggest input first, as many at once as their peak
memory predicted from their inputs fits `G`, default three quarters of the
machine's), and writes
`DIR/c{index}.mrt` and `DIR/manifest.json`; it prints a report of the split
and each compile as JSON. The packages are compiled into a staging directory
in `DIR` and moved into place, then the manifest, only once every container
compiled: a bundle already in `DIR` stays whole when the compile fails or is
interrupted. Last it stores, beside the manifest, the landmarks of cars and
walkers (`manifest.landmarks-*.bin`) and the containers' portals
(`manifest.portals.bin`), which the bundle's first routes would measure
otherwise; keep them with the bundle when you copy it.

`wayfarer bundle <region.mrt>... -o manifest.json` writes a bundle's manifest:
each region's path (relative to the manifest), region id, dataset and content
hashes, border hash, neighbours, portal edge counts and the columns whose
portal bounds it stores, and per column how the regions' portal edges matched.
A container compile stores those portal bounds (lower bounds between its
entering and leaving portal edges) for every column whose CCH metric it
stores, and `wayfarer info` lists them under `region.portalBoundColumns`.

## Routing on a package

```sh
wayfarer route <routing.mrt> (--from LAT,LNG [--via LAT,LNG ...] --to LAT,LNG | --stops FILE)
               [--profile wheeled|on_foot|tracked|emergency|legged|bicycle|truck]
wayfarer matrix <routing.mrt> (--source LAT,LNG ... --target LAT,LNG ... | --sources FILE [--targets FILE])
wayfarer nearest <routing.mrt> (--source LAT,LNG | --sources FILE) (--target LAT,LNG ... | --targets FILE)
                 [-k N] [--direction from_source|to_source]
wayfarer trip <routing.mrt> (--stop LAT,LNG --stop LAT,LNG ... | --stops FILE) [--start first|any]
              [--end last|any|return_to_start] [--metric cost|time_seconds|distance_m]
wayfarer isochrone <routing.mrt> (--from LAT,LNG | --area LAT,LNG ... | --origins FILE [--each] | --areas FILE)
                   [--minutes N ...] [--distance-m M ...] [--reverse] [--resolution-m M]
wayfarer snap <routing.mrt> (--at LAT,LNG | --points FILE) [--max-distance-m M]
wayfarer match <routing.mrt> (--request <trace.json | -> | --track FILE [--profile P]) [--samples]
```

Every command also takes `--profile P`, `--format json|geojson|csv` (or
`--geojson`) and `-o FILE`; every command but `snap` and `match` takes
`--closures FILE`. See [GIS files in and out](#gis-files-in-and-out).
The same commands take `--speeds FILE` and `--depart-at TIME`: see
[Time-of-day speeds](#time-of-day-speeds).

Each prints the engine's result as JSON on stdout (keys camelCase, as the C
ABI returns them). `route --geojson` prints a GeoJSON FeatureCollection
instead: the route's line and where each location snapped, ready for QGIS or
geojson.io; every other command has a GeoJSON and a CSV form too. `nearest` returns the `k` targets (1 by default) cheapest to reach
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
each), which reaches what the flags don't: overlays beyond closure layers,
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

## GIS files in and out

The query commands read point layers, closure layers and GPS tracks, and
write their results as GIS layers, so QGIS models, `ogr2ogr` pipelines and
shell scripts can use them with no binding. There is no GDAL dependency:
the formats are GeoJSON, CSV and GPX, and `ogr2ogr` converts anything else
(`ogr2ogr sites.geojson sites.gpkg`, `ogr2ogr out.gpkg result.geojson`).

```sh
# A drive-time matrix between every pair of sites, as a long CSV table
wayfarer matrix routing.mrt --sources sites.csv -o matrix.csv
# The two nearest hospitals from every address, with the road paths
wayfarer nearest routing.mrt --sources addresses.geojson --targets hospitals.geojson -k 2 \
                 --lines paths -o nearest.geojson
# 10- and 20-minute catchments of each fire station, with a flood extent closed
wayfarer isochrone routing.mrt --origins stations.geojson --each --minutes 10 --minutes 20 \
                   --closures flood.geojson -o catchments.geojson
# A field team's GPX track matched onto the paths
wayfarer match routing.mrt --track team1.gpx --profile on_foot --samples -o matched.geojson
```

**Input layers.** A layer flag (`--sources`, `--targets`, `--stops`,
`--origins`, `--areas`, `--points`, `--track`, `--closures`) takes a file, or
`-` for stdin. The format follows the extension (`.geojson` or `.json`,
`.csv`, `.tsv` or `.txt`, `.gpx`), else the content.

- GeoJSON: a FeatureCollection, a Feature, a bare geometry, a
  GeometryCollection or newline-delimited features. A legacy `crs` member
  must name WGS 84.
- CSV: a header row, comma, semicolon or tab separated. Coordinates come
  from `lat`/`latitude`/`y` and `lng`/`lon`/`long`/`longitude`/`x` columns
  (any case; `--lat-column` and `--lng-column` name others, and a decimal
  comma is read), or from a WKT column (`wkt`, `geometry`, `geom`) as QGIS
  writes it. Every other column is a property; plain numbers become
  numbers and codes such as `007` stay text.
- GPX: waypoints are points named by their `<name>`; each track and route
  is a line, with its points' `<time>`s.

Coordinates must be WGS 84 longitude and latitude (EPSG:4326); a layer in a
projected system is refused with the `ogr2ogr -t_srs EPSG:4326` that fixes
it. A point layer's features must be points (or one-point MultiPoints).
Results name each point by its id: the `--id-field` property or column if
given, else a GeoJSON feature's `id`, else an `id` property or column, else
its index from 0.

**Output.** `--format json` (the default) prints the result JSON as before.
`--format geojson` (or `--geojson`) writes a FeatureCollection, one feature
per line; `--format csv` writes one row per feature with the properties as
columns, and `lat` and `lng` for points. `-o FILE` writes to a file and,
without `--format`, takes the format from its extension (`.geojson`,
`.csv`; anything else is JSON). Property names are camelCase, as in the
result JSON; times are seconds and distances metres.

| Command | Features | Properties |
| --- | --- | --- |
| `matrix` | one per source and target pair (long format) | `sourceId`, `targetId`, `status` (`reachable`, `unreachable`, `no_candidate`, `failed`), `distanceM`, `durationS`, `cost`, `failureReason` |
| `nearest` | one per hit; a point with `error` for a source that reached none | `sourceId`, `targetId`, `rank` (from 1), `cost`, `distanceM`, `durationS` |
| `trip` | each stop in visiting order, then each leg (a CSV is the stops alone) | stops: `stopId`, `sequence` (from 1), `distanceM` and `durationS` travelled so far, the stop's own properties; legs: `sequence`, `fromId`, `toId`, `cost`, `distanceM`, `durationS` |
| `isochrone` | one MultiPolygon per contour (and per origin or area with `--each` or `--areas`) | `originId` or `areaId`, `metric` (`time_seconds`, `distance_m`), `contour` (in the metric's unit), `minutes` |
| `snap` | one point per input point, where it snapped | `id`, `snapped`, `snapDistanceM`, `edgeId`, the point's own properties |
| `match` | each matched stretch's line, and with `--samples` each matched sample (a CSV is the samples) | lines: `kind` = `path`, `trackId`, `subPath`, `distanceM`, `matchedSamples`, `breakReason`; samples: `kind` = `sample`, `trackId`, `sampleIndex`, `subPath`, `edgeId`, `distanceM`, `rawLat`, `rawLng` |
| `route` | the route's line and each location's snapped point (unchanged); a CSV is one summary row | as before, plus `stopId` with `--stops` |

`--lines straight|paths|none` picks how `matrix`, `nearest` and `trip` draw
the way between two points: a straight desire line (the default), the road
shapes of the cheapest path (whole edges, from its edge ids), or no
geometry. A pair of a point with itself has no geometry. Isochrone layers
draw the buckets' polygons (`--resolution-m` sets the grid cell).

With a layer of sources, `nearest` answers for each source; `isochrone
--origins` gives one isochrone for all the origins together (at most 64), or
one each with `--each`; `--areas` gives one per polygon. In JSON these print
a list of `{"id", "result"}` (or `"error"`) entries; a source that fails
doesn't stop the others.

**Closures.** `--closures FILE` (repeatable) turns a layer into the
request's overlays, so a flood extent or fire perimeter closes roads with no
recompile. Each point, line and polygon (each part of a Multi geometry) is
one overlay. Polygons close the roads inside their exterior ring (holes are
dropped with a warning); lines and points close the roads within
`--closure-distance-m` (default 20 m). `--closure-policy`
makes them `slow_go` (with `--closure-cost-multiplier`), `warning`,
`discount` or `open` instead of `no_go`. A feature's own `policy`,
`costMultiplier`, `speedKph`, `projectionDistanceM` and `profiles` (a list,
or names separated by commas) override the flags. A request takes at most
256 overlays and 100,000 points: dissolve or simplify a bigger layer first.

**Tracks.** `match --track` matches each GPX track or GeoJSON line on its
own. A layer of points (GeoJSON or CSV rows) is one track in file order, or
one per value of `--group-field` (a vehicle or team id). Times come from
GPX `<time>`, a GeoJSON line's `coordTimes`, or a point's `time`,
`timestamp`, `datetime` or `sampled_at` property (`--time-field` names
another), as ISO 8601 or epoch seconds or milliseconds; `heading` or
`course`, `speed` (m/s) and `accuracy` (m) properties are read too.

## Hazard scenarios: `wayfarer scenario` and `wayfarer criticality`

```sh
wayfarer scenario <routing.mrt> --request <scenario.json | -> [--closures FILE ...]
                  [--format json|geojson|csv] [-o FILE]
wayfarer criticality <routing.mrt> --request <scan.json | -> [--closures FILE ...]
                     [--format json|geojson|csv] [-o FILE]
```

`scenario` runs a matrix, a nearest-facilities query or an isochrone twice,
without and with a hazard's overlays (a flood extent, a fire perimeter,
closed bridges), and reports per cell, place or contour what changed:
`unchanged`, `slower`, `faster`, `cut_off`, `reconnected` or `unreachable`,
with the time and distance before and after, summaries, and for an
isochrone the area and roads lost and gained. `criticality` closes candidate
roads (listed edges, OSM ways, geometry, or every bridge, tunnel or ford in a
box) one at a time and ranks them by what each closure costs a set of trips;
Ctrl-C stops it with the candidates evaluated so far. `--request` takes the
JSON the C ABI's `wayfarer_scenario` and `wayfarer_criticality` take
(`schema/scenario-request.json`, `schema/criticality-request.json`), with
`overlaySets` too. `--closures` layers join the scenario's overlays, or the
scan's standing conditions (roads closed in the baseline and every
candidate's run). The GIS layer of a scenario has one point per matrix cell
(at its target, or its source for many sources and one target) or per
place, with `status`, `beforeDurationS`, `afterDurationS`, `deltaS` and the
distances; an isochrone's has the `before`, `after`, `lost` and `gained`
polygons of each contour (`part`, `contour`, `areaM2`). The criticality layer
has each ranked candidate's road with `rank`, `name`, `cutOffPairCount`,
`totalExtraS`, `worstExtraS` and the rest of its impact. See
[docs/hazard-scenarios.md](../docs/hazard-scenarios.md).

## Time-of-day speeds

`route`, `matrix`, `nearest`, `trip` and `isochrone` take a traffic speeds
document and a departure time:

```sh
# The morning-peak and mid-morning 15-minute catchments of a hospital
wayfarer isochrone malopolskie.mrt --from 50.0790,19.9100 --minutes 15 \
    --speeds peak.csv --depart-at 2026-12-08T08:00 -o peak.geojson
wayfarer isochrone malopolskie.mrt --from 50.0790,19.9100 --minutes 15 \
    --speeds peak.csv --depart-at 2026-12-08T11:00 -o offpeak.geojson
```

`--speeds FILE` reads a JSON document or a CSV of rules (`.csv` as CSV,
`.json` as JSON, any other name by its first character), binds it to the
package once and reports on stderr how many edges its rules select and which
selectors did not resolve (an edge id or OSM way not in the package, a rule
that selects nothing). `--depart-at` is ISO 8601: `2026-12-08T08:00` (or
with a space and seconds) is local time in the package's time zone, and
`…Z` or `…+01:00` an instant. Each command notes on stderr which rules hold
at the departure. Both flags override the `trafficSpeeds` and
`departureAtMs` of a `--request`. A document with time bands needs a
departure time. `--utc-offset +02:00` replaces the package's time zone, for a
package that spans two, and `wayfarer route` takes `--via-depart-at TIME` (or
`arrival`) for each waypoint, so that each leg is evaluated when it leaves.
The format, the semantics and the limits (one evaluation time per leg, no
live feed) are in
[`docs/time-of-day.md`](../docs/time-of-day.md).

## Travel-time rasters: `wayfarer raster`

```sh
wayfarer raster <routing.mrt> (--from lat,lng ... | --points FILE) --max-minutes N
                --bbox minLng,minLat,maxLng,maxLat [--cell-arcsec S] [--profile P]
                [--band time|road-distance|facility ...] [--reverse] [--seconds]
                [--terrain FILE] [--closures FILE] -o out.tif
wayfarer raster <routing.mrt> --request request.json -o out.tif
```

Writes a GeoTIFF (EPSG:4326, on the global arc-second lattice) with the
minutes to or from the nearest facility in every cell. The time covers the
roads and a walked leg across open ground, as a straight line or, with
`--terrain`, over a terrain file's surface. The command prints a JSON
summary. `--points` takes a point layer as the other commands do, and its
integer ids go into the facility band. See
[`docs/travel-time-rasters.md`](../docs/travel-time-rasters.md).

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
| `graph_progress` | `stage` (`finalize_graph`, `build_package`, `cch_order`, `write_package`), `rowsWritten`, `message`, `fraction` (of the stage, or `null`), `percent` | While building the graph and the package; with `clip` or `additionalInputs`, first with the stage `prepare_input`, before the ingest |
| `complete` | `graphNodeCount`, `directedEdgeCount`, `packageBytes`, `packageDatasetHash`, `packageContentHash` | Last, on success (exit status 0) |
| `error` | `message` | Last, on failure (exit status 1, or 130 when cancelled) |

`percent` is the share of the whole compile done, from 0 to 1; it never
decreases.

## License

Licensed under the Apache License, Version 2.0 (`LICENSE`). A package compiled
from OpenStreetMap data is a derived database under the Open Database License
1.0; see the `wayfarer-compiler` README.
