//! The two-directional A* across a bundle's containers: the package
//! search's bidirectional semantics (forward labels on edges, cost to the
//! end of the edge; backward labels on edges, cost from entering the edge to
//! the destination; paths joined at transitions; average potentials, Ikeda
//! et al.) with a container in each label (see module `bundle`).
//!
//! A forward label lives in the container that owns its edge's target, as
//! in module `bundle_search`; a backward label in the container that owns
//! its edge's source, the node it expands from. Each side crosses into a
//! neighbour on the neighbour's copy of a portal edge and replays its
//! restriction state there. A join happens at a node, in the container that
//! owns it, which holds both edges. Complex restrictions that span the join
//! are checked on the whole joined path, each in the container that owns
//! the restriction's last edge's source.

use std::cmp::Ordering;
use std::collections::BinaryHeap;

use rustc_hash::{FxHashMap, FxHashSet};

use super::RegionEdge;
use super::bundle::Bundle;
use super::bundle_search::{Endpoint, Path, Side};
use crate::package::EDGE_FLAG_COMPLEX_RESTRICTION_TO;
use crate::package::paged::PagedSlots;
use crate::package::restrictions::ROOT;
use crate::package::search::{approach_costs, tie_window};
use crate::types::CorrelatedLocation;

const NO_LABEL: u32 = u32::MAX;
/// As the package search: a seed this close to its edge's end traverses
/// nothing.
const SEED_TRAVERSED_FRACTION_EPSILON: f64 = 1e-9;

#[derive(Clone, Copy)]
struct Forward {
    /// The container that owns the edge's target, and the edge there.
    region: u16,
    edge: u32,
    /// The edge in the container that owns its source.
    owner: RegionEdge,
    pred: u32,
    cost: f64,
    origin: u16,
    traversed: bool,
    /// In `region`'s forward automaton.
    state: u32,
    path_len: u32,
}

#[derive(Clone, Copy)]
struct Backward {
    /// The container that owns the edge's source, and the edge there.
    region: u16,
    edge: u32,
    /// The edge in the container that owns its target (where the turn onto
    /// the successor's edge is taken).
    at_target: RegionEdge,
    /// Successor label (towards the destination); `NO_LABEL` for a seed.
    next: u32,
    cost: f64,
    destination: u16,
    /// In `region`'s backward automaton.
    state: u32,
    path_len: u32,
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

struct Meeting {
    forward: u32,
    backward: u32,
    cost: f64,
    /// The joined path's traversed edges, each in its owner.
    edges: Vec<RegionEdge>,
    /// Forward labels known to end a prefix of `edges`, and backward labels
    /// known to start a suffix of it, so that no label is compared twice.
    prefixes: FxHashSet<u32>,
    suffixes: FxHashSet<u32>,
}

/// What the search did.
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct Counters {
    pub(super) settled: usize,
    pub(super) settled_forward: usize,
    pub(super) visited: usize,
    pub(super) crossings: usize,
    pub(super) replayed: usize,
    pub(super) unresolved_replays: usize,
    pub(super) unmatched: usize,
}

/// A two-directional query across the bundle. `forward(container, node)`
/// bounds the cost from a node to the destinations, `backward(container,
/// node)` the cost from the origins to it (infinite: none reachable); both
/// consistent, in request costs.
pub(super) struct Search<'a, 'g, F, B> {
    pub(super) bundle: &'a Bundle,
    pub(super) sides: &'a [Side<'g>],
    pub(super) origins: &'a [CorrelatedLocation],
    pub(super) destinations: &'a [CorrelatedLocation],
    pub(super) origin_ends: &'a [Endpoint],
    pub(super) destination_ends: &'a [Endpoint],
    pub(super) forward: F,
    pub(super) backward: B,
}

struct Run<'s, 'a, 'g, F, B> {
    q: &'s Search<'a, 'g, F, B>,
    labels: Vec<Forward>,
    /// Forward labels in states other than the root, by (container, edge,
    /// state); root-state ones are in `state`'s slots.
    slots: FxHashMap<(u16, u32, u32), u32>,
    state: &'s mut [RegionState],
    /// Ids written in `state`, to clear after the search: (container, edge)
    /// forward and backward, (container, node) bounds.
    touched: [Vec<(u16, u32)>; 3],
    /// Per (container, edge): the states other than the root forward labels
    /// hold there (rare).
    states: FxHashMap<(u16, u32), Vec<u32>>,
    heap: BinaryHeap<Entry>,
    b_labels: Vec<Backward>,
    /// Backward labels in states other than the root.
    b_slots: FxHashMap<(u16, u32, u32), u32>,
    b_states: FxHashMap<(u16, u32), Vec<u32>>,
    b_heap: BinaryHeap<Entry>,
    seq: u32,
    origin_approach: Vec<f64>,
    destination_approach: Vec<f64>,
    destinations: Vec<Destination>,
    counters: Counters,
}

impl<F: Fn(usize, u32) -> f64, B: Fn(usize, u32) -> f64> Search<'_, '_, F, B> {
    /// Runs the search with `state` (one per container, pooled: left as
    /// found).
    pub(super) fn run(&self, state: &mut [RegionState]) -> (Option<Path>, Counters) {
        let destinations = self
            .destinations
            .iter()
            .zip(self.destination_ends)
            .map(|(destination, end)| Destination {
                region: end.region,
                edge: end.edge,
                fraction: destination.fraction_along_edge.clamp(0.0, 1.0),
            })
            .collect();
        let mut run = Run {
            q: self,
            labels: Vec::new(),
            slots: FxHashMap::default(),
            state,
            touched: Default::default(),
            states: FxHashMap::default(),
            heap: BinaryHeap::new(),
            b_labels: Vec::new(),
            b_slots: FxHashMap::default(),
            b_states: FxHashMap::default(),
            b_heap: BinaryHeap::new(),
            seq: 0,
            origin_approach: approach_costs(self.origins),
            destination_approach: approach_costs(self.destinations),
            destinations,
            counters: Counters::default(),
        };
        let path = run.execute();
        let counters = run.counters;
        run.clear();
        (path, counters)
    }
}

/// One container's dense search state, kept between searches: root-state
/// label slots by edge, forward and backward, and bounds by node.
pub(super) struct RegionState {
    forward: PagedSlots<u32>,
    backward: PagedSlots<u32>,
    bounds: PagedSlots<[f64; 2]>,
    /// Whether a search wrote here since the flag was last taken.
    used: bool,
}

impl RegionState {
    pub(super) fn new(edge_count: usize, node_count: usize) -> Self {
        Self {
            forward: PagedSlots::new(edge_count, NO_LABEL),
            backward: PagedSlots::new(edge_count, NO_LABEL),
            bounds: PagedSlots::new(node_count, [f64::NAN; 2]),
            used: false,
        }
    }

    /// Bytes held whatever the searches wrote: the page directories and
    /// the shared empty pages.
    pub(super) fn fixed_bytes(&self) -> usize {
        self.forward.fixed_bytes() + self.backward.fixed_bytes() + self.bounds.fixed_bytes()
    }

    /// Bytes of the pages searches wrote (and kept).
    pub(super) fn page_bytes(&self) -> usize {
        self.forward.page_bytes() + self.backward.page_bytes() + self.bounds.page_bytes()
    }

    /// Frees every page: the next search allocates the pages it writes
    /// again. Only between searches (every slot reads empty then).
    pub(super) fn release(&mut self) {
        self.forward.release();
        self.backward.release();
        self.bounds.release();
    }

    /// Whether a search wrote here since the last call.
    pub(super) fn take_used(&mut self) -> bool {
        std::mem::take(&mut self.used)
    }
}

impl<F: Fn(usize, u32) -> f64, B: Fn(usize, u32) -> f64> Run<'_, '_, '_, F, B> {
    /// The label of `edge` of `region` in `state` (forward or `backward`),
    /// or `NO_LABEL`.
    #[inline]
    fn slot(&self, backward: bool, region: u16, edge: u32, state: u32) -> u32 {
        if state == ROOT {
            let slots = &self.state[usize::from(region)];
            if backward {
                slots.backward.get(edge)
            } else {
                slots.forward.get(edge)
            }
        } else {
            let map = if backward { &self.b_slots } else { &self.slots };
            map.get(&(region, edge, state)).copied().unwrap_or(NO_LABEL)
        }
    }

    /// Sets the label of `edge` of `region` in `state`; whether it held none.
    fn set_slot(&mut self, backward: bool, region: u16, edge: u32, state: u32, label: u32) -> bool {
        if state == ROOT {
            let slots = &mut self.state[usize::from(region)];
            let slot = if backward {
                slots.backward.get_mut(edge)
            } else {
                slots.forward.get_mut(edge)
            };
            let empty = *slot == NO_LABEL;
            *slot = label;
            if empty {
                self.touched[usize::from(backward)].push((region, edge));
            }
            empty
        } else {
            let map = if backward {
                &mut self.b_slots
            } else {
                &mut self.slots
            };
            map.insert((region, edge, state), label).is_none()
        }
    }

    /// Leaves the dense state as it was found.
    fn clear(&mut self) {
        for (region, edge) in self.touched[0].drain(..) {
            let state = &mut self.state[usize::from(region)];
            state.forward.clear(edge);
            state.used = true;
        }
        for (region, edge) in self.touched[1].drain(..) {
            let state = &mut self.state[usize::from(region)];
            state.backward.clear(edge);
            state.used = true;
        }
        for (region, node) in self.touched[2].drain(..) {
            let state = &mut self.state[usize::from(region)];
            state.bounds.clear(node);
            state.used = true;
        }
    }

    /// Average potentials: `p_f = (h_f - h_b) / 2`, `p_b = -p_f`; an
    /// infinite own-side bound proves the node useless, the other side's is
    /// then clamped to 0.
    fn bounds(&mut self, region: usize, node: u32) -> (f64, f64) {
        let cached = self.state[region].bounds.get(node);
        if !cached[0].is_nan() {
            return (cached[0], cached[1]);
        }
        let value = [
            (self.q.forward)(region, node),
            (self.q.backward)(region, node),
        ];
        self.state[region].bounds.set(node, value);
        self.touched[2].push((region as u16, node));
        (value[0], value[1])
    }

    fn forward_potential(&mut self, region: usize, node: u32) -> f64 {
        let (to_target, from_source) = self.bounds(region, node);
        if to_target.is_infinite() {
            return f64::INFINITY;
        }
        let from_source = if from_source.is_finite() {
            from_source
        } else {
            0.0
        };
        (to_target - from_source) * 0.5
    }

    fn backward_potential(&mut self, region: usize, node: u32) -> f64 {
        let (to_target, from_source) = self.bounds(region, node);
        if from_source.is_infinite() {
            return f64::INFINITY;
        }
        let to_target = if to_target.is_finite() {
            to_target
        } else {
            0.0
        };
        (from_source - to_target) * 0.5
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
            let (region, edge) = (
                self.destinations[index].region,
                self.destinations[index].edge,
            );
            let side = &q.sides[region];
            let cost = side.cost(edge);
            if !cost.is_finite() {
                continue;
            }
            let start = cost * self.destinations[index].fraction + self.destination_approach[index];
            // A one-edge chain never starts a whole forbidden sequence.
            let state = side
                .automata
                .backward_prepend(&side.g, ROOT, edge)
                .unwrap_or(ROOT);
            self.push_backward(region, edge, NO_LABEL, start, index as u16, state, None);
        }

        let mut best: Option<Meeting> = None;
        // An exhausted side has reached everything it can: no better
        // meeting remains.
        while let (Some(forward_top), Some(backward_top)) = (
            self.heap.peek().map(|entry| entry.priority),
            self.b_heap.peek().map(|entry| entry.priority),
        ) {
            let bound = best.as_ref().map_or(f64::INFINITY, |best| best.cost);
            // Ties are searched too, so the tie-break sees them all.
            if forward_top + backward_top > bound + tie_window(bound) {
                break;
            }
            if self.heap.len() <= self.b_heap.len() {
                self.settle_forward(&mut best);
            } else {
                self.settle_backward(&mut best);
            }
        }
        best.map(|best| self.reconstruct(&best))
    }

    fn settle_forward(&mut self, best: &mut Option<Meeting>) {
        let q = self.q;
        let entry = self.heap.pop().expect("peeked");
        let label = self.labels[entry.label as usize];
        if self.slot(false, label.region, label.edge, label.state) != entry.label {
            return;
        }
        self.counters.settled += 1;
        self.counters.settled_forward += 1;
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
            let backward = self.slot(true, label.region, next, ROOT);
            if backward != NO_LABEL {
                self.try_meet(entry.label, backward, best);
            }
            if let Some(states) = self.b_states.get(&(label.region, next)) {
                let backwards = states
                    .iter()
                    .filter_map(|state| self.b_slots.get(&(label.region, next, *state)).copied())
                    .collect::<Vec<_>>();
                for backward in backwards {
                    self.try_meet(entry.label, backward, best);
                }
            }
            let turn = g.turn_cost(label.edge, next);
            if !turn.is_finite() {
                continue;
            }
            let cost = label.cost + edge_cost + turn;
            let state = side.automata.forward_next(&g, label.state, next);
            self.push(region, next, entry.label, cost, label.origin, true, state);
        }
    }

    fn settle_backward(&mut self, best: &mut Option<Meeting>) {
        let q = self.q;
        let entry = self.b_heap.pop().expect("peeked");
        let label = self.b_labels[entry.label as usize];
        if self.slot(true, label.region, label.edge, label.state) != entry.label {
            return;
        }
        self.counters.settled += 1;
        let region = usize::from(label.region);
        let side = &q.sides[region];
        let g = side.g;
        let node = g.edge_source(label.edge as usize);
        let own_destination = {
            let destination = &self.destinations[usize::from(label.destination)];
            RegionEdge {
                region: destination.region as u16,
                edge: destination.edge,
            }
        };
        for (previous, _) in g.in_edges(node as usize) {
            self.counters.visited += 1;
            let edge_cost = side.cost(previous);
            if !edge_cost.is_finite() {
                continue;
            }
            // Joins carry their own restriction checks.
            let forward = self.slot(false, label.region, previous, ROOT);
            if forward != NO_LABEL {
                self.try_meet(forward, entry.label, best);
            }
            if let Some(states) = self.states.get(&(label.region, previous)) {
                let forwards = states
                    .iter()
                    .filter_map(|state| self.slots.get(&(label.region, previous, *state)).copied())
                    .collect::<Vec<_>>();
                for forward in forwards {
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
            // A path finishes on its destination edge only once.
            self.push_backward(
                region,
                previous,
                entry.label,
                cost,
                label.destination,
                state,
                Some(own_destination),
            );
        }
    }

    /// Pushes a forward label for `edge` of `region` (whose source `region`
    /// owns), in the neighbour when the edge leads to a stub.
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
                self.replay_forward(region, edge, pred, into, copy)
            };
            (into, copy, state)
        };
        let target = q.sides[region].g.edge_target[edge as usize];
        let potential = self.forward_potential(region, target);
        if potential.is_infinite() {
            return;
        }
        let slot = self.slot(false, region as u16, edge, state);
        if slot != NO_LABEL && self.labels[slot as usize].cost <= cost {
            return;
        }
        let path_len = match pred {
            NO_LABEL => 0,
            pred => self.labels[pred as usize].path_len,
        } + u32::from(traversed);
        let index = self.labels.len() as u32;
        self.labels.push(Forward {
            region: region as u16,
            edge,
            owner,
            pred,
            cost,
            origin,
            traversed,
            state,
            path_len,
        });
        if self.set_slot(false, region as u16, edge, state, index) && state != ROOT {
            self.states
                .entry((region as u16, edge))
                .or_default()
                .push(state);
        }
        self.seq = self.seq.wrapping_add(1);
        self.heap.push(Entry {
            priority: cost + potential,
            seq: self.seq,
            label: index,
        });
    }

    /// Pushes a backward label for `edge` of `region` (whose target `region`
    /// owns), in the neighbour when the edge comes from a stub; not when it
    /// is `skip` there.
    fn push_backward(
        &mut self,
        region: usize,
        edge: u32,
        next: u32,
        cost: f64,
        destination: u16,
        state: u32,
        skip: Option<RegionEdge>,
    ) {
        let q = self.q;
        let at_target = RegionEdge {
            region: region as u16,
            edge,
        };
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
                match self.replay_backward(region, edge, next, from, copy) {
                    Some(state) => state,
                    None => return,
                }
            };
            (from, copy, state)
        };
        if skip
            == Some(RegionEdge {
                region: region as u16,
                edge,
            })
        {
            return;
        }
        let source = q.sides[region].g.edge_source(edge as usize);
        let potential = self.backward_potential(region, source);
        if potential.is_infinite() {
            return;
        }
        let slot = self.slot(true, region as u16, edge, state);
        if slot != NO_LABEL && self.b_labels[slot as usize].cost <= cost {
            return;
        }
        let path_len = match next {
            NO_LABEL => 0,
            next => self.b_labels[next as usize].path_len,
        } + 1;
        let index = self.b_labels.len() as u32;
        self.b_labels.push(Backward {
            region: region as u16,
            edge,
            at_target,
            next,
            cost,
            destination,
            state,
            path_len,
        });
        if self.set_slot(true, region as u16, edge, state, index) && state != ROOT {
            self.b_states
                .entry((region as u16, edge))
                .or_default()
                .push(state);
        }
        self.seq = self.seq.wrapping_add(1);
        self.b_heap.push(Entry {
            priority: cost + potential,
            seq: self.seq,
            label: index,
        });
    }

    /// Edge `edge` of `from` in container `into`.
    fn map(&mut self, from: usize, edge: u32, into: usize) -> Option<u32> {
        if from == into {
            Some(edge)
        } else {
            self.q.bundle.same_edge(from, edge, into)
        }
    }

    /// The forward restriction state in `into` after crossing `edge` of
    /// `region` (`copy` there) behind label `pred`: the edges since the
    /// path's state was last the root, replayed on `into`'s copies.
    fn replay_forward(
        &mut self,
        region: usize,
        edge: u32,
        pred: u32,
        into: usize,
        copy: u32,
    ) -> u32 {
        self.counters.replayed += 1;
        let mut trail = Vec::new();
        let mut current = pred;
        while current != NO_LABEL {
            let label = self.labels[current as usize];
            if label.state == ROOT {
                break;
            }
            if label.traversed {
                trail.push((usize::from(label.region), label.edge));
            }
            current = label.pred;
        }
        let _ = (region, edge);
        let side = &self.q.sides[into];
        let mut state = ROOT;
        for (from, edge) in trail.into_iter().rev() {
            let Some(mapped) = self.map(from, edge, into) else {
                self.counters.unresolved_replays += 1;
                return ROOT;
            };
            state = side.automata.forward_next(&side.g, state, mapped);
        }
        side.automata.forward_next(&side.g, state, copy)
    }

    /// The backward restriction state in `from` after prepending `edge` of
    /// `region` (`copy` there) to label `next`'s chain: the chain's edges
    /// until its state was last the root, prepended again on `from`'s
    /// copies; `None` when the longer chain starts a forbidden sequence.
    fn replay_backward(
        &mut self,
        region: usize,
        edge: u32,
        next: u32,
        from: usize,
        copy: u32,
    ) -> Option<u32> {
        self.counters.replayed += 1;
        let mut trail = Vec::new();
        let mut current = next;
        while current != NO_LABEL {
            let label = self.b_labels[current as usize];
            if label.state == ROOT {
                break;
            }
            trail.push((usize::from(label.region), label.edge));
            current = label.next;
        }
        let _ = (region, edge);
        let side = &self.q.sides[from];
        let mut state = ROOT;
        for (at, edge) in trail.into_iter().rev() {
            let Some(mapped) = self.map(at, edge, from) else {
                self.counters.unresolved_replays += 1;
                return Some(ROOT);
            };
            state = side.automata.backward_prepend(&side.g, state, mapped)?;
        }
        side.automata.backward_prepend(&side.g, state, copy)
    }

    /// The joined path's steps, origin to destination: each edge in the
    /// container that owns its source and in the one that owns its target.
    /// The first is the seed's, traversed or not.
    fn steps(&self, forward: u32, backward: u32) -> Vec<(RegionEdge, RegionEdge)> {
        let mut steps = Vec::new();
        let mut current = forward;
        while current != NO_LABEL {
            let label = self.labels[current as usize];
            steps.push((
                label.owner,
                RegionEdge {
                    region: label.region,
                    edge: label.edge,
                },
            ));
            current = label.pred;
        }
        steps.reverse();
        let mut chain = backward;
        while chain != NO_LABEL {
            let label = self.b_labels[chain as usize];
            steps.push((
                RegionEdge {
                    region: label.region,
                    edge: label.edge,
                },
                label.at_target,
            ));
            chain = label.next;
        }
        steps
    }

    /// Joins forward label `forward` (ending at the source of the backward
    /// label's edge) with backward label `backward`.
    fn try_meet(&mut self, forward: u32, backward: u32, best: &mut Option<Meeting>) {
        let f = self.labels[forward as usize];
        let b = self.b_labels[backward as usize];
        let region = usize::from(f.region);
        debug_assert_eq!(f.region, b.region);
        let side = &self.q.sides[region];
        let destination_seed = b.next == NO_LABEL;
        // An untraversed origin seed imposes no restriction, and finishing
        // straight onto a destination edge from it costs no turn.
        let turn = if !f.traversed && destination_seed {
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
        {
            return;
        }
        if f.traversed && side.restricted(f.state, Some(f.edge), b.edge) {
            return;
        }
        let path_len = (f.path_len + b.path_len) as usize;
        let mut tied = best
            .as_mut()
            .filter(|best| cost >= best.cost - tie_window(best.cost));
        // A tie loses on edge count before any walk, and the best path met
        // again at another of its edges changes nothing. Where the two sides
        // overlap along a long route, that is nearly every meeting.
        if let Some(current) = tied.as_deref_mut()
            && (path_len > current.edges.len() || self.same_path(forward, backward, current))
        {
            return;
        }
        let steps = self.steps(forward, backward);
        let seed_traversed = self.labels[self.seed_label(forward) as usize].traversed;
        let edges = self.path_edges(&steps, seed_traversed);
        debug_assert_eq!(edges.len(), path_len);
        if let Some(current) = tied
            && self.path_key(&edges) >= self.path_key(&current.edges)
        {
            return;
        }
        // A path finishes on its destination edge only once; the origin
        // seed's piece of it counts only where the two overlap.
        if let Some((destination, before)) = edges.split_last() {
            let seed = self.labels[self.seed_label(forward) as usize];
            let fraction = self.destinations[usize::from(self.b_destination(backward))].fraction;
            let origin_fraction = self.q.origins[usize::from(seed.origin)]
                .fraction_along_edge
                .clamp(0.0, 1.0);
            let repeats = before.iter().enumerate().any(|(index, edge)| {
                edge == destination && (index > 0 || !seed.traversed || origin_fraction <= fraction)
            });
            if repeats {
                return;
            }
        }
        if self.violates_complex(&steps, seed_traversed) {
            return;
        }
        *best = Some(Meeting {
            forward,
            backward,
            cost,
            edges,
            prefixes: FxHashSet::default(),
            suffixes: FxHashSet::default(),
        });
    }

    /// Whether the path joining `forward` and `backward` has `best`'s edges.
    /// Walks each label once however often the path is met: a walk stops at
    /// the first label an earlier one compared.
    fn same_path(&self, forward: u32, backward: u32, best: &mut Meeting) -> bool {
        let len = best.edges.len();
        let prefix_len = self.labels[forward as usize].path_len as usize;
        if prefix_len + self.b_labels[backward as usize].path_len as usize != len {
            return false;
        }
        let mut current = forward;
        while current != NO_LABEL && !best.prefixes.contains(&current) {
            let label = &self.labels[current as usize];
            if label.traversed && best.edges[label.path_len as usize - 1] != label.owner {
                return false;
            }
            current = label.pred;
        }
        let known = current;
        current = forward;
        while current != known {
            best.prefixes.insert(current);
            current = self.labels[current as usize].pred;
        }
        let mut current = backward;
        while current != NO_LABEL && !best.suffixes.contains(&current) {
            let label = &self.b_labels[current as usize];
            let owner = RegionEdge {
                region: label.region,
                edge: label.edge,
            };
            if best.edges[len - label.path_len as usize] != owner {
                return false;
            }
            current = label.next;
        }
        let known = current;
        current = backward;
        while current != known {
            best.suffixes.insert(current);
            current = self.b_labels[current as usize].next;
        }
        true
    }

    fn b_destination(&self, backward: u32) -> u16 {
        self.b_labels[backward as usize].destination
    }

    fn seed_label(&self, label: u32) -> u32 {
        let mut current = label;
        while self.labels[current as usize].pred != NO_LABEL {
            current = self.labels[current as usize].pred;
        }
        current
    }

    /// The traversed edges of a joined path (an untraversed seed left out).
    fn path_edges(
        &self,
        steps: &[(RegionEdge, RegionEdge)],
        seed_traversed: bool,
    ) -> Vec<RegionEdge> {
        steps
            .iter()
            .skip(usize::from(!seed_traversed))
            .map(|(owner, _)| *owner)
            .collect()
    }

    /// The tie-break key: (edge count, (container, edge id) of each edge).
    fn path_key(&self, edges: &[RegionEdge]) -> (usize, Vec<(u16, u64)>) {
        (
            edges.len(),
            edges
                .iter()
                .map(|edge| {
                    (
                        edge.region,
                        self.q.sides[usize::from(edge.region)]
                            .g
                            .edge_id(edge.edge as usize),
                    )
                })
                .collect(),
        )
    }

    /// Whether the joined path breaks a complex restriction: for each edge
    /// that ends one, in the container that owns its source, whether the
    /// edges before it there end with the restriction's prefix.
    fn violates_complex(
        &mut self,
        steps: &[(RegionEdge, RegionEdge)],
        seed_traversed: bool,
    ) -> bool {
        let edges = self.path_edges(steps, seed_traversed);
        for index in 1..edges.len() {
            let RegionEdge { region, edge } = edges[index];
            let region = usize::from(region);
            let side = &self.q.sides[region];
            let g = side.g;
            if g.edge_flags[edge as usize] & EDGE_FLAG_COMPLEX_RESTRICTION_TO == 0 {
                continue;
            }
            let start = g.complex_to.partition_point(|to| *to < edge);
            let rows = (start..g.complex_to.len())
                .take_while(|row| g.complex_to[*row] == edge)
                .filter(|row| g.complex_mask.get(*row) & side.profile_bit != 0)
                .collect::<Vec<_>>();
            for row in rows {
                let prefix = &g.complex_prefix_pool[g.complex_prefix_start[row] as usize
                    ..g.complex_prefix_start[row + 1] as usize];
                if prefix.len() > index {
                    continue;
                }
                let before = &edges[index - prefix.len()..index];
                let matches = prefix.iter().zip(before).all(|(want, got)| {
                    self.map(usize::from(got.region), got.edge, region) == Some(*want)
                });
                if matches {
                    return true;
                }
            }
        }
        false
    }

    fn reconstruct(&mut self, meeting: &Meeting) -> Path {
        let sides = self.q.sides;
        let steps = self.steps(meeting.forward, meeting.backward);
        let seed = self.labels[self.seed_label(meeting.forward) as usize];
        let destination_index = {
            let mut chain = meeting.backward;
            let mut index = 0;
            while chain != NO_LABEL {
                let label = self.b_labels[chain as usize];
                if label.next == NO_LABEL {
                    index = usize::from(label.destination);
                }
                chain = label.next;
            }
            index
        };
        let origin_index = usize::from(seed.origin);
        let remaining = (1.0 - self.q.origins[origin_index].fraction_along_edge).clamp(0.0, 1.0);
        let fraction = self.destinations[destination_index].fraction;
        let length = |edge: RegionEdge| {
            f64::from(sides[usize::from(edge.region)].g.edge_length[edge.edge as usize])
        };
        let duration = |edge: RegionEdge| {
            let side = &sides[usize::from(edge.region)];
            f64::from(side.column.duration(edge.edge))
        };
        let last = steps.len() - 1;
        let (first, _) = steps[0];
        let mut distance_m = length(first) * remaining;
        let mut duration_s = duration(first) * remaining;
        for index in 1..steps.len() {
            let (owner, _) = steps[index];
            let (_, previous_at_target) = steps[index - 1];
            let share = if index == last { fraction } else { 1.0 };
            distance_m += length(owner) * share;
            duration_s += duration(owner) * share;
            // At the junction, in the container that owns it.
            if index != last || seed.traversed || last > 1 {
                let junction = &sides[usize::from(owner.region)];
                debug_assert_eq!(previous_at_target.region, owner.region);
                duration_s += junction.g.junction_delay(
                    &junction.column,
                    previous_at_target.edge,
                    owner.edge,
                );
            }
        }
        Path {
            edges: self.path_edges(&steps, seed.traversed),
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
