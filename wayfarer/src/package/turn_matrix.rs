//! Exact many-to-many matrices on the turn CCH (see `package::turn_cch`):
//! elimination-tree searches from every source and target, buckets at the
//! targets' ancestors, and exact totals summed over the unpacked paths.
//!
//! 1. **Searches.** A source's candidates seed their turn-graph vertices
//!    (the end of the candidate's edge) at what the cell search charges
//!    there (`q(o) (1 - fraction) + approach`), and every ancestor in the
//!    elimination tree gets its distance over upward arcs, in rank order. A
//!    target's candidates seed theirs at `q(d) fraction + approach - q(d)`
//!    (the arc into `d` charges all of `q(d)`), over downward arcs. Every
//!    shortest path of a CCH is an up-down path through a common ancestor,
//!    so a cell's cost is the least sum over the ancestors both reach
//!    (bucket scans).
//! 2. **Exact totals.** The metric is f32 rounded down; the reported cost,
//!    duration and distance are f64 sums over the path's edges, as the cell
//!    search sums them (up to the order of the additions): each arc keeps
//!    the triangle it was customized from ([`Unpacking`]), the arcs on the
//!    searches' trees are unpacked once per request into per-arc sums, and
//!    each tree slot accumulates them from its seed, so a cell is one
//!    addition.
//! 3. **Fallback.** A path is the query's only where the metric is: a path
//!    that enters an edge whose query cost differs from the column's (a
//!    blocked edge, an unblocked destination-only pocket), or the target of
//!    a complex restriction, or a cell whose endpoints share an edge or
//!    start at an edge's very end (where the cell search waives a turn or a
//!    restriction), is left to the cell search ([`TurnCell::Search`]).

use rayon::prelude::*;
use rustc_hash::FxHashSet;
use wayfarer_package::cch::NO_NODE;

use super::cch::{CompactMetric, DirectedArcs};
use super::columns::CostColumn;
use super::search::SEED_TRAVERSED_FRACTION_EPSILON;
use super::search::analysis::AnalysisPoint;
use super::turn_cch::turn_cost;
use super::{EDGE_FLAG_COMPLEX_RESTRICTION_TO, SearchGraph};

/// Per directed arc of a [`CompactMetric`] (up arcs first, then down), the
/// lower vertex of the triangle its weight came from, or [`NO_NODE`] for a
/// turn.
pub(crate) struct Unpacking {
    mid: Vec<u32>,
}

impl Unpacking {
    /// The triangles of `m`'s arcs; `turn(e, f)` is the weight the metric
    /// was customized from (infinite for no turn or a banned one).
    pub(crate) fn build(
        g: &SearchGraph<'_>,
        m: &CompactMetric,
        turn: impl Fn(u32, u32) -> f32 + Sync,
    ) -> Self {
        let n = m.node_count();
        let up_in = transpose(&m.up, n);
        let down_in = transpose(&m.down, n);
        let turn = &turn;
        let has_turn = &|e: u32, f: u32| g.edge_source(f as usize) == g.edge_target[e as usize];
        let (up_in, down_in) = (&up_in, &down_in);
        let mid_of = |arcs: &DirectedArcs, upward: bool| -> Vec<u32> {
            (0..n)
                .into_par_iter()
                .with_min_len(1 << 10)
                .flat_map_iter(|x| {
                    let range = arcs.arcs(x);
                    let into = if upward { down_in } else { up_in };
                    range.map(move |a| {
                        let (y, w) = (arcs.head[a], arcs.weight[a]);
                        let (e, f) = if upward {
                            (m.node[x], m.node[y as usize])
                        } else {
                            (m.node[y as usize], m.node[x])
                        };
                        if has_turn(e, f) && turn(e, f) <= w {
                            return NO_NODE;
                        }
                        let (mut best, mut mid) = (f64::INFINITY, NO_NODE);
                        // Up: x → z (down arc at z, head x) then z → y (up
                        // arc at z, head y). Down: y → z (down arc at z,
                        // head y) then z → x (up arc at z, head x).
                        for (z, first) in into.of(x) {
                            let second = if upward {
                                find(&m.up, z as usize, y)
                            } else {
                                find(&m.down, z as usize, y)
                            };
                            let Some(second) = second else {
                                continue;
                            };
                            let (a, b) = if upward {
                                (m.down.weight[first as usize], m.up.weight[second])
                            } else {
                                (m.up.weight[first as usize], m.down.weight[second])
                            };
                            let value = f64::from(a) + f64::from(b);
                            if value < best {
                                best = value;
                                mid = z;
                            }
                        }
                        mid
                    })
                })
                .collect()
        };
        let mut mid = mid_of(&m.up, true);
        mid.extend(mid_of(&m.down, false));
        Self { mid }
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        self.mid.len() * 4
    }
}

/// The arc of `arcs` at `x` with head `y`.
#[inline]
fn find(arcs: &DirectedArcs, x: usize, y: u32) -> Option<usize> {
    let range = arcs.arcs(x);
    arcs.head[range.clone()]
        .binary_search(&y)
        .ok()
        .map(|at| range.start + at)
}

/// By head, the arcs of one direction into it: (lower vertex, arc).
struct Transposed {
    first: Vec<u32>,
    tail: Vec<u32>,
    arc: Vec<u32>,
}

impl Transposed {
    fn of(&self, y: usize) -> impl Iterator<Item = (u32, u32)> + '_ {
        let range = self.first[y] as usize..self.first[y + 1] as usize;
        self.tail[range.clone()]
            .iter()
            .copied()
            .zip(self.arc[range].iter().copied())
    }
}

fn transpose(arcs: &DirectedArcs, n: usize) -> Transposed {
    let mut first = vec![0u32; n + 1];
    for y in &arcs.head {
        first[*y as usize + 1] += 1;
    }
    for y in 0..n {
        first[y + 1] += first[y];
    }
    let mut fill = first.clone();
    let mut tail = vec![0u32; arcs.head.len()];
    let mut arc = vec![0u32; arcs.head.len()];
    for x in 0..n {
        for a in arcs.arcs(x) {
            let y = arcs.head[a] as usize;
            let at = fill[y] as usize;
            tail[at] = x as u32;
            arc[at] = a as u32;
            fill[y] += 1;
        }
    }
    Transposed { first, tail, arc }
}

/// A cell's outcome.
#[derive(Debug, Clone, Copy)]
pub(crate) enum TurnCell {
    Path {
        /// Without approach costs and access stretches.
        cost: f64,
        duration_s: f64,
        distance_m: f64,
        origin_index: usize,
        destination_index: usize,
    },
    NoPath,
    /// Left to the cell search (see the module docs).
    Search,
}

/// The query a turn matrix answers: its edge costs (at least the metric's
/// column on every edge), durations, and the edges whose paths it leaves to
/// the cell search.
pub(crate) struct TurnMatrixQuery<'a> {
    pub column: CostColumn<'a>,
    /// The query's cost of an edge.
    pub edge_cost: &'a (dyn Fn(u32) -> f32 + Sync),
    /// The stored column the metric was customized from.
    pub stored: &'a [f32],
    pub transitions: Option<crate::transitions::Transitions>,
    /// Edges a returned path may not enter (left to the cell search).
    pub avoid: &'a FxHashSet<u32>,
    /// The profile whose complex restrictions apply.
    pub profile_bit: u16,
}

/// One endpoint's elimination-tree search: by slot (ancestors in rank
/// order), the distance, the slot and arc it came from, the candidate it
/// started at, and once summed, the exact totals from the seed.
struct Reach {
    rank: Vec<u32>,
    dist: Vec<f64>,
    pred: Vec<u32>,
    arc: Vec<u32>,
    root: Vec<u32>,
    /// A seed slot's totals (an untraversed candidate's first turn).
    start: Vec<Sums>,
    sums: Vec<Sums>,
}

#[derive(Clone, Copy, Default, Debug)]
struct Sums {
    cost: f64,
    duration_s: f64,
    distance_m: f64,
    /// Why the path is left to the cell search, if it is (bits: 1 an edge
    /// whose query cost is not the column's, 2 a complex restriction's
    /// target, 4 an edge to avoid).
    search: u8,
}

impl Sums {
    fn plus(self, other: Sums) -> Sums {
        Sums {
            cost: self.cost + other.cost,
            duration_s: self.duration_s + other.duration_s,
            distance_m: self.distance_m + other.distance_m,
            search: self.search | other.search,
        }
    }
}

const NO_SLOT: u32 = u32::MAX;

/// A search's seed: a turn-graph vertex (by rank), its distance, the
/// candidate it stands for, and the totals already on it.
struct Seed {
    rank: u32,
    dist: f64,
    candidate: u32,
    start: Sums,
}

impl Reach {
    /// From `seeds` (vertex rank, initial distance, candidate), upward
    /// (`upward`: over up arcs, a source's search; else down arcs, a
    /// target's).
    fn new(m: &CompactMetric, seeds: &[Seed], upward: bool) -> Self {
        let mut rank = Vec::new();
        for Seed { rank: r, .. } in seeds {
            let mut x = *r;
            while x != NO_NODE {
                rank.push(x);
                x = m.parent[x as usize];
            }
        }
        rank.sort_unstable();
        rank.dedup();
        let len = rank.len();
        let mut dist = vec![f64::INFINITY; len];
        let mut pred = vec![NO_SLOT; len];
        let mut arc = vec![NO_SLOT; len];
        let mut root = vec![NO_SLOT; len];
        let mut start = vec![Sums::default(); len];
        for seed in seeds {
            let slot = rank.binary_search(&seed.rank).expect("a seed's own rank");
            if seed.dist < dist[slot] {
                dist[slot] = seed.dist;
                root[slot] = seed.candidate;
                start[slot] = seed.start;
            }
        }
        let (arcs, offset) = if upward {
            (&m.up, 0)
        } else {
            (&m.down, m.up.head.len() as u32)
        };
        for i in 0..len {
            let d = dist[i];
            if !d.is_finite() {
                continue;
            }
            let range = arcs.arcs(rank[i] as usize);
            let mut from = i;
            for a in range {
                let y = arcs.head[a];
                // Heads ascend, and every head is an ancestor: search on.
                while rank[from] != y {
                    from += 1;
                }
                let value = d + f64::from(arcs.weight[a]);
                if value < dist[from] {
                    dist[from] = value;
                    pred[from] = i as u32;
                    arc[from] = a as u32 + offset;
                    root[from] = root[i];
                }
            }
        }
        Self {
            rank,
            dist,
            pred,
            arc,
            root,
            start,
            sums: Vec::new(),
        }
    }
}

/// The cells `pairs` (source, target) of a matrix whose endpoints have the
/// candidates `sources` and `targets`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn turn_matrix(
    g: &SearchGraph<'_>,
    m: &CompactMetric,
    unpacking: &Unpacking,
    q: &TurnMatrixQuery<'_>,
    sources: &[Vec<AnalysisPoint>],
    targets: &[Vec<AnalysisPoint>],
    pairs: &[(usize, usize)],
) -> Vec<TurnCell> {
    let cost = |edge: u32| f64::from((q.edge_cost)(edge));
    let traversed = |point: &AnalysisPoint| {
        (1.0 - point.fraction).clamp(0.0, 1.0) > SEED_TRAVERSED_FRACTION_EPSILON
    };
    // An untraversed candidate's first turn, as the cell search charges it:
    // exactly, with no restriction.
    let first_turn = |e: u32, f: u32| -> Sums {
        let sums = turn_sums(g, q, e, f);
        Sums {
            search: sums.search & SEARCH_AVOID,
            ..sums
        }
    };
    // A target whose candidates the metric does not stand for exactly (on
    // an edge whose query cost is not the column's) leaves its cells to
    // the cell search.
    let exact_edge = |edge: u32| {
        let c = (q.edge_cost)(edge);
        !c.is_finite() || c.to_bits() == q.stored[edge as usize].to_bits()
    };
    // A source's own edge costs only `q(o) (1 - fraction)`: the metric's
    // turns charge their heads. An untraversed candidate (at its edge's
    // very end) is no turn's tail for restrictions, so it seeds the edges
    // out of its end instead, each at its first turn.
    let source_seeds = |points: &[AnalysisPoint]| -> Vec<Seed> {
        let mut seeds = Vec::new();
        for (index, point) in points.iter().enumerate() {
            let c = cost(point.edge);
            if !c.is_finite() {
                continue;
            }
            let remaining = (1.0 - point.fraction).clamp(0.0, 1.0);
            let at = c * remaining + point.approach;
            if traversed(point) {
                seeds.push(Seed {
                    rank: m.rank[point.edge as usize],
                    dist: at,
                    candidate: index as u32,
                    start: Sums::default(),
                });
                continue;
            }
            let node = g.edge_target[point.edge as usize] as usize;
            for f in g.first_out[node]..g.first_out[node + 1] {
                let first = first_turn(point.edge, f);
                if first.cost.is_finite() {
                    seeds.push(Seed {
                        rank: m.rank[f as usize],
                        dist: at + first.cost,
                        candidate: index as u32,
                        start: first,
                    });
                }
            }
        }
        seeds
    };
    let target_seeds = |points: &[AnalysisPoint]| -> Option<Vec<Seed>> {
        let mut seeds = Vec::new();
        for (index, point) in points.iter().enumerate() {
            let c = cost(point.edge);
            if !c.is_finite() {
                continue;
            }
            if !exact_edge(point.edge) {
                return None;
            }
            let fraction = point.fraction.clamp(0.0, 1.0);
            seeds.push(Seed {
                rank: m.rank[point.edge as usize],
                dist: c * fraction + point.approach - c,
                candidate: index as u32,
                start: Sums::default(),
            });
        }
        Some(seeds)
    };
    let mut wanted_sources = vec![false; sources.len()];
    let mut wanted_targets = vec![false; targets.len()];
    for (s, t) in pairs {
        wanted_sources[*s] = true;
        wanted_targets[*t] = true;
    }
    let source_reach = (0..sources.len())
        .into_par_iter()
        .map(|s| {
            wanted_sources[s]
                .then(|| Reach::new(m, &source_seeds(&sources[s]), true))
        })
        .collect::<Vec<_>>();
    let mut target_reach = (0..targets.len())
        .into_par_iter()
        .map(|t| {
            wanted_targets[t]
                .then(|| target_seeds(&targets[t]).map(|seeds| Reach::new(m, &seeds, false)))
                .flatten()
        })
        .collect::<Vec<_>>();
    let mut source_reach = source_reach;

    // Exact sums of every arc the trees use, unpacked.
    let arc_sums = ArcSums::build(g, m, unpacking, q, &source_reach, &target_reach);
    let accumulate = |reach: &mut Reach| {
        let mut sums = vec![Sums::default(); reach.rank.len()];
        for i in 0..reach.rank.len() {
            sums[i] = if reach.pred[i] != NO_SLOT {
                sums[reach.pred[i] as usize].plus(arc_sums.get(reach.arc[i]))
            } else {
                reach.start[i]
            };
        }
        reach.sums = sums;
    };
    source_reach
        .par_iter_mut()
        .chain(target_reach.par_iter_mut())
        .flatten()
        .for_each(accumulate);

    // Buckets: per rank, the targets that reach it.
    let mut entries = target_reach
        .iter()
        .enumerate()
        .filter_map(|(t, reach)| reach.as_ref().map(|reach| (t, reach)))
        .flat_map(|(t, reach)| {
            (0..reach.rank.len())
                .filter(|slot| reach.dist[*slot].is_finite())
                .map(move |slot| (reach.rank[slot], t as u32, slot as u32))
        })
        .collect::<Vec<_>>();
    entries.par_sort_unstable();
    let n = m.node_count();
    let mut first = vec![0u32; n + 1];
    for (r, _, _) in &entries {
        first[*r as usize + 1] += 1;
    }
    for x in 0..n {
        first[x + 1] += first[x];
    }
    let bucket_dist = entries
        .iter()
        .map(|(_, t, slot)| {
            target_reach[*t as usize]
                .as_ref()
                .expect("a bucket's target searched")
                .dist[*slot as usize]
        })
        .collect::<Vec<_>>();

    // Per source, its cells' best meeting.
    let mut by_source = vec![Vec::new(); sources.len()];
    for (index, (s, t)) in pairs.iter().enumerate() {
        by_source[*s].push((*t, index));
    }
    // Cells the trees do not stand for: endpoints on one edge, or a
    // destination straight out of an untraversed candidate's end (the cell
    // search charges no turn there).
    let shares_edge = |s: usize, t: usize| {
        sources[s].iter().any(|o| {
            targets[t].iter().any(|d| {
                d.edge == o.edge
                    || (!traversed(o)
                        && g.edge_source(d.edge as usize) == g.edge_target[o.edge as usize])
            })
        })
    };
    if crate::debug::trace() {
        let none_s = source_reach.iter().zip(&wanted_sources).filter(|(r, w)| **w && r.is_none()).count();
        let none_t = target_reach.iter().zip(&wanted_targets).filter(|(r, w)| **w && r.is_none()).count();
        let shared = pairs.iter().filter(|(s, t)| shares_edge(*s, *t)).count();
        eprintln!("turn matrix: sources left {none_s}, targets left {none_t}, cells sharing an edge {shared}");
    }
    let mut cells = vec![TurnCell::Search; pairs.len()];
    let filled = by_source
        .par_iter()
        .enumerate()
        .filter(|(_, wanted)| !wanted.is_empty())
        .map(|(s, wanted)| {
            let mut out = Vec::with_capacity(wanted.len());
            let Some(reach) = &source_reach[s] else {
                return out;
            };
            let mut best = vec![(f64::INFINITY, NO_SLOT, NO_SLOT); targets.len()];
            for slot in 0..reach.rank.len() {
                let d = reach.dist[slot];
                if !d.is_finite() {
                    continue;
                }
                let r = reach.rank[slot] as usize;
                for e in first[r] as usize..first[r + 1] as usize {
                    let value = d + bucket_dist[e];
                    let t = entries[e].1 as usize;
                    if value < best[t].0 {
                        best[t] = (value, slot as u32, entries[e].2);
                    }
                }
            }
            for (t, index) in wanted {
                let cell = match (&target_reach[*t], best[*t]) {
                    (None, _) => TurnCell::Search,
                    _ if shares_edge(s, *t) => TurnCell::Search,
                    (Some(_), (value, _, _)) if !value.is_finite() => TurnCell::NoPath,
                    (Some(target), (_, sslot, tslot)) => {
                        let (sslot, tslot) = (sslot as usize, tslot as usize);
                        let path = reach.sums[sslot].plus(target.sums[tslot]);
                        let violates = || {
                            let o = &sources[s][reach.root[sslot] as usize];
                            let mut edges = Vec::new();
                            if traversed(o) {
                                edges.push(o.edge);
                            }
                            path_edges(m, unpacking, reach, sslot, target, tslot, &mut edges);
                            violates_complex(g, q.profile_bit, &edges)
                        };
                        let search = if path.search & SEARCH_COMPLEX != 0 && !violates() {
                            path.search & !SEARCH_COMPLEX
                        } else {
                            path.search
                        };
                        if search != 0 {
                            if crate::debug::trace() {
                                REASONS[usize::from(search & 7)]
                                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            }
                            TurnCell::Search
                        } else {
                            let o = &sources[s][reach.root[sslot] as usize];
                            let d = &targets[*t][target.root[tslot] as usize];
                            let remaining = (1.0 - o.fraction).clamp(0.0, 1.0);
                            let fraction = d.fraction.clamp(0.0, 1.0);
                            let (co, cd) = (cost(o.edge), cost(d.edge));
                            let duration =
                                |edge: u32| f64::from(q.column.duration(edge));
                            let length = |edge: u32| f64::from(g.edge_length[edge as usize]);
                            TurnCell::Path {
                                cost: co * remaining + path.cost - cd + cd * fraction,
                                duration_s: duration(o.edge) * remaining + path.duration_s
                                    - duration(d.edge)
                                    + duration(d.edge) * fraction,
                                distance_m: length(o.edge) * remaining + path.distance_m
                                    - length(d.edge)
                                    + length(d.edge) * fraction,
                                origin_index: reach.root[sslot] as usize,
                                destination_index: target.root[tslot] as usize,
                            }
                        }
                    }
                };
                out.push((*index, cell));
            }
            out
        })
        .collect::<Vec<_>>();
    for (index, cell) in filled.into_iter().flatten() {
        cells[index] = cell;
    }
    if crate::debug::trace() {
        let reasons = REASONS
            .iter()
            .map(|r| r.swap(0, std::sync::atomic::Ordering::Relaxed))
            .collect::<Vec<_>>();
        eprintln!("turn matrix: paths left by reason bits {reasons:?}");
    }
    cells
}

static REASONS: [std::sync::atomic::AtomicUsize; 8] =
    [const { std::sync::atomic::AtomicUsize::new(0) }; 8];

/// Exact sums of arcs, unpacked to turns: those the searches' trees use and
/// every arc they unpack to.
struct ArcSums {
    /// Sorted arc ids, and their sums.
    ids: Vec<u32>,
    sums: Vec<Sums>,
}

impl ArcSums {
    fn get(&self, arc: u32) -> Sums {
        let at = self.ids.binary_search(&arc).expect("an arc of the trees");
        self.sums[at]
    }

    fn build(
        g: &SearchGraph<'_>,
        m: &CompactMetric,
        unpacking: &Unpacking,
        q: &TurnMatrixQuery<'_>,
        sources: &[Option<Reach>],
        targets: &[Option<Reach>],
    ) -> Self {
        let up_len = m.up.head.len() as u32;
        // (arc, lower vertex) of an arc id.
        let lower_of = |arc: u32| -> usize {
            let first = if arc < up_len {
                &m.up.first
            } else {
                &m.down.first
            };
            let a = if arc < up_len { arc } else { arc - up_len };
            first.partition_point(|start| *start <= a) - 1
        };
        // An arc's two halves (see `Unpacking::build`), or none for a turn.
        let halves = |arc: u32, x: usize| -> Option<(u32, u32, usize)> {
            let z = unpacking.mid[arc as usize];
            if z == NO_NODE {
                return None;
            }
            let zu = z as usize;
            if arc < up_len {
                let y = m.up.head[arc as usize];
                let first = find(&m.down, zu, x as u32)? as u32 + up_len;
                let second = find(&m.up, zu, y)? as u32;
                Some((first, second, zu))
            } else {
                let y = m.down.head[(arc - up_len) as usize];
                let first = find(&m.down, zu, y)? as u32 + up_len;
                let second = find(&m.up, zu, x as u32)? as u32;
                Some((first, second, zu))
            }
        };
        let mut roots = sources
            .iter()
            .chain(targets)
            .flatten()
            .flat_map(|reach| reach.arc.iter().copied().filter(|arc| *arc != NO_SLOT))
            .collect::<Vec<_>>();
        roots.par_sort_unstable();
        roots.dedup();
        // Closure, with each arc's lower vertex.
        let mut marked = std::collections::HashSet::<u32, rustc_hash::FxBuildHasher>::default();
        let mut all = Vec::new();
        let mut stack = roots
            .iter()
            .map(|arc| (*arc, lower_of(*arc)))
            .collect::<Vec<_>>();
        while let Some((arc, x)) = stack.pop() {
            if !marked.insert(arc) {
                continue;
            }
            all.push((arc, x));
            if let Some((first, second, z)) = halves(arc, x) {
                stack.push((first, z));
                stack.push((second, z));
            }
        }
        drop(marked);
        // Children sit at lower vertices below the arc's own (descendants in
        // the elimination tree), so ascending heights compute them first.
        let n = m.node_count();
        let mut height = vec![0u32; n];
        for x in 0..n {
            let p = m.parent[x];
            if p != NO_NODE {
                height[p as usize] = height[p as usize].max(height[x] + 1);
            }
        }
        all.par_sort_unstable_by_key(|(arc, _)| *arc);
        let ids = all.iter().map(|(arc, _)| *arc).collect::<Vec<_>>();
        let mut order = (0..all.len() as u32).collect::<Vec<_>>();
        order.par_sort_unstable_by_key(|at| height[all[*at as usize].1]);
        let mut sums = vec![Sums::default(); all.len()];
        let index_of = |arc: u32| ids.binary_search(&arc).expect("marked");
        let mut start = 0;
        while start < order.len() {
            let level = height[all[order[start] as usize].1];
            let mut end = start;
            while end < order.len() && height[all[order[end] as usize].1] == level {
                end += 1;
            }
            let values = order[start..end]
                .par_iter()
                .map(|at| {
                    let (arc, x) = all[*at as usize];
                    match halves(arc, x) {
                        Some((first, second, _)) => {
                            sums[index_of(first)].plus(sums[index_of(second)])
                        }
                        None => {
                            let (e, f) = if arc < up_len {
                                (m.node[x], m.node[m.up.head[arc as usize] as usize])
                            } else {
                                (m.node[m.down.head[(arc - up_len) as usize] as usize], m.node[x])
                            };
                            turn_sums(g, q, e, f)
                        }
                    }
                })
                .collect::<Vec<_>>();
            for (at, value) in order[start..end].iter().zip(values) {
                sums[*at as usize] = value;
            }
            start = end;
        }
        Self { ids, sums }
    }
}

const SEARCH_COST: u8 = 1;
const SEARCH_COMPLEX: u8 = 2;
const SEARCH_AVOID: u8 = 4;

/// The turn `e` to `f`'s exact totals (`f` entered whole), and why a path
/// through it may not be the query's.
fn turn_sums(g: &SearchGraph<'_>, q: &TurnMatrixQuery<'_>, e: u32, f: u32) -> Sums {
    let c = (q.edge_cost)(f);
    let mut search = 0;
    if c.to_bits() != q.stored[f as usize].to_bits() {
        search |= SEARCH_COST;
    }
    if completes_complex(g, q.profile_bit, e, f) {
        search |= SEARCH_COMPLEX;
    }
    if q.avoid.contains(&f) {
        search |= SEARCH_AVOID;
    }
    Sums {
        cost: f64::from(c) + turn_cost(g, q.transitions, e, f),
        duration_s: g.junction_delay(&q.column, e, f) + f64::from(q.column.duration(f)),
        distance_m: f64::from(g.edge_length[f as usize]),
        search,
    }
}

/// The complex restrictions (of `profile_bit`) whose last turn is `e` to
/// `f`'s rows.
fn complex_rows<'a>(
    g: &'a SearchGraph<'_>,
    profile_bit: u16,
    f: u32,
) -> impl Iterator<Item = &'a [u32]> + 'a {
    let flagged = g.edge_flags[f as usize] & EDGE_FLAG_COMPLEX_RESTRICTION_TO != 0;
    let start = if flagged {
        g.complex_to.partition_point(|to| *to < f)
    } else {
        g.complex_to.len()
    };
    (start..g.complex_to.len())
        .take_while(move |row| g.complex_to[*row] == f)
        .filter(move |row| g.complex_mask.get(*row) & profile_bit != 0)
        .map(move |row| {
            &g.complex_prefix_pool
                [g.complex_prefix_start[row] as usize..g.complex_prefix_start[row + 1] as usize]
        })
}

/// Whether the turn `e` to `f` ends some complex restriction's sequence
/// (the path before it decides whether it is banned).
fn completes_complex(g: &SearchGraph<'_>, profile_bit: u16, e: u32, f: u32) -> bool {
    complex_rows(g, profile_bit, f).any(|prefix| prefix.last().is_none_or(|last| *last == e))
}

/// Whether `edges`, a path from its first edge on, takes some complex
/// restriction's whole sequence (as the cell search bans it).
fn violates_complex(g: &SearchGraph<'_>, profile_bit: u16, edges: &[u32]) -> bool {
    (1..edges.len()).any(|index| {
        complex_rows(g, profile_bit, edges[index])
            .any(|prefix| edges[..index].ends_with(prefix))
    })
}

/// The edges a cell's path enters, in order: up the source's tree from its
/// seed to `sslot`, then down the target's from `tslot` to its seed, each
/// arc unpacked to turns. An untraversed source's first turn sits on its
/// seed; its head is the seed's own edge.
fn path_edges(
    m: &CompactMetric,
    unpacking: &Unpacking,
    source: &Reach,
    sslot: usize,
    target: &Reach,
    tslot: usize,
    out: &mut Vec<u32>,
) {
    let mut up = Vec::new();
    let mut slot = sslot;
    while source.pred[slot] != NO_SLOT {
        up.push(source.arc[slot]);
        slot = source.pred[slot] as usize;
    }
    let seed = m.node[source.rank[slot] as usize];
    if out.last() != Some(&seed) {
        out.push(seed);
    }
    for arc in up.iter().rev() {
        unpack(m, unpacking, *arc, out);
    }
    let mut slot = tslot;
    while target.pred[slot] != NO_SLOT {
        unpack(m, unpacking, target.arc[slot], out);
        slot = target.pred[slot] as usize;
    }
}

/// Appends the heads of `arc`'s turns, in path order.
fn unpack(m: &CompactMetric, unpacking: &Unpacking, arc: u32, out: &mut Vec<u32>) {
    let up_len = m.up.head.len() as u32;
    let mut stack = vec![arc];
    while let Some(arc) = stack.pop() {
        let (x, y, upward) = if arc < up_len {
            let x = m.up.first.partition_point(|start| *start <= arc) - 1;
            (x, m.up.head[arc as usize] as usize, true)
        } else {
            let a = arc - up_len;
            let x = m.down.first.partition_point(|start| *start <= a) - 1;
            (x, m.down.head[a as usize] as usize, false)
        };
        let z = unpacking.mid[arc as usize];
        if z == NO_NODE {
            // Up: x to y; down: y to x.
            out.push(m.node[if upward { y } else { x }]);
            continue;
        }
        let zu = z as usize;
        let (first, second) = if upward {
            (
                find(&m.down, zu, x as u32).expect("an unpacked arc") as u32 + up_len,
                find(&m.up, zu, y as u32).expect("an unpacked arc") as u32,
            )
        } else {
            (
                find(&m.down, zu, y as u32).expect("an unpacked arc") as u32 + up_len,
                find(&m.up, zu, x as u32).expect("an unpacked arc") as u32,
            )
        };
        // Pushed in reverse: the first half pops first.
        stack.push(second);
        stack.push(first);
    }
}
