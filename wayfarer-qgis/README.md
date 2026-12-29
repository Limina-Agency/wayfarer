# Wayfarer for QGIS

Offline routing and network analysis in QGIS, from one routing package built
on your own computer from an OpenStreetMap extract. No server, no internet
connection and no API key: the plugin calls the Wayfarer C library
(`libwayfarer_ffi`) in the QGIS process, through Python's `ctypes`.

It adds a **Wayfarer** provider to the Processing toolbox, so every tool runs
in batch mode and chains in the graphical modeller, and a **routing panel**
for clicking routes and service areas on the map.

Closures, floods and other hazards from any layer change the roads per run,
without recompiling the package. That is what the hazard impact tool is
built on: the same analysis with and without the hazard, and what changed.

## Install

1. Install the plugin zip: *Plugins > Manage and Install Plugins > Install
   from ZIP*. Release builds (`wayfarer-qgis-<version>.zip`) bundle the
   library for Windows x86-64, macOS on Apple silicon and Linux (x86-64 and
   ARM64).
2. Without a bundled library (a zip built from source, or another platform),
   build one and point *Plugins > Wayfarer > Wayfarer settings* at it, or
   set `WAYFARER_LIBRARY`:

   ```sh
   cargo build --release -p wayfarer-ffi --features compiler,sar
   # target/release/libwayfarer_ffi.so (.dylib on macOS, wayfarer_ffi.dll on Windows)
   ```

   The `compiler` feature adds package compiling and `sar` the missing person
   tool; the routing-only release library runs everything else.
3. Get a routing package: run *Compile routing package from OSM extract* on
   an `.osm.pbf` from [Geofabrik](https://download.geofabrik.de/) (a region
   the size of Małopolskie takes about 20 to 40 seconds), or open a
   `routing.mrt` someone shared. The compiled package becomes the default
   for every tool.

QGIS 3.28 or later. Tested on QGIS 3.34 (Linux).

## Processing tools

| Group | Tool | What it gives |
|---|---|---|
| Routing packages | Compile routing package from OSM extract | A `routing.mrt` from an `.osm.pbf`, with progress and Cancel. *More extracts* joins others to it, for an area across a border, and *Clip to polygons* keeps only the roads inside a polygon layer |
| | Compile routing package from road layers | The same from line layers you edited in QGIS (an extract saved to a GeoPackage, QuickOSM, your own roads with a `highway` field) |
| | Routing package information | Graph id, dataset hash (cite it in a study), counts, quality notes; optional full verification |
| Routing | Route through points (one layer) | One route through a layer's points in order, or one per group (vehicle, team, day) |
| | Shortest paths between two layers | Row-by-row or every-to-every routes, with up to 3 alternatives per pair |
| | Best order to visit stops | Exact best order for up to 12 stops, start and end fixed or free, or a round trip |
| Network analysis | OD matrix | Long table `sourceId, targetId, status, distanceM, durationS, minutes, cost`; optional straight lines |
| | Nearest facilities | The k cheapest facilities per incident, from or to the facility, with the route line |
| | Service areas (isochrones) | Polygons within minutes or kilometres of each point, or of all points together; forward or reverse |
| | Travel-time raster to the nearest facility | A GeoTIFF of minutes to or from the nearest facility in every cell, roads and the ground between them; optional nearest-facility and road-distance bands (needs a library with `wayfarer_travel_time_raster`) |
| | Service areas from polygons | The same from an area (a flooded district, a search sector) |
| Hazard scenarios | Hazard impact on access | Per place: nearest facility before and after, extra minutes, `cut_off`; coverage before, after, lost and gained |
| | Critical roads | Bridges, tunnels, fords or a layer's features ranked by what closing each costs a set of trips (needs a library with `wayfarer_criticality`) |
| GPS tracks | Map-match GPS tracks | Matched paths and every fix with its road, distance and rejection reason |
| | Snap points to roads | Where each point meets the network for a profile |
| Search and rescue | Missing person reach | Fast, typical and slow reach polygons and likely routes from a last known position |
| Network data | Export road network and data-quality layers | Every edge with each profile's access, speed, time and cost; islands, one-way traps and suspect turn restrictions (needs a library with `wayfarer_export_network`) |

Every routing tool takes a travel profile (car, truck, bicycle, on foot,
emergency vehicle, tracked vehicle, legged), an optional overlay layer, and
advanced options: avoid motorways, tolls or ferries, the snapping radius, a
departure time, traffic speeds, the vehicle (top speed; a truck's height,
width, length, weight, axle load, dangerous goods and ADR tunnel code; a
bicycle's type, cruising speed and willingness to ride with cars), and any
other route option as JSON (`RouteOptions` in `schema/route-request.json`).

### Time of day: traffic speeds

A package stores one speed per road and profile. Traffic speeds change
those speeds per run, optionally only in weekly time bands, so the same
package answers a weekday 08:00 question and a Sunday noon question
differently (`docs/time-of-day.md`). Every routing tool takes them in its
advanced options (critical roads does not yet), and the routing panel has
*Traffic speeds* and *Depart at*:

- **A file**, `.csv` or `.json`, the same file `wayfarer --speeds` reads:

  ```csv
  id,road_class,factor,speed_kph,days,start,end
  am-arterials,primary;secondary,0.45,,Mo-Fr,07:00,09:30
  ```

- **A layer or table** with the same fields, one rule per feature. A
  feature's polygon or line is the area or road the rule covers
  (`projectionDistanceM` for how far from a line, default 20 m); a table
  without geometry (a CSV added as a layer) selects roads by `road_class`,
  `highway` or `osm_way_id` alone.

Each rule gives `factor` (of the profile's speed) or `speed_kph`, and by
default applies to the motor vehicles (`profiles` to choose). A rule with
`days`, `start` and `end` applies when the departure time falls in its band,
in the package's time zone; such rules need a departure time
(`2026-12-07T08:00:00+01:00`). The departure time also decides which
conditional restrictions (`no @ (Mo-Fr 07:00-09:00)`) and timed overlays
apply.

### Layers in, layers out

The plugin follows the same conventions as the CLI's GIS file input and
output, so a layer means the same to both:

- **Coordinates.** Any CRS in; outputs are EPSG:4326 (Processing reprojects
  when asked).
- **Ids.** The chosen id field, else the feature id. Output fields are
  camelCase like the engine's JSON: `sourceId`, `targetId`, `distanceM`,
  `durationS`, with `minutes` added for convenience.
- **Overlays.** One overlay per point, line or polygon part (multi-parts are
  split; a polygon is its outer ring, holes dropped with a warning). Feature
  fields override the tool's defaults: `policy` (`no_go`, `slow_go`,
  `warning`, `discount`, `open`), `costMultiplier`, `speedKph`,
  `projectionDistanceM` (default 20 m; polygons cover the roads inside them)
  and `profiles` (comma-separated). A request takes at most 256 overlay parts
  and 100,000 vertices: dissolve or simplify larger layers first.
- **Failures are rows, not errors.** A pair with no route keeps its row with
  the reason in `status` (`no_path`, `no_candidate`, `disconnected`,
  `unreachable`); an origin of nearest facilities or service areas that
  fails is a feature without geometry, its reason in `error`. Nearest
  facilities also keeps a valid incident with no reachable facility: one
  row with `error=unreachable`, its source ID, and null target ID, rank,
  and route costs. A matrix line from a point to itself has no geometry.

### Routing on roads you edited

Routing packages are compiled from OpenStreetMap, but the roads you route on
need not be OSM as it was downloaded. Close a road that has been dug up,
add the new bypass that is not mapped yet, lower a speed limit or open a
private track to emergency vehicles, then compile a package from your
edits:

1. Open the extract in QGIS (drag the `.osm.pbf` in and take its `lines`
   layer, or load roads with QuickOSM) and save it as a GeoPackage, which
   you can edit.
2. Edit it: delete features, draw new lines with snapping on, change
   `highway`, or edit any tag in a column or in GDAL's `other_tags`
   (`"maxspeed"=>"30","oneway"=>"yes"`).
3. Run *Compile routing package from road layers* (also in the Wayfarer
   menu, and *Build…* in the routing panel) on the edited layer, any layer of
   new roads, the `points` layer for barriers and signals, and the original
   extract for turn restrictions. The package becomes the default.

How the layers become a network:

- **Tags.** Every field is an OSM tag, except those listed in the advanced
  options (`osm_id`, `z_order`, `other_tags` and the like); `other_tags` is
  read too, and an edited column wins over it. A feature is a road when it
  has `highway` (or `route=ferry`). A layer of your own works once it has a
  `highway` field (and `maxspeed`, `oneway` or `surface` if you have them).
  Polygons with `highway=pedestrian` are squares people walk across.
- **Junctions.** Lines that share a vertex meet there; lines that cross
  without one do not (bridges, tunnels). An end of a line you drew (no
  `osm_id`) that stops within *Join loose line ends* (1 m by default) of
  another line is joined to it, at its vertex or at a new vertex on it,
  unless one is a bridge or tunnel or they are on different `layer`s. The
  extract's own lines are never moved.
- **Barriers, signals, crossings.** A point layer gives its tags to the road
  vertex it sits on (within 0.5 m): gates and bollards block cars as they do
  in OSM.
- **Turn restrictions and road numbers** come from the original extract:
  they name roads by OSM id, which the lines keep in `osm_id`. A road split
  in QGIS keeps them on the part at the junction. A restriction on a road
  you deleted, or redrew so the roads no longer meet, is dropped and
  counted in the log. Without the original extract there are none.

The tool writes an ordinary `.osm.pbf` and compiles it like an extract
(keep the file with the advanced option to share it or check it in another
tool). Monaco rebuilt from its own GDAL layers routes exactly like the
extract.

Temporary changes for one study (a flood, a closure for a week) need no
compile: give them as an overlay layer to any tool, below.

### Hazard scenarios

*Hazard impact on access* runs the same question with and without a hazard
layer: each place's nearest facility by route cost, and the area within the
given minutes of any facility. On a library with `wayfarer_scenario` the
engine runs both and draws the lost and gained areas on one grid; on an older
library the plugin runs the two analyses itself and compares them, with the
same output fields. Statuses are those of the engine: `unchanged`, `slower`,
`faster`, `cut_off`, `reconnected` and `unreachable`, with `facilityChanged`
when the nearest facility is another one.

*Critical roads* asks the reverse: which road, if it failed, would hurt most.
It closes each candidate in turn (every bridge, tunnel or ford in an extent,
around the trips by default, and the features of a layer) and ranks them by
trips cut off, total extra minutes or worst extra minutes, over each place's
trip to its nearest facility or every origin to every destination. A hazard
given as standing conditions applies to every run, so the scan can answer
which bridge matters most once the flood is in. Only the trips whose path
crosses a candidate are searched again: 1,030 bridge ways in Kraków for 8
places and 4 hospitals took about 2 s on Małopolskie. A time limit, or
Cancel, keeps the ranking of the candidates evaluated so far.

## Routing panel

*Plugins > Wayfarer > Wayfarer routing panel*, or the toolbar button. Pick a
package and a profile, press *Add points on map* and click: with two or more
points you get the route (start, vias, end) with turn-by-turn directions;
click a direction to centre the map there. *Service area* mode draws the
areas within the given minutes of the clicked points. A closures layer, a
traffic speeds layer, the departure time and avoid options apply to every
request. *Build…* compiles a package from an OSM extract or from road layers
you edited, and the panel switches to it. Results go to memory layers in a
*Wayfarer* group, replaced by each new result; *Keep* copies the current one
to a layer of its own. Requests run in the background, and a new click
cancels the one in flight.

Turn-by-turn text follows QGIS's language when the library has guidance
languages (`guidanceLanguages` in `wayfarer_versions`), English otherwise.

## Where it does not fit

- **Public transport** is not routed (a Wayfarer 1.0 non-goal); r5py and r5r
  do transit accessibility.
- **No live traffic:** time of day comes from the traffic speeds you give
  (rules by road class, area or way, in weekly bands); Wayfarer ships no
  traffic data of its own.
- **Large matrices** are pairwise searches: 200 × 200 on Małopolskie took
  about 8 s on a 4-core cloud machine. Hundreds of thousands of cells work
  (the tool splits them into requests of 250,000) but take minutes.
- **Extent:** one package per region or country, or for an area across a
  border, compiled from the extracts of both sides. A continent compiles as a
  bundle, but routing across a bundle is not in the C library yet.
- **Edge geometry:** the C library reports matrix cells, nearest hits and
  likely SAR routes as edge ids, so their lines are drawn with one extra
  route request each.

## Development

`wayfarer_routing/native.py` is the C library binding and imports nothing
from QGIS; `geo.py` converts between QGIS geometry and the engine's JSON;
`processing/` holds the algorithms and `gui/` the panel and settings.

Tests run headless against a package compiled from `fixtures/monaco.osm.pbf`
(about a second), with the system Python that has QGIS (`python3-qgis` on
Debian and Ubuntu):

```sh
cargo build --release -p wayfarer-ffi --features compiler,sar
cd wayfarer-qgis
WAYFARER_LIBRARY=$PWD/../target/release/libwayfarer_ffi.so QT_QPA_PLATFORM=offscreen \
    python3 -m pytest tests
```

`WAYFARER_TEST_PACKAGE` and `WAYFARER_TEST_POINTS` (a JSON list of
`[lat, lng]`) run them on another package.

Build the plugin zip, with a library per platform:

```sh
wayfarer-qgis/scripts/package.sh dist/wayfarer-qgis.zip \
    linux-x86_64=target/release/libwayfarer_ffi.so
```

Strings go through `QCoreApplication.translate("Wayfarer", ...)`; a
`i18n/wayfarer_<lang>.qm` file in the plugin is loaded for QGIS's locale.

## License

Apache-2.0, like the C library it calls. QGIS itself is GPL-2.0-or-later;
the plugin runs in the QGIS process, so a distribution of the two together
is under GPL-3.0 terms, with which Apache-2.0 is compatible.
