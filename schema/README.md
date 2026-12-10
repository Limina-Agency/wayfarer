# JSON Schemas

JSON Schemas (draft 2020-12) of the C ABI's requests and results,
generated from the engine's types by
`wayfarer-ffi/tests/schema.rs`. Hosts can generate their request and
result types from them (Swift, Kotlin, TypeScript, …).

| File | Used by |
|---|---|
| `route-request.json`, `route-result.json` | `wayfarer_route` |
| `matrix-request.json`, `matrix-result.json` | `wayfarer_matrix` |
| `isochrone-request.json`, `isochrone-result.json` | `wayfarer_isochrone` |
| `area-isochrone-request.json`, `area-isochrone-result.json` | `wayfarer_area_isochrone` |
| `travel-time-raster-request.json`, `travel-time-raster-summary.json` | `wayfarer raster --request` and its summary on stdout, and `wayfarer_travel_time_raster` (with `path` and `compress` added to the request, `output` and `bytes` to the summary) (Rust: `RoutingEngine::travel_time_raster`) |
| `map-match-request.json`, `map-match-result.json` | `wayfarer_map_match` |
| `nearest-request.json`, `nearest-result.json` | `wayfarer_nearest` |
| `optimize-trip-request.json`, `optimize-trip-result.json` | `wayfarer_optimize_trip` |
| `snap-request.json`, `snap-result.json` | `wayfarer_snap` |
| `project-request.json`, `project-result.json` | `wayfarer_project` |
| `navigation-input.json` | `wayfarer_navigation_route_new` (`"input"`) |
| `navigation-sample.json`, `navigation-progress-options.json`, `navigation-progress.json` | `wayfarer_navigation_progress` |
| `network-export-request.json`, `network-export-result.json` | `wayfarer_export_network` and `wayfarer export --request` |
| `overlay-set.json` | overlay sets (`"overlaySets"` in a route request) |
| `traffic-speeds.json` | traffic speeds (`"trafficSpeeds"` in route, matrix, nearest, trip and isochrone requests; `wayfarer … --speeds`) |
| `compile-request.json`, `compile-progress.json`, `compile-result.json` | `wayfarer_compile_*` (compiler build) and `wayfarer compile --request` |
| `scenario-request.json`, `scenario-result.json` | `wayfarer_scenario` and `wayfarer scenario --request` |
| `criticality-request.json`, `criticality-result.json` | `wayfarer_criticality` and `wayfarer criticality --request` |
| `sar-reach-request.json`, `sar-reach-result.json` | `wayfarer_sar_reach` (sar build) and `wayfarer sar reach --request` |
| `sar-teams-request.json`, `sar-teams-result.json` | `wayfarer_sar_plan_teams` (sar build) and `wayfarer sar teams` |
| `sar-coverage-request.json`, `sar-coverage-result.json` | `wayfarer_sar_coverage` (sar build) and `wayfarer sar coverage` |

Every result has `apiVersion` (the wire version, `1`) and `warnings`
(`[{code, path, message}]`: unknown keys, snake_case spellings of camelCase
keys and deprecated values the request sent). A whole request may send
`apiVersion`; any value other than `1` fails with `unsupported_api_version`.
Deprecated values are marked `"deprecated": true`.

Every object key is camelCase; enum values are snake_case. The test fails when
a type changes without its schema; after an intended change run

```sh
UPDATE_SCHEMA=1 cargo test -p wayfarer-ffi --test schema
```
