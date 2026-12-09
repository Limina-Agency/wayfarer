# wayfarer-routing (Python)

Offline road and walk routing for Python, in-process: compile an
OpenStreetMap extract into a routing package on your own machine, then run
routes, matrices, nearest-facility searches, isochrones and map matching on
it from a notebook, along with flood and closure scenarios and critical-road
scans. No routing server, no Java, no network once you have the extract.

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
```

Results are dicts with the engine's camelCase keys. `wayfarer.types` has every
request and result as a `TypedDict` (generated from `schema/`), and the package
ships type stubs (`py.typed`), so editors and mypy check requests.

`wayfarer.compile(pbf, output, *, country, graph_id, threads, memory,
profiles, stored_potentials, attribute_groups, time_zone, terrain,
scratch_dir, progress, timeout, cancel)` compiles in the calling process, with
the GIL released; the package is the same bytes the `wayfarer compile` command
writes. `wayfarer.compile_request(dict)` takes the CLI's `--request` JSON.
`wayfarer.verify(path)` checks a package and returns a trust token for
`Engine(path, trust_token=...)`.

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
| `InvalidRequestError` (a `ValueError`) | the request doesn't parse or breaks a limit | `invalid_argument`, `invalid_request`, `request_too_large`, `invalid_overlay_set` |
| `PackageError` | the package can't be opened or verified | `not_found`, `io`, `invalid_package`, `outdated_package`, `package_too_new`, `unsupported` |
| `RouteError` | no answer | `no_candidate`, `no_path`, `disconnected`, `no_match`, ... |
| `CancelledError` | the `CancelToken` was cancelled | `cancelled` |
| `DeadlineExceededError` (a `CancelledError` and a `TimeoutError`) | the `timeout` passed | `deadline_exceeded` |
| `CompileError` | the compile failed | `failed` |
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

## GeoPandas helpers (`wayfarer.geo`)

| Function | Returns |
|---|---|
| `isochrones(engine, points, minutes=[...], profile=..., distances_m=None)` | GeoDataFrame: the input's columns, `minutes` / `distanceM`, a (Multi)Polygon per row and contour. Polygon rows get an area isochrone. |
| `matrix(engine, origins, destinations=None, profile=...)` | DataFrame, long format: `originId`, `destinationId`, `durationS`, `distanceM` (NaN where unreachable). Split into several requests past `wayfarer.MAX_MATRIX_CELLS` cells. |
| `nearest(engine, sources, facilities, k=1, profile=...)` | DataFrame: `sourceId`, `facilityId`, `rank`, `durationS`, `distanceM`, `cost`. |
| `routes(engine, origins, destinations, profile=...)` | GeoDataFrame of LineStrings: `originId`, `destinationId`, `distanceM`, `durationS`, `cost`. Row pairs, not a matrix. |
| `match(engine, track, profile=..., track_id=None, time_column=None)` | GeoDataFrame of matched LineStrings, one per matched stretch. Points (in order, grouped by `track_id`) or one LineString per track. |
| `scenario_nearest`, `scenario_matrix`, `scenario_isochrones`, `critical_roads`, `to_overlays` | See [Hazard scenarios and critical roads](#hazard-scenarios-and-critical-roads). |

Points are WGS 84 (EPSG:4326): inputs with another CRS are reprojected with
`to_crs`, inputs without a CRS are taken as EPSG:4326, and outputs are
EPSG:4326. Ids come from the column you name (`origin_id="osm_id"`) or the
frame's index. `errors="ignore"` keeps going past rows with no answer (with the
code in an `error` column) instead of raising. The module needs only shapely,
pandas and geopandas, not GDAL.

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
`mimalloc` (the extension's allocator), both on by default.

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
