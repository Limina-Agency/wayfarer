//! Overlay patch search: routes over a request's dynamic overlays.

use std::rc::Rc;

use rustc_hash::FxHashMap;

use super::queue::{Item, Queue, Settler};
use super::records::{Edge, Records};
use super::{
    Access, FRACTION_EPSILON, NONE, TRAVERSED_EPSILON, access_of, approach_costs, endpoint_approach,
};
use crate::graph_view::PackageGraphView;
use crate::matrix::MatrixPath;
use crate::search::{RouteSearchStep, SearchRoute};
use crate::types::{
    CorrelatedLocation, GeoPoint, LegRequest, RouteDiagnostics, RouteDynamicEndpointKind,
    RouteDynamicOverlay, RouteShapeQualityFlag,
};

/// A node of the patched graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Place {
    Real(usize),
    /// A point inside an edge: (edge id, fraction key).
    Point(u64, i64),
    Origin,
    Destination,
}

#[derive(Debug, Clone, Copy)]
enum ArcKind {
    /// Part of an edge between two stops (or, from no place, a seed from an
    /// origin point to the next stop).
    Fragment {
        start: f64,
        end: f64,
        split: bool,
    },
    Connector(usize),
    /// Into destination candidate `destination`.
    Finish {
        destination: usize,
        start: f64,
        end: f64,
        split: bool,
    },
    /// Out of the destination endpoint.
    End,
}

#[derive(Clone)]
struct PatchArc {
    from: Option<Place>,
    to: Option<Place>,
    kind: ArcKind,
    edge: Option<Rc<Edge>>,
    cost: f64,
    duration_s: f64,
    distance_m: f64,
}

impl PatchArc {
    fn enters(&self) -> bool {
        matches!(
            self.kind,
            ArcKind::Fragment { start, .. } | ArcKind::Finish { start, .. }
                if start <= FRACTION_EPSILON
        )
    }

    fn traversed(&self) -> bool {
        match self.kind {
            ArcKind::Fragment { start, end, .. } => {
                self.from.is_some() || end - start > TRAVERSED_EPSILON
            }
            ArcKind::Finish { start, end, .. } => end - start > TRAVERSED_EPSILON,
            ArcKind::Connector(_) | ArcKind::End => false,
        }
    }

    fn terminal(&self) -> bool {
        matches!(self.kind, ArcKind::Finish { .. } | ArcKind::End)
    }
}

fn fraction_key(fraction: f64) -> i64 {
    (fraction.clamp(0.0, 1.0) * 1_000_000.0).round() as i64
}

/// The overlay as a patch over the road graph.
pub(super) struct OverlayModel<'o> {
    overlay: &'o RouteDynamicOverlay,
    split: FxHashMap<u64, Vec<(f64, f64)>>,
    stops: FxHashMap<u64, Vec<(f64, Place)>>,
    origin_endpoint: bool,
    destination_endpoint: bool,
    arcs: Vec<PatchArc>,
    out: FxHashMap<Place, Vec<usize>>,
}

impl<'o> OverlayModel<'o> {
    pub(super) fn new(records: &Records<'_>, overlay: &'o RouteDynamicOverlay) -> Self {
        let mut model = Self {
            overlay,
            split: FxHashMap::default(),
            stops: FxHashMap::default(),
            origin_endpoint: false,
            destination_endpoint: false,
            arcs: Vec::new(),
            out: FxHashMap::default(),
        };
        let mut attachments = Vec::<(u64, f64)>::new();
        for split in &overlay.split_edge_ranges {
            if records.edge_by_id(split.edge_id).is_none() {
                continue;
            }
            let ranges = split
                .usable_ranges
                .iter()
                .map(|range| {
                    (
                        range.start_fraction.clamp(0.0, 1.0),
                        range.end_fraction.clamp(0.0, 1.0),
                    )
                })
                .filter(|(start, end)| end > start)
                .collect::<Vec<_>>();
            for (start, end) in &ranges {
                attachments.push((split.edge_id, *start));
                attachments.push((split.edge_id, *end));
            }
            model.split.insert(split.edge_id, ranges);
        }
        let mut ends = Vec::with_capacity(overlay.virtual_edges.len());
        for connector in &overlay.virtual_edges {
            let end = |model: &mut Self,
                       attachments: &mut Vec<(u64, f64)>,
                       endpoint: Option<RouteDynamicEndpointKind>,
                       point: Option<GeoPoint>,
                       edge_id: Option<u64>,
                       fraction: Option<f64>,
                       default: f64| {
                match endpoint {
                    Some(kind) => {
                        point?;
                        Some(match kind {
                            RouteDynamicEndpointKind::Origin => {
                                model.origin_endpoint = true;
                                Place::Origin
                            }
                            RouteDynamicEndpointKind::Destination => {
                                model.destination_endpoint = true;
                                Place::Destination
                            }
                        })
                    }
                    None => {
                        let edge = records.edge_by_id(edge_id?)?;
                        let at = fraction.unwrap_or(default).clamp(0.0, 1.0);
                        if fraction.is_some() {
                            attachments.push((edge.id(), at));
                        }
                        Some(place_at(&edge, at))
                    }
                }
            };
            let source = end(
                &mut model,
                &mut attachments,
                connector.source_endpoint,
                connector.source_point,
                connector.source_edge_id,
                connector.source_fraction,
                1.0,
            );
            let target = end(
                &mut model,
                &mut attachments,
                connector.target_endpoint,
                connector.target_point,
                connector.target_edge_id,
                connector.target_fraction,
                0.0,
            );
            ends.push(source.zip(target));
        }
        // Stops: every attachment inside a usable range of its edge.
        let mut by_edge = FxHashMap::<u64, Vec<f64>>::default();
        for (edge, fraction) in attachments {
            by_edge.entry(edge).or_default().push(fraction);
        }
        let mut by_edge = by_edge.into_iter().collect::<Vec<_>>();
        by_edge.sort_by_key(|(edge, _)| *edge);
        for (edge_id, mut fractions) in by_edge {
            let Some(edge) = records.edge_by_id(edge_id) else {
                continue;
            };
            fractions.sort_by(f64::total_cmp);
            fractions.dedup_by_key(|fraction| fraction_key(*fraction));
            let split = model.split.contains_key(&edge_id);
            let ranges = model
                .split
                .get(&edge_id)
                .cloned()
                .unwrap_or_else(|| vec![(0.0, 1.0)]);
            let mut stops = Vec::new();
            for (start, end) in ranges {
                let inside = fractions
                    .iter()
                    .copied()
                    .filter(|fraction| {
                        *fraction + FRACTION_EPSILON >= start && *fraction <= end + FRACTION_EPSILON
                    })
                    .collect::<Vec<_>>();
                if !split
                    && inside.iter().all(|fraction| {
                        *fraction <= FRACTION_EPSILON || *fraction >= 1.0 - FRACTION_EPSILON
                    })
                {
                    continue;
                }
                let mut range_stops = std::iter::once(start)
                    .chain(inside)
                    .chain(std::iter::once(end))
                    .map(|fraction| fraction.clamp(start, end))
                    .collect::<Vec<_>>();
                range_stops.sort_by(f64::total_cmp);
                range_stops.dedup_by_key(|fraction| fraction_key(*fraction));
                for pair in range_stops.windows(2) {
                    let (from, to) = (place_at(&edge, pair[0]), place_at(&edge, pair[1]));
                    if from == to {
                        continue;
                    }
                    let fraction = pair[1] - pair[0];
                    model.push(PatchArc {
                        from: Some(from),
                        to: Some(to),
                        kind: ArcKind::Fragment {
                            start: pair[0],
                            end: pair[1],
                            split: true,
                        },
                        edge: Some(edge.clone()),
                        cost: edge.cost() * fraction,
                        duration_s: edge.duration() * fraction,
                        distance_m: edge.length() * fraction,
                    });
                }
                for fraction in range_stops {
                    stops.push((fraction, place_at(&edge, fraction)));
                }
            }
            if !stops.is_empty() {
                stops.sort_by(|a, b| a.0.total_cmp(&b.0));
                model.stops.insert(edge_id, stops);
            }
        }
        for (index, (connector, ends)) in overlay.virtual_edges.iter().zip(ends).enumerate() {
            let Some((from, to)) = ends else {
                continue;
            };
            if from == to || !connector.cost.is_finite() || connector.cost < 0.0 {
                continue;
            }
            model.push(PatchArc {
                from: Some(from),
                to: Some(to),
                kind: ArcKind::Connector(index),
                edge: None,
                cost: connector.cost,
                duration_s: connector.cost,
                distance_m: connector.distance_m,
            });
        }
        model
    }

    fn push(&mut self, arc: PatchArc) {
        if let Some(from) = arc.from {
            self.out.entry(from).or_default().push(self.arcs.len());
        }
        self.arcs.push(arc);
    }

    /// Nothing but full blocks, which the costing policy applies.
    pub(super) fn is_empty(&self) -> bool {
        self.arcs.is_empty()
            && !self.origin_endpoint
            && !self.destination_endpoint
            && self.split.values().all(Vec::is_empty)
    }

    pub(super) fn has_connectors(&self) -> bool {
        self.arcs
            .iter()
            .any(|arc| matches!(arc.kind, ArcKind::Connector(_)))
    }

    fn usable_range(&self, edge_id: u64, from: f64, to: f64) -> Option<(f64, f64)> {
        match self.split.get(&edge_id) {
            Some(ranges) => ranges.iter().copied().find(|(start, end)| {
                from + FRACTION_EPSILON >= *start && to <= *end + FRACTION_EPSILON
            }),
            None => Some((0.0, 1.0)),
        }
    }

    /// Seed arcs `(arc, origin)`: the origin endpoint's connectors when the
    /// overlay has one, else one per origin candidate to its next stop.
    fn seeds(
        &self,
        records: &Records<'_>,
        origins: &[CorrelatedLocation],
        arcs: &mut Vec<PatchArc>,
    ) -> Vec<(usize, usize)> {
        if self.origin_endpoint {
            return self
                .out
                .get(&Place::Origin)
                .into_iter()
                .flatten()
                .map(|arc| (*arc, usize::MAX))
                .collect();
        }
        let mut seeds = Vec::new();
        let approach = endpoint_approach(origins);
        for (index, location) in origins.iter().enumerate() {
            let Some(edge) = records.edge_by_id(location.edge_id) else {
                continue;
            };
            let from = location.fraction_along_edge.clamp(0.0, 1.0);
            if !edge.cost().is_finite() {
                continue;
            }
            let split = self.split.contains_key(&edge.id());
            let next = match self.stops.get(&edge.id()) {
                Some(stops) => {
                    let Some(range) = self.usable_range(edge.id(), from, from) else {
                        continue;
                    };
                    let within = |fraction: f64| fraction <= range.1 + FRACTION_EPSILON;
                    stops
                        .iter()
                        .copied()
                        .find(|(fraction, _)| *fraction > from + 1e-9 && within(*fraction))
                        .or_else(|| {
                            stops
                                .iter()
                                .copied()
                                .find(|(fraction, _)| *fraction + 1e-9 >= from && within(*fraction))
                        })
                        .map(|(fraction, place)| (fraction.max(from), place, true))
                }
                None if split => None,
                None => Some((1.0, Place::Real(edge.target()), false)),
            };
            let Some((to, place, fragment)) = next else {
                continue;
            };
            let fraction = (to - from).max(0.0);
            arcs.push(PatchArc {
                from: None,
                to: Some(place),
                kind: ArcKind::Fragment {
                    start: from,
                    end: to,
                    split: fragment && (split || to < 1.0 - FRACTION_EPSILON),
                },
                cost: edge.cost() * fraction + approach[index],
                duration_s: edge.duration() * fraction,
                distance_m: edge.length() * fraction,
                edge: Some(edge),
            });
            seeds.push((arcs.len() - 1, index));
        }
        seeds
    }

    /// Finish arcs into the destination candidates (or the end arc out of the
    /// destination endpoint), keyed by their start place.
    fn finishes(
        &self,
        records: &Records<'_>,
        destinations: &[(usize, &CorrelatedLocation)],
        arcs: &mut Vec<PatchArc>,
    ) -> FxHashMap<Place, Vec<usize>> {
        let mut out = FxHashMap::<Place, Vec<usize>>::default();
        let mut push = |arcs: &mut Vec<PatchArc>, arc: PatchArc| {
            if let Some(from) = arc.from {
                out.entry(from).or_default().push(arcs.len());
            }
            arcs.push(arc);
        };
        if self.destination_endpoint {
            push(
                arcs,
                PatchArc {
                    from: Some(Place::Destination),
                    to: None,
                    kind: ArcKind::End,
                    edge: None,
                    cost: 0.0,
                    duration_s: 0.0,
                    distance_m: 0.0,
                },
            );
            return out;
        }
        let approach = approach_costs(destinations);
        for (index, (_, location)) in destinations.iter().enumerate() {
            let Some(edge) = records.edge_by_id(location.edge_id) else {
                continue;
            };
            let end = location.fraction_along_edge.clamp(0.0, 1.0);
            let split = self.split.contains_key(&edge.id());
            if !edge.cost().is_finite() {
                continue;
            }
            let mut options = Vec::new();
            match self.stops.get(&edge.id()) {
                Some(stops) => {
                    let range = self.usable_range(edge.id(), end, end);
                    if split && range.is_none() {
                        continue;
                    }
                    let (start, _) = range.unwrap_or((0.0, 1.0));
                    for (fraction, place) in stops {
                        if *fraction + FRACTION_EPSILON >= start && *fraction <= end + 1e-9 {
                            options.push((*fraction, *place, true));
                        }
                    }
                }
                None if split => continue,
                None => {}
            }
            if !split {
                options.push((0.0, Place::Real(edge.source()), false));
            }
            for (start, place, fragment) in options {
                let start = start.min(end);
                let fraction = end - start;
                push(
                    arcs,
                    PatchArc {
                        from: Some(place),
                        to: None,
                        kind: ArcKind::Finish {
                            destination: index,
                            start,
                            end,
                            split: fragment && (split || start > FRACTION_EPSILON),
                        },
                        edge: Some(edge.clone()),
                        cost: edge.cost() * fraction + approach[index],
                        duration_s: edge.duration() * fraction,
                        distance_m: edge.length() * fraction,
                    },
                );
            }
        }
        out
    }

    /// Direct same-edge paths as finish arcs `(origin, arc)`.
    fn directs(
        &self,
        records: &Records<'_>,
        origins: &[CorrelatedLocation],
        destinations: &[(usize, &CorrelatedLocation)],
        arcs: &mut Vec<PatchArc>,
    ) -> Vec<(usize, usize)> {
        let mut directs = Vec::new();
        if self.origin_endpoint || self.destination_endpoint {
            return directs;
        }
        let (origin_approach, destination_approach) =
            (endpoint_approach(origins), approach_costs(destinations));
        for (o, origin) in origins.iter().enumerate() {
            for (d, (_, destination)) in destinations.iter().enumerate() {
                let (from, to) = (
                    origin.fraction_along_edge.clamp(0.0, 1.0),
                    destination.fraction_along_edge.clamp(0.0, 1.0),
                );
                if origin.edge_id != destination.edge_id || from > to {
                    continue;
                }
                let Some(edge) = records.edge_by_id(origin.edge_id) else {
                    continue;
                };
                let cost = edge.cost() * (to - from) + origin_approach[o] + destination_approach[d];
                if self.usable_range(edge.id(), from, to).is_none() || !cost.is_finite() {
                    continue;
                }
                arcs.push(PatchArc {
                    from: None,
                    to: None,
                    kind: ArcKind::Finish {
                        destination: d,
                        start: from,
                        end: to,
                        split: self.split.contains_key(&edge.id()),
                    },
                    cost,
                    duration_s: edge.duration() * (to - from),
                    distance_m: edge.length() * (to - from),
                    edge: Some(edge),
                });
                directs.push((o, arcs.len() - 1));
            }
        }
        directs
    }
}

/// The place at `fraction` along `edge`: its end nodes at the ends, else a
/// point inside it.
fn place_at(edge: &Edge, fraction: f64) -> Place {
    if fraction <= FRACTION_EPSILON {
        Place::Real(edge.source())
    } else if fraction >= 1.0 - FRACTION_EPSILON {
        Place::Real(edge.target())
    } else {
        Place::Point(edge.id(), fraction_key(fraction))
    }
}

/// An arc of one overlay search: a real edge (unsplit), or a patch arc.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum ArcKey {
    Edge(usize),
    Patch(usize),
}

#[derive(Clone)]
struct ArcInfo {
    head: Option<Place>,
    edge: Option<Rc<Edge>>,
    enters: bool,
    traversed: bool,
    terminal: bool,
    cost: f64,
    duration_s: f64,
    distance_m: f64,
}

#[derive(Clone)]
struct OverlayLabel {
    arc: ArcKey,
    pred: u32,
    cost: f64,
    duration_s: f64,
    distance_m: f64,
    last_edge: Option<Rc<Edge>>,
    traversed: bool,
    origin: usize,
}

struct OverlayFinish {
    /// `NONE` for a direct path.
    label: u32,
    arc: usize,
    origin: usize,
    cost: f64,
    /// The junction delay of entering the finish arc.
    delay_s: f64,
}

#[derive(Debug, Clone)]
pub(super) struct OverlayPath {
    steps: Vec<RouteSearchStep>,
    origin: Option<usize>,
    destination: Option<usize>,
    cost: f64,
    duration_s: f64,
    distance_m: f64,
    /// Both endpoints' costed access stretches, which a matrix cell adds.
    access: Access,
}

impl OverlayPath {
    pub(super) fn matrix_path(self) -> MatrixPath {
        MatrixPath {
            edge_ids: self.steps.iter().map(RouteSearchStep::edge_id).collect(),
            distance_m: self.distance_m + self.access.distance_m,
            duration_s: self.duration_s + self.access.duration_s,
            cost: self.cost + self.access.cost,
        }
    }
}

struct OverlaySearch<'r, 'm, 'o> {
    records: &'r Records<'r>,
    model: &'m OverlayModel<'o>,
    arcs: Vec<PatchArc>,
    finish_out: FxHashMap<Place, Vec<usize>>,
    labels: Vec<OverlayLabel>,
    /// Per label, the last `context_edges` edges of its restriction context.
    contexts: Vec<Vec<u64>>,
    slot: FxHashMap<(ArcKey, Vec<u64>), u32>,
    context_edges: usize,
}

impl OverlaySearch<'_, '_, '_> {
    fn info(&self, key: ArcKey) -> Option<ArcInfo> {
        match key {
            ArcKey::Edge(raw) => {
                let edge = self.records.edge(raw)?;
                // Split edges leave the static graph.
                let cost = if self.model.split.contains_key(&edge.id()) {
                    f64::INFINITY
                } else {
                    edge.cost()
                };
                Some(ArcInfo {
                    head: Some(Place::Real(edge.target())),
                    enters: true,
                    traversed: true,
                    terminal: false,
                    cost,
                    duration_s: edge.duration(),
                    distance_m: edge.length(),
                    edge: Some(edge),
                })
            }
            ArcKey::Patch(index) => {
                let arc = &self.arcs[index];
                Some(ArcInfo {
                    head: arc.to,
                    edge: arc.edge.clone(),
                    enters: arc.enters(),
                    traversed: arc.traversed(),
                    terminal: arc.terminal(),
                    cost: arc.cost,
                    duration_s: arc.duration_s,
                    distance_m: arc.distance_m,
                })
            }
        }
    }

    fn out_arcs(&self, place: Place) -> Vec<ArcKey> {
        let mut out = Vec::new();
        if let Place::Real(node) = place {
            out.extend(self.records.out_edges(node).into_iter().map(ArcKey::Edge));
        }
        for arc in self.model.out.get(&place).into_iter().flatten() {
            out.push(ArcKey::Patch(*arc));
        }
        for arc in self.finish_out.get(&place).into_iter().flatten() {
            out.push(ArcKey::Patch(*arc));
        }
        out
    }

    fn push(&mut self, queue: &mut Queue, label: OverlayLabel) {
        // The last `context_edges` edges of `context()` after this label.
        let mut context = Vec::new();
        if self.context_edges > 0
            && let Some(edge) = &label.last_edge
        {
            if label.pred != NONE {
                context = self.contexts[label.pred as usize].clone();
            }
            if label.traversed && context.last() != Some(&edge.id()) {
                context.push(edge.id());
            }
            if context.len() > self.context_edges {
                context.remove(0);
            }
        }
        let key = (label.arc, context);
        if let Some(slot) = self.slot.get(&key)
            && self.labels[*slot as usize].cost <= label.cost
        {
            return;
        }
        let index = self.labels.len() as u32;
        self.contexts.push(key.1.clone());
        self.slot.insert(key, index);
        queue.push(label.cost, Item::Label(index));
        self.labels.push(label);
    }

    fn is_current(&self, index: u32) -> bool {
        let key = (
            self.labels[index as usize].arc,
            self.contexts[index as usize].clone(),
        );
        self.slot.get(&key) == Some(&index)
    }

    /// Real edges traversed since the last connector, each run once, oldest
    /// first.
    fn context(&self, label: u32) -> Vec<u64> {
        let mut context = Vec::new();
        let mut current = label;
        while current != NONE {
            let entry = &self.labels[current as usize];
            current = entry.pred;
            let Some(edge) = &entry.last_edge else {
                break;
            };
            if !entry.traversed || context.last() == Some(&edge.id()) {
                continue;
            }
            context.push(edge.id());
        }
        context.reverse();
        context
    }

    /// Turn cost and junction delay onto `next` after `label`, or `None`
    /// when a restriction forbids it.
    fn transition(&self, label: u32, next: &ArcInfo) -> Option<(f64, f64)> {
        let entry = &self.labels[label as usize];
        let (Some(last), Some(edge)) = (&entry.last_edge, &next.edge) else {
            return Some((0.0, 0.0));
        };
        if !next.enters {
            return Some((0.0, 0.0));
        }
        let penalty = self.records.restriction_penalty(
            last,
            entry.traversed,
            || self.context(label),
            edge,
        )?;
        // A SAR restriction penalty is paid with the turn; a barrier
        // may close the transition.
        let turn = self.records.turn(last, edge);
        if !turn.is_finite() {
            return None;
        }
        Some((turn + penalty, self.records.delay(last, edge)))
    }

    fn steps(&self, finish: &OverlayFinish) -> Vec<RouteSearchStep> {
        let mut keys = vec![ArcKey::Patch(finish.arc)];
        let mut current = finish.label;
        while current != NONE {
            let entry = &self.labels[current as usize];
            keys.push(entry.arc);
            current = entry.pred;
        }
        keys.reverse();
        let mut steps = Vec::new();
        for key in keys {
            match key {
                ArcKey::Edge(raw) => {
                    if let Some(edge) = self.records.edge(raw) {
                        steps.push(graph_step(edge.id(), 0.0, 1.0, false));
                    }
                }
                ArcKey::Patch(index) => {
                    let arc = &self.arcs[index];
                    match arc.kind {
                        ArcKind::Fragment { start, end, split }
                        | ArcKind::Finish {
                            start, end, split, ..
                        } => {
                            let empty = end - start <= FRACTION_EPSILON;
                            let keep = match arc.kind {
                                ArcKind::Fragment { .. } => !(arc.from.is_none() && empty),
                                _ => !empty,
                            };
                            if keep && let Some(edge) = &arc.edge {
                                steps.push(graph_step(edge.id(), start, end, split));
                            }
                        }
                        ArcKind::Connector(index) => {
                            steps.push(connector_step(&self.model.overlay.virtual_edges[index]));
                        }
                        ArcKind::End => {}
                    }
                }
            }
        }
        steps
    }
}

#[allow(deprecated)]
fn graph_step(edge_id: u64, start: f64, end: f64, split: bool) -> RouteSearchStep {
    RouteSearchStep::GraphEdge {
        edge_id,
        start_fraction: start,
        end_fraction: end,
        quality_flags: if split {
            vec![RouteShapeQualityFlag::SsvgPartialEdgeSplit]
        } else {
            Vec::new()
        },
    }
}

fn connector_step(edge: &crate::types::RouteDynamicVirtualEdge) -> RouteSearchStep {
    let edge = edge.clone();
    RouteSearchStep::VirtualConnector {
        edge_id: edge.edge_id,
        connector_id: edge.connector_id,
        connector_type: edge.connector_type,
        geometry: edge.geometry,
        distance_m: edge.distance_m,
        cost: edge.cost,
        source_chunk_ids: edge.source_chunk_ids,
        source_endpoint: edge.source_endpoint,
        source_point: edge.source_point,
        source_edge_id: edge.source_edge_id,
        source_fraction: edge.source_fraction,
        target_endpoint: edge.target_endpoint,
        target_point: edge.target_point,
        target_edge_id: edge.target_edge_id,
        target_fraction: edge.target_fraction,
    }
}

/// Shortest patched paths from `origins` to each target (see
/// [`plain_search`] for the target bookkeeping).
pub(super) fn overlay_search(
    records: &Records<'_>,
    model: &OverlayModel<'_>,
    origins: &[CorrelatedLocation],
    destinations: Vec<(usize, &CorrelatedLocation)>,
    target_count: usize,
    context_edges: usize,
) -> Vec<Option<OverlayPath>> {
    let mut arcs = model.arcs.clone();
    let (origin_approach, destination_approach) =
        (endpoint_approach(origins), approach_costs(&destinations));
    let seeds = model.seeds(records, origins, &mut arcs);
    let finish_out = model.finishes(records, &destinations, &mut arcs);
    let directs = model.directs(records, origins, &destinations, &mut arcs);
    let mut search = OverlaySearch {
        records,
        model,
        arcs,
        finish_out,
        labels: Vec::new(),
        contexts: Vec::new(),
        slot: FxHashMap::default(),
        context_edges,
    };
    let target_of = |arc: &PatchArc| match arc.kind {
        ArcKind::Finish { destination, .. } => Some(destinations[destination].0),
        _ => None,
    };
    let mut settler = Settler::new(
        if model.destination_endpoint {
            (0..target_count).collect()
        } else {
            destinations.iter().map(|(target, _)| *target).collect()
        },
        target_count,
    );
    let mut finishes = Vec::<OverlayFinish>::new();
    let mut queue = Queue::default();
    for (origin, arc) in directs {
        finishes.push(OverlayFinish {
            label: NONE,
            arc,
            origin,
            cost: search.arcs[arc].cost,
            delay_s: 0.0,
        });
        queue.push(
            search.arcs[arc].cost,
            Item::Finish(finishes.len() as u32 - 1),
        );
    }
    for (arc, origin) in seeds {
        let Some(info) = search.info(ArcKey::Patch(arc)) else {
            continue;
        };
        if !info.cost.is_finite() {
            continue;
        }
        search.push(
            &mut queue,
            OverlayLabel {
                arc: ArcKey::Patch(arc),
                pred: NONE,
                cost: info.cost,
                duration_s: info.duration_s,
                distance_m: info.distance_m,
                last_edge: info.edge,
                traversed: info.traversed,
                origin,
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
                let arc = &search.arcs[finish.arc];
                let (duration_s, distance_m) = match finish.label {
                    NONE => (0.0, 0.0),
                    label => {
                        let label = &search.labels[label as usize];
                        (label.duration_s, label.distance_m)
                    }
                };
                let origin = (finish.origin != usize::MAX).then_some(finish.origin);
                let destination = match arc.kind {
                    ArcKind::Finish { destination, .. } => Some(destination),
                    _ => None,
                };
                // Seeds and finishes carry their approach costs; the path's
                // cost does not.
                let approach = origin.map_or(0.0, |origin| origin_approach[origin])
                    + destination.map_or(0.0, |destination| destination_approach[destination]);
                let access = origin
                    .map(|origin| access_of(&origins[origin]))
                    .unwrap_or_default()
                    + destination
                        .map(|destination| access_of(destinations[destination].1))
                        .unwrap_or_default();
                let path = OverlayPath {
                    steps: search.steps(finish),
                    origin,
                    destination,
                    cost: finish.cost - approach,
                    duration_s: duration_s + finish.delay_s + arc.duration_s,
                    distance_m: distance_m + arc.distance_m,
                    access,
                };
                let edge_ids = path
                    .steps
                    .iter()
                    .map(RouteSearchStep::edge_id)
                    .collect::<Vec<_>>();
                // The destination endpoint ends every target's path at once.
                let targets = match target_of(arc) {
                    Some(target) => vec![target],
                    None => (0..target_count).collect(),
                };
                for target in targets {
                    settler.offer(target, finish.cost, edge_ids.clone(), || path.clone());
                }
                continue;
            }
            Item::Label(index) => index,
        };
        let label = search.labels[index as usize].clone();
        if !search.is_current(index) {
            continue;
        }
        let Some(head) = search.info(label.arc).and_then(|info| info.head) else {
            continue;
        };
        for next in search.out_arcs(head) {
            let Some(info) = search.info(next) else {
                continue;
            };
            if !info.cost.is_finite() {
                continue;
            }
            let Some((turn, delay_s)) = search.transition(index, &info) else {
                continue;
            };
            let total = label.cost + turn + info.cost;
            if info.terminal {
                let ArcKey::Patch(arc) = next else {
                    continue;
                };
                finishes.push(OverlayFinish {
                    label: index,
                    arc,
                    origin: label.origin,
                    cost: total,
                    delay_s,
                });
                queue.push(total, Item::Finish(finishes.len() as u32 - 1));
                continue;
            }
            let traversed = info.edge.is_some();
            search.push(
                &mut queue,
                OverlayLabel {
                    arc: next,
                    pred: index,
                    cost: total,
                    duration_s: label.duration_s + delay_s + info.duration_s,
                    distance_m: label.distance_m + info.distance_m,
                    last_edge: info.edge,
                    traversed,
                    origin: label.origin,
                },
            );
        }
    }
    settler.finish()
}

pub(super) fn overlay_route(
    access: &PackageGraphView,
    request: &LegRequest,
    origins: &[CorrelatedLocation],
    destinations: &[CorrelatedLocation],
    path: OverlayPath,
) -> SearchRoute {
    // Endpoint connectors start or end at the request's own points.
    let endpoint = |kind, fallback: &CorrelatedLocation| {
        let mut location = fallback.clone();
        location.snapped_point = match kind {
            RouteDynamicEndpointKind::Origin => request.origin,
            RouteDynamicEndpointKind::Destination => request.destination,
        };
        location.distance_m = 0.0;
        location.confidence = 1.0;
        location
    };
    let origin = match path.origin {
        Some(index) => origins[index].clone(),
        None => endpoint(RouteDynamicEndpointKind::Origin, &origins[0]),
    };
    let destination = match path.destination {
        Some(index) => destinations[index].clone(),
        None => endpoint(RouteDynamicEndpointKind::Destination, &destinations[0]),
    };
    let edge_ids = path
        .steps
        .iter()
        .map(RouteSearchStep::edge_id)
        .collect::<Vec<_>>();
    let edge_indexes = path
        .steps
        .iter()
        .map(|step| match step {
            RouteSearchStep::GraphEdge { edge_id, .. } => {
                access.raw_edge_index_for_edge_id(*edge_id)
            }
            RouteSearchStep::VirtualConnector { .. } => None,
        })
        .collect();
    let diagnostics = RouteDiagnostics {
        final_path_edge_count: edge_ids.len(),
        ..Default::default()
    };
    SearchRoute {
        origin,
        destination,
        edge_ids,
        edge_indexes,
        steps: path.steps,
        distance_m: path.distance_m,
        duration_s: path.duration_s,
        cost: path.cost,
        diagnostics,
    }
}
