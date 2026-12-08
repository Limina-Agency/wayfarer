# wayfarer-routing (Python)

Offline road and walk routing for Python, in-process: compile an
OpenStreetMap extract into a routing package on your own machine, then run
routes, matrices, nearest-facility searches, isochrones and map matching on
it from a notebook. No routing server, no Java, no network once you have the
extract.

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

## GeoPandas helpers (`wayfarer.geo`)

| Function | Returns |
|---|---|
| `isochrones(engine, points, minutes=[...], profile=..., distances_m=None)` | GeoDataFrame: the input's columns, `minutes` / `distanceM`, a (Multi)Polygon per row and contour. Polygon rows get an area isochrone. |
| `matrix(engine, origins, destinations=None, profile=...)` | DataFrame, long format: `originId`, `destinationId`, `durationS`, `distanceM` (NaN where unreachable). Split into several requests past `wayfarer.MAX_MATRIX_CELLS` cells. |
| `nearest(engine, sources, facilities, k=1, profile=...)` | DataFrame: `sourceId`, `facilityId`, `rank`, `durationS`, `distanceM`, `cost`. |
| `routes(engine, origins, destinations, profile=...)` | GeoDataFrame of LineStrings: `originId`, `destinationId`, `distanceM`, `durationS`, `cost`. Row pairs, not a matrix. |
| `match(engine, track, profile=..., track_id=None, time_column=None)` | GeoDataFrame of matched LineStrings, one per matched stretch. Points (in order, grouped by `track_id`) or one LineString per track. |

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
