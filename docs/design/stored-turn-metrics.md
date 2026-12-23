# Stored turn metrics: the customized turn CCH in the package

Status: built, opt-in (`--stored-turn-metrics P,...`,
`CompileRequest.storedTurnMetrics`). Measurements of 2026-12-23, 4 cores.

## 1. Why

The turn CCH (`wayfarer/src/package/turn_cch.rs`) answers large vehicle
matrices about ten times faster than cell by cell and bounds walking routes
more tightly than the node potentials do. A host has to ask for it
(`RoutingPackage::prepare_turn_potentials`), and building it costs far more
memory than using it: on Poland (27.4 M edges, 486 M arcs) preparing the car
takes 38 s, peaks at 10.5 GiB and keeps 5.6. What a query reads is the
finished metric's usable arcs, about half of all arcs in the two directions
together. A package can store those.

A matrix that is worth it also prepares its metric itself
(`RoutingPackage::set_matrix_preparation_limit`: by default within 2 GiB on
desktop, about 5 million edges). A stored metric saves that too, and is the
way to fast matrices on a package past the limit.

## 2. What is stored

One metric per profile named, the one its requests gain from
(`wayfarer_costing::turns::StoredTurnMetric::of`):

| Profile | Metric | Used by |
|---|---|---|
| `wheeled`, `tracked`, `truck` | that of strict matrix passes: destination-only edges unusable | matrices of 100 cells or more |
| `emergency` | its column as it is (it may cross destination-only roads) | the same |
| `on_foot`, `legged`, `bicycle` | the column as it is | routes |

Not a vehicle's routes: with turn-aware bounds a car search settles fewer
edges (Poland: 2,804 against 3,902 at the median) but takes longer, 12
against 8 ms, so the engine bounds vehicles' routes with the node potentials
even when a turn metric is there. Nor the metric of a matrix's second pass
(the few cells no strict path reaches): a matrix with enough of them to pay
for it builds it within its limit, and otherwise searches them cell by cell.

The turn graph's vertices are the package's edges and, for the vehicles'
restrictions of several turns (via ways), copies of edges
(`wayfarer_package::turn_cch::TurnStates`): an edge has one copy per
restriction a path can be part of the way through on it, and the turn that
would complete the restriction is left out at the copy. So a vehicle's
metric keeps every turn restriction. Restrictions that bind only walkers or
cyclists have no copies: routes read their potentials edge by edge, which
needs one vertex an edge to stay consistent. Małopolskie's 2.57 M edges get
250 copies.

Five sections, format 3 only, u32 or f32 elements
(`docs/design/format-3.md`, section 6):

| Id | Section | Length | `param` |
|---|---|---|---|
| 640 | `TurnRank` | vertices | the turn costs' revision |
| 641 | `TurnParent` | vertices | the metrics' bits |
| 642 | `TurnArcFirst` | 2 × metrics × (vertices + 1) | the metrics' bits |
| 643 | `TurnArcHead` | usable arcs | the metrics' bits |
| 644 | `TurnArcWeight` | usable arcs | the metrics' bits |

A metric's bit is 2 × its profile's slot, plus 1 for a strict matrix pass's.
Heads and weights lie metric by metric in bit order, up then down, and each
rank's arcs are where `TurnArcFirst` says within its direction.

Vertices are the edges in order, then the copies. Left out, because they
are derived in one pass when needed: the copies, which follow from the
package's restrictions, and the edge of each rank. Also left out: the
triangles a matrix unpacks its paths with (`Triangles`), which it finds a
vertex at a time as its paths need them.

## 3. Turn costs and their revision

A metric's weights hold turn costs, gates' and barriers' costs and turn
restrictions, which the engine otherwise evaluates as it searches. They
moved to `wayfarer_costing::turns`, which both the compiler and the engine
use. `TURN_COST_REVISION` names their values and `TurnRank` records it; an
engine of another revision leaves the stored metrics alone, and a host can
still have it build its own. A test pins a hash of every turn cost to the
revision, so a change to them can't go without a new one. The revision also
names the turn graph's vertices: 2 added the copies of section 2, so
metrics stored by revision 1 are not used, and the package has to be
compiled (or run through `store_turn_metrics`) again to have them.

The edge costs in the metric are the package's stored column, so a package
of an older costing model is no special case: the engine scales the metric
to its own costs as it does a built one's.

## 4. Writing

The compiler writes the package first, then maps the finished temp file,
builds the metrics from it and appends them
(`PackageFile::append_turn_metrics`): the new sections go where the table
was, and the table and header are written after. The ids are the highest in
the format, so the file is the bytes a writer holding every section would
write. The build's own memory is free by then, so a compile peaks at the
larger of the two, not their sum.

The sections are neither REQUIRED nor IDENTITY: the dataset hash is the
same with and without them, and an engine that doesn't know them skips them.
A container of a bundle stores none.

`cargo run --release -p wayfarer --example store_turn_metrics` does the same
to a package already compiled.

## 5. Checks

- **Open** checks what a query relies on: the ranks are a permutation,
  parents and heads lie above their rank, every head is an ancestor of its
  rank in the elimination tree, offsets and heads ascend, and weights are
  finite and not negative. A trusted open skips it.
- **`verify`** (`RoutingPackage::verify`, `wayfarer verify`; not
  `PackageFile::verify`, whose crate doesn't know the turn costs) checks that
  the order is the one the node order gives and that each metric is the
  customized one bit for bit, without building the topology. Customization
  makes an arc the least of its turn and its lower triangles' sums, whose
  sides are lower arcs. So the stored arcs are right when each equals that
  least value computed from the stored arcs themselves, and none is
  missing. That takes one direction's weights of memory: 1.4 GiB on Poland,
  where `verify` takes 27 s instead of 6.

## 6. Measured

The car's metric, 4 cores. Małopolskie and Poland are at revision 2, where a
matrix finds triangles as its paths need them; Czechia is from revision 1,
where the first matrix found them all:

| | Małopolskie | Czechia | Poland |
|---|---|---|---|
| Package without / with | 204 / 374 MiB | 693 / 1,358 MiB | 2.1 / 4.3 GiB |
| Building it (after the compile) | 2.2 s | 6.9 s | 31 s, 7.8 GiB peak |
| Open without / with | 0.05 / 0.1 s | 0.17 / 0.4 s | 0.4 / 1.0 s |
| Memory kept by routes | as without | as without | as without (1.05 GiB) |
| Matrix, cell by cell | 300 × 300: 39 s | 100 × 100: 6.4 s | 300 × 300: 64 s |
| Matrix, first / next | 300 × 300: 0.6 / 0.15 s; 1,000 × 1,000: 3.8 / 1.1 s | 300 × 300: 29 / 6.5 s | 300 × 300: 3.3 / 0.5 s |

Memory is the process's own (anonymous), without the mapped file, whose
pages the system can drop. The first 300 × 300 on Poland takes 2.3 GiB at
its peak, and under 0.7 GiB stays after the next three.

Walking on Czechia (its metric adds 1.2 GiB there): the median search stays
at about 20 ms and the p95 goes from 154-200 ms to 93-149 ms (100 random
routes, four runs each way).
