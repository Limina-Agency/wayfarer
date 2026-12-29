# Package format 3

Status: released in 0.5 (Anton, 2026-11-24): a compile writes format 3 by
default, and the engine reads formats 2 and 3. All seven steps of section 12
are done (the tagged table, both hashes, `PackageParams`, retired reserved
sections, implied ids; `ProfileSlots` and the u16 masks; versioned
attribute-class records; `RegionInfo`, `NodeSourceId` and `contentHash` on
the wire; node id = CCH rank with chains per cell and `CchCellTree`; u64
byte offsets, the lattice request grid and u32 cost tuple rows; the release).
The draft revisions 1 to 6 that development builds wrote are refused.
Off-road terrain stays out of format 3 (`format-4.md`). Written against
`main` at `5cb573c` (format 2, tile-ready ids). Format 3 is the one
package-format bump before 1.0 (roadmap 7.12; it shipped earlier than the
0.12 to 0.39 window first planned) and is frozen at 0.90.
Every 1.x engine must read every package a 1.x compiler writes, so whatever
format 3 leaves out has to arrive in 1.x as an optional section or not at all.

Roadmap items covered: REG-3 (section table, region identity, hashes,
reserved ids), REG-11 (global lattice), REG-13's hook (cell-major
numbering), the format-3 rows of FEAT-P1/P2 (profile slots, wider masks),
FEAT-G4b and W4 (versioned `LegAttrs`), and the width limits found by the
Poland and Germany compiles (item 6 of the compile analysis' summary). Decisions D5 and
D12 of the work plan and the new decisions this design raises are confirmed
as recommended (section 13).

The analyses cited by name (regions, compile, features, profiles, terrain and
performance, November 2026) are project notes kept outside the repository.
Numbers marked *measured* come from a Małopolskie compile of `main` at
`5cb573c` on a 4-core cloud machine for this document (184,954,112 bytes,
1,069,327 nodes, 2,570,724 edges, 1,287,853 shared infos); the rest say what
they are taken from.

## 0. Summary

1. **A tagged section table.** Each entry carries a stable id, a parameter,
   REQUIRED and IDENTITY flags, an element size, offset, length and blake3.
   A reader skips an unknown section unless it is REQUIRED. New optional
   sections (portals, cell directory, stored potentials, feature content)
   then land in 1.x releases without a format bump. Off-road terrain is not
   in format 3; its layouts are drafted in `format-4.md`. The table may
   sit after the sections, so the compiler can stream sections straight
   into the file.
2. **Two hashes.** The *identity hash* covers the header and the entries
   flagged IDENTITY (not their offsets) and is what overlay sets, results
   and bundle indexes bind to; it keeps the name `datasetHash`. The *content
   hash* is today's root checksum over everything, for downloads and caches.
   Adding an optional section to a package keeps its identity. Any reader can
   compute the identity hash, including over sections it doesn't know.
3. **What else the bump carries** (layout changes and new mandatory
   sections only; content waits for optional sections): a
   profile slot table instead of the six fixed header slots, u16 access and
   restriction masks, `LegAttrs` records that tolerate newer and older
   field lists, a binary `PackageParams` section for everything a query
   reads that lives in the JSON metadata today, a required `RegionInfo`,
   the OSM node id of every node (needed by stable references, API-5), u64
   offsets where u32 runs out at continental scale, a sparse request grid on
   a global lattice, and implied ids. Net size on Małopolskie: **−9.0 MB
   (−4.9 %)** with the numbering of item 4, −4.8 MB without it.
4. **Numbering: node id = CCH rank, with chains eliminated per cell.**
   *Measured* on Małopolskie: ranking each degree ≤ 2 node at the start of
   the dissection subtree that owns it gives **exactly the same CCH arcs
   (3,694,694) and the same elimination tree (height 523)** as today's
   order, so the potentials are unchanged, and every subtree of the
   dissection becomes one contiguous range of ranks. Numbering nodes by that
   rank makes every cell, at every level, a contiguous range in every
   per-node, per-edge and per-rank section, drops `CchRank`, and keeps
   locality (99.83 % of edges join nodes less than 2^15 ids apart; Hilbert
   order today: 99.68 %). The cell size is chosen when a `CellDirectory` is
   written in 1.x, not at the bump. Tile-ready ids stay as the input
   numbering that makes the dissection, and so the final ids, independent of
   build order; a tiled compile forces its tile borders to the top of the
   dissection (section 8).
5. **A global lattice** in ticks of 1/120″ anchored at 0°, 0° for the
   request grid and any later raster (the terrain grids of `format-4.md`),
   so two regions' grids tile exactly and ties break on global cell indexes
   (section 9).
6. **Reserved ids** with layouts sketched for portals, node ownership,
   cliques, bounds, component portals, region neighbours, the cell tree, the
   cell directory and stored potentials, and for the feature lane's content
   sections (section 6). `CchCellTree` is written from format 3 on (0.3 MB).
7. **Policy for 1.x:** a 1.x compiler writes no REQUIRED section a 1.0
   engine doesn't know, unless the compile request asks for a feature that
   needs one; such packages say which engine they need. That keeps "every
   1.x engine reads every package a 1.x compiler writes" true by default.

## 1. What format 2 can't do

From `wayfarer-package/src/format.rs`:

- **The table is positional and closed.** `SECTION_COUNT` is 94, the header
  must list exactly that many (`parse_header`, "unexpected section count"),
  and an entry is `offset u64, len u64, blake3 [32]` with no id, element size
  or flags. Every new section is a format bump.
- **The file must end where the table says**, reserved sections must be empty
  or zero (`validate`, `RESERVED_ZERO_SECTIONS`), and `LegAttrs` is decoded
  strictly (`codec::from_slice` rejects trailing bytes), so neither a section
  nor a field can be added.
- **Unknown header layout flags are ignored**, not refused (`parse_header`
  reads only `LAYOUT_NODE_E7_DERIVED`), so a package can't tell an older
  engine that it needs something the engine lacks (bug 18 in
  the features analysis).
- **The dataset hash is the root checksum** over the header and the table, so
  it covers every section: adding a DEM grid to a package would change the
  hash overlay sets are bound to.
- **Six profile slots are fixed in the header** (`PROFILE_SLOTS`,
  `HEADER_PROFILE_COLUMNS`, `HEADER_HEURISTIC`), the per-edge access byte has
  one bit per slot, and slot 0 (`Default`) duplicates `Wheeled`. There is no
  room for a bicycle slot.
- **Things a query reads live in the JSON metadata:** the costing model
  version (`with_runtime` refuses a newer one) and the SAR minimum factors
  (`RouteSarCapability::with_package_data`). The same JSON records build-order
  details such as which ways quality warnings cite first (tile-ready ids PR),
  so it can't be what identifies a package.
- **No OSM node ids.** The road graph has `source_node_id` per node, but no
  section stores it: `NodeIdDelta` holds the road graph's own node ids, which
  since tile-ready ids are `0..n`. A stable reference (`way, from node, to
  node`, roadmap 5.4) can't be resolved from a package today.
- **Twelve reserved sections** carry format 1's landmark slots: six of them
  hold zeros sized by node count (1.2 MB on Małopolskie, *measured*).
- **Ids that are positions are stored anyway.** Since tile-ready ids, `EdgeId`
  is `0..edge_count` and `NodeIdDelta` is `0..node_count` (*measured*:
  identical to the index on Małopolskie): 14.6 MB, 7.9 % of the package.

## 2. File layout

### 2.1 Header (256 bytes, little endian)

| Offset | Size | Field | Format 2 |
|---|---|---|---|
| 0 | 8 | magic `MRRPKG\0\x01` | same |
| 8 | 4 | format version, `3` | same place, so a format-2 engine refuses with `TooNew` before reading anything else |
| 12 | 4 | table entry count | was the fixed section count |
| 16 | 8 | table offset (64-aligned) | new; format 2's table always followed the header |
| 24 | 48 | node, edge, shared info, simple restriction, complex restriction and column counts, u64 each | same counts, moved by 8 bytes |
| 72 | 8 | layout flags: bit 0 node E7 positions derived from `NodeXyzFixed`, bit 1 nodes numbered by rank (section 8), bit 2 packed edges (`packed-edges.md`); every other bit must be zero | an unknown bit now refuses the package (`TooNew`) instead of being ignored |
| 80 | 8 | edge id base | same |
| 88 | 136 | zero | the profile columns, heuristics and format 1's landmark count move out |
| 224 | 32 | root checksum (the content hash, section 4) | was at 152 |

The profile columns and heuristic costs move to `ProfileSlots` (section 5.1). A
reader checks that the zero bytes are zero, so equal packages have equal
bytes.

### 2.2 Section table

`entry count × 64` bytes at the table offset:

| Offset | Size | Field |
|---|---|---|
| 0 | 4 | `id`: a stable section id (section 6) |
| 4 | 4 | `param`: what the section's spec says (a column index for per-column sections, the record revision for `AttrClassBytes`); zero otherwise |
| 8 | 4 | `flags`: bit 0 REQUIRED, bit 1 IDENTITY; other bits zero |
| 12 | 4 | `elem`: element size in bytes (1 for byte pools and JSON) |
| 16 | 8 | offset (64-aligned) |
| 24 | 8 | length (a multiple of `elem`) |
| 32 | 32 | blake3 of the section's bytes |

Rules a reader checks at open:

- Entries are sorted by `(id, param)`, strictly; no duplicates. At most
  4,096 entries (a hostile table can't make open allocate much).
- Sections and the table don't overlap each other or the header, start on
  64-byte boundaries, and lie inside the file. Between them there is only
  zero padding to the next 64-byte boundary, and the file ends at the last
  one's end rounded up to 64. Sections may be in any order in the file; the
  table may follow them.
- For an id the reader knows: `elem` and `flags` equal the reader's
  registry entry for that id (a package can't drop IDENTITY from a graph
  section to make two different graphs share an identity hash), `param` is
  valid for that id, and the length passes the structural checks it passes
  today.
- For an id it doesn't know: REQUIRED refuses the package with `TooNew`
  naming the id ("this package needs section 517, which this build doesn't
  read; update this app"). Otherwise the section is skipped; `wayfarer info`
  lists it under `unknownSections` with its id, param and length.
- Each known id has a presence rule: *mandatory* (every format-3 package
  has it), *conditional* (present exactly when a count or flag says so, as
  `NodeLatE7` today) or *optional* (may be absent). A missing mandatory
  section, or one present against its rule, is invalid.

**Why the table may come last.** Today's writer either keeps every section in
memory until the end or spills them to a scratch file and copies them into
place (`PackageWriter::spilling`), because the table at offset 256 needs
every length first. With a table offset in the header, the compiler can
write each section into the output file as soon as it is built and append the
table, which saves one full copy of the package (2 GB for Poland) and the
spill file (item 6 of the compile analysis' ranked improvements). The order in the
file must still be a deterministic function of the input, so the compiler
writes sections in a fixed program order, never in the order parallel work
finishes. A reader maps the file anyway, so a table at the end costs it
nothing.

### 2.3 Open and verify

`open` reads the header and the table, checks the root checksum, the
entries, and each known section's structure as today; it hashes no section.
`verify` also hashes every section, known or not, and checks the padding.
Lazy, per-cell validation (REG-13, 1.x) changes `open`, not the format.

## 3. Flags: what REQUIRED and IDENTITY mean

**REQUIRED (must understand).** Set when an engine that ignores the section
would misread another section or answer a request wrongly. Examples: the
profile slot table (it says what the access bits mean), `PackageParams`,
`RegionInfo`. Not set when an engine that ignores the section answers every
request exactly as it would for a package compiled without that section's
feature. Examples: a DEM grid (an engine without terrain-aware legs never
reads it), stored potentials (derived data), barrier lines, conditional turn
restrictions (an engine that doesn't know them ignores `restriction:conditional`
anyway, as every engine does today), `NodeOwner` (a bundle member opened on
its own routes over its halo, which holds real roads compiled with the same
rules). A section that changes how a *known* section is read is always
REQUIRED; if a later feature needs a new encoding of an existing section,
it is a new REQUIRED id, not a new meaning of an old one.

**IDENTITY.** Set on every section that defines the graph, its ids, its
costs and what a request that uses no optional feature returns: nodes, edges,
shared infos, shapes, costs, restrictions, the request (snapping) sections,
the attribute classes, `ProfileSlots`, `PackageParams`, `RegionInfo`,
`NodeSourceId`. Not set on the JSON metadata, on derived data (cell tree,
cell directory, stored potentials, in-edge index) and on content sections
that only feed features a request asks for (DEM, barriers, land cover).
`SegmentElevation` (512) is IDENTITY although it is optional: the bicycle and
truck costs read it without being asked (`wayfarer_costing::GradeSpeeds`), so
it changes plain answers and the identity hash follows the terrain. The rule: two packages with the same identity hash give every id the
same meaning and every plain request the same answer; a request that uses an
optional feature may differ, so result caches key on the content hash.

Derived sections must be bit-identical to what an engine would compute from
the identity sections (a stored metric equals the customized one). That is
what lets them stay out of the identity hash. An engine that finds one wrong
(lazily, when it touches it) reports `package_invalid`.

Every mandatory format-3 section is flagged REQUIRED and, where the list
above says so, IDENTITY. Every format-3 reader knows them, so the REQUIRED
flag changes nothing for them, but it keeps the flags truthful for tools. If
`CchRank` stays (section 8.3), it is IDENTITY: the node order decides which of two
equal-cost paths a search returns.

**One id, one layout.** An id means one layout for as long as format 3 is
read. When the bump changes a format-2 section's layout, the section gets a
new id and the old id is retired (never reused).

**Experimental ids** (`0x8000_0000` and up) are for sections behind
`experimental-*` features. They are never REQUIRED and a release compiler
never writes them by default.

## 4. The two hashes

- **Content hash** = today's root checksum: blake3 over the 256-byte header
  with the checksum field zeroed, then the table. It covers every section
  through the entries' blake3 and every offset. Used for downloads, `verify`,
  caches of results, and to tell two files apart.
- **Identity hash** = blake3 over
  `"wayfarer.package.identity.3"` (a domain tag), then the header with the
  table entry count, the table offset and the root checksum zeroed (the
  entry count changes when a non-identity section is added), then, for
  every entry flagged
  IDENTITY in table order, its `id, param, flags, elem, length, blake3`
  (56 bytes, no offset). Offsets are left out so that adding, removing or
  moving a non-identity section (an install step that appends stored
  potentials on a phone, a tool that strips the DEM) keeps the identity.
  Unknown IDENTITY sections are included, so every reader computes the same
  value.

Neither is stored; both come from the header and the table at open, which
open reads anyway.

Names on the wire and in the C ABI: `datasetHash` becomes the identity hash
(it keeps its role: what overlay sets bind to, the `revision` the C ABI
reports), and `contentHash` is added. For a format-2 package both are the
root checksum, so nothing that binds to today's packages breaks. `verify`
and `info` print both.

*As built (draft revision 4).* `contentHash` sits beside `datasetHash` in
the C ABI's `wayfarer_info` and `wayfarer_verify` results, in the compile
result (`CompileResult`, `schema/compile-result.json`) and as
`packageContentHash` in the CLI host protocol's `complete` event. Route
results keep `revision`, the dataset hash.

## 5. Sections the bump adds or changes

### 5.1 `ProfileSlots` (id 128, mandatory, REQUIRED, IDENTITY)

One 32-byte entry per profile slot, at most 16; the entry's index is the
slot's bit in every access and restriction mask.

| Offset | Size | Field |
|---|---|---|
| 0 | 2 | profile code: 1 wheeled, 2 tracked, 3 emergency, 4 on foot, 5 legged, 6 bicycle, 7 HGV (the truck profile); reserved 8 motorcycle, 9 bus; `0x8000` and up private |
| 2 | 2 | flags, zero |
| 4 | 4 | stored column, or `u32::MAX` when the engine derives the profile's costs (as `NO_COLUMN` today) |
| 8 | 8 | heuristic cost per metre (f64), as `HEADER_HEURISTIC` today |
| 16 | 16 | zero |

`Default` is no longer a slot: it is the API's alias of `wheeled` (it is
"routed and costed exactly as `Wheeled`", and Małopolskie stores both on
column 0, *measured*). A request for a profile the package has no slot for is
refused with a typed error. An engine keeps a slot whose profile code it
doesn't know and never matches it, so a 1.x compiler can add a bicycle, HGV
or motorcycle slot and older engines still read the package, as long as the
masks have a free bit: hence u16, with 5 of its 16 bits used by a default
package (7 with the bicycle and truck slots).

As built: `EdgeAccess` also carries format 2's two SAR bits (physically
drivable, against a vehicle one-way), in its top two bits (14 and 15), so a
package has at most 14 slots. The other masks could hold 16, but one slot
count numbers them all. A compile writes the five slots in code order
(wheeled, tracked, emergency, on foot, legged: bits 0 to 4), and the
compiler, which builds every mask in format 2's bits, moves each down one
and drops `Default`'s, which always equals `Wheeled`'s.

The bicycle (code 6) and truck (code 7, HGV) slots follow, at bits 5 and 6,
only in a package compiled with the matching attribute group (`--attributes
bicycle`, `truck` or `all`), whose attributes their costs read: a package
without them is the same bytes as before those profiles, and an engine
refuses a bicycle or truck request there with `ImpossibleMobilityProfile`.
The compiler builds their access in build bits 6 and 7 (bicycle from the OSM
bicycle mode, `bicycle=dismount` ways walked; truck from the HGV mode and the
`hgv` tag) and drops those bits from every mask, the metadata's mode union
and its access-mask tally when their slot isn't written. Neither stores a
cost column: the engine derives their costs (per request, from the
`bicycle` and `truck` costing options: bicycle type and speed, how much to
use roads; truck dimensions, weight, axle load and hazardous load, which
close the roads whose limits they exceed).

### 5.2 u16 masks (new ids, old ids retired)

| Section | Format 2 | Format 3 | Małopolskie cost (*measured* counts) |
|---|---|---|---|
| `EdgeAccess` (was `EdgeProfileAccess`) | u8 per edge | u16 per edge | +2,570,724 B |
| `NodeReachSaturated` | u8 per node | u16 per node | +1,069,327 B |
| `SimpleMask`, `ComplexMask` | u8 per restriction | u16 | +3,454 B |
| `BarrierAccess` | u16: closed u8, gate u8 | u32: closed u16, gate u16 | +37,412 B |

Total +3.7 MB (+2.0 %); about +39 MB on Poland at the same per-edge rate.
This is the feature lane's recommendation (the profiles analysis,
P1); a u8 with bicycle in the freed `Default` bit would cost nothing but
leave no room for HGV, motorcycle or bus access without a format 4.

### 5.3 Versioned `LegAttrs` (id 57 `AttrClassBytes`, `param` = revision)

Each attribute class's record is the correlation part (varint length, then
its bytes) and the leg part (`LegAttrs` in `crate::codec`). Format 3 keeps
that encoding and changes the decode rules:

- The entry's `param` is the `LegAttrs` revision the compiler wrote. Format
  3 starts at revision 1: today's field list, frozen in the format spec as a
  numbered table (field index, name, type), not as "whatever the Rust struct
  is".
- Fields are only ever appended, each with a default (`None`, `false`, empty).
  A reader of revision r decodes its fields from a newer record and ignores
  the bytes after them (each record's end is known from `AttrClassStart`); a
  reader of a newer revision fills the fields an older record lacks with
  their defaults. A record shorter than its revision's field list is invalid,
  so corruption is still caught.
- Enum fields (`road_type`, `directional_access`, `hierarchy_tier`) decode an
  unknown code to a documented fallback (`RoadType::Other`, or the most
  general value of the enum), not an error.
- The correlation part follows the same rule (append only, trailing bytes
  ignored).
- A field that changes the meaning of an existing one can't be appended; it
  needs a REQUIRED section (section 3).

With this, `maxlength`, `hazmat`, cycleway infrastructure, `dismount`
(FEAT-P1, P2) and anything else per attribute class land in 1.x without a
bump, and don't have to be ready for the format-3 release.

As built (draft revision 3, `LEG_ATTRS_REVISION` = 2):

- The `AttrClassBytes` entry's `param` is the revision; 0 is invalid in
  format 3, and the section appears once whatever its revision. A newer
  revision than the reader's is not `TooNew`: it is read as above. A
  format-2 package has no `param` and holds exactly revision 1's fields, and
  its records must still end after them.
- The leg part is encoded as `crate::codec` (bincode 1's varint format)
  writes a struct: the fields in index order, with no framing. An enum is its
  variant index as a varint, `Option` a byte 0 or 1 then the value, a `Vec` a
  varint count then the elements. String fields hold an id in the request
  string table. `request::decode_leg_attrs` reads any revision, and
  `request::LEG_ATTRS_FIELDS` counts each revision's fields; a test fails
  when a field is added without a new revision.
- Fallbacks for unknown enum codes: `road_type` reads `other`,
  `directional_access` reads `both`, and `hierarchy_tier` reads no tier.
- Revision 1's leg fields:

| Index | Field | Type |
|---|---|---|
| 0 | `road_type` | `RoadType` |
| 1 | `directional_access` | `DirectionalAccess` |
| 2 | `highway` | `Option<u32>` |
| 3 | `name` | `Option<u32>` |
| 4 | `ref_name` | `Option<u32>` |
| 5 | `route_refs` | `Vec<u32>` |
| 6 | `access` | `Option<u32>` |
| 7 | `service` | `Option<u32>` |
| 8 | `surface` | `Option<u32>` |
| 9 | `tracktype` | `Option<u32>` |
| 10 | `smoothness` | `Option<u32>` |
| 11 | `maxspeed_kph` | `Option<f32>` |
| 12 | `maxspeed_forward_kph` | `Option<f32>` |
| 13 | `maxspeed_backward_kph` | `Option<f32>` |
| 14 | `hgv_maxspeed_kph` | `Option<f32>` |
| 15 | `max_height_cm` | `Option<u16>` |
| 16 | `max_width_cm` | `Option<u16>` |
| 17 | `physical_width_cm` | `Option<u16>` |
| 18 | `max_weight_kg` | `Option<u32>` |
| 19 | `max_axle_load_kg` | `Option<u32>` |
| 20 | `incline_percent` | `Option<i8>` |
| 21 | `is_4wd_only` | `bool` |
| 22 | `is_motorroad` | `bool` |
| 23 | `is_lit` | `bool` |
| 24 | `sac_scale` | `Option<u32>` |
| 25 | `mtb_scale` | `Option<u32>` |
| 26 | `trail_visibility` | `Option<u32>` |
| 27 | `sidewalk` | `Option<u32>` |
| 28 | `crossing` | `Option<u32>` |
| 29 | `lane_count` | `Option<u8>` |
| 30 | `lanes` | `Option<u32>` |
| 31 | `turn_lanes` | `Option<u32>` |
| 32 | `turn_lanes_forward` | `Option<u32>` |
| 33 | `turn_lanes_backward` | `Option<u32>` |
| 34 | `lane_connectivity_available` | `bool` |
| 35 | `speed_source` | `Option<u32>` |
| 36 | `free_flow_speed_kph` | `Option<f32>` |
| 37 | `constrained_speed_kph` | `Option<f32>` |
| 38 | `admin_country_id` | `Option<u32>` |
| 39 | `admin_region_id` | `Option<u32>` |
| 40 | `timezone_id` | `Option<u32>` |
| 41 | `conditional_restrictions` | `Vec<u32>` |
| 42 | `is_link` | `bool` |
| 43 | `is_roundabout` | `bool` |
| 44 | `is_bridge` | `bool` |
| 45 | `is_tunnel` | `bool` |
| 46 | `has_ford` | `bool` |
| 47 | `is_service_like` | `bool` |
| 48 | `is_destination_only` | `bool` |
| 49 | `osm_forward_mode_mask` | `u32` |
| 50 | `osm_reverse_mode_mask` | `u32` |
| 51 | `hierarchy_tier` | `Option<RoadHierarchyTier>` |
| 52 | `layer` | `Option<i16>` |
| 53 | `level` | `Option<u32>` |
| 54 | `destination` | `Option<u32>` |
| 55 | `destination_ref` | `Option<u32>` |
| 56 | `destination_street` | `Option<u32>` |
| 57 | `junction_ref` | `Option<u32>` |
| 58 | `is_toll` | `bool` |
| 59 | `is_ferry` | `bool` |
| 60 | `has_gate` | `bool` |
| 61 | `is_access_restricted` | `bool` |

- Revision 2 (`LEG_ATTRS_REVISION` = 2) appends one field, index 62
  `groups: Option<LegGroupAttrs>`: the attributes bicycle, truck and
  motorcycle profiles read (from `analysis/valhalla-content.md`, items E,
  F, I and J). The bicycle and truck profiles read their groups (section
  5.1); no stored column does. They are a compile
  option, in four groups (`CompileRequest::attribute_groups`, `wayfarer
  compile --attributes bicycle,truck,road-flags,lane-connectivity|all`),
  off by default. A build stores only the groups it was asked for (the
  others are cleared before classes are deduplicated, so they can't split
  classes) and lists them in `PackageParams` key 12. A build with no
  group writes revision 1's records and `param` 1, so it costs nothing;
  `groups` is `None` whenever every stored value is its default, so a
  class with none of them costs one byte. A revision-1 or format-2 record
  reads them as their defaults, and format 2 is always written with
  revision 1's records.

  `LegGroupAttrs` is itself a struct whose fields are frozen; new
  attributes go in a later revision's field, not in it.

| `LegGroupAttrs` field | Type | Group |
|---|---|---|
| `bicycle_network` | `u8`: `BicycleNetwork` bits (icn, ncn, rcn, lcn, mtb), from route relations | bicycle |
| `flags` | `u32`: `LegFlags` bits: the cycle lane code (`CycleLane`: none, shared, lane, track, separate) along the way in bits 0 to 2 and against it in bits 3 to 5, then shoulder along (6) and against (7), `bicycle=use_sidepath` (8), `bicycle=dismount` (9) (all bicycle), indoor (10), cash-only toll (11) (road flags). Unknown bits are ignored and an unknown lane code reads as none. | bicycle, road flags |
| `max_length_cm` | `Option<u16>` (`maxlength`) | truck |
| `hgv` | `Option<u32>`: string id of the raw `hgv` tag; `designated` is the truck network | truck |
| `hazmat_denied` | `u16`: `Hazmat` bits (`hazmat`, `hazmat:water`, `:explosive`, `:flammable`, `:gas`, ADR tunnel categories `hazmat:B` to `:E`, each `=no`) | truck |
| `hov` | `Option<u32>`: string id of the raw `hov` tag | road flags |
| `lane_connectivity` | `Vec<LegLaneConnectivity>`: the `type=connectivity` relations from this way, each `to_way_id i64`, `via_node_id Option<i64>`, `via_way_ids Vec<i64>`, `connectivity u32` (string id of the raw value, such as `1:1\|2:2,3`). The element's fields are frozen. | lane connectivity |

  Missing against empty: a reader checks `PackageParams` key 12 first. A
  group not listed was not stored, so a profile that needs it fails with
  `not_stored` (package-content.md §3.3) instead of reading the defaults
  as "no cycle lane". A listed group with a default value is a real
  absence in the data.

  Cost per group on Małopolskie, against the same build with none
  (230.79 MB, 58,655 classes); Kraków centre (5.94 MB, 2,953 classes) in
  brackets:

| Groups | Added bytes | Share | Added classes |
|---|---|---|---|
| bicycle | 595,712 (17,024) | 0.26 % (0.29 %) | 4,252 (102) |
| truck | 72,192 (4,288) | 0.03 % | 92 (8) |
| road flags | 64,384 (5,184) | 0.03 % | 42 (16) |
| lane connectivity | 59,712 (3,008) | 0.03 % | 3 (0) |
| all | 613,952 (20,352) | 0.27 % (0.34 %) | 4,384 (126) |

  About 59 KB of every row is the one byte each class pays once any group
  is on; the rest is the values and the classes they split. Cycle lanes
  split most of the classes the bicycle group adds. All of it is in the
  class sections (`AttrClassBytes`, `AttrClassRanges`, the strings);
  no per-edge section grows.

  Curvature (item G) is not a field: it is a property of a shared info's
  shape, and a curvature per class would split classes by shape (63 k
  become 133 k on Małopolskie). `wayfarer_package::curvature` computes it
  from the stored shape. If a stored motorcycle profile needs it per edge,
  it belongs in a per-shared-info column (1 byte, about 1.3 MB on
  Małopolskie).

- Revision 1's correlation part: `road_type` (u8 code; unknown reads
  `other`), flags (u8: service-like, destination-only, gate, access
  restricted, ferry; unknown bits ignored), `layer` (varint, 0 for none,
  else the zigzagged value plus 1), `level`, `name` and `ref_name` (varint
  string id plus 1, 0 for none), and `route_refs` (varint count, then varint
  string ids). Readers already ignore bytes after these fields.


### 5.4 `PackageParams` (id 129, mandatory, REQUIRED, IDENTITY)

Scalars a query depends on, as sorted 16-byte entries `key u32, flags u32
(bit 0 must understand), value u64`:

| Key | Value | Must understand |
|---|---|---|
| 1 | costing model version | yes |
| 2, 3, 4 | SAR minimum factors: legal access, wrong way, vehicle on paths (f64 bits) | yes |
| 5 | mode mask union | no |
| 6 | default component id (from `RequestMeta`) | yes |
| 7 | reach cap that `NodeReachSaturated` answers for (from `RequestMeta`) | yes |
| 8 | package time zone, as the string id of a POSIX TZ rule (W0: `--time-zone`, or the country's zone); optional, UTC without it | yes |
| 9 | ISO country code, as a string id | no |
| 10 | retired: the draft revision development builds wrote before the release (section 12); a package with it is refused as `Outdated` | yes |
| 11 | request grid spacing in lattice ticks: latitude in the low 32 bits, longitude in the high 32; each must divide a degree (432,000 ticks, section 9) | yes |
| 12 | the optional attribute groups stored (`AttributeGroups` bits: bicycle 1, truck 2, road flags 4, lane connectivity 8); absent means none. A package that lists any with `AttrClassBytes` below revision 2 is refused as invalid | no |

An unknown key with bit 0 set refuses the package (`TooNew`); others are
skipped. `RequestMeta` (id 47) is retired: its node and shared-info id bases
are implied (section 5.7). The JSON `Metadata` (id 0) stays mandatory but is
informational only: graph id, road graph hash, quality, provenance (clip
polygon hash, DEM tiles, inputs). No query reads it and it is not IDENTITY,
so a build-order detail in it can't change the identity.

### 5.5 `RegionInfo` (id 256, mandatory, REQUIRED, IDENTITY)

96 bytes, written by every compile; a stand-alone package is a bundle of
one.

| Offset | Size | Field | Stand-alone value |
|---|---|---|---|
| 0 | 16 | region id (assigned by the bundle) | zero |
| 16 | 16 | bundle id | zero |
| 32 | 16 | extent of the owned nodes: min lat, min lng, max lat, max lng (E7, i32) | the nodes' bounding box |
| 48 | 32 | boundary hash: FEAT-D2's canonical polygon hash of the region's boundary | the clip polygon's hash, or zero without one |
| 80 | 4 | halo width in metres | zero |
| 84 | 4 | cut rule: 0 none, 1 polygon, 2 banded min cut, 3 dissection cell, 4 container map | 1 with a clip polygon, else 0 |
| 88 | 4 | cut parameter (band width in metres, cell level, or index in the container map) | zero |
| 92 | 4 | flags: bit 0 the package holds foreign-owned stub nodes (`NodeOwner` present) | zero |

A reader keeps an unknown cut rule (only region code acts on it, and it
refuses what it doesn't know). Neighbours and the identity hash each portal
table was matched against go in `RegionNeighbours` (section 6), not here, so a
bundle can record a re-match without changing a region's identity.

*As built (draft revision 4).* A compile writes a stand-alone region: zero
ids, halo, rule and flags, the bounding box of the nodes' E7 positions, and
a zero boundary hash, since no compile records a clip polygon yet. Open
refuses a section that is not exactly 96 bytes, a box that is not on the
globe (min above max, or beyond ±90° and ±180°; all zero for a package
without nodes), and flag bit 0 without a section 258 (`NodeOwner`) in the
table or the reverse. A flag bit it doesn't know needs a newer build
(`TooNew`). `wayfarer info` prints the region. Małopolskie's extent is
49.1502309° to 50.5541784° N, 19.0589264° to 21.4403995° E.

*As built (0.9): clipped compiles.* A compile with a clip polygon writes cut
rule 1 and the polygon's canonical hash (`wayfarer_package::clip`), so its
dataset hash differs from the same roads' without one. Positions are rounded
to 1e-7 degrees as `(lat, lng)`; a ring is open, has no repeated position and
starts at its smallest one, in the direction that sorts first; rings are
sorted. The rings of one GeoJSON geometry are read by the even-odd rule.
Separate geometries may overlap, so those whose boxes meet go in different
sets, and the area is what any set covers. The hash is BLAKE3 over `wayfarer
clip polygon 1` and a zero byte, then per set its ring count and per ring its
position count (u64) and positions (i32), all little-endian. The cut uses the
same rounded rings, so one hash always cuts the same nodes. The cut rule: a
way with any node inside is the region's, whole; a way that crosses without a
node inside isn't. The clip's own geometry isn't stored.

### 5.6 `NodeSourceId` (ids 140, 141, mandatory, REQUIRED, IDENTITY)

The OSM node id of every node, as `u32` low bits (id 140) and `u16` high
bits (id 141), so 6 bytes per node and ids up to 2^48; `0xFFFF` in the high
part marks a node with no OSM node (a crossing the compiler inserted while
repairing unnoded crossings, 3,062 on Małopolskie in the regions analysis,
section 1.3, or a plaza centre). +6.4 MB
(3.5 %) on Małopolskie. This is what lets the engine resolve a stable
reference `(way, from node, to node, direction, fraction)` (API-5) and what
`PortalRef` names portals by. A node without an OSM id is referenced through
the way: the OSM way, the real node before it along the way, and a
fraction. Plaza ways already have stable synthetic ids
(`SYNTHETIC_PLAZA_WAY_ID_BASE - way id` since tile-ready ids), so a negative
way id in a reference is a plaza of that OSM way. The engine builds the
reverse lookup (OSM id to node) on first use, as it does for edge ids
today.

*As built (draft revision 4).* A format-3 compile keeps the road graph's
source node ids through the node reordering and refuses a negative id or
one above 2^48 − 2^32 − 1 (the largest whose high part is not `0xFFFF`);
format 2 compiles as before. Open refuses a node whose high part is `0xFFFF`
and low part is not zero. `Sections::osm_node_id` reads a node's id and
`Sections::nodes_with_osm_id` finds the nodes of an id through the nodes
sorted by it (4 bytes a node), built on first use. *Measured* on
Małopolskie: 6,415,962 bytes for 1,069,327 nodes; 3,332 have no OSM node,
no OSM node maps to two nodes, 710,348 ids are above 2^32 and the largest is
14,392,565,185.

Stable references are a 1.0 contract (API-5, P0), so this can't be an
optional section added later: a 1.0 package without it couldn't be resolved
by any 1.x engine.

### 5.7 Implied ids and retired sections

- Edge `i` has id `edge id base + i`, node `i` has id `i`, shared info `i`
  has id `i + 1`, as every package has had since tile-ready ids. `EdgeId`
  (6), `NodeIdDelta` (51) and `NodeIdWide` (52) are retired: −14.6 MB
  (−7.9 %, *measured*). The edge id lookup the engine builds on first use
  (`edge_id_lookup`, 4 B per id slot) is no longer needed.
- `Reserved1` to `Reserved12` (28–31, 70, 71, 80–85) are retired: −1.2 MB.
- `CchRank` (93) is retired, since nodes are numbered by rank (section 8):
  −4.3 MB (−2.3 %).

### 5.8 Widths (section 10)

`ShapeStart` (34), `AttrClassStart` (56) and `StringStart` (58) become u64
(new ids 135, 136, 137): +0.6 MB on Małopolskie. The dense request grid
(`RequestGrid` 48, `GridCellStart` 49) is replaced by a sparse grid on the
global lattice (ids 138 and 139, section 9.3); `GridEntries` (50) keeps its layout. `SharedInfoCostTuple` becomes u32 under a new id (+2.6 MB on
Małopolskie; section 13).

*As built (draft revision 6).* The wide sections are `ShapeStart64` (135),
`AttrClassStart64` (136), `StringStart64` (137) and `SharedInfoCostTuple32`
(142); 34, 56, 58 and 73 are retired in format 3. The reader takes either
width behind one accessor, so the engine above the format crate sees no
difference. Format 2 keeps u32 offsets and u16 rows, and its writer now
refuses offsets past 4 GiB for every pool, not only the shapes (string and
class offsets used to be cut to u32 silently). A format-3 package opens
whatever its offsets' width needs, so the checks run on u64 values.

### 5.9 Net size

On Małopolskie (*measured* section sizes, 184,954,112 bytes today):

| Change | Bytes |
|---|---|
| Implied ids (`EdgeId`, `NodeIdDelta`) | −14,560,204 |
| Retired reserved sections | −1,203,048 |
| `CchRank` retired (numbering by rank) | −4,277,308 |
| u16 masks, u32 barrier access | +3,680,917 |
| u64 offsets | +596,340 |
| `NodeSourceId` | +6,415,962 |
| `CchCellTree` (20 B × 15,748 tree nodes) | +314,960 |
| u32 cost tuple rows | +2,575,706 |
| Lattice request grid (67 blocks; starts −387,344, entries −208,044) | −595,388 |
| `ProfileSlots`, `PackageParams`, `RegionInfo`, table growth | under 10,000 |
| **Total** | **−7.1 MB (−3.8 %)**; −2.8 MB (−1.5 %) if `CchRank` stays |

As built (draft revision 6) the format-3 package is 177,901,824 bytes,
7,052,864 below format 2. The lattice grid changes little on Małopolskie,
whose bounding box is mostly road-covered land; it matters for continents.
Its 12″ cells are a little larger than format 2's 0.003° ones, so an entry
meets fewer of them (1,724,113 entries against 1,776,124).

## 6. Section id registry

| Ids | What | Presence |
|---|---|---|
| 0–93 | Format 2's slot numbers, for the sections that survive unchanged: `Metadata` 0, the graph, costs, restrictions, shapes, costing tuples, request sections, attribute classes, strings, junctions, barriers, `NodeXyzFixed`, piece bits, twins, lone in-edges | as today's checks |
| retired | 6, 22, 24, 27, 28–31, 34, 47–49, 51, 52, 56, 58, 66, 70, 71, 73, 79–85, 93 | never reused |
| 128–191 | Layout changes of the bump: 128 `ProfileSlots`, 129 `PackageParams`, 130 `EdgeAccess` (u16), 131 `SimpleMask` (u16), 132 `ComplexMask` (u16), 133 `BarrierAccess` (u32), 134 `NodeReachSaturated` (u16), 135 `ShapeStart` (u64), 136 `AttrClassStart` (u64), 137 `StringStart` (u64), 138 `GridBlocks`, 139 `GridBlockCellStart` (block-relative u32), 140/141 `NodeSourceId`, 142 `SharedInfoCostTuple` (u32); with layout flag bit 2, instead of `EdgeTarget`, `EdgeTwin`, `EdgeAccess`, `EdgeFlags`, `EdgeRoadRank`, `EdgeJunction`, `EdgeInferredSpeed` and `EdgeDuration`: 143 `EdgeBlocks`, 144 `EdgeFarTarget`, 145 `EdgeFarTwin`, 146 `EdgeClassFields`, 147 `EdgeClassPace`, 148 `EdgeExactDuration`, 149 `LoneInTarget` (`packed-edges.md`) | mandatory |
| 256–319 | Regions: 256 `RegionInfo` (mandatory); 257 `RegionNeighbours`, 258 `NodeOwner`, 259 `PortalEdge`, 260 `PortalRef` (read, written by a virtual seam and a container compile), 264 `PortalBound` (param = columns and turn floor revision, written by a container compile); reserved: 261 `PortalClique` (param = column), 263 `ComponentPortal`; retired: 262, `PortalBound` without turn floors, skipped | optional |
| 320–383 | Cells and stored potentials: 320 `CchCellTree` (written from format 3 on); 321 `CellDirectory` (written by default from 0.8, `docs/design/paged-package.md`); 322 `CchFirstUp`, 323 `CchUpHead`, 324 `CchMetric` (param = its columns, a bitmask; written by default through 0.8, `docs/design/stored-potentials.md`); 326 `CchSearchArcs` (param = its columns, a bitmask, turn floor revision and slope revision; written by default, sections 11 and 12 there); reserved: 325 `InEdgeIndex` (SC-4) | optional |
| 512–639 | Feature content: 512 `SegmentElevation` (the `elevation` attribute group, section 6.1); reserved 517 `DirectionalDestinations` (G4b), 518 `ConditionalTurnRestrictions` (W4), 519 `SharedInfoLimits` (P2); 513–516 and 520 are terrain, kept out of format 3 (`format-4.md`) | optional |
| 640–703 | Stored turn metrics (`stored-turn-metrics.md`), the highest ids so that they can be appended to a finished package: 640 `TurnRank` (param = the turn costs' revision), 641 `TurnParent`, 642 `TurnArcFirst`, 643 `TurnArcHead`, 644 `TurnArcWeight` (param of the four = the metrics, a bitmask) | optional |
| `0x8000_0000`+ | Experimental | never REQUIRED |

Reserved layouts, so that the format-3 spec fixes their shape before anyone
writes them (from sections 4.5 and 6.2 of the regions analysis; each gets its full spec
in the release that first writes it):

| Section | Element | Layout |
|---|---|---|
| `RegionNeighbours` | 64 B | neighbour region id [16], the neighbour identity hash the portals were matched against [32], portal count u32, unmatched portal count u32, zero [8] |
| `NodeOwner` | u64 | `[node / 64]` bits set at stub nodes, whose owner is a neighbour |
| `PortalEdge` | 8 B | local edge u32, neighbour index u16 (into `RegionNeighbours`), flags u16 (bit 0 entering) |
| `PortalRef` | 24 B | way id i64, from OSM node id i64, to OSM node id i64, in `PortalEdge` order |
| `PortalClique` | f32 | per column: entering × leaving portal distances, row-major, `f32::INFINITY` for none, rounded down like CCH weights |
| `PortalBound` | f32 | per column of its param (a bitmask in the low 16 bits, the turn floor revision above), in column order: lower bounds from each entering portal edge's source to each leaving portal edge's source (the search arcs' distances plus the least cost of the turn onto the leaving edge, rounded down), entering × leaving in `PortalEdge` order, row-major, `f32::INFINITY` for none |
| `ComponentPortal` | 8 B | (component id u32, portal index u32), sorted |
| `CchCellTree` | 20 B | per dissection tree node in post-order: parent u32 (`u32::MAX` for a root), first rank u32, end of its own chain nodes u32, start of its separator u32, end rank u32 (exclusive) |
| `CellDirectory` | 64 B | per cell: tree node u32, level u16, flags u16, node, edge, shared-info and shape-byte ranges (start u64 each, the ends are the next cell's starts) [32], blake3 of the cell's bytes truncated to 16 bytes [16], zero [8] |
| `CchFirstUp` / `CchUpHead` | u64 / u32 | per rank: first up-arc (n + 1 entries); per arc: the higher end's rank |
| `CchMetric` | f32 | per column of its `param` (a bitmask), in column order: the up weight of every arc, then the down weight of every arc |
| `CchSearchArcs` | u32 | per column of its `param` (bits 0 to 15, a bitmask; 16 to 23 the turn floor revision, 24 to 31 the slope revision of its walking columns, 0 for flat ones), in column order: where its part ends (u64, in words). Then the parts: per block of 32 nodes where it starts in the part; the blocks: a bit per node for one weight an arc, a bit per node for 16-bit heads, per node where its arcs end (u16, words), then per node its arcs' heads (ranks, or u16 distances above the node), weights up and, unless equal, weights down (f32) (`wayfarer_package::search_arcs`) |
| `TurnRank` / `TurnParent` | u32 | per edge: its rank in the turn CCH; per rank: its elimination-tree parent (`u32::MAX` for a root) |
| `TurnArcFirst` | u32 | per metric of its `param` (ascending bits: 2 × profile slot, + 1 for strict matrix passes) and direction (up, then down): each rank's first arc among the direction's (edges + 1 entries) |
| `TurnArcHead` / `TurnArcWeight` | u32 / f32 | per arc of `TurnArcFirst`, in its order: the higher end's rank; the weight |

*As built (region sections).* `RegionNeighbours`, `NodeOwner`, `PortalEdge`
and `PortalRef` are read and checked, and `wayfarer virtual-seam` (the
`wayfarer_package::region` module) writes them: it cuts a package along the
top cut of its own dissection into side 0 (the cut's first child) and side 1
(every other node), each the other's stubs, so both sides list the same
portal edges in opposite directions. The package keeps every node and edge
and routes exactly as before. `NodeOwner`, `PortalEdge` and `PortalRef` are
IDENTITY and not REQUIRED (section 3); `RegionNeighbours` is neither, so a
bundle can record a re-match without changing the identity. A
`RegionNeighbour`'s last 8 bytes are zero, and a zero identity hash means the
portals were not matched against a separate package (a virtual seam's
neighbour is the rest of the same package). A `PortalRef` end without an OSM
node is 0. Open refuses stub bits that don't cover exactly the nodes (or set
bits past them), portal edges, references and neighbours that don't come
together or come without `NodeOwner`, a reference count other than the portal
count, portal edges out of order, repeated or out of range, naming a missing
neighbour, carrying an unknown flag, or not joining an owned node and a stub
in the direction their flag says, and a neighbour whose portal count is not
its portals' or whose unmatched count exceeds it. `verify` also checks that
every edge between an owned node and a stub is a portal edge and that each
reference names its edge's way and end nodes.

*As built (container compile).* `wayfarer compile --container` (the
request's `container`, `wayfarer_package::region::container_seam`) compiles
one container of a pair from an input clipped to the container and a halo
around it. The border is a GeoJSON polygon; nodes inside it beyond the band
(`bandM`, default 5 km) are owned, nodes outside beyond the band are stubs
of the one neighbour, and the band's nodes are split by the band's minimum
cut in node pairs, taken from the side of the smaller region id (the band
nodes that side reaches in the residual graph are its own). A node's
distance to the border is measured at its own latitude, so two containers
whose polygons share a stretch of border but not their extent put the same
nodes in its band. That cut is
unique, so the two containers of a pair draw it alike from their own halo
inputs whatever their node numbering, and `wayfarer match-portals` checks
that their portal edges agree. A frozen cut (`frozenCut`) keeps another
package's portal edges as the cut: the smaller id's side then owns the band
nodes its deep nodes reach without crossing them, and the neighbour records
that package's dataset hash. A portal reference names an end that has no
OSM node (a node the compiler made) by its position. `RegionInfo` records `BANDED_MIN_CUT`, the band
in `cut_param`, the halo and the border's hash. The cut is applied to the
written package before it is moved into place. A band cut has one
neighbour; a container map gives several.

*As built (container map).* A container map (`*.map.json`, version 2)
gives every point an owner, so that any compile that holds a container
whole finds the same nodes for it: a node at a point the map lists as an
exception belongs to the container named there, any other node to the
container that owns its cell of a 0.0025° grid (rows `floor(lat_e7 /
25000)`). Each row is covered by runs of cells, one container each, with
the gaps between the cells that hold nodes split between their neighbours,
so a node the map was not cut from still has an owner, and a point beyond
every run goes to the nearest one. Each cell's owner is the container with
most of its nodes; the others are exceptions, so the map keeps a cut made on
a graph exactly. The map names only positions (E7, as OSM stores them):
no package or OSM ids. Nodes the compiler makes (no OSM node: plaza
centres and repaired crossings) are not in any dataset the map is cut from,
so a compile gives each of them the owner of the OSM node next to it with
the smallest id, which every compile that holds it and its edges agrees on,
and one with no OSM node next to it the owner of its position. Next to it
counts past such nodes that only continue a way (two neighbours, left by a
crossing with a way one compile holds and another doesn't), so a stretch
between two OSM nodes has one owner however many of them it holds. A chain of
them is not followed: two compiles can hold different stretches of one (a
proposed motorway in Turkey crosses some thirty roads without junctions)
and would name different owners for it. A portal edge names such an end by
its position.

`wayfarer partition` (`wayfarer_package::container_map::partition`) cuts a
compiled package into containers along its own nested dissection: a cell
of at most `--container-edges` edges (default 2 M) is a container, a
bigger one gives way to its children, and the separators and chains of
split cells go to the container that reaches them first in breadth-first
order. Containers under a quarter of the target are merged into the
neighbour they share the most node pairs with, or the nearest by extent
when they share none (the extract's small disconnected pieces). A node the
compiler made and the nodes it joins go to one container, the one most of
them are in, so that no cut pair ends at one. Poland at the default size
is 20 containers of 0.7–2.0 M edges with 1,827 cut pairs; the map holds
15,787 exceptions (0.9 MB) and is cut in 7 s.

Given an extract (`.pbf`), `wayfarer partition`
(`wayfarer_compiler::partition_pbf`) cuts it without compiling it, for
datasets too big to compile whole. The road ways (the compile's own
filter) give a skeleton: the road nodes that end a way or are shared by
two ways, joined by the stretches of way between them, which are about the
edges a compile makes. The skeleton is ordered by the compiler's nested
dissection and cut as a package is; two stretches joining one pair (which
the compiler splits with nodes of its own) keep their ends together. Every
other road node takes the container of the skeleton node before it on its
way, so a cut stretch is cut at its last segment. The dataset hash is the
extract's BLAKE3. The ways are held packed (varint refs, 2 bytes per road
node id under a directory of 65,536-id buckets), and the locations of
their refs in a temporary file in way order (`--temp-dir`, 8 bytes per
ref), filled in passes of `--nodes-per-pass` (by default as many nodes as
six tenths of the memory available holds), each swept into the file in way
order, so that the file is never read at random. Road nodes that fit in one
pass (about 20 bytes a node) are located by one read of the extract's nodes
into memory (`locate_nodes`); more are located by one streamed read
(`osm-pbf-ingest`'s `stream_node_locations`) into a second temporary file,
8 bytes a road node at its position among the node ids, from which each
pass (about 10 bytes a node) fills the refs of a range of them, so a
continent's node blobs are decoded once rather than once per pass:
Germany forced into 8 passes locates in 34 s instead of 134 s. One more sweep leaves the
skeleton nodes' locations and pairs, and every other road node's location
and skeleton node before it (varint deltas in a second temporary file);
the ways, the node ids and the locations file are then dropped before the
dissection, which holds only the skeleton. A skeleton of more than `--part-edges`
edges (two per pair, default 40 M, about 1.5 Polands) is first cut into
parts: its nodes are grouped by a 0.02° grid, the graph of the groups is
dissected and cut as the skeleton would be, and each boundary between two
parts is moved to a minimum cut of the skeleton pairs within two grid
cells of it (a maximum flow, glued pairs never cut). Each part is then
dissected and cut on its own, so no dissection holds more than about one
part; containers never span two parts. Poland: 10.7 M skeleton nodes, 21
containers with 2,161 cut pairs, 85,736 exceptions (3.0 MB), 103 s and
2.4 GiB on 4 cores; forced into 6 parts, 23 containers with 2,684 cut
pairs (unrefined: 6,623) and 1.8 GiB. Germany (87 M road nodes, 3 parts):
47 containers with 8,649 cut pairs, 343 s and 3.4 GiB.

A container compile by the map (`{"map": ..., "container": N, "haloM":
...}`, `map_seam`) owns the nodes the map gives the container; the rest
are stubs, and each portal edge's stub names the container that owns it,
so a container lists every neighbour it touches. `RegionInfo` records
`CONTAINER_MAP`, the index in `cut_param` and the map's BLAKE3 hash as the
boundary hash; region and bundle ids come from the map. A portal reference
names an end without an OSM node by its position (`-1 - ((lat_e7 + 9e8)
<< 32 | (lng_e7 + 2^31))`, negative where OSM ids are positive), so such
portal edges match like the others.

*As built (compiling a bundle).* `wayfarer split`
(`wayfarer_compiler::split`) reads an extract's ways once (the compile's
own road filter) and the nodes they use once, buffers each container's
cells (its runs and exceptions, on a grid of 0.01° at least) by the halo,
and writes one PBF per container: every road way with a node in its
buffered cells, whole, with its nodes (the tagged ones the compile keeps
with their tags), every way through a shared node of a way with a node
the container owns (so that the next junction past an owned node is one in
its compile however long the edge, as on a motorway), and every
restriction or route relation with one of those ways as a member. It holds
the ways, their tags, the relations and the tagged nodes packed and the
locations in a temporary file, as the partition does: Poland's inputs are
byte for byte the earlier split's at 1.8 GiB instead of 3.8. One sweep over
the ways appends each, with its nodes' ids and locations and its tags, to
its containers' blocks of a second temporary file, and each container's
input is written from its own blocks: the ways are not decoded again per
container, which on 422 containers of Poland took two thirds of the time
(51.4 s, now 17.7 s on 4 cores). The partition
and the split read the same ways and locate the same road nodes, which on
Europe under 8 GiB is 71 of their 106 minutes. `wayfarer partition
--keep-roads DIR` keeps the ways (their tags and the relations read in the
same pass), the node ids, the refs' locations file and the tagged road
nodes in `DIR` (about 15 bytes per way ref; `roads.json`, written last,
names the extract by its hash and length), and `wayfarer split --roads DIR`
reads them back, so it doesn't read the extract at all. The tagged road
nodes come from the same read of the nodes as the locations: the one locate
read when its nodes and the tags it holds meanwhile (all the extract's
nodes the compile keeps, about 3 bytes per road node: 2.3 GiB on Europe)
fit, as on a country, and otherwise the streamed read, which keeps only
the road nodes' tags; the split reading the extract finds them the same
way. Poland's split from the kept roads takes
12.6 s instead of 17.7 s, and its split reading the extract 27.2 s instead
of 31.4 s, on 4 cores; the partition's locate pass takes 1.4 s longer. The inputs are byte for
byte the same: Poland's split 22 s instead of 69 s with five locate passes
(22 s instead of 39 s with one), Italy's 24 s instead of 85 s (28 s instead
of 45 s), on 4 cores; the partition takes the same time. Europe under 8
GiB (the same extract and map as before): the split from the kept roads
took 17:40 and the split reading the extract 91:54 on the same runner, a
slow one (europe-6's split took 53:37), with all 297 inputs byte-identical;
keeping the roads took the partition 16 s and about 15 GB of disk.
`wayfarer compile-bundle`
(`wayfarer_compiler::bundle_compile`) splits, compiles the containers by
their inputs biggest first, as many at once as their predicted peaks (128
MiB plus 16 bytes per byte of the container's input) fit the memory budget,
and writes `manifest.json`. Poland from its extract: partition 100 s,
then 21 containers in 162 s on 4 cores (the single package: 285 s) with a
peak of 3.8 GiB in the split; every node is owned exactly once, all 4,746
portal edges match, and 985 of 985 sampled routes equal the single
package's, edge for edge. From the 6-part map: 23 containers, every portal
edge matched, 986 of 986 routes equal (relative difference at most
2.7e-9). Germany: 47 containers in 502 s (split 163 s), 6.8 GiB at the
peak with four compiles at once, every portal edge matched, 9.5 GB of
packages. Each input goes once its container compiled; `--inputs` compiles
the inputs `wayfarer split` already wrote, so a continent's extract can be
removed first.

*As built (portal bounds and the overlay).* A container compile also
writes `PortalBound`, for every column whose search arcs it stores (a
container compile stores every column's unless the request sets
`storedPotentials`). It is one section, as `CchMetric` is: its param is the
columns, and it holds each column's entering × leaving matrix in turn. A
row starts at the entering edge's source (the stub it comes from), so it
covers the crossing, and ends where the leaving edge starts; bounds chained
through the matching portals of neighbouring containers count each crossing
once. The values are many-to-many distances over the search arcs, whose
weights count turn floors (`docs/design/stored-potentials.md`, section 12).
A container knows only some of the edges at a stub, so turns there count
nothing in its own weights. The least turn onto a leaving edge, taken at a
node the container owns, is therefore added to the bound: the neighbour,
where that node is a stub, leaves it out. Bounds are derived data, neither REQUIRED nor IDENTITY. Open checks
that they come with portal edges, cover only stored columns, have the
entering × leaving shape and hold no negative or NaN value.
`wayfarer_package::bundle::Overlay` searches the portal bounds of several
containers: the origin container's distances to its leaving portals, the
bounds across matching portals, then the target container's distances from
its entering portals. Every piece is a lower bound on what it stands for,
so the result is a lower bound on the route's cost. With halos that hold
every shortcut it is at most the single package's CCH distance, and less only
where a container's shortest path passes stubs.
`wayfarer bundle` writes a manifest (`manifest.json`) of the containers, their
ids and hashes, and how their portals match per column.

*As built (routing across containers).* The engine's `regions::Bundle`
(feature `experimental-regions`, a prototype) opens a manifest's containers,
checking each package's dataset and content hashes against it, and routes
across them. Every node is owned by one container, and a label lives in the
container that owns the node it reaches; a container expands only its own
nodes. An edge to a stub is a leaving portal edge, and the label continues
on the neighbour's copy of it (the entering portal edge with the same
`PortalRef`) at the same cost, so turns, restrictions and junction delays are
always taken in the container that owns the junction. A complex restriction
that spans a crossing is carried over by replaying, on the neighbour's
copies, the edges since the automaton was last at its root. The search is an
edge-based A*. Its potential in container `C` is `C`'s CCH potential towards
its own targets and towards its leaving portals' sources, each offset by a
Dijkstra backwards over the portal bounds from the targets, so it uses
nothing beyond what the containers store. Results name each edge by the
container that owns its source, with its OSM reference. An edge matches
across packages by its way and its ends' stored positions, which packages of
one extract share, and by shape where a closed way's two directions share
both.

The search starts from the origins alone, as the package search does, and
most routes end there. One that has settled 2,000 edges goes on from both
ends: a turn or restriction near the destination that the bounds can't see
would cost the forward side most of the bundle, and costs the backward side
little. Backward labels live in the container that owns their edge's source
and cross back over an entering portal edge onto the neighbour's leaving
copy. The backward potential mirrors the forward one: a Dijkstra forwards
over the bounds from the origins, and in each container a reversed CCH
potential from its own origins and its entering portals' sources. It is
computed when the backward side starts. Each side is an A* of its own, which
is exact with bounds that are only lower bounds, and either side's best key
reaching the best joined path ends the search. A join is checked against
complex restrictions on the whole joined path. Both sides walk through chains
and dead ends without queueing the nodes inside, except in a piece that a
portal edge touches, whose marks hold only inside its container.

The overlay search doesn't sweep the whole bundle. Per column the bundle
chooses 16 landmark states on first use (each as far over the overlay, there
and back, from the ones before as any) and measures the overlay's distances
from and to each, which bound the distance between any two states from below
by the triangle inequality (ALT). A route uses the 4 landmarks that bound
best near its ends, the bound computed for every state in one pass down
their rows. The search runs from the targets as an A* towards the sources
with that bound as its heuristic. The first seeded state it settles gives
the route's cost over the overlay, and it stops once its key passes a radius
`R` of 1.005 times that cost plus a small slack. So only the states in a
narrow ellipse around the route are settled, and the potentials count only
the portals into those. The A* proves that every route through another
portal costs more than `R`, so the potentials bound every route within `R`,
and the route found is the best if it costs at most `R`. If it costs more
(1 % of the car routes on Poland) or none is found, the overlay and the
search run again with a radius that covers it. The backward side's bounds run
over the settled states only, with the forward labels as an exact heuristic.
The overlay walks a column of the bounds per state; it reads a transposed
copy of each container's bounds, made on first use.

Measuring the landmarks takes a few dozen Dijkstras over the whole overlay.
`Bundle::store_landmarks` writes a column's to a file beside the manifest
(`<manifest>.landmarks-<column>.bin`), which later opens read on the column's
first route. It is derived data outside the packages and the manifest: it
names what it was measured on by a hash over the column, the rule that chose
the landmarks and the containers' region ids and content hashes in manifest
order, and ends in a BLAKE3 checksum. A reader that finds no file, another
hash or a bad checksum measures the landmarks itself, so a rebuilt container
never routes on old ones.

A search that reaches its containers one by one waits for a cold disk at
every step. After the overlay the containers are known: its best
path, followed from the best meeting by the labels, enters nearly all of
those the search uses (94 of 100 over 60 random European routes, and none
it doesn't). Their potentials are made side by side before the search, which
then finds them as if it had made them itself. In each, a walk follows the
edges the potential prices best and so reads what the search reads next; a
container whose walk found everything in memory isn't walked again. Reads
are asked for ahead (`madvise`) in blocks of 16 KB: a page fault reads 128
KB around itself, of which a route used a quarter.

What a route reads around a container's portals is the same for every
route, and lies all over the package. `Bundle::store_portals` writes it to
`<manifest>.portals.bin`, per container:

- each portal edge's source node (u32), and each leaving one's turn floor
  (f32);
- per cost column with search arcs, the blocks that a potential from or
  towards those nodes can read, as runs of ranks and of words (four u32 a
  run, runs less than 8,192 words apart joined). Columns stored as a metric
  on the CCH topology share one list, of arcs instead of words;
- per column with portal bounds, the nodes of the chains and dead ends that
  a portal edge touches (u32), which searches don't walk through.

The file is derived data keyed and checked as the landmarks' is; the turn
floors' revision is part of the key.

`CchFirstUp` is u64 because arc counts reach 2^31 between Europe and the
planet (section 10); the engine's in-memory `UP_BIT` packing is its own business.

`CchMetric` was reserved as one section per column with each arc's weights
interleaved. As written it is one section for every stored column, each
column's up weights then its down weights: the engine then reads them as
the two slices it customizes into, and a potential, which reads one
direction, reads half the bytes per arc. The three sections are written only
with nodes numbered by rank, are neither REQUIRED nor IDENTITY, and come
last in the file, so a package without them is the same bytes up to them.
A compile now writes `CchSearchArcs` instead: the arcs of a column's
customized hierarchy that some shortest path takes
(`docs/design/stored-potentials.md` section 11).

`CellDirectory` as written (`wayfarer_package::cell_directory`,
`docs/design/paged-package.md` section 4.2) keeps the reserved 64-byte
entry and fixes what it means:

- **Levels.** The entries are level 0's, then level 1's (a compile writes
  two: cells of at most 2^15 and 2^18 nodes). Each level tiles the ranks
  `0..node_count` in order, so an entry's ranges end where the next entry
  of its level starts, or at the package's totals (node, edge and shared-info
  counts, the length of `ShapeBytes`) for the level's last entry.
- **Cells and top runs.** A cell (flag bit 0) is a maximal dissection
  subtree of at most the level's node count, or a run of consecutive
  sibling subtrees merged while they fit (flag bit 1); its tree node is
  the first subtree's index in `CchCellTree`. A top run (no flags, tree
  node `u32::MAX`) holds the ranks between cells: the chain nodes no cell
  owns, the chains and separators of bigger subtrees, nodes no edge uses.
  Two top runs are never adjacent. Other flag bits are refused.
- **Ranges.** Nodes are rank ranges; edges are the out-edges of those
  nodes (`NodeFirstOut`); shared infos are those whose first edge is in the
  entry (shared infos are numbered by their first edge, so these are a
  range); shape bytes are those shared infos' shapes.
- **Hash.** BLAKE3, truncated to 16 bytes, over the entry's slice of every
  dense per-node, per-edge and per-shared-info section, `ShapeBytes`, and
  the stored arcs (`CchUpHead` and each `CchMetric` block over the arcs of
  the entry's nodes), in file order, each cost column after the other
  (`cell_directory::HASHED_SECTIONS`). Sparse lists, bitmaps and pools are
  covered only by their section hashes.
- **Checks.** `open` checks the structure: levels in order, each starting
  at zero with ascending starts within the totals, known flags, a cell's
  subtree starting where it starts and it (or, merged, a sibling) ending
  where it ends, and each entry's edges starting at its first node's.
  `verify` rebuilds the directory from the package and compares the bytes.
- Optional, neither REQUIRED nor IDENTITY, `param` 0, with nodes numbered
  by rank only. Being derived data, it changes the content hash and not the
  dataset hash.

### 6.1 `SegmentElevation` (512)

Written only with the `elevation` attribute group (`PackageParams` key 12
bit 4, not part of `all`), from a terrain file (`.wtr`) given at compile
time; `wayfarer_package::elevation` holds the layout. Three u16 words per
shared info, along its stored shape:

| Word | Field |
|---|---|
| 0 | climb in decimetres, saturating at `0xFFFE` |
| 1 | descent in decimetres, saturating at `0xFFFE` |
| 2 | four 4-bit grade codes, low to high: rise (climb-weighted grade of the rising parts), fall, steepest 100 m up, steepest 100 m down |

Grade code `c` stands for 0, 10, 20 … 100, 120, 140, 170, 210, 260 ‰.
An edge that runs against its shape swaps climb with descent, rise with
fall and the two maxima. A shared info whose shape leaves the terrain
stores `0xFFFF` in both height words and zero codes. The section is
IDENTITY and not REQUIRED: an engine that doesn't know it routes as
without elevation, and the identity hash changes with the terrain. The
check: the section is present exactly when the group is, with
3 × shared-info-count words. The JSON metadata's `elevation` object names
the terrain hash, its spacing, its sources and the sampler version.

How heights are sampled (30 m steps, bilinear on the terrain posts, one
chain per way, local linear smoothing with a road-class bandwidth,
straight lines on bridges, tunnels and ferries) is the compiler's
`package_build/elevation.rs`. On Małopolskie with the 1″ terrain the
section is 7.7 MB (3.3 % of the package) and sampling takes about 2 s.

## 7. Profile slots and masks: what the engine changes

`profile_slot` and `profile_bit` stop being constants: the engine reads the
slot table at open and maps each `MobilityProfile` to a slot (or to none).
Every mask read goes through a `u16`. `BarrierAccess::is_valid` checks bits
against the slot count instead of `PROFILE_SLOTS`. This is mechanical, but it
touches every place a profile bit is built, so it should land as its own PR
(section 12).

## 8. Numbering: tile-ready ids and cell-major numbering

### 8.1 What each gives

- **Tile-ready ids** (on `main`): nodes along a Hilbert curve over one world
  lattice of E7 positions, edges by (way, direction, target position,
  segment, length) within a source node, shared infos by first edge. Ids
  follow from the graph alone, not from the order the compiler built things
  in, and any aligned Hilbert cell is a contiguous id range. Locality is good:
  93.9 % of edges join nodes less than 128 ids apart (*measured*).
- **Cell-major numbering** (REG-13's hook): every dissection cell is one
  contiguous range in every per-node and per-edge section, so a paged
  package can map, validate and evict cells, and a `CellDirectory` can be
  added in 1.x without renumbering. Aligned Hilbert cells don't do this job:
  a straight cut costs 6–11 portal edges per km (regions analysis, section 2.4),
  against 170–220 portal edges for a whole dissection cell of 35–70 k
  nodes, so Hilbert tiles of that size would make the top overlay several
  times larger (*estimated* from those two numbers, not measured).

They are not alternatives. The dissection breaks ties on node ids, so
running it on Hilbert-numbered nodes makes it a function of the graph alone;
the final numbering is then derived from the dissection.

### 8.2 Chains per cell (measured)

Today `cch_order::elimination_order` ranks every degree ≤ 2 node (68.6 % of
Małopolskie's) first, globally, then the core in nested-dissection post-order
(children, then the separator). For cells to be rank ranges, each chain node
must be ranked inside its cell instead. The rule I tested:

- each chain node's *owner* is the deeper of the dissection subtrees that own
  its two neighbours at the time it is eliminated (they are always on one
  root path, because eliminating it adds an arc between them to the core the
  dissection then cuts); a chain node with no core neighbour (a whole
  component of degree ≤ 2) is ranked first;
- a subtree's range is its owned chain nodes (in today's relative order),
  then its children's ranges, then its separator; the core keeps today's
  relative order.

Result on Małopolskie (scratch prototype on the recorded dissection, not in
the repository):

| | Today's order | Chains per cell |
|---|---|---|
| CCH arcs (filled graph, as node pairs) | 3,694,694 | 3,694,694, **identical set** |
| Elimination tree | height 523 | **identical parent of every node** |
| Subtrees that are one contiguous rank range | core only | **every subtree, at every level** |

This is expected: a fill arc joins two nodes through a path of nodes ranked
below both, and moving a chain node never changes its order relative to any
node it can reach without passing a higher one. So the risk the regions analysis lists
(section 7, "per-cell chain elimination makes the order worse") doesn't
arise, and the potentials are unchanged value for value. 6,216 chain
nodes (small isolated components) have no core neighbour; they belong to no
cell and should be ranked by position (Hilbert) at the front, where they
don't affect anything else. The prototype should still be repeated on Poland
in G5, as a check (done: section 8.4, as built).

### 8.3 Node id = rank

With chains per cell there are two ways to number the package:

1. **Node id = CCH rank** (recommended). Every subtree is a contiguous range of
   node ids, of the edges (grouped by source node), of the shared infos
   (numbered by first edge) and of the shapes. `CchRank` is dropped (−4.3 MB),
   the engine's rank lookups become the identity, and per-rank sections
   (`CchFirstUp`, `CchMetric`) share their ranges with per-node ones, so a
   cell is one range per kind of data.
2. **Cell-major groups, Hilbert inside, `CchRank` kept.** Same contiguity at
   every level, one more indirection, 4.3 MB more.

Locality (*measured*, share of edges whose ends are fewer than 2^7 and 2^15
ids apart): Hilbert today 93.9 % and 99.68 %; either cell-major numbering
90.3 % and 99.83 %. The near-neighbour share drops a little and the
long-range share improves (fewer edges need an exception table if 16-bit
target deltas, OM-10, ever come). Warm query speed should be checked on the
Małopolskie gate in G5 before the choice is final (done: unchanged on
Małopolskie, a little faster on Poland; section 8.4, as built).

In both, every level of the tree is contiguous at once, so the format
doesn't fix a cell size: a 1.x `CellDirectory` chooses its levels (the
regions analysis measured 35 k and 280 k nodes for Poland) from
`CchCellTree`.

### 8.4 How it fits the compiler

1. Build and enhance the road graph, then `renumber_in_package_order` (tile-
   ready ids, unchanged).
2. Compute the elimination order on the renumbered graph, with the tree and
   chains per cell. This moves the order from the package build (where it
   runs on the package's CSR today) to just after the renumbering; it needs
   only `first_out`, `edge_target` and the fixed-point positions.
3. Renumber the road graph a second time by rank with the same
   `permute_nodes`/`permute_edges` machinery. Edges keep their within-node
   order (it uses positions, not ids), shared infos and components follow
   their first edge and node.
4. Build the package sections as today and write `CchCellTree`.

The test `packages_do_not_depend_on_the_order_segments_reach_the_builder`
still holds (the order is a function of the Hilbert-numbered graph). What is
lost is that a node's id no longer depends on its position alone, but on
the whole package's dissection. Nothing depends on that: stable references
use OSM ids, overlay sets bind to the identity hash.

*As built (draft revision 5).* A format-3 compile numbers nodes by rank
(option 1 of section 8.3) whenever it computes a CCH order, and says so with
header layout flag bit 1 (`LAYOUT_NODES_BY_RANK`).
`cch_order::cell_major_order_until` dissects the graph in the package's
Hilbert order (`PackageOrder`) as `elimination_order_until` does and places
the chain nodes by the rule of section 8.2; `renumber_by_rank` then
renumbers the road graph once, by both orders together. It keeps each
node's out-edges in the Hilbert order's (by way, direction, Hilbert target,
segment and length) instead of sorting them by the targets' new ids, so a
node's edges are format 2's in format 2's order. Nodes no edge uses come
after the ranked ones, as before. The package build skips its own CCH order
and writes `CchCellTree` (id 320, conditional on the flag) instead of
`CchRank`, which format 3 retires: the engine's ranks are the identity
(`Sections::cch_ranks`). Format-2 compiles are unchanged.

`CchCellTree`'s root starts after the chain nodes no cell owns (ranked
first) and ends at the last rank, which is the last node edges
use. Open refuses the flag without the section, the section without the
flag, and a tree that is not a dissection tree of the ranks: entries out of
post-order (every subtree one run of entries, its children right before
it), a range out of order, a child outside its parent's gap between chain
nodes and separator, siblings out of rank order or leaving a gap, a root
with a parent or not ending at the node count. An empty tree (no core) is
valid.

*Measured* on Małopolskie (the extract of section 5.6), format 2 against
format 3 of the same build:

| | Format 2 | Format 3 |
|---|---|---|
| CCH arcs (as node pairs, nodes matched by position) | 3,694,694 | 3,694,694, **identical set** |
| Elimination tree | height 524 | **identical parent of every node** |
| `CchRank` / `CchCellTree` | 4,277,308 B | 314,960 B: 15,748 cells, 8,277 leaves, depth 21 |
| Chain nodes before the root (no core) | | 6,216 |
| Package | 184,954,688 B | 175,324,992 B |
| Edges whose ends are < 2^7 / < 2^15 ids apart | 93.9 % / 99.68 % | 90.3 % / 99.83 % |
| Warm request, median (3 alternating runs, 324 cases) | 4.80–5.28 ms | 4.88–5.05 ms |
| First request incl. potentials (`krakow-tarnow-long-regional`) | 297–319 ms | 257–269 ms |
| CCH order in the compile | 1.4 s | 1.8 s (cell-major order and second renumbering) |

Warm speed is unchanged within noise; the first request, which builds the
potentials, is about 15 % faster (not profiled; the rank lookups are gone).
Routes are the same: the regional gate passes on both, and with
ids stripped the Kraków dump is identical and the Małopolskie one differs
only in the alternatives of 3 of 324 cases, where via candidates that tie on
plateau and cost are taken in edge id order. Visited-edge counts move by a
few edges at heap ties. Lists in a result that follow ids
(`junctionJoiningAnglesDeg`, ordered by the joining edges' source nodes, and
rejected correlation candidates, by edge id) come in another order, and a
route from a point to itself can take an edge's twin instead.

*Measured* on Poland (`poland-latest` of 24 November 2026 from
download.openstreetmap.fr; 10,558,753 nodes, 27,284,271 edges), the check
section 8.2 asked for:

| | Format 2 | Format 3 |
|---|---|---|
| CCH arcs (as node pairs, nodes matched by position) | 47,822,666 | 47,822,666, **identical set** |
| Elimination tree | height 1,125 | **identical parent of every node** |
| `CchRank` / `CchCellTree` | 42,235,012 B | 4,424,100 B: 221,205 cells, 116,083 leaves, depth 26 |
| Chain nodes before the root (no core) | | 52,835 |
| Package | 1,971,179,648 B | 1,872,113,152 B |
| Edges whose ends are < 2^7 / < 2^15 ids apart | 93.5 % / 99.68 % | 91.4 % / 99.79 % |
| Warm request, median (Małopolskie corpus and 100 random pairs, 2 alternating runs) | 7.41–8.02 ms | 6.84–7.09 ms |
| First request incl. potentials | 3.21–3.36 s | 2.95–3.25 s |
| CCH order in the compile | 33.7 s | 40.1 s |

With ids stripped the 224 routes are the same but for one case's
alternatives.

### 8.5 Tiled compiles (1.x)

Tile-ready ids were written so a continent can be compiled as tiles that
number themselves from the counts before them. With rank numbering that
still works, if the tile grid is part of the order's definition: a tiled
compile (and the single compile it must equal) dissects each tile on its own
graph, with the nodes that have edges into other tiles forced to the top
separator, and orders the tiles along the Hilbert curve. A tile's ranks then
depend only on the tile; a second pass resolves edges into neighbour tiles
once their numbering is known. A compile of a single extract is one tile and
keeps the free dissection. This is REG-5a/REG-7's business; format 3 only
needs `RegionInfo`'s cut rule (`dissection-cell` or `polygon`) to record which
was used.

## 9. A global lattice (REG-11)

### 9.1 Definition

Every gridded section uses one angular lattice: posts at
`(i × s_lat, j × s_lon)` ticks from 0° N, 0° E, where a tick is 1/120″,
with `i`, `j` signed 32-bit integers and `s_lat`, `s_lon` whole divisors of
432,000 ticks, a degree (so whole degrees are post lines, where DEM source
tiles meet). 1″ is 120 ticks, 3″ is 360, and ½″ (60) stays possible for a
15 m source such as GEM-15 without another lattice; GLO-30's 1.5″ columns above
50° N (180) and WorldCover's 0.3″ (36) are whole ticks too, so resampling is
exact integer arithmetic. Post indexes still fit an i32 at ½″ (2.6 M posts
around the globe). A grid section states its `(s_lat, s_lon)` and stores
data in blocks of 64 × 64 posts, block
`(floor(i / 64), floor(j / 64))`, as a sorted block index and per-block
offsets, so only covered blocks take space. Global post indexes `(i, j)`
break ties (lexicographically), never a package-local index.

So two regions' grids of the same spacing tile exactly, their overlap in the
halo is byte-identical, and a raster search (X4) gives the same path in
whichever region answers. A bundle fixes one spacing per kind of grid for all
its members; the 1.0 compiler uses `s_lon = s_lat` everywhere.

### 9.2 Users

| Grid | Spacing | Values |
|---|---|---|
| Request grid (section 9.3) | 12″ | edge lists |

The terrain grids (DEM, steepness, land cover) are not in format 3. They are
drafted on this lattice in `format-4.md`, which is why the ticks allow ½″,
GLO-30's 1.5″ and WorldCover's 0.3″.

### 9.3 The request grid

Today `RequestGrid` is a dense grid of 0.003° cells over the package's
bounding box with a u32 start per cell (`GridCellStart`, 1.49 MB for 468 ×
794 cells on Małopolskie, *measured*). For Europe's box that is about 1–2 GB
of mostly empty starts, and the planet's 6.8 × 10^9 cells overflow u32
(the compile analysis). Format 3 puts it on the lattice: 12″ cells (0.00333°,
about 370 m by 240 m at 50° N, close to today's 10.8″, which is not a
divisor of a degree), in 64 × 64-cell blocks; `GridBlocks` (id 138) lists the
covered blocks with a u64 key and a u64 base into `GridEntries`, and
`GridCellStart` (id 139) holds 4,096 + 1 block-relative u32 starts per
covered block. Memory follows the road network, not the bounding box, and a
cell directory can page blocks with cells. Candidate order must not depend on
the cell size. If it turns out to, the change shows in the baselines the bump
re-records anyway (section 12).

*As built (draft revision 6).* `PackageParams` key 11 states the spacing
(1,440 ticks both ways), so a later build can change it without a new
section. A block's key is its (row, column) block index, each half's sign
bit flipped and the row in the high 32 bits, so keys sort south to north
and then west to east; `GridBlocks` holds `key u64, base u64` per covered
block, sorted by key without repeats, and `GridBlockCellStart` (139) holds
4,097 block-relative u32 starts per block, cells in row-major order. A
cell's entries are `GridEntries[base + start[c] .. base + start[c + 1]]`;
the bases run from 0 without gaps, and the last block ends at the entry
count. A lookup binary-searches the blocks a box meets. Both the compiler and
the engine place a coordinate with `lattice_cell`, the floor of its degrees
times the cells per degree. An entry covers the cells its shape segments'
boxes meet, as in format 2, except that a segment crossing more than one
0.02° detail cell covers only its box's cells within the detail cells it
crosses: the lookup keeps a segment only if it crosses one of the query
envelope's detail cells, so it finds the same edges, and a sea ferry no
longer covers millions of cells of open sea. The open checks refuse unsorted or repeated
keys, bases with gaps, starts that fall, don't start at 0 or don't come
4,097 to a block, a last block that misses the entry count, and a spacing
that is missing or doesn't divide a degree.

## 10. Width limits found at scale

From the compile analysis (section 3) and the regions analysis (section 1.1), with
Europe at 330–400 M edges and the planet at 1.0–1.15 G (*estimated* there):

| Limit | Where | Breaks at | Format 3 |
|---|---|---|---|
| `ShapeStart` u32 byte offsets | `format.rs`; the compiler refuses past 4 GiB of shapes | ~880 M edges (planet) | u64 (id 135); +0.3 MB on Małopolskie, since it stores every 16th shape |
| `AttrClassStart`, `StringStart` u32 byte offsets | `format.rs` | byte pools past 4 GiB (planet, *estimated*) | u64 (ids 136, 137) |
| Dense request grid, u32 cell index | `package_build/request.rs` | Europe ~1–2 GB of starts; planet overflows | sparse lattice grid (section 9.3) |
| CCH arc ids, 31 bits (`UP_BIT`) | `package/cch.rs` (engine; it builds no potentials past it) | ~2.1 G arcs: Europe close, planet over | engine change, not format; stored `CchFirstUp` is u64 (section 6) |
| Cost tuple index u16 (`MAX_COST_TUPLES`) | `SharedInfoCostTuple` | 65,536 distinct tuples; Małopolskie has 3,927 (*measured*) | u32 (+2.6 MB on Małopolskie), decided 2026-11-23: Poland has 11,028 and Germany 35,993 (55 % of u16), so a Europe build would likely overflow u16 (section 13) |
| Node and edge counts, u32 | everywhere | ~4.29 G (the planet is ~1.1 G edges) | none; the compiler refuses past it with a typed error |
| `GridEntries` count u32 | request grid | 0.69 entries per edge on Małopolskie (*measured*), ~0.8 G on the planet | none |

Every other `*Start` array counts elements of a section bounded by an u32
count (edges, shared infos, restrictions) and stays u32.

## 11. What stays out of the bump

- **Off-road terrain** (elevation profiles, DEM grid, steepness, barrier
  lines, land cover): kept for format 4 (`format-4.md`, Anton, 2026-11-24).
  Per-segment elevation (`SegmentElevation`, section 6.1) was moved into
  format 3 as an optional section on 2026-12-03.
- **Content sections** (directional destinations, conditional turn
  restrictions, truck limits) and
  **stored potentials and the cell directory**: optional sections, one
  release at a time after the bump, on reserved ids.
- **Cliques, bounds, component portals**: not written before 1.0 (the
  regions analysis, section 6.7). Owner bits, portal edges, portal
  references and neighbours are read, and written by a virtual seam and
  by a container compile with one neighbour (section 6, as built).
- **The OM-10 diet** (durations as a speed index, 16-bit deltas for edge
  targets and twins) and SC-8's correlation boxes. These change core sections,
  so under "one id, one layout" and the 1.x policy (section 13) they ride
  the bump or wait for a format 4. They are hot-path decoding changes (item
  29 of the performance analysis, about −28 MiB, −16 %, *estimated*) and
  need their own measurement.
  Recommended: prototype the edge-target and twin deltas on the rank
  numbering (99.83 % of edges fit 16 bits, *measured*) before the freeze, and
  include them only if the gate shows no slowdown; leave the speed index out.
- **The sparse search state** (REG-12): no format change; it can land
  before the bump.
- **Region-qualified ids in results, overlay sets per region, `region_missing`,
  C ABI 2 open from a source**: wire and ABI (REG-4, API-5, FFI-4), not
  format. Format 3 supplies what they need: `RegionInfo`, `NodeSourceId`,
  the identity hash.

## 12. Migration and implementation

**Reading.** An engine with format 3 reads formats 2 and 3:
`MIN_READ_FORMAT_VERSION` stays 2 for at least one release after the bump,
as the format rule says. The format-2 path maps its positional slots to ids
and synthesizes what format 3 states explicitly (profile slots from the
header, params from the JSON metadata, ids from `EdgeId`), so the engine
above the format crate sees one shape. For a format-2 package
`datasetHash` and `contentHash` are both the root checksum.

**Writing.** The compiler writes only format 3. Recompiling changes edge ids
(rank numbering) and the dataset hash once, so overlay sets bound by edge id
need rebinding (stable references survive), and route dumps may change at
ties, as they did with tile-ready ids. Monaco info, the Kraków and the
Małopolskie baselines are re-recorded once, in the release that ships the
bump.

*As built (0.5).* A compile, the C ABI's compile and the JSON compile
request write format 3. The library can still write format 2
(`PackageFormat::V2`, and the hidden `wayfarer compile --package-format 2`)
for apps whose engines are older than 0.5; nothing else does, and the tests
that name the road graph's own ids build format 2. The package build
renumbers a graph that a compile hasn't put in package order
(`has_package_order_ids`), so a format-3 package of any road graph builds
in memory, with new ids. The CCH order runs at the start of a format-3
build, so its progress reports as the build's start and the `cch_order`
stage completes at once. `fixtures/routing/format-3/` holds the frozen
format-3 fixture. Monaco info, the Kraków centre baseline and the
Małopolskie baseline are re-recorded: the same routes and costs, other ids
and a few visited edges.

**Building it on `main`.** Format 3 is several PRs, and packages written by
`main` between them must not be mistaken for the final format. Until
`chore/format-3-release` the writer sits behind a compiler switch that is off
by default, so default compiles stay format 2 and byte-identical. Draft
revision 1 kept format 2's profile columns and heuristic costs at header
offsets 96 and 104; draft revision 2 moves them to `ProfileSlots`, and the
header is zero from 88 to the checksum. Draft revision 3 writes the
attribute-class record revision in `AttrClassBytes`' `param`. The first PR
sets the version to 3 and writes `PackageParams` key 10 (draft revision);
each later PR that changes bytes raises it, and an engine refuses any draft
revision but its own; the last PR removes the key. Suggested order:

1. `feat/format-3-table`: tagged table, flags, table offset, both hashes,
   `PackageParams`, retired reserved sections, implied ids, the format-2
   read path; QA-5 fuzz target for the header and table (duplicate ids,
   unknown REQUIRED ids, element size and flag mismatches, overlaps, a table
   before and after the sections).
2. `feat/format-3-profile-slots`: `ProfileSlots`, u16 masks, u32 barrier
   access (section 7).
3. `feat/format-3-leg-attrs`: revision-tolerant `LegAttrs` and correlation
   records; fuzz the decoder with longer and shorter records.
4. `feat/format-3-identity`: `RegionInfo`, `NodeSourceId`, the wire's
   `contentHash`.
5. `feat/cell-major-numbering` (G5): chains per cell, rank numbering,
   `CchCellTree`, repeated on Poland.
6. `feat/format-3-widths`: u64 offsets, the lattice request grid, the u32
   cost tuple index.
7. `chore/format-3-release`: remove the draft key, re-record baselines,
   release notes.

Before the freeze: EXP-5b step 1 (search across a virtual seam inside one
package) checks that `RegionInfo`, `PortalEdge`/`PortalRef` and the cell
tree carry what a seam needs, so that a 1.x bundle doesn't need a format 4.

## 13. Decisions

Anton confirmed every recommendation below on 2026-11-22.

- **D5, format 3 shape.** Optional sections addable after the bump, a
  per-section REQUIRED flag (no separate header bitset), an identity hash
  separate from the content hash, u16 profile access with a slot table.
- **D12, regions scope.** Poland on a phone offline is a 1.x goal; its
  format-3 hooks (cell-major numbering, reserved cell ids) are in 1.0.
- **1.x policy on REQUIRED sections.** A 1.x compiler writes a REQUIRED
  section that 1.0 doesn't know only when the compile request asks for the
  feature that needs it, and the release notes name the oldest engine that
  reads such packages. (Not chosen: no new REQUIRED sections in 1.x at all,
  which would turn any feature that changes how a core section is read into a
  format 4.)
- **Numbering.** Node id = CCH rank with chains per cell (section 8.3, option
  1); `CchRank` is retired. G5 still repeats the fill check on Poland and
  measures warm queries on the Małopolskie gate; if those show a regression,
  option 2 (cell-major groups keeping `CchRank`) is the fallback.
- **OSM node ids in every package.** `NodeSourceId` is mandatory (+6.4 MB,
  3.5 % on Małopolskie), so API-5's resolver works on every 1.0 package.
- **OM-10 deltas.** 16-bit edge-target and twin deltas go into the bump only
  if a prototype on the rank numbering shows no slowdown on the gate;
  otherwise they wait for a format 4. The duration speed index stays out.
- **Cost tuple index.** u32 (Anton, 2026-11-23). `costTupleCount` is
  11,028 for Poland and 35,993 for Germany (2026-11-23 extracts), and
  Germany's is 55 % of u16's 65,536, too close for a format that must carry
  every 1.x package. It lands with the other widths (`feat/format-3-widths`).

## Appendix: how the numbers were taken

- Package: `wayfarer compile malopolskie-261118.osm.pbf --country PL` from
  `main` at `5cb573c`, release build, 4-core cloud machine (15 s); section
  sizes from `wayfarer verify`. Byte length 184,954,112, as the tile-ready
  ids PR reported.
- Implied ids: `EdgeId[i] == i` for every edge and `NodeIdDelta[i] == i` for
  every node, read from the file.
- Chains per cell and locality: a scratch Rust tool (not committed) that opens
  the package, re-runs the dissection with its tree recorded (a copy of
  `cch_order.rs` made for the regions analysis;
  its order equals the stored `CchRank`), records each chain node's two
  neighbours when it is eliminated, builds the per-cell order, and compares
  the filled graph of both orders by symbolic elimination (higher neighbours
  of each node merged into its lowest one), as sets of node pairs, plus the
  elimination-tree parent of every node. Locality counts directed edges by
  `|id(target) - id(source)|` under each numbering.
