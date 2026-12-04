//! The edge-based A* across a bundle's containers: the seam prototype's
//! search (module `search`, the package search's semantics) with a
//! container in each label (see module `bundle`).

use std::cmp::Ordering;
use std::collections::BinaryHeap;

use rustc_hash::FxHashMap;

use super::RegionEdge;
use super::bundle::Bundle;
use crate::package::SearchGraph;
use crate::package::columns::{ColumnHandle, CostColumn};
use crate::package::restrictions::{ComplexAutomata, ROOT};
use crate::package::search::{approach_costs, tie_window};
use crate::types::{CorrelatedLocation, MobilityProfile};

const NO_LABEL: u32 = u32::MAX;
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
    source: u32,
    fraction: f64,
}

struct Finish {
    label: u32,
    destination: usize,
    cost: f64,
}

/// What the search did.
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct Counters {
    pub(super) settled: usize,
    pub(super) visited: usize,
    pub(super) labels: usize,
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

/// A query across the bundle, guided by `potential(container, node)`
/// (infinite: no target reachable).
pub(super) struct Search<'a, 'g, P> {
    pub(super) bundle: &'a Bundle,
    pub(super) sides: &'a [Side<'g>],
    pub(super) origins: &'a [CorrelatedLocation],
    pub(super) destinations: &'a [CorrelatedLocation],
    pub(super) origin_ends: &'a [Endpoint],
    pub(super) destination_ends: &'a [Endpoint],
    pub(super) potential: P,
}

struct Run<'s, 'a, 'g, P> {
    q: &'s Search<'a, 'g, P>,
    labels: Vec<Label>,
    slots: FxHashMap<(u16, u32, u32), u32>,
    heap: BinaryHeap<Entry>,
    seq: u32,
    origin_approach: Vec<f64>,
    destination_approach: Vec<f64>,
    counters: Counters,
}

impl<P: Fn(usize, u32) -> f64> Search<'_, '_, P> {
    pub(super) fn run(&self) -> (Option<Path>, Counters) {
        let mut run = Run {
            q: self,
            labels: Vec::new(),
            slots: FxHashMap::default(),
            heap: BinaryHeap::new(),
            seq: 0,
            origin_approach: approach_costs(self.origins),
            destination_approach: approach_costs(self.destinations),
            counters: Counters::default(),
        };
        let path = run.execute();
        (path, run.counters)
    }
}

impl<P: Fn(usize, u32) -> f64> Run<'_, '_, '_, P> {
    fn execute(&mut self) -> Option<Path> {
        let q = self.q;
        let destinations = q
            .destinations
            .iter()
            .zip(q.destination_ends)
            .map(|(destination, end)| Destination {
                region: end.region,
                edge: end.edge,
                source: q.sides[end.region].g.edge_source(end.edge as usize),
                fraction: destination.fraction_along_edge.clamp(0.0, 1.0),
            })
            .collect::<Vec<_>>();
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

        let mut best: Option<Finish> = None;
        while let Some(entry) = self.heap.pop() {
            if best
                .as_ref()
                .is_some_and(|best| entry.priority > best.cost + tie_window(best.cost))
            {
                break;
            }
            let label = self.labels[entry.label as usize];
            if self.slots.get(&(label.region, label.edge, label.state)) != Some(&entry.label) {
                continue;
            }
            self.counters.settled += 1;
            let region = usize::from(label.region);
            let side = &q.sides[region];
            let g = side.g;
            let node = g.edge_target[label.edge as usize];
            let last_traversed = label.traversed.then_some(label.edge);

            for (index, destination) in destinations.iter().enumerate() {
                if destination.region != region || destination.source != node {
                    continue;
                }
                self.counters.visited += 1;
                if side.restricted(label.state, last_traversed, destination.edge) {
                    continue;
                }
                let edge_cost = side.cost(destination.edge);
                if !edge_cost.is_finite() || self.finish_repeats(entry.label, destination) {
                    continue;
                }
                let turn = last_traversed.map_or(0.0, |last| g.turn_cost(last, destination.edge));
                if !turn.is_finite() {
                    continue;
                }
                let cost = label.cost
                    + turn
                    + edge_cost * destination.fraction
                    + self.destination_approach[index];
                let better = match &best {
                    None => true,
                    Some(current) => {
                        cost < current.cost - tie_window(current.cost)
                            || ((cost - current.cost).abs() <= tie_window(current.cost)
                                && self.path_key(entry.label, destination)
                                    < self.path_key(
                                        current.label,
                                        &destinations[current.destination],
                                    ))
                    }
                };
                if better {
                    best = Some(Finish {
                        label: entry.label,
                        destination: index,
                        cost,
                    });
                }
            }

            for next in g.first_out[node as usize]..g.first_out[node as usize + 1] {
                self.counters.visited += 1;
                let edge_cost = side.cost(next);
                if !edge_cost.is_finite() || side.restricted(label.state, last_traversed, next) {
                    continue;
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
        best.map(|best| self.reconstruct(&best, &destinations))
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
            region: region as u8,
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
                self.replay(region, edge, pred, into, copy)
            };
            (into, copy, state)
        };
        let target = q.sides[region].g.edge_target[edge as usize];
        let potential = (q.potential)(region, target);
        if potential.is_infinite() {
            return;
        }
        let key = (region as u16, edge, state);
        if let Some(slot) = self.slots.get(&key)
            && self.labels[*slot as usize].cost <= cost
        {
            return;
        }
        let index = self.labels.len() as u32;
        self.labels.push(Label {
            region: region as u16,
            edge,
            owner,
            pred,
            cost,
            origin,
            traversed,
            state,
        });
        self.slots.insert(key, index);
        self.seq = self.seq.wrapping_add(1);
        self.heap.push(Entry {
            priority: cost + potential,
            seq: self.seq,
            label: index,
        });
        self.counters.labels += 1;
    }

    /// The restriction state in `into` after crossing `edge` of `region`
    /// (`copy` there) behind label `pred`: the edges since the path's state
    /// was last the root, replayed on `into`'s copies.
    fn replay(&mut self, region: usize, edge: u32, pred: u32, into: usize, copy: u32) -> u32 {
        self.counters.replayed += 1;
        let mut trail = vec![(region, edge, Some(copy))];
        let mut current = pred;
        while current != NO_LABEL {
            let label = self.labels[current as usize];
            if label.state == ROOT {
                break;
            }
            if label.traversed {
                trail.push((usize::from(label.region), label.edge, None));
            }
            current = label.pred;
        }
        let side = &self.q.sides[into];
        let mut state = ROOT;
        for (from, edge, known) in trail.into_iter().rev() {
            let mapped = known.or_else(|| {
                if from == into {
                    Some(edge)
                } else {
                    self.q.bundle.same_edge(from, edge, into)
                }
            });
            let Some(mapped) = mapped else {
                self.counters.unresolved_replays += 1;
                return ROOT;
            };
            state = side.automata.forward_next(&side.g, state, mapped);
        }
        state
    }

    /// As the package search: whether finishing on `destination` after
    /// `label` repeats an edge already on the path.
    fn finish_repeats(&self, label: u32, destination: &Destination) -> bool {
        let target = RegionEdge {
            region: destination.region as u8,
            edge: destination.edge,
        };
        let mut current = label;
        while current != NO_LABEL {
            let entry = self.labels[current as usize];
            if entry.traversed && entry.owner == target {
                return entry.pred != NO_LABEL
                    || self.q.origins[usize::from(entry.origin)]
                        .fraction_along_edge
                        .clamp(0.0, 1.0)
                        <= destination.fraction;
            }
            current = entry.pred;
        }
        false
    }

    fn traversed_edges(&self, label: u32) -> Vec<RegionEdge> {
        let mut edges = Vec::new();
        let mut current = label;
        while current != NO_LABEL {
            let entry = self.labels[current as usize];
            if entry.traversed {
                edges.push(entry.owner);
            }
            current = entry.pred;
        }
        edges.reverse();
        edges
    }

    /// The tie-break key: (edge count, (container, edge id) of each edge).
    fn path_key(&self, label: u32, destination: &Destination) -> (usize, Vec<(u8, u64)>) {
        let id = |edge: RegionEdge| {
            (
                edge.region,
                self.q.sides[usize::from(edge.region)]
                    .g
                    .edge_id(edge.edge as usize),
            )
        };
        let mut ids = self
            .traversed_edges(label)
            .into_iter()
            .map(id)
            .collect::<Vec<_>>();
        ids.push(id(RegionEdge {
            region: destination.region as u8,
            edge: destination.edge,
        }));
        (ids.len(), ids)
    }

    fn reconstruct(&self, finish: &Finish, destinations: &[Destination]) -> Path {
        let sides = self.q.sides;
        let (mut distance_m, mut duration_s) = (0.0, 0.0);
        let mut seed = finish.label;
        let mut current = finish.label;
        while current != NO_LABEL {
            let entry = self.labels[current as usize];
            if entry.pred == NO_LABEL {
                seed = current;
            } else {
                let side = &sides[usize::from(entry.region)];
                distance_m += f64::from(side.g.edge_length[entry.edge as usize]);
                duration_s += f64::from(side.column.duration(entry.edge));
                // At the junction, in the container that owns it: the
                // predecessor's and this edge's source copies are there.
                let pred = self.labels[entry.pred as usize];
                let junction = &sides[usize::from(entry.owner.region)];
                debug_assert_eq!(pred.region, u16::from(entry.owner.region));
                duration_s +=
                    junction
                        .g
                        .junction_delay(&junction.column, pred.edge, entry.owner.edge);
            }
            current = entry.pred;
        }
        let seed_label = self.labels[seed as usize];
        let origin_index = usize::from(seed_label.origin);
        let remaining = (1.0 - self.q.origins[origin_index].fraction_along_edge).clamp(0.0, 1.0);
        let seed_side = &sides[usize::from(seed_label.region)];
        distance_m += f64::from(seed_side.g.edge_length[seed_label.edge as usize]) * remaining;
        duration_s += f64::from(seed_side.column.duration(seed_label.edge)) * remaining;
        let destination = &destinations[finish.destination];
        let end_side = &sides[destination.region];
        distance_m +=
            f64::from(end_side.g.edge_length[destination.edge as usize]) * destination.fraction;
        duration_s += f64::from(end_side.column.duration(destination.edge)) * destination.fraction;
        let last = self.labels[finish.label as usize];
        if last.traversed {
            duration_s += end_side
                .g
                .junction_delay(&end_side.column, last.edge, destination.edge);
        }
        let mut edges = self.traversed_edges(finish.label);
        edges.push(RegionEdge {
            region: destination.region as u8,
            edge: destination.edge,
        });
        Path {
            edges,
            origin_index,
            destination_index: finish.destination,
            cost: finish.cost
                - self.origin_approach[origin_index]
                - self.destination_approach[finish.destination],
            distance_m,
            duration_s,
        }
    }
}
