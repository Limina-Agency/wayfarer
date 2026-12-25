# Wayfarer for GIS work

Wayfarer is an offline routing engine: one file per region or country,
compiled on your own machine from an OpenStreetMap extract, with no server,
no Docker and no network. This page is for GIS analysts. It says what
Wayfarer does well in a GIS workflow, which tool to reach for, and where it
does not fit, so you can decide before you start a study.

## What it is good at

| GIS task | Wayfarer feature | Where to start |
|---|---|---|
| Service areas, catchments, station coverage | Isochrone polygons: multi-origin, reverse (arrive-at), time or distance contours | `wayfarer isochrone`, [Python](../wayfarer-python/README.md), [QGIS](../wayfarer-qgis/README.md) |
| Origin-destination matrices, nearest facility | Matrix (with time or distance cut-offs) and nearest-k by route cost | `wayfarer matrix`, `wayfarer nearest` |
| Routing a day of field visits | Trip ordering | `wayfarer trip` |
| Snapping GPS tracks to roads | Map matching with per-sample road attributes | `wayfarer match` |
| Hazard scenarios: what a flood or fire cuts off | Closures from polygons, before and after comparison, criticality scan | [Hazard scenarios](hazard-scenarios.md), `wayfarer scenario`, `wayfarer criticality`, [Python](../wayfarer-python/README.md#hazard-scenarios-and-critical-roads), [QGIS](../wayfarer-qgis/README.md) |
| Peak-hour against off-peak accessibility | Time-banded traffic speeds, evaluated at a departure time | [Time of day](time-of-day.md) |
| Minutes to the nearest facility for every cell | Travel-time rasters (GeoTIFF), roads plus an off-road walk | [Travel-time rasters](travel-time-rasters.md) |
| Seeing what the router sees; finding broken data | Network export: edges with per-profile access and speeds, islands, one-way traps, suspect restrictions | [Network export](network-export.md) |
| Off-road travel cost | Terrain compiled from DEM and land cover | [Off-road design](design/off-road.md) |
| Reproducible studies | Byte-identical packages named by a dataset hash | `wayfarer info` |

## Pick a way in

- **Command line.** Every query command reads point layers (GeoJSON or
  CSV), GPS tracks (GPX, GeoJSON, CSV) and closure layers, and writes
  GeoJSON or CSV layers (`--format`, `-o`). This is the shortest way in from
  QGIS models, shell scripts and `ogr2ogr`, which converts the output to
  GeoPackage, Shapefile or GeoParquet. See
  [`wayfarer-cli`](../wayfarer-cli/README.md#gis-files-in-and-out).
- **Python.** `pip install wayfarer-routing` (imported as `wayfarer`)
  returns GeoDataFrames and DataFrames from point GeoDataFrames (isochrones,
  matrices, nearest facilities, routes, hazard scenarios, critical roads,
  the road network, travel-time rasters as NumPy arrays, speed zones as
  traffic speeds), and registers DuckDB functions for SQL users. See
  [the package README](../wayfarer-python/README.md).
- **QGIS.** The Wayfarer Routing plugin adds Processing algorithms (compile,
  service areas, OD matrix, nearest facilities, shortest paths, map
  matching, SAR reach, hazard before and after) that chain in the graphical
  modeller, plus a map routing tool. See
  [the plugin README](../wayfarer-qgis/README.md).
- **HTTP.** `wayfarer-server` serves a package with Wayfarer's own JSON API
  and a subset of OSRM's, so tools that already speak OSRM (the QGIS OSRM
  plugin, Leaflet Routing Machine) work offline. It is experimental. See
  [the server guide](server.md).
- **Web maps.** A WebAssembly build routes in the browser from a package the
  page loaded once, for offline MapLibre or OpenLayers apps. See
  [`wayfarer-wasm`](../wayfarer-wasm/README.md).

## A first study

Compile a region, then answer a catchment question and save the result as a
layer QGIS opens directly:

```sh
curl -LO https://download.geofabrik.de/europe/poland/malopolskie-latest.osm.pbf
wayfarer compile malopolskie-latest.osm.pbf -o malopolskie.mrt --country PL
wayfarer isochrone malopolskie.mrt --origins fire-stations.geojson --each \
    --minutes 8 --minutes 15 -o fire-coverage.geojson
```

The package's dataset hash (`wayfarer info malopolskie.mrt`) names the exact
network the study used. Cite it, and anyone can rebuild the same network
from the same extract.

## Where Wayfarer does not fit

State these limits up front, so you don't pick Wayfarer for a study it
can't do.

- **Public transport.** Transit and multimodal journeys are a non-goal for
  1.0. Transit accessibility studies belong to r5py and r5r, which read GTFS
  feeds.
- **Time of day, in part.** There is no live traffic and no historical
  speed data in the package. You can bring your own speed rules by road
  class, area or OSM way, with weekly time bands, and they are evaluated at
  one departure time per request ([Time of day](time-of-day.md)).
  Evaluating speeds along a long route as the clock moves, and arrive-by
  routing, are still to come.
- **Very large OD matrices without a cut-off.** Matrices are exact. One
  result holds up to 1,000,000 cells, and `matrix_for_each` in Rust streams
  up to 25,000,000 in bounded memory. With a cut-off (`maxDurationS` or
  `maxDistanceM`) a catchment matrix is fast: 5,000 x 5,000 walks within 30
  minutes took 56 s on Małopolskie with 4 threads. Without one, every
  origin searches the whole region: 1,000 x 1,000 by car took about 6.5
  minutes. Walks with many origins and few targets search backwards from
  the targets: 2,000 origins to 75 targets on foot took 28 s, 2,000 to
  300 about 1.7 minutes. Set a cut-off whenever the study has one.
- **File formats.** Wayfarer reads and writes GeoJSON, CSV and GPX, and
  writes GeoTIFF rasters. It has no GDAL dependency by design: convert other
  formats with `ogr2ogr` or in QGIS.
- **Coordinate systems.** Inputs and outputs are WGS 84 (EPSG:4326). The
  Python helpers reproject GeoDataFrames for you; elsewhere, reproject
  before and after.
- **Extent.** A region or a country compiles into one package, and so does an
  area across a border: give `wayfarer compile` the extracts of both sides and
  `--clip` with the study area's polygon. The package then has one country,
  whose default speed limits apply on both sides. Larger areas compile as a
  bundle of packages, but routing across a bundle is still an experimental
  Rust prototype, so a continental study isn't supported yet.
- **Data quality is OpenStreetMap's.** Missing roads, wrong one-ways and
  unconnected pieces show up in results. The network export's
  diagnostics layers list them, so you can check an area before trusting a
  study there, and fix the map.
