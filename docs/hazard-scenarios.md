# Hazard scenarios and critical roads

Two questions come up in every flood, fire or bridge failure: *what does this
hazard do to the trips that matter* (who loses their nearest hospital, how
much longer does the ambulance take, how much of the 15-minute catchment is
gone), and *which roads, if they failed, would hurt most*. Wayfarer answers
the first with a **scenario** and the second with a **criticality scan**. Both
run on a compiled package with no recompile: a hazard is a set of overlays,
the same ones a route request takes.

| | Engine | C ABI | CLI | Python | Schema |
|---|---|---|---|---|---|
| Scenario | `RoutingEngine::compare_scenario` | `wayfarer_scenario` | `wayfarer scenario` | `Engine.scenario`, `wayfarer.geo.scenario_nearest` / `scenario_matrix` / `scenario_isochrones` | `schema/scenario-request.json`, `scenario-result.json` |
| Criticality scan | `RoutingEngine::scan_criticality` | `wayfarer_criticality` | `wayfarer criticality` | `Engine.criticality`, `wayfarer.geo.critical_roads` | `schema/criticality-request.json`, `criticality-result.json` |

Overlay sets (`"overlaySets"`) join either request through `wayfarer-service`,
the C ABI, the CLI and the Python package.

## A flood on the Vistula in Kraków

The example uses the Małopolskie package (`wayfarer compile` on
[Geofabrik's extract](https://download.geofabrik.de/europe/poland/malopolskie-latest.osm.pbf)).
The question: ten districts on both banks of the Vistula, six hospitals; when
the river floods its banks through the city, which districts lose their
nearest hospital, and how much longer does the drive take?

The flood extent is a GeoJSON polygon, as a GIS analyst would draw or export
it (`flood.geojson`):

```json
{"type": "FeatureCollection", "features": [{
  "type": "Feature", "properties": {"name": "Vistula flood extent"},
  "geometry": {"type": "Polygon", "coordinates": [[
    [19.880, 50.040], [19.880, 50.054], [19.940, 50.060], [20.000, 50.057],
    [20.060, 50.048], [20.060, 50.034], [20.000, 50.043], [19.945, 50.047],
    [19.900, 50.038], [19.880, 50.040]]]}}]}
```

The scenario's base is the question without the flood: here nearest
facilities, each district's nearest hospital by drive cost (`hospitals.json`;
`k` defaults to 1, the points are abridged):

```json
{"base": {"nearest": {
   "places": [{"lat": 50.0430, "lng": 19.9580}, {"lat": 50.0510, "lng": 19.9450}, ...],
   "facilities": [{"lat": 50.0115, "lng": 20.0055}, {"lat": 50.0830, "lng": 20.0240}, ...],
   "profile": "wheeled"}}}
```

Run it with the flood as a closure layer, which makes each polygon a `no_go`
overlay on the roads inside it:

```sh
wayfarer scenario malopolskie.mrt --request hospitals.json --closures flood.geojson
wayfarer scenario malopolskie.mrt --request hospitals.json --closures flood.geojson \
    -o after-the-flood.geojson     # one point per district, for QGIS
```

The same flood can sit in the request instead, as an overlay (polygon points
are `{lat, lng}`; a polygon covers the roads inside it, and
`projectionDistanceM` must be at least 1):

```json
{"base": {"nearest": {...}},
 "overlays": [{"geometryKind": "polygon", "policy": "no_go", "projectionDistanceM": 1,
               "points": [{"lat": 50.040, "lng": 19.880}, {"lat": 50.054, "lng": 19.880}, ...]}]}
```

`--closures` takes the other policies too: `--closure-policy slow_go
--closure-cost-multiplier 3` models water on the road that slows traffic
without closing it.

The base can also be a matrix (`{"base": {"matrix": <a matrix request>}}`,
every pair before and after) or an isochrone (`{"base": {"isochrone": <an
isochrone request>}}`, the catchment before and after, with
`pointsOfInterest` to check, such as care homes inside the 15-minute
contour).

In Python (`pip install "wayfarer-routing[geo]"`), the same flood on
GeoDataFrames, with the districts' and hospitals' columns kept:

```python
import geopandas as gpd
import wayfarer
import wayfarer.geo as wg

engine = wayfarer.Engine("malopolskie.mrt")
flood = gpd.read_file("flood.geojson")
after = wg.scenario_nearest(engine, districts, hospitals, flood)   # one row per district
after.attrs["summary"]                                              # the summary below
bridges = wg.critical_roads(engine, districts, hospitals, kinds=["bridge"],
                            bbox=(19.85, 50.0, 20.10, 50.10), max_candidates=2000, limit=10)
```

`wayfarer.geo.to_overlays` reads a layer as `--closures` does (a feature's
`policy` and other columns override the defaults), and `Engine.scenario` and
`Engine.criticality` take the JSON requests below as dicts. See the
[package README](../wayfarer-python/README.md#hazard-scenarios-and-critical-roads).

## Reading a scenario

On the Kraków example the summary reads (on the package used here):

```json
{"placeCount": 10, "unchangedCount": 6, "slowerCount": 1, "fasterCount": 1,
 "cutOffCount": 2, "reconnectedCount": 0, "unreachableCount": 0,
 "facilityChangedCount": 3, "comparedCount": 8,
 "totalExtraS": 1503.6, "meanExtraS": 188.0, "maxExtraS": 1515.7}
```

Kazimierz and Dębniki are `cut_off`: they lie inside the flood extent, so
the roads they snap to are closed. Płaszów is `slower`: its nearest hospital
is the same, 25 minutes further (667 s before, 2,183 s after), because its
direct roads are under water. The old town is `faster` by 12 s with a
different hospital: nearest means cheapest by route cost, and once the
cheapest one's road floods, the next cheapest is a little quicker to drive
to. The other six districts don't notice the flood. The flood reached 46,444
edges (`overlayEdgeCount`).

The result names the base (`kind`), how many overlays the scenario added
(`overlayCount`) and how many road edges they reached (`overlayEdgeCount`;
0 means the hazard missed the road network, which is worth checking before
reading anything else), then the comparison:

- **Status.** Each matrix cell or place is `unchanged`, `slower`, `faster`,
  `cut_off` (reachable before, not after), `reconnected` (the reverse, when
  an `open` overlay opens a road), or `unreachable` (neither). A change below
  `minChangeS` (1 s by default) counts as unchanged.
- **Before and after.** `before` and `after` are what the base request
  returns without and with the overlays, exactly: a cell's `durationS`,
  `distanceM`, `cost` and `edgeIds`, or a place's list of nearest facilities.
  `deltaS`, `deltaDistanceM` and `deltaCost` are after minus before when
  both are reachable.
- **Places.** A nearest place's `facilityChanged` says the nearest
  hospital is a different one; `extraS` is the extra time to the nearest one
  after, whichever it is.
- **Summary.** Counts per status, then for a matrix `totalBeforeS`,
  `totalAfterS`, `totalDeltaS`, `meanDeltaS` and `maxDeltaS` over the trips
  reachable both times (`comparedCount`); for nearest facilities
  `facilityChangedCount`, `totalExtraS`, `meanExtraS` and `maxExtraS`.
- **Isochrones.** Per contour, `lostEdgeCount` and `gainedEdgeCount` (the
  edge ids with `includeEdgeIds`), the area before, after, lost and gained
  in m² (`areaBeforeM2` ... `areaGainedM2`), and with polygons on, the lost
  and gained parts as GeoJSON MultiPolygons, all drawn on one grid, so
  before minus lost plus gained comes back to after (to within the grid's
  resolution, `resolutionM`). Each point of interest gets a status per
  contour (`cut_off` when it was inside the contour before and is not
  after).
- **`onlyChanged`.** `true` drops the unchanged cells and places, so a
  thousand-by-thousand matrix returns only what the hazard touched. The
  summary still counts every cell.

The GeoJSON layer puts each place (or each matrix cell, at its target) as a
point with `status`, `beforeDurationS`, `afterDurationS`, `deltaS`,
`beforeFacilityIndex` and `afterFacilityIndex`: colour by `status` and label
by `deltaS` and the map reads at a glance. An isochrone's layer has the
`before`, `after`, `lost` and `gained` polygons of each contour.

## Which bridges matter most

A criticality scan closes candidates one at a time and ranks them by what
each closure costs a set of trips: here every bridge in Kraków, over the same
districts and hospitals (`bridges.json`):

```json
{"places": [...], "facilities": [...], "profile": "wheeled",
 "candidates": {"auto": {"bbox": {"minLat": 50.0, "minLng": 19.85,
                                  "maxLat": 50.10, "maxLng": 20.10},
                         "kinds": ["bridge"]}},
 "maxCandidates": 2000, "limit": 10}
```

```sh
wayfarer criticality malopolskie.mrt --request bridges.json -o bridges.geojson
```

Candidates are `edges` (package edge ids, both directions unless
`bothDirections` is false), `osmWayIds`, `geometries` (a line or polygon
each, projected like an overlay, with an `id` to name it), and `auto`: every
bridge, tunnel or ford (`kinds`) in a box, one candidate per OSM way. Trips
are `origins` and `destinations` (every pair) or `places` and `facilities`
(each place's nearest facility, `direction` as in a nearest request).
`overlays` (and `--closures`, and overlay sets) are standing conditions: the
roads already closed in the baseline and in every candidate's run, so "which
bridge matters most *once the flood is in*" is the same scan with the flood
added.

Each ranked candidate has its `name` and road `geometry`, its `edgeIds`, and
its impact: `cutOffPairCount` (trips it cuts off), `changedPairCount`,
`totalExtraS` and `worstExtraS` (over the trips still possible),
`totalExtraDistanceM` and, for nearest facilities, `facilityChangedCount`.
`rankBy` orders them by cut-off trips then total extra time (`cut_off`, the
default), by total extra time (`total_extra_time`) or by worst extra time
(`worst_extra_time`); `limit` keeps the top ones and `minChangeS` sets what
counts as a change.

On Kraków, with these ten districts, no single bridge cuts anyone off: the
top of the ranking is two OSM ways of Wielicka (206 s extra for one
district each), then Most Dębnicki (101 s, and one district's nearest
hospital changes) and Most Powstańców Śląskich (44 s). A scan over more trips, or with
the flood as a standing condition, ranks differently: that is the point of
running it on the trips that matter.

A scan is bounded: `maxCandidates` (1,000 by default, at most 10,000) refuses
a bigger candidate list (Kraków's box holds 1,030 bridge ways, hence the
2,000 above), and `timeBudgetMs` or a cancel token (Ctrl-C in the
CLI) stops it with the candidates evaluated so far. Then `complete` is false,
`stopped` says why, and `unevaluatedCandidateIndexes` lists the rest.

**Speed.** Closing a road only removes options, so a trip whose cheapest
path never touched the candidate cannot change. The scan indexes the
baseline paths by edge and recomputes only the trips that cross each
candidate (`skipUnaffectedPairs`, on by default; `recomputedCellCount` and
`skippedPairCount` say how much it saved). The rankings are the same as
recomputing every trip. Measured on this example (release build):

| Kraków, 1,030 bridges, 10 places by 6 hospitals | Cells searched again | CPU time | Wall time |
|---|---|---|---|
| `skipUnaffectedPairs: true` (default) | 60 | 2.5 s | 5.5 to 6.3 s |
| `skipUnaffectedPairs: false` | 61,800 | 43.7 s | 92 to 97 s |

The rankings and every impact are identical. Opening the package and the
baseline take about 0.5 s of that; the times include the process, and the
wall times were taken on a 4-core machine under heavy load. On Monaco's 229
bridges and tunnels and 49 trips (debug build) the scan searches 157 cells
again instead of 11,221: 0.9 s instead of 16.3 s.

## Sharing a scenario: overlay sets

A scenario is only as useful as everyone's agreement on what it contains. An
**overlay set** (`schema/overlay-set.json`, `wayfarer-service`'s
`overlay_set`) is a small versioned file of overlay items that an analyst
can hand to everyone running the scenario:

```json
{"format": "wayfarer-overlay-set", "formatVersion": 1,
 "setId": "vistula-flood-2026-09", "version": 3, "createdAtMs": 1789000000000,
 "author": "gis-desk",
 "package": {"graphId": "malopolskie", "datasetHash": "ec3582e4…"},
 "items": [
   {"itemId": "flood-extent", "version": 3, "kind": "block",
    "geometry": {"kind": "polygon", "projectionDistanceM": 1,
                 "points": [[50.040, 19.880], [50.054, 19.880], ...]},
    "note": "Flood extent 14:00", "provenance": "IMGW forecast"},
   {"itemId": "debnicki-bridge", "version": 1, "kind": "block",
    "edges": [{"edgeId": 1234567, "startFraction": 0.0, "endFraction": 1.0}],
    "geometry": {"kind": "line", "points": [[50.0505, 19.9285], [50.0490, 19.9300]]}}
 ]}
```

Add it to any scenario or criticality request as `"overlaySets": [<set>, ...]`
(at most 16; sets with the same `setId` merge first, the higher item version
winning). The set names the package it was made on by its **dataset hash**
(`wayfarer info` prints `datasetHash`):

- On that package, items apply by their stored `edges`, exactly as the
  analyst drew them: everyone with the same package and the same set gets the
  same answer, to the second.
- On any other package (a newer extract, a neighbouring region), the edge ids
  mean nothing, so each item is re-projected from its `geometry`, which a set
  always keeps. An item with edges and no geometry is skipped and reported.

The result's `overlaySets` reports, per set, its `setId` and `setVersion`,
whether it was `boundToPackage`, how many items applied by edges
(`boundItemCount`) or by geometry (`reprojectedItemCount`), and any
`skippedItemIds`, so a reader can tell whether their answer is the analyst's
exact scenario. A `contentHash` (BLAKE3 of the canonical JSON) rejects a file
that was altered in transit; deleted items stay as tombstones, so a
re-opened road propagates with the next version of the set.
