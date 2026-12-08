# wayfarer-server

An optional, experimental HTTP server for Wayfarer routing packages: the
JSON API the C ABI and `wayfarer <command> --request` take
(`POST /v1/route`, `/v1/matrix`, ...), and a subset of OSRM's v1 HTTP API
(`GET /route/v1/driving/...`, `table`, `nearest`, `trip`, `match`) for the
QGIS OSRM plugin, Leaflet Routing Machine and other OSRM clients.

```sh
cargo build --release -p wayfarer-server
target/release/wayfarer-server --package routing.mrt   # http://127.0.0.1:5000
```

Wayfarer itself is an in-process engine; this binary is a thin layer anyone
can run, outside the 1.0 stability contract. See
[`docs/server.md`](../docs/server.md) for the endpoints, the flags and the
OSRM compatibility table.
