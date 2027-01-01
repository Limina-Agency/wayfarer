# Travel-time rasters

`wayfarer raster` (Rust: `RoutingEngine::travel_time_raster`; C: `wayfarer_travel_time_raster`; QGIS: *Travel-time raster to the nearest facility*) writes a GeoTIFF
with the travel time to or from the nearest facility in every cell of a
grid. It covers the roads and the ground between them, so each cell gets a
value even where no road passes. It answers questions like these:

- how far each place is from the nearest emergency department;
- which hospital each place should go to;
- how much of a district is within 30 minutes of a staging area.

Load the result into QGIS, or into any other GIS, as an ordinary raster.

The file holds plain EPSG:4326 cells on the same arc-second lattice as the
terrain files, so rasters made with the same cell size line up cell for
cell. Every request gives the same bytes on every machine and thread count.

## Example: emergency departments in and around Kraków

Compile the region once (the extract is Geofabrik's `malopolskie-latest.osm.pbf`):

```sh
wayfarer compile malopolskie-latest.osm.pbf -o malopolskie.mrt --country PL
```

`hospitals.geojson` is a point layer with one feature per hospital that has
an emergency department, and an integer `id` property:

```json
{"type": "FeatureCollection", "features": [
  {"type": "Feature", "properties": {"id": 1, "name": "Szpital Narutowicza"},
   "geometry": {"type": "Point", "coordinates": [19.939288, 50.082988]}},
  {"type": "Feature", "properties": {"id": 6, "name": "Uniwersytecki Szpital Dziecięcy"},
   "geometry": {"type": "Point", "coordinates": [20.000656, 50.01173]}}
]}
```

This command gives the minutes by car to the nearest of them, and which one
it is, for Kraków and the surrounding powiat, in 3″ cells (about 93 m by
60 m here):

```sh
wayfarer raster malopolskie.mrt --points hospitals.geojson --profile wheeled \
    --max-minutes 60 --bbox 19.6,49.9,20.4,50.3 --cell-arcsec 3 \
    --band time --band facility -o er-access.tif
```

It prints a JSON summary on stdout. The summary gives:

- the grid: width, height, bbox moved out to the lattice, cell size, bands, sample format and nodata;
- the cell counts: `cells` and `reachedCells`;
- each facility as the engine snapped it;
- the off-road model it used;
- the network counts: reached edges, visited edges and road pieces;
- the time spent in each phase.

The full schema is in `schema/travel-time-raster-summary.json`.

### Flags

- `--from lat,lng` adds one facility. You can repeat it.
- `--points FILE` adds the facilities of a point layer (GeoJSON, CSV or GPX; `-` reads stdin). `--id-field` and the CSV column flags work as they do in the other commands (see `wayfarer-cli/README.md`).
  - If every id is an integer up to 16,777,216, the facility band holds those ids.
  - Otherwise the band holds each facility's index, and the summary maps indexes to the layer's ids in `facilityIds`.
- `--band time|road-distance|facility` gives the bands, in order. You can repeat it; the default is `time`.
  - `road-distance` is the straight-line distance in metres from the cell centre to the nearest reached road a walker may join.
- `--reverse` measures travel to the nearest facility (an ambulance returning, a patient driving in) rather than from it.
- `--seconds` writes the time band in seconds instead of minutes.
- `--pace-mps`, `--time-factor` and `--max-off-road-m` tune the off-road leg (see "The off-road leg" below).
- `--terrain FILE` prices the off-road leg over a terrain file instead.
- `--closures FILE`, with `--closure-policy` and its other flags, closes or slows roads from a GIS layer, such as a flood polygon, as it does for `route` and `isochrone`.
- `--request FILE` reads the whole request as JSON. `--terrain` and `--closures` still apply. The schema is in `schema/travel-time-raster-request.json`, and every key is camelCase:

  ```json
  {"facilities": [{"point": {"lat": 50.083, "lng": 19.939}, "id": 1}],
   "profile": "wheeled", "maxTimeS": 3600,
   "grid": {"bbox": [19.6, 49.9, 20.4, 50.3], "cellArcSeconds": 3},
   "bands": ["time", "facility"], "direction": "forward",
   "offRoad": {"timeFactor": 2}}
  ```

- `--no-compress` writes uncompressed strips. The default is Deflate.
- `--max-cells N` refuses a grid with more cells than N. The default, and the highest allowed, is 100 million.

The raster is written to `out.tif.partial` and renamed when it is complete,
so a failure or Ctrl-C never leaves a half-written file.

## The file

- **Format.** A classic little-endian GeoTIFF in strips of about 64 KiB, with the bands pixel-interleaved and Deflate-compressed by default.
- **Sample format.** A lone facility band is UInt32, with nodata 4294967295. Any other set of bands is all Float32, with nodata -9999; facility ids are exact up to 2^24.
- **Georeferencing.**
  - ModelPixelScale and ModelTiepoint give the north-west corner and the cell size.
  - The GeoKeys say geographic EPSG:4326, in degrees, with `PixelIsArea`.
  - The bbox is moved out to the nearest cell edges of the global lattice anchored at 0°,0°. The cell size must be a multiple of 1/120″.
- **Metadata.**
  - GDAL_NODATA (tag 42113).
  - GDAL_METADATA (tag 42112), which holds each band's description and unit (for example `travel time (minutes)` in `min`) and the request: `WAYFARER_PROFILE`, `WAYFARER_DIRECTION`, `WAYFARER_MAX_TIME_S`, `WAYFARER_FACILITIES` and `WAYFARER_OFF_ROAD`.

GDAL 3.12 (through rasterio 1.5) reads the file as EPSG:4326 with these
values:

- the exact affine transform;
- nodata on every band;
- each band's description and unit;
- `AREA_OR_POINT=Area`;
- the `WAYFARER_*` items.

`gdalinfo er-access.tif` shows the same.

From Python, `engine.raster_points(...)` (or `wayfarer.geo.travel_time_raster`
on a GeoDataFrame of facilities) writes the same file with `path=`, or keeps
the cells in memory as a NumPy array (`wayfarer.raster_array`) with the
affine transform (`wayfarer.raster_transform`); `terrain=` is `--terrain`.
See [the package README](../wayfarer-python/README.md#travel-time-rasters-and-terrain).

## Loading it in QGIS

1. Drag `er-access.tif` onto the map, or use Layer > Add Layer > Add Raster
   Layer. QGIS reads the CRS, the nodata value and the band names from the file.
2. Style the time band: Layer Properties > Symbology > Singleband pseudocolor.
   - Choose band 1, `travel time (minutes)`.
   - Use a sequential ramp with Min 0 and Max 60, and the "Equal interval" mode with 6 classes for 10-minute steps.
   - Nodata cells stay transparent.
3. Style the facility band: either add the file a second time and choose
   "Paletted/Unique values" on band 2, or set the band to `facility` in
   Symbology. Each facility gets its own colour, so the map shows which
   hospital serves each area. Join the ids back to `hospitals.geojson` by `id`
   for the names.
4. Draw contours: Raster > Extraction > Contour, with band 1 and an interval
   of 10. This gives 10-, 20- and 30-minute lines that you can label.
5. Count people: Processing > Zonal statistics, or the Raster calculator with
   a population grid such as GHS-POP or WorldPop. Resample the population
   grid to the same 3″ lattice first so the cells match.

## How a cell's time is made

```text
time(cell) = min over reached road points p of (network time at p + off-road leg from the cell to p)
```

1. **Network.** One fastest-time expansion runs from every facility at once
   on the chosen profile, with the request's options and overlays: forward
   from the facilities, or towards them with `--reverse`. It stops at the
   cut-off.
   - Every road stretch it reaches is kept with its network time at both
     ends, so a stretch that the cut-off ends midway counts up to that point.
   - Snapping, closures, turn restrictions and departure-time rules work as
     they do for `isochrone`.
2. **Joining the road.** Each reached stretch that a walker may leave is cut
   into straight pieces and put in a packed tree over their places and
   their least times.
   - Walkers may not leave motorways, motorroads, bridges, tunnels, ferries
     or roads off the ground layer.
   - For each cell, a search over the tree finds the piece and
     the point on it with the least network time plus walk, in closed form.
     So a cell can join a road at a faster point that is not the nearest one.
3. **The off-road leg.** The leg from the cell centre to the road is always
   walked, whatever the network profile, because that is how people reach a
   road from open ground. The next section describes how it is priced.
4. **Cut-off.** Cells whose total time is over the cut-off are nodata. So are
   cells farther than the maximum off-road distance from every reached road.

### The off-road leg

**Straight line (the default).** The leg is priced as a straight line at
`paceMps / timeFactor`.

- By default the pace is the pace model's flat moving speed, 1.041 m/s, and
  the factor is the costed access leg's walking factor, 2. That gives about
  0.52 m/s, or 1.9 km/h, across open ground.
- The factor accounts for detours, vegetation and slope that a straight line
  does not show.
- Use `--time-factor 1` for paths and lawns, or a higher factor for a
  mountain district.
- `--max-off-road-m` (default 10 km) caps how far a cell may be from the
  road it joins. Without a terrain, the cap also never exceeds what the
  cut-off allows at that speed.

**Terrain (`--terrain FILE`).** The leg is priced over a terrain file's
surface for the default walker rules: slope, land cover, water and steep
ground.

- One multi-source least-cost search runs over the surface's 16-connected
  lattice. It is seeded at every post that a reached road piece crosses,
  where a walker may leave that road.
- A seed's cost is the network time at the nearest point of the piece, plus
  the walk to the post, plus the walker's switch cost.
- Moves are priced in the direction they are walked: away from the road for
  a forward raster, towards it with `--reverse`.
- Each cell takes the time at its nearest post. A cell outside the surface
  falls back to the straight line, and `offRoad.straightLineCells` counts
  those cells.
- Impassable ground, such as rivers, lakes and closed areas, stays nodata.
- The summary reports `offRoad.model: "terrain"` and the surface's content
  hash, so a result can be traced to its inputs.
- The CLI builds the surface over the bbox, widened by the longest off-road
  leg, at the departure time in the request (or the epoch).
- In Rust, call `travel_time_raster_on_terrain` with your own
  `TerrainPricer`, for example one with layers or a different incident.
  This needs the engine's `terrain` feature.

## Limits

- **Straight lines ignore obstacles.** A straight-line leg passes through
  walls, rivers, railways and fences. In dense or layered places such as
  Monaco, it can also reach a road on a viaduct or in a cutting from a cell
  above or below it. Bridges and tunnels are excluded, but other stacked
  roads are not.
  - The terrain model sees water and steep ground, but it does not see
    walls or fences unless a terrain layer adds them.
- **Paths never rejoin the network.** The terrain mode is a one-way version
  of FEAT-X12's joint road-and-surface search, which has not landed. A walk
  never crosses open ground to reach a faster road and drive on.
  - Within one cut-off, the result can therefore be slower than the true
    optimum where a short walk would join a much faster road.
  - When FEAT-X12 lands, the terrain mode should move onto it.
- **Pedestrian zones.** On a car profile, the cells of a pedestrian zone are
  priced as a walk to the nearest street a car reaches. For example, Kraków's
  Rynek comes out about 14 minutes from the nearest hospital. Use
  `--profile on_foot` to measure walking access instead.
- **The facility band breaks ties.** Where two facilities give the same time
  within float precision, the band shows the lower id.
- **Overlays are approximate within one edge.** Overlays are applied as the
  isochrone applies them. A closure that covers only part of an edge leaves
  the rest of that edge timed as if the edge were whole.
- **Cell values.** A value is the time at the cell centre, not an average
  over the cell. Use a smaller cell, or resample, where detail matters.
- **Size.** A raster is limited to 100 million cells and 10,000 facilities.
  It is streamed row by row, so memory depends on the network and the road
  pieces, not on the number of cells.

## Measurements

These runs used the Kraków example above on Małopolskie (Geofabrik
extract of 2026-11-18, 230.8 MB package), with 7 emergency departments, the
wheeled profile and a 60-minute cut-off. They ran on a 4-core cloud x86-64
machine shared with other jobs (load average about 30), so CPU time is a
better guide than wall time.

| Run | Cells | Wall | CPU | Peak RSS | File |
|---|---|---|---|---|---|
| Compile Małopolskie | — | 88.7 s | 38 s | 510 MiB | 230.8 MB |
| Raster, 3″, straight line | 460,800 | 14.4 s | 8.0 s | 569 MiB | 1.8 MB |
| Raster, 1″, straight line | 4,147,200 | 56.2 s | 31.0 s | 627 MiB | 16.1 MB |
| Raster, 3″, terrain (Małopolskie 1″ terrain file) | 460,800 | 37.0 s | 21.0 s | 1,010 MiB | 1.8 MB |

- **Network.** In 60 minutes the network search reaches 1.16 million edges,
  most of the voivodeship. 1.53 million road pieces lie near the bbox.
- **Terrain versus straight line.** The terrain model differs from the
  straight line by a median of +0.2 minutes, with 90% of cells between
  -1.7 and +1.2 minutes. Both models give the same facility for 99.7% of
  cells.
- **Since then** the terrain search runs on every core and takes about a
  thirteenth of the time it took (24 s to 1.9 s on 4 cores, for 14.9 million
  posts of 1″ terrain), so a terrain run is little slower than a
  straight-line one.
- **Output.** The two 3″ straight-line runs gave byte-identical files.
