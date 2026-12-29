# Packed edges

Design of how a format-3 package stores what every search reads of an edge:
target, twin, access, flags, road rank, junction byte, inferred speed and the
duration in each cost column (`wayfarer-package/src/edges.rs`). Until 0.8
each was an array of its own: 15 bytes an edge and 4 per cost column, 23 with
the default two. Packed they take 6.4 bytes and some small tables, and give
the same values to the last bit.

## 1. Why

They were the largest part of a package: on Poland (27,415,580 edges) 601 of
2,302 MiB, a quarter. A search reads several of them per edge, each from
another page on a cold start.

Three things make those bytes redundant:

- **Nodes are numbered by the cell tree** (`format-3.md` section 8), so most
  edges end near where they start, and most twins are near their edge.
- **Most field combinations repeat.** Access, flags, rank, junction byte and
  inferred speed come from the way's tags.
- **A duration is a length times a pace.** The compiler divides the edge's
  length by a speed out of a small set of them.

## 2. Layout

Header layout flag bit 2 (`LAYOUT_PACKED_EDGES`) says that the package holds
the sections below, and not `EdgeTarget`, `EdgeTwin`, `EdgeAccess`,
`EdgeFlags`, `EdgeRoadRank`, `EdgeJunction`, `EdgeInferredSpeed` and
`EdgeDuration`. All are REQUIRED and IDENTITY.

| Id | Section | Element |
|---|---|---|
| 143 | `EdgeBlocks` | 64 bytes for ten edges |
| 144 | `EdgeFarTarget` | u32 edge, u32 target |
| 145 | `EdgeFarTwin` | u32 edge, u32 twin |
| 146 | `EdgeClassFields` | u64 per class |
| 147 | `EdgeClassPace` | f64 per class and cost column |
| 148 | `EdgeExactDuration` | u32 column, u32 edge, f32 bits |
| 149 | `LoneInTarget` | u32 target per row of `LoneInEdge` |

A block is one cache line and holds edges `10b` to `10b + 9`:

| Offset | Field |
|---|---|
| 0 | u32 base node |
| 4 | ten i16: target - base; -32,768: in `EdgeFarTarget` |
| 24 | ten i16: twin - edge; -32,768: in `EdgeFarTwin`; -32,767: no twin |
| 44 | ten u16: class |

The last block's unused places are zero. The lists are sorted by edge, the
last one by column and edge, and are searched by bisection.

`LoneInTarget` holds nothing new. `LoneInEdge` lists the edges without a twin
by target, and a search for the ones into a node reads some twenty targets
spread over the package: next to each other they take a few cache lines and
pages instead.

A class is a combination of all the fields that remain. Its `u64` holds the
access word in bits 0-15, the inferred speed in 16-31, the flags in 32-39,
the road rank in 40-47 and the junction byte in 48-55; bits 56-63 are zero.
Classes are numbered the commonest first, so that most edges' classes share a
few cache lines, and then by their fields and paces, so that the same edges
give the same bytes on any thread count.

## 3. Durations

The class has a pace per cost column, in seconds a metre as f64. The edge's
duration is `(length as f64 * pace) as f32`, which is how `EdgeDuration`'s
value came about, but for the rounding of the pace. The compiler tries the
paces it has for the column on each edge and only takes one that gives the
stored bits. An infinite pace says that the column can't use the edge. NaN
says that the edges' durations are in `EdgeExactDuration`: the compiler lists
an edge there when no pace gives its bits.

## 4. Fallback and compatibility

The arrays stay when packing would not pay: with more than 65,536 classes,
or when a list would hold more than a sixteenth of the edges. Such a package
doesn't set the flag, and reads as before.

A reader that knows the flag opens both layouts, and format 2. Every read
goes through an accessor of `Sections` that picks the layout. Readers of 0.8
and before refuse a packed package as `TooNew`, because of the unknown layout
flag. The packed sections are what the identity hash covers in place of the
arrays, so the same extract packed and not has two dataset hashes, and
overlay sets bound to one don't match the other.
`CompileRequest::packed_edges` (hidden, `--unpacked-edges` in the CLI)
keeps the arrays for them.

## 5. Checks

`open` checks the class tables (known fields, no negative pace) and the lists
(sorted, within the package), and then per edge that its target and class
exist and that every value said to be listed is. A trusted open checks the
class tables, and a cell's edges with the cell. The cell directory's hashes cover the blocks of a
cell's edges, by page as for other per-edge sections; the class tables and
lists are shared by all cells and covered by the package's section hashes.

## 6. Measured

Builds before and after on the same machine (4 cores, 2026-12-24), warm
timings from alternating runs.

| | Małopolskie | Poland |
|---|---:|---:|
| edges | 2,570,724 | 27,415,580 |
| classes | 4,624 | 13,099 |
| targets listed | 3,103 | 40,967 |
| twins listed | 8,290 | 109,172 |
| durations listed (two columns) | 2,366 | 37,848 |
| the fields before | 56.4 MiB | 601.3 MiB |
| the fields packed | 15.9 MiB | 169.5 MiB |
| package before | 213.5 MiB | 2,302.5 MiB |
| package packed | 173.1 MiB | 1,870.6 MiB |

A cold drive on Poland (25 of 322 km on average, the file dropped from the
page cache before each) needs 11.2 MiB of the file instead of 13.7, and with
the system's read-ahead reads 69.8 MiB instead of 92.0. Routes, matrices and
isochrones are the same, bit for bit. Warm, 100 drives across Poland take
10.4 ms on average with either layout (seven runs each), and 150 walks of a
few kilometres 2.0 to 2.5 ms (four). Matrices and isochrones on Małopolskie
are even too, and so is compiling it (8.4 to 9.1 s, 0.55 GiB at the peak).

What kept warm queries as fast: `LoneInTarget` (without it a drive on Poland
took 3 % longer), an edge's two ends read with one look at its block
(`Sections::edge_ends`), a read-ahead of an isochrone's next edges that
touches the block once instead of unpacking each field, and durations with
one rare branch instead of a test for roads that a column can't use, which
is hard to predict. Without the last two small isochrones took up to 15 %
longer.
