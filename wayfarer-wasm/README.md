# wayfarer-wasm

The Wayfarer routing engine as WebAssembly, for offline web maps
(MapLibre, OpenLayers, Leaflet) and Node. A page fetches a routing package
(`.mrt`) once, keeps it where it likes (IndexedDB, the origin private file
system, the HTTP cache) and opens it from its bytes; routes, matrices,
nearest targets, trips, isochrones, snapping and map matching then run in
the page or a worker with no server.

```js
import init, { Engine } from "./pkg/wayfarer_wasm.js";

await init();
const bytes = new Uint8Array(await (await fetch("monaco.mrt")).arrayBuffer());
const engine = Engine.fromBytes(bytes);

const route = engine.route({
  locations: [{ point: { lat: 43.7397, lng: 7.4275 } }, { point: { lat: 43.729, lng: 7.416 } }],
  profile: "wheeled",
  geometryFormat: "geojson",
});
map.getSource("route").setData(route.geojson);

const isochrone = engine.isochrone({
  origin: { lat: 43.7397, lng: 7.4275 },
  profile: "on_foot",
  contours: [{ contour: 600, metric: "time_seconds" }],
  polygons: {},
});
// isochrone.buckets[0].polygon is a GeoJSON MultiPolygon.
```

## Build

```sh
rustup target add wasm32-unknown-unknown
wasm-pack build --target web wayfarer-wasm      # writes wayfarer-wasm/pkg
```

or, without wasm-pack, as `scripts/wasm.sh` and CI do:

```sh
cargo install wasm-bindgen-cli --version 0.2.130 --locked   # the version Cargo.toml pins
cargo build --release -p wayfarer-wasm --target wasm32-unknown-unknown
wasm-bindgen --target web --remove-name-section --out-dir wayfarer-wasm/pkg \
  target/wasm32-unknown-unknown/release/wayfarer_wasm.wasm
```

`--target bundler` and `--target nodejs` work the same way. The module is
2.84 MB (1.00 MB gzipped); `wasm-opt -O3`, which wasm-pack runs when it can
download it, takes it to 2.69 MB, the same gzipped.

The crate is empty on every target but `wasm32`, so the workspace's native
builds, clippy and tests never compile wasm-bindgen.

## The calls

| Call | Request, result (`schema/`) | C ABI |
|---|---|---|
| `Engine.fromBytes(bytes, options?)` | a whole `.mrt` file as a `Uint8Array`; `{memoryProfile, memoryBudgetBytes}` | `wayfarer_open` |
| `Engine.versions()` | library version, readable formats, costing model | `wayfarer_versions` |
| `engine.info()` | format, costing model, counts, hashes, memory, quality | `wayfarer_info` |
| `engine.route(request, options?)` | `route-request.json`, `route-result.json` | `wayfarer_route` |
| `engine.matrix(request, options?)` | `matrix-request.json`, `matrix-result.json` | `wayfarer_matrix` |
| `engine.nearest(request, options?)` | `nearest-request.json`, `nearest-result.json` | `wayfarer_nearest` |
| `engine.trip(request, options?)` | `optimize-trip-request.json`, `optimize-trip-result.json` | `wayfarer_optimize_trip` |
| `engine.isochrone(request, options?)` | `isochrone-request.json`, `isochrone-result.json` | `wayfarer_isochrone` |
| `engine.areaIsochrone(request, options?)` | `area-isochrone-request.json`, `area-isochrone-result.json` | `wayfarer_area_isochrone` |
| `engine.snap(request)` | `snap-request.json`, `snap-result.json` | `wayfarer_snap` |
| `engine.match(request, options?)` | `map-match-request.json`, `map-match-result.json` | `wayfarer_map_match` |
| `engine.project(request)` | `project-request.json`, `project-result.json` | `wayfarer_project` |
| `engine.free()` | releases the package | `wayfarer_close` |

Requests and results are the JSON the C ABI and the CLI's `--request` files
take, as plain JavaScript objects; a request may also be a JSON string. A
request file that works with `wayfarer route --request` works here unchanged,
and the answer is the same: the tests compare every call with the native
CLI's. `options` is `{timeoutMs}`: the request stops after that many
milliseconds with code `deadline_exceeded`.

`fromBytes` copies the bytes once into the module's memory and runs every
check of a file open (no trust token: bytes have no file to bind one to).
The memory profile defaults to `"mobile"` here: a page's WebAssembly memory
grows but is never returned, so the package keeps at most
`memoryBudgetBytes` (64 MiB unless set) between requests. Results don't
depend on it.

### Errors

Every call throws on failure an `Error` named `WayfarerError` whose `code` is
the engine's error code, the C ABI's: `invalid_argument` (unreadable request
or options), `invalid_request`, `request_too_large`, `invalid_package`,
`outdated_package`, `package_too_new`, `no_candidate`, `no_path`,
`disconnected`, `impossible_mobility_profile`, `deadline_exceeded`, ... A
failed route leg adds `segmentIndex` and the search's `diagnostics`.

```js
try {
  engine.route(request);
} catch (error) {
  if (error.code === "no_candidate") showToast("Start is too far from a road");
  else throw error;
}
```

### TypeScript

The generated `wayfarer_wasm.d.ts` types every call: requests and results
are generated from `schema/` by `types/generate.py` (json-schema-to-typescript,
run with npx) into `types/schema.d.ts`, which the module embeds. After a
schema change:

```sh
python3 wayfarer-wasm/types/generate.py
```

`scripts/wasm.sh` fails when the file is stale and type-checks
`tests/types.ts` against the built module with `tsc --strict`.

## Why JSON text

Requests and results cross between JavaScript and WebAssembly as JSON text
(`JSON.stringify` in, `JSON.parse` out), not as objects built field by field
(`serde-wasm-bindgen`). Every binding then serializes the engine's types with
the same `serde_json` code, which is what `schema/` describes: numbers,
optional and defaulted fields come out the same as from the C ABI and the CLI.
`JSON.parse` builds a route's long coordinate arrays quickly, and the module
carries one serializer, not two.

## What the engine does differently on wasm32

- **No threads.** `wasm32-unknown-unknown` has none: rayon's global pool runs
  everything on the calling thread (its documented fallback), and the
  matrix pool and the background warm-up are not started. Every call is
  synchronous; run the engine in a worker to keep a page responsive during a
  large matrix or isochrone.
- **The host's clock.** `std::time::Instant::now` panics on this target. The
  engine reads time through `wayfarer::clock`, and this module installs
  `performance.now()` and `Date.now()` there, so diagnostics' durations and
  `timeoutMs` work. On every other target the engine reads the standard
  clock exactly as before.
- **Bytes, not a file.** The package is opened from memory
  (`RoutingPackage::open_source` with `PackageSource::Bytes`), not mapped.
- **No unwinding.** A panic (an engine bug) is logged to the console and
  traps the module; open a new `Engine` from a fresh module instance.

Not here: compiling packages (the compiler builds for wasm32, but it reads
its PBF from a file path and writes through temporary files and memory maps,
none of which `wasm32-unknown-unknown` has; compile natively or on a
server), search and rescue planning, navigation progress and region
bundles.

## Example

`examples/maplibre/index.html` is one static page: MapLibre GL JS from a
CDN, a file picker for the package (kept in IndexedDB for the next visit),
then a click for the start, which draws its 5 and 10 minute isochrones, and
a click for the destination, which draws the route.

```sh
scripts/wasm.sh            # or wasm-pack build --target web wayfarer-wasm
python3 -m http.server -d wayfarer-wasm 8000
# open http://localhost:8000/examples/maplibre/
```

## Tests

`scripts/wasm.sh` runs what CI's `wasm` job runs: clippy for wasm32, the
release module and its size, the TypeScript types, then `tests/node.rs`
under Node (`wasm-bindgen-test-runner`) on the Monaco package compiled
natively, with each call's result compared with the native CLI's answer to
the same request (`tests/requests/`), but for the durations its steps took.
