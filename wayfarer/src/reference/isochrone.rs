//! Isochrone: one bounded expansion that records reach per relaxation.

use rustc_hash::FxHashMap;

use super::queue::{Item, Queue};
use super::records::Records;
use super::{NONE, access_of, approach_costs};
use crate::graph_view::GraphViewEdge;
use crate::isochrone::{IsochroneBoundaryCandidate, boundary_fragments_for_contour};
use crate::types::{
    GeoPoint, RouteIsochroneBucket, RouteIsochroneMetric, RouteIsochroneRequest,
    RouteIsochroneResult,
};
use wayfarer_package::directed_geometry;

#[derive(Clone, Copy)]
struct IsochroneLabel {
    raw: usize,
    pred: u32,
    cost: f64,
    duration_s: f64,
    distance_m: f64,
    origin: u16,
}

struct Crossing {
    contour: usize,
    raw: usize,
    start_fraction: f64,
    end_fraction: f64,
    start_metric: f64,
    origin: u16,
}

/// One isochrone search's reached edges (each with its least cost,
/// duration and distance), in the order first reached, and its boundary
/// crossings and counters.
pub(super) struct IsochronePass {
    /// The least cost, duration and distance, each with its origin.
    pub(super) reached: FxHashMap<usize, [(f64, u16); 3]>,
    pub(super) reached_order: Vec<usize>,
    crossings: Vec<Crossing>,
    visited: usize,
    settled: usize,
    truncated: bool,
}

impl crate::isochrone::Truncation for IsochronePass {
    fn truncated(&self) -> bool {
        self.truncated
    }
}

impl IsochronePass {
    /// Two searches of different origins as one (as the engine's
    /// `merge_outcomes`): each edge at its least value on each metric, and
    /// the crossings of both except on edges reached in full within that
    /// contour.
    pub(super) fn merge(mut self, other: Self, contours: &[crate::RouteIsochroneContour]) -> Self {
        for raw in other.reached_order {
            let values = other.reached[&raw];
            let entry = self.reached.entry(raw).or_insert_with(|| {
                self.reached_order.push(raw);
                values
            });
            for (kept, value) in entry.iter_mut().zip(values) {
                if value < *kept {
                    *kept = value;
                }
            }
        }
        self.crossings.extend(other.crossings);
        let reached = &self.reached;
        self.crossings.retain(|crossing| {
            let contour = &contours[crossing.contour];
            reached.get(&crossing.raw).is_none_or(|values| {
                let [(cost, _), (duration_s, _), (distance_m, _)] = *values;
                pick(contour.metric, cost, duration_s, distance_m) > contour.contour
            })
        });
        self.visited += other.visited;
        self.settled += other.settled;
        self.truncated |= other.truncated;
        self
    }
}

/// Whether a label at `existing` keeps one at `label` out of its slot: no
/// dearer by cost; by duration, faster, or tied on time (up to the engine's
/// f32 summation noise, 1e-6 of it) and no dearer, so that paths from origins at zero that
/// tie on time leave cost contours to the cheaper.
fn dominates(by_duration: bool, existing: &IsochroneLabel, label: &IsochroneLabel) -> bool {
    if !by_duration {
        return existing.cost <= label.cost;
    }
    let window = 1e-6 * label.duration_s.abs().max(1.0);
    existing.duration_s < label.duration_s - window
        || (existing.duration_s <= label.duration_s + window && existing.cost <= label.cost)
}

pub(super) fn isochrone(
    records: &Records<'_>,
    request: &RouteIsochroneRequest,
    origins: &crate::isochrone::OriginCandidates,
    restriction_contexts: bool,
) -> RouteIsochroneResult {
    let pass = isochrone_pass(records, request, origins, restriction_contexts, None);
    isochrone_result(records, request, origins, pass)
}

/// One isochrone search from `origins`, stopping at `budget` visited edges
/// too when given.
pub(super) fn isochrone_pass(
    records: &Records<'_>,
    request: &RouteIsochroneRequest,
    origins: &crate::isochrone::OriginCandidates,
    restriction_contexts: bool,
    budget: Option<usize>,
) -> IsochronePass {
    if request.direction == crate::RouteIsochroneDirection::Reverse {
        return reverse_isochrone_pass(records, request, origins, restriction_contexts, budget);
    }
    let candidates = &origins.candidates;
    let contours = &request.contours;
    let limit = |metric| {
        contours
            .iter()
            .filter(|contour| contour.metric == metric)
            .map(|contour| contour.contour)
            .fold(0.0, f64::max)
    };
    let (max_cost, max_duration, max_distance) = (
        limit(RouteIsochroneMetric::Cost),
        limit(RouteIsochroneMetric::TimeSeconds),
        limit(RouteIsochroneMetric::DistanceM),
    );
    let within = |cost: f64, duration_s: f64, distance_m: f64| {
        (max_cost > 0.0 && cost <= max_cost)
            || (max_duration > 0.0 && duration_s <= max_duration)
            || (max_distance > 0.0 && distance_m <= max_distance)
    };
    let mut crossings = Vec::<Crossing>::new();
    let cross = |crossings: &mut Vec<Crossing>,
                 raw: usize,
                 start_fraction: f64,
                 costs: (f64, f64),
                 durations: (f64, f64),
                 distances: (f64, f64),
                 origin: u16| {
        for (index, contour) in contours.iter().enumerate() {
            let (start, end) = pick(contour.metric, costs, durations, distances);
            if !(start < contour.contour && contour.contour < end) || end - start <= f64::EPSILON {
                continue;
            }
            let ratio = ((contour.contour - start) / (end - start)).clamp(0.0, 1.0);
            crossings.push(Crossing {
                contour: index,
                raw,
                start_fraction,
                end_fraction: start_fraction + (1.0 - start_fraction) * ratio,
                start_metric: start,
                origin,
            });
        }
    };
    // One label per (edge, restriction context); the context stays empty
    // without `restriction_contexts`.
    let mut labels = Vec::<IsochroneLabel>::new();
    let mut contexts = Vec::<Vec<u64>>::new();
    let mut slot = FxHashMap::<(usize, Vec<u64>), u32>::default();
    // Each reached edge's least cost, duration and distance, each with the
    // origin it came from (the lowest on a tie).
    let mut reached = FxHashMap::<usize, [(f64, u16); 3]>::default();
    // Labels are ordered and dominated by cost, or by duration (fastest
    // time).
    let by_duration = request.order == crate::RouteIsochroneOrder::Time;
    let order = |label: &IsochroneLabel| {
        if by_duration {
            label.duration_s
        } else {
            label.cost
        }
    };
    let mut reached_order = Vec::<usize>::new();
    let mut queue = Queue::default();
    let context_of = |contexts: &[Vec<u64>], label: &IsochroneLabel| {
        if !restriction_contexts {
            return Vec::new();
        }
        let previous = match label.pred {
            NONE => &[][..],
            pred => &contexts[pred as usize][..],
        };
        records
            .edge(label.raw)
            .map(|edge| records.restriction_context(previous, edge.id()))
            .unwrap_or_default()
    };
    let push = |labels: &mut Vec<IsochroneLabel>,
                contexts: &mut Vec<Vec<u64>>,
                slot: &mut FxHashMap<(usize, Vec<u64>), u32>,
                queue: &mut Queue,
                label: IsochroneLabel| {
        let key = (label.raw, context_of(contexts, &label));
        if let Some(existing) = slot.get(&key)
            && dominates(by_duration, &labels[*existing as usize], &label)
        {
            return;
        }
        let index = labels.len() as u32;
        contexts.push(key.1.clone());
        slot.insert(key, index);
        labels.push(label);
        queue.push(order(&label), Item::Label(index));
    };
    let mut reach = |raw: usize, cost: f64, duration_s: f64, distance_m: f64, origin: u16| {
        let entry = reached.entry(raw).or_insert_with(|| {
            reached_order.push(raw);
            [(cost, origin), (duration_s, origin), (distance_m, origin)]
        });
        for (kept, value) in entry.iter_mut().zip([cost, duration_s, distance_m]) {
            if (value, origin) < *kept {
                *kept = (value, origin);
            }
        }
    };
    // A farther candidate starts at its approach cost, relative to its own
    // origin's nearest one. The approach is a penalty, not travel, so time
    // starts at zero (as in matrix rows).
    let approach = approach_costs(
        &origins
            .targets
            .iter()
            .copied()
            .zip(candidates)
            .collect::<Vec<_>>(),
    );
    let offsets_s = crate::isochrone::OriginCandidates::offsets_s(request);
    for ((candidate, approach), origin) in candidates.iter().zip(approach).zip(&origins.targets) {
        let offset_s = offsets_s[*origin];
        let origin = *origin as u16;
        let Some(edge) = records.edge_by_id(candidate.edge_id) else {
            continue;
        };
        let Some((edge_cost, edge_duration)) = edge.costed else {
            continue;
        };
        // A costed access stretch is travel: time and distance start
        // after it.
        let access = access_of(candidate);
        let (start_s, start_m) = (offset_s + access.duration_s, access.distance_m);
        let remaining = (1.0 - candidate.fraction_along_edge).clamp(0.0, 1.0);
        let (cost, duration_s) = (
            approach + edge_cost * remaining,
            start_s + edge_duration * remaining,
        );
        let distance_m = start_m + edge.length() * remaining;
        let raw = edge.record.raw_edge_index;
        cross(
            &mut crossings,
            raw,
            candidate.fraction_along_edge,
            (approach, cost),
            (start_s, duration_s),
            (start_m, distance_m),
            origin,
        );
        push(
            &mut labels,
            &mut contexts,
            &mut slot,
            &mut queue,
            IsochroneLabel {
                raw,
                pred: NONE,
                cost,
                duration_s,
                distance_m,
                origin,
            },
        );
        if within(cost, duration_s, distance_m) {
            reach(raw, cost, duration_s, distance_m, origin);
        }
    }
    let path_contains = |labels: &[IsochroneLabel], label: u32, raw: usize| {
        let mut current = label;
        while current != NONE {
            let entry = labels[current as usize];
            if entry.raw == raw {
                return true;
            }
            current = entry.pred;
        }
        false
    };
    let path = |labels: &[IsochroneLabel], label: u32| {
        let mut path = Vec::new();
        let mut current = label;
        while current != NONE {
            let entry = labels[current as usize];
            if let Some(edge) = records.edge(entry.raw) {
                path.push(edge.id());
            }
            current = entry.pred;
        }
        path.reverse();
        path
    };
    let (mut visited, mut settled, mut truncated) = (0usize, 0usize, false);
    'search: while let Some((_, item)) = queue.pop() {
        let Item::Label(index) = item else {
            continue;
        };
        let label = labels[index as usize];
        if slot.get(&(label.raw, contexts[index as usize].clone())) != Some(&index) {
            continue;
        }
        settled += 1;
        let Some(edge) = records.edge(label.raw) else {
            continue;
        };
        for raw in records.out_edges(edge.target()) {
            visited += 1;
            if request
                .max_expansion_edge_count
                .into_iter()
                .chain(budget)
                .any(|max| visited > max)
            {
                truncated = true;
                break 'search;
            }
            let Some(next) = records.edge(raw) else {
                continue;
            };
            let Some(penalty) =
                records.restriction_penalty(&edge, true, || path(&labels, index), &next)
            else {
                continue;
            };
            let Some((edge_cost, edge_duration)) = next.costed else {
                continue;
            };
            let turn = records.turn(&edge, &next) + penalty;
            if !turn.is_finite() {
                continue;
            }
            let cost = label.cost + edge_cost + turn;
            let entered_s = label.duration_s + records.delay(&edge, &next);
            let duration_s = entered_s + edge_duration;
            let distance_m = label.distance_m + next.length();
            let metrics = (
                (label.cost + turn, cost),
                (entered_s, duration_s),
                (label.distance_m, distance_m),
            );
            let crosses = contours.iter().any(|contour| {
                let (start, end) = pick(contour.metric, metrics.0, metrics.1, metrics.2);
                start < contour.contour && contour.contour < end && end - start > f64::EPSILON
            });
            if crosses && path_contains(&labels, index, raw) {
                continue;
            }
            cross(
                &mut crossings,
                raw,
                0.0,
                metrics.0,
                metrics.1,
                metrics.2,
                label.origin,
            );
            if !within(cost, duration_s, distance_m) {
                continue;
            }
            push(
                &mut labels,
                &mut contexts,
                &mut slot,
                &mut queue,
                IsochroneLabel {
                    raw,
                    pred: index,
                    cost,
                    duration_s,
                    distance_m,
                    origin: label.origin,
                },
            );
            reach(raw, cost, duration_s, distance_m, label.origin);
        }
    }
    IsochronePass {
        reached,
        reached_order,
        crossings,
        visited,
        settled,
        truncated,
    }
}

/// [`isochrone_pass`] towards the origins: labels on edges carry the cost,
/// duration and distance from the edge's start to an origin, and grow by
/// prepending the in-edges of their edge's source node. An origin point
/// covers its edge from the start up to the point. Restriction contexts, when
/// kept, are those of chains grown backwards
/// ([`Records::backward_context`]).
fn reverse_isochrone_pass(
    records: &Records<'_>,
    request: &RouteIsochroneRequest,
    origins: &crate::isochrone::OriginCandidates,
    restriction_contexts: bool,
    budget: Option<usize>,
) -> IsochronePass {
    let candidates = &origins.candidates;
    let contours = &request.contours;
    let limit = |metric| {
        contours
            .iter()
            .filter(|contour| contour.metric == metric)
            .map(|contour| contour.contour)
            .fold(0.0, f64::max)
    };
    let (max_cost, max_duration, max_distance) = (
        limit(RouteIsochroneMetric::Cost),
        limit(RouteIsochroneMetric::TimeSeconds),
        limit(RouteIsochroneMetric::DistanceM),
    );
    let within = |cost: f64, duration_s: f64, distance_m: f64| {
        (max_cost > 0.0 && cost <= max_cost)
            || (max_duration > 0.0 && duration_s <= max_duration)
            || (max_distance > 0.0 && distance_m <= max_distance)
    };
    // The edge is covered from `start_fraction` back to its start; a
    // contour in between is reached at a lower fraction.
    let cross = |crossings: &mut Vec<Crossing>,
                 raw: usize,
                 start_fraction: f64,
                 costs: (f64, f64),
                 durations: (f64, f64),
                 distances: (f64, f64),
                 origin: u16| {
        for (index, contour) in contours.iter().enumerate() {
            let (start, end) = pick(contour.metric, costs, durations, distances);
            if !(start < contour.contour && contour.contour < end) || end - start <= f64::EPSILON {
                continue;
            }
            let ratio = ((contour.contour - start) / (end - start)).clamp(0.0, 1.0);
            crossings.push(Crossing {
                contour: index,
                raw,
                start_fraction,
                end_fraction: start_fraction * (1.0 - ratio),
                start_metric: start,
                origin,
            });
        }
    };
    let mut crossings = Vec::<Crossing>::new();
    let mut labels = Vec::<IsochroneLabel>::new();
    let mut contexts = Vec::<Vec<u64>>::new();
    let mut slot = FxHashMap::<(usize, Vec<u64>), u32>::default();
    let mut reached = FxHashMap::<usize, [(f64, u16); 3]>::default();
    let mut reached_order = Vec::<usize>::new();
    let by_duration = request.order == crate::RouteIsochroneOrder::Time;
    let order = |label: &IsochroneLabel| {
        if by_duration {
            label.duration_s
        } else {
            label.cost
        }
    };
    let dominates =
        |existing: &IsochroneLabel, label: &IsochroneLabel| dominates(by_duration, existing, label);
    let mut queue = Queue::default();
    // A label's context: that of its chain, its edge prepended to the
    // context of the label it was prepended to (`pred`, the next edge).
    let context_of = |contexts: &[Vec<u64>], label: &IsochroneLabel| {
        if !restriction_contexts {
            return Vec::new();
        }
        let next = match label.pred {
            NONE => &[][..],
            pred => &contexts[pred as usize][..],
        };
        records
            .edge(label.raw)
            .map(|edge| records.backward_context(edge.id(), next))
            .unwrap_or_default()
    };
    let push = |labels: &mut Vec<IsochroneLabel>,
                contexts: &mut Vec<Vec<u64>>,
                slot: &mut FxHashMap<(usize, Vec<u64>), u32>,
                queue: &mut Queue,
                label: IsochroneLabel| {
        let key = (label.raw, context_of(contexts, &label));
        // Ordered by time, a tie on time keeps the cheaper path, as the
        // package expansion does.
        if let Some(existing) = slot.get(&key)
            && dominates(&labels[*existing as usize], &label)
        {
            return;
        }
        let index = labels.len() as u32;
        contexts.push(key.1.clone());
        slot.insert(key, index);
        labels.push(label);
        queue.push(order(&label), Item::Label(index));
    };
    let mut reach = |raw: usize, cost: f64, duration_s: f64, distance_m: f64, origin: u16| {
        let entry = reached.entry(raw).or_insert_with(|| {
            reached_order.push(raw);
            [(cost, origin), (duration_s, origin), (distance_m, origin)]
        });
        for (kept, value) in entry.iter_mut().zip([cost, duration_s, distance_m]) {
            if (value, origin) < *kept {
                *kept = (value, origin);
            }
        }
    };
    let approach = approach_costs(
        &origins
            .targets
            .iter()
            .copied()
            .zip(candidates)
            .collect::<Vec<_>>(),
    );
    let offsets_s = crate::isochrone::OriginCandidates::offsets_s(request);
    for ((candidate, approach), origin) in candidates.iter().zip(approach).zip(&origins.targets) {
        let offset_s = offsets_s[*origin];
        let origin = *origin as u16;
        let Some(edge) = records.edge_by_id(candidate.edge_id) else {
            continue;
        };
        let Some((edge_cost, edge_duration)) = edge.costed else {
            continue;
        };
        // The access stretch is the last travel of the trip; the offset is
        // time still to come after arriving.
        let access = access_of(candidate);
        let (start_s, start_m) = (offset_s + access.duration_s, access.distance_m);
        let covered = candidate.fraction_along_edge.clamp(0.0, 1.0);
        let (cost, duration_s) = (
            approach + edge_cost * covered,
            start_s + edge_duration * covered,
        );
        let distance_m = start_m + edge.length() * covered;
        let raw = edge.record.raw_edge_index;
        cross(
            &mut crossings,
            raw,
            covered,
            (approach, cost),
            (start_s, duration_s),
            (start_m, distance_m),
            origin,
        );
        push(
            &mut labels,
            &mut contexts,
            &mut slot,
            &mut queue,
            IsochroneLabel {
                raw,
                pred: NONE,
                cost,
                duration_s,
                distance_m,
                origin,
            },
        );
        if within(cost, duration_s, distance_m) {
            reach(raw, cost, duration_s, distance_m, origin);
        }
    }
    let chain_contains = |labels: &[IsochroneLabel], label: u32, raw: usize| {
        let mut current = label;
        while current != NONE {
            let entry = labels[current as usize];
            if entry.raw == raw {
                return true;
            }
            current = entry.pred;
        }
        false
    };
    // The edge ids of a label's chain, in path order (its own edge first).
    let chain = |labels: &[IsochroneLabel], label: u32| {
        let mut chain = Vec::new();
        let mut current = label;
        while current != NONE {
            let entry = labels[current as usize];
            if let Some(edge) = records.edge(entry.raw) {
                chain.push(edge.id());
            }
            current = entry.pred;
        }
        chain
    };
    let (mut visited, mut settled, mut truncated) = (0usize, 0usize, false);
    'search: while let Some((_, item)) = queue.pop() {
        let Item::Label(index) = item else {
            continue;
        };
        let label = labels[index as usize];
        if slot.get(&(label.raw, contexts[index as usize].clone())) != Some(&index) {
            continue;
        }
        settled += 1;
        let Some(edge) = records.edge(label.raw) else {
            continue;
        };
        for raw in records.in_edges(edge.source()) {
            visited += 1;
            if request
                .max_expansion_edge_count
                .into_iter()
                .chain(budget)
                .any(|max| visited > max)
            {
                truncated = true;
                break 'search;
            }
            let Some(previous) = records.edge(raw) else {
                continue;
            };
            let Some(penalty) = records.prepend_penalty(&previous, &edge, || chain(&labels, index))
            else {
                continue;
            };
            let Some((edge_cost, edge_duration)) = previous.costed else {
                continue;
            };
            let turn = records.turn(&previous, &edge) + penalty;
            if !turn.is_finite() {
                continue;
            }
            let cost = label.cost + edge_cost + turn;
            let left_s = label.duration_s + records.delay(&previous, &edge);
            let duration_s = left_s + edge_duration;
            let distance_m = label.distance_m + previous.length();
            let metrics = (
                (label.cost + turn, cost),
                (left_s, duration_s),
                (label.distance_m, distance_m),
            );
            let crosses = contours.iter().any(|contour| {
                let (start, end) = pick(contour.metric, metrics.0, metrics.1, metrics.2);
                start < contour.contour && contour.contour < end && end - start > f64::EPSILON
            });
            if crosses && chain_contains(&labels, index, raw) {
                continue;
            }
            cross(
                &mut crossings,
                raw,
                1.0,
                metrics.0,
                metrics.1,
                metrics.2,
                label.origin,
            );
            if !within(cost, duration_s, distance_m) {
                continue;
            }
            push(
                &mut labels,
                &mut contexts,
                &mut slot,
                &mut queue,
                IsochroneLabel {
                    raw,
                    pred: index,
                    cost,
                    duration_s,
                    distance_m,
                    origin: label.origin,
                },
            );
            reach(raw, cost, duration_s, distance_m, label.origin);
        }
    }
    IsochronePass {
        reached,
        reached_order,
        crossings,
        visited,
        settled,
        truncated,
    }
}

/// The result of an isochrone search of `origins`.
pub(super) fn isochrone_result(
    records: &Records<'_>,
    request: &RouteIsochroneRequest,
    origins: &crate::isochrone::OriginCandidates,
    pass: IsochronePass,
) -> RouteIsochroneResult {
    let contours = &request.contours;
    let IsochronePass {
        reached,
        reached_order,
        crossings,
        visited,
        settled,
        truncated,
    } = pass;
    let mut fragments = Vec::with_capacity(crossings.len());
    for crossing in &crossings {
        let Some(record) = records
            .access
            .edge_record_by_raw_edge_index(crossing.raw)
            .map(|record| record.to_view_edge())
        else {
            continue;
        };
        let (Some(start), Some(end)) = (
            point_at_fraction(&record, crossing.start_fraction),
            point_at_fraction(&record, crossing.end_fraction),
        ) else {
            continue;
        };
        let contour = &contours[crossing.contour];
        fragments.push(IsochroneBoundaryCandidate {
            contour: contour.contour,
            metric: contour.metric,
            fragment: crate::types::RouteIsochroneBoundaryFragment {
                edge_id: record.edge.edge_id,
                start,
                end,
                start_fraction: crossing.start_fraction.clamp(0.0, 1.0),
                end_fraction: crossing.end_fraction.clamp(0.0, 1.0),
                start_metric: crossing.start_metric,
                end_metric: contour.contour,
                origin: Some(crossing.origin),
            },
        });
    }
    let buckets = contours
        .iter()
        .map(|contour| {
            let index = match contour.metric {
                RouteIsochroneMetric::Cost => 0,
                RouteIsochroneMetric::TimeSeconds => 1,
                RouteIsochroneMetric::DistanceM => 2,
            };
            let (edge_ids, edge_origins) = crate::isochrone::bucket_edges(
                reached_order.iter().filter_map(|raw| {
                    let (value, origin) = reached[raw][index];
                    records.edge(*raw).map(|edge| (edge.id(), value, origin))
                }),
                contour,
            );
            RouteIsochroneBucket {
                contour: contour.contour,
                metric: contour.metric,
                edge_ids,
                edge_origins,
                boundary_fragments: boundary_fragments_for_contour(&fragments, contour),
                polygon: None,
            }
        })
        .collect();
    RouteIsochroneResult {
        origin: origins.snapped[0].clone(),
        origins: origins.snapped[1..].to_vec(),
        buckets,
        visited_edge_count: visited,
        settled_node_count: settled,
        truncated,
        polygons: None,
    }
}

/// The point at `fraction` of the edge's length along its directed geometry.
fn point_at_fraction(record: &GraphViewEdge, fraction: f64) -> Option<GeoPoint> {
    let geometry = directed_geometry(&record.shared_info, record.edge.traversal_direction);
    if geometry.len() < 2 {
        return None;
    }
    let total_m = geometry
        .windows(2)
        .map(|window| window[0].distance_to(window[1]))
        .sum::<f64>();
    if total_m <= f64::EPSILON {
        return geometry.first().copied();
    }
    let target_m = total_m * fraction.clamp(0.0, 1.0);
    let mut before_m = 0.0;
    for window in geometry.windows(2) {
        let segment_m = window[0].distance_to(window[1]);
        if segment_m <= f64::EPSILON {
            continue;
        }
        if before_m + segment_m >= target_m {
            let ratio = ((target_m - before_m) / segment_m).clamp(0.0, 1.0);
            return Some(GeoPoint::new(
                window[0].lat + (window[1].lat - window[0].lat) * ratio,
                window[0].lng + (window[1].lng - window[0].lng) * ratio,
            ));
        }
        before_m += segment_m;
    }
    geometry.last().copied()
}

/// The value of a contour's metric among a cost, a duration and a distance.
fn pick<T>(metric: RouteIsochroneMetric, cost: T, duration_s: T, distance_m: T) -> T {
    match metric {
        RouteIsochroneMetric::Cost => cost,
        RouteIsochroneMetric::TimeSeconds => duration_s,
        RouteIsochroneMetric::DistanceM => distance_m,
    }
}
