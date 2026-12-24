//! The edge-based A* across a bundle's containers, with the package search's
//! semantics (forward labels on edges, cost to the end of the edge; backward
//! labels on edges, cost from entering the edge to the destination; paths
//! joined at transitions) and a container in each label (see module
//! `bundle`).
//!
//! A forward label lives in the container that owns its edge's target, the
//! node it expands; a backward label in the container that owns its edge's
//! source. Each side crosses into a neighbour on the neighbour's copy of a
//! portal edge and replays its restriction state there. A join happens at a
//! node, in the container that owns it, which holds both edges. Complex
//! restrictions that span the join are checked on the whole joined path, each
//! in the container that owns the source of the restriction's last edge.
//!
//! As in the package search, each side is an A* of its own, which needs
//! lower bounds and not consistent ones, and the backward side starts late:
//! most searches end before it does, and its bounds are never set up.

use std::cell::OnceCell;
use std::cmp::Ordering;
use std::collections::BinaryHeap;

use rustc_hash::{FxHashMap, FxHashSet};
use wayfarer_package::format::{ColumnPieceKinds, PieceKind};

use super::RegionEdge;
use super::bundle::Bundle;
use crate::package::EDGE_FLAG_COMPLEX_RESTRICTION_TO;
use crate::package::SearchGraph;
use crate::package::columns::{ColumnHandle, CostColumn};
use crate::package::paged::PagedSlots;
use crate::package::restrictions::{ComplexAutomata, ROOT};
use crate::package::search::{
    PATH_HASH_BASE, SideChoice, U_TURN_COST, approach_costs, chain_continuation, chain_predecessor,
    opposing_edge, path_hash_edge, tie_window,
};
use crate::types::{CorrelatedLocation, MobilityProfile};

const NO_LABEL: u32 = u32::MAX;
/// The two sides, as indexes.
const FORWARD: usize = 0;
const BACKWARD: usize = 1;
/// As the package search: a seed this close to its edge's end traverses
/// nothing.
const SEED_TRAVERSED_FRACTION_EPSILON: f64 = 1e-9;

/// One container's part of a query.
pub(super) struct Side<'a> {
    pub(super) g: SearchGraph<'a>,
    pub(super) column: CostColumn<'a>,
    pub(super) profile_bit: u16,
    pub(super) automata: &'a ComplexAutomata,
}

impl<'a> Side<'a> {
    /// A side reading `g`, which the column borrows (a derived column's
    /// pages are costed from it).
    pub(super) fn new(
        g: &'a SearchGraph<'a>,
        handle: &'a ColumnHandle,
        profile: MobilityProfile,
    ) -> Self {
        let profile_bit = g.profile_bit(profile);
        Self {
            g: *g,
            column: handle.column(g),
            profile_bit,
            automata: g.complex_automata(profile_bit),
        }
    }

    pub(super) fn cost(&self, edge: u32) -> f64 {
        f64::from(self.column.cost(edge))
    }

    /// Whether a path in `state`, whose last traversed edge is
    /// `last_traversed`, may not enter `next`.
    pub(super) fn restricted(&self, state: u32, last_traversed: Option<u32>, next: u32) -> bool {
        last_traversed
            .is_some_and(|previous| self.g.simple_restricted(previous, next, self.profile_bit))
            || self.automata.forbids(state, next)
    }
}

/// An endpoint's edge, in the container that owns its source.
#[derive(Clone, Copy)]
pub(super) struct Endpoint {
    pub(super) region: usize,
    pub(super) edge: u32,
}

#[derive(Clone, Copy)]
struct Label {
    /// The container that owns the edge's target, and the edge there.
    region: u16,
    edge: u32,
    /// The edge in the container that owns its source (the same as
    /// `region`, `edge` unless the label crossed into a neighbour).
    owner: RegionEdge,
    pred: u32,
    cost: f64,
    origin: u16,
    traversed: bool,
    /// In `region`'s automaton.
    state: u32,
    /// The traversed edges up to this label: how many, and their hash (see
    /// [`PathHash`]).
    path: PathHash,
    /// The first edge of the walk this label ends (see [`Run::walk_forward`]), or
    /// `NO_LABEL` when the label follows its predecessor directly.
    via: u32,
    /// Whether the walk turned back at the end of `via` onto `edge`.
    back: bool,
}

#[derive(Clone, Copy)]
struct BackwardLabel {
    /// The container that owns the edge's source, and the edge there.
    region: u16,
    edge: u32,
    /// Successor label (towards the destination); `NO_LABEL` for a seed.
    next: u32,
    cost: f64,
    destination: u16,
    /// In `region`'s backward automaton.
    state: u32,
    path: Suffix,
    /// The edge the backward walk this label ends started from (its last in
    /// path order), or `NO_LABEL`; see [`Label::via`].
    via: u32,
    back: bool,
}

/// A path's edges, each in the container that owns its source, as their count
/// and a polynomial hash: joins tell the path they hold from another of the
/// same cost without walking it.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
struct PathHash {
    len: u32,
    hash: u64,
}

impl PathHash {
    fn of(edge: RegionEdge) -> u64 {
        path_hash_edge((u64::from(edge.region) << 32) | u64::from(edge.edge))
    }

    /// This path and `edge` after it.
    fn then(self, edge: RegionEdge) -> Self {
        Self {
            len: self.len + 1,
            hash: self
                .hash
                .wrapping_mul(PATH_HASH_BASE)
                .wrapping_add(Self::of(edge)),
        }
    }
}

/// A path that later edges are put before: its hash, and
/// [`PATH_HASH_BASE`] to the power of its edges.
#[derive(Clone, Copy)]
struct Suffix {
    path: PathHash,
    pow: u64,
}

impl Suffix {
    const EMPTY: Self = Self {
        path: PathHash { len: 0, hash: 0 },
        pow: 1,
    };

    /// `edge` and this path after it.
    fn after(self, edge: RegionEdge) -> Self {
        Self {
            path: self.joined(PathHash::default().then(edge)),
            pow: self.pow.wrapping_mul(PATH_HASH_BASE),
        }
    }

    /// `before` and this path after it.
    fn joined(self, before: PathHash) -> PathHash {
        PathHash {
            len: before.len + self.path.len,
            hash: before
                .hash
                .wrapping_mul(self.pow)
                .wrapping_add(self.path.hash),
        }
    }
}

/// One container's nodes a query may walk through.
struct Walk<'g> {
    kinds: ColumnPieceKinds<'g>,
    /// Marked nodes of pieces a portal edge touches
    /// ([`Bundle::border_pieces`]).
    border: &'g FxHashSet<u32>,
}

#[derive(Clone, Copy)]
struct Entry {
    priority: f64,
    seq: u32,
    label: u32,
}

impl PartialEq for Entry {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}
impl Eq for Entry {}
impl PartialOrd for Entry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Entry {
    // Min-heap on (priority, insertion order).
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .priority
            .total_cmp(&self.priority)
            .then_with(|| other.seq.cmp(&self.seq))
    }
}

struct Destination {
    region: usize,
    edge: u32,
    fraction: f64,
}

/// The best path joined so far.
struct Meeting {
    forward: u32,
    backward: u32,
    cost: f64,
    path: PathHash,
}

/// What the search did.
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct Counters {
    pub(super) settled: usize,
    pub(super) visited: usize,
    pub(super) crossings: usize,
    pub(super) replayed: usize,
    pub(super) unresolved_replays: usize,
    pub(super) unmatched: usize,
}

/// A path found by [`Search::run`].
pub(super) struct Path {
    /// Each edge in the container that owns its source, destination edge
    /// last.
    pub(super) edges: Vec<RegionEdge>,
    pub(super) origin_index: usize,
    pub(super) destination_index: usize,
    pub(super) cost: f64,
    pub(super) distance_m: f64,
    pub(super) duration_s: f64,
}

/// A query across the bundle. `forward(container, node)` bounds the cost from
/// a node to the destinations, `backward(container, node)` the cost from the
/// origins to it, in request costs (infinite: none reachable).
pub(super) struct Search<'a, 'g, F, B> {
    pub(super) bundle: &'a Bundle,
    pub(super) sides: &'a [Side<'g>],
    pub(super) origins: &'a [CorrelatedLocation],
    pub(super) destinations: &'a [CorrelatedLocation],
    pub(super) origin_ends: &'a [Endpoint],
    pub(super) destination_ends: &'a [Endpoint],
    /// The stored column of every side.
    pub(super) column: usize,
    pub(super) forward: F,
    pub(super) backward: B,
    /// Edges the forward side settles before the backward side starts, or 0:
    /// both start at once.
    pub(super) forward_alone: usize,
}

struct Run<'s, 'a, 'g, F, B> {
    q: &'s Search<'a, 'g, F, B>,
    labels: Vec<Label>,
    b_labels: Vec<BackwardLabel>,
    /// By container: the label of each edge in the root state.
    state: &'s mut [RegionState],
    /// The edges labelled there, forward and backward, to clear after the
    /// search.
    touched: [Vec<(u16, u32)>; 2],
    /// Labels in other states, forward and backward.
    others: [OtherStates; 2],
    heap: BinaryHeap<Entry>,
    b_heap: BinaryHeap<Entry>,
    seq: u32,
    origin_approach: Vec<f64>,
    destination_approach: Vec<f64>,
    destinations: Vec<Destination>,
    counters: Counters,
    /// By container, on first use: the pieces the search walks through;
    /// `None` when the package marks none.
    walks: Vec<OnceCell<Option<Walk<'s>>>>,
    /// Marked nodes of the pieces that hold an endpoint, not walked.
    endpoint_nodes: FxHashSet<(u16, u32)>,
}

/// Labels in states other than the root (rare).
#[derive(Default)]
struct OtherStates {
    /// By (container, edge, state).
    slots: FxHashMap<(u16, u32, u32), u32>,
    /// By (container, edge): the states it is labelled in.
    states: FxHashMap<(u16, u32), Vec<u32>>,
}

impl OtherStates {
    /// The labels of `edge` of `region`.
    fn labels(&self, region: u16, edge: u32) -> Vec<u32> {
        let states = self.states.get(&(region, edge));
        states
            .into_iter()
            .flatten()
            .map(|state| self.slots[&(region, edge, *state)])
            .collect()
    }
}

impl<F: Fn(usize, u32) -> f64, B: Fn(usize, u32) -> f64> Search<'_, '_, F, B> {
    /// `state`: by container, all as [`RegionState::new`] left them (this
    /// leaves them so too).
    pub(super) fn run(&self, state: &mut [RegionState]) -> (Option<Path>, Counters) {
        let mut run = Run {
            q: self,
            labels: Vec::new(),
            b_labels: Vec::new(),
            state,
            touched: Default::default(),
            others: Default::default(),
            heap: BinaryHeap::new(),
            b_heap: BinaryHeap::new(),
            seq: 0,
            origin_approach: approach_costs(self.origins),
            destination_approach: approach_costs(self.destinations),
            destinations: self
                .destinations
                .iter()
                .zip(self.destination_ends)
                .map(|(destination, end)| Destination {
                    region: end.region,
                    edge: end.edge,
                    fraction: destination.fraction_along_edge.clamp(0.0, 1.0),
                })
                .collect(),
            counters: Counters::default(),
            walks: self.sides.iter().map(|_| OnceCell::new()).collect(),
            endpoint_nodes: self.endpoint_nodes(),
        };
        let path = run.execute();
        run.clear();
        (path, run.counters)
    }

    /// The marked nodes of every piece that holds a node of an origin or
    /// destination edge.
    fn endpoint_nodes(&self) -> FxHashSet<(u16, u32)> {
        let mut nodes = FxHashSet::default();
        for end in self.origin_ends.iter().chain(self.destination_ends) {
            let side = &self.sides[end.region];
            let Some(kinds) = side.g.piece_kinds.column(self.column) else {
                continue;
            };
            let edge = end.edge as usize;
            nodes.extend(
                piece_nodes(
                    &side.g,
                    kinds,
                    |edge| side.cost(edge).is_finite(),
                    [side.g.edge_source(edge), side.g.edge_target[edge]],
                )
                .into_iter()
                .map(|node| (end.region as u16, node)),
            );
        }
        nodes
    }
}

/// The marked nodes among `starts` and every marked node connected to them
/// through marked nodes over `usable` edges, either way: whole pieces.
pub(super) fn piece_nodes(
    g: &SearchGraph<'_>,
    kinds: ColumnPieceKinds<'_>,
    usable: impl Fn(u32) -> bool,
    starts: impl IntoIterator<Item = u32>,
) -> FxHashSet<u32> {
    let mut found = FxHashSet::default();
    let mut queue = starts.into_iter().collect::<Vec<_>>();
    while let Some(node) = queue.pop() {
        if kinds.kind(node) == PieceKind::Other || !found.insert(node) {
            continue;
        }
        let node = node as usize;
        queue.extend(
            (g.first_out[node]..g.first_out[node + 1])
                .filter(|edge| usable(*edge))
                .map(|edge| g.edge_target[edge as usize]),
        );
        queue.extend(
            g.in_edges(node)
                .filter(|(edge, _)| usable(*edge))
                .map(|(_, source)| source),
        );
    }
    found
}

/// One container's label slots by edge (labels in the root state), forward
/// and backward, kept between searches.
pub(super) struct RegionState {
    labels: [PagedSlots<u32>; 2],
    /// Whether a search wrote here since the flag was last taken.
    used: bool,
}

impl RegionState {
    pub(super) fn new(edge_count: usize) -> Self {
        Self {
            labels: [(); 2].map(|()| PagedSlots::new(edge_count, NO_LABEL)),
            used: false,
        }
    }

    /// Bytes held whatever the searches wrote: the page directories and the
    /// shared empty pages.
    pub(super) fn fixed_bytes(&self) -> usize {
        self.labels.iter().map(PagedSlots::fixed_bytes).sum()
    }

    /// Bytes of the pages searches wrote (and kept).
    pub(super) fn page_bytes(&self) -> usize {
        self.labels.iter().map(PagedSlots::page_bytes).sum()
    }

    /// Frees every page: the next search allocates the pages it writes
    /// again. Only between searches (every slot reads empty then).
    pub(super) fn release(&mut self) {
        self.labels.iter_mut().for_each(PagedSlots::release);
    }

    /// Whether a search wrote here since the last call.
    pub(super) fn take_used(&mut self) -> bool {
        std::mem::take(&mut self.used)
    }
}

impl<'s, F: Fn(usize, u32) -> f64, B: Fn(usize, u32) -> f64> Run<'s, '_, '_, F, B> {
    /// The label of `edge` of `region` in `state` (`side`: forward or
    /// backward), or `NO_LABEL`.
    #[inline]
    fn slot(&self, side: usize, region: u16, edge: u32, state: u32) -> u32 {
        if state == ROOT {
            self.state[usize::from(region)].labels[side].get(edge)
        } else {
            self.others[side]
                .slots
                .get(&(region, edge, state))
                .copied()
                .unwrap_or(NO_LABEL)
        }
    }

    #[inline]
    fn set_slot(&mut self, side: usize, region: u16, edge: u32, state: u32, label: u32) {
        if state == ROOT {
            let slot = self.state[usize::from(region)].labels[side].get_mut(edge);
            if *slot == NO_LABEL {
                self.touched[side].push((region, edge));
            }
            *slot = label;
        } else {
            let others = &mut self.others[side];
            if others.slots.insert((region, edge, state), label).is_none() {
                others.states.entry((region, edge)).or_default().push(state);
            }
        }
    }

    /// Leaves the containers' slots as they were found.
    fn clear(&mut self) {
        for (side, touched) in self.touched.iter_mut().enumerate() {
            for (region, edge) in touched.drain(..) {
                let state = &mut self.state[usize::from(region)];
                state.labels[side].clear(edge);
                state.used = true;
            }
        }
    }

    fn execute(&mut self) -> Option<Path> {
        let q = self.q;
        for (origin_index, (origin, end)) in q.origins.iter().zip(q.origin_ends).enumerate() {
            let side = &q.sides[end.region];
            let cost = side.cost(end.edge);
            if !cost.is_finite() {
                continue;
            }
            let remaining = (1.0 - origin.fraction_along_edge).clamp(0.0, 1.0);
            let start = cost * remaining + self.origin_approach[origin_index];
            let traversed = remaining > SEED_TRAVERSED_FRACTION_EPSILON;
            let state = if traversed {
                side.automata.forward_next(&side.g, ROOT, end.edge)
            } else {
                ROOT
            };
            self.push(
                end.region,
                end.edge,
                NO_LABEL,
                start,
                origin_index as u16,
                traversed,
                state,
            );
        }
        for index in 0..self.destinations.len() {
            let Destination {
                region,
                edge,
                fraction,
            } = self.destinations[index];
            let side = &q.sides[region];
            let cost = side.cost(edge);
            if !cost.is_finite() {
                continue;
            }
            // A one-edge chain never starts a whole forbidden sequence.
            let state = side
                .automata
                .backward_prepend(&side.g, ROOT, edge)
                .unwrap_or(ROOT);
            let owner = RegionEdge {
                region: region as u16,
                edge,
            };
            // Its bound would set the side's potentials up: any lower bound
            // will do.
            let cost = cost * fraction + self.destination_approach[index];
            self.queue_backward(
                BackwardLabel {
                    region: region as u16,
                    edge,
                    next: NO_LABEL,
                    cost,
                    destination: index as u16,
                    state,
                    path: Suffix::EMPTY.after(owner),
                    via: NO_LABEL,
                    back: false,
                },
                0.0,
            );
        }

        let mut best: Option<Meeting> = None;
        let mut choice = SideChoice::new(q.forward_alone);
        let (mut forward_settled, mut backward_settled) = (0usize, 0usize);
        // An exhausted side has joined every path through its labels.
        while let (Some(forward_top), Some(backward_top)) = (
            self.heap.peek().map(|entry| entry.priority),
            self.b_heap.peek().map(|entry| entry.priority),
        ) {
            let bound = best.as_ref().map_or(f64::INFINITY, |best| best.cost);
            // Either side's best key proves the path joined; ties are
            // searched too, so the tie-break sees them all.
            if forward_top.max(backward_top) > bound + tie_window(bound) {
                break;
            }
            let forward = if q.forward_alone > 0 {
                choice.forward(forward_settled, forward_top, backward_top)
            } else {
                self.heap.len() <= self.b_heap.len()
            };
            if forward {
                forward_settled += usize::from(self.settle_forward(&mut best));
            } else {
                backward_settled += usize::from(self.settle_backward(&mut best));
            }
        }
        self.counters.settled = forward_settled + backward_settled;
        best.map(|best| self.reconstruct(&best))
    }

    /// Settles the top forward label; false when a better one replaced it.
    fn settle_forward(&mut self, best: &mut Option<Meeting>) -> bool {
        let q = self.q;
        let entry = self.heap.pop().expect("peeked");
        let label = self.labels[entry.label as usize];
        if self.slot(FORWARD, label.region, label.edge, label.state) != entry.label {
            return false;
        }
        let region = usize::from(label.region);
        let side = &q.sides[region];
        let g = side.g;
        let node = g.edge_target[label.edge as usize];
        let last_traversed = label.traversed.then_some(label.edge);
        for next in g.first_out[node as usize]..g.first_out[node as usize + 1] {
            self.counters.visited += 1;
            let edge_cost = side.cost(next);
            if !edge_cost.is_finite() || side.restricted(label.state, last_traversed, next) {
                continue;
            }
            let backward = self.slot(BACKWARD, label.region, next, ROOT);
            if backward != NO_LABEL {
                self.try_meet(entry.label, backward, best);
            }
            if !self.others[BACKWARD].slots.is_empty() {
                for backward in self.others[BACKWARD].labels(label.region, next) {
                    self.try_meet(entry.label, backward, best);
                }
            }
            let turn = g.turn_cost(label.edge, next);
            if !turn.is_finite() {
                continue;
            }
            let cost = label.cost + edge_cost + turn;
            let state = side.automata.forward_next(&g, label.state, next);
            if let Some(kind) = self.walk_kind(region, g.edge_target[next as usize])
                && self.walk_forward(region, entry.label, next, cost, state, kind)
            {
                continue;
            }
            self.push(region, next, entry.label, cost, label.origin, true, state);
        }
        true
    }

    /// Settles the top backward label; false when a better one replaced it.
    fn settle_backward(&mut self, best: &mut Option<Meeting>) -> bool {
        let q = self.q;
        let entry = self.b_heap.pop().expect("peeked");
        let label = self.b_labels[entry.label as usize];
        if self.slot(BACKWARD, label.region, label.edge, label.state) != entry.label {
            return false;
        }
        let region = usize::from(label.region);
        let side = &q.sides[region];
        let g = side.g;
        let node = g.edge_source(label.edge as usize);
        for (previous, source) in g.in_edges(node as usize) {
            self.counters.visited += 1;
            let edge_cost = side.cost(previous);
            if !edge_cost.is_finite() {
                continue;
            }
            // Joins carry their own restriction checks.
            let forward = self.slot(FORWARD, label.region, previous, ROOT);
            if forward != NO_LABEL {
                self.try_meet(forward, entry.label, best);
            }
            if !self.others[FORWARD].slots.is_empty() {
                for forward in self.others[FORWARD].labels(label.region, previous) {
                    self.try_meet(forward, entry.label, best);
                }
            }
            if g.simple_restricted(previous, label.edge, side.profile_bit) {
                continue;
            }
            let Some(state) = side.automata.backward_prepend(&g, label.state, previous) else {
                continue;
            };
            let turn = g.turn_cost(previous, label.edge);
            if !turn.is_finite() {
                continue;
            }
            let cost = label.cost + edge_cost + turn;
            if let Some(kind) = self.walk_kind(region, source)
                && self.walk_backward(region, entry.label, previous, cost, state, kind)
            {
                continue;
            }
            self.push_backward(region, previous, entry.label, cost, state);
        }
        true
    }

    /// Joins forward label `forward`, which ends at the source of the
    /// backward label's edge, with backward label `backward`.
    fn try_meet(&mut self, forward: u32, backward: u32, best: &mut Option<Meeting>) {
        let f = self.labels[forward as usize];
        let b = self.b_labels[backward as usize];
        debug_assert_eq!(f.region, b.region);
        let side = &self.q.sides[usize::from(f.region)];
        // An untraversed origin seed imposes no restriction, and finishing
        // straight onto a destination edge from it costs no turn.
        let turn = if !f.traversed && b.next == NO_LABEL {
            0.0
        } else {
            side.g.turn_cost(f.edge, b.edge)
        };
        if !turn.is_finite() {
            return;
        }
        let cost = f.cost + turn + b.cost;
        if best
            .as_ref()
            .is_some_and(|best| cost > best.cost + tie_window(best.cost))
            || side.restricted(f.state, f.traversed.then_some(f.edge), b.edge)
        {
            return;
        }
        let path = b.path.joined(f.path);
        let tied = best
            .as_ref()
            .filter(|best| cost >= best.cost - tie_window(best.cost));
        // A tie loses on edge count before any walk, and the best path met
        // again at another of its edges changes nothing. Where the two sides
        // overlap along a long route, that is nearly every meeting.
        if tied.is_some_and(|best| path.len > best.path.len || path == best.path) {
            return;
        }
        let edges = self.joined_edges(forward, backward);
        debug_assert_eq!(edges.len(), path.len as usize);
        if let Some(tied) = tied
            && self.path_key(&edges)
                >= self.path_key(&self.joined_edges(tied.forward, tied.backward))
        {
            return;
        }
        if self.finish_repeats(&edges, &f, b.destination) || self.violates_complex(&edges) {
            return;
        }
        *best = Some(Meeting {
            forward,
            backward,
            cost,
            path,
        });
    }

    /// Whether the joined path passes its destination edge before it ends
    /// there. The origin seed's piece of that edge counts only where the two
    /// overlap.
    fn finish_repeats(&self, edges: &[RegionEdge], forward: &Label, destination: u16) -> bool {
        let Some((end, before)) = edges.split_last() else {
            return false;
        };
        before.iter().enumerate().any(|(index, edge)| {
            edge == end
                && (index > 0
                    || !self.seed(forward).traversed
                    || self.q.origins[usize::from(forward.origin)]
                        .fraction_along_edge
                        .clamp(0.0, 1.0)
                        <= self.destinations[usize::from(destination)].fraction)
        })
    }

    /// The seed of `label`'s path.
    fn seed(&self, label: &Label) -> Label {
        let mut seed = *label;
        while seed.pred != NO_LABEL {
            seed = self.labels[seed.pred as usize];
        }
        seed
    }

    /// Whether the joined path breaks a complex restriction: for each edge
    /// that ends one, in the container that owns its source, whether the
    /// edges before it there end with the restriction's prefix.
    fn violates_complex(&self, edges: &[RegionEdge]) -> bool {
        (1..edges.len()).any(|index| {
            let RegionEdge { region, edge } = edges[index];
            let side = &self.q.sides[usize::from(region)];
            let g = side.g;
            if g.edge_flags[edge as usize] & EDGE_FLAG_COMPLEX_RESTRICTION_TO == 0 {
                return false;
            }
            let start = g.complex_to.partition_point(|to| *to < edge);
            (start..g.complex_to.len())
                .take_while(|row| g.complex_to[*row] == edge)
                .filter(|row| g.complex_mask.get(*row) & side.profile_bit != 0)
                .any(|row| {
                    let prefix = &g.complex_prefix_pool[g.complex_prefix_start[row] as usize
                        ..g.complex_prefix_start[row + 1] as usize];
                    prefix.len() <= index
                        && prefix
                            .iter()
                            .zip(&edges[index - prefix.len()..index])
                            .all(|(want, got)| self.map(*got, usize::from(region)) == Some(*want))
                })
        })
    }

    /// `edge` in container `into`.
    fn map(&self, edge: RegionEdge, into: usize) -> Option<u32> {
        if usize::from(edge.region) == into {
            Some(edge.edge)
        } else {
            self.q
                .bundle
                .same_edge(usize::from(edge.region), edge.edge, into)
        }
    }

    /// Pushes a label for `edge` of `region` (whose source `region` owns),
    /// in `state` after it, in the neighbour when the edge leads to a stub.
    #[allow(clippy::too_many_arguments)]
    fn push(
        &mut self,
        region: usize,
        edge: u32,
        pred: u32,
        cost: f64,
        origin: u16,
        traversed: bool,
        state: u32,
    ) {
        let q = self.q;
        let owner = RegionEdge {
            region: region as u16,
            edge,
        };
        let g = q.sides[region].g;
        let (region, edge, state) = if !g.is_stub(g.edge_target[edge as usize]) {
            (region, edge, state)
        } else {
            let Some((into, copy)) = q.bundle.cross(region, edge) else {
                self.counters.unmatched += 1;
                return;
            };
            self.counters.crossings += 1;
            let state = if state == ROOT {
                ROOT
            } else {
                self.replay_forward(pred, into, copy)
            };
            (into, copy, state)
        };
        let before = match pred {
            NO_LABEL => PathHash::default(),
            pred => self.labels[pred as usize].path,
        };
        self.push_label(Label {
            region: region as u16,
            edge,
            owner,
            pred,
            cost,
            origin,
            traversed,
            state,
            path: if traversed {
                before.then(owner)
            } else {
                before
            },
            via: NO_LABEL,
            back: false,
        });
    }

    /// Queues `label` unless its edge holds a label in its state at most as
    /// dear, or reaches no target.
    fn push_label(&mut self, label: Label) {
        let (region, edge, state, cost) = (label.region, label.edge, label.state, label.cost);
        let slot = self.slot(FORWARD, region, edge, state);
        if slot != NO_LABEL && self.labels[slot as usize].cost <= cost {
            return;
        }
        let at = usize::from(region);
        let target = self.q.sides[at].g.edge_target[edge as usize];
        let potential = (self.q.forward)(at, target);
        if potential.is_infinite() {
            return;
        }
        let index = self.labels.len() as u32;
        self.labels.push(label);
        self.set_slot(FORWARD, region, edge, state, index);
        self.seq = self.seq.wrapping_add(1);
        self.heap.push(Entry {
            priority: cost + potential,
            seq: self.seq,
            label: index,
        });
    }

    /// Pushes a backward label for `edge` of `region` (whose target `region`
    /// owns) before label `next`, in the neighbour when the edge comes from
    /// a stub.
    fn push_backward(&mut self, region: usize, edge: u32, next: u32, cost: f64, state: u32) {
        let q = self.q;
        let g = q.sides[region].g;
        let (region, edge, state) = if !g.is_stub(g.edge_source(edge as usize)) {
            (region, edge, state)
        } else {
            let Some((from, copy)) = q.bundle.cross_back(region, edge) else {
                self.counters.unmatched += 1;
                return;
            };
            self.counters.crossings += 1;
            let state = if state == ROOT {
                ROOT
            } else {
                match self.replay_backward(next, from, copy) {
                    Some(state) => state,
                    None => return,
                }
            };
            (from, copy, state)
        };
        let owner = RegionEdge {
            region: region as u16,
            edge,
        };
        let after = self.b_labels[next as usize];
        // A path finishes on its destination edge only once.
        let destination = &self.destinations[usize::from(after.destination)];
        if (destination.region, destination.edge) == (region, edge) {
            return;
        }
        self.push_backward_label(BackwardLabel {
            region: owner.region,
            edge,
            next,
            cost,
            destination: after.destination,
            state,
            path: after.path.after(owner),
            via: NO_LABEL,
            back: false,
        });
    }

    /// [`Self::push_label`] for the backward side.
    fn push_backward_label(&mut self, label: BackwardLabel) {
        let slot = self.slot(BACKWARD, label.region, label.edge, label.state);
        if slot != NO_LABEL && self.b_labels[slot as usize].cost <= label.cost {
            return;
        }
        let at = usize::from(label.region);
        let source = self.q.sides[at].g.edge_source(label.edge as usize);
        let potential = (self.q.backward)(at, source);
        if potential.is_finite() {
            self.queue_backward(label, potential);
        }
    }

    fn queue_backward(&mut self, label: BackwardLabel, potential: f64) {
        let slot = self.slot(BACKWARD, label.region, label.edge, label.state);
        if slot != NO_LABEL && self.b_labels[slot as usize].cost <= label.cost {
            return;
        }
        let index = self.b_labels.len() as u32;
        self.b_labels.push(label);
        self.set_slot(BACKWARD, label.region, label.edge, label.state, index);
        self.seq = self.seq.wrapping_add(1);
        self.b_heap.push(Entry {
            priority: label.cost + potential,
            seq: self.seq,
            label: index,
        });
    }

    /// The kind of `node` of `region` when a walk may enter it: a chain or
    /// tree node of a piece that lies in the container's own nodes whole
    /// and holds no endpoint. A stub is never one.
    #[inline]
    fn walk_kind(&self, region: usize, node: u32) -> Option<PieceKind> {
        let q = self.q;
        let walk = self.walks[region]
            .get_or_init(|| {
                Some(Walk {
                    kinds: q.sides[region].g.piece_kinds.column(q.column)?,
                    border: q.bundle.border_pieces(region, q.column),
                })
            })
            .as_ref()?;
        match walk.kinds.kind(node) {
            PieceKind::Other => None,
            kind => (!walk.border.contains(&node)
                && !self.endpoint_nodes.contains(&(region as u16, node)))
            .then_some(kind),
        }
    }

    #[inline]
    fn is_kind(&self, region: usize, node: u32, kind: PieceKind) -> bool {
        self.walks[region]
            .get()
            .and_then(Option::as_ref)
            .is_some_and(|walk| walk.kinds.kind(node) == kind)
    }

    /// The edge a walk in `region` takes after `edge`.
    fn continuation(&self, region: usize, edge: u32) -> Option<u32> {
        let side = &self.q.sides[region];
        chain_continuation(
            &side.g,
            edge,
            |node| self.is_kind(region, node, PieceKind::Tree),
            |edge| side.cost(edge).is_finite(),
        )
    }

    /// [`Self::continuation`] backwards: the edge a walk took before `edge`.
    fn predecessor(&self, region: usize, edge: u32) -> Option<u32> {
        let side = &self.q.sides[region];
        chain_predecessor(
            &side.g,
            edge,
            |node| self.is_kind(region, node, PieceKind::Tree),
            |edge| side.cost(edge).is_finite(),
        )
    }

    /// The package search's walk (`search::Run::walk_forward`): relaxes
    /// `first`, `cost` at its end and in `state` there, into a piece whose
    /// node `first` enters is of `kind`, queueing the U-turn at its end and,
    /// along a chain, the edge that leaves it. False, with nothing queued,
    /// when turning back there costs more than a U-turn: the per-edge
    /// search relaxes `first` then.
    fn walk_forward(
        &mut self,
        region: usize,
        pred: u32,
        first: u32,
        cost: f64,
        state: u32,
        kind: PieceKind,
    ) -> bool {
        let side = &self.q.sides[region];
        let g = side.g;
        let back = opposing_edge(&g, first, |edge| side.cost(edge).is_finite())
            .map(|back| (back, g.turn_cost(first, back)));
        if back.is_some_and(|(_, turn)| turn.is_nan() || turn > U_TURN_COST) {
            return false;
        }
        let before = self.labels[pred as usize];
        let at = |edge: u32| RegionEdge {
            region: region as u16,
            edge,
        };
        let label =
            |edge: u32, cost: f64, state: u32, path: PathHash, via: u32, back: bool| Label {
                region: region as u16,
                edge,
                owner: at(edge),
                pred,
                cost,
                origin: before.origin,
                traversed: true,
                state,
                path,
                via,
                back,
            };
        let path = before.path.then(at(first));
        if let Some((back, turn)) = back {
            self.counters.visited += 1;
            let state = side.automata.forward_next(&g, state, back);
            self.push_label(label(
                back,
                cost + side.cost(back) + turn,
                state,
                path.then(at(back)),
                first,
                true,
            ));
        }
        if kind != PieceKind::Chain {
            return true;
        }
        let (mut edge, mut cost, mut state, mut path) = (first, cost, state, path);
        loop {
            let at_end = !self.is_kind(region, g.edge_target[edge as usize], PieceKind::Chain);
            if !at_end {
                // A dead end: the way back is the U-turn above.
                let Some(next) = self.continuation(region, edge) else {
                    return true;
                };
                let turn = g.turn_cost(edge, next);
                if turn <= U_TURN_COST {
                    cost = cost + side.cost(next) + turn;
                    state = side.automata.forward_next(&g, state, next);
                    path = path.then(at(next));
                    edge = next;
                    continue;
                }
            }
            // The edge before a junction or a dear turn.
            let via = if edge == first { NO_LABEL } else { first };
            self.push_label(label(edge, cost, state, path, via, false));
            return true;
        }
    }

    /// [`Self::walk_forward`] for the backward side: relaxes `last` (whose
    /// source is of `kind`) before label `next`, `cost` from entering `last`
    /// and in `state` there.
    fn walk_backward(
        &mut self,
        region: usize,
        next: u32,
        last: u32,
        cost: f64,
        state: u32,
        kind: PieceKind,
    ) -> bool {
        let side = &self.q.sides[region];
        let g = side.g;
        let back = opposing_edge(&g, last, |edge| side.cost(edge).is_finite())
            .map(|back| (back, g.turn_cost(back, last)));
        if back.is_some_and(|(_, turn)| turn.is_nan() || turn > U_TURN_COST) {
            return false;
        }
        let after = self.b_labels[next as usize];
        let at = |edge: u32| RegionEdge {
            region: region as u16,
            edge,
        };
        let label =
            |edge: u32, cost: f64, state: u32, path: Suffix, via: u32, back: bool| BackwardLabel {
                region: region as u16,
                edge,
                next,
                cost,
                destination: after.destination,
                state,
                path,
                via,
                back,
            };
        let path = after.path.after(at(last));
        if let Some((back, turn)) = back {
            self.counters.visited += 1;
            if let Some(state) = side.automata.backward_prepend(&g, state, back) {
                self.push_backward_label(label(
                    back,
                    cost + side.cost(back) + turn,
                    state,
                    path.after(at(back)),
                    last,
                    true,
                ));
            }
        }
        if kind != PieceKind::Chain {
            return true;
        }
        let (mut edge, mut cost, mut state, mut path) = (last, cost, state, path);
        loop {
            let at_end = !self.is_kind(region, g.edge_source(edge as usize), PieceKind::Chain);
            if !at_end {
                let Some(previous) = self.predecessor(region, edge) else {
                    return true;
                };
                let turn = g.turn_cost(previous, edge);
                if turn <= U_TURN_COST {
                    let Some(before) = side.automata.backward_prepend(&g, state, previous) else {
                        // No marked node is a restriction's via node.
                        return true;
                    };
                    cost = cost + side.cost(previous) + turn;
                    state = before;
                    path = path.after(at(previous));
                    edge = previous;
                    continue;
                }
            }
            let via = if edge == last { NO_LABEL } else { last };
            self.push_backward_label(label(edge, cost, state, path, via, false));
            return true;
        }
    }

    /// Pushes the edges `label` covers, last first: its own, and those it
    /// walked before it (all in its container).
    fn push_edges_reversed(&self, label: &Label, out: &mut Vec<RegionEdge>) {
        if label.via == NO_LABEL {
            out.push(label.owner);
            return;
        }
        let at = |edge| RegionEdge {
            region: label.region,
            edge,
        };
        if label.back {
            out.extend([at(label.edge), at(label.via)]);
            return;
        }
        let start = out.len();
        let mut edge = label.via;
        out.push(at(edge));
        while edge != label.edge {
            edge = self
                .continuation(usize::from(label.region), edge)
                .expect("a walk follows its piece's chain to its last edge");
            out.push(at(edge));
        }
        out[start..].reverse();
    }

    /// Pushes the edges backward `label` covers, in path order: its own, and
    /// those it walked after it.
    fn push_backward_edges(&self, label: &BackwardLabel, out: &mut Vec<RegionEdge>) {
        let at = |edge| RegionEdge {
            region: label.region,
            edge,
        };
        out.push(at(label.edge));
        if label.via == NO_LABEL {
            return;
        }
        if label.back {
            out.push(at(label.via));
            return;
        }
        let mut edge = label.edge;
        while edge != label.via {
            edge = self
                .continuation(usize::from(label.region), edge)
                .expect("a walk follows its piece's chain to its last edge");
            out.push(at(edge));
        }
    }

    /// The forward restriction state in `into` after crossing an edge
    /// (`copy` there) behind label `pred`: the edges since the path's state
    /// was last the root, replayed on `into`'s copies.
    fn replay_forward(&mut self, pred: u32, into: usize, copy: u32) -> u32 {
        self.counters.replayed += 1;
        let mut trail = Vec::new();
        let mut current = pred;
        while current != NO_LABEL {
            let label = self.labels[current as usize];
            if label.state == ROOT {
                break;
            }
            if label.traversed {
                self.push_edges_reversed(&label, &mut trail);
            }
            current = label.pred;
        }
        let side = &self.q.sides[into];
        let mut state = ROOT;
        for edge in trail.into_iter().rev() {
            let Some(mapped) = self.map(edge, into) else {
                self.counters.unresolved_replays += 1;
                return ROOT;
            };
            state = side.automata.forward_next(&side.g, state, mapped);
        }
        side.automata.forward_next(&side.g, state, copy)
    }

    /// The backward restriction state in `from` after prepending an edge
    /// (`copy` there) to label `next`'s chain: the chain's edges until its
    /// state was last the root, prepended again on `from`'s copies; `None`
    /// when the longer chain starts a forbidden sequence.
    fn replay_backward(&mut self, next: u32, from: usize, copy: u32) -> Option<u32> {
        self.counters.replayed += 1;
        let mut trail = Vec::new();
        let mut current = next;
        while current != NO_LABEL {
            let label = self.b_labels[current as usize];
            if label.state == ROOT {
                break;
            }
            self.push_backward_edges(&label, &mut trail);
            current = label.next;
        }
        let side = &self.q.sides[from];
        let mut state = ROOT;
        for edge in trail.into_iter().rev() {
            let Some(mapped) = self.map(edge, from) else {
                self.counters.unresolved_replays += 1;
                return Some(ROOT);
            };
            state = side.automata.backward_prepend(&side.g, state, mapped)?;
        }
        side.automata.backward_prepend(&side.g, state, copy)
    }

    /// The traversed edges of the path joining two labels, each in the
    /// container that owns its source.
    fn joined_edges(&self, forward: u32, backward: u32) -> Vec<RegionEdge> {
        let mut edges = Vec::new();
        let mut current = forward;
        while current != NO_LABEL {
            let label = self.labels[current as usize];
            if label.traversed {
                self.push_edges_reversed(&label, &mut edges);
            }
            current = label.pred;
        }
        edges.reverse();
        let mut chain = backward;
        while chain != NO_LABEL {
            let label = self.b_labels[chain as usize];
            self.push_backward_edges(&label, &mut edges);
            chain = label.next;
        }
        edges
    }

    /// The tie-break key: (edge count, (container, edge id) of each edge).
    fn path_key(&self, edges: &[RegionEdge]) -> (usize, Vec<(u16, u64)>) {
        let id = |edge: &RegionEdge| {
            let side = &self.q.sides[usize::from(edge.region)];
            (edge.region, side.g.edge_id(edge.edge as usize))
        };
        (edges.len(), edges.iter().map(id).collect())
    }

    /// Distance and duration are summed from the origin, in the package
    /// search's order.
    fn reconstruct(&self, meeting: &Meeting) -> Path {
        let sides = self.q.sides;
        let forward = self.labels[meeting.forward as usize];
        let seed = self.seed(&forward);
        let origin_index = usize::from(seed.origin);
        let destination_index = usize::from(self.b_labels[meeting.backward as usize].destination);
        let remaining = (1.0 - self.q.origins[origin_index].fraction_along_edge).clamp(0.0, 1.0);
        let fraction = self.destinations[destination_index].fraction;
        let edges = self.joined_edges(meeting.forward, meeting.backward);
        // Every edge before the destination's, the seed's first (traversed or
        // not).
        let mut all = edges.clone();
        if !seed.traversed {
            all.insert(0, seed.owner);
        }
        let end = all.pop().expect("a destination edge");
        // The delay at the junction before `next`, in the container that
        // owns it, which holds both edges.
        let delay = |previous: RegionEdge, next: RegionEdge| {
            let side = &sides[usize::from(next.region)];
            let previous = if previous.region == next.region {
                previous.edge
            } else {
                self.q
                    .bundle
                    .cross(usize::from(previous.region), previous.edge)
                    .expect("a path crosses over portal edges")
                    .1
            };
            side.g.junction_delay(&side.column, previous, next.edge)
        };
        let length = |edge: RegionEdge| {
            f64::from(sides[usize::from(edge.region)].g.edge_length[edge.edge as usize])
        };
        let duration = |edge: RegionEdge| {
            f64::from(sides[usize::from(edge.region)].column.duration(edge.edge))
        };
        let mut distance_m = length(all[0]) * remaining;
        let mut duration_s = duration(all[0]) * remaining;
        for pair in all.windows(2) {
            distance_m += length(pair[1]);
            duration_s = duration_s + delay(pair[0], pair[1]) + duration(pair[1]);
        }
        let junction_s = if seed.traversed || all.len() > 1 {
            delay(all[all.len() - 1], end)
        } else {
            0.0
        };
        distance_m += length(end) * fraction;
        duration_s = duration_s + junction_s + duration(end) * fraction;
        Path {
            edges,
            origin_index,
            destination_index,
            cost: meeting.cost
                - self.origin_approach[origin_index]
                - self.destination_approach[destination_index],
            distance_m,
            duration_s,
        }
    }
}
