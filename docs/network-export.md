# Network export: the road network as GIS layers

`wayfarer export` writes a package's road network as the router sees it,
and the places where routing breaks, as layers any GIS reads: GeoJSON,
GeoJSON text sequences or CSV with WKT geometry. Analysts can see why a
route goes where it does (which roads a profile may use, in which
direction, how fast and at what cost); OpenStreetMap mappers get a list of
islands, traps and suspect restrictions to fix.

```sh
wayfarer export routing.mrt -o network.geojson                       # every edge, every profile
wayfarer export routing.mrt --layer all -o network.geojson           # + the diagnostics layers
wayfarer export routing.mrt --profile wheeled --bbox 19.92,50.05,19.96,50.07 -o centre.csv
wayfarer export routing.mrt --format geojsonseq > edges.geojsons     # stream to stdout
```

## Options

| Option | Meaning |
|---|---|
| `--layer L` | `edges` (default), `components`, `unreachable`, `restrictions` or `all`; repeatable or comma-separated |
| `--profile P` | The profiles to report, repeatable or comma-separated (default: every profile the package routes: `wheeled`, `tracked`, `emergency`, `on_foot`, `legged`, and `bicycle` and `truck` on packages compiled with their attribute groups) |
| `--bbox minLng,minLat,maxLng,maxLat` | Only what lies in the box (GeoJSON's order). An edge is inside when a segment of its line meets the box. Connectivity is still worked out on the whole network |
| `--format F` | `geojson`, `geojsonseq` (RFC 8142: a record separator, 0x1E, before each feature), `geojsonl` (newline-delimited) or `csv` |
| `-o FILE`, `--output FILE` | Where to write; the format comes from the extension (`.geojson`/`.json`, `.geojsons`, `.geojsonl`/`.ndjson`/`.jsonl`, `.csv`) unless `--format` says otherwise. Without `-o` (or with `-o -`), stdout |
| `--request FILE` | The library's request as JSON (`layers`, `profiles`, `bbox`, `format`, `costing`; `schema/network-export-request.json`); flags override its fields. `costing` takes a route request's costing options, so a truck's dimensions or a bicycle type change what the truck and bicycle columns say |

With several layers and `-o network.geojson`, each layer goes to a file of
its own: `network-edges.geojson`, `network-components.geojson`, … Each file
is written under a `.partial` name and renamed once complete. With `-o`, a
summary (files, feature counts, each profile's connectivity) is printed as
JSON on stdout. Several layers on stdout go into one GeoJSON collection or
sequence, each feature with a `networkLayer` property; CSV takes one layer.

Features are streamed one at a time, so memory doesn't grow with the
network. On Małopolskie (2.6 M edges, 1.1 M nodes) on a shared 4-core cloud
machine, the edges layer for all five profiles takes 9 s as CSV (1.0 GB),
11 s as newline-delimited GeoJSON and 13 to 15 s as a GeoJSON sequence or
collection (3.3 GB), with about 24 MiB of heap besides the package's mapped
pages; the three diagnostics layers take 5 s and 52 MiB. A box export is
faster: a 3 × 2 km box in Kraków (36,000 edges) takes 0.6 s.

## The layers

### `edges`

One LineString per package edge, in its direction of travel. An edge is one
direction along one stretch of road between junctions: a two-way street is
two features, each the other's `opposingEdgeId`, drawn on top of each other.
Coordinates keep 7 decimals (the package's precision).

| Property | Meaning |
|---|---|
| `edgeId` | The edge's id: what route results (`edgeIds`, `edgeAttributions[].edgeId`), overlays (`blockedEdgeIds`, edge ranges) and isochrone buckets name it by. Stable for one package; recompiling a changed extract renumbers edges |
| `opposingEdgeId` | The edge the other way along the same stretch, if any |
| `sharedEdgeInfoId` | The stretch both directions share |
| `osmWayId`, `fromOsmNodeId`, `toOsmNodeId` | The OpenStreetMap way and nodes (node ids on format-3 packages) |
| `roadClass`, `highway` | The class costing reads (`motorway` … `path`, `other`) and the OSM `highway` value |
| `name`, `ref` | Names |
| `lengthM` | Length in metres |
| `direction` | `forward` along the way's digitisation, `backward` against it |
| `bridge`, `tunnel`, `ferry`, `toll`, `ford`, `roundabout`, `link`, `destinationOnly` | Flags |
| `surface`, `tracktype`, `smoothness` | OSM values |
| `maxspeedKph`, `inferredSpeedKph` | The posted limit for this direction; the speed the compiler inferred where none is posted |
| `lanes`, `layer` | OSM `lanes` and `layer` |
| `climbM`, `descentM`, `gradePct`, `maxUpGradePct`, `maxDownGradePct` | Packages compiled with `--attributes elevation` only: climb and descent in the direction of travel, the net grade, and the steepest 100 m up and down |
| `conditional` | The way's `*:conditional` tags, ` \| `-separated |
| `<profile>Access` | The profile may travel the edge in this direction (`wheeledAccess`, `onFootAccess`, …) |
| `<profile>Oneway` | It may travel it but not its opposing edge |
| `<profile>SpeedKph`, `<profile>DurationS` | Its speed and travel time (null without access) |
| `<profile>Cost` | What the search pays for the edge: its time with the profile's preferences and penalties (a path's cost for `legged` is below its time, since it prefers paths) |

The per-profile values are the router's own: the stored cost column for
default options, or the costing model over the edge's stored attributes,
exactly as a route request with the same costing options reads them. A
route's edges appear here with the times its `edgeAttributions` give them
(the first and last edge are partly traversed). Conditional restrictions are
left out, as routes leave them out unless they set
`costing.conditionalRestrictionEvalAtMs`; set it in `--request` to see the
network at that time (read in the package's time zone). Turn costs and junction delays are not edge values and
are not in the layer.

### `components`

Per profile, every strongly connected component of its network except the
largest, as a MultiLineString of its edges (each stretch once). Inside a
component every junction reaches every other; a route can't leave it or
enter it. Connectivity is junction to junction over the edges the profile may
use; turn restrictions are left out, so a restriction can still cut off a
piece these layers show as connected.

| Property | Meaning |
|---|---|
| `profile` | The profile |
| `componentId` | Its rank by edge count (1 is the largest after the main network, which is 0 and not listed) |
| `nodeCount`, `edgeCount`, `lengthM` | Its size (`edgeCount` counts both directions) |
| `osmWayIds` | The first 20 ways it lies on, `;`-separated |

Typical causes: a road mapped without a connection to its neighbour (a gap
of a metre, or two ways crossing without a shared node), a parking area or
estate whose only entrance is tagged `access=private` or missing, an
`access=no` stretch closing off a piece, a footway network reached only by
steps tagged `foot=no`, a ferry missing its connection.

### `unreachable`

Per profile, every edge it may use outside its largest component, with how
it relates to the main network:

| `reachability` | Meaning | Usual cause |
|---|---|---|
| `cannot_leave` | Reached from the main network, but no way back: a route can enter and is trapped | A one-way street into a dead end, a one-way loop with no exit, a wrong `oneway` direction |
| `cannot_enter` | Leads to the main network, but can't be reached from it | A one-way leaving an area with no way in |
| `isolated` | Neither: an island (also in `components`) | As for components |

Properties: `edgeId`, `profile`, `reachability`, `componentId` (the
component both its ends are in, if one), `osmWayId`, `roadClass`, `name`,
`lengthM`.

### `restrictions`

The package's turn restrictions, via-way restrictions and conditional tags,
as lines: a turn as the last 30 m of the edge it forbids leaving and the
first 30 m of the edge it forbids entering, a via-way restriction as its
sequence trimmed the same way, a conditional tag as the way's stretch.

| Property | Meaning |
|---|---|
| `kind` | `turn`, `via_way` or `conditional` |
| `profiles` | The profiles it applies to, `;`-separated (a conditional: those its keys bind) |
| `edgeIds`, `osmWayIds` | Its edges and ways, `;`-separated |
| `viaOsmNodeId` | A turn's junction |
| `conditions` | A conditional's tags |
| `inconsistent` | It looks wrong (see the issues) |
| `issues` | `code` or `code:profile`, `;`-separated |

| Issue | Meaning |
|---|---|
| `unusable_edge:<profile>` | The restriction names an edge the profile can't use, so it does nothing for it. Inconsistent when that holds for every profile it applies to (a turn restriction onto a footway, a via way that is a cycleway) |
| `no_exit:<profile>` | With the junction's turn restrictions, a profile arriving on the edge has no way on: every edge it could take, U-turn included, is forbidden. Usually an `only_*` restriction whose `to` way is wrong or one-way the other way |
| `unparsed` | A conditional tag the engine can't read |
| `never_active` | A conditional whose condition the engine never evaluates as holding (a vehicle property such as `weight>7.5`, a sun time, a holiday alone): routing ignores it |
| `binds_no_profile` | A conditional whose key binds no profile (`bus`, `psv`, `maxweight`, …); informational |

Restrictions an `only_*` relation made are stored as the turns it forbids,
and relations the compiler could not resolve are not in the package (the
compile's quality report counts them).

## In QGIS

- **Open a layer**: drag the `.geojson`, `.geojsons` or `.geojsonl` file into
  QGIS, or *Layer → Add Layer → Add Vector Layer*. For a CSV, *Add Delimited
  Text Layer* with *Geometry definition: Well known text (WKT)* and the `WKT`
  field (GDAL picks the `WKT` column on its own when opened as a vector
  layer). The data are in WGS 84 (EPSG:4326).
- **Large exports**: a GeoJSON file of several gigabytes is slow to open and
  to draw; for a whole region, export CSV or a GeoJSON sequence and save it
  as a GeoPackage once (*Export → Save Features As…*), or limit the export
  with `--bbox` and `--profile`.
- **Style by speed**: *Symbology → Graduated* on `wheeledSpeedKph` (or an
  expression such as `"onFootSpeedKph"`), mode *Natural breaks*, a colour
  ramp from red to green. Edges a profile can't use have null speed: add a
  rule for `"wheeledAccess" = false` in grey, or filter them out with
  *Filter…* `"wheeledAccess"`.
- **Style by access**: *Categorized* on `wheeledAccess`, or a *Rule-based*
  style with one rule per profile. To see one-ways, *Rule-based* on
  `"wheeledOneway"` with a *Marker line* arrow symbol (placement *on central
  point*), which points in the edge's direction of travel.
- **Why a route goes where it does**: style by `wheeledCost / lengthM` (cost
  per metre): the router prefers low values. Load the route from
  `wayfarer route … --geojson` on top, and *Identify* an edge to compare its
  `edgeId` with the route's `edgeAttributions`.
- **Hide the doubled two-way lines**: filter `"direction" = 'forward' OR
  "opposingEdgeId" IS NULL` to draw each stretch once (the reverse edge's
  values are then on its twin).

## For mappers

1. Export the diagnostics for the area you map:
   `wayfarer export region.mrt --layer components,unreachable,restrictions --profile wheeled,on_foot -o qa.geojson`.
2. In QGIS, style `qa-unreachable` by `reachability` and `qa-restrictions` by
   `inconsistent`; sort the attribute table by `lengthM` or `edgeCount` to
   start with what matters most.
3. Open each place in the OSM editor: the `osmWayId`/`osmWayIds` and
   `viaOsmNodeId` properties are OSM ids (`https://www.openstreetmap.org/way/<id>`).
   Not every island is an error: a private estate or a closed military area
   is mapped right.
4. Recompile from a fresh extract once the fixes are in, and export again.

## From code

The layers come from the engine, so the Python package, a QGIS plugin or any
host can reuse them:

- `RoutingEngine::network_edges(&NetworkExportRequest)`: an iterator of
  `NetworkEdge` (attributes, per-profile values, line), lazy and in package
  order.
- `RoutingEngine::network_connectivity` and `network_restrictions`: each
  profile's components and unreachable edges, and the restrictions with
  their issues.
- `RoutingEngine::write_network(&request, &mut impl Write)` and
  `export_network_to_path(&request, path)`: the streamed writers.
- C: `wayfarer_export_network(package, request_json, cancel, out_json)`
  writes the layers to `"path"` (a `NetworkExportFileRequest`) and returns
  the summary; a cancel token stops it between features.
- Python: `wayfarer.geo.network(engine, "all", profiles=[...], bbox=...)`
  returns a GeoDataFrame per layer; `engine.network_layers(..., path=...)`
  streams them to files as the command does (see
  [the package README](../wayfarer-python/README.md#the-road-network-as-gis-layers)).
