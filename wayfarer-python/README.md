# wayfarer-routing (Python)

Offline road and walk routing for Python, in-process: compile an
OpenStreetMap extract into a routing package on your own machine, then run
routes, matrices, nearest-facility searches, isochrones and map matching on
it from a notebook, along with flood and closure scenarios, critical-road
scans, travel-time rasters, time-of-day traffic speeds, search and rescue
planning and the road network itself as GIS layers. No routing server, no
Java, no network once you have the extract.

```sh
pip install wayfarer-routing            # the engine and the compiler
pip install "wayfarer-routing[geo]"     # + GeoPandas helpers (geopandas, shapely, pandas)
pip install "wayfarer-routing[duckdb]"  # + SQL functions for DuckDB (duckdb, numpy, pyarrow)
```

The distribution is `wayfarer-routing` (the name `wayfarer` on PyPI belongs to
another project); the import name is `wayfarer`. Wheels are abi3: one wheel per
platform for CPython 3.10 and later, on Linux (x86-64, arm64), macOS (arm64,
x86-64) and Windows (x86-64). The GeoPandas and DuckDB extras follow their own
packages' Python support (3.11 and later for their current releases).

## A notebook: walking access to schools and hospitals in Małopolskie

```python
import geopandas as gpd
import wayfarer
import wayfarer.geo as wg

# 1. Compile the region once (under a minute on a 4-core machine; the
#    extract is from https://download.geofabrik.de/europe/poland/).
wayfarer.compile(
    "malopolskie-latest.osm.pbf",
    "malopolskie.mrt",
    country="PL",
    profiles=["wheeled", "on_foot"],
    stored_potentials=["wheeled", "on_foot"],   # fast first walk and drive
    progress=lambda p: print(f"{p['overall']:4.0%} {p['message']}"),
)
engine = wayfarer.Engine("malopolskie.mrt")

# 2. Points of interest: any GeoDataFrame of points. Here from files exported
#    from OSM (any CRS: the helpers reproject to EPSG:4326).
schools = gpd.read_file("schools.gpkg")        # columns: osm_id, name, geometry
hospitals = gpd.read_file("hospitals.gpkg")

# 3. 15-minute walk isochrones around each school, one polygon per school,
#    keeping the schools' columns.
walk = wg.isochrones(engine, schools, minutes=[15], profile="on_foot")
walk.plot(alpha=0.3)
walk.to_file("school-walksheds.gpkg")          # writing files needs GDAL (pyogrio)

# Population (or any layer) within walking distance:
covered = walk.dissolve().geometry.iloc[0]

# 4. Drive times from every school to every hospital, long format.
od = wg.matrix(engine, schools, hospitals, profile="wheeled",
               origin_id="osm_id", destination_id="osm_id")
od["minutes"] = od["durationS"] / 60
nearest_hospital = od.loc[od.groupby("originId")["durationS"].idxmin()]

# 5. Or directly: the 3 nearest hospitals per school, with time and distance.
top3 = wg.nearest(engine, schools, hospitals, k=3, profile="wheeled",
                  source_id="osm_id", facility_id="osm_id")

# 6. The route from each school to its nearest hospital, as LineStrings
#    (row pairs: the n-th origin to the n-th destination).
first = top3[top3["rank"] == 1]
lines = wg.routes(engine,
                  schools.set_index("osm_id").loc[first["sourceId"]],
                  hospitals.set_index("osm_id").loc[first["facilityId"]])
```

The helpers run independent requests (one isochrone per school, one route per
pair) on a thread pool; the engine releases the GIL, so they use every core.

## The engine

```python
import wayfarer

engine = wayfarer.Engine("monaco.mrt")          # memory-mapped: opening is cheap
engine.info()                                   # graph id, hashes, counts, memory

# Keyword forms; points are (lat, lng) tuples, {"lat", "lng"} dicts, or
# anything with __geo_interface__ (a shapely Point: lng, lat).
route = engine.route_points([(43.7397, 7.4275), (43.7290, 7.4160)],
                            profile="wheeled", geometry_format="geojson")
route["distanceM"], route["durationS"], route["geojson"]

engine.matrix_points(sources, targets, "on_foot")
engine.nearest_points(source, facilities, k=3)
engine.trip_points(stops, end="return_to_start")
engine.isochrone_point((43.7397, 7.4275), minutes=[5, 10], profile="on_foot")
engine.match_points(gps_points, times_ms=times)
engine.snap_point((43.7397, 7.4275))
engine.pairwise(sources, targets)               # sources[i] -> targets[i]
engine.area_isochrone_points(park_ring, minutes=[10])
engine.raster_points(clinics, max_minutes=30, bbox=(7.40, 43.72, 7.44, 43.75))
engine.network_layers("edges", bbox=(7.41, 43.73, 7.43, 43.74))
engine.sar_reach_point((43.7397, 7.4275), hours=2)

# The full requests: the same JSON as the C library and `wayfarer route
# --request` take (schema/ in the repository), as dicts or JSON text.
engine.route({
    "locations": [{"point": {"lat": 43.7397, "lng": 7.4275}},
                  {"point": {"lat": 43.7290, "lng": 7.4160}}],
    "profile": "on_foot",
    "overlays": [...],                          # closures, slow-go areas, ...
})
engine.matrix(...); engine.nearest(...); engine.trip(...); engine.isochrone(...)
engine.area_isochrone(...); engine.match(...); engine.snap(...); engine.project(...)
engine.scenario(...); engine.criticality(...)
engine.sar_reach(...); engine.sar_plan_teams(...); engine.sar_coverage(...)
engine.travel_time_raster(...); engine.export_network(...)
```

Results are dicts with the engine's camelCase keys. `wayfarer.types` has every
request and result as a `TypedDict` (generated from `schema/`), and the package
ships type stubs (`py.typed`), so editors and mypy check requests.

`wayfarer.compile(pbf, output, *, clip, country, graph_id, threads, memory,
profiles, stored_potentials, stored_turn_metrics, attribute_groups, time_zone, terrain,
scratch_dir, progress, timeout, cancel)` compiles in the calling process, with
the GIL released; the package is the same bytes the `wayfarer compile` command
writes. `pbf` can be a list of extracts, for an area across their borders, and
`clip` a GeoJSON file of polygons in EPSG:4326
(`area.to_crs(4326).to_file("area.geojson")`) to compile only the roads
inside. `wayfarer.compile_request(dict)` takes the CLI's `--request` JSON.
`wayfarer.verify(path)` checks a package and returns a trust token for
`Engine(path, trust_token=...)`. `wayfarer.compile_terrain(...)` compiles a
terrain file (see [Travel-time rasters and terrain](#travel-time-rasters-and-terrain)).

### Threads, timeouts and cancellation

- One `Engine` serves any number of threads at once; every search runs with
  the GIL released.
- Every request method takes `timeout` (seconds) and `cancel` (a
  `wayfarer.CancelToken`, cancellable from any thread). On the main thread,
  Ctrl-C (or the notebook's interrupt button) stops a running request too.
- `engine.close()` (or `with wayfarer.Engine(...) as engine:`) releases the
  package; requests in flight finish first.

### Errors

Every error is a `wayfarer.WayfarerError` with the engine's `code` and the
whole error object as `details` (route errors carry the search's
`diagnostics` and the failed leg's `segmentIndex`):

| Exception | When | Codes |
|---|---|---|
| `InvalidRequestError` (a `ValueError`) | the request doesn't parse or breaks a limit, or a file can't be written | `invalid_argument`, `invalid_request`, `request_too_large`, `invalid_overlay_set`, `invalid_traffic_speeds`, `not_enough_data` (pace calibration), `terrain`, `io` |
| `PackageError` | the package can't be opened or verified | `not_found`, `io`, `invalid_package`, `outdated_package`, `package_too_new`, `unsupported` |
| `RouteError` | no answer | `no_candidate`, `no_path`, `disconnected`, `no_match`, ... |
| `CancelledError` | the `CancelToken` was cancelled | `cancelled` |
| `DeadlineExceededError` (a `CancelledError` and a `TimeoutError`) | the `timeout` passed | `deadline_exceeded` |
| `CompileError` | the compile (or terrain compile) failed | `failed`, `source`, `compile_failed` |
| `InternalError` | a bug | `internal` |

Every result starts with `apiVersion` (`1`) and `warnings`, as the C
library's do; a request may send `apiVersion`, and any other value fails
with `unsupported_api_version`. A request that is answered can still draw
warnings (an unknown key, a snake_case alias, a deprecated value): each is
in the result's `warnings` and is also issued as a `wayfarer.WayfarerWarning`
through Python's `warnings`, with its `code` and `path`.

## Hazard scenarios and critical roads

What does a flood do to the trips that matter, and which bridge, if it
failed, would hurt most? A **scenario** runs a query twice, without and with
a hazard's overlays (a flood extent, a fire perimeter, closed bridges), and
reports what changed; a **criticality scan** closes candidate roads one at a
time and ranks them by what each closure costs a set of trips. Both run on
the compiled package with no recompile. The guide, with a worked example on
Kraków, is [docs/hazard-scenarios.md](../docs/hazard-scenarios.md).

```python
import geopandas as gpd
import wayfarer
import wayfarer.geo as wg

engine = wayfarer.Engine("malopolskie.mrt")
districts = gpd.read_file("districts.gpkg")   # points
hospitals = gpd.read_file("hospitals.gpkg")   # points
flood = gpd.read_file("flood.geojson")        # polygons, any CRS

# Who loses their nearest hospital, and how much longer is the drive?
after = wg.scenario_nearest(engine, districts, hospitals, flood, facility_id="name")
after[["name", "status", "beforeDurationS", "afterDurationS", "extraS"]]
after.attrs["summary"]                        # counts per status, total and worst extra time
after.plot(column="status", legend=True)

# Which bridges matter most for those trips, with the flood already in?
bridges = wg.critical_roads(engine, districts, hospitals, kinds=["bridge"],
                            standing=flood, limit=10)
bridges[["rank", "name", "cutOffPairCount", "totalExtraS"]]
bridges.to_file("critical-bridges.gpkg")
```

| Function | Returns |
|---|---|
| `to_overlays(layer, policy="no_go", projection_m=None, ...)` | The layer's polygons, lines and points as overlay dicts, as the CLI's `--closures` reads them: one per part, polygons by their exterior ring; a row's `policy`, `costMultiplier`, `speedKph`, `projectionDistanceM` and `profiles` columns override the keywords. |
| `scenario_nearest(engine, places, facilities, hazard, profile=...)` | The places (GeoDataFrame, input columns kept) with `status` (`unchanged`, `slower`, `faster`, `cut_off`, `reconnected`, `unreachable`), `beforeFacilityId`, `afterFacilityId`, `beforeDurationS`, `afterDurationS`, `extraS`, `beforeDistanceM`, `afterDistanceM`, `facilityChanged`. |
| `scenario_matrix(engine, origins, destinations, hazard, profile=...)` | DataFrame, long format: `originId`, `destinationId`, `status`, the duration and distance before and after, and their deltas. |
| `scenario_isochrones(engine, points, hazard, minutes=[15], profile=...)` | GeoDataFrame: per point and contour the `before`, `after`, `lost` and `gained` polygons (`part`) with `areaM2`, `lostEdgeCount` and `gainedEdgeCount`. |
| `critical_roads(engine, places, facilities, profile=..., kinds=..., candidates=...)` | GeoDataFrame of the ranked candidates' roads: `rank`, `candidateId`, `source`, `osmWayId`, `name`, `cutOffPairCount`, `changedPairCount`, `totalExtraS`, `worstExtraS`, `facilityChangedCount`, ... Trips are each place to its nearest facility, or every pair with `trips="matrix"`; candidates are bridges, tunnels or fords in `bbox` (default: around the trips), the parts of a `candidates` layer, `edges` or `osm_way_ids`. |

A hazard is a GeoDataFrame or GeoSeries (any CRS) or a list of overlay
dicts; `policy` and `projection_m` set the defaults of a layer's features.
`overlay_sets` takes overlay set documents (`schema/overlay-set.json`), the
shareable form of a scenario, and `standing` takes the roads already closed
(in both runs of a scenario, and in the baseline and every candidate of a
scan). The summaries and how far a scan got (`complete`, `stopped`,
`candidateCount`, ...) are in the frame's `attrs`; a hazard that reaches no
road, and a scan stopped by its `time_budget_s`, `timeout` or `cancel`, draw
a warning.

On the engine, `engine.scenario(request)` and `engine.criticality(request)`
take the full requests (`schema/scenario-request.json`,
`schema/criticality-request.json`, the C library's and the CLI's JSON), and
the keyword forms build them from points:

```python
engine.scenario_nearest_points(places, hospitals, overlays, k=1, direction="to_source")
engine.scenario_matrix_points(sources, targets, overlays, only_changed=True)
engine.scenario_isochrone_point(station, overlays, minutes=[15],
                                points_of_interest=care_homes)
engine.criticality_points(places, hospitals, kinds=["bridge", "tunnel"],
                          bbox=(19.85, 50.0, 20.10, 50.10), limit=10)
engine.criticality_points(origins=a, destinations=b, edges=[1234, 5678],
                          overlays=flood, time_budget_s=60)
```

A criticality scan that its time budget, `timeout` or `cancel` stops returns
the candidates evaluated so far (`"complete": false`, `"stopped"`,
`"unevaluatedCandidateIndexes"`) instead of raising; only a scan stopped
before its baseline finished raises.

## Time of day and traffic speeds

Every keyword form (`route_points`, `matrix_points`, `nearest_points`,
`trip_points`, `isochrone_point`, `area_isochrone_points`) and the
`wayfarer.geo` helpers `isochrones`, `matrix`, `nearest` and `routes` take
`depart_at` and `traffic_speeds`. The guide is
[docs/time-of-day.md](../docs/time-of-day.md).

```python
# When the trip leaves: a naive datetime or ISO text is local time in the
# package's time zone (daylight saving included); an aware datetime, ISO text
# with Z or an offset, or an int of UTC milliseconds is an instant.
engine.departure_ms("2026-12-08T08:00")        # -> UTC ms for "Tuesday 08:00 local"

# Waiting at a stop: one time per leg, None to go on when the leg before arrives.
trip = engine.route_points([a, b, c], depart_at="2026-12-08T08:00",
                           leg_departures=[None, "2026-12-08T11:00"])
trip["legTimes"]                               # each leg's departureAtMs, arrivalAtMs

# Local time at the request's own offset (seconds), for a package that spans two zones.
engine.route_points(points, depart_at="2026-12-08T08:00", options={"utcOffsetS": 7200})

# Traffic speeds: a document (schema/traffic-speeds.json), or a JSON or CSV
# file of one (docs/time-of-day.md, "CSV form").
speeds = wayfarer.read_traffic_speeds("peak.csv")
engine.bind_traffic_speeds(speeds)             # what each rule selected; reused after
peak = engine.route_points(points, depart_at="2026-12-08T08:00", traffic_speeds=speeds)
noon = engine.route_points(points, depart_at="2026-12-08T12:00", traffic_speeds=speeds)

# Speed zones drawn in a GIS (a school zone, roadworks, a congested corridor):
zones = gpd.read_file("speed-zones.gpkg")      # columns: speedKph or factor, days, start, end
speeds = wg.to_traffic_speeds(zones)
od = wg.matrix(engine, schools, hospitals, depart_at="2026-12-08T08:00", traffic_speeds=speeds)
```

The engine binds a document to the package (resolves every rule to edges)
once and keeps the last few, so a batch that carries the same document binds
it once. A document with time bands needs a departure time: the engine never
reads the clock. `wayfarer.parse_traffic_speeds(text)` reads JSON or CSV text.

## Travel-time rasters and terrain

Minutes to the nearest facility for every cell of a grid, over the roads and
the ground between them, as `wayfarer raster` computes it
([docs/travel-time-rasters.md](../docs/travel-time-rasters.md)):

```python
# In memory, as NumPy: shape (bands, height, width), NaN where unreached.
result = engine.raster_points(clinics, max_minutes=60, bbox=(19.7, 49.9, 20.3, 50.2),
                              cell_arcsec=3, bands=["time", "facility"])
minutes, nearest_clinic = wayfarer.raster_array(result)
transform = wayfarer.raster_transform(result)  # rasterio.Affine(*transform), EPSG:4326

# Or a GeoTIFF (Deflate, written whole or not at all).
engine.raster_points(clinics, 60, bbox, path="access.tif")

# From a GeoDataFrame of facilities; the box defaults to theirs plus a margin.
result = wg.travel_time_raster(engine, clinics_gdf, 60, facility_id="clinic_id")
result["values"], result["transform"]
```

`direction="reverse"` measures travel to the facility; `off_road` prices the
walk between a cell and the road (`maxDistanceM`, `paceMps`, `factor`). With
`terrain=` (a terrain file) that walk is priced over the ground instead of a
straight line. `wayfarer.compile_terrain` builds one from DEM and land-cover
tiles and an OSM extract, as `wayfarer terrain compile` does:

```python
wayfarer.compile_terrain(
    [["tiles/gem15"], ["tiles/glo30"]],        # height tiers, best first
    "tatra.wtr",
    bbox=(19.84, 49.2, 20.12, 49.38),          # min_lng, min_lat, max_lng, max_lat
    land_cover="tiles/worldcover",
    osm="malopolskie.osm.pbf",
    progress=lambda p: print(f"{p['fraction']:4.0%}"),
)
engine.raster_points(huts, 120, bbox, profile="on_foot", terrain="tatra.wtr")
wayfarer.compile("malopolskie.osm.pbf", "routing.mrt",
                 attribute_groups=["elevation"], terrain="tatra.wtr")  # slopes for walkers, bikes and trucks
```

## The road network as GIS layers

What the engine routes on, for maps, data-quality checks and joins back to
your own data, as `wayfarer export` writes it
([docs/network-export.md](../docs/network-export.md)):

```python
edges = wg.network(engine, profiles=["wheeled", "on_foot"], bbox=district_gdf)
edges[["edgeId", "osmWayId", "roadClass", "wheeledSpeedKph", "onFootDurationS"]]
layers = wg.network(engine, "all")             # edges, components, unreachable, restrictions
layers["components"].plot(column="profile")    # islands a profile can't leave or reach

# A whole country: stream to files instead (GeoJSON, GeoJSON sequence or CSV).
engine.network_layers("all", path="network.geojson")   # network-edges.geojson, ...
```

## Search and rescue

`engine.sar_reach_point(last_known, hours, pace=..., polygons=True)` predicts
where a missing person could be (the full requests are `sar_reach`,
`sar_plan_teams` and `sar_coverage`). A team's own pace makes the prediction
theirs: `wayfarer.calibrate_pace(gpx_files, label="team A", trail="path")`
fits a walking pace model to GPS tracks, as `wayfarer pace calibrate` does,
and `wayfarer.default_pace_model()` is the built-in one.

```python
team = wayfarer.calibrate_pace(["walk-1.gpx", "walk-2.gpx"], label="team A")
reach = engine.sar_reach_point((49.2329, 19.9817), hours=6, pace=team["model"],
                               polygons=True)
```

## GeoPandas helpers (`wayfarer.geo`)

| Function | Returns |
|---|---|
| `isochrones(engine, points, minutes=[...], profile=..., distances_m=None)` | GeoDataFrame: the input's columns, `minutes` / `distanceM`, a (Multi)Polygon per row and contour. Polygon rows get an area isochrone. |
| `matrix(engine, origins, destinations=None, profile=...)` | DataFrame, long format: `originId`, `destinationId`, `durationS`, `distanceM` (NaN where unreachable). Split into several requests past `wayfarer.MAX_MATRIX_CELLS` cells. |
| `nearest(engine, sources, facilities, k=1, profile=...)` | DataFrame: `sourceId`, `facilityId`, `rank`, `durationS`, `distanceM`, `cost`. |
| `routes(engine, origins, destinations, profile=...)` | GeoDataFrame of LineStrings: `originId`, `destinationId`, `distanceM`, `durationS`, `cost`. Row pairs, not a matrix. |
| `match(engine, track, profile=..., track_id=None, time_column=None)` | GeoDataFrame of matched LineStrings, one per matched stretch. Points (in order, grouped by `track_id`) or one LineString per track. |
| `scenario_nearest`, `scenario_matrix`, `scenario_isochrones`, `critical_roads`, `to_overlays` | See [Hazard scenarios and critical roads](#hazard-scenarios-and-critical-roads). |
| `network(engine, layers="edges", profiles=None, bbox=None)` | The road network: a GeoDataFrame per layer (`edges`, `components`, `unreachable`, `restrictions`; a dict of them for several). See [The road network as GIS layers](#the-road-network-as-gis-layers). |
| `to_traffic_speeds(zones, speed_kph=None, factor=None, ...)` | A traffic speeds document from a layer of speed zones: one rule per part, the row's `speedKph` or `factor`, `days`, `start`, `end`, `profiles`, `direction`, ... columns. See [Time of day and traffic speeds](#time-of-day-and-traffic-speeds). |
| `travel_time_raster(engine, facilities, max_minutes, bbox=None, ...)` | The raster's summary with `values` (NumPy, `(bands, height, width)`) and `transform`, or a GeoTIFF with `path=`. See [Travel-time rasters and terrain](#travel-time-rasters-and-terrain). |

Points are WGS 84 (EPSG:4326): inputs with another CRS are reprojected with
`to_crs`, inputs without a CRS are taken as EPSG:4326, and outputs are
EPSG:4326. Ids come from the column you name (`origin_id="osm_id"`) or the
frame's index. `errors="ignore"` keeps going past rows with no answer (with the
code in an `error` column) instead of raising. `isochrones`, `matrix`,
`nearest` and `routes` take `depart_at` and `traffic_speeds`. The module needs
only shapely, pandas and geopandas, not GDAL.

## SQL with DuckDB (`wayfarer.duckdb`)

```python
import duckdb, wayfarer, wayfarer.duckdb

con = duckdb.connect()
engine = wayfarer.Engine("malopolskie.mrt")
wayfarer.duckdb.register(con, engine, profile="wheeled")

con.sql("""
    SELECT s.name, wayfarer_duration(s.lat, s.lng, 50.0614, 19.9366) / 60 AS minutes
    FROM read_csv('schools.csv') s ORDER BY minutes
""")

# A matrix between two queries' points, into a table.
wayfarer.duckdb.matrix(con, engine,
    "SELECT osm_id AS id, lat, lng FROM schools",
    "SELECT osm_id AS id, lat, lng FROM hospitals",
    "school_hospital_od")
```

`register` adds `wayfarer_duration(lat1, lng1, lat2, lng2)` (seconds),
`wayfarer_distance(...)` (metres), `wayfarer_duration_for(..., profile)` and
`wayfarer_distance_for(..., profile)` (a profile per row; DuckDB's Python
functions can't be overloaded) and `wayfarer_route_geojson(...)` (a GeoJSON
LineString, for the spatial extension's `ST_GeomFromGeoJSON`). They are NULL
where an input is NULL or there is no path, and vectorised: rows of a batch
that share an origin run as one matrix row.

## What stays on the command line

The Python package covers every query, analysis and compile the engine has.
A few operator tools stay with the `wayfarer` command: splitting a continent
into a bundle of packages (`partition`, `split`, `compile-bundle`, `bundle`,
`match-portals`, `virtual-seam`), `terrain inspect`, and `info`/`verify` as
printed reports (`Engine.info()` and `wayfarer.verify` return the same data).
Turn-by-turn navigation progress (`wayfarer_navigation_*`) is in the C library
for apps.

## Building from source

The package is a PyO3 extension over the repository's Rust crates, built with
[maturin](https://www.maturin.rs). From this directory:

```sh
python -m venv .venv && . .venv/bin/activate
pip install "maturin>=1.9.4,<2" pytest geopandas duckdb pyarrow
maturin develop --release        # build and install into the venv
pytest                           # compiles fixtures/monaco.osm.pbf, tests every call
python scripts/generate_types.py # after schema/ changes: regenerate wayfarer/types.py
```

`wayfarer-python` is a Cargo workspace of its own, with its own `Cargo.lock`
and `target/`, not a member of the repository's workspace: PyO3 needs a Python
for the target whenever it builds, which `cargo test --workspace`, the MSRV,
32-bit, Windows and mobile CI jobs don't have. `.github/workflows/python.yml`
builds, lints and tests it. maturin 1.9.4 and later set
`PYO3_BUILD_EXTENSION_MODULE` for wheels, so the crate has no
`extension-module` feature. Cargo features: `sar` (the `sar_*` methods) and
`mimalloc` (the extension's allocator), both on by default. Terrain (the
terrain compiler and rasters priced over a terrain) is always built in.

## Releasing

A `wayfarer-python-v<version>` tag builds the abi3 wheels and the sdist
(`.github/workflows/python.yml`) and publishes them to PyPI with
[trusted publishing](https://docs.pypi.org/trusted-publishers/): no API token
is stored. Before the first release a maintainer:

1. On PyPI, adds a (pending) trusted publisher for the project
   `wayfarer-routing`: owner `Limina-Agency`, repository `wayfarer`, workflow
   `python.yml`, environment `pypi`.
2. On GitHub, creates the `pypi` environment (Settings, Environments),
   optionally with required reviewers so each upload waits for approval.

The version comes from `wayfarer-python/Cargo.toml`; keep it in step with the
workspace's. Running the workflow by hand (workflow_dispatch) builds the
wheels as artifacts without publishing.

## Licence

Apache-2.0, like the rest of Wayfarer. Packages compiled from OpenStreetMap
are derived databases under the ODbL: credit "© OpenStreetMap contributors" if
you share them.
