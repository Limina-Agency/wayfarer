# Changelog

One release line: every release gives every crate the same version and is
tagged `v<version>`. Releases up to 0.7 were tagged on two lines,
`wayfarer-v*` (the package, costing, engine, service and C ABI crates) and
`wayfarer-compiler-v*` (the compiler, the `wayfarer` binary and their
crates). Each entry names the package format, the costing model, the C ABI
version and, from 0.8, the wire `apiVersion` a release reads or writes.

## Unreleased

- **Off-road routes, legs and rasters over terrain are many times faster.**
  Costs, paths and every cell are the same as before. On the Tatra foothills
  at 1″ (14.9 million posts), 4 cores:
  - a 40 km walk across open ground takes 0.3 s instead of 2.8, a 10 km one
    55 ms instead of 1.1 s, and an end that can't be reached (an island, a
    fenced area) is found out in 0.2 s instead of 9;
  - a road route with an off-road end costs 2 ms more for the end instead
    of 16;
  - the off-road part of a travel-time raster (60 minutes by car, 3″ cells)
    takes 1.9 s instead of 24, and uses every core;
  - opening an incident takes about 0.9 s instead of 1.8: reading the
    terrain 0.2 instead of 0.55, building the surface 0.56 instead of 0.9 and
    its search grid 0.08 instead of 0.25;
  - `TerrainPricer::from_incident` shares the incident's terrain instead of
    copying it, 164 MB there, and the peak is 200 MB lower.
  - New in `wayfarer-terrain`: `Search::run_seeds` (a field from many cells,
    each with its own cost and tag) and `Incident::shared_terrain`.
    `search::Graph::len` is a slice now, and `search::Grid` has private
    fields, so build one with `Grid::new`.
- **Nearest searches only the targets that can be among the nearest.** Every
  target first gets a lower bound from the potentials stored in the package,
  then the closest are searched. The 5 nearest of 200 points on Małopolskie
  take 15 ms from a point instead of 56, and 12 ms towards one instead of
  174; the 20 nearest 18 ms instead of 349. Answers are the same. `rowCount`
  and `visitedEdgeCount` are lower, as less is searched. Requests whose
  costs are far from the stored ones, such as a speed cap, are searched as
  before.
- **Search and rescue predictions take about a third of the time.**
  `predict_reach` for six hours on foot on Małopolskie takes 0.9 s instead
  of 2.4, `plan_teams` about half of what it took. They set up the package's
  sections again for every road they looked up. Answers are the same.
- **Compile several extracts into one package, cut to a polygon** (FEAT-D2,
  FEAT-D3). `wayfarer compile malopolskie.osm.pbf slovakia.osm.pbf --clip
  tatras.geojson -o tatras.mrt` makes one package for an area across a
  border; either option works without the other. A road with a node inside the
  polygon is kept whole, and one that crosses without a node inside is left
  out. Where extracts overlap the newest is used, so their order doesn't
  matter. The package has one country and time zone and records the polygon's
  hash. In requests: `additionalInputs` and `clip`; in Python,
  `wayfarer.compile([a, b], out, clip=...)`; in QGIS, two new inputs of the
  compile tool. Results list `inputWarnings`, for example about extracts of
  different dates. Requests without the options compile as before, to the
  same bytes.
  - Rust: `CompileStage` has a new first stage, `PrepareInput`
    (`prepare_input`), reported only by such compiles; an exhaustive `match`
    needs an arm for it.
- **Packages are a fifth smaller, and need this version to open.** What
  searches read of an edge (target, twin, access, flags, road rank, junction
  byte, inferred speed, durations) is packed ten edges to a cache line: 6.4
  bytes an edge and small tables instead of 23
  (`docs/design/packed-edges.md`). Poland is 1.96 GB instead of 2.41,
  Małopolskie 181 MB instead of 224. A cold drive of 322 km on average on
  Poland needs 11.2 MiB of the file instead of 13.7 (70 MiB read instead of
  92 with the system's read-ahead). Warm requests and compiles take as long
  as before; routes and costs are the same.
  - Engines of 0.8 and before refuse a new package as too new
    (`RoutingPackageError::TooNew`). This version opens theirs as before.
  - A package's dataset hash changes when it is compiled again, so overlay
    sets bound to the old one don't match the new one.
  - In `wayfarer-package`, `Sections` has accessors (`edge_target(edge)`,
    `edge_twin`, `edge_flags`, `edge_road_rank`, `edge_inferred_speed`,
    `edge_access`, `edge_durations(column)`) in place of the arrays of those
    names. The compile report has `packedEdges`.
- **Matrices on a large package no longer build a metric they gain nothing
  from.** With enough destination-only roads (a car park, a private street)
  around its points, a matrix customized CCH potentials from its own costs
  and threw them away afterwards: 4 s and 1.2 GiB on Poland. The stored
  potentials bound those roads as well, so now only costs below them, such as
  discounts, make it build one. What a request changes is also compared with
  the potentials once, not again for every cell. On Poland's package, 4
  cores, a 100 x 100 matrix across Warsaw takes 4.3 s instead of 8.2, the
  next one 2.7 s instead of 5.8, at a peak of 2.6 GiB instead of 4.0. Answers
  are the same.
- **`wayfarer compile-bundle` stores what a bundle's first routes measured.**
  It ends with what `Bundle::store_landmarks` (cars and walkers) and
  `Bundle::store_portals` write, `manifest.landmarks-*.bin` and
  `manifest.portals.bin` beside the manifest. Before, a host had to call them
  itself, or the first route of every process measured the landmarks again.
  On Poland's 216 containers (4 cores) that takes 1.4 s and 14 MB more, and
  the first car route after a trusted open takes 54 to 58 ms instead of 390
  to 406, the first walk 117 to 162 instead of 639 to 687. From a cold page
  cache the first car route takes 130 to 140 ms instead of 504 to 520. Copy
  the files along with the packages: a bundle without them, or with another
  bundle's, routes the same but measures again.
- **Faster: leg building.** A leg's edge records share the attributes of
  their class instead of copying them, and are read straight into the leg.
  On the Małopolskie corpus drives, building a leg takes 11 % fewer
  instructions and the whole request 7 % fewer (walks: 8 % and 2 %); in
  time, 13 % and 8 % less.
  Responses are the same bytes.
- **Changed (Rust): `wayfarer_package::GraphViewEdge`.** `shared_info` is an
  `Arc<SharedEdgeInfo>` that edges of a class share: its
  `shared_edge_info_id`, `osm_way_id` and `geometry` are left at their
  defaults. The edge's own are `edge.shared_edge_info_id`, the new
  `osm_way_id` and `geometry` (as `GeoPoint`s in the stored direction), and
  `directed_geometry()` gives the polyline in the direction of travel. In
  `wayfarer::internals`, `PackageGraphView::edge_records_for_path` is gone.
- **Added: voice prompts timed by speed.** Navigation progress has a
  `voicePrompt` when a prompt is due: `early`, `near` or `now`, 75, 20 and 5
  seconds before the maneuver at the sample's speed (the route's expected
  speed without one), each once, with the maneuver after it when that follows
  at once. `lastVoicePrompt` carries what was given from progress to
  progress, `durationToNextManeuverSeconds` is new, and the options'
  `voicePrompts` change the times. See `docs/guidance.md`.
- **Changed: the status `approaching_maneuver` follows the sample's speed.**
  It starts 5 seconds before the maneuver when that is farther than
  `approachingManeuverDistanceMeters` (80 m by default, so above 58 km/h);
  samples without a speed keep the fixed distance.
  `voicePrompts.nowSeconds: 0` keeps the fixed distance.
- **Added: a departure per leg.** A route request's `legDeparturesAtMs` has
  one entry per leg, a UTC time or `null` for "leaves when the leg before
  arrives", and each leg's overlay windows, conditional restrictions and
  traffic speeds are evaluated at its own departure instead of the trip's.
  The result then has `legTimes`, each leg's departure and arrival.
  `wayfarer route --via-depart-at`, `route_points(leg_departures=)` in
  Python. Requests without it are answered as before. See
  `docs/time-of-day.md`.
- **Added: a request's own UTC offset.** `options.utcOffsetS` reads
  conditional restrictions and traffic speeds' time bands at that offset
  instead of in the package's time zone, for packages that span two zones,
  on every request with `options`. `--utc-offset` on the command line, where
  a `--depart-at` without an offset is read in it too.
  `BoundTrafficSpeeds::active_rules_in` lists the rules that hold at an
  offset.
- **Fixed: the network export read conditional restrictions in UTC** when
  its costing set `conditionalRestrictionEvalAtMs`, not in the package's
  local time as routes do.
- **Fixed: which of two equal routes is given** no longer depends on rounding.
  A destination at a crossroads snaps to every edge there, at distances that
  differ in their last bits, and those bits could decide between a route that
  ends on one edge and the same route with a zero-length step onto the next.
  The route with fewer edges is given now, whatever bounds the search. Costs
  are the same.
- **Added: automatic legs** (FEAT-X1b, `docs/design/off-road.md` section 9). A
  route's `legs` take `"auto"` (`RouteLegMode::Auto`): the engine takes the
  roads or a straight line, whichever costs less, and the straight line where
  there is no route. The line costs what an off-network stretch does, so with
  the defaults a walker goes straight when the roads cost more than twice the
  time across; `offNetwork.costFactor` 1 compares with the time itself. It is
  at most twice `offNetwork.maxRadiusM` long and crosses no motorway and no
  active `no_go` overlay. The engine doesn't know water, rail or buildings, so
  the line may cross a river. A request with an automatic leg has `offNetwork`
  on, with the profile's defaults if it sets none. New in the result:
  `legChoices`, with what each automatic leg chose, why, and what both ways
  take. Requests without `"auto"` give the same results. For Rust callers
  `RouteLegMode` has a new variant and `RouteResult` a new field.
- **A bundle's first routes wait less for the disk**
  (`experimental-regions`). A cold route found its containers one after
  another and waited for the disk at every step. Once its overlay is done,
  the containers it will cross are known: their potentials are now prepared
  side by side, and the way each potential points is read ahead of the
  search. The overlay's bounds and each container's restriction data are
  read side by side too. `Bundle::store_portals()` writes what every route
  reads around the containers' portals, and where to read on from there, to
  a file beside the manifest (`manifest.portals.bin`, 3 MB for Europe's 297
  containers), so that a route asks for just those parts, in one go. Call it
  once, after `Bundle::verify`; it is checked and passed over as the
  landmarks' file is, and without it a route finds these parts itself. On
  Europe, with both files, a cold page cache and 4 cores, the first long
  route takes 0.43 to 0.53 s instead of 1.3 to 1.5 s, the 17 after it 0.18
  to 0.19 s on average instead of 0.35 to 0.39 s, and short routes 30 ms
  instead of 60. In memory long routes take 49 to 50 ms instead of 53 to 55,
  on four threads rather than one, and short ones as long as before. Routes
  are the same.
- **Fixed: first routes on a bundle could wait for each other for ever**
  (`experimental-regions`) when they ran inside one rayon pool: a thread
  waiting for a container's checks could pick up another route that needed
  the same ones. Found by reading the code, not seen in a run.
- **Car routes take a third of the time, on packages and bundles.** The
  stored search arcs now count the least cost of the turns along a path
  (`docs/design/stored-potentials.md` section 12), so searches know most of
  what a route pays at junctions. A route search starts from the origins alone
  and searches from the destinations too only if it runs long. Bundles
  (`experimental-regions`) search the same way, walk through chains and dead
  ends as packages do, and look at a narrower part of the overlay. On Poland,
  warm:
  - 200 car routes average 2.8 ms instead of 7.5 on the package and 6.0
    instead of 17.1 on the bundle of 246 containers;
  - 1,000 car routes of at most 60 km average 2.1 ms instead of 6.0 on the
    bundle;
  - 200 walks across the country average 59 ms instead of 152 on the
    package and 75 instead of 217 on the bundle.

  Costs are the same; of routes equally good within one part in ten
  million another may be picked. Alternatives are looked for with those
  turns counted, so some differ: on 300 Czech routes as many are found, the
  same ones for 257, and they cost 19.6 % more than the best route on
  average instead of 20.1 %. Search arcs and
  portal bounds of packages compiled before this are skipped, and a bundle
  needs its bounds: compile its containers again, or add current ones with
  `examples/store_search_arcs`. `Bundle::route_forward` and
  `BundleQueryStats::forward_settled_count` are gone.

- **Routes with alternatives take a third of the time on large packages.**
  Finding them swept the whole network, for the paths from the start and
  those to the target. Now only the parts a long enough shared stretch can
  cross are swept, on every core of the query. Routes are the same. With two
  alternatives on Poland, 4 cores, the median is 71 ms instead of 221 and 4
  clients get 20 routes a second instead of 10; on Małopolskie 18 ms instead
  of 27, and 83 a second instead of 66. With 16 clients there and no
  `QueryPool`, the slowest of 1,000 takes 2 to 3 s instead of 5 to 7. The
  tables this needs are made by the second such request on a profile, which
  takes about 1.2 s longer on Poland, and add 90 to 250 MiB to the peak
  there, the most with 4 clients. The first request, and every one on the
  mobile memory profile, sweeps the network as before.
- **`wayfarer-server` answers more requests a second, for more memory.** It
  allocates with mimalloc (feature `mimalloc`, on by default) and makes room
  for the whole answer before writing it. On Małopolskie with 4 clients,
  `/v1/route` answers 403 requests a second instead of 364 and the OSRM
  endpoint 914 instead of 786, at a peak of about 590 and 545 MiB instead of
  470 and 400. Build with `--no-default-features` for the system's
  allocator. New harness: the `concurrent_bundle` example.
- **Packages store what searches read of the CCH, not the whole of it, and
  for walking too.** A package stored the CCH topology and the drive
  metric. It now stores each column's search arcs (`CchSearchArcs`,
  `docs/design/stored-potentials.md` section 11): the arcs some shortest
  path takes, 40 % of a car's and 71 % of a walker's on Poland, packed by
  node. The default is now `--stored-potentials wheeled,on_foot`. Poland is
  2.30 GB instead of 2.54 (Małopolskie 214 MB instead of 231), and the two
  columns take 401 MiB there instead of the 997 that the topology and both
  metrics did, which is what a bundle's containers store. On Poland, 4
  cores:
  - the first walk takes 25 ms and 15 MiB of heap instead of 3.1 s and
    977 MiB;
  - `open` takes 0.44 s instead of 0.71 s with the file in the page cache;
  - a drive of 320 km on average on a cold cache needs 14.2 MiB of the
    file instead of 19.8 (92 MiB read instead of 113 with the system's
    read-ahead);
  - warm drives take 4 to 11 % less time, warm walks 2 to 13 %.

  Routes are the same. A profile whose costs aren't stored (`Tracked`,
  `Emergency`, SAR) builds the topology on its first route, unless the
  package stores it (add `topology` to `--stored-potentials`, 264 MiB on
  Poland). Compiling Poland takes about 10 s longer. Packages of earlier
  versions open and route as before, and earlier engines read new packages,
  building the potentials on first use. New in `wayfarer-package`:
  `search_arcs`, with `prune` for any customized metric.

- **A bundle's landmarks can be stored** (`experimental-regions`).
  `Bundle::store_landmarks(profile)` writes the overlay's landmarks for the
  profile's column to a file beside the manifest
  (`manifest.landmarks-<column>.bin`), and later opens read it on the
  column's first route instead of measuring the overlay from and to 16
  states. On Europe's 297 containers that takes 16 to 20 ms instead of 1.8
  s for a car and 3.0 s on foot, for 18 MB a column. The open and the first
  long route, cold, take 1.8 to 2.0 s, against 2.8 to 2.9 s without the
  file. Call it once, after `Bundle::verify`. The file names the packages
  it was measured on and ends in a checksum: after a container is rebuilt,
  or without the file, the landmarks are measured as before. Routes are the
  same either way.
- **A trusted bundle open reads headers and portals only**
  (`experimental-regions`). `Bundle::open_with` with trust tokens found every
  portal edge's source, counted each container's stubs and ran each
  package's trusted checks (cell tree, cell directory, top cells) before it
  returned, which on Europe's 297 containers read 6.2 GB. The first route
  that reaches a container now does that for it, with the reads asked for
  ahead (`madvise`), and a check that fails fails the route. On a cold page
  cache, 4 cores, Europe opens in 0.10 to 0.13 s instead of 3.1 to 4.4 s
  and reads 0.19 GB; warm, in 0.04 to 0.06 s instead of 0.29 to 0.38 s.
  The open and 18 long routes after it take 12.5 to 13.2 s instead of 13.6
  to 14.1 s, but a route into containers not read yet takes longer than it
  did (0.57 to 0.61 s on average over those routes instead of 0.47 to 0.50
  s). Routes are the same. New: `PackageFile::open_deferred` and
  `check_deferred` (also on `RoutingPackage`), and `Sections::stub_count`.
  `open_with` on one package checks what it did before. A host that routes
  on one of a trusted bundle's packages alone (`Bundle::package`) calls
  `check_deferred` first.
- **Added: `QueryPool`, for hosts that answer many queries at once.** It
  runs a fixed number of queries together, each on threads of its own, lets
  a bounded number wait in the order they came and refuses the rest
  (`QueryPoolBusy`). A query's parallel work no longer shares rayon's
  global pool with every other query's, and a package keeps one search
  state per worker. One pool serves any number of engines; answers don't
  change. On Małopolskie with 4 cores, 16 clients asking for routes with
  two alternatives see a p99 of 0.58 s instead of 3.4 s at a peak of
  575 MiB instead of 1,002, and 16 asking for plain routes 96 ms instead of
  184 at 428 MiB instead of 811; the median route with alternatives waits
  longer, 414 ms instead of 256, as routes are now answered in turn.
  `wayfarer-server` answers everything
  but matrices and trips on one, with a worker per `--threads`.
- **Queries that need the same new cost column or metric at once build it
  once.** Each used to build a copy, and all but one were thrown away.
  Eight first routes of a tracked vehicle asked for together take 0.7 s
  instead of 3 s and 490 MiB instead of 620.

- **Fixed: a route no longer waits for a matrix running beside it.** On the
  desktop memory profile matrices searched their cells on rayon's global
  pool, to which routes hand small jobs too (alternatives, the recosts of a
  long route): a route asked for while a matrix ran could wait until the
  matrix had no cells left to start. Matrices now have a pool of their own,
  one per process and as large as the global one. On Małopolskie, 4 clients
  asking for routes next to one asking for 100x100 matrices see a p99 of
  77 ms instead of 11.7 s. A matrix called from a rayon thread still runs
  in that thread's pool, so hosts bound its threads as before. New harness:
  the `concurrent_queries` example.
- **The nested dissection takes less than half the time.** The minimum cuts
  behind the CCH node order and a bundle's partition are found in rounds of
  guided depth-first searches over a network laid out in search order,
  instead of by ISAP over the cell's own numbers, and `wayfarer partition`
  no longer dissects cells that already fit a container. Orders, packages
  and maps are byte-identical. On Poland, 4 cores, dissecting its road
  skeleton whole takes 26 s instead of 60 s, and `wayfarer partition
  --keep-roads` as a whole 46 s instead of 93 s.
  `cch_order::cell_major_order_down_to` is the partition's order.

- **Walking times follow climbs and descents** (roadmap FEAT-T2). In a
  package with the `elevation` group, `OnFoot` and `Legged` take their flat
  time on an edge times a slope factor: the walking pace model's curve,
  fitted on 2,945 km of GPS tracks (`wayfarer_costing::walking`), 1.15 up a
  10 % grade, 1.44 up 20 %, 1.23 down 20 %, never below 1. Steps take the
  longer of their stair time and a footpath's on the slope; ferries take
  none. Routes, matrices, isochrones, trips, bundles, the network export
  and the SAR tools all read it.
  **Results change** for these two profiles on packages with elevation:
  longer times in hills, and routes that climb less (Kasprowy Wierch to
  Morskie Oko: 12,407 s and 825 m of climb instead of 9,516 s and 956 m).
  Packages without elevation, and the other profiles, give the same
  results. Packages with elevation need no recompile: package bytes and the
  costing model version (1) are unchanged, since the stored on-foot costs
  stay flat and bound the slope-aware ones.
  SAR reach reports `slopeApplied: true` there, and measures the pace
  model's ratio with slopes on both sides. New in `wayfarer-costing`:
  `walking_time_factor`, `slope_stretches`, `SlopeStretches` and
  `PaceModel::slope_time_factor`.
- **Fixed: a route's cost breakdown left out hills.** On a package with
  elevation, `costSummary` and each edge's `costBreakdown` costed a
  bicycle's or truck's edges as flat, so they did not add up to the route's
  `cost`. Routes, times and costs themselves were right.
- **Large matrices prepare themselves.** A matrix whose search would take
  longer than building turn potentials now builds them, answers itself from
  them and keeps them for later matrices, where only
  `RoutingPackage::prepare_turn_potentials` or a stored metric did before.
  Several smaller matrices add up to one. On Małopolskie, 4 cores, with
  nothing prepared, a first 1,000 x 1,000 takes 3.6 s by car instead of 347
  and 3.4 s on foot instead of 205, and later ones about 1 s; 100 x 100
  takes 1.5 s by car and 2.6 s on foot instead of 4.0 and 17.1. That holds
  for requests with costs of their own too (hills, bicycles, trucks, a
  speed cap, avoided tolls), which the turn CCH could not answer before.
  **Memory:** building may take about 420 bytes per edge of the package at
  the peak, half of it kept, within
  `RoutingPackage::set_matrix_preparation_limit`: 2 GiB by default on
  desktop (about 5 million edges), 0 on mobile, where nothing changes.
  Beyond it a matrix is searched as before. `matrixPreparationBytes` in the C ABI's
  open options and `matrix_preparation_bytes` in Python's set it; what is
  kept counts towards the memory budget and is reported as
  `matrixTurnBytes`. Cells are the same.
- **Matrices with edge ids, and vehicles' restrictions of several turns,
  stay on the turn CCH.** Its cells now give their edges, so
  `includeEdgeIds` no longer means searching cell by cell (150 x 150 cars on
  Małopolskie: 2.7 s instead of 10.5, then 0.7). A turn that completes a
  via-way restriction is banned in the metric itself, at copies of the edges
  before it, instead of sending every cell whose best path takes it to the
  cell search: a later 400 x 400 truck matrix takes 0.27 s instead of 10 to
  13. A metric's triangles are found as paths need them (6 % of the arcs
  for a 1,000 x 1,000), not all by the first matrix. The turn costs'
  revision is 2: packages compiled with `--stored-turn-metrics` before this
  route as without them until they are compiled again.
- **Vehicle matrices on the turn CCH take less than half the time, and less
  again towards the same targets.** With
  `RoutingPackage::prepare_turn_potentials`, a 1,000 x 1,000 car matrix on
  Małopolskie (4 cores) takes 3 to 5 s instead of 10 to 13 s, and about 2 s
  once its targets were searched before; 8 x 1,000 takes 0.1 s then. Only the
  tree paths the cells use are unpacked, and a cell without a path is no
  longer searched through pockets it may not use. Each metric keeps up to
  64 MiB of searched targets, the least recently used dropped first
  (`RoutePackageMemoryStats::matrix_target_bytes`, `matrixTargetBytes` in
  the package info's `memory`); they count towards the memory budget and
  are the first to go when it is passed. The turn CCH answers matrices from
  100 cells (500 before). Every cell of the measured matrices is the same,
  to the bit where the turn CCH answered it before.
- **Matrices with a cut-off are searched the way their spread, the roads
  around them and the cut-off make cheapest**, instead of by the number of
  targets alone: cell by cell, by rows, or, new with a cut-off (on foot
  too), on the turn CCH. On Małopolskie with the turn CCH, 100 x 500 drives
  within 30 minutes take 1.5 s instead of 15 to 18 s (0.3 to 0.5 s after the
  first), and 200 x 200 drives across Kraków within 10 minutes 1.8 s instead
  of 7.9 s. Without it, 20 x 400 drives within 30 minutes take 1.8 s instead
  of 4.7 s.
- **Fixed: a matrix with a cut-off could report a reachable cell as
  `beyond_limit` or `unreachable`.** A row whose only way on was a penalised road (a track, a
  destination-only street) stopped there and took every target left for
  beyond the cut-off. It affected matrices with a cut-off and more than 300
  targets by vehicle, or 16 on foot: 146 of 1,000,000 cells in a 1,000 x
  1,000 matrix within 10 km on Małopolskie, where 7,067 are reachable.
- **A package can store turn metrics, for large matrices without preparing
  them.** `wayfarer compile --stored-turn-metrics wheeled`
  (`CompileRequest.storedTurnMetrics`) appends the car's customized turn CCH
  to the package, and the engine reads it in place: matrices of 100 cells
  or more are answered from it, as after `prepare_turn_potentials`, which
  on Poland takes 38 s and 10.5 GiB. Poland opens in 1.0 s instead of
  0.4; a 300 x 300 car matrix takes 3.3 s the first time and 0.5 s after
  that, against 64 s cell by cell. On Małopolskie the first takes 0.6 s,
  against 39 s. A metric about doubles the package (Poland 2.1 to 4.3 GiB)
  and needs memory to build (7.8 GiB there).
  `on_foot` stores the walking routes' metric instead, which shortens long
  walks. The sections (640 to 644) are outside the dataset hash, engines of
  earlier versions skip them, and `verify` checks them against the package's
  turns. Off by default
  (`docs/design/stored-turn-metrics.md`).
- **Car routes stay on the node potentials after `prepare_turn_potentials`.**
  The turn potentials settle fewer edges but cost more than they save: on
  Poland the median car search takes 8 ms on the node potentials and 12 ms
  on the turn ones. The routes are the same. Walking and cycling routes
  still use them.
- **Preparing turn potentials takes a third less memory.**
  `prepare_turn_potentials` customizes the turn CCH by pushing each node's
  triangles up instead of pulling them from below, so it no longer lists
  every arc downward too, nor computes every turn's weight ahead, and it
  compacts a metric one direction at a time. The metrics are the same bits.
  Preparing car routes peaks at 794 MiB instead of 1,199 on Małopolskie and
  at 2.9 GiB instead of 4.3 on Czechia (11.3 s instead of 14.3 s, 4 cores);
  Poland, which ran past 12.5 GiB, peaks at 10.2 GiB and takes 38 s.
- **A continent's road nodes are located in one read of its nodes.** When
  they don't fit in one locate pass (Europe under 8 GiB: 8 passes of 100 M),
  `wayfarer partition` and `wayfarer split` no longer decode every node blob
  of the extract once per pass, and once more for the tagged road nodes.
  `osm-pbf-ingest` 0.8.1's `stream_node_locations` reads the nodes once;
  each road node's location goes to a temporary file at its position (8
  bytes a node, next to the refs' locations), and each pass over the ways
  fills the refs of a range of road nodes from it, about 10 bytes a node
  instead of 20, so there are fewer passes too. An extract whose road nodes
  fit in one pass is read as before. Maps and inputs are byte-identical. On
  4 cores, Germany forced into 8 passes: the partition (`--keep-roads`)
  locates in 34 s instead of 134 s (160 s with the tagged road nodes read
  after the passes) and takes 3:43 instead of 5:20; the split reading the
  extract locates in 24 s instead of 143 s and takes 1:43 instead of 3:44.
  Poland in 4 passes: 11 s instead of 37 s. Europe's partition spent 23.5 of
  its 42.5 minutes locating in 8 passes; with the other changes here it now
  spends 4.4 of 9.3 (the extract of 2026-12-23, 8 GiB, 4 cores).
- **Walks in packages with elevation are searched with the hills in mind.**
  Their searches were bounded by the walking costs without slopes, and tried
  every way round a range before crossing it. In a package with elevation the
  walking column's stored search arcs now weigh its costs with slopes
  (`docs/design/stored-potentials.md` section 11). Routes, matrices and
  isochrones are the same. Alternatives to a walk are now looked for among
  the costs with slopes, so some differ on hills; there are as many.
  On Małopolskie, 4 cores, twelve walks of about 100 km take 63 ms instead of
  365, and twelve of 40 km 53 ms instead of 110, as without elevation; a
  walking matrix of 10 by 10 takes 0.22 s instead of 0.49 and one from 1
  point to 60 0.10 s instead of 0.57, and later ones are 2 to 3 times as
  fast. Those packages grow by 1.6 %, as climbing and descending an edge cost
  different times. A package with elevation and no stored walking arcs
  customizes these bounds on its first walk, as it did the flat ones. Bundles
  still bound walks with the flat costs. `RoutingPackage::verify` checks the
  arcs. New in `wayfarer-costing`: `slopes`; new in `wayfarer-package`:
  `Sections::stored_slope_arcs`.
- **Isochrones take about half the time.** The results are the same to the
  bit. The expansion keeps one record per edge it reaches, where it kept
  several tables, queues its labels in buckets of cost instead of a heap, in
  the same order, and asks for the memory it is about to read. On
  Małopolskie, 4 cores, an hour's drive around Kraków takes 0.50 s instead
  of 0.97 and a three-hour walk 0.21 s instead of 0.37; 36 cases on foot,
  off-road and by car are 1.3 to 2.2 times as fast, most of them 1.6 to 2.0.
  Reverse isochrones take 0.31 s by car (0.49) and 0.08 s on foot (0.14).
- **Travel-time rasters are 2.3 to 3.1 times as fast, and isochrone polygons
  1.6 to 2.2 times.** The results are the same to the bit. A raster's road
  pieces go into a packed tree in Hilbert order, sixteen boxes to a node,
  instead of an R-tree, and a cell's search starts from the piece that won
  the cell before it. A road travelled both ways is decoded and cut once
  (`wayfarer_package::format::ShapeReader` reads the shapes of consecutive
  roads without starting over at each). Polygons draw in small copies of
  the grid that are merged, so threads no longer wait for each other's
  rows, and measure a grid node's distance once, not once per road near it.
  Contours that hold one another draw only what each adds to the one before.
  On Małopolskie, 4 cores, a raster from 20 facilities takes 250 ms on foot
  (781) and 592 ms by car (1,374), most of it now the search; an isochrone
  with a polygon 138 ms on foot (260) and 453 ms by car (742), and with four
  contours 195 ms (419) and 594 ms (1,115). A wide `spreadM` gains the most:
  1,000 m on a 30 m grid takes 0.29 s on foot instead of 5.2 s. Rasters
  need a little less memory. Polygons need more, 40 to 175 MB in these
  runs, for the shapes they keep, the copies and, with several contours,
  a second grid. All three are bounded.

- **`wayfarer split --roads DIR` no longer reads the extract.** `wayfarer
  partition --keep-roads DIR` keeps the tagged road nodes too (barriers,
  traffic controls and motorway exits, with their tags), so the split from
  the kept roads reads nothing but `DIR`, and the extract can go once the
  partition is done. The partition takes them from the same read of the
  extract's nodes as the road nodes' locations; the split reading the
  extract does the same instead of reading the nodes once more.
  Kept road directories of earlier versions are refused (layout 2). The
  inputs are byte-identical: on Poland, 4 cores, the split from the kept
  roads takes 12.6 s instead of 17.7 s and the split reading the extract
  27.2 s instead of 31.4 s, for 1.4 s more in the partition's locate pass
  and 8 MB more in `DIR`.

- **`wayfarer split` writes a bundle's inputs two to three times as fast.**
  Each container's input is written from its own part of the temporary file,
  which now holds its ways' node ids too, instead of decoding the extract's
  packed ways again for every container: ways in id order are spread over a
  continent, so each container used to decode nearly all of them. Finding
  each way's containers no longer looks its nodes up among the road node ids
  either. The inputs are byte-identical. On Poland's kept roads, 4 cores, the
  split into 21 containers takes 7.7 s instead of 16.2 s, and into 422
  containers 17.7 s instead of 51.4 s.

- **The compiler reads PBF with `osm-pbf-ingest` 0.8.1** (from 0.5.0), which
  adds `changes::split_pbf`, `extract::extract_pbf`, batched node lookups
  (`NodeLocationStore::get_many`), `PrepareOptions::keep_relations` and
  libdeflate inflation of PBF blobs. A relation member's role is now an
  interned `Role` rather than a `String`; the compiler reads it as a `&str`,
  so nothing else changes. The workspace's `roaring` goes to 0.12 with it.
  Packages are byte-identical: Monaco, Małopolskie and Poland compile to the
  same bytes as with 0.5.0, in the same time and peak memory (Poland about
  3:40 and 4.9 GiB on 4 cores, both versions).
- **A compile takes less than half the CPU time and about 40 % less
  memory.** The line network finds crossings and shared nodes in buckets
  instead of sorting every point, the graph builder takes road segments in
  flat runs, enhancement and costing work out what follows from an
  attribute class once per class, the graph is renumbered once instead of
  twice, a container is cut before its package is written instead of after,
  and the node order drops the directions of a cell that can't be its cut.
  Packages are byte-identical. A typical container of Europe (1.5 million
  edges) compiled on one thread takes 8.7 s of CPU instead of 20.1 and
  420 MB instead of 690. `compile-bundle` also parses the container map once
  instead of once per container, and no longer reads every package again to
  write the manifest.
- **`wayfarer partition` does the work around its dissections on every
  thread.** Building the road skeleton, the coarse cut into parts and the map
  were mostly serial, and two parts are now dissected at once where memory
  allows. On Europe under 8 GiB, 4 cores, everything after the node locations
  takes 313 s instead of 586 s, with the same map. The split from kept roads
  takes about a fifth less time, with the same inputs.
- **`compile-bundle` admits about twice as many compiles at once.** A
  container's predicted peak memory is 128 MiB plus 16 bytes per byte of its
  input instead of 256 MiB plus 28: Europe's 297 containers peak at 0.58 to
  1.04 times it. 8 GiB now admit 15 containers of the median size instead
  of 8, given as many threads.
- **A compile takes about a tenth less CPU time.** Reading a road segment's
  shared attributes searched three sparse lists (exact points, lineage and
  coverage ids) that hold nothing for nearly every segment; a bit per segment
  now says which have an entry. Packages are byte-identical: a container of
  Germany compiled on one thread takes 19.6 s instead of 22.1 s.

- **A bundle chooses the containers a snap reads** (`experimental-regions`).
  `Bundle::snap` used to snap in every container and keep the candidates
  on edges each owns; it now reads only the containers
  `Bundle::containers_near` finds: those whose request grid lists, in a
  cell the snap's window meets, an edge with an end they own. The first
  snap indexes which grid blocks each container covers (Poland: 3,546
  blocks over 255 containers, 57 KB). The candidates are the same as
  before. On a 255-container Poland bundle a snap reads 1.03 containers
  at 75 m and 1.29 at 1 km, against 6.4 for the container map's owner and
  neighbours (what the Europe benchmark passed to `snap_in`) and 255 for
  the old `snap`; warm 1 km snaps take 4.3 ms on average (6.0 with the
  map's neighbours, 6.3 with every container). Callers no longer need the
  container map to snap. `RequestView::grid_entries_in` lists the grid
  entries under a box.

- **Long bundle routes no longer rebuild their path at every meeting**
  (`experimental-regions`). Where the two sides of a bundle search overlap,
  they meet again at each edge of the best path, and each meeting used to
  walk the whole path to find that out. A meeting that is the best path
  again, or a tie with more edges, is now dropped before any walk. Routes
  are the same. On a 245-container Poland bundle, 1,000 random routes walk
  1,171 paths instead of 53,280, and the search on car routes takes 12 ms
  on average instead of 16 (p95 22 ms instead of 45).

## 0.8.0 (2026-12-13)

Package format 3 written (reads 2 and 3), costing model 1, C ABI version 1
(additive), wire `apiVersion` 1. The first release on one tag (`v0.8.0`)
and the first whose JSON results carry `apiVersion` and `warnings`.
Format-3 packages gain optional sections, so their bytes are not 0.7.0's
(their dataset hash is): the stored CCH topology and drive metric and a
cell directory, which make the first drive on Poland about 40 ms instead of
5 s for a package 30 to 35 % larger, and the package's time zone. This
release also ships most of Tranche 2 (reverse and area isochrones, trip
optimisation, bicycle and truck profiles, guidance in eleven languages,
local-time conditional restrictions), time-of-day traffic speeds, hazard
scenarios and criticality scans, travel-time rasters, network export,
larger and streamed matrices (and, opt-in, an edge-based CCH that answers
a 1,000 x 1,000 car matrix in 9 s instead of 335 s), continent bundles
(experimental), iOS and Android builds, and the first host packages: Python (`wayfarer-routing`),
a QGIS plugin (experimental), a WebAssembly build (experimental) and an
HTTP server (experimental, not released as a binary).

### Migrating from 0.7

- **Packages.** 0.8 reads 0.7's packages and routes on them as before,
  but without a time zone their conditional restrictions are evaluated in
  UTC, and the first route builds the CCH topology as 0.7 did. Recompile
  for the stored potentials, the cell directory and local time
  (`--country` or `--time-zone`). A package compiled with a time zone does
  not open in 0.7 and older engines: the time zone is a must-understand
  parameter, so an engine that would read the restrictions in UTC refuses
  it (0.7 reports `TooNew`). The other new sections are optional and a 0.7 engine skips them.
  `--stored-potentials none` leaves the potentials out (a smaller package,
  0.7's first route).
- **Conditional restrictions need a time.** `departureAtMs` now drives them
  (`conditionalRestrictionEvalAtMs` still wins), in the package's local
  time. The engine no longer reads the clock: a request without either
  time applies no conditional restriction (0.7 used the wall clock), and an
  overlay with a time window and no time fails with `InvalidRequest`.
- **JSON.** Every result starts with `"apiVersion": 1` and `"warnings"`.
  Requests are read as before but warn on unknown keys, snake_case aliases
  and deprecated values; a request whose `apiVersion` is not `1` fails with
  `unsupported_api_version`. The search and rescue reach and team plan
  results moved their notes from `warnings` to `notes`. Route and map-match
  edges gain `osmWayId`, routes on packages with elevation gain
  `elevation`.
- **C ABI** version 1, additive: `wayfarer_area_isochrone`,
  `wayfarer_area_isochrone_with_cancel`, `wayfarer_optimize_trip`,
  `wayfarer_scenario`, `wayfarer_criticality`, `wayfarer_export_network`
  and `wayfarer_travel_time_raster`; the open options `"validation"` and
  `"memoryBudgetBytes"`; `wayfarer_versions` reports `apiVersion` and
  `guidanceLanguages`.
- **Results that change on purpose:** straight access legs no longer cross
  motorways (`access_crosses_barrier`), conditional restrictions follow
  local time, and isochrone labels tied on time no longer depend on queue
  order.
- **Temp files and staging.** Compiles write `<output>.<process>-<n>.tmp`
  (terrain: `<path>.<process>-<n>.partial`) instead of `<output>.tmp`, and
  an interrupted `compile-bundle` leaves a `.staging-*` directory in its
  output directory.
- **Deprecated, still working:** `MobilityProfile::Default` (use
  `Wheeled`; `"default"` on the wire warns), the `ssvg_*` fields and `Ssvg*`
  variants, `TURN_COST_SECONDS_PER_LEGACY_UNIT` and `U_TURN_LEGACY_COST`.
  They are removed no earlier than two releases and four weeks from now.
- **Rust API (breaking),** from `cargo semver-checks` against 0.7.0 and
  the pull requests' compatibility notes. Struct literals need the new
  fields; `::new`, the new `with_*` setters and `Default` are the way to
  build requests now.
  - `wayfarer`: `RouteRequest`, `RouteMatrixRequest`, `NearestRequest` and
    `RouteIsochroneRequest` gain `traffic_speeds`; `RouteMatrixRequest`
    gains `max_duration_s` and `max_distance_m`; `RouteIsochroneRequest`
    gains `direction`; `RouteOptions` gains `language`; `LegResult` and
    `RouteResult` gain `elevation`; `RouteEdgeAttribution` gains
    `osm_way_id`; `CorrelationRejectReason` gains `AccessCrossesBarrier`.
    `RoutingEngine::package()` returns `&RoutingPackage` instead of
    `&Arc<RoutingPackage>` (#146).
  - `wayfarer-package`: `MobilityProfile` gains `Bicycle` and `Truck` (and
    `MobilityMode` their bits); `Section` gains the CCH, region, cell
    directory and elevation sections and `Presence` gains `Optional`;
    `SharedEdgeInfo`, `GraphViewEdge`,
    `RoutingPackageMetadata`, `Sections`, `PackageParams` and
    `RoutingPackageVerification` (`trust_token`) gain fields;
    `format::format_3_slots` takes a third argument.
  - `wayfarer-costing`: `ProfilePolicy` gains `Bicycle` and `Truck`;
    `RouteCostingOptions` gains `bicycle`, `truck` and
    `conditional_restriction_utc_offset_s`; `EdgeCostInputs` gains
    `profile_attrs` and `elevation`.
  - `wayfarer-compiler`: `PackageBuildOptions` and `PackageBuildReport`
    gain the stored potentials, time zone, cell directory, attribute
    groups, terrain, container and elevation fields;
    `bundle_compile::predicted_peak_bytes` takes a container input's bytes
    instead of its map edge count (#145).
  - `wayfarer-road-graph`: `RoadWayFacts` gains the cycleway, shoulder,
    `maxlength`, `hgv`, `hov`, `indoor`, hazmat and cash-only toll fields.
  - `wayfarer-sar`: `ReachResult` and `TeamPlanResult` rename `warnings`
    to `notes`.
  - `wayfarer-service`, `wayfarer-ffi`, `wayfarer-layer`,
    `wayfarer-terrain`, `wayfarer-terrain-compiler` and
    `wayfarer-line-network` have no breaking change.

### Changes

- **Faster first route: stored CCH potentials** (#130, #131, #132). A
  format-3 package stores its CCH topology (sections 322 and 323) and the
  metric of the column `wheeled` routes on (324), and the engine reads them
  in place instead of building them on the first route. The sections are
  optional and outside the dataset hash; a 0.7.0 engine skips them and
  routes as before. `wayfarer compile --stored-potentials` chooses them
  (`none`, or any of `topology`, `all` and profile names; default
  `wheeled`), as does `CompileRequest.storedPotentials`; the compile report
  gains `storedPotentialsMs` and `storedPotentialsByteLen`, and `verify`
  rebuilds them and compares them bit for bit. A default drive's strict
  destination-only column is now the stored column read through a bitset of
  the closed edges instead of a copy (3.3 MiB on Poland instead of 208 MiB).
  Packages grow by 30 to 35 % (Małopolskie 170 to 220 MiB, Poland 1.79 to
  2.36 GiB). The CCH build and customization moved to
  `wayfarer_package::cch` so the compiler runs the engine's own code.
- **Added: the paged package** (#139; PG-1 and PG-2 in
  `docs/design/paged-package.md`). Format-3 packages store a cell directory
  (section 321, optional, outside the dataset hash): two levels of cells,
  each with where its nodes, edges, shared infos and shape bytes start and
  a BLAKE3 of its slices; `wayfarer info` summarizes it. `verify` returns a
  trust token (root checksum, length, modification time and build version),
  and opening with it (`PackageValidation::Trusted`, the C ABI's
  `"validation"` open option; the CLI prints the token) checks only the
  header, table, cell tree, cell directory and top cells: 2 ms instead of
  40 ms on Małopolskie. Destination-only pockets are found by a walk from
  the endpoint, and derived and strict columns are costed a page at a time.
  `RoutingPackage::memory_stats` reports what a package keeps between
  requests and `set_memory_budget` bounds it (Mobile: 64 MiB by default; the
  C ABI's `"memoryBudgetBytes"` open option, the stats in `wayfarer_info`).
  With the stored potentials, the first drive on Poland takes about 40 ms and
  keeps 20 MiB of heap with a warm page cache (0.7.0: 5 s and 1.5 GiB); the
  first walk still customizes its own metric (about 2 s and 0.9 GiB). On
  Małopolskie with a cold cache the first drive reads 0.8 MiB in 12 to
  14 ms. The nightly workflow runs a cold-open and first-request probe.
- **Changed: conditional restrictions in local time** (#139, FEAT-W0).
  Packages store a time zone as a POSIX TZ rule (format-3 parameter 8,
  must understand). `wayfarer compile --time-zone` takes an IANA zone or a
  POSIX rule and defaults from `--country` when all of the country's zones
  follow one rule (tzdata 2026e, `scripts/time_zones.py`). `departureAtMs`
  now drives conditional restrictions for routes, matrices, isochrones and
  nearest (`conditionalRestrictionEvalAtMs` still wins when set), evaluated
  at the package's local time. The engine no longer reads the clock: without
  a time no conditional restriction applies, and an overlay with a time
  window is refused as an invalid request. Public and school holidays and
  sun times are unsupported: a term that needs one never holds.
- **Added: reverse isochrones and area reachability** (#139, FEAT-A3,
  FEAT-A8). `RouteIsochroneRequest` gains `direction` (`forward` by
  default; `reverse` measures travel to the origins, with turn costs,
  restrictions, SAR penalties and destination-only pockets; CLI
  `--reverse`). `RoutingEngine::area_isochrone` seeds the expansion from
  every road with a stretch inside a polygon, forward or in reverse (C ABI
  `wayfarer_area_isochrone` and `wayfarer_area_isochrone_with_cancel`,
  `schema/area-isochrone-request.json` and `area-isochrone-result.json`,
  CLI `--area`). Time-ordered isochrones let a label tied on time and no
  dearer replace a slot's label, so cost contours from many origins no
  longer depend on queue order.
- **Added: trip optimisation** (#139, FEAT-A5).
  `RoutingEngine::optimize_trip` returns the order to visit 2 to 12 stops
  (`MAX_TRIP_STOPS`) that minimises route cost, travel time or distance over
  the matrix between them, exact (Held-Karp) and deterministic (ties go to
  the lexicographically smallest order). The start is the first stop or
  any; the end the last stop, any, or back at the start.
  `OptimizeTripRequest::route_request` builds the route through the order.
  C ABI `wayfarer_optimize_trip`, schemas, CLI `wayfarer trip`.
- **Changed: straight access legs don't cross motorways** (#139,
  FEAT-X2a). With costed off-network access legs, a candidate whose
  straight stretch crosses a motorway, a motorway link or a trunk motorroad
  at ground level is dropped and reported as `access_crosses_barrier`.
  Bridges and tunnels are not barriers, and a candidate's own road never
  blocks it. Requests with a pricer (portals) and requests without
  `offNetwork` are unchanged.
- **Added: optional attribute groups and road elevation** (#139).
  `wayfarer compile --attributes bicycle,truck,road-flags,lane-connectivity`
  (or `all`; `CompileRequest::attribute_groups`) stores bicycle networks,
  cycle lanes, dismount, truck length, HGV and hazmat tags, HOV, indoor and
  cash-only tolls, and connectivity relations in leg attributes revision 2
  (package parameter 12 lists the groups). `--attributes elevation
  --terrain region.wtr` samples heights along every stored shape and writes
  climb, descent and grade codes per shared info into the optional section
  512 (`SegmentElevation`). Off by default: a build without groups is 0.7's
  package apart from its metadata. On Małopolskie every group adds 0.27 %.
  The road graph snapshot version is 2.
- **Added (experimental): continent bundles** (#139, #142, #144, #145).
  `wayfarer partition` cuts a package or an OSM extract into containers of
  at most `--container-edges` edges (default 2 M) along its nested
  dissection, as a frozen container map; `wayfarer split` writes each
  container's input (footprint plus halo); `wayfarer compile --container`
  compiles one container with stubs and portal edges (format-3 region
  sections 257 to 262), and `wayfarer compile-bundle` splits, compiles the
  containers side by side within a memory budget and writes the manifest
  (`wayfarer bundle`, `match-portals` and `virtual-seam` are the pieces).
  The partition and split hold an extract compactly and read node locations
  in sequence, so Europe builds on a 4-core runner held to 8 GB in about
  2 h 15 min: 297 containers, 449 M edges, every portal matched.
  `wayfarer_compiler::memory` reads the machine's memory or a cgroup v2
  limit. An isolated road piece joins the container with the most nodes in
  the cell nearest it, not the one with the nearest bounding box (Europe's
  packages 64.3 to 53.0 GB), and each container's compile is admitted by a
  prediction from its input's bytes (256 MiB plus 28 bytes per byte;
  `inputBytes` in the report). Routing across a bundle is a Rust prototype
  behind the engine's `experimental-regions` feature
  (`wayfarer::regions::Bundle`), not in the C ABI.
- **Changed: long segments in the request grid** (#143). A segment whose
  box spans several 0.02° detail cells both ways (sea ferries, long rural
  straights) is listed only in the grid cells within the detail cells it
  crosses, and lookups select exactly the same edges. City packages
  (Monaco, Kraków, Małopolskie) are the same bytes; packages with ferries
  shrink (Europe's bundle 64.3 to 61.7 GB, worst container 236 to 137 bytes
  an edge). Old and new packages open in old and new engines.
- **Fixed: the road-crossing repair under long segments** (#142). A
  segment over 4,096 grid cells stays out of the repair grid and is tested
  against the cells along it: Monaco with a synthetic ferry to 35° N 5° W
  compiles in 1.5 s and 0.47 GB instead of 11.7 s and 1.64 GB, to the same
  package.
- **Fixed: build outputs under cancels, concurrent builds and aliased
  paths** (#146). A cancelled or failed `compile-bundle` leaves the bundle
  already there whole (containers compile into a `.staging-*` directory and
  move into place once all are done). Every writer has its own temp file
  (`<output>.<process>-<n>.tmp`, `<path>.<process>-<n>.partial`), a
  compile reports the package it wrote itself, and an output that is the
  input through `..`, a symbolic link or a hard link is refused.
  `RoutingEngine::package()` returns `&RoutingPackage`, so a callback of
  `RoutingService::execute` can't keep a package mapped after `invalidate`.
- **Added: route edges name their OSM way** (#133).
  `RouteEdgeAttribution::osm_way_id` (`osmWayId` on route and map-match
  edges), absent where the compiler joined ways into one edge.
- **Added: iOS and Android builds of the C library** (#139). CI builds
  `wayfarer-ffi` for iPhone, the iOS simulator and Android's three ABIs on
  every pull request. Releases attach an XCFramework (iOS, simulator,
  macOS), a universal macOS archive, an AAR with Prefab metadata and a
  `SHA256SUMS.txt`; the nightly workflow routes on Monaco with them in an
  iOS simulator (through a SwiftPM binary target) and an Android emulator.
- **Internal** (#134 to #138, #140, #141): `wayfarer-costing`, the
  reference oracle, trips, the map matcher and the package tests split into
  modules; the last redundant lint allows and the `wayfarer::spatial` and
  `wayfarer::package::request` shims removed (crate-private);
  `wayfarer-terrain` no longer depends on `flate2` or `thiserror`.
- **Tests and tooling:** the nightly `leg_attrs` fuzz target, which failed
  every night since leg attributes revision 2, accepts the one prefix of a
  revision-2 record that is a whole format-2 record (revision 1's fields);
  the codec was right. `examples/open_memory`, `examples/grid_parity`.

- **Added: hazard scenarios.** `RoutingEngine::compare_scenario` (C ABI
  `wayfarer_scenario`, CLI `wayfarer scenario`) runs a matrix, a nearest
  places-to-facilities query or an isochrone without and with a scenario's
  overlays and reports what changed: per matrix cell or place a status
  (`unchanged`, `slower`, `faster`, `cut_off`, `reconnected`,
  `unreachable`; `minChangeS`, default 1 s, is the threshold), the time,
  distance and cost before and after and their deltas, and a summary
  (counts, total and worst extra time); per isochrone contour the roads lost
  and gained, the area before, after, lost and gained (m², drawn on one
  grid) with their polygons, and whether each of the `pointsOfInterest` was
  cut off. `onlyChanged` keeps the changed cells. The before and after
  results are exactly what the base request returns without and with the
  overlays.
- **Added: criticality scans.** `RoutingEngine::scan_criticality` (C ABI
  `wayfarer_criticality`, CLI `wayfarer criticality`) closes candidate roads
  one at a time (listed edges, both directions by default; OSM ways;
  geometry; or every bridge, tunnel or ford in a box, one candidate per
  way) and ranks them by the trips each cuts off (`rankBy`: `cut_off`,
  `total_extra_time`, `worst_extra_time`) over a matrix or a nearest
  places-to-facilities set, under standing overlays. Candidates run in
  parallel; only the trips whose baseline path uses a candidate's edges are
  recomputed (`skipUnaffectedPairs`, on by default: on Monaco's 229 bridges
  and tunnels, 157 cells recomputed instead of 11,221 and the same
  ranking). `maxCandidates` (default 1,000, at most
  `limits::MAX_CRITICALITY_CANDIDATES` = 10,000), `timeBudgetMs` and a
  cancel token stop a scan with the candidates evaluated so far
  (`complete: false`, `stopped`, `unevaluatedCandidateIndexes`).
- **Added: hazard workflows with overlay sets.** `wayfarer-service`'s
  `compare_scenario` and `scan_criticality` take `overlaySets` beside the
  engine's request (at most 16), bound to the package by dataset hash, so a
  flood extent or a set of closed bridges can be shared as one file and
  give everyone the same answer. Schemas: `schema/scenario-request.json`,
  `scenario-result.json`, `criticality-request.json`,
  `criticality-result.json`. Guide: `docs/hazard-scenarios.md`.

- **Added: hazard scenarios and criticality scans in the Python package.**
  `Engine.scenario` and `Engine.criticality` take the scenario and
  criticality requests (with `overlaySets`) as dicts or JSON, with keyword
  forms (`scenario_nearest_points`, `scenario_matrix_points`,
  `scenario_isochrone_point`, `criticality_points`). `wayfarer.geo` adds
  `scenario_nearest`, `scenario_matrix`, `scenario_isochrones` and
  `critical_roads` on GeoDataFrames, and `to_overlays`, which reads a layer
  of polygons, lines or points as the CLI's `--closures` does. A scan that
  its time budget, `timeout` or `cancel` stops returns the candidates
  evaluated so far, as in the C ABI.
- **Fixed: hazard requests report unknown keys.** `ScenarioWorkflowRequest`
  and `CriticalityWorkflowRequest` gain `from_wire` (as
  `RouteWorkflowRequest` has): the engine request's keys beside
  `overlaySets` are checked, so a misspelt key in a scenario or criticality
  request now draws an `unknown_key` warning in the C ABI, the CLI and the
  Python package instead of being dropped silently.
- **Added: the rest of the engine in the Python package.** Network export
  (`Engine.export_network`, keyword form `network_layers`, and
  `wayfarer.geo.network`, which returns a GeoDataFrame per layer: edges,
  components, unreachable, restrictions; in memory, or streamed to GeoJSON,
  GeoJSON sequence or CSV files). Travel-time rasters
  (`Engine.travel_time_raster`, `raster_points`,
  `wayfarer.geo.travel_time_raster`): a GeoTIFF, or the cells in memory with
  `wayfarer.raster_array` (NumPy, `(bands, height, width)`) and
  `raster_transform`; `terrain=` prices the off-road leg over a terrain
  file, as `wayfarer raster --terrain` does. `wayfarer.compile_terrain`
  compiles a terrain file from DEM and land-cover tiles and an OSM extract
  (progress, timeout, cancel). Time of day: every keyword form and the geo
  helpers `isochrones`, `matrix`, `nearest` and `routes` take `depart_at`
  (an instant, or a naive datetime or ISO text read as local time in the
  package's zone: `Engine.departure_ms`) and `traffic_speeds` (a document,
  or a JSON or CSV file: `wayfarer.read_traffic_speeds`,
  `parse_traffic_speeds`); `wayfarer.geo.to_traffic_speeds` builds a
  document from a layer of speed zones. `Engine.bind_traffic_speeds` reports
  what each rule selected, and an engine keeps the last documents it bound,
  so a batch binds its document once instead of once per request. Walking
  pace: `wayfarer.default_pace_model` and `wayfarer.calibrate_pace` (GPX
  files or point lists, as `wayfarer pace calibrate`), for the new
  `sar_reach_point` keyword form. Also `area_isochrone_points`.

- **Added: time-of-day traffic speeds.** A traffic speeds document
  (`wayfarer::traffic`, JSON or CSV, `schema/traffic-speeds.json`) is a list
  of rules that select edges by road class, OSM `highway` value, an area or
  line (projected as overlays are), package edge ids or OSM way ids (with a
  direction), and give them a speed in km/h or a factor of the profile's own
  speed, optionally in weekly time bands (`Mo-Fr 07:00-09:30`, past midnight
  allowed) in the package's local time. Route, matrix, nearest, trip and
  isochrone requests (area isochrones too) take it as `trafficSpeeds` (Rust:
  `traffic_speeds` and `with_traffic_speeds`), evaluated once at the
  request's `departureAtMs`; a banded document without a time is refused.
  `RoutingEngine::bind_traffic_speeds` resolves a document on a package once
  for reuse across a study and reports unresolved selectors. The speeds
  become the request's speed overrides, so faster-than-stored speeds are
  costed exactly with discount gates, as discount overlays are.
  `RoutingEngine::utc_ms_from_local_ms` (and
  `PosixTimeZone::utc_ms_from_local_ms`) converts a local wall-clock time to
  UTC. The CLI's route, matrix, nearest, trip and isochrone commands take
  `--speeds FILE` and `--depart-at TIME` (ISO 8601, local in the package's
  zone or with an offset). See `docs/time-of-day.md`. Requests without the
  field route as before; results are unchanged.

- **Added: travel-time rasters (GeoTIFF).** `wayfarer raster` and
  `RoutingEngine::travel_time_raster` write the time to or from the
  nearest facility (`--from`, `--points`, `--reverse`) for every cell of a
  grid on the global arc-second lattice (EPSG:4326). A cell's time is the
  network time from one multi-origin fastest-time expansion, plus a walked
  off-road leg to the road point that minimises the total. That leg is a
  straight line at the pace model's flat speed times the access leg's
  walking factor (2) by default, or is priced over a terrain file's
  surface with `--terrain` (feature `terrain`). The summary names the model
  used. Optional bands: distance to the nearest road (m) and the nearest
  facility's id (UInt32 alone). Rows are computed in parallel and streamed
  to a pure-Rust GeoTIFF writer (strips, Deflate, GDAL_NODATA,
  GDAL_METADATA, EPSG:4326 GeoKeys), and output is byte-identical across
  runs and thread counts. There is a cancel token, a 100-million-cell
  limit, `--closures`, and `--request FILE` with schemas
  `travel-time-raster-request` and `travel-time-raster-summary`. See
  `docs/travel-time-rasters.md`. `rstar` is no longer optional in the
  engine, and `flate2` is a new dependency.

- **Added: GIS files in and out of the query commands.** `route`, `matrix`,
  `nearest`, `trip`, `isochrone`, `snap` and `match` read point layers
  (`--sources`, `--targets`, `--stops`, `--origins`, `--areas`, `--points`)
  and GPS tracks (`match --track`) from GeoJSON, CSV (latitude and longitude
  columns or WKT) and GPX, naming results by the layer's ids (`--id-field`).
  `--format geojson|csv` (or `--geojson`) and `-o FILE` write the result as a
  GIS layer: matrices as a long table (`sourceId`, `targetId`, `status`,
  `distanceM`, `durationS`, `cost`), nearest hits, trip stops and legs,
  isochrone polygons, snapped points and matched tracks, with straight,
  path or no lines between points (`--lines`). `--closures FILE` turns a
  layer's points, lines and polygons into `no_go` overlays (or another
  `--closure-policy`, with per-feature overrides) on every query but `snap`
  and `match`. `nearest --sources` answers for every source, `isochrone
  --origins` draws one isochrone for all the origins or, with `--each`, one
  for each, and `isochrone --areas` one per polygon. No GDAL: `ogr2ogr`
  converts other formats. Without the new flags every command prints what it
  printed before.

- **Added: network export and data-quality layers.** `wayfarer export
  routing.mrt -o network.geojson` writes every package edge as a line with
  what the router sees on it: road class, length, names, OSM way and node
  ids, flags, surface, posted and inferred speed, climb and grades on
  packages with elevation, and per profile its access, one-way, speed,
  travel time and cost (the router's own column values), keyed by the
  `edgeId` routes and overlays use. `--layer components,unreachable,
  restrictions` (or `all`) adds each profile's strongly connected islands,
  the edges it can enter but not leave (or leave but not enter), and the
  turn, via-way and conditional restrictions with their issues (an edge the
  profile can't use, a junction left without a way on, a conditional tag
  that can't be read or never holds). Output is GeoJSON, an RFC 8142 GeoJSON
  text sequence, newline-delimited GeoJSON or CSV with WKT (`--format`, or
  `-o`'s extension), optionally inside `--bbox`, streamed a feature at a
  time: Małopolskie's 2.6 M edges export in 9 to 15 s with about 24 MiB of
  heap. The engine exposes the same layers (`wayfarer::network`:
  `RoutingEngine::network_edges`, `network_connectivity`,
  `network_restrictions`, `write_network`, `export_network_to_path`), and
  the C ABI gains `wayfarer_export_network` (ABI version 1, additive), with
  `schema/network-export-request.json` and `network-export-result.json`.
  See `docs/network-export.md`. Packages are unchanged.
- **Added (Rust):** `wayfarer_package::components::strongly_connected_components`
  (the compiler's reach saturation now uses it; same bytes),
  `RequestView::edges_in_envelope`, `request::segment_meets_box`,
  `LegClassCache::len`/`clear`, and in `wayfarer_costing`
  `condition_can_hold`, `conditional_key_binds_profile` and accessors on
  `ParsedConditionalRestriction`.

- **Added (experimental): `wayfarer-server`, an optional HTTP server**
  (EXP-4). A separate crate and binary nothing else depends on: the engine,
  the `wayfarer` binary and the C library are unchanged. `wayfarer-server
  --package routing.mrt [--package name=other.mrt] [--bind 127.0.0.1:5000]
  [--threads N] [--max-body-bytes N] [--timeout-ms N] [--cors-origin ORIGIN]`
  serves Wayfarer's own JSON API (`POST /v1/route`, `/v1/matrix`,
  `/v1/nearest`, `/v1/trip`, `/v1/isochrone`, `/v1/match`, `/v1/snap` with
  the request JSON `--request` and the C ABI take, the same result JSON, and
  the C ABI's error object; `GET /v1/info`, `GET /health`) and a subset of
  OSRM's v1 HTTP API (`route` with alternatives, steps mapped from the
  structured guidance, `polyline`/`polyline6`/`geojson` geometries,
  overviews and annotations; `table`; `nearest`; `trip`; `match`), with
  OSRM's response shapes and error codes, so the QGIS OSRM plugin and
  Leaflet Routing Machine can use an offline package. Each request runs on a
  worker pool with a cancel token carrying the timeout; it listens on
  localhost by default. `docs/server.md` lists every OSRM parameter and what
  happens to it. Experimental: outside the 1.0 contract, not published to
  crates.io, not in the release archives yet, and it does not answer open
  question 7.

- **Added: a Python package** (`wayfarer-python/`, `pip install
  wayfarer-routing`, imported as `wayfarer`): a PyO3 extension over the
  engine, the compiler and SAR planning, with abi3 wheels for CPython 3.10
  and later. `wayfarer.compile` compiles an extract in the calling process
  (the same bytes as `wayfarer compile`), and `wayfarer.Engine` answers
  route, matrix, nearest, trip, isochrone, area isochrone, map matching,
  snap, project and SAR requests: the C library's JSON shapes as dicts, plus
  keyword forms (`route_points`, `matrix_points`, ...) and `pairwise`.
  Searches release the GIL, so one engine serves many threads; requests take
  a timeout and a `CancelToken`, and Ctrl-C stops them. Errors raise a
  `WayfarerError` subclass per C status, carrying the error code and object.
  `wayfarer.geo` (extra `geo`) runs isochrones, long-format matrices,
  nearest facilities, routes and map matching on GeoDataFrames, reprojecting
  to EPSG:4326; `wayfarer.duckdb` (extra `duckdb`) registers
  `wayfarer_duration`, `wayfarer_distance` and `wayfarer_route_geojson` SQL
  functions and writes matrices between two queries into a table.
  `wayfarer.types` has every request and result as a `TypedDict`, generated
  from `schema/`. A Cargo workspace of its own, built and tested by the new
  `python.yml` workflow; `wayfarer-python-v*` tags build wheels for Linux,
  macOS and Windows and publish them through PyPI trusted publishing.

- **Added: a WebAssembly build for offline web maps (`wayfarer-wasm`,
  EXP-3).** The engine builds for `wasm32-unknown-unknown`, and the new
  `wayfarer-wasm` crate (wasm-bindgen) opens a package from its bytes in a
  browser or Node (`Engine.fromBytes`) and answers `route`, `matrix`,
  `nearest`, `trip`, `isochrone`, `areaIsochrone`, `snap`, `match` and
  `project` with the C ABI's JSON as JavaScript objects; failures throw a
  `WayfarerError` carrying the engine's error code. TypeScript types are
  generated from `schema/` (FFI-10). `wayfarer-wasm/examples/maplibre/` is a
  static MapLibre page that routes and draws isochrones from a package
  picked from disk. The module is 2.84 MB, 1.00 MB gzipped.
  `scripts/wasm.sh` and CI's new `wasm` job test every call under Node on
  the Monaco package against the native CLI's answers. Native builds,
  packages and results are unchanged.
- **Added: opening a package from a source (`RoutingPackage::open_source`).**
  `PackageSource` is a file path or `PackageBytes`, an 8-byte-aligned buffer
  a host fills in place (one copy from a JavaScript array or a reader);
  bytes open with every check. `RoutingPackage::from_bytes` is unchanged.
- **Added: the engine's clock (`wayfarer::clock`, EXP-3a).** Every time the
  engine reads (durations in diagnostics and stats, cancellation deadlines,
  a navigation sample's age) goes through it. Natively it is
  `std::time::Instant` and `SystemTime` as before; on
  `wasm32-unknown-unknown`, where those panic, it is a clock the host
  installs (`install_host_clock`), and without one durations are zero and
  timeouts never pass.

- **Docs: Wayfarer for GIS work** (`docs/gis.md`): what Wayfarer does in a
  GIS workflow, which way in to use (CLI layers, Python, QGIS, HTTP,
  WebAssembly), a first catchment study, and the limits to know before a
  study (transit, time of day, large matrices, formats, extent).

- **Added: guidance in eleven languages.** `RouteOptions::language`
  (`with_language` in Rust, `options.language` in JSON; `wayfarer route
  --language`) takes a language tag (`"pl"`, `"pl-PL"`) and writes the
  maneuvers' text in that language: English, Czech, Dutch, French, German, Italian, Polish,
  Portuguese, Russian, Spanish or Ukrainian. Absent or a language the
  engine lacks, guidance is English, the same text as before. Instruction
  keys, parameters and every other field are the same in every language.
  Each language is one JSON file in `wayfarer/locales/` (templates with
  placeholders), so a language is added or corrected without code
  (`docs/guidance-languages.md`). `wayfarer::guidance_languages()` and the
  C ABI's `wayfarer_versions` (`guidanceLanguages`) list them.

- **Added: a QGIS plugin** (`wayfarer-qgis/`, experimental). Processing
  algorithms that run offline on one routing package: compile a package from
  an `.osm.pbf`, package information, routes through points, shortest paths
  between layers, best order to visit stops, OD matrix, nearest facilities,
  service areas from points or polygons, map matching, snapping, hazard
  impact on access (nearest facility and coverage with and without a hazard
  layer, through `wayfarer_scenario` when the library has it), critical
  roads (a criticality scan of bridges, tunnels, fords or a layer's
  features, with a library that has `wayfarer_criticality`), missing person
  reach and, with a library that has `wayfarer_export_network`, the road
  network and data-quality layers. A
  routing panel computes routes with
  turn-by-turn directions and service areas from clicks on the map. Any
  layer can be closures or other overlays. The plugin calls the C library
  through `ctypes`; release tags attach `wayfarer-qgis-<version>.zip` with the
  library (compiler and SAR build) for Linux x86-64 and ARM64, Windows x86-64
  and macOS on Apple silicon. CI runs its tests headless in QGIS 3.34.

- **Added (QGIS): compile a routing package from edited road layers.**
  *Compile routing package from road layers* builds a package from line
  layers someone edited in QGIS (an `.osm.pbf` opened in QGIS and saved to a
  GeoPackage, a QuickOSM layer, or a layer of one's own with a `highway`
  field), not only from an extract as downloaded. Every field is an OSM tag
  and GDAL's `other_tags` is read too; lines that share a vertex meet there,
  ends of newly drawn lines within a set distance of a road are joined to it
  (never across a bridge, tunnel or layer), barrier and signal points carry
  their tags onto road vertices, and turn restrictions and road routes come
  from the original extract, following the roads by their `osm_id`. The
  plugin writes the `.osm.pbf` itself and compiles it as before: no new
  compiler or C ABI fields. Monaco rebuilt from its own GDAL layers routes
  the same as the extract. The plugin menu and a *Build…* button in the
  routing panel open both compile tools, filled from the selected layers.

- **Added (QGIS): traffic speeds and vehicle options.** Every routing tool
  but critical roads takes traffic speeds in its advanced options, from a
  `.csv` or `.json` file (read as `wayfarer --speeds` reads it) or from a
  layer or table whose fields are the same columns and whose geometry is the
  area or road a rule covers; rules in time bands apply at the departure
  time, and a tool refuses them without one. The tools also take a vehicle
  top speed, a truck's height, width, length, weight, axle load, dangerous
  goods and ADR tunnel code, and a bicycle's type, cruising speed and
  willingness to ride with cars. The routing panel gains *Traffic speeds*
  and *Depart at*. Hazard impact compares places through two matrix runs
  when traffic speeds are given, since the engine's nearest scenario takes
  none.

- **Added: travel-time rasters from C and QGIS.** `wayfarer_travel_time_raster`
  (C ABI version 1, additive) writes the raster of a
  `TravelTimeRasterRequest` to the GeoTIFF at its `path` (`compress`,
  Deflate, default true), beside and renamed into place, and returns the
  summary with `output` and `bytes`. The QGIS plugin's *Travel-time raster
  to the nearest facility* uses it: minutes to or from the nearest facility
  in every cell, with optional nearest-facility and road-distance bands,
  loaded as a raster layer.

- **Added: bicycle and truck profiles.** `MobilityProfile::Bicycle` and
  `MobilityProfile::Truck` route on format-3 packages compiled with the
  `bicycle` or `truck` attribute group (`--attributes bicycle,truck` or
  `all`), which gives them a profile slot (codes 6 and 7). Packages compiled
  without those groups are the same bytes as before, and refuse the two
  profiles with `ImpossibleMobilityProfile`, whose message names the group.
  Bicycle access follows the OSM bicycle mode, with `bicycle=dismount` ways
  walked at pushing speed; truck access follows the HGV mode and the `hgv`
  tag. Their costs are derived per request from the new `costing.bicycle`
  options (`bicycleType`: road, hybrid, city or mountain; `cyclingSpeedKph`;
  `useRoads`) and `costing.truck` options (`heightM`, `widthM`, `lengthM`,
  `weightT`, `axleLoadT`, `hazmat`, `adrTunnelCode`): a truck is kept off
  roads whose `maxheight`, `maxwidth`, `maxlength`, `maxweight`,
  `maxaxleload` or hazmat restrictions it exceeds. Bicycle costs weigh road
  class, cycle lanes and tracks, cycle routes and surface; truck costs
  weigh road class, the HGV network and HGV speed limits.
- **Added: grades for bicycles and trucks.** On a package with the
  `elevation` group, bicycle and truck times follow each edge's climb and
  descent (section 512): a physics model of rider power (by bicycle type)
  or of truck weight and the new `costing.truck.powerKw`, evaluated per
  request for the 16 grade codes with arithmetic and square roots only.
  `costing.bicycle.useHills` (0 to 1, default 0.5, as Valhalla's) prices
  climbs beyond their time, and `costing.bicycle.maxGradePct` and
  `costing.truck.maxGradePct` close steeper edges (uphill for a bicycle,
  either way for a truck). The hill options are refused with
  `InvalidRequest` on a package without elevation. Routes and routed legs
  gain `elevation` (`ascentM`, `descentM`) on packages with elevation. A
  package with elevation can't store a bicycle or truck column.
- **Added: matrix cut-offs.** Matrix requests take `maxDurationS` and
  `maxDistanceM` (Rust: `with_max_duration_s`, `with_max_distance_m`; the
  C ABI and `wayfarer matrix --request` take them as JSON). A cell within
  the limit is the cell the matrix gives without it; every other cell is
  `unreachable` with the failure reason `beyond_limit`
  (`RouteMatrixCell::BEYOND_LIMIT`, `RouteMatrixCell::beyond_limit`), which
  also covers a pair with no path at all, since a search that stops at the
  limit cannot tell the two apart. Cells across components (`disconnected`)
  and unsnapped points are reported as before. Searches stop once nothing
  within the limit is left, so catchment matrices cost a fraction of the
  full one. On Małopolskie (4 threads, random points over the region),
  2,000 x 300 walks within 30 minutes take 4.6 s of CPU and 1,000 x 1,000
  drives within 10 km 28.5 s, against about 1,800 s and 1,500 s for the
  full matrices. A negative or NaN limit is `InvalidRequest`
  (`matrix cut-off`).
- **Added: streamed matrices.** `RoutingEngine::matrix_for_each` hands each
  cell to a callback as soon as its block of sources (about 1,000,000
  cells) is searched, in the order `matrix` returns them, and returns a
  `RouteMatrixSummary` (the counters, and the request error, if any):
  memory stays that of one block, so a GIS study can write a 5,000 x 5,000
  matrix as it goes. Streamed requests are checked by
  `RouteMatrixRequest::validate_streamed`, up to the new
  `limits::MAX_STREAMED_MATRIX_CELLS` (25,000,000). A cell does not depend
  on the other points, so blocks give the cells one search would;
  `matrix` searches its cells in one block, as before.
- **Changed: larger matrices.** `limits::MAX_MATRIX_CELLS` is 1,000,000
  (was 250,000): 1,000 x 1,000 or 2,000 x 500 in one result, about 120
  bytes a cell in memory before edge ids. Larger requests still fail with
  `request_too_large` and no cells.
- **Faster, leaner matrices.** A row's bookkeeping per target is constant
  instead of growing with the targets, durations are computed only for the
  labels on found paths, and the retry passes (destination-only pockets,
  relaxed access) choose rows or pairwise cells by their own number of
  targets per row. Without `includeEdgeIds`, a pairwise cell keeps only the
  destination-only pocket edges of its path (all the pocket check reads)
  instead of the whole path, so memory no longer grows with the cells
  searched: 2,000 x 75 drives peak at 571 MB instead of 1.6 GB. With a cut-off, a cell whose ends lie farther
  apart than any path within it could cover is not searched. Vehicles search rows from 1,500 targets (pairwise at
  any size before); with a cut-off, from 300 targets (vehicles) and 16
  (walking). Results are byte-identical to 0.7 on the measured Małopolskie
  matrices. A 1,000 x 1,000 walk takes 989 s of CPU instead of about
  1,460 s; vehicle matrices below 1,500 targets cost what they did.
  `benchmarks/matrix/matrix.sh` and
  `examples/matrix_scale` time them (not part of the checks).
- **Faster routes across a bundle** (`experimental-regions`). The portal
  overlay no longer sweeps every container on every route: it runs from
  both ends until they meet, then only over an ellipse around the route
  (1.25 times the overlay's cost), capping the other states' bounds so the
  potentials stay admissible and consistent. The forward overlay reads a
  transposed copy of the portal bounds, and its labels are flat and pooled.
  On Poland as 246 containers (1,000 routes) the overlay takes 16.5 ms a
  route instead of 45.9 (3.6 instead of 37.9 on the shortest quarter of
  drives) and a route 132 ms instead of 166; every route still equals the
  single package's, and the searches settle the same edges.
- **Bounded memory for routes across a bundle, and trusted bundle opens**
  (`experimental-regions`). A bundle's pooled route state kept, for every
  container a route had reached, a dense CCH potential scratch pair (4
  bytes per node each) and the search's label pages, and never freed them:
  on Europe as 297 containers memory grew to 3.4 GiB over 600 routes and
  kept rising. The scratch is now paged, and after each route the state
  frees the containers used least recently until it holds at most
  `Bundle::kept_state_bytes` (64 MiB by default,
  `Bundle::set_kept_state_bytes`); `Bundle::memory` reports what is held.
  With the binaries' allocator (mimalloc) the same 600 routes end at 0.40
  GiB instead of 3.8, flat after the first hundred, and routes take 253 ms
  at the median instead of 276; every route is the same. `Bundle::verify`
  checks every package once and gives trust tokens, and
  `Bundle::open_with(manifest, &BundleValidation::Trusted(tokens))` opens
  each package with the trusted checks (O(cells)) instead of reading most
  of each file: Europe opens in 4 to 10 s, reading 6.2 GB, instead of 66
  to 130 s and 41.5 GB cold. Packages open side by side.
  `BundleRegionSummary::validation` says which checks ran.
  `Bundle::snap_in` snaps in the given containers only.
- **The bundle overlay guided by landmarks** (`experimental-regions`).
  Past the meeting of its two searches, the portal overlay's reversed side
  had only the forward key as its heuristic, so long routes still settled
  most of the bundle: on Europe about 90,000 of the two sides' 143,000
  states, 129 ms of a 271 ms route. Per column the bundle now chooses 16 landmark states on first use
  and measures the overlay's distances from and to each (1.1 to 1.3 s and
  18 MB for Europe's car column; `Bundle::prepare_overlay` does it ahead of
  the first route, `BundleMemory::landmark_bytes` reports it). Their
  triangle-inequality bounds guide both overlay searches as A*s, and stand
  in for the overlay's bound past the radius, which drops from 1.25 to
  1.05 times the overlay's cost of the route. Every route is the same and
  every search settles the same edges, on Poland as 246 containers (1,000
  routes, car and on foot) and on Europe as 297 (336 car routes). On
  Europe the 18 named long routes take 54 ms in the overlay instead of 129
  and 160 ms a route instead of 271; 250 random pairs take 32 ms in the
  overlay at the median instead of 89, and 197 ms a route instead of 265.
  On Poland the overlay takes 5.9 ms a route instead of 14.3.
- **Fixed: bundles of more than 256 containers** (`experimental-regions`).
  `RegionEdge::region` is a `u16` instead of a `u8`, and `Bundle::new` takes
  up to 65,536 packages instead of refusing more than 256, so Europe's
  297-container bundle opens and routes.
- **Added: an edge-based (turn) CCH, opt-in.**
  `RoutingPackage::prepare_turn_potentials(&profiles)` builds a CCH over the
  package's directed edges with turns as arcs, in an order derived from the
  stored node order (no package format change), and returns
  `TurnPotentialStats`. Routes then bound their search with its per-edge
  potentials (turn costs and simple restrictions included) wherever the
  query allows, and vehicle matrices of 500 cells and more (no overlay,
  cut-off, stop, budget, edge ids or SAR penalty) are answered by bucket
  searches over it; a cell it can't stand for (a complex restriction on the
  path, an overridden edge, a shared edge, ...) goes to the per-cell search.
  Results equal the per-cell search's: on Małopolskie a 1,000 x 1,000 car
  matrix takes 9 s instead of 335 s (28 s of CPU instead of 1,314), every
  cell equal. Preparing takes about 3 s and 370 MiB per car profile (each
  foot metric about 350 MiB more), and about 580 MiB more at its peak.
  Without the call nothing changes. `examples/matrix_scale` takes
  `MATRIX_TURNS=1`.
- **Faster walking matrices with many origins and few targets.** A walking
  or cycling matrix with more origins than targets (and more origins than it
  would search pairwise, 64 on a package with potentials) searches backwards
  from each target once instead of forwards from every origin. Each path
  found backwards is summed again in forward order, so its cost, duration
  and distance are the forward row's to the bit; an origin whose path could
  depend on how a near tie is broken is searched forwards as before, towards
  those targets only. Results are byte-identical on the measured Małopolskie
  matrices (only `visitedEdgeCount` and `settledNodeCount` drop). On foot
  with 4 threads: 2,000 x 75 takes 28 s instead of 332 s (108 s of CPU
  instead of 1,312), 2,000 x 16 6 s instead of 114 s, and 2,000 x 300 102 s
  instead of 371 s. Peak memory grows by about 30 MB (190 MB at 2,000 x 16).
  Vehicle matrices, and matrices with a cut-off, a search budget, an overlay
  or destination-only pockets, search as before.
  `WAYFARER_MATRIX_MODE=columns` forces the backward search where it
  applies.
- **Faster continent splits: the split reuses the partition's work.**
  `wayfarer partition <input.osm.pbf> --keep-roads DIR` keeps the extract's
  road ways (with their tags and relations), road node ids and refs'
  locations in `DIR`, and `wayfarer split --roads DIR` (or `compile-bundle
  --roads DIR`) reads them instead of reading the ways and locating the road
  nodes again, which was most of the split's time. The inputs are byte for
  byte the same. Poland and Italy with five locate passes, as Europe takes
  under 8 GiB: the split in 22–24 s instead of 69–85 s, the partition
  unchanged. Europe under 8 GiB on one runner: the split in 17:40 instead
  of 91:54, all 297 inputs the same. `DIR` takes about 15 bytes per way ref
  (Europe about 15 GB).
- **Compiler API:** `PbfPartitionOptions` gains `keep_roads` and
  `BundleCompile` gains `roads`; `split::split_by_map_from_roads` is new
  (all three are new in 0.8, so this breaks nothing from 0.7).
- **Rust API (breaking):** `RouteMatrixRequest` gains `max_duration_s` and
  `max_distance_m` (struct literals need them; `::new` sets both to
  `None`).
- **Rust API (breaking):** `RouteOptions` gains `language`.
- **Rust API (breaking):** `MobilityProfile`, `ProfilePolicy` and
  `MobilityMode` gain variants and bits; `RouteCostingOptions` gains
  `bicycle` and `truck`; `EdgeCostInputs` gains `profile_attrs` and
  `elevation`; `GraphViewEdge` gains `elevation`; `LegResult` and
  `RouteResult` gain `elevation`; `ProfilePolicy::edge_duration_s` takes
  the request's `GradeSpeeds`.

- **Added: `apiVersion` and `warnings` on every JSON result** (API-0b,
  `docs/design/api-0-decisions.md` section 4). Every result of the C ABI,
  the `wayfarer` commands' JSON results (route, matrix, nearest, trip,
  isochrone, match, snap, scenario, criticality, export and raster, read
  from `--request` or flags), the Python package, the WebAssembly module,
  `wayfarer-server`'s own API and `RouteWorkflowRequest::from_wire` starts with `"apiVersion": 1` and `"warnings": [{code, path, message}]`.
  A request may send `apiVersion`; any value other than `1` fails with the
  new error code `unsupported_api_version` (status
  `WAYFARER_INVALID_ARGUMENT`), whose error object names the version the
  engine speaks. Requests are read as before, but now say what they
  sent that a later release refuses: `unknown_key` for a key the type
  doesn't know (a typo was silently ignored), `alias` for a snake_case
  spelling of a camelCase key, `deprecated` for a deprecated value
  (profile `default`). The `wayfarer` commands print the warnings to stderr
  too. The JSON schemas carry the envelope and mark deprecated values
  `"deprecated": true`; `wayfarer_versions` reports `apiVersion`.
- **Changed: search and rescue notes are `notes`.** The reach and team plan
  results (`ReachResult`, `TeamPlanResult`; `wayfarer_sar_reach`,
  `wayfarer_sar_plan_teams`, `wayfarer sar`) carried their notes on the
  answer (an origin that did not snap, person factors calibrated on foot
  only, a segment no team reaches, ...) as text under `warnings`, the key
  the result envelope now uses for the request's warnings. They are
  `notes` now (Rust: the `notes` field), and `warnings` is the envelope's
  list of `{code, path, message}` as on every other result. Hosts that
  read the text from `warnings` read `notes` instead.
- **Added: `wayfarer::wire`** (re-exported from `wayfarer_package::wire`):
  `API_VERSION`, `from_str` and `from_value` (a request and its warnings),
  `Reader` for requests read in parts, `stamped` for results, `Warning`,
  `WarningCode` and `WireError`.
- **Added: constructors and `with_*` setters for every request and options
  type** (`RouteRequest::new(locations, profile)`, `.with_options(..)`,
  `RouteOptions::default().with_blocked_edge_ids([42])`, `SnapRequest::new`,
  `RouteIsochroneContour::time_s(600.0)`, …), so that code builds requests
  without struct literals before `#[non_exhaustive]` lands (API-1a). The
  compiler's `CompileRequest` keeps its bare setters (`graph_id(..)`).
- **Added: `RouteError::code()`**, the one table of stable snake_case error
  codes the C ABI, matrix cells and the CLI report.
- **Deprecated:** `MobilityProfile::Default` (use `Wheeled`, which routes
  the same; `"default"` on the wire warns), the `ssvg_*` fields and `Ssvg*`
  variants of route diagnostics and guidance quality flags, and the costing
  constants `TURN_COST_SECONDS_PER_LEGACY_UNIT` and `U_TURN_LEGACY_COST`
  (now `TURN_COST_SECONDS_PER_METRE_EQUIVALENT` and
  `U_TURN_COST_METRE_EQUIVALENTS`). All of them still
  work; they are removed in API-1b, at least two releases and four weeks
  from now.
- **Changed: one release tag.** A release is tagged `v<version>` and the
  release workflow builds the `wayfarer` binaries and the C libraries for
  it in one GitHub release; the `wayfarer-v*` and `wayfarer-compiler-v*`
  tags stop at 0.7 (`RELEASING.md`). SwiftPM binary targets download from
  `releases/download/v<version>/`.

## 0.7.0 (2026-12-01)

Both lines. Package format 3 written (reads 2 and 3), costing model 1, C ABI
version 1 (unchanged). Packages are the same bytes as 0.6.0's, and routes,
matrices and isochrones without a pricer are unchanged. This release adds
terrain portals: routes that start or end on open ground, priced by a
least-cost search over an incident surface (FEAT-X11, plan W3,
`docs/design/portals.md`).

### Migrating from 0.6

- **Nothing to recompile.** The package format, the costing model and the C
  ABI are unchanged, and JSON requests and results only gain an optional
  `pricing` object on a leg's `offNetwork` stretches, present only when the
  stretch was priced by a terrain pricer.
- **Rust API (breaking),** from the pull requests' compatibility notes and
  the diff against 0.6.0. Struct literals need the new fields; `::new` and
  `Default` are unchanged.
  - `wayfarer`: `CandidateAccess` is no longer `Copy` and gains `priced`
    (#122). `RouteOffNetworkOptions` gains `pricer` (Rust only, not on the
    wire; #122). `RouteAccessStretch` gains `pricing` (#124).
  - `wayfarer-compiler`: `CompileRequest` gains the hidden
    `road_graph_snapshot` (test support, #128).
  - `wayfarer-terrain`, `wayfarer-package`, `wayfarer-costing`,
    `wayfarer-road-graph`, `wayfarer-service`, `wayfarer-sar`,
    `wayfarer-layer`, `wayfarer-terrain-compiler`, `wayfarer-line-network`
    and `wayfarer-ffi` have no breaking change.

### Changes

- **Added: terrain portals** (#122, #123, #124, #128; FEAT-X11). A new
  optional `terrain` feature on `wayfarer` adds `wayfarer::portals`, whose
  `TerrainPricer` prices an endpoint on open ground by one bounded search
  over an incident surface (30 minutes for walkers, 10 for vehicles) and
  keeps, for each candidate edge, the legal portal with the least access
  time plus switch cost (10 s on foot, 45 s by vehicle) plus the rest of the
  edge. No exit from motorways, motorroads, bridges, tunnels, ferries or
  layers other than 0, across a barrier line or team block, on steep or
  risky posts; vehicles leave only tracks, unpaved and minor roads. An
  endpoint within 25 m of a usable road, off the surface, or on a profile
  without a surface profile keeps 0.6's straight-line access (`force`
  overrides the 25 m rule for SAR). Routes, matrices, isochrones,
  alternatives and trips stay exact over the candidate set.
- **Added: priced access** (#122). The `AccessPricer` trait, set through
  `RouteOffNetworkOptions::pricer` (`AccessPricerHandle`), prices an
  off-network endpoint's candidates in place of the straight-line formula;
  `AccessRole` says whether the point is an origin or a destination, and
  `PricedAccess` carries the cost, duration, distance and drawn path. With
  a pricer and no `maxCandidates`, an endpoint keeps every candidate the
  pricer returns, up to 64 (`ACCESS_PRICED_DEFAULT_CANDIDATES`, #128);
  without one the default stays 16.
- **Added: stretch pricing in route results** (#124). A terrain-priced
  stretch reports `pricing`: its `source`, the surface's `surfaceHash`, the
  path's `confidence` (certainty, layer and team shares, closure risk,
  `atEdge`) and `truncated` when candidates were cut
  (`RouteAccessPricing`, `RouteAccessConfidence`,
  `RouteAccessTruncation`).
- **Added: terrain fields** (#122). `Search::run_field` runs a bounded
  search from or towards a cell (`Toward`), and `path_to` reads a walking
  path from it; `Incident::grid` is public.
- **Fixed: terrain fusion could loop until memory ran out** (#128) on a
  segment that ends exactly on a cell edge going down or left.
- **Tests and tooling:** `examples/portal_parity` checks portals against the
  reference oracle on a real terrain surface (on the E14 Tatra surface with
  the Małopolskie extract: no route, matrix or total mismatches); the parity
  harnesses build their oracle packages in format 2 (#128); the nightly
  `route_parity` fuzz target expects format 3 (#126).

## 0.6.0 (2026-11-27)

Both lines. **Package format 3** written (reads 2 and 3), costing model 1, C
ABI version 1 (additive). There was no 0.5.0: everything on `main` since
0.4.0 ships here, with search and rescue planning and the first off-road
terrain crates.

### Migrating from 0.4

- **Recompiled packages are format 3, which 0.4 engines don't open** (#110).
  0.6 opens 0.4's format-2 packages and routes on them as before, so there is
  no need to recompile at once. To keep a package that older engines read,
  compile format 2 on request: `CompileRequest::package_format`
  (`PackageFormat::V2`) or `wayfarer compile --package-format 2`; it is the
  same bytes as before. Format-3 drafts that development builds wrote before
  0.6 are refused as outdated: recompile them.
- **A recompile changes ids and hashes.** A format-3 package numbers nodes by
  CCH rank (#101), so edge and node ids differ from format 2, and its dataset
  hash is an identity hash over the header and the identity sections (#82):
  routes and costs are the same under the new ids. Rebind overlay sets bound
  by edge id or dataset hash, or they fall back to their geometry. Format 3
  also stores every node's OSM id (#96). Info, verify and compile results
  gain `contentHash` beside `datasetHash` (C ABI, CLI and host protocol).
- **Walking routes change after a recompile** (#97, P0a and P0d): `on_foot`
  takes foot access only, so cycleways and `foot=no` ways close to walkers
  (`legged` keeps them), and bus or HGV access alone no longer opens a way
  to cars. Emergency vehicles keep busways through a new mode bit
  (`MobilityMode::EMERGENCY`). 24 of Małopolskie's walking gate cases cost
  more; no other profile changes.
- **Exit numbers and signs** (#87): the compiler keeps `motorway_junction`
  nodes, so a recompile moves the dataset hash, and maneuvers gain direction
  modifiers, exit numbers, toward and via lists and the facts of the road
  they enter. Boarding a ferry is its own maneuver (`route.ferry`). "Toward"
  text comes from destination tags only, and an unnamed road is entered onto
  its ref, so instruction text changes on some maneuvers.
- **Last bits of costs** (#79, #90): a found path's cost, duration and
  distance are summed in path order, and vehicle matrices stay pairwise at
  any size, so costs can differ from 0.4 in the last bits. Paths and
  statuses are the same; matrix rows now equal pairwise cells bit for bit.
- **Overlay isochrones** from a farther origin candidate start their time at
  zero, as plain isochrones do (#80): time contours reach a little farther.
- **Every new request field is optional and off by default:** `offNetwork`
  on any request (#108), isochrone `origins`, `order: "time"`,
  `startOffsetS`, `includeOrigins` and `polygons` (#85, #91, #107). Routes
  and matrices report the radius snapping widened to, only when it widened
  (#83).
- **Opening:** `prefetch()` builds the first drive's work first and faults
  the file in last (#105). The C ABI's open takes `"warmUp": true` to warm
  up on a thread of its own (`RoutingPackage::warm_up_in_background`), and
  the service uses it. On the Mobile profile the CCH customization arrays
  are dropped after each customization and built again when needed (#86).
- **New crates:** `wayfarer-sar` (search and rescue planning, #111) and the
  experimental `wayfarer-layer`, `wayfarer-terrain` and
  `wayfarer-terrain-compiler` (#112 to #120). No terrain file ships; an app
  compiles its own, from Rust or with `wayfarer terrain compile`.
- **Rust API (breaking),** from `cargo semver-checks` against 0.4.0. Struct
  literals need the new fields; `::new` and `Default` are unchanged.
  - `wayfarer`: `RouteIsochroneRequest` gains `origins`, `order`,
    `include_origins` and `polygons`; `RouteIsochroneResult` gains `origins`
    and `polygons`, `RouteIsochroneBucket` gains `edge_origins` and
    `polygon`, and `RouteIsochroneBoundaryFragment` gains `origin` (#85,
    #91, #107). `RouteOptions` gains `off_network`, `LegResult` gains
    `off_network`, `CorrelationPolicy` gains `access`, `SarOffNetwork`
    gains `costed`, `RouteShapeDynamicOverlay` gains `duration_seconds`,
    and `RouteShapeQualityFlag::OffNetworkAccess` and
    `RouteShapeDynamicOverlayKind::AccessLeg` are new variants, so
    exhaustive matches need an arm (#108). `RouteDiagnostics` and
    `RouteMatrixResult` gain the expanded correlation distances (#83).
    `RouteNavigationInput` gains `shape_segment_speed_limits_kph` and
    `RouteNavigationProgress` gains `speed_limit_kph` (#87).
  - `wayfarer-compiler`: `PackageBuildOptions` gains `package_format`
    (#82, #110).
  - `wayfarer-package`: `Section` gains the format-3 sections, so
    exhaustive matches need an arm. The free `format::profile_bit` is gone:
    a profile's bit depends on the package's slots, so use the package's
    or the sections' `profile_bit(profile)`, or `format_2_profile_bit` for
    format 2's fixed bits. `BarrierAccess::is_valid` takes the slot count.
    `Sections::edge_profile_access` is `edge_access` (an `EdgeAccess`), and
    `Sections` gains `profiles`, `nodes_by_rank`, `edge_ids_implied` and the
    OSM node id columns. `RoutingPackageVerification` gains `content_hash`,
    `PackageLayout` gains `nodes_by_rank` and `RoutingPackageSection` gains
    `id` (#82, #88, #96, #101).
  - `wayfarer-costing`, `wayfarer-road-graph`, `wayfarer-service`,
    `wayfarer-line-network` and `wayfarer-ffi` have no breaking change.
    `wayfarer-sar`, `wayfarer-layer` and `wayfarer-terrain` are new.

### Changes

- **Added: package format 3** (#82, #88, #92, #96, #101, #109, #110; REG-3,
  FMT 1 to FMT 7, `docs/design/format-3.md`). A tagged section table with
  per-section blake3 hashes, where readers skip unknown optional sections
  and refuse unknown required ones; profile slots with u16 masks (up to 14
  profiles); versioned attribute-class records that newer readers and older
  records both read; a region info section and OSM node ids; nodes numbered
  by CCH rank, with each dissection cell one range of ranks and the cell
  tree stored; u64 byte offsets and u32 cost tuple rows; the request grid on
  64 × 64 blocks of the global 12″ lattice. `wayfarer info` lists unknown
  sections. Fixtures `fixtures/routing/format-2/` and `format-3/` are both
  read in CI; new fuzz targets `package_table` and `leg_attrs`.
- **Added: costed off-network access legs** (#108; FEAT-X1, X6,
  `docs/design/off-road.md`). With `offNetwork` in a request's options, a
  point off the roads snaps to up to `maxCandidates` directed edges within
  `maxRadiusM` and each candidate pays `costFactor × d / paceMps` to reach
  (defaults: 500 m and 2 for walkers, 250 m and 1.5 for vehicles). Totals
  include both stretches; route geometry starts and ends at the requested
  points, with an `off_network_access` shape segment, an `access_leg`
  overlay, a maneuver and an `offNetwork` summary per stretch. Routes, trips,
  matrices and isochrones all take it. SAR's `off_network.costed` makes the
  off-network leg an access leg in the totals.
- **Added: isochrones from several origins** (#85; FEAT-A2 core), at most
  64. Each origin snaps as `origin` does; an origin trapped behind
  destination-only roads gets its own relaxed search.
- **Added: fastest-time isochrones** (#91; FEAT-A10). `order: "time"`
  orders labels by travel time, so a time contour holds exactly what is
  reachable within it. Extra origins take `startOffsetS`, and
  `includeOrigins` reports which origin reaches each edge first.
- **Added: isochrone polygons** (#107; FEAT-A1). `polygons` puts a GeoJSON
  MultiPolygon on each bucket: the area within a short walk of the roads it
  reaches, drawn on one grid per request (`resolutionM`, `spreadM`,
  `denoise`). New `GeoJsonMultiPolygon`, `RouteIsochronePolygonOptions`
  and `MAX_ISOCHRONE_POLYGON_GRID_NODES`.
- **Added: structured guidance** (#87): see Migrating. Navigation input
  carries each shape segment's speed limit and progress reports the active
  edge's. `docs/guidance.md` is the renderer key table.
- **Added: walking pace model** (#99). `wayfarer_costing::pace`, an
  integer model (slope curve, trail factors from `highway` and
  `sac_scale`, P10/P50/P90 spread) fitted on OSM public GPS traces, and
  `wayfarer::pace_calibration`, which fits a team's own pace from its GPX
  tracks. CLI: `wayfarer pace default` and `wayfarer pace calibrate`. No
  route reads it yet; stored costs are unchanged.
- **Added: search and rescue planning** (#111; new crate `wayfarer-sar`,
  `docs/design/sar-planning.md`). `predict_reach` (fast, typical and slow
  reach from a last known position, edge probabilities, likely routes and
  corridors, zones), `plan_teams` (segment probabilities, a team × segment
  arrival matrix, a first assignment and territories) and `apply_coverage`
  (tracks and measured effort to probability of detection, with the Bayes
  update), with GeoJSON output. CLI `wayfarer sar reach|teams|coverage`;
  C ABI `wayfarer_sar_reach`, `wayfarer_sar_plan_teams` (cancellable) and
  `wayfarer_sar_coverage` in the library's `sar` build, with schemas in
  `schema/sar-*.json`. Every public type is `#[non_exhaustive]`. On
  Małopolskie a 3-hour reach takes 0.8 s.
- **Added: off-road terrain, experimental** (#112 to #120; new crates
  `wayfarer-layer`, `wayfarer-terrain`, `wayfarer-terrain-compiler`).
  - `wayfarer-layer`: the terrain layer file a model, hazard raster or drone
    survey writes (contract v1, wire version 0.1,
    `docs/design/terrain-layers.md`), with only `blake3`, `flate2` and
    `thiserror` as dependencies so it builds on phones.
  - `wayfarer-terrain`: the terrain file on the global arc-second lattice;
    fusion of layers and a team overlay (boxes, even-odd polygons and
    supercover lines) into an incident surface (contract v1,
    `docs/design/incident-surface.md`) with content and recipe hashes and
    delta updates; 16-connected Dijkstra and A* with pace by grade. An
    owned `incident::Incident` holds the inputs for a host and re-fuses
    only what changed. Blocks are costed as they are fused: a 900 km²
    surface and a walker route take 89 MB of peak heap. Everything is
    integer arithmetic or `libm`, pinned by hashes in CI.
  - `wayfarer-terrain-compiler`: compiles GEM-15, GLO-30 and WorldCover
    COG tiles and an OSM extract into a terrain file, one block row at a
    time. OSM areas (closed ways and multipolygons) override WorldCover's
    land cover, with codes of their own for dwarf pine, bare rock, scree
    and bog, and OSM ways fill the linear-feature mask (paths by
    `sac_scale`, roads, rivers, fences, cliffs). From Rust
    (`compile_to_file`, `TerrainJob`, cancellable, with progress) or with
    `wayfarer terrain compile` and `wayfarer terrain inspect`. Małopolskie's
    DEM and land cover compile in 33 s at 110 MiB of heap on 4 cores, the
    same bytes on every target and thread count.
- **Faster first route** (#98, #102, #105, #86; POT 1 to POT 3, OM-5,
  OM-6). The CCH topology builds in parallel (on three or more threads),
  open checks run in parallel (on one thread they took 88 ms on
  Małopolskie and about 1 s on Poland), the top of the elimination tree customizes in parallel,
  and the opt-in background warm-up does the first drive's work first.
  Metrics are the same bits on any number of threads.
- **Faster matrices and snapping** (#79, #83, #93, #94): vehicle matrices
  stay pairwise with potentials (a 1 × 1,500 Kraków drive on Małopolskie
  takes 0.4 s instead of 14 s); snapping scores only the candidates that
  can make the limit; CCH potentials start from the candidates' offsets;
  discounted matrices bound their cells with a metric from the request's
  own costs, and matrix paths are moved instead of cloned.
- **Compile headroom** (#81): the road-graph builder emits segment batches
  in parallel, topology edges are handed over in batches (Poland's compile
  peak 4.15 to 3.76 GiB), and a cancel now stops the CCH order (it waited
  170 s on Germany). Output is byte-identical.
- **Added: CLI** `wayfarer nearest` and `--distance-m` contours on
  `wayfarer isochrone` (#84).
- **CI:** the Kraków gate, its timings and the fuzz targets run every night
  (#103); the i686 job tests the layer and terrain crates.
- **Docs:** `ROADMAP.md` (#104, #115), the API-0 decisions (#89), stored
  CCH potentials (#106), the format 4 terrain draft (#95, #115) and the v1
  layer and incident surface contracts (#119).

## 0.4.0 (2026-11-23)

Both lines. Package format 2 (reads 2 only), costing model 1, C ABI version 1,
as 0.3.0. Compiler output is unchanged for complete, id-sorted extracts: they
compile to the same bytes as with 0.3.0, so there is no need to recompile.

### Migrating from 0.3

- **No recompile.** 0.3 packages open, route and give the same results as
  before, and the 0.4 compiler writes the same bytes for them. Only extracts
  with missing node refs or repeated way ids compile differently (#75; see
  Changes), and those now say so in their quality report. Extracts clipped
  at a border can have a few: openstreetmap.fr's Poland extract has 50 ways
  that refer to 265 nodes it does not hold, so its package changes.
- **Results are unchanged, and so is default output, with one addition:**
  route edge attributions gain `inclinePercent` where the way has an OSM
  `incline` (#71; 44 of 2,324 Małopolskie gate responses). Every new
  request field is optional and off by default: route `geometryFormat` and
  `include` (#71), map match `options.attributes` (#73), and matrix,
  isochrone and nearest `overlays`, `departureAtMs` and `includeEdgeIds`
  (#77).
- **The compiler's host protocol request is deprecated** (#76). The old
  request (`inputPbfPath`, `tempDir`, `routeArchivePath`, `buildProfile`) is
  still read, with a warning on stderr, and will be removed before 1.0.
  Send a `CompileRequest`, the JSON the C ABI takes; the CLI README maps the
  old fields.
- **The C library allocates with mimalloc** (#70). Strings it returns are
  still freed with `wayfarer_string_free`, so hosts don't change. A host that
  builds `wayfarer-ffi` from source with its own Rust allocator, or wants the
  system allocator, builds it with `--no-default-features` (and `compiler`
  if it compiles packages). On Windows with `/MT`, the default build also
  links mimalloc's C code against the static CRT.
- **`prefetch()` builds less** (#72): the CCH topology and the default drive
  profile's metric, not the walking one. Call `prepare_potentials()` to
  build every column ahead of time, as before.
- **Release builds of this workspace take about twice as long** (#70: fat
  LTO, one codegen unit). Crates used as dependencies follow the dependent's
  own profile.
- **Rust API (breaking):**
  - `wayfarer-compiler`: `CompileRequest` and `CompileResult` are
    `#[non_exhaustive]`. Build a request with `CompileRequest::new` and its
    builder methods (`.profiles(...)` is new), or set its public fields;
    struct literals no longer compile. `MobilityProfile` is re-exported for
    `.profiles(...)` (#76).
  - `wayfarer`: `RouteMatrixRequest` and `RouteIsochroneRequest` gain
    `overlays`, `departure_at_ms` and `include_edge_ids`;
    `RouteIsochroneMetric` gains `DistanceM`, so
    exhaustive matches need an arm (#77). `RouteRequest` gains
    `geometry_format`, route results gain `polyline6` and `geojson` on every
    geometry, `RouteEdgeAttribution` gains `incline_percent`, and
    `RouteNavigationInput` gains `polyline6` (#71). `MapMatchOptions` gains
    `attributes`, `MapMatchSubPath` gains `edges` and `duration_s`, and
    `MatchedTraceSample` gains `edge_index` and `observed_speed_mps` (#73).
    Struct literals need the new fields; `::new` and `Default` are
    unchanged.
  - `wayfarer-service`: `RouteWorkflowRequest` gains `include` and
    `RouteWorkflowResult` gains `segment_summaries` and `include` (#71).

### Changes

- **Faster release builds of the engine** (#70; perf.md SC-1, SC-2). Release
  builds use fat LTO with one codegen unit, so the engine's hot paths inline
  across `wayfarer-package` and `wayfarer-costing`, and the C library
  allocates with mimalloc (new default feature `mimalloc` on
  `wayfarer-ffi`; `--no-default-features` keeps the system allocator; a
  compile through the C ABI returns freed pages at once, as the binary
  does). Random drives take about 16 % fewer instructions and 12 % less
  time on Linux, where glibc's allocator is already close to mimalloc; the
  gain against the macOS and Windows allocators should be larger. The
  `wayfarer` binary is 7.8 MB instead of 11.6 MB and the C library about
  4.0 MB stripped instead of 4.3 MB. The fuzz targets build the C library
  without mimalloc, so the sanitizers see every allocation.
- **Faster open to first route** (#72; PERF-16, perf.md OM-1 to OM-3). The
  CCH topology is built in one pass, each stored cost column's potentials
  are customized the first time a search needs them, and the strict drive
  column is masked from the stored column instead of costed again. On
  Małopolskie (4 vCPU) the first drive after opening takes 0.34–0.39 s
  instead of 0.74–0.95 s, at about half the CPU, and a drive-only session
  holds about 28 MiB less heap. On Poland the first 892 km drive takes
  6.1–6.9 s and 1,506 MiB of heap instead of 8.9 s and 1,871 MiB.
  `prepare_potentials()` still builds everything and is about a third
  faster. Results are unchanged.
- **Added: nearest targets by route cost** (#74; FEAT-A4).
  `RoutingEngine::nearest` and `wayfarer_nearest` (C ABI 1, additive,
  cancellable) return the k targets cheapest to reach from a source, or to
  reach it from, equal to the k cheapest cells of the full matrix. From the
  source the search stops early (on foot with 1,500 Kraków targets and
  k = 1, about 1,000 times fewer edges; never slower than the full row).
  At most `MAX_NEAREST_TARGETS` (10,000) targets.
- **Added: compact route output** (#71; FFI-6, the first slice of API-8).
  `geometryFormat` on route requests (`points`, the default, `polyline6`
  or `geojson`) puts every route geometry in `polyline6` or `geojson` and
  leaves `geometry` empty; shape indexes point into the decoded vertices
  as before. `include` keeps only the listed optional parts (`segments`,
  `legs`, `edgeAttributions`, `costBreakdown`, `shapeSegments`,
  `recosts`); without `segments` the result has `segmentSummaries`, and the
  result echoes `include`. On Monaco a 3-point route with `include: []` and
  `polyline6` is 17 times smaller. New public `wayfarer::geometry`
  (polyline6 encode and decode, `GeoJsonLineString`), navigation input
  from `polyline6`, `inclinePercent` on edge attributions (OSM `incline`,
  signed by the direction of travel), `wayfarer route --geometry-format`
  and `--include`, and the route GeoJSON FeatureCollection in
  `wayfarer_service::geojson`.
- **Added: road attributes in map matches** (#73; FEAT-A7). With
  `options.attributes: true`, each sub-path lists its edges' attributes as a
  route leg's `edges` (clipped to the matched positions) and its expected
  duration, and each matched sample gives its edge index and the observed
  speed since the previous sample.
- **Added: distance contours, overlays and lean output on analysis
  requests** (#77; FEAT-A9, FEAT-A11). Isochrone contours can be on
  `"distance_m"`, metres along the cheapest path. Matrix, isochrone and
  nearest requests take `overlays` and `departureAtMs`, applied as on a
  route, and `includeEdgeIds: false` to leave out the cells', buckets' and
  hits' edge ids.
- **Added: stored profiles** (#76; K2, P4). `CompileRequest::profiles` and
  `wayfarer compile --profiles` choose the profiles whose costs a package
  stores, one column each (default `wheeled` and `on_foot`; the engine
  derives the others on first use, as before). The same set gives the same
  bytes in any order. On Monaco a third stored profile (legged) adds 71 KB.
- **Fixed: ways with missing nodes and repeated way ids** (#75; K1, bug 15).
  The compiler cuts a way at node refs the input does not hold instead of
  bridging the gap with a straight line (extracts cut with
  `osmium extract -s simple` or `osmconvert -b`), and keeps one copy of a
  way id that appears more than once (merged extracts) instead of building
  overlapping edges. Both are counted in the quality manifest's new
  `inputReport` and reported as quality warnings, which `wayfarer info` and
  `wayfarer compile` show. Packages from complete, id-sorted extracts are
  unchanged.
- **Docs:** the design of package format 3, the one format bump left before
  1.0, with its confirmed decisions (#69, `docs/design/format-3.md`). Format
  3 is not written yet.

## 0.3.0 (2026-11-22)

Both lines. Package format 2 (reads 2 only), costing model 1, C ABI version 1,
as 0.2.0. Compiler output changes: packages compiled by 0.3 have new edge ids
and dataset hashes.

### Migrating from 0.2

- **Recompile to pick up the compiler fixes.** 0.2 packages open and route
  as before (format 2 and costing model 1 are unchanged), but a recompile is
  what brings the turn restriction fix (#27) and the tile-ready ids (#65).
  A recompiled package has new edge ids and a new dataset hash: rebind
  overlay sets bound by edge id, or they fall back to their geometry.
- **Routes change after a recompile** where a turn restriction was tagged
  only for trucks, buses, PSV, goods, emergency vehicles or bicycles (#27;
  common in Germany, absent from Małopolskie), and where endpoint snapping
  chose between equally good candidates by edge id (#65). Requests that set
  `conditionalRestrictionEvalAtMs` route differently on any package (#28).
- **Matrix cells that crossed another point's destination-only area** (a
  pedestrian old town that a third point of the matrix lies in) now take
  the route between their own two points, with its cost (#41; 58 of 10,000
  cells of a Kraków 100×100 drive matrix change).
- **Requests over the new limits are rejected** (#30): more than 250,000
  matrix cells, more than 16 isochrone contours (or empty, non-positive,
  non-finite or repeated ones), correlation radii over 10 km, snap and map
  match `candidateLimit` over 64, and projections over 100 km or 100,000
  points. Matrix and isochrone requests now run the route option checks.
  The C ABI fails them with `request_too_large` or `invalid_request`;
  `RoutingEngine::matrix` fails every cell, `snap` and `project` clamp.
- **Walk matrices of 13 to 64 targets** (with potentials) search pairwise
  and differ from 0.2 in the last bits of their costs, distances and
  durations; statuses and paths are the same (#40).
- **Isochrones reach a little farther** (time contours from a farther origin
  candidate no longer start late), and origins off the road snap as routes
  do instead of failing with `no_candidate` (#35).
- **Lane guidance changes** (#42): `turn_lanes` and `lane_guidance*` now
  describe the edge approaching the junction.
- **Compile progress:** the `collect_roads` stage now comes before
  `index_nodes` (#50), and the ingest message reads "Located N of M nodes
  in K scanned".
- **Rust API (breaking):**
  - `wayfarer`: `RouteManeuver` gains `lanes` (`RouteLane`,
    `RouteLaneIndication`), so struct literals need it (#42).
  - `wayfarer-road-graph`: `RoadNetwork` is a columnar type of its own
    (with `Adjacency`, `EdgeColumn`, `NodeColumn`, `RoadEdgeRef`) instead of
    `petgraph::Graph<RoadNode, RoadEdge>` (#64). `SharedInfoRef::geometry`
    is an `InfoGeometry` (#56) and `SharedInfoRef` gains
    `source_lineage_ids` and `coverage_id`; `SharedEdgeInfos::geometry_mut`
    is `set_geometry`, `push_with_class` takes `&[(f64, f64)]` and
    `SharedEdge` has no public `geometry` (#46). `RoadGraph` gains
    `node_road_type_counts` (#46). New: `WayTemplate`, `TemplateWay`,
    `RoadGraphBuilder::way_template` and `push_template_ways` (#67),
    `SharedInfoIndex` (#46).
  - `wayfarer-package`: `RoadEdge` loses `source_lineage_ids`,
    `coverage_id`, `component_id` and `estimated_travel_time_s` (now a
    method; use the source node's `component_id`), and `RoadNode` loses its
    road type counts (#46, #56). `PackageWriter::section_bytes` returns an
    `Option` (`None` for a spilled section); new `PackageWriter::spilling`,
    `in_memory`, `set_header` and `section_len` (#48).
  - `wayfarer-line-network`: `SharedLineInput.routing` is
    `Option<Arc<RoadRoutingAttrs>>`, and `SharedTopologyEdge`'s
    `source_lineage_ids` and `routing` are `Arc`s (#47, #53).
  - `wayfarer-compiler`: the package build request gains `segment_order`,
    and `package_build::renumber_in_package_order` is public (#65).

### Changes

- **Tile-ready ids (compiler; package bytes change once).** Every id a
  package stores is now a position in an order that follows from the graph
  itself, not from the order the compiler happened to build it in: nodes run
  along a Hilbert curve over one fixed world lattice of E7 positions (not
  over the extract's bounding box), a node's edges are ordered by their way,
  direction, target, segment and length, and node `i`, edge `i` and shared
  info `i` have ids `i`, `i + 1` and `i + 1`; components are numbered by
  their first node and name tokens by their first use. Plaza ways get the
  synthetic id `-9000000000000 - way id` instead of a running number. So a
  later compile split into tiles along ranges of the node order can number
  each tile from the counts of the tiles before it and get the same ids. The
  road graph is renumbered after enhancement
  (`package_build::renumber_in_package_order`, public so a reference oracle
  can share the package's ids); a test shuffles the order segments reach the
  graph builder and checks that every section but the metadata keeps its
  bytes. Format 2 is unchanged and old packages open as before, but a
  recompiled package has new edge ids and a new dataset hash (Monaco
  `991ab6f1…`), so overlay sets bound by edge id need rebinding. The graph
  is the same: every edge with its ends, shape and attributes matches
  0.2.0's, except that plaza centres move in the last bit. Routes keep their
  costs except where endpoint snapping chose between equally good
  candidates by edge id. The road graph's nodes, edges and shared infos are
  stored in the new order, so their ids take no space and the package
  build reads them in place. The renumbering pass costs time in the graph
  step that a faster package build only partly wins back: Małopolskie
  compiles in 17–18 s against 16–17 s before (about +1.4 s, +8 %; five
  alternating runs on a 4-core cloud machine), Poland within run-to-run
  spread (224–233 s against 215–237 s). Peak memory is unchanged.
- **Fixed: turn restrictions for trucks, buses and bicycles banned every
  profile** (compiler). A restriction tagged only for trucks, buses, PSV,
  goods vehicles, emergency vehicles or bicycles (`restriction:hgv` and
  similar, or `except=motorcar`) banned the turn for cars and walkers too.
  It now binds no current profile; the restriction report counts such rows
  in `modeNotRoutedRestrictionCount` (left out when zero). Recompile to pick
  this up. (#27)
- **Fixed: conditional access binds the profiles it names** (engine, with an
  evaluation time). `bicycle:conditional` no longer closes ways to walkers,
  and `hgv:`, `goods:`, `bus:` and `psv:conditional` no longer close them to
  cars. An active `destination`, `delivery`, `permit`, `private` or
  `customers` makes the way destination-only for vehicles instead of closing
  it, and `private`/`customers` close it to walkers. Conditions with `;`
  inside parentheses, `AND` terms (every term must hold) and `24:00` parse
  correctly. Conditions are still evaluated in UTC. (#28)
- **Fixed: unbounded requests** (#30). Every request that takes JSON runs
  the checks `wayfarer::limits` promises, with new limits
  `MAX_MATRIX_CELLS`, `MAX_ISOCHRONE_CONTOURS` and
  `MAX_CORRELATION_DISTANCE_M`, and new `validate()` on
  `RouteMatrixRequest`, `SnapRequest`, `ProjectRequest` and
  `MapMatchRequest` (see Migrating).
- **Fixed: isochrone origins and time contours** (#35). An origin off the
  road widens its snap search as route and matrix locations do, and time
  contours no longer start a farther origin candidate's time at its
  approach cost (Kraków 5-minute drive: +15 % edges).
- **Fixed: matrix cells crossing another point's destination-only area**
  (#41). A cell now opens only its own two points' destination-only areas,
  as routes do.
- **Fixed: lane guidance** (#42). Lanes come from `turn:lanes` on the edge
  approaching the junction instead of the edge entered; unmarked lanes
  count as through lanes, sharp turn lanes match, and the unsuffixed
  `turn:lanes` no longer applies backward on two-way roads. Added: typed
  `lanes` on route maneuvers (indications and `valid`, left to right;
  skipped in JSON when empty).
- **Fixed: maneuver distances on multi-leg routes** (#42). The Waypoint
  maneuver covers the stretch to the next maneuver, so maneuver distances
  and durations add up to the route's.
- **Fixed: cancelled row matrices stop promptly** (#63), within a few
  milliseconds instead of first finishing their reaching-edge pass over
  every target.
- **Faster leg building** (#43): building a route leg's geometry,
  attributes and maneuvers takes about 30 % fewer instructions, with
  identical results (Małopolskie warm median request −19 %).
- **Faster alternatives** (#38): via candidates are listed about twice as
  fast (Małopolskie p95 with two alternatives 96 → 41 ms drive, 43 → 32 ms
  walk), with the same routes.
- **Faster matrices** (#39, #40): pairwise cells of one source reuse the
  CCH potential from it (Kraków 100×100 drive −26 % CPU), and on-foot
  matrices with potentials stay pairwise up to 64 targets (Kraków 50×50
  walk −30 % CPU).
- **Search state is paged** (#44): edge labels, node bounds and potential
  slots are allocated in pages as searches reach the graph, and pooled
  states free pages beyond a per-profile limit (64 MiB desktop, 8 MiB
  mobile). A Poland package's first-route heap is 442 MiB smaller, and a
  matrix no longer leaves graph-sized states behind (8×8 Kraków matrix on
  Poland: +1,350 → +20 MiB kept).
- **Compiler: country-scale compiles in about a third of the memory.**
  The road graph is columnar and drained into the package as it is
  written (#64); the line network and road graph records are slimmer (#46,
  #47, #56); route memberships, routing values and class tables are held
  compactly and once (#51, #53, #57, #59); way facts and finished package
  sections wait in the scratch directory (#48, #55, #58); and the line
  network, graph builder intake and enhancement hold smaller temporaries
  (#52, #54, #60). Packages are byte-identical through all of these. On a
  4-core cloud machine with 15 GiB, Poland's peak goes from 10.7 GiB in
  0.2.0 to 4.5 GiB, Małopolskie's from 1.1 to 0.5 GiB, and Germany (23.6 M
  nodes, 60.4 M edges, 4.26 GiB package) now compiles, with a 10.2 GiB
  peak; 0.2 ran out of memory.
- **Compiler: faster at country scale.** The CCH node order runs ISAP on a
  contracted flow network with the same separators (Poland 151 → 34 s,
  #45); the ingest decodes on every core (#49) and reads the road ways
  first, then only their nodes' locations in one sequential pass, with no
  node store (#50); and the line network topology and the road graph are
  built in parallel up to its emission (#66, #67). On the same machine
  Poland compiles in 224–263 s (0.2.0: 414 s), Germany in 654 s, and
  Małopolskie in 17–20 s (0.2.0: 26–31 s).
- **CI** (#31 to #33, #36, #37): macOS (Apple silicon) and MSRV (1.95) jobs
  and macOS arm64 release archives; API diffs on every pull request
  (`cargo semver-checks`, schema, C header and ABI keys, and a check that
  `wayfarer.h` matches the exported functions); a Kraków centre gate with
  timings and time-boxed fuzzing, run by hand; every job on GitHub-hosted
  runners.
- `experimental-regions` (hidden, unstable) gains a prototype of a
  bounds-guided search across a virtual seam (#29).
- Gate baselines: Małopolskie re-recorded on the 2026-11-18 extract (#26),
  Kraków centre on main (#34) and after the tile-ready ids (#65).

## 0.2.0 (2026-11-19)

Both lines. Package format 2 (reads 2 only), costing model 1, C ABI version 1.

### Migrating from 0.1

- **Recompile every package.** Format 1 packages fail to open with
  `Outdated`; compile the extract again with a 0.2 compiler. Dataset hashes
  change, so overlay sets bound to a 0.1 package fall back to their geometry.
- **Removed Rust items:** `PackageCounts::landmark_count`,
  `profile_landmark_capacity`, `DEFAULT_LANDMARK_COUNT`,
  `PackageBuildOptions::landmark_count`, the landmark and SAR metric fields
  of `PackageBuildReport`, and the `PotentialStats` fields `stored_order`,
  `degree2_eliminated` and `top_separator`. The compile stage `landmarks` is
  `cch_order` (`CompileStage::CchOrder`, `PackageBuildReport::cch_order_ms`,
  JSON `cchOrderMs`); `wayfarer info` drops `landmarkCount`.
- **Debug switches:** `WAYFARER_POTENTIAL=auto|alt|cch` is
  `WAYFARER_POTENTIALS=on|off` (`internals::set_potentials` replaces
  `internals::set_potential`); `WAYFARER_MATRIX_MODE=buckets` is gone, and
  `WAYFARER_MATRIX_MODE`, `WAYFARER_MATRIX_PAIRWISE_MAX_TARGETS` and
  `WAYFARER_CCH_ROW_TARGETS` need the `debug-env` feature.
- **Alternatives change.** Alternatives on packages with potentials come from
  via edges, so the alternatives returned differ from 0.1's (the best route
  does not). Vehicle matrices of 51 to 100 targets differ in the last bits of
  their costs, distances and durations.
- The JSON request and result shapes and the C ABI are otherwise unchanged;
  `wayfarer_open_w` and `wayfarer_verify_w` are new on Windows.

### Changes

- **Package format 2: CCH potentials instead of landmarks.** The compiler
  stores the node order of CCH potentials (new section `CchRank`, computed
  with integer arithmetic only, so packages stay the same bytes on every
  platform) and no landmark distances. Malopolskie: 260 MiB -> 176 MiB,
  compile 20 s, about 0.7 s from open to the first route (the potentials
  are customized then, or in `prefetch`). Routes do not change: both bounds
  are exact.
- **Format 1 is no longer read, and landmarks are gone.** Opening a format 1
  package fails with `Outdated` (recompile it); `MIN_READ_FORMAT_VERSION` is
  2. The engine has no landmark bounds and the compiler cannot write
  landmarks: format 1's landmark sections are `Reserved1` to `Reserved12`
  (written as a package without landmarks wrote them, so format 2 packages
  keep their bytes) and header count slot 6 must be zero. A package without
  a CCH order is bounded by the straight line alone. Breaking API changes:
  `PackageCounts::landmark_count`, `profile_landmark_capacity`, the
  `PotentialStats` fields `stored_order`, `degree2_eliminated` and
  `top_separator`, the `PackageBuildOptions` field `landmark_count` and
  `DEFAULT_LANDMARK_COUNT`, and the `PackageBuildReport` landmark and SAR
  metric fields are removed; the compile stage `landmarks` is now
  `cch_order` (`CompileStage::CchOrder`, the report's `cch_order_ms`).
  `wayfarer info` drops `landmarkCount` and lists `readableFormats` [2]. The
  debug switch `WAYFARER_POTENTIAL=auto|alt|cch` is now
  `WAYFARER_POTENTIALS=on|off` (`internals::set_potentials` replaces
  `internals::set_potential`).
- **Bucket many-to-many matrices removed.** They were opt-in
  (`WAYFARER_MATRIX_MODE=buckets`) and slower than pairwise cells bounded by
  the potentials. `WAYFARER_MATRIX_MODE`, `WAYFARER_MATRIX_PAIRWISE_MAX_TARGETS`
  and `WAYFARER_CCH_ROW_TARGETS` are now read only with the `debug-env`
  feature, like the other debug switches.
- **Every search bounds with the potentials:** stored and derived columns,
  the strict destination-only pass, discounts, opened roads and SAR
  openings (gates at exact offsets), Emergency, Tracked and R5 columns (their
  own metric, customized on first use), matrix rows and overlay patches. On
  Malopolskie drive p95 15.3 -> 9.3 ms, walk p95 55 -> 25 ms.
- **Faster vehicle matrices with potentials:** cells search corridors, so
  vehicle matrices stay pairwise up to 400 targets. Malopolskie 100x100
  16 s -> 2.2 s, 50x50 30 s -> 0.6 s; same statuses and paths.
- **Alternatives through via edges** (packages with potentials): plateaus of
  the shortest-path trees from the origin and to the destination, each
  routed as two searches meeting mid-edge. Two alternatives on the
  Malopolskie corpus: p95 74 ms (862 ms with penalties), and more of them
  (122 against 95). The alternatives returned change; overlays and SAR
  requests keep the penalty method.
- **A package that is open can be replaced on any Windows file system.** On
  NTFS and ReFS the rename already replaced a package an engine had open, as
  on Linux and macOS. Where Windows can't rename with POSIX semantics
  (FAT32, exFAT, some network shares), the rename over the open,
  memory-mapped package fails with "Access is denied". There the open
  package is now renamed aside to `<name>.replaced-<unique>`, the new one
  takes its place, and the old file is deleted once nothing has it open (at
  the latest by the next replacement of the same path).
  `PackageFile::move_into_place` does this for hosts that write packages.
- **C ABI: `wayfarer_open_w` and `wayfarer_verify_w` (Windows only)** take
  a `wchar_t` path, for hosts holding UTF-16 paths. Additive; the C ABI
  version stays 1. The header and FFI README now say that every path is
  UTF-8 on Windows too, and the C examples take their arguments from `wmain`
  and convert them, so paths outside the ANSI code page open.
- **Docs: static linking on Windows needs `/MD`** (the FFI README), with the
  system libraries and the `+crt-static` route for `/MT` hosts.
- **Vehicle matrices are faster.** A strict matrix (destination-only roads
  confined) re-ran the whole matrix relaxed whenever one cell needed it; it
  now searches only the retried cells (pairwise) or the retried sources
  towards their retried targets (rows). Rows leave out targets their source
  cannot reach instead of flooding the region for them, and vehicle
  matrices share row expansions from 51 targets (was 101). Malopolskie
  100x100 drops from minutes to seconds; see the pull request for the
  table. Cells take the same paths and statuses as before; matrices of 51
  to 100 targets, now rows, differ from pairwise in the last bits of their
  costs, distances and durations only.

- **Packages open on 32-bit targets.** Every package was rejected as
  invalid there: a `u32::MAX` key in `ComponentSizes` compared equal to the
  "any key" bound. Header counts, offsets and lengths are now converted
  with `usize::try_from` instead of truncated.
- **More hostile packages are rejected instead of panicking** (found by the
  `package` fuzz target with debug assertions): header counts whose section
  sizes overflow, an edge id base near `u64::MAX`, a request grid whose cell
  count overflows, headings of 360 degrees or more, and piece chains that
  mark a junction. Opening Malopolskie checks the chains in about 3 ms.
  `fuzz/README.md` says to fuzz with `--debug-assertions`.
- **CI on Windows and i686** (workspace tests, the Monaco package compared
  with `fixtures/monaco-info.json` byte for byte, and a route), the Monaco
  determinism test runs by default again, and CI checks rustdoc warnings
  and dependencies (`cargo deny`: advisories, licenses, sources).

## 0.1.3 (2026-11-17)

Both lines. Package format 1, costing model 1, C ABI version 1, as 0.1.0.

- **Hostile packages are rejected when they open.** A package whose
  landmark names a node it doesn't have made engines panic when they
  computed a profile's own landmarks (Tracked, Emergency); one with a
  negative or NaN edge cost made a route search loop forever rebuilding its
  path. `open` and `from_bytes` now check that landmark nodes are in range,
  that edge costs and durations are non-negative (infinity marks an unusable
  edge), and that edge lengths, landmark scales and the heuristic factors are
  finite and non-negative. Compiled packages are unaffected.
- **Fuzz targets** (`fuzz/`, `cargo fuzz`): `package` (hostile packages,
  re-signed after each mutation), `request` (request JSON through the C ABI
  on Monaco) and `overlay_set` (overlay sets, round-tripped, merged and
  routed with). They found both package bugs above; request JSON and overlay
  sets came through 780,000 and 240,000 inputs clean.
- **The compiler reads PBF with `osm-pbf-ingest` 0.2.0**, which no longer
  depends on `osmpbfreader` at runtime. That drops the unmaintained
  `smartstring`, `futures` 0.1 and related crates, and with them every WTFPL
  and MPL-2.0 dependency: all builds now link only Apache-2.0, MIT, zlib and
  Unicode-3.0 crates. Packages are byte-identical.

## 0.1.2 (2026-11-17)

Both lines. Package format 1, costing model 1, C ABI version 1, as 0.1.0.
The 0.1.0 crates and `wayfarer-package` 0.1.1 are yanked: 0.1.2 renames
public Rust items they use.

- **Rust API (breaking): the mobility mode mask is renamed.** `AresMode` is
  `MobilityMode`, `MobilityProfile::ares_mode_mask` is `mobility_mode_mask`,
  and in `wayfarer-road-graph` `ares_mode_bit` and `ares_mode_mask_from_osm`
  are `mobility_mode_bit` and `mobility_mode_mask_from_osm`; struct fields
  named `ares_mode_mask` are `mobility_mode_mask`. The JSON requests and
  results and the C ABI are unchanged.
- Package bytes change once: the compiler's build report in the package
  metadata names the key `mobilityModeMask` (was `aresModeMask`). Routes,
  matrices and isochrones are identical, and engines of either version open
  packages of the other, but dataset hashes differ from 0.1.0's, so overlay
  sets bound to a 0.1.0 package fall back to their geometry.
- Builds and tests on Windows: the read-ahead hint in
  `PackageFile::prefetch_pages` (`madvise`) is Unix-only (first shipped in
  `wayfarer-package` 0.1.1); the examples' CPU clock and `cancel.c`'s thread
  and sleep calls have Windows versions; tests no longer assume `/`
  separators or overwrite a mapped package; `.gitattributes` keeps text files
  LF.
- On Windows a package that is open can't be replaced: compile to a new path
  and switch the engine over (`CompileRequest::output`, README "Limits").
- `MobilityProfile` documents each profile; the README gains a "Limits"
  section and current size and memory figures.

## 0.1.0 (2026-11-17)

First public release of both lines. Package format 1, costing model 1, C ABI
version 1.

### Compiler (`wayfarer-compiler`, `wayfarer-cli`)

- Compiles an OpenStreetMap `.osm.pbf` extract into one memory-mappable
  routing package (`routing.mrt`): `wayfarer compile <input.osm.pbf> -o
  <routing.mrt>`, or `wayfarer_compiler::compile` in your own process with
  progress, cancellation and a thread count (`CompileJob` for hosts that poll).
  The PBF is read through the [`osm-pbf-ingest`](https://github.com/Limina-Agency/osm-pbf-ingest)
  crate.
- Packages are the same bytes on every platform, build profile, thread count
  and memory profile (`--low-memory`), so a package can be verified by its
  dataset hash wherever it was built. `wayfarer verify` checks every section's
  checksum; `wayfarer info` describes a package.
- Reads OSM the way routers are expected to: default access per highway type,
  per-mode access tags (`foot=yes` on an `access=no` way), `only_*` and
  `no_*` turn restrictions with via ways and conditional restrictions,
  bridges and tunnels that don't join the roads they cross, ferries,
  pedestrian areas, barriers (gates, bollards, locked or not), traffic
  signals, stop and give-way signs, and destination-only roads (`private`,
  `customers`, `destination`, `permit`, `delivery`).
- Compact packages: landmark rows stored only where they can't be derived,
  fixed-point node positions, edge twins instead of stored in-edges, and
  segment fields kept once per attribute class.
- The `wayfarer` binary also routes on a package: `route`, `matrix`,
  `isochrone`, `snap` and `match`, taking the C ABI's request JSON.

### Engine (`wayfarer`, `wayfarer-service`, `wayfarer-ffi`)

- Exact routes with alternatives, waypoints and turn-by-turn guidance
  (roundabout exits, forks, distances to the next maneuver), many-to-many
  matrices, isochrones, map matching, snapping and navigation progress on a
  prepared route.
- Profiles: `Default` (as `Wheeled`), `Wheeled`, `Tracked`, `Emergency`,
  `OnFoot` and `Legged` (on foot, keeping to tracks and paths), with costing
  options (avoid motorways, prefer paved, …); `MobilityProfile` documents
  each. Drives are costed close to driving time and walks close to walking
  time; vehicle durations include junction delay (turns, yielding, stop
  signs, signals).
- Destination-only roads: a drive may start or end on a private, customer,
  destination, permit or delivery road, never pass through one. Emergency
  vehicles and walkers are not confined.
- Dynamic overlays per request, no recompile: blocks, avoidances, slow-go
  multipliers, discounts, speed overrides, opened roads and ad-hoc
  connectors, with time windows. Overlay sets (`wayfarer-overlay-set` files)
  bind edges to a package's dataset hash and fall back to geometry elsewhere.
- Search-and-rescue (SAR) routing for vehicle profiles, off by default:
  relaxations that let a request break turn restrictions, conditional and
  legal closures, one-way rules, barriers and path-width limits at a stated
  cost, go off the network for the last stretch, and report every relaxed
  stretch. Every route reports qualified legal access along it.
- Search: A* with landmark bounds on per-profile cost columns, bidirectional
  with an exact stop, walking through dead ends and degree-2 chains between
  junctions; cooperative cancellation and deadlines on every search.
- C ABI (`wayfarer-ffi/include/wayfarer.h`): open, info and verify a package;
  route, matrix, isochrone, map matching, snap and projection requests as
  JSON (camelCase keys), with cancel tokens; navigation progress on a
  prepared-route handle; the compiler build adds `wayfarer_compile_*`. JSON
  Schemas of every request and result are in `schema/`.
- Route quality against Valhalla 3.9 on Małopolskie is in
  `benchmarks/valhalla/README.md`.
