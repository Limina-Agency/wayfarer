# `wayfarer-server`: an optional HTTP server (experimental)

Wayfarer is an in-process engine, and stays one. `wayfarer-server` is a thin,
optional binary that anyone can run in front of one or more routing packages,
so tools that speak HTTP can use an offline package: Wayfarer's own JSON API,
and a subset of [OSRM's v1 HTTP API](http://project-osrm.org/docs/v5.24.0/api/)
for drop-in use from the QGIS OSRM plugin, Leaflet Routing Machine and
scripts written for OSRM.

**Experimental (ROADMAP EXP-4).** It is not part of the 1.0 stability
contract, its endpoints and responses may change in any release, and it does
not settle ROADMAP open question 7 (whether 1.0 supports an HTTP server at
all). Nothing else in the workspace depends on it: the engine, the `wayfarer`
binary and the C library build and behave exactly as without it. It is not
published to crates.io.

## Running it

```sh
cargo build --release -p wayfarer-server
target/release/wayfarer-server --package routing.mrt
# wayfarer-server 0.8.0 (experimental): serving routing on http://127.0.0.1:5000 with 8 workers
curl 'http://127.0.0.1:5000/route/v1/driving/7.4275,43.7397;7.4160,43.7290?steps=true'
```

| Flag | Default | What it does |
|---|---|---|
| `--package [NAME=]PATH` | required | A package to serve, named by its file stem or `NAME`. Repeat for several; the first answers requests without a prefix, the others under `/<NAME>/...` |
| `--bind ADDR` | `127.0.0.1:5000` | Where to listen. The default is this machine only: there is no authentication or TLS, so listen on other interfaces only behind a firewall or a reverse proxy |
| `--threads N` | CPUs | Worker threads: requests answered at once. Up to 16 connections per worker wait in a queue; beyond that the server answers `503` at once |
| `--max-body-bytes N` | 16 MiB | The largest request body (`413` beyond it) |
| `--timeout-ms N` | 30000 | How long one request may compute before its cancel token stops it (`0`: no limit) |
| `--cors-origin ORIGIN` | off | Send `Access-Control-Allow-Origin: ORIGIN` (e.g. `*`) and answer CORS preflights, so web pages on other origins can call the server |

Each request but a matrix or a trip searches on one thread of its own, so
requests don't wait for each other's work. Matrices and trips search on every
core, on threads routes don't use: beside them a route gets a smaller share of
the CPU, not a place behind them in a queue.

Packages are opened and verified at start. Requests are bounded by the
engine's own limits (`wayfarer::limits`: locations, matrix cells, trip
stops, candidates, correlation radius, overlay sizes); the server adds a
body limit, a 256 KiB limit on the request line and headers, a 10 s limit
for a client to send its request, and at most 10,000 samples in a map match
(the engine checks cancellation only before a match starts). Each request
gets a cancel token with the timeout, also cancelled when the server shuts
down.

HTTP is a small HTTP/1.1 implementation on the standard library: one request
per connection (`Connection: close`), bodies by `Content-Length` or
`chunked`, `Expect: 100-continue` answered. No keep-alive, compression or
TLS; put a reverse proxy in front for those.

## Endpoints

Every response is JSON. `GET /health` answers `{"status": "ok",
"packages": [...]}`; `GET /` lists the endpoints.

### Wayfarer's own API

| Endpoint | Request body | Response |
|---|---|---|
| `POST /v1/route` | A route workflow request (`RouteRequest` with `overlaySets`, `mobility`, `include`) | The route workflow result, with the package's graph id and dataset hash as `sourceId` and `revision` |
| `POST /v1/matrix` | `RouteMatrixRequest` | `RouteMatrixResult` |
| `POST /v1/nearest` | `NearestRequest` (the `k` targets cheapest to reach) | `NearestResult` |
| `POST /v1/trip` | `OptimizeTripRequest` | `OptimizeTripResult` |
| `POST /v1/isochrone` | `RouteIsochroneRequest` | `RouteIsochroneResult` |
| `POST /v1/match` | `MapMatchRequest` | `MapMatchResult` |
| `POST /v1/snap` | `SnapRequest` | `SnapResult` |
| `GET /v1/info` | | `{"name", "version", "packages", "package"}`, `package` as the C ABI's `wayfarer_info` |

The bodies are exactly the JSON `wayfarer <command> --request` and the C ABI
take, and the results are the same JSON (`schema/` has a JSON Schema for
each), starting with `apiVersion` (`1`) and `warnings` (unknown keys,
snake_case spellings and deprecated values the request sent). A body may
send `apiVersion`; any other value fails with `unsupported_api_version`.
Prefix the path with a package's name to use another package:
`POST /poland/v1/route`.

Errors are the C ABI's error object, `{"code", "message"}`, with the
engine's error code; a failed route leg adds `segmentIndex` and the search's
`diagnostics`:

| Status | Codes |
|---|---|
| 400 | `invalid_argument` (the body does not parse), `unsupported_api_version`, `invalid_request`, `request_too_large`, `invalid_overlay_set` |
| 404, 405 | `not_found`, `method_not_allowed` |
| 413, 431 | the body, or the request line and headers, are too large |
| 422 | `no_candidate`, `no_path`, `disconnected`, `blocked_corridor`, `search_budget_exceeded`, `impossible_mobility_profile`, `sar_unavailable`, `no_match` |
| 503 | `deadline_exceeded` (the timeout), `cancelled` (shutting down), `busy` |
| 500 | `internal`, `graph_not_ready`, `missing_edge_metadata` |

```sh
curl -X POST http://127.0.0.1:5000/v1/route -d '{
  "locations": [{"point": {"lat": 43.7397, "lng": 7.4275}},
                {"point": {"lat": 43.7290, "lng": 7.4160}}],
  "profile": "wheeled"}'
```

### OSRM v1 subset

`GET /{service}/v1/{profile}/{coordinates}[.json]?{options}`, or
`/{package}/{service}/v1/...` for another package. Coordinates are
`lng,lat;lng,lat;...`, `polyline(...)` or `polyline6(...)`.

**Profiles.** `driving` and `car` are `wheeled`; `walking` and `foot` are
`on_foot`; `cycling` and `bike` are `bicycle` (on packages compiled with the
`bicycle` attribute group); Wayfarer's own names work too (`wheeled`,
`on_foot`, `tracked`, `emergency`, `legged`, `bicycle`, `truck`). Steps
report `mode` `driving`, `walking` or `cycling` by profile (`ferry` on
ferries). An unknown profile is `InvalidUrl` (OSRM ignores the profile
segment; Wayfarer routes by it).

**Responses** follow OSRM's shapes: `code: "Ok"`, `routes` (or `trips`,
`matchings`) of route objects with `distance` (m), `duration` (s), `weight`
and `weight_name` (`"cost"`: Wayfarer's route cost), `geometry` and `legs`;
legs with `distance`, `duration`, `weight`, `summary` (the two roads the leg
follows longest), `steps` and `annotation`; `waypoints` with `name`,
`location` (`[lng, lat]`), `distance` (from the input coordinate) and `hint`
(always `""`). Values are rounded to 0.1 and locations to six decimals.

**Steps** come from Wayfarer's structured guidance, one per maneuver, each
with its stretch of geometry, `name`, `ref`, `destinations` (the signs),
`exits`, `mode`, `maneuver` and one `intersection` (the road in and the road
out, with `lanes` where the road has `turn:lanes`):

| Wayfarer maneuver | OSRM `maneuver.type` |
|---|---|
| `start` | `depart` |
| `destination`, `waypoint` | `arrive` (each leg ends with one; the next leg starts with `depart`) |
| `turn` | `turn` |
| `u_turn` | `turn`, modifier `uturn` |
| `continue` (the name changes) | `new name` |
| `keep`, `fork` | `fork` |
| `merge` | `merge` |
| `roundabout` | `roundabout`, with `exit`; the step is named after the exit road |
| `route.ramp` | `off ramp` with an exit number, else `on ramp` |
| `route.ferry`, `hazard` | `notification` |

The modifier is the guidance's own (`slight_left` becomes `slight left`), or
one from the turn angle with the same thresholds. `bearing_before` and
`bearing_after` are measured on the route's geometry around the maneuver.
Responses were checked with `osrm-text-instructions` and `@mapbox/polyline`
("Head southwest on Avenue des Spélugues", "Enter the roundabout and take
the 3rd exit onto ...").

#### Compatibility table

| Service / option | Support | Notes |
|---|---|---|
| `route` | ✓ | |
| `alternatives` | ✓ | `true` is 1; a number is capped at 3 (the engine's maximum); two coordinates only, as OSRM |
| `steps` | ✓ | |
| `geometries` | ✓ | `polyline` (precision 5), `polyline6`, `geojson` |
| `overview` | ✓ | `simplified` is Douglas–Peucker at 5 m; `false` leaves `geometry` out |
| `annotations` | partial | `distance`, `duration`, `speed`, `weight` (`true`: all four), per pair of points; durations spread the leg's time by each edge's speed. `nodes` and `datasources` are `InvalidOptions` (no OSM node ids in a package) |
| `continue_straight` | ignored | Accepted; listed in the `X-Wayfarer-Ignored` response header |
| `waypoints` | partial | Only every coordinate (the default); a subset is `InvalidOptions` |
| `table` | ✓ | `durations` and `distances` (`null` when unreachable) |
| `sources`, `destinations` | ✓ | |
| `annotations` (table) | ✓ | `duration`, `distance`, `duration,distance` |
| `fallback_speed`, `fallback_coordinate`, `scale_factor` | ✓ | Fallback cells are listed in `fallback_speed_cells` |
| `nearest` | ✓ | `number` up to 64; one waypoint per road (both directions snap alike), nearest first. No `nodes` (no OSM node ids) |
| `trip` | ✓ | Exact over the matrix (OSRM uses a heuristic from 10 stops), at most 12 coordinates (`TooBig` beyond) |
| `roundtrip`, `source`, `destination` | ✓ | A round trip starts at the first coordinate (`source` and `destination` are not used); `roundtrip=false` takes every combination of `source` and `destination` (OSRM only `first` with `last`) |
| `match` | ✓ | One matching per stretch between trace breaks, `confidence` the mean of its samples', a leg between each pair of matched samples; `tracepoints` with `matchings_index`, `waypoint_index`, `alternatives_count` (always 0), `null` for unmatched samples. At most 10,000 coordinates |
| `timestamps` | ✓ | UNIX seconds, not decreasing |
| `radiuses` (match) | ✓ | Each sample's GPS accuracy |
| `gaps` | ✓ | `ignore` lets no time gap break the trace |
| `tidy` | ignored | Listed in `X-Wayfarer-Ignored` |
| `steps` (match) | partial | Each leg has a `depart` and an `arrive` step (map matching has no guidance) |
| `bearings` | ✓ | Each coordinate's heading and tolerance (a sample's heading in a match) |
| `radiuses` | partial | Route, table, nearest and trip: one correlation radius for the request, the largest given; `unlimited` is the engine's maximum (10 km). Without it, the engine's default (75 m), not OSRM's unlimited snapping |
| `exclude` | partial | `toll`, `motorway`, `ferry` avoid those roads as strongly as the engine allows (a cost, not a hard exclusion); other classes are `InvalidValue` |
| `approaches` | ignored | `curb` is listed in `X-Wayfarer-Ignored` |
| `hints`, `generate_hints`, `snapping` | ignored | Wayfarer correlates every coordinate afresh; `hint` is always `""` |
| `skip_waypoints` | ✓ | |
| `format` | partial | `json` only; `flatbuffers` is `InvalidOptions` |
| `api_key` | ignored | Hosted OSRM-compatible services take one; some clients send it |
| `tile` | ✗ | `InvalidService` |
| `data_version`, `driving_side`, `pronunciation`, `rotary_name`, `via_waypoints` | ✗ | Not in responses |

Unknown parameters are `InvalidQuery`, as OSRM's. Errors are
`{"code", "message"}` with HTTP 400 and OSRM's codes: `InvalidUrl`,
`InvalidService`, `InvalidVersion`, `InvalidOptions`, `InvalidQuery`,
`InvalidValue`, `NoSegment` (a coordinate meets no road within the radius),
`NoRoute`, `NoTrips`, `NoMatch` and `TooBig`, plus `wayfarer_code` (the
engine's code) when the engine refused the request. A table never fails with
`NoSegment`: a coordinate off the roads gets `null` cells (or the fallback
speed's) and its input coordinate as its waypoint. A request stopped by the
timeout is `Timeout` (HTTP 503).

## From the QGIS OSRM plugin

The [Routing with OSRM](https://plugins.qgis.org/plugins/qgis_osrm/) plugin
(QGIS 3.28 or later) ships with a provider named "Local OSRM at port 5000",
`http://127.0.0.1:5000/{action}/v1/driving/`, which is the server's default
address:

1. Run `wayfarer-server --package routing.mrt`.
2. In QGIS, open the plugin's route, table, accessibility or TSP dialog and
   pick "Local OSRM at port 5000". To route on foot or by bicycle, add a
   provider whose URL ends in `/{action}/v1/foot/` or `/{action}/v1/bike/`
   (the plugin's `providers.yml`).

Routes with instructions, alternatives, time matrices, accessibility
isochrones (a table from one point to a grid) and the TSP dialog (up to 12
points) work. For a second package, add a provider with its prefix:
`http://127.0.0.1:5000/poland/{action}/v1/driving/`.

## From Leaflet Routing Machine

Leaflet Routing Machine's OSRM v1 router takes a `serviceUrl`; serve the page
from another origin with `--cors-origin`:

```sh
wayfarer-server --package routing.mrt --cors-origin '*'
```

```js
L.Routing.control({
  waypoints: [L.latLng(43.7397, 7.4275), L.latLng(43.7290, 7.4160)],
  router: L.Routing.osrmv1({
    serviceUrl: 'http://127.0.0.1:5000/route/v1',
    profile: 'driving', // or 'foot', 'bike', or a Wayfarer profile
  }),
}).addTo(map);
```

It asks for `overview=false&alternatives=true&steps=true` and builds the
line from the steps' polylines; the hints it sends back are ignored.

## Follow-ups

- Release archives: the release workflow builds `wayfarer` and the C
  library only; `wayfarer-server` is built from source.
- Keep-alive, per-location radiuses, `waypoints` subsets and OSRM's `tile`
  service are not implemented.
