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
//!    the triangle it was customized from ([`Unpacking`]), the arcs on the
//!    searches' trees are unpacked once per request into per-arc sums, and
//!    each tree slot accumulates them from its seed, so a cell is one
//!    addition.
//! 4. **Fallback.** A path is the query's only where the metric is: a path
//!    over the metric through an edge whose query cost differs from the
//!    metric's (an override), a path that takes a complex restriction's
//!    whole sequence (checked on the unpacked path when it takes a last
//!    turn of one), a cell whose endpoints share an edge or whose
//!    destination is straight out of an untraversed origin (where the cell
//!    search waives a turn), and a cell with no path while pockets are
//!    unblocked are left to the cell search ([`TurnCell::Search`]).

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use rayon::prelude::*;
use rustc_hash::FxHashMap;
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
/// on every edge but the unblocked pockets'), durations, and restrictions.
pub(crate) struct TurnMatrixQuery<'a> {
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
    /// The profile whose restrictions apply.
    pub profile_bit: u16,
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

impl Reach {
    /// From `seeds`, upward (`upward`: over up arcs, a source's search;
    /// else down arcs, a target's).
    fn new(m: &CompactMetric, seeds: Vec<Seed>, upward: bool) -> Self {
        let mut rank = Vec::new();
        for seed in &seeds {
            let mut x = seed.rank;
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

    /// The seed `slot`'s path starts (a source's) or ends (a target's) at.
    fn seed(&self, slot: usize) -> &Seed {
        &self.seeds[self.origin[slot] as usize]
    }
}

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

    fn seeds(&self, m: &CompactMetric) -> Vec<Seed> {
        self.labels
            .iter()
            .map(|(edge, label)| Seed {
                rank: m.rank[*edge as usize],
                dist: label.dist,
                candidate: label.candidate,
                start: label.sums,
                local: label.local.clone(),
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
    unpacking: &Unpacking,
    q: &TurnMatrixQuery<'_>,
    points: &[AnalysisPoint],
) -> Option<Vec<Seed>> {
    let own = own_pockets(q, points);
    // A foreign pocket's edges are closed to this endpoint.
    let open = |edge: u32| !q.pockets.contains_key(&edge) || in_own(q, &own, edge);
    let mut search = LocalSearch::default();
    for (index, point) in points.iter().enumerate() {
        let c = f64::from((q.edge_cost)(point.edge));
        if !c.is_finite() {
            continue;
        }
        let remaining = (1.0 - point.fraction).clamp(0.0, 1.0);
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
        let node = g.edge_target[point.edge as usize] as usize;
        for f in g.first_out[node]..g.first_out[node + 1] {
            // Exactly as the cell search charges it, with no restriction.
            let first = turn_sums(g, q, point.edge, f).keeping(0);
            if first.cost.is_finite() && open(f) {
                search.offer(
                    f,
                    Label {
                        dist: at + first.cost,
                        candidate: index as u32,
                        sums: along.plus(first),
                        local: vec![f],
                    },
                );
            }
        }
    }
    if own.is_empty() {
        return Some(search.seeds(m));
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
    for _ in 0..POCKET_ROUNDS {
        while let Some(e) = search.pop() {
            let node = g.edge_target[e as usize] as usize;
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
        let reach = Reach::new(m, search.seeds(m), true);
        let mut returned = false;
        for (u, p) in &entries {
            let into = turn_sums(g, q, *u, *p).keeping(SEARCH_COMPLEX);
            let known = search
                .labels
                .get(p)
                .map_or(f64::INFINITY, |label| label.dist);
            if !into.cost.is_finite() {
                continue;
            }
            let to_u = Reach::new(
                m,
                vec![Seed {
                    rank: m.rank[*u as usize],
                    dist: 0.0,
                    candidate: 0,
                    start: Sums::default(),
                    local: Vec::new(),
                }],
                false,
            );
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
            return Some(search.seeds(m));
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
    unpacking: &Unpacking,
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
        return Some(search.seeds(m));
    }
    // Turns out of the pockets: (from, onto).
    let exits = pocket_edges(q, &own)
        .flat_map(|p| {
            let node = g.edge_target[p as usize] as usize;
            (g.first_out[node]..g.first_out[node + 1]).map(move |v| (p, v))
        })
        .filter(|(p, v)| {
            !q.pockets.contains_key(v)
                && (q.edge_cost)(*v).is_finite()
                && !g.simple_restricted(*p, *v, q.profile_bit)
        })
        .collect::<Vec<_>>();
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
        let reach = Reach::new(m, search.seeds(m), false);
        let mut returned = false;
        for (p, v) in &exits {
            let onto = turn_sums(g, q, *p, *v).keeping(SEARCH_COMPLEX);
            let known = search
                .labels
                .get(p)
                .map_or(f64::INFINITY, |label| label.dist);
            if !onto.cost.is_finite() {
                continue;
            }
            // From `v`'s end: the turn onto it charged `q(v)` already.
            let from_v = Reach::new(
                m,
                vec![Seed {
                    rank: m.rank[*v as usize],
                    dist: 0.0,
                    candidate: 0,
                    start: Sums::default(),
                    local: Vec::new(),
                }],
                true,
            );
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
            return Some(search.seeds(m));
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

/// The cells `pairs` (source, target) of a matrix whose endpoints have the
/// candidates `sources` and `targets`.
pub(crate) fn turn_matrix(
    g: &SearchGraph<'_>,
    m: &CompactMetric,
    unpacking: &Unpacking,
    q: &TurnMatrixQuery<'_>,
    sources: &[Vec<AnalysisPoint>],
    targets: &[Vec<AnalysisPoint>],
    pairs: &[(usize, usize)],
) -> Vec<TurnCell> {
    let mut wanted_sources = vec![false; sources.len()];
    let mut wanted_targets = vec![false; targets.len()];
    for (s, t) in pairs {
        wanted_sources[*s] = true;
        wanted_targets[*t] = true;
    }
    let mut source_reach = (0..sources.len())
        .into_par_iter()
        .map(|s| {
            wanted_sources[s]
                .then(|| {
                    source_seeds(g, m, unpacking, q, &sources[s])
                        .map(|seeds| Reach::new(m, seeds, true))
                })
                .flatten()
        })
        .collect::<Vec<_>>();
    let mut target_reach = (0..targets.len())
        .into_par_iter()
        .map(|t| {
            wanted_targets[t]
                .then(|| {
                    target_seeds(g, m, unpacking, q, &targets[t])
                        .map(|seeds| Reach::new(m, seeds, false))
                })
                .flatten()
        })
        .collect::<Vec<_>>();

    // Exact sums of every arc the trees use, unpacked.
    let arc_sums = ArcSums::build(g, m, unpacking, q, &source_reach, &target_reach);
    let accumulate = |reach: &mut Reach| {
        let mut sums = vec![Sums::default(); reach.rank.len()];
        for i in 0..reach.rank.len() {
            sums[i] = if reach.pred[i] != NO_SLOT {
                sums[reach.pred[i] as usize].plus(arc_sums.get(reach.arc[i]))
            } else if reach.origin[i] != NO_SLOT {
                reach.seed(i).start
            } else {
                Sums::default()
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
                        && g.edge_source(d.edge as usize) == g.edge_target[o.edge as usize])
            })
        })
    };
    let mut by_source = vec![Vec::new(); sources.len()];
    for (index, (s, t)) in pairs.iter().enumerate() {
        by_source[*s].push((*t, index));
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
                    // A pocket's local searches may miss a path: search it.
                    (Some(_), (value, _, _)) if !value.is_finite() => {
                        if q.pockets.is_empty() {
                            TurnCell::NoPath
                        } else {
                            TurnCell::Search
                        }
                    }
                    (Some(target), (_, sslot, tslot)) => {
                        let (sslot, tslot) = (sslot as usize, tslot as usize);
                        let path = reach.sums[sslot].plus(target.sums[tslot]);
                        let violates = || {
                            let mut edges = reach.seed(sslot).local.clone();
                            path_edges(m, unpacking, reach, sslot, target, tslot, &mut edges);
                            edges.extend_from_slice(&target.seed(tslot).local);
                            violates_complex(g, q.profile_bit, &edges)
                        };
                        let search = if path.search & SEARCH_COMPLEX != 0 && !violates() {
                            path.search & !SEARCH_COMPLEX
                        } else {
                            path.search
                        };
                        if search != 0 {
                            TurnCell::Search
                        } else {
                            TurnCell::Path {
                                cost: path.cost,
                                duration_s: path.duration_s,
                                distance_m: path.distance_m,
                                origin_index: reach.seed(sslot).candidate as usize,
                                destination_index: target.seed(tslot).candidate as usize,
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
    cells
}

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
                                (
                                    m.node[m.down.head[(arc - up_len) as usize] as usize],
                                    m.node[x],
                                )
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
        complex_rows(g, profile_bit, edges[index]).any(|prefix| edges[..index].ends_with(prefix))
    })
}

/// The edges a cell's path enters, in order: up the source's tree from its
/// seed to `sslot`, then down the target's from `tslot` to its seed, each
/// arc unpacked to turns (after the source seed's local edges, which end
/// at the seed's own).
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
