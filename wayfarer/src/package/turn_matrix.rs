//! Exact many-to-many matrices on the turn CCH (see `package::turn_cch`):
//! elimination-tree searches from every source and target, buckets at the
//! targets' ancestors, and exact totals summed over the unpacked paths.
//!
//! 1. **Searches.** A source's candidates seed their turn-graph vertices
//!    (the end of the candidate's edge) at what the cell search charges
//!    there (`q(o) (1 - fraction) + approach`; an untraversed candidate, at
//!    its edge's very end, seeds the edges out of it after its first turn,
//!    unrestricted as the cell search has it), and every ancestor in the
//!    elimination tree gets its distance over upward arcs, in rank order. A
//!    target's candidates seed theirs at `q(d) fraction + approach - q(d)`
//!    (the arc into `d` charges all of `q(d)`), over downward arcs. Every
//!    shortest path of a CCH is an up-down path through a common ancestor,
//!    so a cell's cost is the least sum over the ancestors both reach
//!    (bucket scans).
//! 2. **Destination-only pockets.** A strict pass (see
//!    `package::destination`) runs on a metric with destination-only edges
//!    masked; a route between two points may still use its own endpoints'
//!    pockets. Each endpoint searches its own pockets locally (exact query
//!    costs, simple restrictions) and seeds every edge that search reaches,
//!    and paths that leave the pockets and come back over the metric are
//!    folded in until none is cheaper. Other endpoints' pockets stay
//!    closed, as `RoutingEngine::confine_to_own_pockets` leaves them.
//! 3. **Exact totals.** The metric is f32 rounded down; the reported cost,
//!    duration and distance are f64 sums over the path's edges, as the cell
//!    search sums them (up to the order of the additions): each arc keeps
//!    the triangle it was customized from, found when a path first needs it
//!    ([`Triangles`]). Once the cells'
//!    meetings are known, the arcs on the tree paths from them to their
//!    seeds are unpacked into per-arc sums, once per matrix, and each of
//!    those slots accumulates them from its seed, so a cell is one addition.
//! 4. **Fallback.** A path is the query's only where the metric is: a path
//!    over the metric through an edge whose query cost differs from the
//!    metric's (an override the metric wasn't built for), a path that takes
//!    a complex restriction's whole sequence (a vehicle's metric has none,
//!    but its first edges come from the endpoint's own search; checked on
//!    the unpacked path when it takes a last turn of one), a cell whose endpoints share an edge or whose
//!    destination is straight out of an untraversed origin (where the cell
//!    search waives a turn), and a cell with no path whose endpoints lie in
//!    two pockets (each side folds in the returns to its own only) are left
//!    to the cell search ([`TurnCell::Search`]). Any other cell without a
//!    path has none but through a pocket neither endpoint lies in, which
//!    `RoutingEngine::confine_to_own_pockets` would refuse it.
//! 5. **Kept targets.** A target's search and sums depend on the metric and
//!    on its own candidates and pockets alone, so the metric keeps them for
//!    later matrices towards the same places ([`TargetCache`]). Kept or
//!    not, a target gives the same cells, to the bit.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};
use wayfarer_costing::turns::state_turn_weight;
use wayfarer_package::cch::NO_NODE;

use super::cch::{CompactMetric, DirectedArcs};
use super::columns::CostColumn;
use super::search::analysis::AnalysisPoint;
use super::search::{SEED_TRAVERSED_FRACTION_EPSILON, tie_window};
use super::turn_cch::turn_cost;
use super::{EDGE_FLAG_COMPLEX_RESTRICTION_TO, SearchGraph};

/// Per directed arc of a [`CompactMetric`] (up arcs first, then down), the
/// lower vertex of the triangle its weight came from, or [`NO_NODE`] for a
/// turn. A matrix's paths use few of the arcs, so they are found a vertex at
/// a time, when a path first takes an arc of it (see [`Unpacking`]).
pub(crate) struct Triangles {
    mid: Vec<AtomicU32>,
    /// A bit per vertex: whether its arcs' `mid` are known.
    known: Vec<AtomicU64>,
    /// By vertex, those below it with an arc from or to it.
    below: Below,
}

impl Triangles {
    pub(crate) fn new(m: &CompactMetric) -> Self {
        let zeros = |len: usize| (0..len).into_par_iter().with_min_len(1 << 16);
        Self {
            mid: zeros(m.up.head.len() + m.down.head.len())
                .map(|_| AtomicU32::new(0))
                .collect(),
            known: zeros(m.node_count().div_ceil(64))
                .map(|_| AtomicU64::new(0))
                .collect(),
            below: Below::of(m),
        }
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        self.mid.len() * 4 + self.known.len() * 8 + self.below.heap_bytes()
    }
}

/// A metric's [`Triangles`], and what finding more of them takes.
pub(crate) struct Unpacking<'a> {
    pub g: &'a SearchGraph<'a>,
    pub triangles: &'a Triangles,
    /// The edge costs, profile and transition costs the metric was
    /// customized from.
    pub base: &'a [f32],
    pub profile_bit: u16,
    pub transitions: Option<crate::transitions::Transitions>,
}

impl Unpacking<'_> {
    /// The lower vertex of the triangle of `arc`, of lower vertex `x`, or
    /// [`NO_NODE`] for a turn.
    #[inline]
    fn mid(&self, m: &CompactMetric, arc: u32, x: u32) -> u32 {
        let word = &self.triangles.known[x as usize / 64];
        let bit = 1u64 << (x % 64);
        if word.load(Ordering::Acquire) & bit == 0 {
            self.find(m, x);
            // Two threads that find them at once store the same.
            word.fetch_or(bit, Ordering::Release);
        }
        self.triangles.mid[arc as usize].load(Ordering::Relaxed)
    }

    /// Finds the triangles of the arcs between `x` and the vertices above
    /// it. Every triangle under one of them runs through a `z` below `x`.
    ///
    /// Up: x → z (down arc at z, head x) then z → y (up arc at z, head y).
    /// Down: y → z (down arc at z, head y) then z → x (up arc at z, head x).
    #[cold]
    fn find(&self, m: &CompactMetric, x: u32) {
        let g = self.g;
        let barriers = self.transitions.map(|transitions| transitions.gate_s());
        let weigh = |from: u32, f: u32| {
            state_turn_weight(g, &m.states, self.base, self.profile_bit, barriers, from, f)
        };
        // The least triangle of each arc, or, of a turn that none beats, a
        // cost that none does.
        let least = |arcs: &DirectedArcs, upward: bool| {
            let (mut least, mut most) = (Vec::new(), f32::NEG_INFINITY);
            for a in arcs.arcs(x as usize) {
                let (y, weight) = (arcs.head[a], arcs.weight[a]);
                let (from, to) = if upward { (x, y) } else { (y, x) };
                let (from, to) = (m.node[from as usize], m.node[to as usize]);
                let (e, f) = (m.states.edge(from), m.states.edge(to));
                let turns = g.edge_source(f as usize) == g.edge_target(e as usize)
                    && m.states.next(from, f) == to
                    && weigh(from, f) <= weight;
                least.push(if turns {
                    (f64::NEG_INFINITY, NO_NODE)
                } else {
                    most = most.max(weight);
                    (f64::INFINITY, NO_NODE)
                });
            }
            (least, most)
        };
        let ((mut up, up_most), (mut down, down_most)) =
            (least(&m.up, true), least(&m.down, false));
        let own = |arcs: &DirectedArcs| arcs.arcs(x as usize);
        let (up_heads, down_heads) = (&m.up.head[own(&m.up)], &m.down.head[own(&m.down)]);
        if up_most.max(down_most) >= 0.0 {
            for z in self.triangles.below.of_vertex(x as usize) {
                let (onward, back) = (Above::of(&m.up, *z, x), Above::of(&m.down, *z, x));
                // No half of a triangle outweighs its arc.
                if let Some(first) = back.own.filter(|first| *first <= up_most) {
                    onward.offer(first, *z, up_heads, &mut up);
                }
                if let Some(second) = onward.own.filter(|second| *second <= down_most) {
                    back.offer(second, *z, down_heads, &mut down);
                }
            }
        }
        let up_len = m.up.head.len();
        for (first, least) in [(own(&m.up).start, up), (up_len + own(&m.down).start, down)] {
            for (arc, (_, z)) in (first..).zip(least) {
                self.triangles.mid[arc].store(z, Ordering::Relaxed);
            }
        }
    }
}

/// The arcs of one direction at a vertex to those above another, and to
/// that one.
struct Above<'a> {
    heads: &'a [u32],
    weights: &'a [f32],
    /// The weight of the arc to the other vertex itself.
    own: Option<f32>,
}

impl<'a> Above<'a> {
    /// `z`'s arcs above `x`.
    #[inline]
    fn of(arcs: &'a DirectedArcs, z: u32, x: u32) -> Self {
        let range = arcs.arcs(z as usize);
        let (heads, weights) = (&arcs.head[range.clone()], &arcs.weight[range]);
        // Most of the arcs of a `z` lead to few vertices above `x`.
        let from = heads.iter().rposition(|y| *y <= x).map_or(0, |at| at + 1);
        Self {
            heads: &heads[from..],
            weights: &weights[from..],
            own: (from > 0 && heads[from - 1] == x).then(|| weights[from - 1]),
        }
    }

    /// Lowers, in `least` (of the arcs with the heads `to`), those whose
    /// triangle through `z` with the half `half` weighs less.
    #[inline]
    fn offer(&self, half: f32, z: u32, to: &[u32], least: &mut [(f64, u32)]) {
        let half = f64::from(half);
        let mut end = to.len();
        for (y, weight) in self.heads.iter().zip(self.weights).rev() {
            // Mostly the next one down.
            let at = match to[..end].last() {
                Some(last) if last == y => end - 1,
                _ => match to[..end].binary_search(y) {
                    Ok(at) => at,
                    Err(_) => continue,
                },
            };
            end = at;
            let value = half + f64::from(*weight);
            if value < least[at].0 {
                least[at] = (value, z);
            }
        }
    }
}

/// Vertices per task of [`Below::of`]'s counts.
const BELOW_CHUNK: usize = 1 << 12;

/// See [`Triangles`]: the vertices below each, ascending.
struct Below {
    first: Vec<u32>,
    vertex: Vec<u32>,
}

impl Below {
    fn of(m: &CompactMetric) -> Self {
        let n = m.node_count();
        // Calls `f` with every head of `x`'s arcs, up or down, once.
        fn heads(m: &CompactMetric, x: usize, mut f: impl FnMut(u32)) {
            let (up, down) = (&m.up.head[m.up.arcs(x)], &m.down.head[m.down.arcs(x)]);
            let (mut i, mut j) = (0, 0);
            while i < up.len() || j < down.len() {
                let a = up.get(i).copied().unwrap_or(NO_NODE);
                let b = down.get(j).copied().unwrap_or(NO_NODE);
                f(a.min(b));
                i += usize::from(a <= b);
                j += usize::from(b <= a);
            }
        }
        let counts = (0..n + 1)
            .into_par_iter()
            .with_min_len(BELOW_CHUNK)
            .map(|_| AtomicU32::new(0))
            .collect::<Vec<_>>();
        (0..n)
            .into_par_iter()
            .with_min_len(BELOW_CHUNK)
            .for_each(|x| {
                heads(m, x, |y| {
                    counts[y as usize + 1].fetch_add(1, Ordering::Relaxed);
                });
            });
        let mut first = counts
            .into_iter()
            .map(AtomicU32::into_inner)
            .collect::<Vec<_>>();
        for y in 0..n {
            first[y + 1] += first[y];
        }
        // Each part fills the lists of its own range of vertices, reading
        // the arcs of all below its end: the lists come out ascending.
        let total = first[n] as usize;
        let mut vertex = vec![0u32; total];
        let parts = rayon::current_num_threads();
        let (mut tasks, mut rest, mut from) = (Vec::new(), vertex.as_mut_slice(), 0);
        for part in 1..=parts {
            let filled = (total * part / parts) as u32;
            let to = if part == parts {
                n
            } else {
                first.partition_point(|at| *at < filled).min(n)
            };
            let to = to.max(from);
            let (lists, tail) = rest.split_at_mut((first[to] - first[from]) as usize);
            tasks.push((from..to, lists));
            (rest, from) = (tail, to);
        }
        tasks
            .into_par_iter()
            .with_max_len(1)
            .for_each(|(range, lists)| {
                let start = first[range.start];
                let mut fill = first[range.clone()]
                    .iter()
                    .map(|at| at - start)
                    .collect::<Vec<_>>();
                for x in 0..range.end {
                    heads(m, x, |y| {
                        if let Some(at) = (y as usize)
                            .checked_sub(range.start)
                            .and_then(|y| fill.get_mut(y))
                        {
                            lists[*at as usize] = x as u32;
                            *at += 1;
                        }
                    });
                }
            });
        Self { first, vertex }
    }

    fn of_vertex(&self, x: usize) -> &[u32] {
        &self.vertex[self.first[x] as usize..self.first[x + 1] as usize]
    }

    fn heap_bytes(&self) -> usize {
        (self.first.len() + self.vertex.len()) * 4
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

/// A cell's outcome.
#[derive(Debug, Clone)]
pub(crate) enum TurnCell {
    Path {
        /// Without approach costs and access stretches.
        cost: f64,
        duration_s: f64,
        distance_m: f64,
        origin_index: usize,
        destination_index: usize,
        /// The path's edges, the origin's first, if asked for.
        edges: Option<Box<[u32]>>,
    },
    /// No path but through the pockets of other endpoints, which are closed to
    /// this cell.
    NoPath,
    /// Left to the cell search (see the module docs).
    Search,
}

/// The query a turn matrix answers: its edge costs (at least the metric's
/// on every edge but the unblocked pockets'), durations, and restrictions.
pub(crate) struct TurnMatrixQuery<'a> {
    /// The durations; the stored ones of an edge the query cannot use, where
    /// it has one: a turn out of it has the same delay whoever may use it.
    pub column: CostColumn<'a>,
    /// The query's cost of an edge.
    pub edge_cost: &'a (dyn Fn(u32) -> f32 + Sync),
    /// The edge costs the metric was customized from.
    pub base: &'a [f32],
    pub transitions: Option<crate::transitions::Transitions>,
    /// The destination-only pockets the query unblocks (edge, pocket),
    /// which the metric cannot use: a path enters one only next to its own
    /// endpoints, searched locally (see [`source_seeds`]).
    pub pockets: &'a FxHashMap<u32, u32>,
    /// Whether the cells' edges are wanted.
    pub edges: bool,
    /// The profile whose restrictions apply.
    pub profile_bit: u16,
    /// The targets searched for earlier matrices of the same costs, where
    /// the query's are the metric's own (see [`TargetCache`]).
    pub targets: Option<&'a TargetCache>,
}

/// The targets of earlier matrices on one metric, searched and summed: a
/// matrix towards the same places (a fleet's depots, a study's facilities)
/// searches only its sources.
///
/// A target's search depends on its candidates, its metric, and what the
/// query costs its own pockets' edges, which the metric leaves out. Only
/// queries without costs of their own use the cache (see
/// `matrix::RoutingEngine::matrix_cells`). Kept up to a number of bytes,
/// those of the least recent matrices going first.
pub(crate) struct TargetCache {
    capacity: usize,
    kept: Mutex<KeptTargets>,
}

#[derive(Default)]
struct KeptTargets {
    targets: FxHashMap<Arc<TargetKey>, KeptTarget>,
    bytes: usize,
    /// Counts the matrices.
    clock: u64,
}

struct KeptTarget {
    reach: Arc<Reach>,
    bytes: usize,
    used: u64,
}

/// What a target's search depends on beside its metric.
#[derive(PartialEq, Eq, Hash, PartialOrd, Ord)]
struct TargetKey {
    /// Each candidate's edge, and the bits of its fraction and approach.
    points: Vec<(u32, u64, u64)>,
    /// The edges of the unblocked pockets they lie in, ascending, with the
    /// bits of their query costs and durations.
    pockets: Vec<(u32, u32, u32)>,
}

impl TargetKey {
    fn of(q: &TurnMatrixQuery<'_>, points: &[AnalysisPoint]) -> Self {
        let own = own_pockets(q, points);
        let mut pockets = Vec::new();
        if !own.is_empty() {
            pockets.extend(pocket_edges(q, &own).map(|edge| {
                let (cost, duration) = ((q.edge_cost)(edge), q.column.duration(edge));
                (edge, cost.to_bits(), duration.to_bits())
            }));
            pockets.sort_unstable();
        }
        let bits = |point: &AnalysisPoint| {
            let (fraction, approach) = (point.fraction.to_bits(), point.approach.to_bits());
            (point.edge, fraction, approach)
        };
        Self {
            points: points.iter().map(bits).collect(),
            pockets,
        }
    }

    fn heap_bytes(&self) -> usize {
        size_of_val(self.points.as_slice()) + size_of_val(self.pockets.as_slice())
    }
}

impl TargetCache {
    /// Keeps up to `capacity` bytes.
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            capacity,
            kept: Mutex::default(),
        }
    }

    /// Bytes of heap kept.
    pub(crate) fn heap_bytes(&self) -> usize {
        self.kept.lock().map_or(0, |kept| kept.bytes)
    }

    /// Drops every target.
    pub(crate) fn clear(&self) {
        if let Ok(mut kept) = self.kept.lock() {
            *kept = KeptTargets {
                clock: kept.clock,
                ..Default::default()
            };
        }
    }

    /// The targets of `keys` (`None`: not wanted) that are kept.
    fn look_up(&self, keys: &[Option<Arc<TargetKey>>]) -> Vec<Option<Arc<Reach>>> {
        let Ok(mut kept) = self.kept.lock() else {
            return vec![None; keys.len()];
        };
        kept.clock += 1;
        let clock = kept.clock;
        keys.iter()
            .map(|key| {
                let target = kept.targets.get_mut(key.as_ref()?)?;
                target.used = clock;
                Some(target.reach.clone())
            })
            .collect()
    }

    /// Keeps the `reached` targets of `keys`, as many as fit beside those of
    /// the same matrix.
    fn keep(&self, keys: Vec<Option<Arc<TargetKey>>>, reached: &[Option<Arc<Reach>>]) {
        let Ok(mut kept) = self.kept.lock() else {
            return;
        };
        let kept = &mut *kept;
        let clock = kept.clock;
        // Listed once something has to go, the least recently used last.
        let mut oldest = None;
        for (key, reach) in keys.into_iter().zip(reached) {
            let (Some(key), Some(reach)) = (key, reach) else {
                continue;
            };
            if kept.targets.contains_key(&key) {
                continue;
            }
            let bytes =
                size_of::<(TargetKey, KeptTarget)>() + key.heap_bytes() + reach.heap_bytes();
            while kept.bytes + bytes > self.capacity {
                let oldest = oldest.get_or_insert_with(|| {
                    let mut oldest = (kept.targets.iter())
                        .filter(|(_, target)| target.used < clock)
                        .map(|(key, target)| (Reverse(target.used), key.clone()))
                        .collect::<Vec<_>>();
                    oldest.sort_unstable();
                    oldest
                });
                let Some((_, key)) = oldest.pop() else {
                    return;
                };
                if let Some(target) = kept.targets.remove(&key) {
                    kept.bytes -= target.bytes;
                }
            }
            kept.bytes += bytes;
            let target = KeptTarget {
                reach: reach.clone(),
                bytes,
                used: clock,
            };
            kept.targets.insert(key, target);
        }
    }
}

/// One endpoint's elimination-tree search: by slot (ancestors in rank
/// order), the distance, the slot and arc it came from, the seed it started
/// at, and once summed, the exact totals from the endpoint.
struct Reach {
    seeds: Vec<Seed>,
    rank: Vec<u32>,
    dist: Vec<f64>,
    pred: Vec<u32>,
    arc: Vec<u32>,
    origin: Vec<u32>,
    sums: Vec<Sums>,
}

#[derive(Clone, Copy, Default, Debug)]
struct Sums {
    cost: f64,
    duration_s: f64,
    distance_m: f64,
    /// Why the path may not be the query's, if it may not (see
    /// [`SEARCH_COST`] and [`SEARCH_COMPLEX`]).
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

    /// The same totals, keeping only the `kept` reasons.
    fn keeping(self, kept: u8) -> Sums {
        Sums {
            search: self.search & kept,
            ..self
        }
    }
}

const NO_SLOT: u32 = u32::MAX;

/// A search's seed: a turn-graph vertex (by rank), its distance, the
/// candidate it stands for, the totals between the endpoint and the
/// vertex, and the edges between them (a source's: from its first edge to
/// the vertex's own; a target's: after the vertex's own to the candidate's).
struct Seed {
    rank: u32,
    dist: f64,
    candidate: u32,
    start: Sums,
    local: Vec<u32>,
}

impl Seed {
    /// The end of the vertex ranked `rank`.
    fn at(rank: u32) -> Self {
        Self {
            rank,
            dist: 0.0,
            candidate: 0,
            start: Sums::default(),
            local: Vec::new(),
        }
    }
}

impl Reach {
    /// From `seeds`, upward (`upward`: over up arcs, a source's search;
    /// else down arcs, a target's).
    fn new(m: &CompactMetric, seeds: Vec<Seed>, upward: bool) -> Self {
        let Ancestors { rank } = Ancestors::of(m, seeds.iter().map(|seed| seed.rank));
        let len = rank.len();
        let mut dist = vec![f64::INFINITY; len];
        let mut pred = vec![NO_SLOT; len];
        let mut arc = vec![NO_SLOT; len];
        let mut origin = vec![NO_SLOT; len];
        for (index, seed) in seeds.iter().enumerate() {
            let slot = rank.binary_search(&seed.rank).expect("a seed's own rank");
            if seed.dist < dist[slot] {
                dist[slot] = seed.dist;
                origin[slot] = index as u32;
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
                    origin[from] = origin[i];
                }
            }
        }
        Self {
            seeds,
            rank,
            dist,
            pred,
            arc,
            origin,
            sums: Vec::new(),
        }
    }

    /// Adds to the `used` slots those their paths pass.
    fn close(&self, used: &mut [bool]) {
        for slot in (0..used.len()).rev() {
            if used[slot] && self.pred[slot] != NO_SLOT {
                used[self.pred[slot] as usize] = true;
            }
        }
    }

    /// Sums the exact totals of the `used` slots.
    fn accumulate(&mut self, arcs: &ArcSums, used: &[bool]) {
        let mut sums = vec![Sums::default(); self.rank.len()];
        for slot in (0..sums.len()).filter(|slot| used[*slot]) {
            if self.pred[slot] != NO_SLOT {
                sums[slot] = sums[self.pred[slot] as usize].plus(arcs.get(self.arc[slot]));
            } else if self.origin[slot] != NO_SLOT {
                sums[slot] = self.seed(slot).start;
            }
        }
        self.sums = sums;
    }

    /// The last edges (`count` or a few more, all for `usize::MAX`) of a
    /// source's path to `slot`, in order: its local edges, then the heads
    /// of its arcs' turns.
    fn edges_to(
        &self,
        m: &CompactMetric,
        unpacking: &Unpacking<'_>,
        mut slot: usize,
        count: usize,
        out: &mut Vec<u32>,
    ) {
        // Backwards: every arc's second half first.
        let start = out.len();
        let mut pending = Vec::new();
        while self.pred[slot] != NO_SLOT && out.len() - start < count {
            let arc = self.arc[slot];
            slot = self.pred[slot] as usize;
            pending.push((arc, self.rank[slot]));
            while let Some((arc, x)) = pending.pop() {
                match halves(m, unpacking, arc, x) {
                    Some((first, second, z)) => pending.extend([(first, z), (second, z)]),
                    None => out.push(turn_of(m, arc, x).1),
                }
                if out.len() - start >= count {
                    pending.clear();
                }
            }
        }
        if out.len() - start < count {
            out.extend(self.seed(slot).local.iter().rev());
        }
        out[start..].reverse();
    }

    /// The edges of a target's path from `slot`, in order: the slot's own,
    /// the heads of its arcs' turns, then its local edges.
    fn edges_from(
        &self,
        m: &CompactMetric,
        unpacking: &Unpacking<'_>,
        mut slot: usize,
        out: &mut Vec<u32>,
    ) {
        out.push(m.edge(self.rank[slot]));
        while self.pred[slot] != NO_SLOT {
            let arc = self.arc[slot];
            slot = self.pred[slot] as usize;
            unpack(m, unpacking, arc, self.rank[slot], out);
        }
        out.extend_from_slice(&self.seed(slot).local);
    }

    fn heap_bytes(&self) -> usize {
        size_of::<Self>()
            + self.rank.len() * (4 * size_of::<u32>() + size_of::<f64>() + size_of::<Sums>())
            + (self.seeds.iter())
                .map(|seed| size_of::<Seed>() + seed.local.capacity() * size_of::<u32>())
                .sum::<usize>()
    }

    /// The seed `slot`'s path starts (a source's) or ends (a target's) at.
    fn seed(&self, slot: usize) -> &Seed {
        &self.seeds[self.origin[slot] as usize]
    }
}

/// Some vertices and all their ancestors in the elimination tree, by rank.
struct Ancestors {
    rank: Vec<u32>,
}

impl Ancestors {
    fn of(m: &CompactMetric, vertices: impl Iterator<Item = u32>) -> Self {
        let mut rank = Vec::new();
        let mut seen = FxHashSet::default();
        for mut x in vertices {
            while x != NO_NODE && seen.insert(x) {
                rank.push(x);
                x = m.parent[x as usize];
            }
        }
        rank.sort_unstable();
        Self { rank }
    }

    /// A lower bound on the cost between each vertex and the endpoint of
    /// `reach`, all in one pass down the tree: from the vertex (`upward`, to
    /// a target's search), or to it (from a source's). The bound is the
    /// least cost less [`BOUND_SLACK`] of it, for its additions come in
    /// another order than a [`meet`]'s.
    fn costs(&self, m: &CompactMetric, reach: &Reach, upward: bool) -> Vec<f64> {
        let arcs = if upward { &m.up } else { &m.down };
        let mut cost = vec![f64::INFINITY; self.rank.len()];
        let mut known = reach.rank.iter().zip(&reach.dist).rev().peekable();
        for at in (0..self.rank.len()).rev() {
            let x = self.rank[at];
            while known.next_if(|(rank, _)| **rank > x).is_some() {}
            let mut best = known
                .next_if(|(rank, _)| **rank == x)
                .map_or(f64::INFINITY, |(_, dist)| *dist);
            let mut to = at;
            for a in arcs.arcs(x as usize) {
                // Heads ascend, and every head is an ancestor: search on.
                while self.rank[to] != arcs.head[a] {
                    to += 1;
                }
                best = best.min(f64::from(arcs.weight[a]) + cost[to]);
            }
            cost[at] = best;
        }
        for cost in &mut cost {
            *cost -= cost.abs() * BOUND_SLACK;
        }
        cost
    }

    /// The entry of `costs` of the vertex of rank `x`.
    fn at(&self, costs: &[f64], x: u32) -> f64 {
        costs[self.rank.binary_search(&x).expect("one of the vertices")]
    }
}

/// See [`Ancestors::costs`].
const BOUND_SLACK: f64 = 1e-9;

/// A local search's label: the best known way between the endpoint and an
/// edge's end (see [`Seed`]).
struct Label {
    dist: f64,
    candidate: u32,
    sums: Sums,
    local: Vec<u32>,
}

/// Labels by edge, settled cheapest first.
#[derive(Default)]
struct LocalSearch {
    labels: FxHashMap<u32, Label>,
    heap: BinaryHeap<Reverse<(Distance, u32)>>,
}

#[derive(Clone, Copy, PartialEq)]
struct Distance(f64);

impl Eq for Distance {}

impl Ord for Distance {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.total_cmp(&other.0)
    }
}

impl PartialOrd for Distance {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl LocalSearch {
    fn offer(&mut self, edge: u32, label: Label) {
        if self
            .labels
            .get(&edge)
            .is_some_and(|known| known.dist <= label.dist)
        {
            return;
        }
        self.heap.push(Reverse((Distance(label.dist), edge)));
        self.labels.insert(edge, label);
    }

    /// The next edge to settle, with its label's distance.
    fn pop(&mut self) -> Option<u32> {
        while let Some(Reverse((Distance(dist), edge))) = self.heap.pop() {
            if self.labels[&edge].dist == dist {
                return Some(edge);
            }
        }
        None
    }

    /// The labels as a source's seeds, or a target's (`to_target`): a path
    /// sets out on an edge itself, and comes to it or one of its copies.
    fn seeds(&self, m: &CompactMetric, to_target: bool) -> Vec<Seed> {
        (self.labels.iter())
            .flat_map(|(edge, label)| {
                let copies = if to_target { usize::MAX } else { 1 };
                m.ranks(*edge).take(copies).map(|rank| Seed {
                    rank,
                    dist: label.dist,
                    candidate: label.candidate,
                    start: label.sums,
                    local: label.local.clone(),
                })
            })
            .collect()
    }
}

/// The unblocked pockets an endpoint's candidates lie in (its own, which
/// a route between two points may enter).
fn own_pockets(q: &TurnMatrixQuery<'_>, points: &[AnalysisPoint]) -> Vec<u32> {
    let mut own = points
        .iter()
        .filter_map(|point| q.pockets.get(&point.edge).copied())
        .collect::<Vec<_>>();
    own.sort_unstable();
    own.dedup();
    own
}

/// Whether a path from or to an endpoint with pockets `own` may enter
/// `edge` locally: an edge of its own pockets.
fn in_own(q: &TurnMatrixQuery<'_>, own: &[u32], edge: u32) -> bool {
    q.pockets
        .get(&edge)
        .is_some_and(|pocket| own.contains(pocket))
}

/// A source's seeds. A candidate seeds its edge's end at what the cell
/// search charges there (`q(o) (1 - fraction) + approach`); an untraversed
/// one (at its edge's very end, no turn's tail for restrictions) seeds the
/// edges out of its end instead, each after its first turn.
///
/// The metric cannot enter the source's own unblocked pockets, so a local
/// search over them seeds every pocket edge it reaches too, and a path
/// that leaves them and comes back (over the metric, to an edge turning
/// into them) seeds the pocket edge it enters, searched on from there,
/// until no such return is cheaper. `None` (the source's cells left to the
/// cell search) if that does not settle.
fn source_seeds(
    g: &SearchGraph<'_>,
    m: &CompactMetric,
    unpacking: &Unpacking<'_>,
    q: &TurnMatrixQuery<'_>,
    points: &[AnalysisPoint],
) -> Option<Vec<Seed>> {
    let own = own_pockets(q, points);
    // A foreign pocket's edges are closed to this endpoint.
    let open = |edge: u32| !q.pockets.contains_key(&edge) || in_own(q, &own, edge);
    let mut search = LocalSearch::default();
    let remaining = |point: &AnalysisPoint| (1.0 - point.fraction).clamp(0.0, 1.0);
    let (traversed, untraversed): (Vec<_>, Vec<_>) = (points.iter().enumerate())
        .partition(|(_, point)| remaining(point) > SEED_TRAVERSED_FRACTION_EPSILON);
    for (index, point) in traversed.into_iter().chain(untraversed) {
        let c = f64::from((q.edge_cost)(point.edge));
        if !c.is_finite() {
            continue;
        }
        let remaining = remaining(point);
        let along = Sums {
            cost: c * remaining,
            duration_s: f64::from(q.column.duration(point.edge)) * remaining,
            distance_m: f64::from(g.edge_length[point.edge as usize]) * remaining,
            search: 0,
        };
        let at = along.cost + point.approach;
        if remaining > SEED_TRAVERSED_FRACTION_EPSILON {
            search.offer(
                point.edge,
                Label {
                    dist: at,
                    candidate: index as u32,
                    sums: along,
                    local: vec![point.edge],
                },
            );
            continue;
        }
        let node = g.edge_target(point.edge as usize) as usize;
        for f in g.first_out[node]..g.first_out[node + 1] {
            // Exactly as the cell search charges it, with no restriction.
            let first = turn_sums(g, q, point.edge, f).keeping(0);
            let dist = at + first.cost;
            // A point right on a junction lies on the edges out of it too. At
            // the same cost the path starts there, without a wait at the
            // junction in its duration.
            let ties =
                (search.labels.get(&f)).is_some_and(|known| known.dist <= dist + tie_window(dist));
            if dist.is_finite() && open(f) && !ties {
                search.offer(
                    f,
                    Label {
                        dist,
                        candidate: index as u32,
                        sums: along.plus(first),
                        local: vec![f],
                    },
                );
            }
        }
    }
    if own.is_empty() {
        return Some(search.seeds(m, false));
    }
    // Turns into the pockets from outside them: (from, into).
    let entries = pocket_edges(q, &own)
        .flat_map(|p| {
            g.in_edges(g.edge_source(p as usize) as usize)
                .map(move |(u, _)| (u, p))
        })
        .filter(|(u, p)| {
            !q.pockets.contains_key(u)
                && (q.edge_cost)(*u).is_finite()
                && !g.simple_restricted(*u, *p, q.profile_bit)
        })
        .collect::<Vec<_>>();
    let entered = Ancestors::of(m, entries.iter().flat_map(|(u, _)| m.ranks(*u)));
    for _ in 0..POCKET_ROUNDS {
        while let Some(e) = search.pop() {
            let node = g.edge_target(e as usize) as usize;
            for f in g.first_out[node]..g.first_out[node + 1] {
                if !in_own(q, &own, f) || g.simple_restricted(e, f, q.profile_bit) {
                    continue;
                }
                let turn = turn_sums(g, q, e, f).keeping(SEARCH_COMPLEX);
                if !turn.cost.is_finite() {
                    continue;
                }
                let label = &search.labels[&e];
                let mut local = label.local.clone();
                local.push(f);
                let next = Label {
                    dist: label.dist + turn.cost,
                    candidate: label.candidate,
                    sums: label.sums.plus(turn),
                    local,
                };
                search.offer(f, next);
            }
        }
        // Returns into the pockets over the metric.
        let reach = Reach::new(m, search.seeds(m, false), true);
        let bounds = entered.costs(m, &reach, false);
        let mut returned = false;
        for (u, p) in &entries {
            let into = turn_sums(g, q, *u, *p).keeping(SEARCH_COMPLEX);
            let known = search
                .labels
                .get(p)
                .map_or(f64::INFINITY, |label| label.dist);
            let bound = (m.ranks(*u))
                .map(|rank| entered.at(&bounds, rank))
                .fold(f64::INFINITY, f64::min);
            if !into.cost.is_finite() || bound + into.cost >= known {
                continue;
            }
            let to_u = Reach::new(m, m.ranks(*u).map(Seed::at).collect(), false);
            // The metric is a lower bound: only a cheaper bound may return.
            let Some((bound, sslot, tslot)) = meet(&reach, &to_u) else {
                continue;
            };
            if bound + into.cost >= known {
                continue;
            }
            let seed = reach.seed(sslot);
            let mut local = seed.local.clone();
            let from = local.len() - 1;
            path_edges(m, unpacking, &reach, sslot, &to_u, tslot, &mut local);
            let sums = seed.start.plus(sum_turns(g, q, &local[from..])).plus(into);
            let dist = sums.cost + (seed.dist - seed.start.cost);
            if dist < known {
                local.push(*p);
                search.offer(
                    *p,
                    Label {
                        dist,
                        candidate: seed.candidate,
                        sums,
                        local,
                    },
                );
                returned = true;
            }
        }
        if !returned {
            return Some(search.seeds(m, false));
        }
    }
    None
}

/// A target's seeds: a candidate's edge at `q(d) fraction + approach -
/// q(d)` (the arc into `d` charges all of `q(d)`), and, the metric
/// entering none of the target's own unblocked pockets, every edge a local
/// search back over them reaches, at its cost from that edge's end; a path
/// that leaves the pockets and comes back over the metric is searched as
/// for a source ([`source_seeds`]). `None` (the target's cells left to the
/// cell search) for a candidate on an edge outside them whose query cost is
/// not the metric's, or if the returns do not settle.
fn target_seeds(
    g: &SearchGraph<'_>,
    m: &CompactMetric,
    unpacking: &Unpacking<'_>,
    q: &TurnMatrixQuery<'_>,
    points: &[AnalysisPoint],
) -> Option<Vec<Seed>> {
    let own = own_pockets(q, points);
    let mut search = LocalSearch::default();
    for (index, point) in points.iter().enumerate() {
        let cost = (q.edge_cost)(point.edge);
        if !cost.is_finite() {
            continue;
        }
        if !in_own(q, &own, point.edge) && cost.to_bits() != q.base[point.edge as usize].to_bits() {
            return None;
        }
        let c = f64::from(cost);
        let fraction = point.fraction.clamp(0.0, 1.0);
        let duration = f64::from(q.column.duration(point.edge));
        let length = f64::from(g.edge_length[point.edge as usize]);
        let along = Sums {
            cost: c * fraction - c,
            duration_s: duration * fraction - duration,
            distance_m: length * fraction - length,
            search: 0,
        };
        search.offer(
            point.edge,
            Label {
                dist: along.cost + point.approach,
                candidate: index as u32,
                sums: along,
                local: Vec::new(),
            },
        );
    }
    if own.is_empty() {
        return Some(search.seeds(m, true));
    }
    // Turns out of the pockets: (from, onto).
    let exits = pocket_edges(q, &own)
        .flat_map(|p| {
            let node = g.edge_target(p as usize) as usize;
            (g.first_out[node]..g.first_out[node + 1]).map(move |v| (p, v))
        })
        .filter(|(p, v)| {
            !q.pockets.contains_key(v)
                && (q.edge_cost)(*v).is_finite()
                && !g.simple_restricted(*p, *v, q.profile_bit)
        })
        .collect::<Vec<_>>();
    let left = Ancestors::of(m, exits.iter().map(|(_, v)| m.rank[*v as usize]));
    for _ in 0..POCKET_ROUNDS {
        while let Some(f) = search.pop() {
            // Only the turns into the pockets are the local search's.
            if !in_own(q, &own, f) {
                continue;
            }
            for (e, _) in g.in_edges(g.edge_source(f as usize) as usize) {
                let open = !q.pockets.contains_key(&e) || in_own(q, &own, e);
                if !open
                    || !(q.edge_cost)(e).is_finite()
                    || g.simple_restricted(e, f, q.profile_bit)
                {
                    continue;
                }
                let turn = turn_sums(g, q, e, f).keeping(SEARCH_COMPLEX);
                if !turn.cost.is_finite() {
                    continue;
                }
                let label = &search.labels[&f];
                let mut local = Vec::with_capacity(label.local.len() + 1);
                local.push(f);
                local.extend_from_slice(&label.local);
                let next = Label {
                    dist: label.dist + turn.cost,
                    candidate: label.candidate,
                    sums: turn.plus(label.sums),
                    local,
                };
                search.offer(e, next);
            }
        }
        // Leaving the pockets over the metric, to come back or not.
        let reach = Reach::new(m, search.seeds(m, true), false);
        let bounds = left.costs(m, &reach, true);
        let mut returned = false;
        for (p, v) in &exits {
            let onto = turn_sums(g, q, *p, *v).keeping(SEARCH_COMPLEX);
            let known = search
                .labels
                .get(p)
                .map_or(f64::INFINITY, |label| label.dist);
            let bound = left.at(&bounds, m.rank[*v as usize]);
            if !onto.cost.is_finite() || onto.cost + bound >= known {
                continue;
            }
            // From `v`'s end: the turn onto it charged `q(v)` already.
            let from_v = Reach::new(m, vec![Seed::at(m.rank[*v as usize])], true);
            let Some((bound, sslot, tslot)) = meet(&from_v, &reach) else {
                continue;
            };
            if onto.cost + bound >= known {
                continue;
            }
            let seed = reach.seed(tslot);
            let mut local = Vec::new();
            path_edges(m, unpacking, &from_v, sslot, &reach, tslot, &mut local);
            let sums = onto.plus(sum_turns(g, q, &local)).plus(seed.start);
            let dist = sums.cost + (seed.dist - seed.start.cost);
            if dist < known {
                local.extend_from_slice(&seed.local);
                search.offer(
                    *p,
                    Label {
                        dist,
                        candidate: seed.candidate,
                        sums,
                        local,
                    },
                );
                returned = true;
            }
        }
        if !returned {
            return Some(search.seeds(m, true));
        }
    }
    None
}

/// Rounds of returns into an endpoint's pockets (see [`source_seeds`])
/// before its cells are left to the cell search.
const POCKET_ROUNDS: usize = 8;

/// The edges of the unblocked pockets `own`.
fn pocket_edges<'a>(q: &'a TurnMatrixQuery<'_>, own: &'a [u32]) -> impl Iterator<Item = u32> + 'a {
    q.pockets
        .iter()
        .filter(|(_, pocket)| own.contains(pocket))
        .map(|(edge, _)| *edge)
}

/// The least sum of an upward search's and a downward search's distances
/// over the vertices both reach, with the two slots.
fn meet(up: &Reach, down: &Reach) -> Option<(f64, usize, usize)> {
    let (mut i, mut j) = (0, 0);
    let mut best: Option<(f64, usize, usize)> = None;
    while i < up.rank.len() && j < down.rank.len() {
        match up.rank[i].cmp(&down.rank[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                let value = up.dist[i] + down.dist[j];
                if value.is_finite() && best.is_none_or(|(known, _, _)| value < known) {
                    best = Some((value, i, j));
                }
                i += 1;
                j += 1;
            }
        }
    }
    best
}

/// The exact totals of entering each of `edges` after the first, in turn.
fn sum_turns(g: &SearchGraph<'_>, q: &TurnMatrixQuery<'_>, edges: &[u32]) -> Sums {
    edges.windows(2).fold(Sums::default(), |sums, pair| {
        sums.plus(turn_sums(g, q, pair[0], pair[1]))
    })
}

/// Up to this many sources, each target's search is merged with each
/// source's; for more, the targets' searches go into buckets, which take
/// about as long to fill as this many sources' merges.
const MERGED_SOURCES: usize = 16;

/// The cells `pairs` (source, target; the sources ascending) of a matrix
/// whose endpoints have the candidates `sources` and `targets`.
pub(crate) fn turn_matrix(
    g: &SearchGraph<'_>,
    m: &CompactMetric,
    unpacking: &Unpacking<'_>,
    q: &TurnMatrixQuery<'_>,
    sources: &[Vec<AnalysisPoint>],
    targets: &[Vec<AnalysisPoint>],
    pairs: &[(usize, usize)],
) -> Vec<TurnCell> {
    // Each wanted source's pairs, and the wanted targets.
    let rows = pairs
        .chunk_by(|a, b| a.0 == b.0)
        .map(|row| (row[0].0, row))
        .collect::<Vec<_>>();
    let mut wanted = vec![false; targets.len()];
    for (_, t) in pairs {
        wanted[*t] = true;
    }
    let mut source_reach = rows
        .par_iter()
        .map(|(s, _)| {
            source_seeds(g, m, unpacking, q, &sources[*s]).map(|seeds| Reach::new(m, seeds, true))
        })
        .collect::<Vec<_>>();
    // Targets kept from earlier matrices, with their totals, and the rest.
    let keys = q.targets.map(|_| {
        (targets.par_iter().zip(&wanted))
            .map(|(points, wanted)| wanted.then(|| Arc::new(TargetKey::of(q, points))))
            .collect::<Vec<_>>()
    });
    let kept = match (q.targets, &keys) {
        (Some(cache), Some(keys)) => cache.look_up(keys),
        _ => vec![None; targets.len()],
    };
    let mut target_reach = (0..targets.len())
        .into_par_iter()
        .map(|t| {
            if !wanted[t] || kept[t].is_some() {
                return None;
            }
            target_seeds(g, m, unpacking, q, &targets[t]).map(|seeds| Reach::new(m, seeds, false))
        })
        .collect::<Vec<_>>();

    // Per row, the slots each wanted target's least path meets at.
    let meetings = {
        let reach_of = |t: usize| kept[t].as_deref().or(target_reach[t].as_ref());
        let buckets = (rows.len() > MERGED_SOURCES)
            .then(|| Buckets::fill(m.node_count(), (0..targets.len()).map(reach_of)));
        rows.par_iter()
            .zip(&source_reach)
            .map(|((_, row), reach)| {
                let Some(reach) = reach else {
                    return Vec::new();
                };
                match &buckets {
                    Some(buckets) => {
                        let best = buckets.scan(reach, targets.len());
                        row.iter().map(|(_, t)| best[*t].1).collect()
                    }
                    None => row
                        .iter()
                        .map(|(_, t)| {
                            reach_of(*t)
                                .and_then(|target| meet(reach, target))
                                .map_or((NO_SLOT, NO_SLOT), |(_, s, t)| (s as u32, t as u32))
                        })
                        .collect::<Vec<_>>(),
                }
            })
            .collect::<Vec<_>>()
    };

    // Exact totals where a path meets. A target to keep gets all of its
    // own: other sources meet it elsewhere.
    let mut source_used = source_reach
        .iter()
        .map(|reach| vec![false; reach.as_ref().map_or(0, |reach| reach.rank.len())])
        .collect::<Vec<_>>();
    let mut target_used = target_reach
        .iter()
        .map(|reach| vec![q.targets.is_some(); reach.as_ref().map_or(0, |reach| reach.rank.len())])
        .collect::<Vec<_>>();
    for (((_, row), met), used) in rows.iter().zip(&meetings).zip(&mut source_used) {
        for ((_, t), (sslot, tslot)) in row.iter().zip(met) {
            if *sslot != NO_SLOT {
                used[*sslot as usize] = true;
                if let Some(used) = target_used[*t].get_mut(*tslot as usize) {
                    *used = true;
                }
            }
        }
    }
    let mut trees = source_reach
        .iter_mut()
        .zip(source_used)
        .chain(target_reach.iter_mut().zip(target_used))
        .filter_map(|(reach, used)| Some((reach.as_mut()?, used)))
        .collect::<Vec<_>>();
    trees
        .par_iter_mut()
        .for_each(|(reach, used)| reach.close(used));
    let arc_sums = ArcSums::build(g, m, unpacking, q, &trees);
    trees
        .into_par_iter()
        .for_each(|(reach, used)| reach.accumulate(&arc_sums, &used));
    drop(arc_sums);
    let targets_reached = kept
        .into_iter()
        .zip(target_reach)
        .map(|(kept, reach)| kept.or(reach.map(Arc::new)))
        .collect::<Vec<_>>();
    if let (Some(cache), Some(keys)) = (q.targets, keys) {
        cache.keep(keys, &targets_reached);
    }

    // Cells the trees do not stand for: endpoints on one edge, or a
    // destination straight out of an untraversed candidate's end (the cell
    // search charges no turn there).
    let untraversed = |point: &AnalysisPoint| {
        (1.0 - point.fraction).clamp(0.0, 1.0) <= SEED_TRAVERSED_FRACTION_EPSILON
    };
    let shares_edge = |s: usize, t: usize| {
        sources[s].iter().any(|o| {
            targets[t].iter().any(|d| {
                d.edge == o.edge
                    || (untraversed(o)
                        && g.edge_source(d.edge as usize) == g.edge_target(o.edge as usize))
            })
        })
    };
    // Each endpoint's search folds in the returns to its own pockets, not
    // those through the other's.
    let own = |points: &[Vec<AnalysisPoint>]| -> Vec<Vec<u32>> {
        points.iter().map(|points| own_pockets(q, points)).collect()
    };
    let (source_pockets, target_pockets) = (own(sources), own(targets));
    let in_two_pockets = |s: usize, t: usize| {
        !source_pockets[s].is_empty()
            && !target_pockets[t].is_empty()
            && source_pockets[s] != target_pockets[t]
    };
    // A path that takes a complex restriction's last turn is checked for the
    // whole sequence on its edges. Many cells share a target's side of such
    // a path: each is unpacked once.
    let takes_last_turn = |sums: &Sums| sums.search & SEARCH_COMPLEX != 0;
    let longest = longest_complex(g, q.profile_bit);
    let mut target_sides = rows
        .par_iter()
        .zip(&meetings)
        .flat_map_iter(|((_, row), met)| row.iter().zip(met))
        .filter(|(_, (_, tslot))| *tslot != NO_SLOT)
        .filter_map(|((_, t), (_, tslot))| {
            let target = targets_reached[*t].as_ref()?;
            takes_last_turn(&target.sums[*tslot as usize]).then_some((*t, *tslot))
        })
        .collect::<Vec<_>>();
    target_sides.par_sort_unstable();
    target_sides.dedup();
    let target_sides = target_sides
        .into_par_iter()
        .map(|(t, tslot)| {
            let target = targets_reached[t].as_ref().expect("searched above");
            let mut edges = Vec::new();
            target.edges_from(m, unpacking, tslot as usize, &mut edges);
            let violates = violates_complex(g, q.profile_bit, &edges);
            edges.truncate(longest + 1);
            edges.shrink_to_fit();
            ((t, tslot), (violates, edges))
        })
        .collect::<FxHashMap<_, _>>();
    let cell = |s: usize, reach: &Reach, t: usize, met: (u32, u32), sides: &mut SourceSides| {
        let Some(target) = &targets_reached[t] else {
            return TurnCell::Search;
        };
        if shares_edge(s, t) {
            return TurnCell::Search;
        }
        if met.0 == NO_SLOT {
            return if in_two_pockets(s, t) {
                TurnCell::Search
            } else {
                TurnCell::NoPath
            };
        }
        let (sslot, tslot) = (met.0 as usize, met.1 as usize);
        let (from, to) = (reach.sums[sslot], target.sums[tslot]);
        let path = from.plus(to);
        if path.search & !SEARCH_COMPLEX != 0 {
            return TurnCell::Search;
        }
        if takes_last_turn(&from)
            && *sides.violates.entry(met.0).or_insert_with(|| {
                let mut edges = Vec::new();
                reach.edges_to(m, unpacking, sslot, usize::MAX, &mut edges);
                violates_complex(g, q.profile_bit, &edges)
            })
        {
            return TurnCell::Search;
        }
        if takes_last_turn(&to) {
            let (violates, edges) = &target_sides[&(t, met.1)];
            // A sequence begun on the source's side.
            let across = || {
                let mut path = Vec::new();
                reach.edges_to(m, unpacking, sslot, longest, &mut path);
                // The target's side starts at the edge the source's ends on.
                path.extend_from_slice(&edges[1..]);
                violates_complex(g, q.profile_bit, &path)
            };
            if *violates || across() {
                return TurnCell::Search;
            }
        }
        TurnCell::Path {
            cost: path.cost,
            duration_s: path.duration_s,
            distance_m: path.distance_m,
            origin_index: reach.seed(sslot).candidate as usize,
            destination_index: target.seed(tslot).candidate as usize,
            edges: q.edges.then(|| {
                let mut edges = Vec::new();
                reach.edges_to(m, unpacking, sslot, usize::MAX, &mut edges);
                // The target's side starts at the edge the source's ends on.
                edges.pop();
                target.edges_from(m, unpacking, tslot, &mut edges);
                edges.into_boxed_slice()
            }),
        }
    };
    rows.par_iter()
        .zip(&source_reach)
        .zip(&meetings)
        .flat_map_iter(|(((s, row), reach), met)| {
            let cell = &cell;
            let mut sides = SourceSides::default();
            row.iter().enumerate().map(move |(at, (_, t))| match reach {
                Some(reach) => cell(*s, reach, *t, met[at], &mut sides),
                None => TurnCell::Search,
            })
        })
        .collect()
}

/// By slot, whether a source's side of a path takes a complex restriction's
/// whole sequence.
#[derive(Default)]
struct SourceSides {
    violates: FxHashMap<u32, bool>,
}

/// Per vertex (by rank), the targets whose searches reach it.
struct Buckets {
    first: Vec<u32>,
    entries: Vec<Entry>,
}

#[derive(Clone, Copy)]
struct Entry {
    dist: f64,
    target: u32,
    slot: u32,
}

/// The least cost found and the slots (source's, target's) it meets at.
type Meeting = (f64, (u32, u32));

impl Buckets {
    /// The buckets of `targets`' searches (`None`: not searched) over `n`
    /// vertices.
    fn fill<'r>(n: usize, targets: impl Iterator<Item = Option<&'r Reach>> + Clone) -> Self {
        let reached = targets
            .enumerate()
            .filter_map(|(t, reach)| Some((t as u32, reach?)))
            .flat_map(|(target, reach)| {
                (reach.rank.iter().zip(&reach.dist).enumerate())
                    .filter(|(_, (_, dist))| dist.is_finite())
                    .map(move |(slot, (rank, dist))| {
                        let slot = slot as u32;
                        let dist = *dist;
                        (*rank, Entry { dist, target, slot })
                    })
            });
        let mut first = vec![0u32; n + 1];
        for (rank, _) in reached.clone() {
            first[rank as usize + 1] += 1;
        }
        for x in 0..n {
            first[x + 1] += first[x];
        }
        let nothing = Entry {
            dist: f64::INFINITY,
            target: 0,
            slot: NO_SLOT,
        };
        let mut entries = vec![nothing; first[n] as usize];
        // Filled at each bucket's start, which moves on to the next's.
        for (rank, entry) in reached {
            let at = &mut first[rank as usize];
            entries[*at as usize] = entry;
            *at += 1;
        }
        first.rotate_right(1);
        first[0] = 0;
        Self { first, entries }
    }

    /// By target (of `count`), where the least path from `source` meets it.
    fn scan(&self, source: &Reach, count: usize) -> Vec<Meeting> {
        let mut best = vec![(f64::INFINITY, (NO_SLOT, NO_SLOT)); count];
        for (slot, (rank, dist)) in source.rank.iter().zip(&source.dist).enumerate() {
            if !dist.is_finite() {
                continue;
            }
            let rank = *rank as usize;
            for entry in &self.entries[self.first[rank] as usize..self.first[rank + 1] as usize] {
                let value = dist + entry.dist;
                let best = &mut best[entry.target as usize];
                if value < best.0 {
                    *best = (value, (slot as u32, entry.slot));
                }
            }
        }
        best
    }
}

/// Exact sums of arcs, unpacked to turns: those the searches' trees use and
/// every arc they unpack to.
struct ArcSums {
    marks: ArcMarks,
    /// By mark.
    sums: Vec<Sums>,
}

/// A set of arcs, and each one's place among them in arc order.
struct ArcMarks {
    words: Vec<AtomicU64>,
    /// The marks before each word.
    before: Vec<u32>,
}

impl ArcMarks {
    fn new(arc_count: usize) -> Self {
        let mut words = Vec::new();
        words.resize_with(arc_count.div_ceil(64), AtomicU64::default);
        Self {
            words,
            before: Vec::new(),
        }
    }

    /// Marks `arc`; whether it was not yet.
    fn mark(&self, arc: u32) -> bool {
        let bit = 1u64 << (arc % 64);
        let word = &self.words[arc as usize / 64];
        // Most arcs are met again and again.
        word.load(Ordering::Relaxed) & bit == 0 && word.fetch_or(bit, Ordering::Relaxed) & bit == 0
    }

    /// Counts the marks, once all are made, for [`Self::at`].
    fn count(&mut self) -> usize {
        let mut count = 0;
        self.before = Vec::with_capacity(self.words.len());
        for word in &mut self.words {
            self.before.push(count);
            count += word.get_mut().count_ones();
        }
        count as usize
    }

    /// The place of a marked `arc`.
    #[inline]
    fn at(&self, arc: u32) -> usize {
        let word = arc as usize / 64;
        let below = self.words[word].load(Ordering::Relaxed) & ((1u64 << (arc % 64)) - 1);
        self.before[word] as usize + below.count_ones() as usize
    }
}

/// An arc of [`ArcSums`]: a turn, summed, or a shortcut's two halves, at
/// their lower vertex.
enum Unpacked {
    Turn(Sums),
    Halves(u32, u32),
}

impl ArcSums {
    fn get(&self, arc: u32) -> Sums {
        self.sums[self.marks.at(arc)]
    }

    /// The sums of the arcs into the used slots of `trees`.
    fn build(
        g: &SearchGraph<'_>,
        m: &CompactMetric,
        unpacking: &Unpacking<'_>,
        q: &TurnMatrixQuery<'_>,
        trees: &[(&mut Reach, Vec<bool>)],
    ) -> Self {
        let mut marks = ArcMarks::new(m.up.head.len() + m.down.head.len());
        // Each arc once, with its lower vertex, the trees' arcs first.
        let mut arcs = trees
            .par_iter()
            .flat_map_iter(|(reach, used)| {
                let mut found = Vec::new();
                let mut pending = (0..reach.rank.len())
                    .filter(|slot| used[*slot] && reach.pred[*slot] != NO_SLOT)
                    .map(|slot| (reach.arc[slot], reach.rank[reach.pred[slot] as usize]))
                    .collect::<Vec<_>>();
                while let Some((arc, x)) = pending.pop() {
                    if !marks.mark(arc) {
                        continue;
                    }
                    let unpacked = match halves(m, unpacking, arc, x) {
                        Some((first, second, z)) => {
                            pending.push((first, z));
                            pending.push((second, z));
                            Unpacked::Halves(first, second)
                        }
                        None => {
                            let (e, f) = turn_of(m, arc, x);
                            Unpacked::Turn(turn_sums(g, q, e, f))
                        }
                    };
                    found.push((x, arc, unpacked));
                }
                found
            })
            .collect::<Vec<_>>();
        // A shortcut's halves are arcs of a lower vertex: in rank order they
        // are summed before it.
        arcs.par_sort_unstable_by_key(|(x, _, _)| *x);
        let mut sums = vec![Sums::default(); marks.count()];
        for (_, arc, unpacked) in arcs {
            sums[marks.at(arc)] = match unpacked {
                Unpacked::Turn(turn) => turn,
                Unpacked::Halves(first, second) => {
                    sums[marks.at(first)].plus(sums[marks.at(second)])
                }
            };
        }
        Self { marks, sums }
    }
}

/// The two halves of the shortcut `arc` of lower vertex `x`, in path order,
/// and their lower vertex (see [`Triangles`]); `None` for a turn.
#[inline]
fn halves(
    m: &CompactMetric,
    unpacking: &Unpacking<'_>,
    arc: u32,
    x: u32,
) -> Option<(u32, u32, u32)> {
    let z = unpacking.mid(m, arc, x);
    if z == NO_NODE {
        return None;
    }
    let up_len = m.up.head.len() as u32;
    // Up: x to y; down: y to x.
    let (from, to) = if arc < up_len {
        (x, m.up.head[arc as usize])
    } else {
        (m.down.head[(arc - up_len) as usize], x)
    };
    let first = find(&m.down, z as usize, from).expect("an unpacked arc") as u32 + up_len;
    let second = find(&m.up, z as usize, to).expect("an unpacked arc") as u32;
    Some((first, second, z))
}

/// The edges of the turn `arc`, of lower vertex `x`, stands for.
#[inline]
fn turn_of(m: &CompactMetric, arc: u32, x: u32) -> (u32, u32) {
    let up_len = m.up.head.len() as u32;
    if arc < up_len {
        let y = m.up.head[arc as usize];
        (m.edge(x), m.edge(y))
    } else {
        let y = m.down.head[(arc - up_len) as usize];
        (m.edge(y), m.edge(x))
    }
}

/// A path entering an edge whose query cost is not the metric's: the
/// metric's least path may not be the query's.
const SEARCH_COST: u8 = 1;
/// A path taking a complex restriction's last turn: banned if it took the
/// whole sequence (checked on the unpacked path).
const SEARCH_COMPLEX: u8 = 2;

/// The turn `e` to `f`'s exact totals (`f` entered whole), and why a path
/// through it may not be the query's.
fn turn_sums(g: &SearchGraph<'_>, q: &TurnMatrixQuery<'_>, e: u32, f: u32) -> Sums {
    let c = (q.edge_cost)(f);
    let mut search = 0;
    if c.to_bits() != q.base[f as usize].to_bits() {
        search |= SEARCH_COST;
    }
    if completes_complex(g, q.profile_bit, e, f) {
        search |= SEARCH_COMPLEX;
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
    let flagged = g.edge_flags(f as usize) & EDGE_FLAG_COMPLEX_RESTRICTION_TO != 0;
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

/// The most edges before the last of `profile_bit`'s complex restrictions.
fn longest_complex(g: &SearchGraph<'_>, profile_bit: u16) -> usize {
    (0..g.complex_to.len())
        .filter(|row| g.complex_mask.get(*row) & profile_bit != 0)
        .map(|row| (g.complex_prefix_start[row + 1] - g.complex_prefix_start[row]) as usize)
        .max()
        .unwrap_or(0)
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
        complex_rows(g, profile_bit, edges[index]).any(|prefix| edges[..index].ends_with(prefix))
    })
}

/// The edges a cell's path enters, in order: up the source's tree from its
/// seed to `sslot`, then down the target's from `tslot` to its seed, each
/// arc unpacked to turns (after the source seed's local edges, which end
/// at the seed's own).
fn path_edges(
    m: &CompactMetric,
    unpacking: &Unpacking<'_>,
    source: &Reach,
    sslot: usize,
    target: &Reach,
    tslot: usize,
    out: &mut Vec<u32>,
) {
    let mut up = Vec::new();
    let mut slot = sslot;
    while source.pred[slot] != NO_SLOT {
        let arc = source.arc[slot];
        slot = source.pred[slot] as usize;
        up.push((arc, source.rank[slot]));
    }
    let seed = m.edge(source.rank[slot]);
    if out.last() != Some(&seed) {
        out.push(seed);
    }
    for (arc, x) in up.into_iter().rev() {
        unpack(m, unpacking, arc, x, out);
    }
    let mut slot = tslot;
    while target.pred[slot] != NO_SLOT {
        let arc = target.arc[slot];
        slot = target.pred[slot] as usize;
        unpack(m, unpacking, arc, target.rank[slot], out);
    }
}

/// Appends the heads of the turns of `arc`, of lower vertex `x`, in path
/// order.
fn unpack(m: &CompactMetric, unpacking: &Unpacking<'_>, arc: u32, x: u32, out: &mut Vec<u32>) {
    let mut pending = vec![(arc, x)];
    while let Some((arc, x)) = pending.pop() {
        match halves(m, unpacking, arc, x) {
            // Pushed in reverse: the first half pops first.
            Some((first, second, z)) => pending.extend([(second, z), (first, z)]),
            None => out.push(turn_of(m, arc, x).1),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(edge: u32) -> (Option<Arc<TargetKey>>, Option<Arc<Reach>>) {
        let key = TargetKey {
            points: vec![(edge, 0, 0)],
            pockets: Vec::new(),
        };
        let reach = Reach {
            seeds: Vec::new(),
            rank: vec![edge; 100],
            dist: vec![0.0; 100],
            pred: vec![NO_SLOT; 100],
            arc: vec![NO_SLOT; 100],
            origin: vec![NO_SLOT; 100],
            sums: vec![Sums::default(); 100],
        };
        (Some(Arc::new(key)), Some(Arc::new(reach)))
    }

    /// One matrix to `edges`: which of them were kept.
    fn matrix(cache: &TargetCache, edges: std::ops::Range<u32>) -> Vec<bool> {
        let (keys, reached) = edges.map(target).unzip::<_, _, Vec<_>, Vec<_>>();
        let kept = cache.look_up(&keys);
        cache.keep(keys, &reached);
        kept.iter().map(Option::is_some).collect()
    }

    #[test]
    fn the_least_recent_targets_go_first_and_never_a_matrixs_own() {
        let one = TargetCache::new(usize::MAX);
        matrix(&one, 0..1);
        let each = one.heap_bytes();
        assert!(each > 100 * size_of::<Sums>());
        let cache = TargetCache::new(4 * each);
        assert_eq!(matrix(&cache, 0..2), [false; 2]);
        assert_eq!(matrix(&cache, 2..4), [false; 2]);
        assert_eq!(cache.heap_bytes(), 4 * each);
        // 0 and 1 are used again, so 2 and 3 make room.
        assert_eq!(matrix(&cache, 0..2), [true; 2]);
        assert_eq!(matrix(&cache, 4..6), [false; 2]);
        assert_eq!(matrix(&cache, 0..2), [true; 2]);
        assert_eq!(matrix(&cache, 2..4), [false; 2]);
        // More targets than fit: the first ones stay, matrix after matrix.
        assert_eq!(matrix(&cache, 10..16), [false; 6]);
        assert_eq!(
            matrix(&cache, 10..16),
            [true, true, true, true, false, false]
        );
        assert_eq!(cache.heap_bytes(), 4 * each);
        cache.clear();
        assert_eq!(cache.heap_bytes(), 0);
        assert_eq!(matrix(&cache, 0..1), [false]);
    }

    #[test]
    fn arc_marks_number_the_marked_arcs_in_order() {
        let mut marks = ArcMarks::new(300);
        let arcs = [0, 1, 63, 64, 130, 299];
        for arc in arcs.iter().rev() {
            assert!(marks.mark(*arc));
            assert!(!marks.mark(*arc));
        }
        assert_eq!(marks.count(), arcs.len());
        for (at, arc) in arcs.into_iter().enumerate() {
            assert_eq!(marks.at(arc), at);
        }
    }
}
