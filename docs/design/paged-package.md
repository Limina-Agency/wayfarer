# Paged cell package: tiles or cells, the design, and a work plan

Status: accepted 2026-12-02; built in the steps of section 6. Written
2026-12-01 against `main` at `92f32a7` (0.7.0, package format 3). Steps S1 to
S4 belong to the open-memory lane, which runs beside this one: S1 is #130,
S2 and S3 are #131 and #132 (stored CCH topology and metrics), S4 (lazy
per-section open validation) is still open. Where this document says
"sibling" it means that lane; its numbers are cited as *sibling, measured*.

Inputs: `docs/design/format-3.md` (sections 3, 6, 8),
`docs/design/stored-potentials.md` (POT 4), the regions and open-memory
analyses (REG-5 to REG-13, OM-1 to OM-12 in `ROADMAP.md`), and the code
(`wayfarer/src/package/{mod,cch,paged,columns,destination}.rs`,
`wayfarer-package/src/format.rs`).

Numbers marked *measured* were taken on a 4-core, 15 GiB cloud machine from a
fresh `poland-latest.osm.pbf` (download.openstreetmap.fr, 2026-12-01,
2.44 GB), compiled with the 0.7.0 CLI twice: format 3 (10,569,321 nodes,
27,309,557 edges, 13,694,048 shared infos, 1,871,663,296 bytes, dataset hash
`494a5cd5…`; 305 s, 3.99 GiB peak) and format 2 from the same input (same
graph, Hilbert numbering). Byte counts are exact; wall times in section 2.3
are noisy because a compile ran beside some of them. The measuring tool
(`pagedtool`, a scratch crate) and its raw outputs were kept outside the
repository; PG-6 brings the probe in as `examples/paged_probe`.

## 0. Summary

1. **Why not grid tiles.** We checked the question again with numbers on
   Poland. Tiles are a good *distribution* unit and a poor *search* unit:
   - A 0.25° grid (Valhalla's local level; 763 tiles over Poland) cuts
     **154,618 directed edges**; dissection cells of similar size (530 cells
     of up to 32 k nodes) have **19,025 boundary nodes and 90,444 edges
     touching them**. For an exact multi-level overlay (OSRM MLD style), the
     clique per cell grows with the square of its border, so grid tiles cost
     roughly 8× the overlay (*estimated*: about 200 entering × 200 leaving
     portal edges per tile against about 85 × 85 per cell).
   - Valhalla's tiles stream so well because its search doesn't need an
     overlay: it climbs road-class levels and prunes local roads far from the
     ends. That is a heuristic; routes are not guaranteed optimal. Wayfarer's
     contract is exact routes under per-request costs (overlays, profile
     options, SAR), which rules out class pruning.
   - **For one memory-mapped file the numbering hardly matters.** Per-request
     file pages are about the same in tile-like (Hilbert, format 2) and
     cell-major (format 3) order: 21.5 vs 27.2 MiB for an 812 km drive, 2.3 vs
     1.9 MiB for a 1 km walk (section 2.3). Cells earn their keep elsewhere:
     every cell carries the complete potentials for its own nodes (the top
     overlay holds the rest), a cell is one byte range per section, and the
     engine can check cell presence and validity at cell granularity.
   - **Valhalla measured on the same extract** (3.1): its warm requests
     touch 2–5× more file than ours (49 vs 21.5 MiB on the 812 km drive,
     71 vs 24 MiB on a 15-minute isochrone), but its first request costs no
     more than later ones (+27 MiB heap), which is where 0.7.0 is far worse.
   - What tiles do better, and what we should copy: **stable keys across
     rebuilds** (a fixed grid doesn't move when the graph changes, a free
     dissection does) and independent per-tile updates. The answer is a
     hybrid already allowed by format 3 (section 8.5, tiled compiles): coarse
     fixed containers (a region or a 1° square) whose borders are forced into
     the top separator, dissection cells inside them.
2. **Where 0.7.0 stands on Poland** (*sibling, measured*, confirmed here):
   open validates and touches 1,284 MiB of the 1,785 MiB file; the first drive
   allocates +950 MiB kept heap on Mobile (peak +1,494 MiB) and touches
   205–900 MiB of the file (the CCH topology build reads the whole graph);
   the first walk adds +366 MiB. Warm drives touch only 2–25 MiB of the file
   and 3–8 MiB of heap. Every big cost is a **whole-graph first-use
   structure**: validation, CCH topology, customization arrays, metrics, the
   strict destination-only column (8 B per edge), destination pockets, and
   derived columns.
3. **The sibling lane removes most of the heap** (stored topology and
   metrics mapped instead of built, the strict column as a bit mask, lazy
   per-section validation, the topology and pool diet, floor-scaled metrics on
   Mobile). After it, the *heap* of a first drive should be tens of MiB. What
   is left is structural and is this design's job: first-use costs that are
   still proportional to the **package** (per-section validation reads a whole
   section, a stored-topology structure check reads all 47.9 M arcs, derived
   columns and pockets scan every edge), and no bound on dirty memory.
4. **The design in one line:** keep one mapped file with section-major
   layout; add a `CellDirectory` over the format-3 rank ranges; make every
   first-use cost proportional to the cells a request touches, and move
   validation to install or download time.
   - **Page-granular reads, cell-granular bookkeeping.** Reading whole cells
     is the wrong unit: the 812 km drive touches 21.5 MiB of pages but those
     pages lie in 226 of 530 cells, which hold 730 MiB. So cells never get
     read or hashed whole on the query path.
   - **Verify once, then trust.** `verify` (install, or each streamed cell on
     arrival) checks hashes and structure and yields a token; an open that
     presents the token checks only the header, table and directory. Query-
     time per-cell checks stay as a fallback for untrusted opens.
   - **No whole-graph first use.** Derived columns paged by 1,024-edge blocks
     and costed on first touch; destination pockets found by a bounded walk
     from the endpoints; stored potentials' structure checked per cell.
   - **A dirty-memory budget** (`memoryBudgetBytes`) over search pages,
     derived-column pages and own metrics, with LRU by cell.
5. **Expected result** (*estimated*): Poland on a phone opens in
   milliseconds (header, table, 34 KiB directory), a first drive costs a warm
   drive plus faulting 20–45 MiB of clean file pages (graph pages plus the
   stored potentials' top overlay and paths), dirty memory stays under a
   64 MiB budget, and resident memory is tens of MiB of evictable page cache.
6. **Streaming (REG-9) and portals (REG-5)** reuse the same directory: a
   cell is a set of byte ranges, so a device can hold a sparse copy of the
   package with only some cells present. Area downloads work at once.
   Cross-country corridors don't: a long drive's search reaches about 180 of
   530 cells, so a corridor download needs the portal overlay (REG-5b) to skip
   middle cells, with path geometry fetched by verified range reads.
7. **Work plan**: ten PR-sized steps (section 6). None needs a format bump:
   `CellDirectory` (id 321) and the stored-potential ids are reserved
   optional sections. The first three steps (directory, verify-once open,
   cell-local first-use structures) are what eliminate the first-route and
   load footprint on a phone once the sibling's stored potentials are in.

## 1. What 0.7.0 gives and what it costs

### 1.1 Hooks already in format 3

- **Node id = CCH rank, chains per cell** (format-3 section 8): every
  dissection subtree is one contiguous range of node ids, and since edges are
  grouped by source node and shared infos are numbered by first edge, of edge
  ids, shared-info ids and shape bytes too. Column-major sections
  (`EdgeCost`, `EdgeDuration`, `PieceChain`, `PieceTree`) are one range per
  column. *Measured* here: no graph edge joins two different cells; every
  inter-cell edge has an end at a separator node.
- **`CchCellTree`** (id 320) is written: 221,196 tree nodes on Poland,
  4.2 MiB, so cells of any size can be cut without recomputing the order.
- **Reserved optional ids**: 321 `CellDirectory`, 322 `CchFirstUp`,
  323 `CchUpHead`, 324 `CchMetric`, 325 `InEdgeIndex`. Readers skip unknown
  optional sections, so all of this lands in 1.x without a bump.
- **Paged search state** (REG-12, 0.3): `PagedSlots` with 1,024-id pages.
  Labels, node bounds and (on Mobile) potential slots grow with the search.

### 1.2 What a Poland engine does today (format 3, 0.7.0)

*Sibling, measured* (counting allocator plus `/proc/self/status`):

| Step | Time | Heap | File pages touched |
|---|---|---|---|
| Open | 0.36–1.1 s | 0 | 1,284 MiB (72 %, validation) |
| First drive, 813 km, Desktop | 5.1 s | +1,510 MiB | +205 MiB |
| First drive, Mobile | 4.0 s | +950 MiB kept, +1,494 MiB peak | |
| Next drives | 21–75 ms | +3–8 MiB | +1.5–14 MiB |
| First walk | 2.1–2.8 s | +366 MiB (Mobile peak +916 MiB) | |

The sibling's breakdown of the 1,510 MiB: CCH topology query arrays about
343 MiB, customization arrays about 549 MiB, the drive metric 365 MiB, the
strict destination-only column 208 MiB, the rest about 45 MiB.

*Measured here* with page cache dropped before the request (section 2.3):
a first drive right after open faults in **902 MiB** of the file (the
topology build reads `NodeFirstOut` and `EdgeTarget` whole, and the
customization reads a cost column whole), and the first walk 251 MiB (the
walking column).

### 1.3 Whole-graph first-use structures

Everything a request can trigger that is sized by or scans the whole package:

| Structure | Size on Poland | Built by | After the sibling's work |
|---|---|---|---|
| Open validation (`PackageFile::validate`, `check_twins`, `check_chain_marks`, …) | reads 1.28 GiB | every open | per section on first use: still a whole section when first touched |
| CCH topology (rank, node, first_up, parent, up_head) | 343 MiB heap | first search | mapped from `CchFirstUp`/`CchUpHead`; structure check reads all arcs once |
| Customization arrays | 549 MiB heap | each customization (Mobile drops them) | not built by a session that routes on stored columns only |
| Stored-column metric | 365 MiB per column | first search on the column | mapped `CchMetric` |
| Strict destination-only column | 208 MiB (8 B/edge) | first default drive | 1 bit per edge over the stored column (3.4 MiB), but still a full scan |
| Derived columns (non-default options, unstored profiles) | 208 MiB each, LRU of 6 (1 on Mobile) | first request with those options | unchanged |
| Own metrics (Tracked, Emergency, SAR relaxations, strict pass) | 365 MiB each, LRU of 4 | first request that needs one | floor-scaled stored metric on Mobile |
| Destination pockets | union-find over every node, per profile | first strict drive | unchanged |
| Complex-restriction automata | small (2,507 restrictions) | first use per slot | unchanged |
| Edge-id lookup | per edge | requests naming edge ids | unchanged |

## 2. Measurements

### 2.1 Package composition (Poland, format 3)

| Part | MiB | Share |
|---|---|---|
| Dense per-edge sections (22, incl. two cost and duration columns) | 1,067.8 | 60 % |
| Dense per-node sections | 248.2 | 14 % |
| Dense per-shared-info sections | 176.3 | 10 % |
| Shape bytes | 124.2 | 7 % |
| **Not cell-indexed** | **168.4** | **9 %** |

The not-cell-indexed part is mostly two sections: `GridEntries` (79.7 MiB, the
request grid's entries, sorted by lattice block, so spatial but not by cell)
and `AttrClassBytes` (46.9 MiB, the attribute-class dictionary every shared
info points into), then `GridBlockCellStart` 18.8 MiB, `CchCellTree` 4.2 MiB,
`AttrClassStart64` 4.1 MiB. Sorted sparse lists (restrictions, conditionals,
barriers, exact shapes, lone in-edges) are a few MiB together and can be cut
per cell by binary search. Section 4.8 says what to do with the two big ones.

### 2.2 Cells cut from `CchCellTree` (Poland)

Cells are maximal dissection subtrees of at most T nodes, with consecutive
siblings merged up to T. "Top" is the separators and chains of the bigger
subtrees above them. Stored-potential bytes follow POT 4's layouts
(`CchFirstUp` 8 B per node, `CchUpHead` 4 B per arc, `CchMetric` 8 B per arc
per column). *Measured*; the topology was rebuilt from the package (47,854,541
arcs, 4.53 per node, elimination-tree height 1,125, as format-3.md section
8.4 reports).

| | T = 32 k | T = 64 k | T = 256 k |
|---|---|---|---|
| Cells (of ≥ 2,000 nodes) | 530 (501) | 263 (249) | 70 (67) |
| Median cell | 20.4 k nodes | 43.2 k | 162 k |
| Nodes in cells | 99.3 % | 99.4 % | 99.5 % |
| Top nodes | 19,025 (0.18 %) | 11,909 | 4,919 |
| Graph edges touching a top node / between two cells | 90,444 / **0** | 56,496 / 0 | 22,673 / 0 |
| Package bytes per big cell, mean (max) | 3.2 MiB (5.3) | 6.5 MiB (10.4) | 24.0 MiB (39.8) |
| Package bytes of the top | 2.8 MiB | 1.7 MiB | 0.7 MiB |
| CCH arcs inside cells / cell → top / top → top | 43.2 M / 2.6 M / 2.0 M | 44.3 M / 2.1 M / 1.5 M | 45.8 M / 1.3 M / 0.7 M |
| **Stored potentials, top overlay**, 1 column (2) | **23.3 MiB** (38.8) | 16.9 MiB (28.0) | 8.4 MiB (13.9) |
| Stored potentials per big cell, 1 column | 1.2 MiB | 2.4 MiB | 9.2 MiB |
| Elimination path per node: mean, of which in the top | 730, 642 (88 %) | 730, 616 (84 %) | 730, 548 (75 %) |
| Directory, 64 B per cell | 34 KiB | 17 KiB | 4.5 KiB |

Reading:

- **90 % of the CCH arcs lie inside one cell** and only point up to the top;
  cells never point into each other (0 "other" arcs at every T). A
  potential lookup walks its node's elimination path, and 75–88 % of that
  walk is in the top overlay. So the potentials of a request need the top
  overlay plus the cells it touches, nothing else, which is the property
  that makes cells self-contained for streaming.
- The top overlay of the stored potentials (23 MiB at T = 32 k, one column)
  is what a device keeps hot. Bigger cells shrink it (8 MiB at 256 k) but make
  each cell 24 MiB. T = 32 k for level 0, with a level 1 at about 256 k for
  streaming and budgets, is the recommendation (decision D3).

### 2.3 What one request touches (Poland, Mobile profile)

`pagedtool touch`: open the package, run each request once to warm the
engine, then per request drop the file's page cache
(`madvise(MADV_DONTNEED)` plus `posix_fadvise(DONTNEED)`, readahead off with
`MADV_RANDOM`), run it, and read residency with `mincore`. "Cells" counts the
level-0 cells (T = 32 k) whose ranges hold a touched page of a dense section
with at least 4 bytes per element; "in cells" is those cells' total bytes;
"potentials" estimates the stored-potential pages as the elimination-tree
closure of the nodes on touched `NodeXyzFixed` pages, at 8 B per node plus
12 B per arc (an upper bound, since potentials are on the heap in 0.7.0).
*Measured*, warm engine:

| Request | Format 3: file MiB | Format 2 (Hilbert): file MiB | Cells touched (of 530) | Bytes in those cells | Potentials, est. MiB (cells) |
|---|---|---|---|---|---|
| Drive Szczecin to the south-east, 812 km | 21.5 | 27.2 | 226 | 730 MiB | 20.4 (82) |
| Drive Gdańsk to Kraków, 598 km | 18.6 | 20.3 | 193 | 599 MiB | 16.9 (66) |
| Drive Warsaw to Wrocław, 377 km | 13.6 | 14.7 | 121 | 383 MiB | 13.9 (36) |
| Drive Białystok to Zielona Góra, 641 km | 18.4 | 22.5 | 185 | 576 MiB | 17.0 (60) |
| Drive Kraków to Zakopane, 106 km | 7.9 | 7.2 | 43 | 130 MiB | 5.9 (17) |
| Drive in Warsaw, 8 km | 4.2 | 3.9 | 28 | 93 MiB | 5.8 (9) |
| Walk in Kraków, 1 km | 2.3 | 1.9 | 20 | 59 MiB | 3.3 (6) |
| Walk Kraków to Wieliczka, 13 km | 6.3 | 5.5 | 32 | 99 MiB | 4.9 (9) |
| Matrix 8 × 8, Kraków, drive | 15.3 | 15.1 | 35 | 110 MiB | 11.0 (14) |
| Isochrone 15 min, Kraków, drive | 23.9 | 25.7 | 33 | 106 MiB | 8.0 (15) |

The same table for the first request after open (cold engine): the first
drive touches **902 MiB** (the topology build and the drive column's
customization read whole sections), the first walk 251 MiB.

Reading:

- **Per-request file pages are small and nearly the same in either
  numbering.** Hilbert order (tile-like) and cell-major order differ by
  −10 % to +26 %. On a mapped file the OS already pages at 4 KiB, and both
  orders keep neighbours close (format-3.md 8.3: 99.7–99.8 % of edges join
  ids less than 2^15 apart). Tiles would not reduce a request's memory.
- **Whole-cell granularity would be 17–34× worse** than pages: the 812 km
  drive touches 21.5 MiB of pages spread over 226 cells holding 730 MiB.
  By section (812 km drive): adjacency (`NodeFirstOut`, `EdgeTarget`) reaches
  172–180 cells, because the search walks degree-2 chains edge by edge and
  checks in-edges at separator nodes; the path's geometry and attributes
  (`ShapeBytes`, `NodeXyzFixed`, `EdgeTwin`) reach 82–91 cells. So nothing on
  the query path may read, hash or check a whole cell: that is why section
  4.4 moves validation to install time instead of "validate each cell on
  first touch", which regions.md 4.5 proposed and which this measurement
  rules out.
- **The stored potentials add about as much as the graph pages** (an
  estimated 3–20 MiB per request, mostly the top overlay's paths), so a
  request's whole clean working set is about 5–45 MiB.

### 2.4 Grid tiles against cells (Poland, same graph)

`pagedtool cuts`, *measured*: directed edges whose two ends fall in different
tiles of a latitude/longitude grid, and in blocks of consecutive Hilbert ids
(format 2, the "quadtree tile" numbering), against the cells of 2.2.

| Partition | Units with nodes | Mean nodes per unit | Directed edges crossing a border | Per unit |
|---|---|---|---|---|
| Grid 0.125° | 2,896 | 3.6 k | 304,473 | 105 |
| Grid 0.25° (Valhalla level 2) | 763 | 13.9 k | 154,618 | 203 |
| Grid 0.5° | 214 | 49 k | 79,412 | 371 |
| Grid 1° (Valhalla level 1) | 67 | 158 k | 41,265 | 616 |
| Hilbert id blocks of 2^15 | 323 | 32.7 k | 193,880 | 600 |
| Hilbert id blocks of 2^16 | 162 | 65 k | 133,263 | 823 |
| **Dissection cells, T = 32 k** | 530 | 20 k | 90,444 touching 19,025 separator nodes | 171 edges, 36 nodes |
| **Dissection cells, T = 64 k** | 263 | 40 k | 56,496 touching 11,909 | 215 edges, 45 nodes |
| **Dissection cells, T = 256 k** | 70 | 151 k | 22,673 touching 4,919 | 324 edges, 70 nodes |

At equal unit size the dissection's border is about 1.5× smaller in edges
and about 4× smaller in border vertices than a grid's (19,025 separator
nodes against at least 77 k crossing roads, each with an end on both
sides; one separator node carries several edges). The regions analysis' "6–11 portals per km" was for
straight cuts and remains right; "a few dozen per cell" holds for separator
nodes, not edges. An MLD-style clique grows with entering × leaving portals,
so a 0.25° grid tile's clique (about 200 × 200) is roughly 5× a 32 k cell's
(about 85 × 85 edges; fewer with node portals), and the whole-country overlay
about 8× bigger (*estimated* from these counts and regions.md 2.5's clique
sizes). The exact factor matters less than the shape: grid borders grow with
border length, dissection borders with the separators the graph actually has.

## 3. Grid tiles and the other engines, revisited

| | Valhalla | Mapbox Navigation (Valhalla-derived) | OSRM MLD | GraphHopper | Organic Maps | Wayfarer 0.7 | Wayfarer, this design |
|---|---|---|---|---|---|---|---|
| Unit | Tiles on a fixed grid per road-class level: 4° (motorway, trunk, primary), 1° (secondary, tertiary), 0.25° (local) | Routing tiles in a `TileStore`, downloaded per region or cached around the user and route | One dataset; cells only inside it | One dataset | One `.mwm` per country or province | One file | One file, cells inside, optional coarse containers |
| Search hierarchy | Road classes with transitions; local levels pruned away from the ends | as Valhalla | Inertial-flow partition, 4 levels (max cell sizes 128 / 4,096 / 65,536 / 2,097,152), cliques customized per metric | CH or landmarks | Cross-mwm transition graph, A* inside an mwm | CCH potentials over a nested dissection | same, read per cell |
| Exact | No: class pruning is a heuristic | No | Yes | Yes | Yes, for its fixed weights | Yes | Yes |
| Per-request costs | Yes (costing at query time, within the hierarchy) | Yes | Re-customize (minutes) | Custom models via LM | Fixed per vehicle | Yes | Yes |
| Streaming and updates | HTTP tiles, local tile cache, tar extract for offline; tiles tied to one build | Region download, version manager, disk quota with eviction | No | No | Whole mwms; neighbouring mwms must match versions | Whole file | Area download by cells now; corridors after the portal overlay |

What the comparison says:

- **Grid tiles bring four things**: a point → tile lookup without an index,
  keys that stay put across rebuilds, independent per-tile updates and CDN
  caching, and a natural download unit ("this area"). Mapbox's offline
  navigation is the strongest product evidence: tile regions, a version
  manager, a disk quota with eviction. None of that needs the *search* to
  run on tiles.
- **Grid tiles cost**: a bigger border (2.4), and either an inexact
  class hierarchy (Valhalla, Mapbox) or an overlay several times larger
  (MLD on a grid). Wayfarer can't take the first and has no reason to take
  the second.
- **Cells give the search properties tiles can't**: each cell holds the
  complete potentials of its nodes below the top, the top overlay is small
  and shared, and the dissection order already is the CCH order.
- **Copy from tiles where it helps**: stable keys (coarse fixed containers
  whose borders go to the top of the dissection, format-3 8.5), area
  downloads, a version manager and a disk quota with eviction (REG-9).
  Point lookup is already solved: the request grid sits on the global
  lattice (format-3 section 9).

So the answer to "why not a tiled hierarchical graph" is: we use a
hierarchical, paged graph, and it is tiled along the graph's own separators
instead of a lat/lng grid. The things grid tiles are good at (distribution,
stable keys, offline areas) are planned on top of it (sections 4.7, 4.9).

### 3.1 Valhalla on the same Poland extract (*measured*)

Valhalla 3.9.3 (the official `pyvalhalla` wheel), tiles built from the same
`poland-latest.osm.pbf` without admin or time-zone databases: **520 s wall,
967 s user, 13.1 GiB peak** (Wayfarer: 305 s, 607 s, 4.0 GiB), 895 tiles,
2.27 GB as a tar extract (level 0: 43 MB, level 1: 211 MB, level 2: 2.0 GB;
Wayfarer: 1.78 GB). The extract is memory-mapped, as our package is. Same ten
requests, same method as 2.3 (`probe.py`: page cache of the extract dropped
before each request, readahead off, `mincore` after; heap as the `RssAnon`
change), through the Python `Actor` in one process, default configuration,
`auto` and `pedestrian` costing, warm engine:

| Request | Valhalla: file MiB | Wayfarer: file MiB | Valhalla ms | Wayfarer ms |
|---|---|---|---|---|
| Drive Szczecin to the south-east, 812 km | 49.1 | 21.5 | 717 | 532 |
| Drive Gdańsk to Kraków, 598 km | 101.8 | 18.6 | 1,707 | 334 |
| Drive Warsaw to Wrocław, 377 km | 59.3 | 13.6 | 848 | 223 |
| Drive Białystok to Zielona Góra, 641 km | 40.7 | 18.4 | 570 | 282 |
| Drive Kraków to Zakopane, 106 km | 33.0 | 7.9 | 456 | 137 |
| Drive in Warsaw, 8 km | 18.7 | 4.2 | 259 | 93 |
| Walk in Kraków, 1 km | 1.9 | 2.3 | 40 | 63 |
| Walk Kraków to Wieliczka, 13 km | 16.0 | 6.3 | 312 | 144 |
| Matrix 8 × 8, Kraków, drive | 37.5 | 15.3 | 773 | 244 |
| Isochrone 15 min, Kraków, drive | 71.3 | 23.9 | 1,269 | 742 |

Times include faulting the pages in from a cloud disk, so they mostly measure
I/O; a compile ran beside some of the Wayfarer runs. Heap: Valhalla opens with
+13.5 MiB and no validation; the first drive keeps +27 MiB, the first matrix
+90 MiB and the first isochrone +29 MiB (label arrays it reserves and keeps,
`clear_reserved_memory: false`), and later requests keep nothing; after all
ten request kinds the process holds 199 MiB of heap, Python included.
Wayfarer 0.7.0 keeps +3–8 MiB per warm request but +950 MiB (Mobile) on its
first drive (1.2).

Reading:

- **Per request, Valhalla touches 2–5× more of its file** than Wayfarer on
  drives, matrices and isochrones, and about the same on a short walk. Its
  tiles hold whole road-class levels, and its search expands more (no exact
  potentials), so the "tiles stream well" advantage doesn't come with a
  smaller working set.
- **Valhalla's real advantage today is the first request**: nothing to
  build, nothing to validate, a bounded heap from the start. That is exactly
  what the sibling's stored potentials plus PG-1 to PG-5 give Wayfarer, with
  a smaller working set per request.
- Valhalla's build needs 3× our compile's memory for Poland, which matters
  for on-device or laptop compiles.

## 4. Design

### 4.1 Principles

1. **One mapped file, section-major.** Every section keeps its layout; a
   cell is one range per section (one per column for column-major ones).
   Nothing is copied into per-cell blobs on the device.
2. **Pages for reads, cells for bookkeeping.** The OS pages at 4 KiB and a
   request touches 2–25 MiB (2.3). Cells exist for what must be complete or
   tracked per unit: presence, validity, dirty memory, downloads.
3. **No first-use cost proportional to the package.** Every structure in 1.3
   is either stored (mapped), built per cell or per 1,024-id block on first
   touch, or found by a bounded walk.
4. **Validate where the bytes arrive, not where they are read.** Install and
   download verify hashes and structure once; queries trust verified bytes.
5. **Exactness and determinism unchanged.** Stored data must equal what the
   engine computes (format-3 section 3); paging never changes a result.

### 4.2 `CellDirectory` (id 321, optional, not IDENTITY)

Written by the compiler after the package sections, from `CchCellTree`. Layout
as format-3 section 6 reserves it (64 B per cell): tree node u32, level u16,
flags u16, node, edge, shared-info and shape-byte range starts (u64 each; ends
are the next cell's starts), a 16-byte blake3 of the cell's bytes, 8 zero
bytes. Choices this design makes:

- **Two levels.** Level 0: maximal subtrees of at most 2^15 nodes with
  consecutive siblings merged (530 cells on Poland). Level 1: subtrees of at
  most 2^18 nodes (70 cells). A level-1 entry's ranges cover its level-0
  children and the top nodes between them. A final pseudo-cell holds the
  global top (separators above level 1, unowned chains) and is always
  present.
- **The cell hash** is blake3 over the concatenation of the cell's ranges in
  table order (each section's slice, then the column slices). It is covered by
  the content hash and not the identity hash, like every derived section.
- **Sorted sparse lists** (`SimpleFrom`, `ComplexFirst`, `ConditionalEdges`,
  `BarrierNode`, `LoneInEdge`, `ExactShapeShared`, `NodeLatLngNodes`, …) are
  keyed by node, edge or shared id, so a cell's part is found by binary
  search; the directory doesn't store their indexes.
- **Node → cell** at query time: a per-1,024-node table of level-0 cell ids
  (u16), 21 KiB on Poland, built from the directory at open. A page of ids
  that straddles two cells maps to the cell of its first id plus a straddle
  flag; such pages are rare (one per cell boundary).
- **Size**: 34 KiB on Poland. Compile cost: hashing the package once more
  (it is already hashed per section), under a second.

A package without a directory opens whole, as today. A format-2 package
can't have one (no rank numbering).

*As built (PG-1, `feat/cell-directory`).* Each level tiles the ranks with
cells and *top runs* (the ranks between cells), so an entry's ends are the
next entry's starts within its level and the package's totals for the last;
the global top is the top runs of level 1, not a separate pseudo-cell. A
merged run of siblings names its first subtree and sets flag bit 1. The
hash covers the dense sections listed in `cell_directory::HASHED_SECTIONS`
plus the stored arcs. Node → cell is a binary search over the level's
entries (`CellDirectory::entry_of_node`, about ten comparisons on Poland);
the per-1,024-node table waits for PG-5, which is the first step that needs
it on a hot path. On Małopolskie: 49 cells and 33 top runs at level 0, 6
cells and 4 top runs at level 1; Monaco grows by 320 bytes.

### 4.3 Stored potentials, per cell

The sibling stores `CchFirstUp`, `CchUpHead` and `CchMetric` (POT 5, POT 6)
and maps them. With node id = rank they are indexed by node id, so a cell's
CCH data is one range of `CchFirstUp` and `CchUpHead`. As built
(`perf/stored-cch-potentials`), `CchMetric` is one section whose `param` is
a column bitmask, and each column stores up weights for all arcs, then down
weights. So a cell's data is two ranges per stored column, still contiguous
and page-granular. All three sections have optional presence, flags 0, and
come last in file order. The writer orders sections by id, so
`CellDirectory` (321) lands just before them; that is fine, it is 34 KiB and
nothing depends on its position. The structure checks are already functions
over node ranges (`cch::check_arcs_range`, `arcs_cover_edges`).
`check_arcs_range` also checks the chordal property: each head after the
first is in the parent's up list, found by binary search. The potential walk
and the customization's triangle loop rely on it to stay inside the lists.
So a per-cell check reads the up lists of the cell's ancestors, which are
the separator cells on its path to the root, already prefetched with the top
overlay. Under trusted open (4.4) all of this runs once at install. Without
a token it runs per cell, ancestors first. This design adds only:

- **Structure checks per cell**, not per section. POT 4's checks (up lists
  strictly ascending, heads above their own rank and below n, weights not
  NaN or negative, each head in the parent's up list) read a node's own
  list and its ancestors' lists, so they split by cell once the ancestor
  separators are checked; the top pseudo-cell is checked at open (23 MiB at T = 32 k, one
  column). This matters: a whole-section check reads 182 MiB of `CchUpHead`
  and 365 MiB of `CchMetric` on the first search.
- **Parent pointers derived per node** (`up_head[first_up[x]]`), as POT 4
  says; no per-cell array.
- **Warm-up prefetches the top overlay** (`madvise(WILLNEED)` on the top's
  ranges) instead of faulting the whole file.
- Own metrics stay whole-graph on Desktop. On Mobile the sibling bounds those
  requests by the stored metric times the floor factor, so no customization
  runs on a phone.

### 4.4 Validation: verify once, then trust

Today `open` reads 72 % of the file. Per-section lazy validation (sibling,
POT 2) moves that cost to the first request that touches each section, which
on Poland is still most of the file on the first drive. Per-cell lazy
validation would be worse for long routes (2.3: 226 cells, 730 MiB for one
drive). So:

1. **`RoutingPackage::verify` returns a `Verified` token**: the content hash,
   the file's length and modification time, and the engine version that
   checked it. Verify hashes every section, runs every structure check and
   checks the directory's cell hashes. It costs what an open costs today plus
   hashing (seconds on Poland), once, at install, on a background thread.
2. **`open` takes `validation: full | trusted(token)`** (C ABI 2 open
   options: `"validation": {"trusted": "<token>"}`). Trusted checks the
   header, the table, the directory, the top pseudo-cell, and that the token
   matches the file; nothing else. Open becomes O(cells).
3. **A streamed cell is verified on arrival** (hash against the directory,
   then the per-cell structure checks of 4.3 and the per-range checks below),
   and only then marked present.
4. **Untrusted opens** keep full validation (desktop tools, files from
   elsewhere), or per-section lazy validation as the sibling builds it.
5. **Per-range checks.** `validate` is split into range-local checks (a node
   range's adjacency offsets ascend, its edges' targets are below n, twins
   agree, chain marks hold, etc.) and global ones (counts, sorted lists,
   cross-section consistency). Steps 1 and 3 run the same code over different
   ranges.

Safety argument: verified bytes are bytes the engine itself checked; the file
lives in the app's private storage, and a change to it changes its
modification time, which voids the token. Without the checks a corrupt file
can still only panic (searches use checked indexing; the C ABI catches
panics), except in the customization's unsafe code, which never runs on a
stored topology that failed its checks.

### 4.5 Cell-local first-use structures

- **Derived columns, paged.** A derived column is a pure function of each
  edge's stored attributes and the costing options (`columns.rs`). Instead of
  a whole 8 B-per-edge column, keep a `PagedSlots`-style array of 1,024-edge
  pages computed on first touch. The strict destination-only column becomes
  the sibling's bit mask, read per page. The potential factor `r = min derived
  / base` must stay global for consistency, so it can't be found by a scan:
  either derive it from the costing algebra (option multipliers are known
  bounds), or store per-package minima for the option families in
  `PackageParams` at compile time. Decision D5.
- **Destination pockets by a bounded walk.** A pocket is the connected set of
  destination-only edges around an endpoint candidate; find it by a
  breadth-first walk from the candidate at request time (pockets are small:
  a private estate, a car park), with a size cap that falls back to the
  relaxed column. No union-find over every node.
- **Edge-id lookup** stays lazy and whole (it only serves requests naming
  edge ids, which stable references replace in 1.x).
- **Complex automata** stay as they are (proportional to restrictions, not
  edges).

### 4.6 A dirty-memory budget

Mapped pages are clean: iOS and Android reclaim them under pressure without
killing the app. Dirty memory is what gets an app killed. One open option,
`memoryBudgetBytes` (Mobile default 64 MiB), caps together: pooled search
pages (`kept_search_page_bytes` today), derived-column pages, own metrics,
destination pockets and automata. Each charge is tagged with its level-0
cell (or "global"); when the total passes the budget, the least recently
used cell's pages go first, then whole structures. A request that can't fit
under the budget alone still runs (the budget bounds what is *kept*), and
`PotentialStats`/a new `memory_stats()` reports the split.

### 4.7 Streaming cells (REG-9)

A device can hold a **sparse copy** of the package: a file of the full length
whose holes are cells it hasn't downloaded (APFS, ext4 and F2FS support
sparse files). The **base** download is the header, the table, the directory,
the top pseudo-cell, the global sections and the stored-potential top overlay;
each **cell blob** is that cell's ranges, written into place and verified on
arrival (4.4). A presence bitmap (one bit per cell, in app storage) says what
is there.

- **Correctness needs presence checks at cell granularity.** Reading a hole
  returns zeros, which would be wrong answers, not errors. The search checks
  a node's cell when it first labels a node of a new cell (the 21 KiB table of
  4.2), and a request that needs an absent cell fails with `region_missing`
  (the error code format 3 reserved) naming the cells, or, when a fetcher is
  configured, waits for them.
- **Area downloads work at once**: "Kraków offline" is the cells whose
  ranges intersect the area plus a margin, plus the base.
- **Corridors don't, yet**: a long drive's search reaches about 180 of 530
  cells (2.3), so "download the route" is half of Poland. It becomes cheap
  with the portal overlay (REG-5b): the search runs on the overlay plus the
  two end cells, and leg building needs only the path's edges in the middle
  cells. Since the leg builder knows those edge ids before it reads them, it
  can fetch their pages by HTTP range requests verified with blake3's
  streaming verification (bao) against the section hashes the table already
  holds.
- **Base size today**: the global sections are 168 MiB (2.1), too much for a
  base. 4.8 shrinks them.
- **Updates**: a rebuild with a free dissection moves cell boundaries, so a
  new version means new cells. Coarse fixed containers (4.9) keep most cells
  stable across rebuilds when only some containers' data changed.

### 4.8 Global sections

- **Request grid** (`GridEntries` 79.7 MiB, `GridBlockCellStart` 18.8 MiB):
  already sorted by lattice block. For paging it is fine as is (a request
  touches 13 pages of it, 2.3). For streaming, add per-cell block ranges to
  the directory's flags or a small `CellGridBlocks` side table, so a cell's
  blob carries the grid entries of the blocks its nodes occupy; blocks on a
  cell border appear in the base.
- **Attribute classes** (`AttrClassBytes` 46.9 MiB, `AttrClassStart64`
  4.1 MiB): a global dictionary. Paging touches 263 of 12,006 pages per long
  drive. For streaming, either keep it in the base (47 MiB, compresses well),
  or renumber classes by first use in cell order so each cell's classes are a
  contiguous range plus a shared head of common classes. Decision D7; measure
  the shared head first.

### 4.9 Cross-region portals and coarse containers

The paged package and the region bundles (REG-5a) meet in two places:

- **A region is a package; cells are inside it.** A bundle of regions
  (independent compiles, portals named by stable references) gets paging for
  free per member. The potential-guided cross-region search (regions.md 4.2 b)
  needs each member's potentials only at portal nodes and along the corridor,
  which is the same "top overlay plus touched cells" set.
- **Coarse containers for stable keys.** A tiled compile (format-3 8.5)
  forces container borders into the top separator; containers are then
  independent download and update units with fixed keys (a voivodeship, or
  a 1° square snapped to a min cut), and cells inside them are stable unless
  that container's data changed. This is the grid-tile benefit without grid
  cells for search. It is a compile change and belongs to REG-5a/REG-7.

## 5. Expected numbers (Poland on a phone, *estimated*)

With the sibling's stored potentials (one column), the strict column mask and
floor-scaled metrics, plus steps PG-1 to PG-4 of section 6:

| | 0.7.0 (*measured*) | After this plan (*estimated*) | From |
|---|---|---|---|
| Open | 0.4–1.1 s, 1,284 MiB read | under 10 ms, under 30 MiB read (header, table, directory, top pseudo-cell check) | 2.2, 4.4 |
| First drive, file pages | 205–902 MiB | 20–45 MiB (graph pages 2–25 + potentials 3–20) | 2.3 |
| First drive, heap | +950 MiB kept (Mobile) | under 64 MiB kept (budget), a few MiB of search pages | 4.6, sibling |
| First walk | +366 MiB | the walking column's metric mapped (if stored) or floor-scaled: no heap | 4.3 |
| Warm drive | 21–75 ms | +10–30 % for the cell checks and paged derived columns (to measure) | regions.md 4.5 |
| Resident, steady | about 1–1.5 GiB | tens of MiB of evictable page cache plus the budget | |
| Package size | 1,785 MiB | +628 MiB with topology and one stored column (POT 4), +34 KiB directory | POT 4 |

The package grows by a third with stored potentials; that is the price of no
customization on the device, and the sibling's POT 4 decision. Storing the
topology alone (+263 MiB) and customizing the drive column at first use is
the smaller-download alternative; it brings back about 365 MiB of heap and
about 3 s per first route, so it is not the phone default.

## 6. Work plan

Steps in order. "Sibling" items belong to the open-memory lane and are
prerequisites, not part of this one. Branch
names follow the project rule (no `claude/` prefix).

| # | Step | Branch | Size | Depends on | What it changes |
|---|---|---|---|---|---|
| S1 | Strict drive column as a bit mask over the stored column | `perf/strict-column-mask` (sibling) | S | | −205 MiB first-drive heap |
| S2 | Stored CCH topology, mapped (POT 5) | sibling | M | | −343 MiB heap, no topology build |
| S3 | Stored CCH metrics, mapped (POT 6) | sibling | M | S2 | −365 MiB per column, no customization |
| S4 | Lazy per-section open validation (POT 2, OM-11), topology and pool diet (OM-4, OM-6), floor-scaled metrics on Mobile | sibling | M | | open no longer reads 72 % of the file |
| PG-0 | This design as `docs/design/paged-package.md`, roadmap rows for REG-13 and REG-9 updated | `docs/paged-package` | S | review of this document | none |
| PG-1 | `CellDirectory` (id 321): compiler writes two levels from `CchCellTree`; per-cell hashes; reader parses it; `wayfarer info` lists cells; node → cell table at open | `feat/cell-directory` | M | | +34 KiB per Poland package; Monaco and Kraków goldens re-recorded (content hash only, identity unchanged) |
| PG-2 | Range-local validation: split `validate` into per-range and global checks, same results; per-cell structure checks of stored potentials | `refactor/range-validation` | M | PG-1 (S2/S3 for the potential checks) | none (same accept/refuse set; fuzz targets extended) |
| PG-3 | Verify once, trusted open: `verify` returns a token; `open` takes `validation: trusted`; C ABI 2 open option; service and CLI use it after install | `feat/trusted-open` | M | PG-1, PG-2 | open becomes O(cells) on a verified package |
| PG-4 | Cell-local first use: derived columns paged by 1,024 edges and costed on first touch, global potential factor from the costing algebra or `PackageParams`, destination pockets by a bounded walk | `perf/paged-derived-columns`, `perf/pocket-walk` | L (two PRs) | S1 | no first request scans every edge |
| PG-5 | Dirty-memory budget: `memoryBudgetBytes`, per-cell charge tags, LRU eviction, `memory_stats()` | `feat/memory-budget` | M | PG-1, PG-4 | Mobile keeps under 64 MiB by default |
| PG-6 | Probe and gates in the repo: `examples/paged_probe` (mincore pages and heap per request); CI asserts on Małopolskie (first drive heap and file pages under a bound) | `test/paged-probe` | S | | catches regressions; Poland runs on cloud machines only |
| PG-7 | Presence and sparse packages: presence bitmap, cell checks in the search, `region_missing` with cell ids, a `CellSource` trait for fetchers | `feat/cell-presence` | L | PG-1, PG-3 | streaming groundwork (REG-9a) |
| PG-8 | Streamable global sections: per-cell grid block ranges; attribute classes renumbered by cell or kept in the base (after measuring) | `feat/cell-grid-blocks` | M | PG-7 | base download from 168 MiB to tens of MiB |
| PG-9 | Area downloads: cell selection by polygon plus margin, blob layout, version manager and disk quota (REG-9b) | `feat/cell-download` | L | PG-7, PG-8 | offline areas |
| PG-10 | Corridors and stable keys: portal overlay (REG-5b) for search over absent middle cells, verified range reads for leg building, tiled compiles with coarse containers (REG-5a/REG-7) | later | XL | REG-5a/b | cross-country streaming, stable cell keys across rebuilds |

**What eliminates the first-route and load footprint**: S1 to S4 plus PG-1 to
PG-4. PG-5 makes it safe to leave running on a phone; PG-6 keeps it from
regressing. PG-7 onward is streaming.

**Measurement for each step**: Monaco and Kraków byte-identical checks and
the test suite on every PR (project rule); Poland open, first-route and
per-request page numbers with `pagedtool`/`paged_probe` on a cloud machine
for PG-1, PG-3, PG-4 and PG-5 only; no hour-long runs on tony-pc.

## 7. Decisions

The build follows each recommendation unless a step's review changes it.

| # | Question | Recommendation |
|---|---|---|
| D1 | Search on dissection cells, distribute with optional coarse fixed containers; no lat/lng grid tiles for the search | Yes (sections 2.4, 3) |
| D2 | Verify once at install and trust after, instead of validating cells lazily per query | Yes: per-cell lazy validation reads 17–34× more than a request touches (2.3) |
| D3 | Cell levels: 2^15 nodes (level 0) and 2^18 (level 1) | Yes; revisit after PG-6 measures budgets |
| D4 | Directory written by default in 1.x packages (34 KiB on Poland) | Yes: no cost, and it is derived data outside the identity hash |
| D5 | Potential factor for paged derived columns: from the costing algebra, or stored per option family in `PackageParams` | Costing algebra first; store only if it proves too loose on the gate |
| D6 | Mobile dirty-memory default | 64 MiB |
| D7 | Attribute classes for streaming: in the base or per cell | Measure the shared head of classes first (PG-8) |
| D8 | Streaming corridors waits for the portal overlay (REG-5b); area downloads first | Yes |

## 8. Risks

| Risk | Mitigation |
|---|---|
| Trusted open on a file changed after verify | Token binds content hash, length and mtime; a mismatch falls back to full validation; checked indexing turns remaining corruption into a caught panic |
| Paged derived columns slow warm requests | Same two-load read as `PagedSlots` (measured a few percent for potential slots in REG-12); Desktop can keep dense columns for small packages |
| A global potential factor from the costing algebra is too loose | Slower searches, still exact; then store per-family minima (D5) |
| Bounded pocket walk misses a huge pocket | Cap with fallback to the relaxed column, which is today's behaviour for unreachable pockets |
| Sparse files and holes read as zeros | Presence checked per cell before any read of that cell (PG-7); the leg builder only reads present cells or verified ranges |
| Free dissection moves cells between versions | Whole-package updates until coarse containers (PG-10) |
| Overlap with the sibling lane | Sibling owns S1 to S4 (whole-package stored potentials and lazy per-section validation); this lane starts at PG-1, and PG-2/PG-3 reuse the sibling's check code |

## Appendix: how the numbers were taken

- Machine: 4 vCPU, 15 GiB, Linux 6.18, Rust 1.99.1 release builds of
  `main` at `92f32a7`, default allocator in the tool, mimalloc in the CLI.
- Compiles: `wayfarer compile poland-latest.osm.pbf -o pl3.mrt --country PL`
  (305 s wall, 607 s user, 3.99 GiB max RSS) and the same with
  `--package-format 2` (313 s, 4.01 GiB).
- `pagedtool` (a scratch crate outside the repository, path
  dependencies on the workspace):
  - `cells`: classifies each section by length as dense per node, edge or
    shared info (with columns), shape bytes, or not cell-indexed; cuts cells
    from `CchCellTree`; rebuilds the CCH up-topology with rank = node id
    (the engine's algorithm, arc count matches format-3.md 8.4); counts arcs
    and elimination paths by cell.
  - `touch`: opens with the Mobile profile, runs every request once (cold
    engine), then again (warm engine), each time after dropping the file's
    pages; maps resident pages to sections and dense ranges to cells.
  - `cuts`: crossing edges for lat/lng grids (positions from
    `NodeXyzFixed`) and Hilbert id blocks.
- Raw outputs: `pl3_cells.txt`, `pl3_touch_mobile.txt`,
  `pl2_touch_mobile.txt`, `cuts.txt`, kept with the tool.
- Not measured: anything on a phone, flash latency, the paged derived
  columns' warm cost, stored potentials' real page touches (estimated from
  the closure), Germany.
