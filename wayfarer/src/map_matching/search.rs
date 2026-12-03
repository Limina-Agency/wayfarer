//! The route searches between candidates of consecutive samples: the
//! package graph as the matcher reads it, and a bounded Dijkstra from one
//! candidate to every candidate of a later sample.

use std::cmp::Ordering;
use std::collections::BinaryHeap;

use rustc_hash::FxHashMap;

use super::{Candidate, Params};
use crate::package::restrictions::{ComplexAutomata, ROOT};
use crate::package::{EDGE_FLAG_SHAPE_REVERSED, SearchGraph};
use crate::types::GeoPoint;

/// The package graph as the matcher's route searches read it.
pub(super) struct Network<'g> {
    pub(super) g: SearchGraph<'g>,
    pub(super) automata: &'g ComplexAutomata,
    pub(super) profile_bit: u16,
}

impl Network<'_> {
    fn accessible(&self, edge: u32) -> bool {
        self.g.edge_access.profiles(edge as usize) & self.profile_bit != 0
    }

    pub(super) fn length_m(&self, edge: u32) -> f64 {
        f64::from(self.g.edge_length[edge as usize])
    }

    /// Whether a path in restriction `state` whose last edge is `previous`
    /// may not enter `next`.
    fn restricted(&self, state: u32, previous: u32, next: u32) -> bool {
        self.g.simple_restricted(previous, next, self.profile_bit)
            || self.automata.forbids(state, next)
    }

    /// Whether `next` runs back along `previous`' road segment.
    fn is_u_turn(&self, previous: u32, next: u32) -> bool {
        let (previous, next) = (previous as usize, next as usize);
        self.g.edge_shared_info[previous] == self.g.edge_shared_info[next]
            && (self.g.edge_flags[previous] ^ self.g.edge_flags[next]) & EDGE_FLAG_SHAPE_REVERSED
                != 0
    }

    /// The accessible edge running back along `edge`'s road segment.
    fn opposing(&self, edge: u32) -> Option<u32> {
        let g = self.g;
        let (source, target) = (g.edge_source(edge as usize), g.edge_target[edge as usize]);
        (g.first_out[target as usize]..g.first_out[target as usize + 1]).find(|other| {
            g.edge_target[*other as usize] == source
                && self.is_u_turn(edge, *other)
                && self.accessible(*other)
        })
    }
}

/// A candidate of a later sample, as a route search's destination.
pub(super) struct Target {
    pub(super) candidate: usize,
    /// Samples skipped (as outliers) to reach this one.
    pub(super) skipped: usize,
    pub(super) edge: u32,
    pub(super) source: u32,
    pub(super) fraction: f64,
    pub(super) length_m: f64,
    pub(super) great_circle_m: f64,
    /// Bound on route distance plus penalties (from the great circle).
    pub(super) bound_m: f64,
    /// Bound on route distance (from the time apart).
    pub(super) max_route_m: f64,
    pub(super) backward_tolerance_m: f64,
    pub(super) position: GeoPoint,
    pub(super) heading_deg: Option<u16>,
}

const NO_LABEL: u32 = u32::MAX;

#[derive(Debug, Clone, Copy)]
struct RouteLabel {
    edge: u32,
    state: u32,
    /// Route distance to the end of `edge`.
    distance_m: f64,
    /// U-turn penalties and backward jitter on the way, in metres.
    penalty_m: f64,
    pred: u32,
    /// Where a seed starts on its edge.
    start_fraction: f64,
}

#[derive(Debug, Clone, Copy)]
struct QueueEntry {
    priority: f64,
    label: u32,
}

impl PartialEq for QueueEntry {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for QueueEntry {}

impl PartialOrd for QueueEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for QueueEntry {
    /// Reversed, so the heap pops the cheapest first.
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .priority
            .total_cmp(&self.priority)
            .then_with(|| other.label.cmp(&self.label))
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) enum Via {
    /// Along one edge from `start_fraction`, without leaving it.
    Direct { edge: u32, start_fraction: f64 },
    /// Through the network, finishing onto the target edge after `label`.
    Label(u32),
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Reach {
    /// The transition cost.
    pub(super) cost: f64,
    pub(super) via: Via,
}

/// A bounded one-to-many Dijkstra over directed edges and complex-restriction
/// states, from one candidate to the candidates of the next samples. Its
/// buffers are kept between searches.
#[derive(Default)]
pub(super) struct RouteSearch {
    labels: Vec<RouteLabel>,
    best: FxHashMap<(u32, u32), u32>,
    heap: BinaryHeap<QueueEntry>,
    pub(super) reached: Vec<Option<Reach>>,
    /// The search's bounds: the targets' farthest.
    bound_m: f64,
    max_route_m: f64,
}

impl RouteSearch {
    pub(super) fn run(
        &mut self,
        network: &Network<'_>,
        params: &Params,
        source: &Candidate,
        reverses: bool,
        targets: &[Target],
    ) {
        self.labels.clear();
        self.best.clear();
        self.heap.clear();
        self.reached.clear();
        self.reached.resize(targets.len(), None);
        let g = network.g;
        let edge = source.edge;
        let length_m = network.length_m(edge);
        let opposing = if reverses {
            network.opposing(edge)
        } else {
            None
        };

        // Targets on the source's own segment.
        for (at, target) in targets.iter().enumerate() {
            if target.edge == edge {
                let ahead_m = (target.fraction - source.fraction) * length_m;
                let via = Via::Direct {
                    edge,
                    start_fraction: source.fraction,
                };
                if ahead_m >= 0.0 {
                    self.reach(params, at, target, ahead_m, 0.0, via);
                } else if -ahead_m <= target.backward_tolerance_m {
                    self.reach(params, at, target, -ahead_m, -ahead_m, via);
                }
            } else if opposing == Some(target.edge) {
                let start_fraction = 1.0 - source.fraction;
                let ahead_m = (target.fraction - start_fraction) * length_m;
                if ahead_m >= 0.0 {
                    let via = Via::Direct {
                        edge: target.edge,
                        start_fraction,
                    };
                    self.reach(params, at, target, ahead_m, params.u_turn_m, via);
                }
            }
        }

        let farthest = |bound: fn(&Target) -> f64| targets.iter().map(bound).fold(0.0, f64::max);
        self.bound_m = farthest(|target| target.bound_m);
        self.max_route_m = farthest(|target| target.max_route_m);
        self.push(RouteLabel {
            edge,
            state: network.automata.forward_next(&g, ROOT, edge),
            distance_m: (1.0 - source.fraction) * length_m,
            penalty_m: 0.0,
            pred: NO_LABEL,
            start_fraction: source.fraction,
        });
        if let Some(opposing) = opposing {
            self.push(RouteLabel {
                edge: opposing,
                state: network.automata.forward_next(&g, ROOT, opposing),
                distance_m: source.fraction * length_m,
                penalty_m: params.u_turn_m,
                pred: NO_LABEL,
                start_fraction: 1.0 - source.fraction,
            });
        }

        while let Some(entry) = self.heap.pop() {
            if entry.priority > self.bound_m {
                break;
            }
            let label = self.labels[entry.label as usize];
            if self.best.get(&(label.edge, label.state)) != Some(&entry.label) {
                continue;
            }
            let node = g.edge_target[label.edge as usize];
            let u_turn = |next: u32| {
                if network.is_u_turn(label.edge, next) {
                    params.u_turn_m
                } else {
                    0.0
                }
            };
            for (at, target) in targets.iter().enumerate() {
                if target.source != node || network.restricted(label.state, label.edge, target.edge)
                {
                    continue;
                }
                let distance_m = label.distance_m + target.fraction * target.length_m;
                let penalty_m = label.penalty_m + u_turn(target.edge);
                self.reach(
                    params,
                    at,
                    target,
                    distance_m,
                    penalty_m,
                    Via::Label(entry.label),
                );
            }
            for next in g.first_out[node as usize]..g.first_out[node as usize + 1] {
                if !network.accessible(next) || network.restricted(label.state, label.edge, next) {
                    continue;
                }
                self.push(RouteLabel {
                    edge: next,
                    state: network.automata.forward_next(&g, label.state, next),
                    distance_m: label.distance_m + network.length_m(next),
                    penalty_m: label.penalty_m + u_turn(next),
                    pred: entry.label,
                    start_fraction: 0.0,
                });
            }
        }
    }

    fn push(&mut self, label: RouteLabel) {
        let priority = label.distance_m + label.penalty_m;
        if priority > self.bound_m || label.distance_m > self.max_route_m {
            return;
        }
        let key = (label.edge, label.state);
        if let Some(existing) = self.best.get(&key) {
            let existing = self.labels[*existing as usize];
            if existing.distance_m + existing.penalty_m <= priority {
                return;
            }
        }
        let index = self.labels.len() as u32;
        self.labels.push(label);
        self.best.insert(key, index);
        self.heap.push(QueueEntry {
            priority,
            label: index,
        });
    }

    fn reach(
        &mut self,
        params: &Params,
        at: usize,
        target: &Target,
        distance_m: f64,
        penalty_m: f64,
        via: Via,
    ) {
        if distance_m + penalty_m > target.bound_m || distance_m > target.max_route_m {
            return;
        }
        let cost = ((distance_m - target.great_circle_m).abs() + penalty_m) / params.beta_m;
        if self.reached[at].is_none_or(|reached| cost < reached.cost) {
            self.reached[at] = Some(Reach { cost, via });
        }
    }

    /// Appends the edges of the route `via` (ending on `target_edge`) to
    /// `pool`; returns where it starts on its first edge.
    pub(super) fn path(&self, via: Via, target_edge: u32, pool: &mut Vec<u32>) -> f64 {
        match via {
            Via::Direct {
                edge,
                start_fraction,
            } => {
                pool.push(edge);
                start_fraction
            }
            Via::Label(label) => {
                let start = pool.len();
                let mut start_fraction = 0.0;
                let mut current = label;
                while current != NO_LABEL {
                    let label = self.labels[current as usize];
                    pool.push(label.edge);
                    start_fraction = label.start_fraction;
                    current = label.pred;
                }
                pool[start..].reverse();
                pool.push(target_edge);
                start_fraction
            }
        }
    }
}
