//! Plain search (no overlay patch): routes and matrices over the road
//! graph's own records.

use std::rc::Rc;

use rustc_hash::FxHashMap;

use super::queue::{Item, Queue, Settler};
use super::records::{Edge, Records};
use super::{Access, NONE, TRAVERSED_EPSILON, access_of, approach_costs, endpoint_approach};
use crate::graph_view::PackageGraphView;
use crate::matrix::MatrixPath;
use crate::search::SearchRoute;
use crate::types::{CorrelatedLocation, RouteDiagnostics};

#[derive(Clone, Copy)]
pub(super) struct Label {
    raw: usize,
    pred: u32,
    cost: f64,
    duration_s: f64,
    distance_m: f64,
    origin: usize,
    traversed: bool,
}

struct PlainDestination {
    target: usize,
    location: usize,
    edge: Rc<Edge>,
    fraction: f64,
    approach: f64,
    access: Access,
}

struct PlainFinish {
    label: u32,
    destination: usize,
    cost: f64,
    /// The junction delay of turning onto the destination edge.
    delay_s: f64,
}

#[derive(Debug, Clone)]
pub(super) struct PlainPath {
    /// Traversed edges, ending with the destination edge.
    edge_ids: Vec<u64>,
    pub(super) origin: usize,
    /// Index into the destination candidates given to the search.
    pub(super) destination: usize,
    cost: f64,
    /// The cost with both endpoints' approach costs, which paths compete on.
    pub(super) total: f64,
    duration_s: f64,
    distance_m: f64,
    /// Both endpoints' costed access stretches, which a matrix cell adds.
    access: Access,
}

impl PlainPath {
    pub(super) fn matrix_path(self) -> MatrixPath {
        MatrixPath {
            edge_ids: self.edge_ids,
            distance_m: self.distance_m + self.access.distance_m,
            duration_s: self.duration_s + self.access.duration_s,
            cost: self.cost + self.access.cost,
        }
    }
}

/// One label per (edge, context), the context being the last `context`
/// traversed edge ids (empty with no path context).
struct PlainLabels {
    labels: Vec<Label>,
    contexts: Vec<Vec<u64>>,
    slot: FxHashMap<(usize, Vec<u64>), u32>,
    context: usize,
}

impl PlainLabels {
    fn new(context: usize) -> Self {
        Self {
            labels: Vec::new(),
            contexts: Vec::new(),
            slot: FxHashMap::default(),
            context,
        }
    }

    fn push(&mut self, records: &Records<'_>, queue: &mut Queue, label: Label) {
        let mut context = match label.pred {
            NONE => Vec::new(),
            pred => self.contexts[pred as usize].clone(),
        };
        if self.context > 0 && label.traversed {
            if let Some(edge) = records.edge(label.raw) {
                context.push(edge.id());
            }
            if context.len() > self.context {
                context.remove(0);
            }
        }
        let key = (label.raw, context);
        if let Some(slot) = self.slot.get(&key)
            && self.labels[*slot as usize].cost <= label.cost
        {
            return;
        }
        let index = self.labels.len() as u32;
        self.labels.push(label);
        self.contexts.push(key.1.clone());
        self.slot.insert(key, index);
        queue.push(label.cost, Item::Label(index));
    }

    fn is_current(&self, index: u32) -> bool {
        let label = &self.labels[index as usize];
        self.slot
            .get(&(label.raw, self.contexts[index as usize].clone()))
            == Some(&index)
    }

    /// Traversed edges from the seed to `label`, oldest first.
    fn traversed_path(&self, records: &Records<'_>, label: u32) -> Vec<u64> {
        let mut path = Vec::new();
        let mut current = label;
        while current != NONE {
            let entry = self.labels[current as usize];
            if entry.traversed
                && let Some(edge) = records.edge(entry.raw)
            {
                path.push(edge.id());
            }
            current = entry.pred;
        }
        path.reverse();
        path
    }

    /// Whether finishing on `destination` after `label` repeats an edge on
    /// the path; the origin seed's piece of the destination edge counts only
    /// where the two overlap (a destination behind the origin is reached
    /// around a loop).
    fn finish_repeats(
        &self,
        label: u32,
        destination: &PlainDestination,
        origins: &[CorrelatedLocation],
    ) -> bool {
        let raw = destination.edge.record.raw_edge_index;
        let mut current = label;
        while current != NONE {
            let entry = self.labels[current as usize];
            if entry.traversed && entry.raw == raw {
                return entry.pred != NONE
                    || origins[entry.origin].fraction_along_edge.clamp(0.0, 1.0)
                        <= destination.fraction;
            }
            current = entry.pred;
        }
        false
    }

    /// See [`Records::restriction_penalty`].
    fn restriction_penalty(
        &self,
        records: &Records<'_>,
        label: u32,
        from: &Edge,
        next: &Edge,
    ) -> Option<f64> {
        records.restriction_penalty(
            from,
            self.labels[label as usize].traversed,
            || self.traversed_path(records, label),
            next,
        )
    }
}

/// Shortest paths from `origins` to each target, where `destinations` lists
/// every target's candidates as `(target, candidate)`. One label per edge;
/// a target is final when its first finish leaves the queue.
pub(super) fn plain_search(
    records: &Records<'_>,
    origins: &[CorrelatedLocation],
    destinations: Vec<(usize, &CorrelatedLocation)>,
    target_count: usize,
    context: usize,
) -> Vec<Option<PlainPath>> {
    let approach = approach_costs(&destinations);
    let origin_approach = endpoint_approach(origins);
    let destinations = destinations
        .into_iter()
        .enumerate()
        .filter_map(|(location, (target, candidate))| {
            Some(PlainDestination {
                target,
                location,
                edge: records.edge_by_id(candidate.edge_id)?,
                fraction: candidate.fraction_along_edge.clamp(0.0, 1.0),
                approach: approach[location],
                access: access_of(candidate),
            })
        })
        .collect::<Vec<_>>();
    let mut settler = Settler::new(
        destinations
            .iter()
            .map(|destination| destination.target)
            .collect(),
        target_count,
    );
    let mut at_node = FxHashMap::<usize, Vec<usize>>::default();
    for (index, destination) in destinations.iter().enumerate() {
        at_node
            .entry(destination.edge.source())
            .or_default()
            .push(index);
    }
    let mut labels = PlainLabels::new(context);
    let mut finishes = Vec::<PlainFinish>::new();
    let mut queue = Queue::default();
    for (index, origin) in origins.iter().enumerate() {
        let Some(edge) = records.edge_by_id(origin.edge_id) else {
            continue;
        };
        let Some((cost, duration_s)) = edge.costed else {
            continue;
        };
        let remaining = (1.0 - origin.fraction_along_edge).clamp(0.0, 1.0);
        labels.push(
            records,
            &mut queue,
            Label {
                raw: edge.record.raw_edge_index,
                pred: NONE,
                cost: cost * remaining + origin_approach[index],
                duration_s: duration_s * remaining,
                distance_m: edge.length() * remaining,
                origin: index,
                traversed: remaining > TRAVERSED_EPSILON,
            },
        );
    }
    while let Some((cost, item)) = queue.pop() {
        settler.advance(cost);
        if settler.done() {
            break;
        }
        let index = match item {
            Item::Finish(index) => {
                let finish = &finishes[index as usize];
                let destination = &destinations[finish.destination];
                let path = plain_path(
                    records,
                    &labels,
                    finish,
                    destination,
                    &origin_approach,
                    origins,
                );
                settler.offer(
                    destination.target,
                    finish.cost,
                    path.edge_ids.clone(),
                    || path,
                );
                continue;
            }
            Item::Label(index) => index,
        };
        let label = labels.labels[index as usize];
        if !labels.is_current(index) {
            continue;
        }
        let Some(edge) = records.edge(label.raw) else {
            continue;
        };
        let node = edge.target();
        for destination_index in at_node.get(&node).into_iter().flatten() {
            let destination = &destinations[*destination_index];
            let Some(penalty) =
                labels.restriction_penalty(records, index, &edge, &destination.edge)
            else {
                continue;
            };
            let Some((cost, _)) = destination.edge.costed else {
                continue;
            };
            if labels.finish_repeats(index, destination, origins) {
                continue;
            }
            let (turn, delay_s) = if label.traversed {
                (
                    records.turn(&edge, &destination.edge),
                    records.delay(&edge, &destination.edge),
                )
            } else {
                (0.0, 0.0)
            };
            let total =
                label.cost + turn + cost * destination.fraction + destination.approach + penalty;
            finishes.push(PlainFinish {
                label: index,
                destination: *destination_index,
                cost: total,
                delay_s,
            });
            queue.push(total, Item::Finish(finishes.len() as u32 - 1));
        }
        for raw in records.out_edges(node) {
            let Some(next) = records.edge(raw) else {
                continue;
            };
            let Some((cost, duration_s)) = next.costed else {
                continue;
            };
            let Some(penalty) = labels.restriction_penalty(records, index, &edge, &next) else {
                continue;
            };
            labels.push(
                records,
                &mut queue,
                Label {
                    raw,
                    pred: index,
                    cost: label.cost + cost + records.turn(&edge, &next) + penalty,
                    duration_s: label.duration_s + records.delay(&edge, &next) + duration_s,
                    distance_m: label.distance_m + next.length(),
                    origin: label.origin,
                    traversed: true,
                },
            );
        }
    }
    settler.finish()
}

fn plain_path(
    records: &Records<'_>,
    labels: &PlainLabels,
    finish: &PlainFinish,
    destination: &PlainDestination,
    origin_approach: &[f64],
    origins: &[CorrelatedLocation],
) -> PlainPath {
    let label = labels.labels[finish.label as usize];
    let mut seed = finish.label;
    while labels.labels[seed as usize].pred != NONE {
        seed = labels.labels[seed as usize].pred;
    }
    let mut edge_ids = labels.traversed_path(records, finish.label);
    edge_ids.push(destination.edge.id());
    let origin = labels.labels[seed as usize].origin;
    PlainPath {
        edge_ids,
        origin,
        destination: destination.location,
        cost: finish.cost - origin_approach[origin] - destination.approach,
        total: finish.cost,
        duration_s: label.duration_s
            + finish.delay_s
            + destination.edge.duration() * destination.fraction,
        distance_m: label.distance_m + destination.edge.length() * destination.fraction,
        access: access_of(&origins[origin]) + destination.access,
    }
}

/// The cheapest direct path from an origin to a destination ahead of it on
/// the same edge, approach costs included in its total (not in its cost). It
/// competes with the searched path and wins ties.
pub(super) fn cheapest_direct(
    records: &Records<'_>,
    origins: &[CorrelatedLocation],
    destinations: &[CorrelatedLocation],
) -> Option<PlainPath> {
    let mut best = None::<(f64, PlainPath)>;
    let (origin_approach, destination_approach) =
        (endpoint_approach(origins), endpoint_approach(destinations));
    for (origin_index, origin) in origins.iter().enumerate() {
        for (destination_index, destination) in destinations.iter().enumerate() {
            if origin.edge_id != destination.edge_id
                || origin.fraction_along_edge > destination.fraction_along_edge
            {
                continue;
            }
            let Some(edge) = records.edge_by_id(origin.edge_id) else {
                continue;
            };
            let Some((cost, duration_s)) = edge.costed else {
                continue;
            };
            let fraction =
                (destination.fraction_along_edge - origin.fraction_along_edge).clamp(0.0, 1.0);
            let total = cost * fraction
                + origin_approach[origin_index]
                + destination_approach[destination_index];
            if best.as_ref().is_none_or(|(best, _)| total < *best) {
                best = Some((
                    total,
                    PlainPath {
                        edge_ids: vec![origin.edge_id],
                        origin: origin_index,
                        destination: destination_index,
                        cost: cost * fraction,
                        total,
                        duration_s: duration_s * fraction,
                        distance_m: edge.length() * fraction,
                        access: access_of(origin) + access_of(destination),
                    },
                ));
            }
        }
    }
    best.map(|(_, path)| path)
}

pub(super) fn plain_route(
    access: &PackageGraphView,
    origin: &CorrelatedLocation,
    destination: &CorrelatedLocation,
    path: PlainPath,
) -> SearchRoute {
    SearchRoute {
        origin: origin.clone(),
        destination: destination.clone(),
        edge_indexes: path
            .edge_ids
            .iter()
            .map(|id| access.raw_edge_index_for_edge_id(*id))
            .collect(),
        edge_ids: path.edge_ids,
        steps: Vec::new(),
        distance_m: path.distance_m,
        duration_s: path.duration_s,
        cost: path.cost,
        diagnostics: RouteDiagnostics::default(),
    }
}
