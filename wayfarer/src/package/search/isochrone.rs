//! Bounded one-to-all Dijkstra over the routing package: isochrones, from
//! their origins or towards them.
//!
//! The semantics are `super::analysis`'s: one label per directed edge and
//! complex-restriction state, seeds that always count as traversed, turn
//! costs between consecutive edges, simple and complex restrictions, exact
//! per-request edge costs. An isochrone reports the least cost, duration
//! and distance over *every* relaxation that reached an edge, and a
//! crossing for every relaxation a contour lies on, so the order labels are
//! expanded in is part of its result: by (cost or duration, then the order
//! they were made in).
//!
//! What it keeps per edge is one record ([`Edge`]), found through the
//! search state's per-edge slots, and labels name their edge by it: popping
//! a label and labelling an edge again each read one record rather than
//! several arrays the size of the reached area. Labels are queued in
//! buckets ([`LabelQueue`]).

use super::analysis::{
    AnalysisContour, AnalysisCounters, AnalysisPoint, AnalysisQuery, BoundaryCrossing,
    ContourMetric, ContourReach, IsochroneOutcome, IsochroneSeeding, ReachedEdge,
    faster_or_tied_cheaper,
};
use super::label_queue::{LabelQueue, Queued, RUN};
use super::{JunctionFrom, NO_LABEL, SearchState};
use crate::costing::turns::TurnFrom;
use crate::package::SearchGraph;
use crate::package::paged::PagedSlots;
use crate::package::restrictions::{ComplexAutomata, ROOT};

/// Labels and edges a trimmed state keeps room for.
const KEEP: usize = 1 << 14;

/// The metrics a relaxation enters an edge at, or leaves it at.
#[derive(Debug, Clone, Copy)]
struct Metrics {
    cost: f64,
    duration_s: f64,
    distance_m: f64,
}

/// A path ending on an edge (a chain starting with it, in reverse).
#[derive(Debug, Clone, Copy)]
struct Label {
    /// The index of the edge's record.
    record: u32,
    pred: u32,
    at: Metrics,
}

/// An edge some label is on.
#[derive(Debug, Clone, Copy)]
struct Edge {
    /// The least of each metric over every relaxation that reached the edge
    /// within some contour; infinite before one did.
    least: Metrics,
    /// Its label in the root restriction state: the cost it was labelled at
    /// and the label, or [`NO_LABEL`].
    label_cost: f64,
    label: u32,
    /// The first label on it, in any state.
    first_label: u32,
    edge: u32,
    /// The origin each of `least` came from (see [`ReachedEdge::origins`]).
    origins: [u16; 3],
    /// Whether some relaxation reached it within a contour. A seed is
    /// labelled even beyond every contour.
    reached: bool,
}

/// The buffers of an isochrone, kept in the pooled search states.
#[derive(Default)]
pub(super) struct IsochroneBuffers {
    labels: Vec<Label>,
    /// The origin of each label.
    label_origins: Vec<u16>,
    edges: Vec<Edge>,
    queue: LabelQueue,
}

impl IsochroneBuffers {
    pub(super) fn clear(&mut self) {
        self.labels.clear();
        self.label_origins.clear();
        self.edges.clear();
        self.queue.clear();
    }

    pub(super) fn trim(&mut self) {
        self.labels.shrink_to(KEEP);
        self.label_origins.shrink_to(KEEP);
        self.edges.shrink_to(KEEP);
        self.queue.trim();
    }
}

/// The contours, and how far labels are kept for them.
struct Contours<'a> {
    all: &'a [AnalysisContour],
    reach: ContourReach,
    /// The least limit on each metric (infinite without one): a relaxation
    /// that leaves its edge within all three crosses no contour.
    least: Metrics,
}

impl<'a> Contours<'a> {
    fn new(all: &'a [AnalysisContour]) -> Self {
        let least = |metric| {
            all.iter()
                .filter(|contour| contour.metric == metric)
                .map(|contour| contour.limit)
                .fold(f64::INFINITY, f64::min)
        };
        Self {
            all,
            reach: ContourReach::of(all),
            least: Metrics {
                cost: least(ContourMetric::Cost),
                duration_s: least(ContourMetric::Duration),
                distance_m: least(ContourMetric::Distance),
            },
        }
    }

    #[inline]
    fn within(&self, at: Metrics) -> bool {
        self.reach.within(at.cost, at.duration_s, at.distance_m)
    }

    /// Where `contour` lies between `from` and `to`: the metric at `from`
    /// and the share of the way there, if it does.
    #[inline]
    fn crossing(contour: &AnalysisContour, from: Metrics, to: Metrics) -> Option<(f64, f64)> {
        let (start, end) = contour.metric.of(
            (from.cost, to.cost),
            (from.duration_s, to.duration_s),
            (from.distance_m, to.distance_m),
        );
        (start < contour.limit && contour.limit < end && end - start > f64::EPSILON).then(|| {
            let ratio = ((contour.limit - start) / (end - start)).clamp(0.0, 1.0);
            (start, ratio)
        })
    }

    /// Whether some contour lies between `from` and `to`.
    #[inline]
    fn any_crossing(&self, from: Metrics, to: Metrics) -> bool {
        let before_all = to.cost <= self.least.cost
            && to.duration_s <= self.least.duration_s
            && to.distance_m <= self.least.distance_m;
        !before_all
            && self
                .all
                .iter()
                .any(|contour| Self::crossing(contour, from, to).is_some())
    }
}

/// An expansion in progress.
struct Expansion<'a, 'g> {
    g: SearchGraph<'g>,
    q: &'a AnalysisQuery<'a>,
    automata: &'g ComplexAutomata,
    contours: Contours<'a>,
    seeding: IsochroneSeeding<'a>,
    state: &'a mut SearchState,
    crossings: Vec<BoundaryCrossing>,
    counters: AnalysisCounters,
}

/// Every edge reachable from the origin candidates within the largest
/// contour, plus the points where each contour crosses a relaxed edge.
/// `seeding` orders labels by cost or duration and gives each origin point
/// its origin and start offset.
///
/// In reverse: every edge from which some origin is reachable within the
/// largest contour, each at the least cost, duration and distance from its
/// start node to an origin. A label then covers its edge and the chain of
/// edges after it; it grows by prepending an in-edge of its edge's start
/// node, paying that edge, the turn onto the label's edge and its junction
/// delay, with restrictions checked on the chain (the backward automaton, as
/// the route search's backward side does). An origin point covers its edge
/// from the start up to the point, plus its approach cost; its access
/// stretch is the last travel of the trip, and its start offset is added as
/// time.
pub(crate) fn isochrone(
    graph: SearchGraph<'_>,
    state: &mut SearchState,
    query: &AnalysisQuery<'_>,
    origins: &[AnalysisPoint],
    contours: &[AnalysisContour],
    seeding: IsochroneSeeding<'_>,
) -> IsochroneOutcome {
    let mut search = Expansion {
        g: graph,
        q: query,
        automata: graph.complex_automata(query.profile_bit),
        contours: Contours::new(contours),
        seeding,
        state,
        crossings: Vec::new(),
        counters: AnalysisCounters::default(),
    };
    search
        .state
        .isochrone
        .queue
        .start(search.contours.reach.expected_key(seeding.by_duration));
    for (point, origin) in origins.iter().enumerate() {
        search.seed(point, origin);
    }
    let truncated = if seeding.reverse {
        search.run::<true>()
    } else {
        search.run::<false>()
    };
    let Expansion {
        state,
        crossings,
        counters,
        ..
    } = search;
    let edges = &state.isochrone.edges;
    let mut reached = Vec::with_capacity(edges.len());
    reached.extend(
        edges
            .iter()
            .filter(|edge| edge.reached)
            .map(|edge| ReachedEdge {
                edge: edge.edge,
                cost: edge.least.cost,
                duration_s: edge.least.duration_s,
                distance_m: edge.least.distance_m,
                origins: edge.origins,
            }),
    );
    IsochroneOutcome {
        reached,
        crossings,
        counters,
        truncated,
        edge_durations_s: Vec::new(),
    }
}

impl Expansion<'_, '_> {
    /// Labels an origin point's edge, traversed from the point on (up to it,
    /// in reverse).
    fn seed(&mut self, point: usize, origin: &AnalysisPoint) {
        let (edge_cost, edge_duration) = self.edge_values(origin.edge);
        if !edge_cost.is_finite() {
            return;
        }
        // A farther candidate starts at its approach cost. The approach is a
        // penalty, not travel, so time starts at zero (as in matrix rows),
        // or at the origin's start offset. A costed access stretch
        // (`crate::access`) is travel: time and distance start after it.
        let from = Metrics {
            cost: origin.approach,
            duration_s: self.seeding.offset_s(point) + origin.access.duration_s,
            distance_m: origin.access.distance_m,
        };
        let (covered, start_fraction, state) = if self.seeding.reverse {
            let covered = origin.fraction.clamp(0.0, 1.0);
            // A one-edge chain never holds a whole forbidden sequence.
            let (state, _) = self.automata.backward_step(&self.g, ROOT, origin.edge);
            (covered, covered, state)
        } else {
            let covered = (1.0 - origin.fraction).clamp(0.0, 1.0);
            let state = self.automata.forward_next(&self.g, ROOT, origin.edge);
            (covered, origin.fraction, state)
        };
        let length = f64::from(self.g.edge_length[origin.edge as usize]);
        let to = Metrics {
            cost: from.cost + edge_cost * covered,
            duration_s: from.duration_s + edge_duration * covered,
            distance_m: from.distance_m + length * covered,
        };
        let from_origin = self.seeding.origin(point);
        self.cross(origin.edge, start_fraction, from, to, from_origin);
        // A seed is labelled even beyond every contour (its successors are
        // then out of range too), but only reported when within one.
        let within = self.contours.within(to);
        self.label(origin.edge, NO_LABEL, to, state, from_origin, within);
    }

    /// Expands every label in order; returns whether the budget or a
    /// cancellation stopped it.
    fn run<const REVERSE: bool>(&mut self) -> bool {
        while let Some((index, label, edge, state)) = self.pop() {
            self.counters.settled_edge_count += 1;
            let origin = self.state.isochrone.label_origins[index as usize];
            if REVERSE {
                let node = self.g.edge_source(edge as usize);
                for (previous, _) in self.g.in_edges(node as usize) {
                    if self.visit() {
                        return true;
                    }
                    let Some((state, penalty)) = self.prepend(state, previous, edge) else {
                        continue;
                    };
                    let from = self.departure(previous);
                    self.relax::<true>(
                        (index, label, edge),
                        previous,
                        &from,
                        state,
                        penalty,
                        origin,
                    );
                }
            } else {
                let from = self.departure(edge);
                let node = self.g.edge_target[edge as usize] as usize;
                for next in self.g.first_out[node]..self.g.first_out[node + 1] {
                    if self.visit() {
                        return true;
                    }
                    let Some(penalty) = self.append(state, edge, next) else {
                        continue;
                    };
                    let state = self.automata.forward_next(&self.g, state, next);
                    self.relax::<false>((index, label, edge), next, &from, state, penalty, origin);
                }
            }
        }
        false
    }

    /// Counts an edge looked at; whether to stop there.
    #[inline]
    fn visit(&mut self) -> bool {
        self.counters.visited_edge_count += 1;
        let visited = self.counters.visited_edge_count;
        self.q
            .max_visited_edge_count
            .is_some_and(|max| visited > max)
            || self.q.cancellation.interrupted_at(visited)
    }

    /// The restriction cost of a path in `state` ending with `edge`
    /// continuing onto `next`: `None` when banned, else the SAR penalty of
    /// the restrictions it breaks. Isochrone seeds count as traversed.
    #[inline]
    fn append(&self, state: u32, edge: u32, next: u32) -> Option<f64> {
        let simple = self.g.simple_restricted(edge, next, self.q.profile_bit);
        match self.q.restriction_penalty {
            None => (!simple && !self.automata.forbids(state, next)).then_some(0.0),
            Some(penalty) => {
                let count = u32::from(simple) + self.automata.forbidden_count(state, next);
                Some(penalty * f64::from(count))
            }
        }
    }

    /// The backward restriction state of `previous` prepended to a chain in
    /// `state` that starts with `edge`, with the SAR penalty of the
    /// restrictions that completes; `None` when one bans it.
    #[inline]
    fn prepend(&self, state: u32, previous: u32, edge: u32) -> Option<(u32, f64)> {
        let simple = self.g.simple_restricted(previous, edge, self.q.profile_bit);
        match self.q.restriction_penalty {
            None if simple => None,
            None => self
                .automata
                .backward_prepend(&self.g, state, previous)
                .map(|state| (state, 0.0)),
            Some(penalty) => {
                let (state, complex) = self.automata.backward_step(&self.g, state, previous);
                Some((state, penalty * f64::from(u32::from(simple) + complex)))
            }
        }
    }

    /// What the turns out of `edge` read of it.
    #[inline]
    fn departure(&self, edge: u32) -> (TurnFrom, JunctionFrom) {
        (
            TurnFrom::edge(&*self.g, edge),
            JunctionFrom::edge(&self.g, &self.q.column, edge),
        )
    }

    /// The request's cost and duration of `edge`.
    #[inline]
    fn edge_values(&self, edge: u32) -> (f64, f64) {
        let (mut cost, duration) = self.q.column.values(edge);
        if !self.q.cost_overrides.is_empty()
            && let Some(own) = self.q.cost_overrides.get(&edge)
        {
            cost = *own;
        }
        (f64::from(cost), f64::from(duration))
    }

    /// Grows a label onto `edge` (after its edge, or before it in reverse),
    /// into restriction `state`. `first` is the first of
    /// the two edges.
    #[inline]
    fn relax<const REVERSE: bool>(
        &mut self,
        (index, label, label_edge): (u32, Label, u32),
        edge: u32,
        first: &(TurnFrom, JunctionFrom),
        state: u32,
        penalty: f64,
        origin: u16,
    ) {
        let (edge_cost, edge_duration) = self.edge_values(edge);
        if !edge_cost.is_finite() {
            return;
        }
        let (previous, next) = if REVERSE {
            (edge, label_edge)
        } else {
            (label_edge, edge)
        };
        // A SAR restriction penalty is paid at the junction, like the turn.
        let angle = first.0.turn(&*self.g, next);
        let turn = self
            .g
            .transition_cost(previous, next, first.0.cost(&*self.g, next, angle))
            + penalty;
        if !turn.is_finite() {
            return;
        }
        // The junction's time is spent between the two edges, as its turn
        // cost is.
        let from = Metrics {
            cost: label.at.cost + turn,
            duration_s: label.at.duration_s
                + first
                    .1
                    .delay_s(angle, f64::from(self.g.edge_length[next as usize]), || {
                        if REVERSE {
                            f64::from(self.q.column.duration(next))
                        } else {
                            edge_duration
                        }
                    }),
            distance_m: label.at.distance_m,
        };
        let to = Metrics {
            cost: label.at.cost + edge_cost + turn,
            duration_s: from.duration_s + edge_duration,
            distance_m: label.at.distance_m + f64::from(self.g.edge_length[edge as usize]),
        };
        if self.contours.any_crossing(from, to) {
            // Re-entering an edge already on this path is never an
            // improvement (it was reached cheaper), so it only matters when
            // it would record a second boundary crossing on that edge.
            if self.path_contains(index, edge) {
                return;
            }
            let start_fraction = if REVERSE { 1.0 } else { 0.0 };
            self.cross(edge, start_fraction, from, to, origin);
        }
        if self.contours.within(to) {
            self.label(edge, index, to, state, origin, true);
        }
    }

    /// Records where contours cross `edge`, traversed from `start_fraction`
    /// (at `from`) to its end, or in reverse back to its start (at `to`).
    #[cold]
    fn cross(&mut self, edge: u32, start_fraction: f64, from: Metrics, to: Metrics, origin: u16) {
        for (index, contour) in self.contours.all.iter().enumerate() {
            let Some((start_metric, ratio)) = Contours::crossing(contour, from, to) else {
                continue;
            };
            let end_fraction = if self.seeding.reverse {
                start_fraction * (1.0 - ratio)
            } else {
                start_fraction + (1.0 - start_fraction) * ratio
            };
            self.crossings.push(BoundaryCrossing {
                contour: index,
                edge,
                start_fraction,
                end_fraction,
                start_metric,
                origin,
            });
        }
    }

    /// Labels `edge` in restriction `state` unless its label there is at
    /// least as good, and records that it was reached, `within` a contour.
    #[inline]
    fn label(&mut self, edge: u32, pred: u32, at: Metrics, state: u32, origin: u16, within: bool) {
        let label = self.state.isochrone.labels.len() as u32;
        let slot = self.state.edge_label.get_mut(edge);
        if *slot == NO_LABEL {
            *slot = self.state.isochrone.edges.len() as u32;
            self.state.touched.push(edge);
            self.state.isochrone.edges.push(Edge {
                least: Metrics {
                    cost: f64::INFINITY,
                    duration_s: f64::INFINITY,
                    distance_m: f64::INFINITY,
                },
                label_cost: f64::INFINITY,
                label: NO_LABEL,
                first_label: label,
                edge,
                origins: [0; 3],
                reached: false,
            });
        }
        let record = *slot;
        let IsochroneBuffers {
            labels,
            label_origins,
            edges,
            queue,
        } = &mut self.state.isochrone;
        let reached = &mut edges[record as usize];
        if within {
            reached.reach(at, origin);
        }
        let existing = if state == ROOT {
            reached.label
        } else {
            self.state.edge_extra.get(edge, state)
        };
        if existing != NO_LABEL {
            // Ordered by time, paths that tie on time keep the cheaper one,
            // so that which of them is labelled first does not decide what
            // cost and distance contours measure.
            let dominated = if self.seeding.by_duration {
                let existing = &labels[existing as usize].at;
                faster_or_tied_cheaper(
                    (existing.duration_s, existing.cost),
                    (at.duration_s, at.cost),
                )
            } else if state == ROOT {
                reached.label_cost <= at.cost
            } else {
                labels[existing as usize].at.cost <= at.cost
            };
            if dominated {
                return;
            }
        }
        if state == ROOT {
            reached.label = label;
            reached.label_cost = at.cost;
        } else {
            self.state.edge_extra.set(edge, state, label);
            self.state.analysis_label_states.insert(label, state);
        }
        labels.push(Label { record, pred, at });
        label_origins.push(origin);
        queue.push(self.seeding.key(at.cost, at.duration_s));
    }

    /// Whether `label`'s path traverses `edge`. Labels are made after their
    /// predecessors, so the walk ends at the first label on the edge.
    fn path_contains(&self, label: u32, edge: u32) -> bool {
        let record = self.state.edge_label.get(edge);
        if record == NO_LABEL {
            return false;
        }
        let buffers = &self.state.isochrone;
        let first = buffers.edges[record as usize].first_label;
        let mut current = label;
        while current != NO_LABEL && current >= first {
            let label = &buffers.labels[current as usize];
            if label.record == record {
                return true;
            }
            current = label.pred;
        }
        false
    }

    /// The next label to expand, with its index, edge and restriction state,
    /// passing over those a better label replaced.
    #[inline]
    fn pop(&mut self) -> Option<(u32, Label, u32, u32)> {
        loop {
            loop {
                self.read_ahead();
                let Some(queued) = self.state.isochrone.queue.pop() else {
                    break;
                };
                let index = queued.label;
                let label = self.state.isochrone.labels[index as usize];
                let edge = &self.state.isochrone.edges[label.record as usize];
                if edge.label == index {
                    return Some((index, label, edge.edge, ROOT));
                }
                if let Some(state) = self.extra_state(index, edge.edge) {
                    return Some((index, label, edge.edge, state));
                }
            }
            if !self.next_bucket() {
                return None;
            }
        }
    }

    /// Reads what expanding the queue's next labels will, when it begins a
    /// run of them. Each step's reads don't depend on each other, so the
    /// processor waits for their cache misses together; read as the labels
    /// are expanded, each miss is waited for by itself.
    #[inline]
    fn read_ahead(&mut self) {
        let IsochroneBuffers {
            labels,
            edges,
            queue,
            ..
        } = &mut self.state.isochrone;
        if let Some(run) = queue.next_run() {
            let slots = &self.state.edge_label;
            read_run(
                &self.g,
                self.q,
                self.seeding.reverse,
                (labels, edges, slots),
                run,
            );
        }
    }

    /// The restriction state other than the root in which `label` is
    /// `edge`'s label, if it is.
    #[inline]
    fn extra_state(&self, label: u32, edge: u32) -> Option<u32> {
        if self.state.analysis_label_states.is_empty() {
            return None;
        }
        let state = *self.state.analysis_label_states.get(&label)?;
        (self.state.edge_extra.get(edge, state) == label).then_some(state)
    }

    /// Moves the queue on to its next bucket; false when no label is left.
    fn next_bucket(&mut self) -> bool {
        let IsochroneBuffers {
            labels,
            edges,
            queue,
            ..
        } = &mut self.state.isochrone;
        let states = &self.state.analysis_label_states;
        let seeding = &self.seeding;
        queue
            .next_bucket(|index| {
                let label = &labels[index as usize];
                let live = edges[label.record as usize].label == index
                    || (!states.is_empty() && states.contains_key(&index));
                live.then(|| seeding.key(label.at.cost, label.at.duration_s))
            })
            .is_some()
    }
}

impl Edge {
    /// Keeps the least of each metric and the origin it came from; on a tie,
    /// the lowest origin.
    #[inline]
    fn reach(&mut self, at: Metrics, origin: u16) {
        let first = !self.reached;
        self.reached = true;
        for (index, (kept, value)) in [
            (&mut self.least.cost, at.cost),
            (&mut self.least.duration_s, at.duration_s),
            (&mut self.least.distance_m, at.distance_m),
        ]
        .into_iter()
        .enumerate()
        {
            if first || value < *kept || (value == *kept && origin < self.origins[index]) {
                *kept = value;
                self.origins[index] = origin;
            }
        }
    }
}

/// See [`Expansion::read_ahead`].
fn read_run(
    g: &SearchGraph<'_>,
    q: &AnalysisQuery<'_>,
    reverse: bool,
    (labels, records, slots): (&[Label], &[Edge], &PagedSlots<u32>),
    run: &[Queued],
) {
    let mut ids = [0u32; RUN];
    let ids = &mut ids[..run.len()];
    for (record, queued) in ids.iter_mut().zip(run) {
        *record = labels[queued.label as usize].record;
    }
    for id in &mut *ids {
        let edge = records[*id as usize].edge;
        *id = edge;
    }
    let mut read = 0u32;
    for id in &*ids {
        let edge = *id as usize;
        read ^= g.edge_shared_info[edge]
            ^ g.edge_twin[edge]
            ^ g.edge_length[edge].to_bits()
            ^ u32::from(g.heading_start[edge])
            ^ u32::from(g.edge_flags[edge])
            ^ u32::from(g.road_rank[edge])
            ^ u32::from(g.edge_junction[edge])
            ^ q.column.values(*id).1.to_bits();
    }
    for id in &mut *ids {
        *id = if reverse {
            g.edge_source(*id as usize)
        } else {
            g.edge_target[*id as usize]
        };
    }
    // The first edge out of each node: the others are beside it, and so are
    // most edges into the node, as twins of those out of it.
    for id in &mut *ids {
        *id = g.first_out[*id as usize].min(g.edge_count as u32 - 1);
    }
    for id in &mut *ids {
        let edge = *id as usize;
        read ^= q.column.values(*id).0.to_bits()
            ^ g.edge_shared_info[edge]
            ^ g.edge_target[edge]
            ^ g.edge_length[edge].to_bits()
            ^ u32::from(g.heading_start[edge])
            ^ u32::from(g.edge_flags[edge])
            ^ u32::from(g.road_rank[edge]);
        *id = slots.get(*id);
    }
    for id in ids {
        if let Some(record) = records.get(*id as usize) {
            read ^= record.label;
        }
    }
    std::hint::black_box(read);
}
