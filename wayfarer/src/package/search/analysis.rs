//! One-to-many (matrix row), many-to-one (backward matrix row) and bounded
//! one-to-all (isochrone) Dijkstra over the routing package.
//!
//! Semantics follow the former tile-backed matrix and isochrone expansions
//! (and `crate::reference` writes them out as the parity oracle): one label
//! per directed edge and complex-restriction state (see
//! `package::restrictions`), partially traversed seed edges (always part of
//! the path), turn costs between consecutive edges, simple and complex
//! restrictions, matrix destinations finished when the source node of a
//! destination edge is settled (never onto an edge already on the path).
//! Isochrones pay a U-turn onto the opposing edge like any turn, as routes
//! do (the tile-backed expansion banned it). Per-edge
//! block/avoid/multiplier options are exact cost overrides on the precomputed
//! column, as for routes. Two deliberate differences:
//!
//! - A matrix row keeps searching until every target's best finish is proven
//!   optimal (the popped cost reaches it), where the tile-backed expansion
//!   stopped at each target's *first* finish. Results are exact shortest
//!   paths, so a cell can be cheaper, never more expensive.
//! - Loop checks on expansion are dropped: with one label per edge and state
//!   and non-negative costs, an edge already on the settled path is only
//!   relabelled in another restriction state, where a complex restriction
//!   made the loop necessary.

use std::collections::BinaryHeap;

use super::{HeapEntry, NO_LABEL, SEED_TRAVERSED_FRACTION_EPSILON, SearchState, tie_window};
use crate::access::AccessTotals;
use crate::costing::{CostingPolicy, EdgeCostDecision};
use crate::package::SearchGraph;
use crate::package::cch::{EXACT_GATE_NODES, GatedPotential, OwnMetric, PotentialScratch};
use crate::package::columns::CostColumn;
use crate::package::restrictions::{ComplexAutomata, ROOT};
use crate::package::search::gates::{DiscountGate, discount_gates, gate_limit};
use crate::types::{MobilityProfile, RouteOptions};
use rustc_hash::FxHashMap;

/// Above this many open target nodes a matrix row runs plain Dijkstra until
/// enough targets are settled: each bound costs a pass over every target.
const MAX_POTENTIAL_TARGET_NODES: usize = 8;
/// Open target nodes up to which a matrix row bounds with CCH potentials
/// (one elimination-tree query for all of them);
/// [`crate::debug::cch_row_targets`] overrides it.
fn cch_max_target_nodes() -> usize {
    crate::debug::cch_row_targets().unwrap_or(MAX_POTENTIAL_TARGET_NODES)
}

/// Lower bound on the cost from a node to the closest of a set of target
/// nodes: CCH potentials towards every open target at once, with the
/// request's discount gates (see `gates`), or none.
enum TargetPotential<'g> {
    /// No goal direction: plain Dijkstra.
    None,
    /// CCH potentials (`package::cch`), towards every open target at once.
    Cch(GatedPotential<'g>),
}

impl TargetPotential<'_> {
    #[inline]
    fn bound(&self, node: u32) -> f64 {
        match self {
            Self::None => 0.0,
            Self::Cch(potential) => potential.get(node),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct AnalysisLabel {
    edge: u32,
    pred: u32,
    cost: f64,
    duration_s: f64,
    distance_m: f64,
}

/// A correlated start or end point on a compact edge.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AnalysisPoint {
    pub edge: u32,
    pub fraction: f64,
    /// Approach cost of the candidate (see `search::approach_costs`): in its
    /// seed or finish, never in a reported cost.
    pub approach: f64,
    /// The candidate's costed access stretch (`crate::access`), which
    /// reported totals include; zero without one.
    pub access: AccessTotals,
}

impl AnalysisPoint {
    /// The points of one endpoint's candidates on compact edges `edges`.
    pub(crate) fn of_candidates(
        candidates: &[crate::types::CorrelatedLocation],
        edges: impl IntoIterator<Item = u32>,
    ) -> Vec<Self> {
        candidates
            .iter()
            .zip(edges)
            .zip(super::approach_costs(candidates))
            .map(|((candidate, edge), approach)| Self {
                edge,
                fraction: candidate.fraction_along_edge,
                approach,
                access: AccessTotals::of(candidate),
            })
            .collect()
    }

    /// The points of several endpoints' candidates on compact edges `edges`,
    /// `targets[i]` being candidate `i`'s endpoint: approach costs are
    /// relative to the nearest candidate of the same endpoint.
    pub(crate) fn of_targets(
        candidates: &[crate::types::CorrelatedLocation],
        targets: &[usize],
        edges: impl IntoIterator<Item = u32>,
    ) -> Vec<Self> {
        candidates
            .iter()
            .zip(edges)
            .zip(super::approach_costs_by_target(candidates, targets))
            .map(|((candidate, edge), approach)| Self {
                edge,
                fraction: candidate.fraction_along_edge,
                approach,
                access: AccessTotals::of(candidate),
            })
            .collect()
    }
}

pub(crate) struct AnalysisQuery<'c> {
    pub column: CostColumn<'c>,
    pub profile_bit: u16,
    pub max_visited_edge_count: Option<usize>,
    /// Stops each search like the budget; the request reports `Cancelled`.
    pub cancellation: &'c crate::RouteCancellation,
    /// Exact request costs for the edges named by block/avoid/multiplier
    /// options (see [`request_cost_overrides`]); every other edge keeps its
    /// column cost.
    pub cost_overrides: FxHashMap<u32, f32>,
    /// Edges the overrides make cheaper than the column: gates of the
    /// potentials (see `gates`).
    pub gates: Vec<DiscountGate>,
    /// The SAR `turn_restrictions` penalty per violated restriction (`None`:
    /// restrictions ban; see `SearchQuery::restriction_penalty`).
    pub restriction_penalty: Option<f64>,
    /// The query's own costs customized (`SearchQuery::request_metric`).
    pub request_metric: Option<std::sync::Arc<OwnMetric>>,
}

impl AnalysisQuery<'_> {
    /// The request's cost of `edge`: its override, else the column cost.
    #[inline]
    pub(crate) fn edge_cost(&self, _graph: SearchGraph<'_>, edge: u32) -> f32 {
        let base = self.column.cost(edge);
        if self.cost_overrides.is_empty() {
            return base;
        }
        self.cost_overrides.get(&edge).copied().unwrap_or(base)
    }
}

/// Exact request-specific costs for every compact edge named by the request's
/// block/avoid/multiplier options, computed with the request's own costing
/// policy from the package's raw costing inputs (`CostingPolicy` over the
/// stored attributes and conditional tags), so they equal the road graph
/// record's costing edge for edge. Blocked or inaccessible edges cost
/// infinity. Shared by routes, matrices and isochrones.
pub(crate) fn request_cost_overrides(
    graph: SearchGraph<'_>,
    options: &RouteOptions,
    costing: &CostingPolicy<'_>,
    profile: MobilityProfile,
) -> FxHashMap<u32, f32> {
    let edge_ids = options
        .blocked_edge_ids
        .iter()
        .chain(options.avoided_edge_ids.iter())
        .chain(options.edge_cost_multipliers.keys())
        .copied()
        .chain(
            options
                .blocked_edge_ranges
                .iter()
                .map(|range| range.edge_id),
        )
        .chain(
            options
                .avoided_edge_ranges
                .iter()
                .map(|range| range.edge_id),
        )
        .chain(
            options
                .edge_cost_multiplier_ranges
                .iter()
                .map(|range| range.edge_id),
        )
        .chain(duration_changing_edge_ids(options));
    let mut overrides = FxHashMap::default();
    for edge_id in edge_ids {
        let Some(edge) = graph.edge_for_id(edge_id) else {
            continue;
        };
        if overrides.contains_key(&edge) {
            continue;
        }
        overrides.insert(edge, request_edge_cost(graph, costing, profile, edge));
    }
    overrides
}

/// Edges whose duration the request may change: speed overrides, discounts
/// (multipliers below 1) and opened edges. Slow-go multipliers, blocks and
/// avoidances change costs only.
fn duration_changing_edge_ids(options: &RouteOptions) -> impl Iterator<Item = u64> + '_ {
    options
        .edge_speed_overrides
        .keys()
        .copied()
        .chain(
            options
                .edge_speed_override_ranges
                .iter()
                .map(|range| range.edge_id),
        )
        .chain(options.opened_edge_ids.iter().copied())
        .chain(
            options
                .edge_cost_multipliers
                .iter()
                .filter(|(_, multiplier)| **multiplier < 1.0)
                .map(|(edge_id, _)| *edge_id),
        )
        .chain(
            options
                .edge_cost_multiplier_ranges
                .iter()
                .filter(|range| range.multiplier < 1.0)
                .map(|range| range.edge_id),
        )
}

/// The request's duration overrides: conditional tags at its evaluation time
/// (see [`conditional_overrides`], which also fills their cost overrides),
/// then every edge whose duration a speed override, a discount or an opening
/// changes, costed by the request's own policy. Without such options and
/// conditional tags it is empty, so the column's durations stand.
pub(crate) fn request_duration_overrides(
    graph: SearchGraph<'_>,
    column: CostColumn<'_>,
    options: &RouteOptions,
    costing: &CostingPolicy<'_>,
    profile: MobilityProfile,
    cost_overrides: &mut FxHashMap<u32, f32>,
) -> FxHashMap<u32, f32> {
    let mut durations =
        conditional_overrides(graph, column, options, costing, profile, cost_overrides);
    for edge_id in duration_changing_edge_ids(options) {
        let Some(edge) = graph.edge_for_id(edge_id) else {
            continue;
        };
        if let EdgeCostDecision::Allowed(costed) = graph.edge_cost_decision(
            costing,
            edge,
            graph.profile_bit(profile),
            profile.mobility_mode_mask(),
        ) {
            durations.insert(edge, costed.duration_s as f32);
        }
    }
    durations
}

/// Conditional tags at the request's evaluation time as sparse overrides:
/// request columns ignore them (see `package::columns`), so each edge that
/// carries them is costed here with the request's policy, tags included, and
/// its cost (unless `cost_overrides` already has it, costed the same way)
/// and duration override the column's where they differ. Returns the
/// duration overrides; none without an evaluation time.
pub(crate) fn conditional_overrides(
    graph: SearchGraph<'_>,
    column: CostColumn<'_>,
    options: &RouteOptions,
    costing: &CostingPolicy<'_>,
    profile: MobilityProfile,
    cost_overrides: &mut FxHashMap<u32, f32>,
) -> FxHashMap<u32, f32> {
    let mut durations = FxHashMap::default();
    if options.costing.conditional_restriction_eval_at_ms.is_none() {
        return durations;
    }
    for edge in graph.conditional_edges {
        let (cost, duration) = match graph.edge_cost_decision(
            costing,
            *edge,
            graph.profile_bit(profile),
            profile.mobility_mode_mask(),
        ) {
            EdgeCostDecision::Allowed(costed) => (costed.cost as f32, costed.duration_s as f32),
            EdgeCostDecision::Blocked | EdgeCostDecision::NotAccessible => {
                (f32::INFINITY, f32::INFINITY)
            }
        };
        if cost.to_bits() != column.cost(*edge).to_bits() {
            cost_overrides.entry(*edge).or_insert(cost);
        }
        if duration.to_bits() != column.duration(*edge).to_bits() {
            durations.insert(*edge, duration);
        }
    }
    durations
}

/// The request's cost of compact edge `edge` (infinity when blocked or
/// inaccessible).
pub(crate) fn request_edge_cost(
    graph: SearchGraph<'_>,
    costing: &CostingPolicy<'_>,
    profile: MobilityProfile,
    edge: u32,
) -> f32 {
    match graph.edge_cost_decision(
        costing,
        edge,
        graph.profile_bit(profile),
        profile.mobility_mode_mask(),
    ) {
        EdgeCostDecision::Allowed(costed) => costed.cost as f32,
        EdgeCostDecision::Blocked | EdgeCostDecision::NotAccessible => f32::INFINITY,
    }
}

/// The compact edge of edge `edge_id`, if the package holds it. Builds the
/// edge id lookup on first use: for edge ids a request names.
pub(crate) fn resolve_edge_id(graph: SearchGraph<'_>, edge_id: u64) -> Option<u32> {
    graph.edge_for_id(edge_id)
}

/// The compact edge of a correlated location: the one correlation recorded
/// when it is this package's edge with the location's id, else through the
/// lookup ([`resolve_edge_id`]).
pub(crate) fn resolve_location(
    graph: SearchGraph<'_>,
    location: &crate::types::CorrelatedLocation,
) -> Option<u32> {
    graph.edge_for_id_hinted(location.compact_edge.0, location.edge_id)
}

/// Split edges of a dynamic overlay leave the static graph: each gets an
/// infinite override, and its usable fragments are costed per unit fraction
/// by the request's own policy, which carries the partial-block multiplier.
/// Returns that per-fraction cost for every split edge the graph holds.
pub(crate) fn overlay_split_costs(
    graph: SearchGraph<'_>,
    overlay: &crate::types::RouteDynamicOverlay,
    costing: &CostingPolicy<'_>,
    profile: MobilityProfile,
    overrides: &mut FxHashMap<u32, f32>,
) -> FxHashMap<u32, f32> {
    let mut split_cost = FxHashMap::default();
    for split in &overlay.split_edge_ranges {
        let Some(edge) = resolve_edge_id(graph, split.edge_id) else {
            continue;
        };
        split_cost.insert(edge, request_edge_cost(graph, costing, profile, edge));
        overrides.insert(edge, f32::INFINITY);
    }
    split_cost
}

/// Goal-direction bounds that stay admissible and consistent under
/// per-request overrides (see [`override_bounds`]).
pub(crate) struct OverrideBounds {
    /// The column's straight-line factor, lowered for the overrides.
    pub heuristic_cost_per_m: f64,
    /// Edges the request makes cheaper than the column, bounded through
    /// gates (see `gates`); empty in the fallback.
    pub gates: Vec<DiscountGate>,
    /// Whether the request needed the fallback (too many gates): only the
    /// straight-line factor, scaled, bounds it then.
    fallback: bool,
}

impl OverrideBounds {
    /// Whether the request needed the fallback.
    pub(crate) fn fell_back(&self) -> bool {
        self.fallback
    }

    /// Whether `searches` searches (a matrix's cells) under these bounds
    /// should bound with the request's own costs customized
    /// ([`super::request_metric`]) instead: when the gates have more nodes
    /// on a side than the potentials take exactly
    /// ([`EXACT_GATE_NODES`]) or fell back, the bounds get weak and each
    /// search floods, so one customization (0.1-0.3 s on a region) pays for
    /// itself over [`REQUEST_METRIC_MIN_SEARCHES`] searches.
    pub(crate) fn wants_request_metric(&self, searches: usize) -> bool {
        if searches < REQUEST_METRIC_MIN_SEARCHES {
            return false;
        }
        if self.fallback {
            return true;
        }
        let side = |node: fn(&DiscountGate) -> u32| {
            let mut nodes = self.gates.iter().map(node).collect::<Vec<_>>();
            nodes.sort_unstable();
            nodes.dedup();
            nodes.len()
        };
        side(|gate| gate.source) > EXACT_GATE_NODES || side(|gate| gate.target) > EXACT_GATE_NODES
    }
}

/// The least number of searches that customize a request metric (see
/// [`OverrideBounds::wants_request_metric`]).
pub(crate) const REQUEST_METRIC_MIN_SEARCHES: usize = 100;

/// Goal-direction bounds that stay admissible and consistent under
/// `overrides` and a patch's split fragment costs (`split_cost`).
///
/// Every edge they make cheaper than its column cost, or usable where the
/// column is not, becomes a discount gate (`gates`): the potentials stay at
/// scale 1 and searches add the gates' terms, so a route that does not use a
/// discount searches as without it. The straight-line factor drops to the
/// least cost per metre of those edges.
///
/// With more than `gates::MAX_GATE_NODES` gate nodes on a side (a whole
/// region discounted), the fallback: with `r = min override / column cost`
/// over the edges an override lowers, every path costs at least `r` times its
/// column cost, so the straight-line factor is scaled by `r`; an edge the
/// column cannot use lowers the factor to that edge's cost per metre. (The
/// route searches' potentials scale the same way, see
/// `search::potential_plan`.)
pub(crate) fn override_bounds(
    graph: SearchGraph<'_>,
    column: CostColumn<'_>,
    overrides: &FxHashMap<u32, f32>,
    split_cost: &FxHashMap<u32, f32>,
) -> OverrideBounds {
    override_bounds_with_limit(graph, column, overrides, split_cost, gate_limit())
}

/// [`override_bounds`] with at most `max_gate_nodes` gate nodes per side.
pub(crate) fn override_bounds_with_limit(
    graph: SearchGraph<'_>,
    column: CostColumn<'_>,
    overrides: &FxHashMap<u32, f32>,
    split_cost: &FxHashMap<u32, f32>,
    max_gate_nodes: usize,
) -> OverrideBounds {
    /// Safety margin on the scale against rounding in f32 weights.
    const MARGIN: f64 = 1.0 - 1e-6;
    let span = |edge: u32| {
        let index = edge as usize;
        f64::from(graph.edge_length[index]).max(crate::package::chord_m(
            graph.xyz(graph.edge_source(index)),
            graph.xyz(graph.edge_target[index]),
        ))
    };
    if let Some(gates) = discount_gates(graph, column, overrides, split_cost, max_gate_nodes) {
        let mut heuristic_cost_per_m = column.heuristic_cost_per_m;
        for gate in &gates {
            let span = span(gate.edge);
            if span > 0.0 {
                heuristic_cost_per_m = heuristic_cost_per_m.min(gate.cost / span * 0.999);
            }
        }
        // Every edge also costs at least the least ratio times its column
        // cost when the column can use every gate.
        let ratio = gates.iter().map(|gate| gate.ratio).fold(1.0, f64::min);
        if ratio > 0.0 {
            heuristic_cost_per_m =
                heuristic_cost_per_m.max(column.heuristic_cost_per_m * ratio * MARGIN);
        }
        return OverrideBounds {
            heuristic_cost_per_m,
            gates,
            fallback: false,
        };
    }
    let mut heuristic_cost_per_m = column.heuristic_cost_per_m;
    let mut ratio = 1.0f64;
    for (edge, cost) in overrides.iter().chain(split_cost) {
        let base = column.cost(*edge);
        if !cost.is_finite() || *cost >= base {
            continue;
        }
        if base.is_finite() {
            if base > 0.0 {
                ratio = ratio.min(f64::from(*cost) / f64::from(base) * MARGIN);
            }
        } else {
            let span = span(*edge);
            if span > 0.0 {
                heuristic_cost_per_m = heuristic_cost_per_m.min(f64::from(*cost) / span * 0.999);
            }
        }
    }
    OverrideBounds {
        heuristic_cost_per_m: heuristic_cost_per_m * ratio.max(0.0),
        gates: Vec::new(),
        fallback: true,
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct AnalysisCounters {
    pub visited_edge_count: usize,
    pub settled_edge_count: usize,
}

/// A destination candidate of matrix target `target`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct MatrixTargetCandidate {
    pub target: usize,
    pub point: AnalysisPoint,
}

#[derive(Debug, Clone)]
pub(crate) struct AnalysisPath {
    /// Compact edges in order: the origin edge first, the destination edge last.
    pub edges: Vec<u32>,
    pub cost: f64,
    pub distance_m: f64,
    pub duration_s: f64,
}

impl AnalysisPath {
    /// The path with its endpoints' costed access stretches added to its
    /// totals (`crate::access`).
    pub(crate) fn with_access(mut self, origin: AccessTotals, destination: AccessTotals) -> Self {
        let access = origin.plus(destination);
        self.cost += access.cost;
        self.duration_s += access.duration_s;
        self.distance_m += access.distance_m;
        self
    }
}

#[derive(Debug)]
pub(crate) struct MatrixRow {
    /// One slot per target index.
    pub paths: Vec<Option<AnalysisPath>>,
    pub counters: AnalysisCounters,
    pub budget_exceeded: bool,
    /// When the row stopped early (`stop_after`): each target it left open,
    /// with a lower bound on its path's cost. Those targets have no path in
    /// `paths`, found or not.
    pub open_bounds: Vec<(usize, f64)>,
    /// When the row stopped at its cut-off ([`RowDetail::limit`]): the
    /// targets it left open, whose paths (if any) are all beyond it. They
    /// have no path in `paths`.
    pub limited: Vec<usize>,
    /// When the row stopped at its cost cap: the open targets it could not
    /// rule out, to be searched as cells. They have no path in `paths`.
    pub left: Vec<usize>,
}

/// The outcome of one matrix cell searched on its own.
#[derive(Debug)]
pub(crate) struct MatrixCell {
    pub path: Option<AnalysisPath>,
    pub counters: AnalysisCounters,
    pub budget_exceeded: bool,
}

/// One isochrone contour: a limit on cost, duration or distance.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AnalysisContour {
    pub limit: f64,
    pub metric: ContourMetric,
}

/// What an isochrone contour limits. Labels are ordered by cost whatever
/// the metric: a duration or distance is the one along the cheapest path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ContourMetric {
    Cost,
    Duration,
    Distance,
}

impl ContourMetric {
    /// This metric's value among a label's three.
    pub(crate) fn of<T>(self, cost: T, duration_s: T, distance_m: T) -> T {
        match self {
            Self::Cost => cost,
            Self::Duration => duration_s,
            Self::Distance => distance_m,
        }
    }
}

/// How far an isochrone's contours reach, per metric (0: no contour).
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ContourReach {
    cost: f64,
    duration_s: f64,
    distance_m: f64,
}

impl ContourReach {
    pub(crate) fn of(contours: &[AnalysisContour]) -> Self {
        let max = |metric| {
            contours
                .iter()
                .filter(|contour| contour.metric == metric)
                .map(|contour| contour.limit)
                .fold(0.0, f64::max)
        };
        Self {
            cost: max(ContourMetric::Cost),
            duration_s: max(ContourMetric::Duration),
            distance_m: max(ContourMetric::Distance),
        }
    }

    /// Whether a label at these metrics is within some contour.
    pub(crate) fn within(&self, cost: f64, duration_s: f64, distance_m: f64) -> bool {
        (self.cost > 0.0 && cost <= self.cost)
            || (self.duration_s > 0.0 && duration_s <= self.duration_s)
            || (self.distance_m > 0.0 && distance_m <= self.distance_m)
    }
}

/// An edge reached within some contour, with the least cost, the least
/// duration and the least distance at its end over every relaxation that
/// reached it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ReachedEdge {
    pub edge: u32,
    pub cost: f64,
    pub duration_s: f64,
    pub distance_m: f64,
    /// The origin each of the least cost, duration and distance came from
    /// (see [`IsochroneSeeding`]); on a tie, the lowest origin.
    pub origins: [u16; 3],
}

impl ReachedEdge {
    /// Keeps the least of each metric of `other` too, with its origin.
    pub(crate) fn merge_edge(&mut self, other: &ReachedEdge) {
        for (index, (kept, value)) in [
            (&mut self.cost, other.cost),
            (&mut self.duration_s, other.duration_s),
            (&mut self.distance_m, other.distance_m),
        ]
        .into_iter()
        .enumerate()
        {
            let origin = other.origins[index];
            if value < *kept || (value == *kept && origin < self.origins[index]) {
                *kept = value;
                self.origins[index] = origin;
            }
        }
    }

    /// Keeps the least of each metric and the origin it came from.
    pub(crate) fn merge(&mut self, (cost, duration_s, distance_m): (f64, f64, f64), origin: u16) {
        for (index, (kept, value)) in [
            (&mut self.cost, cost),
            (&mut self.duration_s, duration_s),
            (&mut self.distance_m, distance_m),
        ]
        .into_iter()
        .enumerate()
        {
            if value < *kept || (value == *kept && origin < self.origins[index]) {
                *kept = value;
                self.origins[index] = origin;
            }
        }
    }
}

/// How an isochrone orders its labels and where its origins start.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct IsochroneSeeding<'a> {
    /// Order and dominate labels by duration (fastest-time contours)
    /// instead of by cost; cost then rides along, as duration does by
    /// default.
    pub by_duration: bool,
    /// The origin of each origin point (empty: every point is origin 0).
    pub origin_of: &'a [usize],
    /// Each origin's start offset in seconds, by origin (empty: none).
    pub offsets_s: &'a [f64],
    /// Expand towards the origins (a reverse isochrone): labels grow by
    /// prepending in-edges and carry the cost from their edge's start to an
    /// origin (see [`reverse_isochrone`]).
    pub reverse: bool,
}

impl IsochroneSeeding<'_> {
    /// The origin of origin point `point`.
    pub(crate) fn origin(&self, point: usize) -> u16 {
        self.origin_of.get(point).map_or(0, |origin| *origin as u16)
    }

    /// The start offset of origin point `point`, in seconds.
    pub(crate) fn offset_s(&self, point: usize) -> f64 {
        self.origin_of
            .get(point)
            .and_then(|origin| self.offsets_s.get(*origin))
            .copied()
            .unwrap_or(0.0)
    }

    /// The queue priority (and dominance key) of a label.
    #[inline]
    pub(crate) fn key(&self, cost: f64, duration_s: f64) -> f64 {
        if self.by_duration { duration_s } else { cost }
    }
}

/// Where contour `contour` crosses a relaxed edge: the edge is reached from
/// `start_fraction` (at `start_metric`) up to `end_fraction`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct BoundaryCrossing {
    pub contour: usize,
    pub edge: u32,
    pub start_fraction: f64,
    pub end_fraction: f64,
    pub start_metric: f64,
    /// The origin of the label that crossed.
    pub origin: u16,
}

#[derive(Debug, Default)]
pub(crate) struct IsochroneOutcome {
    pub reached: Vec<ReachedEdge>,
    pub crossings: Vec<BoundaryCrossing>,
    pub counters: AnalysisCounters,
    /// The search stopped at `max_visited_edge_count`.
    pub truncated: bool,
    /// When asked for (travel-time rasters), each reached edge's whole
    /// duration as the search priced it, parallel to `reached`; else empty.
    pub edge_durations_s: Vec<f32>,
}

struct Finish {
    label: u32,
    candidate: usize,
    cost: f64,
    /// The junction delay of turning onto the destination edge.
    junction_s: f64,
}

struct Expansion<'a, 'g> {
    g: SearchGraph<'g>,
    q: &'a AnalysisQuery<'a>,
    automata: &'g ComplexAutomata,
    state: &'a mut SearchState,
    seq: u32,
    /// A matrix row's cut-off (see [`RowLimit`]), or none.
    limit: Option<RowLimit>,
    /// With a cut-off: the heap entries whose label is within it. Durations
    /// and distances only grow along a path, so once none is left (and the
    /// label being expanded is beyond it too), no path still to be found is
    /// within the cut-off.
    within_queued: usize,
    /// With a cut-off: per label (from `first_label`), whether it was within
    /// it when queued, which `within_queued` counted.
    within_flags: Vec<bool>,
    first_label: u32,
    /// Whether the next label pushed is within the cut-off.
    pending_within: bool,
}

impl Expansion<'_, '_> {
    #[inline]
    fn cost(&self, edge: u32) -> f64 {
        f64::from(self.q.edge_cost(self.g, edge))
    }

    #[inline]
    fn duration(&self, edge: u32) -> f64 {
        f64::from(self.q.column.duration(edge))
    }

    /// The junction delay added to durations where `turn_cost` is added to
    /// costs (`SearchGraph::junction_delay`).
    #[inline]
    fn junction_delay(&self, previous: u32, next: u32) -> f64 {
        self.g.junction_delay(&self.q.column, previous, next)
    }

    /// The forward restriction state of label `index`. Labels are kept
    /// small: only states other than the root are stored, by label, and
    /// only labels on edges inside some forbidden sequence can have one.
    #[inline]
    fn label_state(&self, index: u32) -> u32 {
        let states = &self.state.analysis_label_states;
        if states.is_empty()
            || !self
                .automata
                .has_states(self.state.analysis_labels[index as usize].edge)
        {
            return ROOT;
        }
        states.get(&index).copied().unwrap_or(ROOT)
    }

    /// The restriction state of a path in `state` that traverses `edge`.
    #[inline]
    fn next_state(&self, state: u32, edge: u32) -> u32 {
        self.automata.forward_next(&self.g, state, edge)
    }

    /// Labels `edge` in restriction `state` if `cost` improves on its
    /// current label there, queued at `priority`; returns whether it did.
    fn push(
        &mut self,
        edge: u32,
        pred: u32,
        cost: f64,
        duration_s: f64,
        distance_m: f64,
        priority: f64,
        state: u32,
    ) -> bool {
        self.push_by(
            edge, pred, cost, duration_s, distance_m, priority, state, false,
        )
    }

    /// [`Self::push`], dominated by duration instead of cost when
    /// `by_duration` (fastest-time isochrones).
    #[inline]
    fn push_by(
        &mut self,
        edge: u32,
        pred: u32,
        cost: f64,
        duration_s: f64,
        distance_m: f64,
        priority: f64,
        state: u32,
        by_duration: bool,
    ) -> bool {
        self.push_unless(
            edge,
            pred,
            (cost, duration_s, distance_m),
            priority,
            state,
            |existing| {
                if by_duration {
                    faster_or_tied_cheaper((existing.duration_s, existing.cost), (duration_s, cost))
                } else {
                    existing.cost <= cost
                }
            },
        )
    }

    /// Labels `edge` in restriction `state` unless `dominated` holds for its
    /// current label there, queued at `priority`; returns whether it did.
    #[inline]
    fn push_unless(
        &mut self,
        edge: u32,
        pred: u32,
        (cost, duration_s, distance_m): (f64, f64, f64),
        priority: f64,
        state: u32,
        dominated: impl FnOnce(&AnalysisLabel) -> bool,
    ) -> bool {
        let slot = self.state.slot(edge, state);
        if slot != NO_LABEL && dominated(&self.state.analysis_labels[slot as usize]) {
            return false;
        }
        let label = self.state.analysis_labels.len() as u32;
        self.state.analysis_labels.push(AnalysisLabel {
            edge,
            pred,
            cost,
            duration_s,
            distance_m,
        });
        if state != ROOT {
            self.state.analysis_label_states.insert(label, state);
        }
        self.state.set_slot(edge, state, label);
        self.seq = self.seq.wrapping_add(1);
        if self.limit.is_some() {
            self.within_flags.push(self.pending_within);
            if self.pending_within {
                self.within_queued += 1;
            }
        }
        self.state.heap.push(HeapEntry {
            priority,
            seq: self.seq,
            label,
        });
        true
    }

    /// Pops the next live label, its restriction state and its queue
    /// priority, skipping superseded heap entries.
    fn pop(&mut self) -> Option<(u32, AnalysisLabel, u32, f64)> {
        while let Some(entry) = self.state.heap.pop() {
            let label = self.state.analysis_labels[entry.label as usize];
            if self.limit.is_some() && self.within_flags[(entry.label - self.first_label) as usize]
            {
                self.within_queued -= 1;
            }
            let state = self.label_state(entry.label);
            if self.state.slot(label.edge, state) == entry.label {
                return Some((entry.label, label, state, entry.priority));
            }
        }
        None
    }

    /// Re-queues every live label at `cost + potential(end node)`, dropping
    /// superseded entries.
    fn rekey(&mut self, potential: &TargetPotential<'_>) {
        let g = self.g;
        self.rekey_at(potential, |edge| g.edge_target[edge as usize]);
    }

    /// [`Self::rekey`] at `node_of(label's edge)`: the end node forwards,
    /// the start node for a backward search ([`matrix_column`]).
    fn rekey_at(&mut self, potential: &TargetPotential<'_>, node_of: impl Fn(u32) -> u32) {
        let entries = std::mem::take(&mut self.state.heap).into_vec();
        let mut live = Vec::with_capacity(entries.len());
        for mut entry in entries {
            let label = self.state.analysis_labels[entry.label as usize];
            if self.state.slot(label.edge, self.label_state(entry.label)) != entry.label {
                continue;
            }
            entry.priority = label.cost + potential.bound(node_of(label.edge));
            // The potentials prove no open target is reachable from here.
            if entry.priority.is_finite() {
                live.push(entry);
            }
        }
        if self.limit.is_some() {
            self.within_queued = live
                .iter()
                .filter(|entry| self.within_flags[(entry.label - self.first_label) as usize])
                .count();
        }
        self.state.heap = BinaryHeap::from(live);
    }

    /// Whether a path in restriction `state` ending with `from_edge` may not
    /// continue onto `to_edge`.
    #[inline]
    fn restricted(&self, state: u32, from_edge: u32, to_edge: u32) -> bool {
        self.g
            .simple_restricted(from_edge, to_edge, self.q.profile_bit)
            || self.automata.forbids(state, to_edge)
    }

    /// The restriction cost of a path in `state`, ending with `from_edge`
    /// (`traversed`: else an untraversed seed, outside every simple
    /// restriction), continuing onto `to_edge`: `None` when banned, else the
    /// SAR penalty of the restrictions it breaks.
    #[inline]
    fn restriction_penalty(
        &self,
        state: u32,
        from_edge: u32,
        traversed: bool,
        to_edge: u32,
    ) -> Option<f64> {
        match self.q.restriction_penalty {
            None => {
                let restricted = if traversed {
                    self.restricted(state, from_edge, to_edge)
                } else {
                    self.automata.forbids(state, to_edge)
                };
                (!restricted).then_some(0.0)
            }
            Some(penalty) => {
                let simple = traversed
                    && self
                        .g
                        .simple_restricted(from_edge, to_edge, self.q.profile_bit);
                let count = u32::from(simple) + self.automata.forbidden_count(state, to_edge);
                Some(penalty * f64::from(count))
            }
        }
    }

    fn path_contains(&self, label: u32, edge: u32) -> bool {
        let mut current = label;
        while current != NO_LABEL {
            let entry = self.state.analysis_labels[current as usize];
            if entry.edge == edge {
                return true;
            }
            current = entry.pred;
        }
        false
    }

    fn out_edges(&self, node: u32) -> std::ops::Range<u32> {
        self.g.first_out[node as usize]..self.g.first_out[node as usize + 1]
    }
}

/// The cheapest direct path from an origin to a destination ahead of it on
/// the same edge, with its cost including both approach costs (the path's
/// own cost leaves them out). It competes with the searched paths, which may
/// start or end on nearer candidates, and wins ties.
pub(super) fn direct_same_edge(
    graph: SearchGraph<'_>,
    query: &AnalysisQuery<'_>,
    origins: &[AnalysisPoint],
    destinations: impl Iterator<Item = AnalysisPoint> + Clone,
) -> Option<(f64, AnalysisPath)> {
    let mut best = None::<(f64, AnalysisPath)>;
    for origin in origins {
        for destination in destinations.clone() {
            if origin.edge != destination.edge || origin.fraction > destination.fraction {
                continue;
            }
            let cost = f64::from(query.edge_cost(graph, origin.edge));
            if !cost.is_finite() {
                continue;
            }
            let fraction = (destination.fraction - origin.fraction).clamp(0.0, 1.0);
            let path = AnalysisPath {
                edges: vec![origin.edge],
                cost: cost * fraction,
                distance_m: f64::from(graph.edge_length[origin.edge as usize]) * fraction,
                duration_s: f64::from(query.column.duration(origin.edge)) * fraction,
            };
            let total = path.cost + origin.approach + destination.approach;
            if best.as_ref().is_none_or(|(existing, _)| total < *existing) {
                best = Some((total, path.with_access(origin.access, destination.access)));
            }
        }
    }
    best
}

/// One matrix cell as a point-to-point search: the route engine's
/// bidirectional A* search between the source's and the target's candidates,
/// so the cell agrees with the route between the same two points.
/// `heuristic_cost_per_m` must already be scaled for the query's overrides
/// (see [`override_bounds`]).
pub(crate) fn matrix_cell(
    graph: SearchGraph<'_>,
    state: &mut SearchState,
    query: &AnalysisQuery<'_>,
    heuristic_cost_per_m: f64,
    origins: &[crate::types::CorrelatedLocation],
    origin_points: &[AnalysisPoint],
    destinations: &[crate::types::CorrelatedLocation],
    destination_points: &[AnalysisPoint],
) -> MatrixCell {
    let direct = direct_same_edge(
        graph,
        query,
        origin_points,
        destination_points.iter().copied(),
    );
    let origin_edges = origin_points
        .iter()
        .map(|point| point.edge)
        .collect::<Vec<_>>();
    let destination_edges = destination_points
        .iter()
        .map(|point| point.edge)
        .collect::<Vec<_>>();
    let route_query = super::SearchQuery {
        column: query.column,
        profile_bit: query.profile_bit,
        heuristic_cost_per_m,
        origins,
        destinations,
        origin_edges: &origin_edges,
        destination_edges: &destination_edges,
        cost_overrides: &query.cost_overrides,
        max_visited_edge_count: query.max_visited_edge_count,
        cancellation: query.cancellation,
        gates: &query.gates,
        bidirectional: true,
        restriction_penalty: query.restriction_penalty,
        pieces: None,
        request_metric: query.request_metric.as_ref(),
    };
    let mut counters = super::SearchCounters::default();
    let outcome = super::run(graph, state, &route_query, &mut counters);
    state.reset();
    let counters = AnalysisCounters {
        visited_edge_count: counters.visited_edge_count,
        settled_edge_count: counters.settled_edge_count,
    };
    let searched_total = |path: &super::SearchPath| {
        path.cost
            + origin_points[path.origin_index].approach
            + destination_points[path.destination_index].approach
    };
    // Out of budget, a cell keeps its best path so far, as a row does.
    let (outcome, budget_exceeded) = match outcome {
        super::SearchOutcome::BudgetExceeded {
            best: Some(path), ..
        } => (super::SearchOutcome::Found(path), true),
        outcome => {
            let exceeded = matches!(outcome, super::SearchOutcome::BudgetExceeded { .. });
            (outcome, exceeded)
        }
    };
    match (outcome, direct) {
        (super::SearchOutcome::Found(path), Some((total, direct)))
            if total <= searched_total(&path) + tie_window(searched_total(&path)) =>
        {
            MatrixCell {
                path: Some(direct),
                counters,
                budget_exceeded,
            }
        }
        (super::SearchOutcome::Found(path), _) => MatrixCell {
            path: Some(
                AnalysisPath {
                    edges: path.edges,
                    cost: path.cost,
                    distance_m: path.distance_m,
                    duration_s: path.duration_s,
                }
                .with_access(
                    origin_points[path.origin_index].access,
                    destination_points[path.destination_index].access,
                ),
            ),
            counters,
            budget_exceeded,
        },
        (_, Some((_, direct))) => MatrixCell {
            path: Some(direct),
            counters,
            budget_exceeded,
        },
        (super::SearchOutcome::NoPath, None) => MatrixCell {
            path: None,
            counters,
            budget_exceeded: false,
        },
        (super::SearchOutcome::BudgetExceeded { .. }, None) => MatrixCell {
            path: None,
            counters,
            budget_exceeded: true,
        },
    }
}

/// How fast a request's paths can go at best, for a matrix row's cut-off
/// (see [`TargetField`]): at least `seconds_per_m` seconds and
/// `metres_per_m` metres of road per metre of straight line, from every
/// edge the query can use (its chord between [`SearchGraph::xyz`] end
/// points). A path is at least as long as the straight line between its
/// ends, so these bound any path's duration and distance from below.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct PathPace {
    pub seconds_per_m: f64,
    pub metres_per_m: f64,
}

impl PathPace {
    /// The pace over every edge `cost` allows (finite), with `duration`.
    pub(crate) fn of(
        graph: SearchGraph<'_>,
        cost: impl Fn(u32) -> f32 + Sync,
        duration: impl Fn(u32) -> f32 + Sync,
    ) -> Self {
        use rayon::prelude::*;
        /// Rounding of the f32 lengths and durations.
        const MARGIN: f64 = 1.0 - 1e-6;
        let (seconds_per_m, metres_per_m) = (0..graph.edge_count as u32)
            .into_par_iter()
            .with_min_len(1 << 14)
            .filter(|edge| cost(*edge).is_finite())
            .map(|edge| {
                let index = edge as usize;
                let chord = crate::package::chord_m(
                    graph.xyz(graph.edge_source(index)),
                    graph.xyz(graph.edge_target[index]),
                );
                if chord <= 0.0 {
                    return (f64::INFINITY, f64::INFINITY);
                }
                let length = f64::from(graph.edge_length[index]);
                (
                    f64::from(duration(edge)).max(0.0) / length.max(chord),
                    (length / chord).min(1.0),
                )
            })
            .reduce(
                || (f64::INFINITY, f64::INFINITY),
                |a, b| (a.0.min(b.0), a.1.min(b.1)),
            );
        let finite = |value: f64| {
            if value.is_finite() {
                value * MARGIN
            } else {
                0.0
            }
        };
        Self {
            seconds_per_m: finite(seconds_per_m),
            metres_per_m: finite(metres_per_m),
        }
    }
}

/// A row with a cut-off stops at this cost per second of its duration
/// limit, or per metre of its distance limit times the least cost per
/// metre (see `cost_cap` in [`matrix_row`]).
const ROW_CAP_PER_SECOND: f64 = 1.5;
const ROW_CAP_PER_M: f64 = 3.0;

/// Cells of a [`TargetField`] on each side.
const FIELD_SIDE: usize = 64;
/// Targets beyond which a [`TargetField`] looks for the nearest from each
/// cell in the cells around it rather than among all targets.
const FIELD_BUCKETED_TARGETS: usize = 256;

/// Lower bounds on the straight line from any node to the nearest of a
/// matrix row's open targets, on a 64 x 64 grid in the plane tangent to the
/// Earth at the points' centre. Projecting onto a plane never lengthens a
/// distance, and a point outside the grid is at least as far from every
/// target as its nearest point in the grid (the targets lie inside it), so
/// the bounds hold for every node. Rebuilt as the open targets dwindle.
struct TargetField {
    centre: [f64; 3],
    east: [f64; 3],
    north: [f64; 3],
    min: (f64, f64),
    cell: (f64, f64),
    bounds: Vec<f64>,
    /// Open targets when the bounds were last built.
    built_for: usize,
}

impl TargetField {
    fn project(&self, xyz: [f64; 3]) -> (f64, f64) {
        let d = [
            xyz[0] - self.centre[0],
            xyz[1] - self.centre[1],
            xyz[2] - self.centre[2],
        ];
        let dot = |axis: [f64; 3]| {
            (d[0] * axis[0] + d[1] * axis[1] + d[2] * axis[2]) * crate::package::EARTH_RADIUS_M
        };
        (dot(self.east), dot(self.north))
    }

    /// A field over `points` (unit vectors; never empty), bounds unset.
    fn new(points: &[[f64; 3]]) -> Self {
        let mut centre = points.iter().fold([0.0; 3], |sum, point| {
            [sum[0] + point[0], sum[1] + point[1], sum[2] + point[2]]
        });
        let norm = (centre[0] * centre[0] + centre[1] * centre[1] + centre[2] * centre[2]).sqrt();
        centre = if norm > 0.0 {
            [centre[0] / norm, centre[1] / norm, centre[2] / norm]
        } else {
            points[0]
        };
        // East: the pole cross the centre (any axis across it at a pole).
        let pole = if centre[2].abs() < 0.99 {
            [0.0, 0.0, 1.0]
        } else {
            [1.0, 0.0, 0.0]
        };
        let cross = |a: [f64; 3], b: [f64; 3]| {
            [
                a[1] * b[2] - a[2] * b[1],
                a[2] * b[0] - a[0] * b[2],
                a[0] * b[1] - a[1] * b[0],
            ]
        };
        let unit = |v: [f64; 3]| {
            let norm = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
            [v[0] / norm, v[1] / norm, v[2] / norm]
        };
        let east = unit(cross(pole, centre));
        let north = unit(cross(centre, east));
        let mut field = Self {
            centre,
            east,
            north,
            min: (0.0, 0.0),
            cell: (1.0, 1.0),
            bounds: vec![0.0; FIELD_SIDE * FIELD_SIDE],
            built_for: usize::MAX,
        };
        let projected = points
            .iter()
            .map(|point| field.project(*point))
            .collect::<Vec<_>>();
        let (mut low, mut high) = (
            (f64::INFINITY, f64::INFINITY),
            (f64::NEG_INFINITY, f64::NEG_INFINITY),
        );
        for (x, y) in &projected {
            low = (low.0.min(*x), low.1.min(*y));
            high = (high.0.max(*x), high.1.max(*y));
        }
        field.min = low;
        field.cell = (
            ((high.0 - low.0) / FIELD_SIDE as f64).max(1.0),
            ((high.1 - low.1) / FIELD_SIDE as f64).max(1.0),
        );
        field
    }

    /// The cell of a projected point, clamped into the grid.
    fn cell_of(&self, (x, y): (f64, f64)) -> usize {
        let column = ((x - self.min.0) / self.cell.0)
            .floor()
            .clamp(0.0, FIELD_SIDE as f64 - 1.0);
        let row = ((y - self.min.1) / self.cell.1)
            .floor()
            .clamp(0.0, FIELD_SIDE as f64 - 1.0);
        row as usize * FIELD_SIDE + column as usize
    }

    /// Rebuilds the bounds for `targets` (unit vectors of the open
    /// targets' nodes).
    fn build(&mut self, targets: &[[f64; 3]]) {
        let projected = targets
            .iter()
            .map(|target| self.project(*target))
            .collect::<Vec<_>>();
        let half_diagonal = 0.5 * (self.cell.0 * self.cell.0 + self.cell.1 * self.cell.1).sqrt();
        let distance = |centre: (f64, f64), (x, y): (f64, f64)| {
            ((x - centre.0).powi(2) + (y - centre.1).powi(2)).sqrt()
        };
        // Many targets: by cell, so that each cell centre looks at the
        // targets in rings of cells around it until the next ring is
        // farther than the nearest found (the same nearest, sooner).
        let buckets = (projected.len() > FIELD_BUCKETED_TARGETS).then(|| {
            let mut start = vec![0usize; FIELD_SIDE * FIELD_SIDE + 1];
            let cells = projected
                .iter()
                .map(|point| self.cell_of(*point))
                .collect::<Vec<_>>();
            for cell in &cells {
                start[cell + 1] += 1;
            }
            for cell in 0..FIELD_SIDE * FIELD_SIDE {
                start[cell + 1] += start[cell];
            }
            let mut next = start.clone();
            let mut order = vec![(0.0, 0.0); projected.len()];
            for (point, cell) in projected.iter().zip(&cells) {
                order[next[*cell]] = *point;
                next[*cell] += 1;
            }
            (start, order)
        });
        let side = self.cell.0.min(self.cell.1);
        for row in 0..FIELD_SIDE {
            for column in 0..FIELD_SIDE {
                let centre = (
                    self.min.0 + (column as f64 + 0.5) * self.cell.0,
                    self.min.1 + (row as f64 + 0.5) * self.cell.1,
                );
                let nearest = match &buckets {
                    None => projected
                        .iter()
                        .map(|point| distance(centre, *point))
                        .fold(f64::INFINITY, f64::min),
                    Some((start, order)) => {
                        let mut nearest = f64::INFINITY;
                        for ring in 0..FIELD_SIDE {
                            // A point `ring` cells away (or on that ring's
                            // border) is at least `ring - 0.5` cells from the
                            // centre: a whole cell of margin here.
                            if ring > 0 && (ring - 1) as f64 * side >= nearest {
                                break;
                            }
                            let (low_row, high_row) =
                                (row.saturating_sub(ring), (row + ring).min(FIELD_SIDE - 1));
                            let (low_column, high_column) = (
                                column.saturating_sub(ring),
                                (column + ring).min(FIELD_SIDE - 1),
                            );
                            for cell_row in low_row..=high_row {
                                let edge_row = cell_row.abs_diff(row) == ring;
                                for cell_column in low_column..=high_column {
                                    if !edge_row && cell_column.abs_diff(column) != ring {
                                        continue;
                                    }
                                    let cell = cell_row * FIELD_SIDE + cell_column;
                                    for point in &order[start[cell]..start[cell + 1]] {
                                        nearest = nearest.min(distance(centre, *point));
                                    }
                                }
                            }
                        }
                        nearest
                    }
                };
                // Less a millimetre for the projection's rounding.
                self.bounds[row * FIELD_SIDE + column] = (nearest - half_diagonal - 1e-3).max(0.0);
            }
        }
        self.built_for = targets.len();
    }

    /// A lower bound on the straight line from `xyz` to the nearest open
    /// target, in metres.
    fn bound(&self, xyz: [f64; 3]) -> f64 {
        self.bounds[self.cell_of(self.project(xyz))]
    }
}

/// A matrix row's cut-off: the most seconds and metres a cell's path may
/// take (infinite: none). Paths beyond it are not needed, so a row stops
/// once no path within it can still be found (see [`MatrixRow::limited`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct RowLimit {
    pub max_duration_s: f64,
    pub max_distance_m: f64,
}

impl RowLimit {
    /// Whether a path of `duration_s` and `distance_m` is within the
    /// cut-off.
    #[inline]
    pub(crate) fn within(&self, duration_s: f64, distance_m: f64) -> bool {
        duration_s <= self.max_duration_s && distance_m <= self.max_distance_m
    }
}

/// What a matrix row reports besides each target's cost, distance and
/// duration.
#[derive(Clone, Copy, Default)]
pub(crate) struct RowDetail<'a> {
    /// Every path's edges (else none, which saves walking each path back).
    pub edges: bool,
    /// Without `edges`: the edges whose paths still need theirs. A path that
    /// traverses one keeps its edges (the pocket check after a strict pass
    /// reads them, see `matrix::confine_to_own_pockets`).
    pub marked: Option<&'a (dyn Fn(u32) -> bool + Sync)>,
    /// A cut-off, or none.
    pub limit: Option<RowLimit>,
    /// With a cut-off: how fast the query's paths can go at best, which
    /// lets the row tell, from the straight line, labels that cannot reach
    /// an open target within it.
    pub pace: Option<PathPace>,
}

/// Shortest paths from one matrix source (its correlated candidates) to every
/// target (each a set of candidates), sharing one expansion across targets.
///
/// With `stop_after`, the row stops once that many targets have their final
/// path (targets settle in the order of their costs with both approach
/// costs, ties together), and reports a lower bound for each target still
/// open (see [`MatrixRow::open_bounds`]). Rows that stop are searched with
/// no approach costs, so a bound holds for every candidate pair.
///
/// With a cut-off (`detail.limit`), the row also stops once neither a label
/// in its queue nor an open target's best path so far is within it: every
/// path still to be found is beyond it. The targets it left open are listed
/// in [`MatrixRow::limited`]. Up to that point the row searches exactly as
/// without the cut-off, so every target it settled has the same path.
pub(crate) fn matrix_row(
    graph: SearchGraph<'_>,
    state: &mut SearchState,
    query: &AnalysisQuery<'_>,
    origins: &[AnalysisPoint],
    candidates: &[MatrixTargetCandidate],
    target_count: usize,
    stop_after: Option<usize>,
    detail: RowDetail<'_>,
) -> MatrixRow {
    let scratch = std::mem::take(&mut state.cch_scratch).map(std::cell::RefCell::new);
    let row = matrix_row_with(
        graph,
        state,
        query,
        origins,
        candidates,
        target_count,
        stop_after,
        detail,
        &scratch,
    );
    state.cch_scratch = scratch.map(std::cell::RefCell::into_inner);
    row
}

/// A target's best cost so far in the row's settle queue (least first).
#[derive(Clone, Copy, PartialEq)]
struct OpenBest {
    cost: f64,
    target: usize,
}

impl Eq for OpenBest {}

impl PartialOrd for OpenBest {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for OpenBest {
    // Min-heap on (cost, target).
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        other
            .cost
            .total_cmp(&self.cost)
            .then_with(|| other.target.cmp(&self.target))
    }
}

/// A label's origin (its seed's index in `origins`) and whether its path
/// traversed a marked edge ([`RowDetail::marked`]), one per label of a row.
const LABEL_MARKED: u32 = 1 << 31;

/// [`matrix_row`] with the CCH potential scratch taken out of `state`.
fn matrix_row_with(
    graph: SearchGraph<'_>,
    state: &mut SearchState,
    query: &AnalysisQuery<'_>,
    origins: &[AnalysisPoint],
    candidates: &[MatrixTargetCandidate],
    target_count: usize,
    stop_after: Option<usize>,
    detail: RowDetail<'_>,
    scratch: &[std::cell::RefCell<PotentialScratch>; 4],
) -> MatrixRow {
    let mut search = Expansion {
        g: graph,
        q: query,
        automata: graph.complex_automata(query.profile_bit),
        state,
        seq: 0,
        limit: detail.limit,
        within_queued: 0,
        within_flags: Vec::new(),
        first_label: 0,
        pending_within: false,
    };
    let mut row = MatrixRow {
        paths: vec![None; target_count],
        counters: AnalysisCounters::default(),
        budget_exceeded: false,
        open_bounds: Vec::new(),
        limited: Vec::new(),
        left: Vec::new(),
    };
    // Labels of this row are numbered from `first_label` on.
    let first_label = search.state.analysis_labels.len() as u32;
    search.first_label = first_label;
    // Per label: its origin, and `LABEL_MARKED`.
    let mut label_meta = Vec::<u32>::new();
    let marked = detail.marked.filter(|_| !detail.edges);

    // Each target's candidates (indexes into `candidates`), in order.
    let mut target_start = vec![0usize; target_count + 1];
    for candidate in candidates {
        target_start[candidate.target + 1] += 1;
    }
    for target in 0..target_count {
        target_start[target + 1] += target_start[target];
    }
    let mut target_candidates = vec![0usize; candidates.len()];
    {
        let mut next = target_start.clone();
        for (index, candidate) in candidates.iter().enumerate() {
            target_candidates[next[candidate.target]] = index;
            next[candidate.target] += 1;
        }
    }
    let candidates_of = |target: usize| {
        target_candidates[target_start[target]..target_start[target + 1]]
            .iter()
            .map(|index| &candidates[*index])
    };

    // A destination ahead of an origin on the same edge is reached directly;
    // that path (its cost with both approach costs) competes with the search
    // and wins ties.
    let searched = (0..target_count)
        .map(|target| target_start[target + 1] > target_start[target])
        .collect::<Vec<_>>();
    let direct = (0..target_count)
        .map(|target| {
            if !searched[target] {
                return None;
            }
            let points = candidates_of(target).map(|candidate| candidate.point);
            direct_same_edge(graph, query, origins, points)
        })
        .collect::<Vec<_>>();
    let direct_total = direct
        .iter()
        .map(|direct| direct.as_ref().map_or(f64::INFINITY, |(total, _)| *total))
        .collect::<Vec<_>>();

    let mut candidates_by_node = FxHashMap::<u32, Vec<usize>>::default();
    for (index, candidate) in candidates.iter().enumerate() {
        if searched[candidate.target] {
            candidates_by_node
                .entry(graph.edge_source(candidate.point.edge as usize))
                .or_default()
                .push(index);
        }
    }
    let mut open_targets = searched.iter().filter(|searched| **searched).count();
    if open_targets == 0 {
        return row;
    }

    // Goal-directed: A* on a bound to the closest still-open target.
    // A target is settled once the queue's priority reaches its best finish
    // (every later finish costs at least that much); the potential is then
    // rebuilt over the remaining targets and the queue re-keyed, so the last,
    // most expensive target gets a focused search rather than a flood. None of
    // this needs consistent potentials, which those that count turn floors
    // are not: a label that improves is queued again, however often its edge was expanded, so
    // the queue holds a label of every open target's best path until it ends.
    // Each candidate's node counts at what its finish adds there: the rest
    // of its edge and its approach cost (the least of them per node).
    let target_node = |candidate: &MatrixTargetCandidate| {
        let point = candidate.point;
        // A finish never crosses an impassable edge.
        let cost = f64::from(query.edge_cost(graph, point.edge));
        let offset = cost * point.fraction.clamp(0.0, 1.0) + point.approach;
        (cost.is_finite() && !offset.is_nan())
            .then_some((graph.edge_source(point.edge as usize), offset))
    };
    let open_target_nodes = |open: &[bool]| {
        let mut nodes = (0..target_count)
            .filter(|target| open[*target])
            .flat_map(&candidates_of)
            .filter_map(target_node)
            .collect::<Vec<_>>();
        nodes.sort_unstable_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
        nodes.dedup_by_key(|(node, _)| *node);
        nodes
    };
    // How many open targets have a candidate at each target node, and how
    // many nodes that is: the potentials are built only once few are left.
    let mut node_open = FxHashMap::<u32, u32>::default();
    for target in (0..target_count).filter(|target| searched[*target]) {
        let mut nodes = candidates_of(target)
            .filter_map(target_node)
            .map(|(node, _)| node)
            .collect::<Vec<_>>();
        nodes.sort_unstable();
        nodes.dedup();
        for node in nodes {
            *node_open.entry(node).or_default() += 1;
        }
    }
    let mut open_node_count = node_open.len();
    let mut open = searched;
    let plan = match &query.request_metric {
        Some(metric) => super::request_plan(graph, metric),
        None => super::potential_plan(
            graph,
            &query.column,
            &query.cost_overrides,
            !query.gates.is_empty(),
        ),
    };
    let potential_for = |open: &[bool], open_node_count: usize| match &plan {
        Some(plan) if open_node_count <= cch_max_target_nodes() => {
            let targets = open_target_nodes(open);
            if targets.is_empty() || targets.len() > cch_max_target_nodes() {
                TargetPotential::None
            } else {
                TargetPotential::Cch(plan.potential_with_offsets(
                    &targets,
                    false,
                    &query.gates,
                    &scratch[0],
                    &scratch[2],
                ))
            }
        }
        _ => TargetPotential::None,
    };
    let mut potential = potential_for(&open, open_node_count);
    // Durations only report the paths found (the search orders by cost), so
    // without a cut-off labels leave them out and each found path's are
    // added up afterwards, once per label on any of them, in the same order
    // and so to the same bits: a junction delay and a duration per edge
    // relaxed were a third of a row's time.
    let lazy_durations = detail.limit.is_none();
    // With a cut-off: the straight line to the open targets, which no path
    // to one can beat (see `TargetField`), and how fast a path can cover it.
    let limit = detail.limit;
    let pace = detail.pace.unwrap_or(PathPace {
        seconds_per_m: 0.0,
        metres_per_m: 0.0,
    });
    let open_target_xyz = |open: &[bool]| {
        (0..target_count)
            .filter(|target| open[*target])
            .flat_map(&candidates_of)
            .filter_map(target_node)
            .map(|(node, _)| graph.xyz(node))
            .collect::<Vec<_>>()
    };
    let mut field = None::<TargetField>;
    let mut field_open = open_targets;
    if limit.is_some() && (pace.seconds_per_m > 0.0 || pace.metres_per_m > 0.0) {
        let points = open_target_xyz(&open);
        if !points.is_empty() {
            let mut built = TargetField::new(&points);
            built.build(&points);
            field = Some(built);
        }
    }
    // With a cut-off, the row also stops at this cost: past it, labels
    // within the cut-off are mostly penalised roads (destination-only
    // pockets, tracks) that keep a flood going for the few targets behind
    // them, which a cell searches far more cheaply (see `MatrixRow::left`).
    let cost_cap = limit.map(|limit| {
        let by_duration = limit.max_duration_s * ROW_CAP_PER_SECOND;
        let by_distance = limit.max_distance_m * query.column.heuristic_cost_per_m * ROW_CAP_PER_M;
        by_duration.min(by_distance)
    });
    // Whether a label of `duration_s` and `distance_m` ending at `node` may
    // still reach an open target within the cut-off.
    let within_from = |field: &Option<TargetField>, duration_s: f64, distance_m: f64, node: u32| {
        limit.is_some_and(|limit| {
            let bound = field
                .as_ref()
                .map_or(0.0, |field| field.bound(graph.xyz(node)));
            limit.within(
                duration_s + bound * pace.seconds_per_m,
                distance_m + bound * pace.metres_per_m,
            )
        })
    };

    // Seeds as in the route search: a seed that traverses nothing is outside
    // every restriction context and turns onto a destination edge for free.
    // `seeds` maps each seed label to its origin.
    let mut seeds = FxHashMap::<u32, usize>::default();
    for (index, origin) in origins.iter().enumerate() {
        let cost = search.cost(origin.edge);
        if !cost.is_finite() {
            continue;
        }
        let remaining = (1.0 - origin.fraction).clamp(0.0, 1.0);
        let start = cost * remaining + origin.approach;
        let priority = start + potential.bound(graph.edge_target[origin.edge as usize]);
        if !priority.is_finite() {
            continue;
        }
        let state = if remaining > SEED_TRAVERSED_FRACTION_EPSILON {
            search.next_state(ROOT, origin.edge)
        } else {
            ROOT
        };
        let label = search.state.analysis_labels.len() as u32;
        let duration_s = if lazy_durations {
            0.0
        } else {
            search.duration(origin.edge) * remaining
        };
        let distance_m = f64::from(graph.edge_length[origin.edge as usize]) * remaining;
        search.pending_within = within_from(
            &field,
            duration_s,
            distance_m,
            graph.edge_target[origin.edge as usize],
        );
        if search.push(
            origin.edge,
            NO_LABEL,
            start,
            duration_s,
            distance_m,
            priority,
            state,
        ) {
            seeds.insert(label, index);
            let traversed = remaining > SEED_TRAVERSED_FRACTION_EPSILON;
            let mark = marked.is_some_and(|marked| traversed && marked(origin.edge));
            label_meta.push(index as u32 | if mark { LABEL_MARKED } else { 0 });
        }
    }
    // Whether label `label` (on its own edge) traversed it.
    let traversed = |label: u32, analysis_labels: &[AnalysisLabel]| {
        analysis_labels[label as usize].pred != NO_LABEL
            || seeds.get(&label).is_some_and(|origin| {
                1.0 - origins[*origin].fraction.clamp(0.0, 1.0) > SEED_TRAVERSED_FRACTION_EPSILON
            })
    };
    // The traversed edges of the path at `label`.
    let traversed_path = |label: u32, analysis_labels: &[AnalysisLabel]| {
        let mut edges = Vec::new();
        let mut current = label;
        while current != NO_LABEL {
            if traversed(current, analysis_labels) {
                edges.push(analysis_labels[current as usize].edge);
            }
            current = analysis_labels[current as usize].pred;
        }
        edges.reverse();
        edges
    };
    // Whether finishing on `destination` repeats an edge already on the path
    // at `label`; the seed's own edge counts only where the two pieces
    // overlap (see `search::Run::finish_repeats`).
    let finish_repeats =
        |label: u32, destination: AnalysisPoint, analysis_labels: &[AnalysisLabel]| {
            let mut current = label;
            while current != NO_LABEL {
                let entry = analysis_labels[current as usize];
                if entry.edge == destination.edge && traversed(current, analysis_labels) {
                    return seeds.get(&current).is_none_or(|origin| {
                        origins[*origin].fraction.clamp(0.0, 1.0)
                            <= destination.fraction.clamp(0.0, 1.0)
                    });
                }
                current = entry.pred;
            }
            false
        };
    let meta_of = |label_meta: &[u32], label: u32| label_meta[(label - first_label) as usize];
    // The duration and distance of finishing at `finish` (with both access
    // stretches), as the reported path has them.
    let finish_totals = |finish: &Finish, analysis_labels: &[AnalysisLabel], label_meta: &[u32]| {
        let label = analysis_labels[finish.label as usize];
        let destination = candidates[finish.candidate].point;
        let fraction = destination.fraction.clamp(0.0, 1.0);
        let origin = origins[(meta_of(label_meta, finish.label) & !LABEL_MARKED) as usize];
        let access = origin.access.plus(destination.access);
        (
            label.duration_s
                + finish.junction_s
                + f64::from(query.column.duration(destination.edge)) * fraction
                + access.duration_s,
            label.distance_m
                + f64::from(graph.edge_length[destination.edge as usize]) * fraction
                + access.distance_m,
        )
    };

    let mut best = (0..target_count)
        .map(|_| None::<Finish>)
        .collect::<Vec<_>>();
    // A target's best so far: its best finish or its direct path.
    let best_cost = |best: &[Option<Finish>], target: usize| {
        best[target]
            .as_ref()
            .map_or(f64::INFINITY, |finish| finish.cost)
            .min(direct_total[target])
    };
    // Open targets by their best so far (stale entries skipped): nothing
    // settles before the queue reaches the least.
    let mut open_bests = std::collections::BinaryHeap::<OpenBest>::new();
    for target in (0..target_count).filter(|target| open[*target]) {
        let cost = best_cost(&best, target);
        if cost.is_finite() {
            open_bests.push(OpenBest { cost, target });
        }
    }
    let least_open_best = |open_bests: &mut std::collections::BinaryHeap<OpenBest>,
                           best: &[Option<Finish>],
                           open: &[bool]| {
        while let Some(top) = open_bests.peek() {
            if open[top.target] && best_cost(best, top.target) == top.cost {
                return top.cost;
            }
            open_bests.pop();
        }
        f64::INFINITY
    };
    let mut settle_at = least_open_best(&mut open_bests, &best, &open);
    // With a cut-off: whether each target's best so far is within it, and
    // how many open targets that holds for.
    let mut best_within = (0..target_count)
        .map(|target| {
            limit.is_some_and(|limit| {
                direct[target]
                    .as_ref()
                    .is_some_and(|(_, path)| limit.within(path.duration_s, path.distance_m))
            })
        })
        .collect::<Vec<_>>();
    let mut open_within = (0..target_count)
        .filter(|target| open[*target] && best_within[*target])
        .count();
    // Targets settled with a path, and the priority the row stopped at.
    let mut found = 0;
    let mut stopped_at = None;
    let mut limited = false;
    let mut capped = None;
    // With `stop_after`: per target, the least cost of any finish evaluated.
    let mut floor = vec![
        f64::INFINITY;
        if stop_after.is_some() {
            target_count
        } else {
            0
        }
    ];
    // Closes target `target`, which settled.
    let close = |target: usize,
                 open: &mut [bool],
                 node_open: &mut FxHashMap<u32, u32>,
                 open_node_count: &mut usize,
                 open_within: &mut usize,
                 best_within: &[bool]| {
        open[target] = false;
        if best_within[target] {
            *open_within -= 1;
        }
        let mut nodes = candidates_of(target)
            .filter_map(target_node)
            .map(|(node, _)| node)
            .collect::<Vec<_>>();
        nodes.sort_unstable();
        nodes.dedup();
        for node in nodes {
            if let Some(count) = node_open.get_mut(&node) {
                *count -= 1;
                if *count == 0 {
                    *open_node_count -= 1;
                }
            }
        }
    };
    'search: while let Some((label_index, label, label_state, priority)) = search.pop() {
        if priority >= settle_at {
            let was_open = open_targets;
            // Ties are searched too, so the tie-break sees them all.
            while let Some(top) = open_bests.peek().copied() {
                if !open[top.target] || best_cost(&best, top.target) != top.cost {
                    open_bests.pop();
                    continue;
                }
                if top.cost + tie_window(top.cost) >= priority {
                    break;
                }
                open_bests.pop();
                close(
                    top.target,
                    &mut open,
                    &mut node_open,
                    &mut open_node_count,
                    &mut open_within,
                    &best_within,
                );
                open_targets -= 1;
                found += 1;
            }
            if open_targets == 0 {
                break;
            }
            if stop_after.is_some_and(|after| found >= after) {
                stopped_at = Some(priority);
                break;
            }
            settle_at = least_open_best(&mut open_bests, &best, &open);
            // Within a best's tie window nothing settles yet: keep the queue.
            if open_targets < was_open {
                let next = potential_for(&open, open_node_count);
                // Without potentials before and after, the queue's keys stay.
                if !matches!(
                    (&potential, &next),
                    (TargetPotential::None, TargetPotential::None)
                ) {
                    potential = next;
                    search.rekey(&potential);
                }
                // Half the targets settled since the straight lines were
                // drawn: draw them to the rest (labels already queued keep
                // what they were counted as).
                if let Some(field) = field.as_mut()
                    && open_targets * 2 <= field_open
                {
                    field.build(&open_target_xyz(&open));
                    field_open = open_targets;
                }
            }
            // This label was the minimum under the previous potential, so it
            // is exact and is settled below as usual.
        }
        // Beyond the cut-off, with nothing within it left in the queue or
        // among the open targets' best paths: every path still to be found
        // is beyond it too (durations and distances only grow along a path).
        if limit.is_some()
            && search.within_queued == 0
            && open_within == 0
            && !within_from(
                &field,
                label.duration_s,
                label.distance_m,
                graph.edge_target[label.edge as usize],
            )
        {
            limited = true;
            break;
        }
        if cost_cap.is_some_and(|cap| label.cost > cap) {
            capped = Some(label);
            break;
        }
        row.counters.settled_edge_count += 1;
        let node = graph.edge_target[label.edge as usize];

        if let Some(at_node) = candidates_by_node.get(&node) {
            for &index in at_node {
                let candidate = candidates[index];
                if !open[candidate.target] {
                    continue;
                }
                let destination = candidate.point.edge;
                let labels = &search.state.analysis_labels;
                let label_traversed = traversed(label_index, labels);
                let Some(penalty) = search.restriction_penalty(
                    label_state,
                    label.edge,
                    label_traversed,
                    destination,
                ) else {
                    continue;
                };
                let edge_cost = search.cost(destination);
                if !edge_cost.is_finite() {
                    continue;
                }
                let turn = if label_traversed {
                    graph.turn_cost(label.edge, destination)
                } else {
                    0.0
                };
                // A SAR barrier may close the transition.
                if !turn.is_finite() {
                    continue;
                }
                let cost = label.cost
                    + turn
                    + edge_cost * candidate.point.fraction.clamp(0.0, 1.0)
                    + candidate.point.approach
                    + penalty;
                // A finish that neither lowers the target's floor nor can
                // beat its best so far changes nothing: its path is not
                // walked.
                let lowers_floor = floor
                    .get(candidate.target)
                    .is_some_and(|floor| cost < *floor);
                // (As `better` below: no direct path leaves NaN, which
                // excludes nothing.)
                #[allow(clippy::neg_cmp_op_on_partial_ord)]
                let may_beat = !(cost
                    >= direct_total[candidate.target] - tie_window(direct_total[candidate.target]))
                    && best[candidate.target]
                        .as_ref()
                        .is_none_or(|current| cost <= current.cost + tie_window(current.cost));
                if !lowers_floor && !may_beat {
                    continue;
                }
                if finish_repeats(label_index, candidate.point, labels) {
                    continue;
                }
                if let Some(floor) = floor.get_mut(candidate.target) {
                    *floor = floor.min(cost);
                }
                // Ties go to the route search's order: fewer edges, then
                // lexicographically smaller ids.
                let key = |label: u32, destination: u32| {
                    let mut ids = traversed_path(label, labels)
                        .into_iter()
                        .map(|edge| graph.edge_id(edge as usize))
                        .collect::<Vec<_>>();
                    ids.push(graph.edge_id(destination as usize));
                    (ids.len(), ids)
                };
                let better = match &best[candidate.target] {
                    // The direct path wins ties.
                    _ if cost
                        >= direct_total[candidate.target]
                            - tie_window(direct_total[candidate.target]) =>
                    {
                        false
                    }
                    None => true,
                    Some(current) => {
                        cost < current.cost - tie_window(current.cost)
                            || ((cost - current.cost).abs() <= tie_window(current.cost)
                                && key(label_index, destination)
                                    < key(current.label, candidates[current.candidate].point.edge))
                    }
                };
                if better {
                    let junction_s = if label_traversed {
                        search.junction_delay(label.edge, destination)
                    } else {
                        0.0
                    };
                    let finish = Finish {
                        label: label_index,
                        candidate: index,
                        cost,
                        junction_s,
                    };
                    if let Some(limit) = limit {
                        let (duration_s, distance_m) = finish_totals(&finish, labels, &label_meta);
                        let within = limit.within(duration_s, distance_m);
                        if within != best_within[candidate.target] {
                            best_within[candidate.target] = within;
                            if within {
                                open_within += 1;
                            } else {
                                open_within -= 1;
                            }
                        }
                    }
                    best[candidate.target] = Some(finish);
                    open_bests.push(OpenBest {
                        cost,
                        target: candidate.target,
                    });
                    settle_at = settle_at.min(cost);
                }
            }
        }

        let label_traversed = traversed(label_index, &search.state.analysis_labels);
        let label_mark = meta_of(&label_meta, label_index);
        for next in search.out_edges(node) {
            row.counters.visited_edge_count += 1;
            if query
                .max_visited_edge_count
                .is_some_and(|max| row.counters.visited_edge_count > max)
                || query
                    .cancellation
                    .interrupted_at(row.counters.visited_edge_count)
            {
                row.budget_exceeded = true;
                break 'search;
            }
            let Some(penalty) =
                search.restriction_penalty(label_state, label.edge, label_traversed, next)
            else {
                continue;
            };
            let edge_cost = search.cost(next);
            if !edge_cost.is_finite() {
                continue;
            }
            let cost = label.cost + edge_cost + graph.turn_cost(label.edge, next) + penalty;
            // Without a cut-off, durations wait for the paths found (see
            // `lazy_durations`).
            let duration_s = if lazy_durations {
                0.0
            } else {
                label.duration_s + search.junction_delay(label.edge, next) + search.duration(next)
            };
            let priority = cost + potential.bound(graph.edge_target[next as usize]);
            // The potentials prove no open target is reachable through `next`; the
            // open set only shrinks, so that stays true.
            if !priority.is_finite() {
                continue;
            }
            let distance_m = label.distance_m + f64::from(graph.edge_length[next as usize]);
            if limit.is_some() {
                search.pending_within = within_from(
                    &field,
                    duration_s,
                    distance_m,
                    graph.edge_target[next as usize],
                );
            }
            if search.push(
                next,
                label_index,
                cost,
                duration_s,
                distance_m,
                priority,
                search.next_state(label_state, next),
            ) {
                let mark =
                    label_mark & LABEL_MARKED != 0 || marked.is_some_and(|marked| marked(next));
                label_meta.push((label_mark & !LABEL_MARKED) | if mark { LABEL_MARKED } else { 0 });
            }
        }
    }

    // A target left open gets no path, only a lower bound on its cost: the
    // least of its finishes evaluated so far, its direct paths along one
    // edge, and any finish from a label popped later. Such a label lies at
    // the source node of one of the target's candidate edges, where the
    // potential is 0, so it costs at least the priority the row stopped at
    // (within a tie window). Without approach costs (see `RowStop`), that
    // bounds the path between any of the source's candidates and any of the
    // target's, here or on a pass whose edge costs are no lower.
    if let Some(priority) = stopped_at {
        let later = priority - tie_window(priority);
        for target in (0..target_count).filter(|target| open[*target]) {
            best[target] = None;
            let direct = candidates_of(target)
                .flat_map(|candidate| {
                    origins
                        .iter()
                        .filter(move |origin| {
                            origin.edge == candidate.point.edge
                                && origin.fraction <= candidate.point.fraction
                        })
                        .map(move |origin| {
                            f64::from(query.edge_cost(graph, origin.edge))
                                * (candidate.point.fraction - origin.fraction).clamp(0.0, 1.0)
                        })
                })
                .fold(f64::INFINITY, f64::min);
            let bound = later.min(floor[target]).min(direct);
            row.open_bounds.push((target, bound - tie_window(bound)));
        }
    }
    // Stopped at the cut-off: the open targets' paths are all beyond it.
    if limited {
        row.limited = (0..target_count).filter(|target| open[*target]).collect();
    }
    // Stopped at the cost cap: an open target is beyond the cut-off if no
    // queued label, nor the one the row stopped at, could reach it within it
    // (its duration and distance so far plus the straight line to the target
    // at the best pace) and its best path so far is beyond it too; the
    // others are left to cells.
    if let (Some(stopped), Some(limit)) = (capped, limit) {
        let queued = search
            .state
            .heap
            .iter()
            .filter(|entry| search.within_flags[(entry.label - first_label) as usize])
            .map(|entry| search.state.analysis_labels[entry.label as usize])
            .chain([stopped])
            .map(|label| {
                (
                    graph.xyz(graph.edge_target[label.edge as usize]),
                    label.duration_s,
                    label.distance_m,
                )
            })
            .filter(|(xyz, duration_s, distance_m)| {
                let bound = field.as_ref().map_or(0.0, |field| field.bound(*xyz));
                limit.within(
                    duration_s + bound * pace.seconds_per_m,
                    distance_m + bound * pace.metres_per_m,
                )
            })
            .collect::<Vec<_>>();
        for target in (0..target_count).filter(|target| open[*target]) {
            let nodes = candidates_of(target)
                .filter_map(target_node)
                .map(|(node, _)| graph.xyz(node))
                .collect::<Vec<_>>();
            let reachable_within = best_within[target]
                || queued.iter().any(|(xyz, duration_s, distance_m)| {
                    let chord = nodes
                        .iter()
                        .map(|node| crate::package::chord_m(*xyz, *node))
                        .fold(f64::INFINITY, f64::min);
                    limit.within(
                        duration_s + chord * pace.seconds_per_m,
                        distance_m + chord * pace.metres_per_m,
                    )
                });
            if reachable_within {
                row.left.push(target);
            } else {
                row.limited.push(target);
            }
        }
    }
    // The durations of the labels on found paths, from their seed on,
    // computed once each when first needed: only the paths' labels, not one
    // slot per label of a flood (tens of megabytes a row on foot).
    let mut durations = FxHashMap::<u32, f64>::default();
    let mut duration_of = |label: u32, labels: &[AnalysisLabel]| {
        if !lazy_durations {
            return labels[label as usize].duration_s;
        }
        let mut chain = Vec::new();
        let mut current = label;
        while !durations.contains_key(&current) {
            chain.push(current);
            let pred = labels[current as usize].pred;
            if pred == NO_LABEL {
                break;
            }
            current = pred;
        }
        for current in chain.into_iter().rev() {
            let entry = labels[current as usize];
            let duration_s = if entry.pred == NO_LABEL {
                let origin = origins[(meta_of(&label_meta, current) & !LABEL_MARKED) as usize];
                let remaining = (1.0 - origin.fraction).clamp(0.0, 1.0);
                f64::from(query.column.duration(entry.edge)) * remaining
            } else {
                let pred = labels[entry.pred as usize];
                durations[&entry.pred]
                    + graph.junction_delay(&query.column, pred.edge, entry.edge)
                    + f64::from(query.column.duration(entry.edge))
            };
            durations.insert(current, duration_s);
        }
        durations[&label]
    };
    for (target, finish) in best.into_iter().enumerate() {
        if (stopped_at.is_some() || limited || capped.is_some()) && open[target] {
            continue;
        }
        let Some(finish) = finish else {
            row.paths[target] = direct[target].as_ref().map(|(_, path)| path.clone());
            continue;
        };
        let labels = &search.state.analysis_labels;
        let label = labels[finish.label as usize];
        let destination = candidates[finish.candidate].point;
        let fraction = destination.fraction.clamp(0.0, 1.0);
        let meta = meta_of(&label_meta, finish.label);
        let origin = origins[(meta & !LABEL_MARKED) as usize];
        let keeps_edges = detail.edges
            || meta & LABEL_MARKED != 0
            || marked.is_some_and(|marked| marked(destination.edge));
        let edges = if keeps_edges {
            let mut edges = traversed_path(finish.label, labels);
            edges.push(destination.edge);
            edges
        } else {
            Vec::new()
        };
        row.paths[target] = Some(
            AnalysisPath {
                edges,
                cost: finish.cost - origin.approach - destination.approach,
                distance_m: label.distance_m
                    + f64::from(graph.edge_length[destination.edge as usize]) * fraction,
                duration_s: duration_of(finish.label, labels)
                    + finish.junction_s
                    + search.duration(destination.edge) * fraction,
            }
            .with_access(origin.access, destination.access),
        );
    }
    row
}

/// An origin candidate of matrix source `source`, for a backward row
/// ([`matrix_column`]).
#[derive(Debug, Clone, Copy)]
pub(crate) struct MatrixSourceCandidate {
    pub source: usize,
    pub point: AnalysisPoint,
}

/// One target's backward row: a path per source index.
#[derive(Debug)]
pub(crate) struct MatrixColumn {
    /// One slot per source index.
    pub paths: Vec<Option<AnalysisPath>>,
    pub counters: AnalysisCounters,
    /// The search stopped on the request's cancellation.
    pub interrupted: bool,
    /// The sources whose path another came within the tie window of (see
    /// [`matrix_column`]): their cells are left to a forward row, and
    /// their `paths` are `None`.
    pub tied: Vec<usize>,
}

/// Gaps between two labels of one edge and state (the one kept and the one
/// dropped) up to this cost are kept, for the tie check of [`matrix_column`]:
/// the tie window of paths costing up to 5,000,000 (the dearest walks of a
/// region cost about 100,000).
const COLUMN_TIE_GAP: f64 = 1.0;

/// A label of a backward row that another of its edge and state came
/// within [`COLUMN_TIE_GAP`] of, dropped for it ([`matrix_column`]).
#[derive(Clone, Copy)]
struct ColumnGap {
    /// The gap, as [`within_tie`] reads it: a row keeps the strictly
    /// cheaper of two paths that share their finish (the edge before the
    /// destination point's, and the point), as this search does, so
    /// between those only rounding could tell the two apart, and their gap
    /// counts a hundred times.
    gap: f64,
    /// Between two that share their finish, the label the dropped one was
    /// prepended onto (`NO_LABEL` for a dropped destination point), so that
    /// a path through the kept one can be told from it as a row tells
    /// them; else `NO_LABEL`.
    dropped: u32,
}

/// No edge (see `label_end` in [`matrix_column`]).
const NO_EDGE: u32 = u32::MAX;

/// Whether two chains or paths ending at `a` and `b` (destination point,
/// edge before it) share their finish in a row: the same point after the
/// same edge, in the same restriction state (an edge outside every
/// complex restriction is always in the root state).
#[inline]
fn shares_finish(automata: &ComplexAutomata, a: (u32, u32), b: (u32, u32)) -> bool {
    a == b && a.1 != NO_EDGE && !automata.has_states(a.1)
}

/// Whether two paths `gap` apart, the dearer costing about `total`, may lie
/// within the tie window of a row's finish, rounding aside.
#[inline]
fn within_tie(gap: f64, total: f64) -> bool {
    gap <= tie_window(total) * 1.01
}

/// A source's best finish so far in a backward row: the label of the chain
/// it starts and the candidate (index into the row's candidates) it starts
/// from.
struct ColumnFinish {
    label: u32,
    candidate: usize,
    cost: f64,
}

/// The cells of one matrix target from every source (`candidates`, grouped
/// by source in the order of each source's points), as [`matrix_row`] gives
/// them from each source, found by one search backwards from the target's
/// `destinations` instead of one forward per source: for many sources and
/// few targets.
///
/// The search is [`reverse_isochrone`]'s: a label covers its edge and the
/// chain after it to a destination point, and grows by prepending an
/// in-edge of its start node with that edge's cost, the turn and the SAR
/// restriction penalty, restrictions checked on the chain by the backward
/// automaton. A source candidate finishes a chain whose start node its edge
/// ends at, as a row's seed would start it (the rest of its edge, its
/// approach cost, the turn onto the chain unless the candidate traverses
/// nothing and the chain is a lone destination point). Sources settle as a
/// row's targets do, in the order of their costs, ties together and broken
/// as a row breaks them (fewer edges, then smaller edge ids; the direct
/// path along one edge wins ties), with CCH potentials from the open
/// sources once few are left.
///
/// Each path found is then added up forwards along its edges, as the row
/// from its source adds up its labels, so that its cost, distance and
/// duration are the row's to the bit.
///
/// Paths within the tie window of each other are where the two directions
/// may keep different ones: a row keeps the strictly cheaper of two that
/// share a label and breaks ties between finishes, so one that differs
/// near its source by a hair is decided by cost there and by the tie-break
/// here, and the other way round near the target. So a source is reported
/// in [`MatrixColumn::tied`] instead, for a forward row to search, when a
/// label of its path dropped another of the same edge and state within the
/// tie window of the path's cost, or when another finish (or its direct
/// path) came within it. No cut-off, stop or visited-edge budget: the
/// matrix searches those in rows.
pub(crate) fn matrix_column(
    graph: SearchGraph<'_>,
    state: &mut SearchState,
    query: &AnalysisQuery<'_>,
    destinations: &[AnalysisPoint],
    candidates: &[MatrixSourceCandidate],
    source_count: usize,
    keep_edges: bool,
) -> MatrixColumn {
    let scratch = std::mem::take(&mut state.cch_scratch).map(std::cell::RefCell::new);
    let column = matrix_column_with(
        graph,
        state,
        query,
        destinations,
        candidates,
        source_count,
        keep_edges,
        &scratch,
    );
    state.cch_scratch = scratch.map(std::cell::RefCell::into_inner);
    column
}

/// [`matrix_column`] with the CCH potential scratch taken out of `state`.
fn matrix_column_with(
    graph: SearchGraph<'_>,
    state: &mut SearchState,
    query: &AnalysisQuery<'_>,
    destinations: &[AnalysisPoint],
    candidates: &[MatrixSourceCandidate],
    source_count: usize,
    keep_edges: bool,
    scratch: &[std::cell::RefCell<PotentialScratch>; 4],
) -> MatrixColumn {
    let automata = graph.complex_automata(query.profile_bit);
    let mut search = Expansion {
        g: graph,
        q: query,
        automata,
        state,
        seq: 0,
        limit: None,
        within_queued: 0,
        within_flags: Vec::new(),
        first_label: 0,
        pending_within: false,
    };
    let mut column = MatrixColumn {
        paths: vec![None; source_count],
        counters: AnalysisCounters::default(),
        interrupted: false,
        tied: Vec::new(),
    };
    let first_label = search.state.analysis_labels.len() as u32;
    search.first_label = first_label;
    // Per label: the destination point its chain ends at, and the edge
    // before that point's (`NO_EDGE` while the chain is the point alone).
    let mut label_end = Vec::<(u32, u32)>::new();
    let end_of = |label_end: &[(u32, u32)], label: u32| label_end[(label - first_label) as usize];
    // Per label kept over another of its edge and state within
    // `COLUMN_TIE_GAP`, the closest such call (see `ColumnGap`).
    let mut gaps = FxHashMap::<u32, ColumnGap>::default();
    // Records the gap between a label at `cost` ending at `end`, about to
    // be pushed on `edge` in `chain_state` onto `pred`, and the label
    // there: on the label kept, the one there or the new one (numbered
    // next).
    let note_gap = |gaps: &mut FxHashMap<u32, ColumnGap>,
                    state: &SearchState,
                    label_end: &[(u32, u32)],
                    edge: u32,
                    chain_state: u32,
                    cost: f64,
                    end: (u32, u32),
                    pred: u32| {
        let slot = state.slot(edge, chain_state);
        if slot == NO_LABEL {
            return;
        }
        let existing = state.analysis_labels[slot as usize];
        let gap = (cost - existing.cost).abs();
        if gap > COLUMN_TIE_GAP {
            return;
        }
        let (kept, dropped) = if existing.cost <= cost {
            (slot, pred)
        } else {
            (state.analysis_labels.len() as u32, existing.pred)
        };
        let shared = shares_finish(automata, end, end_of(label_end, slot));
        let call = ColumnGap {
            gap: if shared { gap * 100.0 } else { gap },
            dropped: if shared { dropped } else { NO_LABEL },
        };
        gaps.entry(kept)
            .and_modify(|closest| {
                if call.gap < closest.gap {
                    *closest = call;
                } else if call.gap == closest.gap {
                    // Two as close: not one to settle by `row_choice`.
                    closest.dropped = NO_LABEL;
                }
            })
            .or_insert(call);
    };

    // Each source's candidates (a run of `candidates`), in order.
    let mut source_start = vec![0usize; source_count + 1];
    for candidate in candidates {
        source_start[candidate.source + 1] += 1;
    }
    for source in 0..source_count {
        source_start[source + 1] += source_start[source];
    }
    debug_assert!(
        candidates
            .windows(2)
            .all(|pair| pair[0].source <= pair[1].source)
    );
    let points = candidates
        .iter()
        .map(|candidate| candidate.point)
        .collect::<Vec<_>>();
    let origins_of = |source: usize| &points[source_start[source]..source_start[source + 1]];

    // A destination ahead of an origin on the same edge is reached directly,
    // as in the row from that source.
    let searched = (0..source_count)
        .map(|source| source_start[source + 1] > source_start[source])
        .collect::<Vec<_>>();
    let direct = (0..source_count)
        .map(|source| {
            if !searched[source] {
                return None;
            }
            direct_same_edge(
                graph,
                query,
                origins_of(source),
                destinations.iter().copied(),
            )
        })
        .collect::<Vec<_>>();
    let direct_total = direct
        .iter()
        .map(|direct| direct.as_ref().map_or(f64::INFINITY, |(total, _)| *total))
        .collect::<Vec<_>>();

    // Candidates by the node their edge ends at, where they finish chains.
    let mut candidates_by_node = FxHashMap::<u32, Vec<usize>>::default();
    for (index, candidate) in candidates.iter().enumerate() {
        candidates_by_node
            .entry(graph.edge_target[candidate.point.edge as usize])
            .or_default()
            .push(index);
    }
    let mut open_sources = searched.iter().filter(|searched| **searched).count();
    if open_sources == 0 {
        return column;
    }

    // Goal direction as in a row, reversed: a source candidate's node
    // counts at what its start adds there (the rest of its edge and its
    // approach cost), and the potentials are built once few nodes are open.
    let source_node = |candidate: &MatrixSourceCandidate| {
        let point = candidate.point;
        let cost = f64::from(query.edge_cost(graph, point.edge));
        let offset = cost * (1.0 - point.fraction).clamp(0.0, 1.0) + point.approach;
        (cost.is_finite() && !offset.is_nan())
            .then_some((graph.edge_target[point.edge as usize], offset))
    };
    let candidates_of =
        |source: usize| candidates[source_start[source]..source_start[source + 1]].iter();
    let open_source_nodes = |open: &[bool]| {
        let mut nodes = (0..source_count)
            .filter(|source| open[*source])
            .flat_map(&candidates_of)
            .filter_map(source_node)
            .collect::<Vec<_>>();
        nodes.sort_unstable_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
        nodes.dedup_by_key(|(node, _)| *node);
        nodes
    };
    let mut node_open = FxHashMap::<u32, u32>::default();
    for source in (0..source_count).filter(|source| searched[*source]) {
        let mut nodes = candidates_of(source)
            .filter_map(source_node)
            .map(|(node, _)| node)
            .collect::<Vec<_>>();
        nodes.sort_unstable();
        nodes.dedup();
        for node in nodes {
            *node_open.entry(node).or_default() += 1;
        }
    }
    let mut open_node_count = node_open.len();
    let mut open = searched;
    let plan = match &query.request_metric {
        Some(metric) => super::request_plan(graph, metric),
        None => super::potential_plan(
            graph,
            &query.column,
            &query.cost_overrides,
            !query.gates.is_empty(),
        ),
    };
    let potential_for = |open: &[bool], open_node_count: usize| match &plan {
        Some(plan) if open_node_count <= cch_max_target_nodes() => {
            let nodes = open_source_nodes(open);
            if nodes.is_empty() || nodes.len() > cch_max_target_nodes() {
                TargetPotential::None
            } else {
                TargetPotential::Cch(plan.potential_with_offsets(
                    &nodes,
                    true,
                    &query.gates,
                    &scratch[1],
                    &scratch[3],
                ))
            }
        }
        _ => TargetPotential::None,
    };
    let mut potential = potential_for(&open, open_node_count);
    let front = |edge: u32| graph.edge_source(edge as usize);

    // The backward restriction state of `previous` prepended to a chain in
    // `chain_state` that starts with `edge`, with the SAR penalty of the
    // restrictions that completes; `None` when one bans it.
    let prepend = |chain_state: u32, previous: u32, edge: u32| -> Option<(u32, f64)> {
        let simple = graph.simple_restricted(previous, edge, query.profile_bit);
        match query.restriction_penalty {
            None => {
                if simple {
                    return None;
                }
                automata
                    .backward_prepend(&graph, chain_state, previous)
                    .map(|next| (next, 0.0))
            }
            Some(penalty) => {
                let (next, complex) = automata.backward_step(&graph, chain_state, previous);
                Some((next, penalty * f64::from(u32::from(simple) + complex)))
            }
        }
    };

    // Seeds: each destination point covers its edge up to the point, plus
    // its approach cost, as a row's finish charges them.
    for (index, destination) in destinations.iter().enumerate() {
        let cost = search.cost(destination.edge);
        if !cost.is_finite() {
            continue;
        }
        let start = cost * destination.fraction.clamp(0.0, 1.0) + destination.approach;
        let priority = start + potential.bound(front(destination.edge));
        if !priority.is_finite() {
            continue;
        }
        // A one-edge chain never holds a whole forbidden sequence.
        let chain_state = automata.backward_step(&graph, ROOT, destination.edge).0;
        let end = (index as u32, NO_EDGE);
        note_gap(
            &mut gaps,
            search.state,
            &label_end,
            destination.edge,
            chain_state,
            start,
            end,
            NO_LABEL,
        );
        if search.push(
            destination.edge,
            NO_LABEL,
            start,
            0.0,
            0.0,
            priority,
            chain_state,
        ) {
            label_end.push(end);
        }
    }
    // The edges of the chain at `label`, in path order (`label`'s first,
    // the destination point's last).
    let chain = |label: u32, analysis_labels: &[AnalysisLabel]| {
        let mut edges = Vec::new();
        let mut current = label;
        while current != NO_LABEL {
            edges.push(analysis_labels[current as usize].edge);
            current = analysis_labels[current as usize].pred;
        }
        edges
    };
    // Whether starting at `origin` repeats the destination point's edge, as
    // a row's finish there would (`finish_repeats` in [`matrix_row`]): the
    // chain traverses it again before its end, or the origin's own piece of
    // it overlaps the destination's.
    let start_repeats = |label: u32,
                         origin: AnalysisPoint,
                         traversed: bool,
                         label_end: &[(u32, u32)],
                         analysis_labels: &[AnalysisLabel]| {
        let destination = destinations[end_of(label_end, label).0 as usize];
        let mut current = label;
        while current != NO_LABEL {
            let entry = analysis_labels[current as usize];
            if entry.pred != NO_LABEL && entry.edge == destination.edge {
                return true;
            }
            current = entry.pred;
        }
        traversed
            && origin.edge == destination.edge
            && origin.fraction.clamp(0.0, 1.0) <= destination.fraction.clamp(0.0, 1.0)
    };

    let mut best = (0..source_count)
        .map(|_| None::<ColumnFinish>)
        .collect::<Vec<_>>();
    // Per source: the least cost of its other finishes evaluated, and
    // whether one came within the tie window of its direct path.
    let mut runner_up = vec![f64::INFINITY; source_count];
    let mut tied = vec![false; source_count];
    let best_cost = |best: &[Option<ColumnFinish>], source: usize| {
        best[source]
            .as_ref()
            .map_or(f64::INFINITY, |finish| finish.cost)
            .min(direct_total[source])
    };
    let mut open_bests = std::collections::BinaryHeap::<OpenBest>::new();
    for source in (0..source_count).filter(|source| open[*source]) {
        let cost = best_cost(&best, source);
        if cost.is_finite() {
            open_bests.push(OpenBest {
                cost,
                target: source,
            });
        }
    }
    let least_open_best = |open_bests: &mut std::collections::BinaryHeap<OpenBest>,
                           best: &[Option<ColumnFinish>],
                           open: &[bool]| {
        while let Some(top) = open_bests.peek() {
            if open[top.target] && best_cost(best, top.target) == top.cost {
                return top.cost;
            }
            open_bests.pop();
        }
        f64::INFINITY
    };
    let mut settle_at = least_open_best(&mut open_bests, &best, &open);
    let close = |source: usize,
                 open: &mut [bool],
                 node_open: &mut FxHashMap<u32, u32>,
                 open_node_count: &mut usize| {
        open[source] = false;
        let mut nodes = candidates_of(source)
            .filter_map(source_node)
            .map(|(node, _)| node)
            .collect::<Vec<_>>();
        nodes.sort_unstable();
        nodes.dedup();
        for node in nodes {
            if let Some(count) = node_open.get_mut(&node) {
                *count -= 1;
                if *count == 0 {
                    *open_node_count -= 1;
                }
            }
        }
    };
    'search: while let Some((label_index, label, label_state, priority)) = search.pop() {
        if priority >= settle_at {
            let was_open = open_sources;
            // Ties are searched too, so the tie-break sees them all.
            while let Some(top) = open_bests.peek().copied() {
                if !open[top.target] || best_cost(&best, top.target) != top.cost {
                    open_bests.pop();
                    continue;
                }
                if top.cost + tie_window(top.cost) >= priority {
                    break;
                }
                open_bests.pop();
                close(top.target, &mut open, &mut node_open, &mut open_node_count);
                open_sources -= 1;
            }
            if open_sources == 0 {
                break;
            }
            settle_at = least_open_best(&mut open_bests, &best, &open);
            if open_sources < was_open {
                let next = potential_for(&open, open_node_count);
                if !matches!(
                    (&potential, &next),
                    (TargetPotential::None, TargetPotential::None)
                ) {
                    potential = next;
                    search.rekey_at(&potential, front);
                }
            }
        }
        column.counters.settled_edge_count += 1;
        let node = front(label.edge);

        if let Some(at_node) = candidates_by_node.get(&node) {
            for &index in at_node {
                let candidate = candidates[index];
                if !open[candidate.source] {
                    continue;
                }
                let origin = candidate.point;
                let edge_cost = search.cost(origin.edge);
                if !edge_cost.is_finite() {
                    continue;
                }
                let remaining = (1.0 - origin.fraction).clamp(0.0, 1.0);
                let traversed = remaining > SEED_TRAVERSED_FRACTION_EPSILON;
                // A candidate that traverses nothing is outside every
                // restriction, and turns onto a lone destination point for
                // free (a row's untraversed seed).
                let penalty = if traversed {
                    match prepend(label_state, origin.edge, label.edge) {
                        Some((_, penalty)) => penalty,
                        None => continue,
                    }
                } else {
                    0.0
                };
                let turn = if traversed || label.pred != NO_LABEL {
                    graph.turn_cost(origin.edge, label.edge)
                } else {
                    0.0
                };
                if !turn.is_finite() {
                    continue;
                }
                let cost = label.cost + turn + penalty + edge_cost * remaining + origin.approach;
                let source = candidate.source;
                // Near the direct path, the row's tie rule decides, on its
                // own sums: leave it to the row.
                if direct_total[source].is_finite()
                    && within_tie((cost - direct_total[source]).abs(), direct_total[source])
                {
                    tied[source] = true;
                }
                #[allow(clippy::neg_cmp_op_on_partial_ord)]
                let may_beat = !(cost >= direct_total[source] - tie_window(direct_total[source]))
                    && best[source]
                        .as_ref()
                        .is_none_or(|current| cost <= current.cost + tie_window(current.cost));
                if !may_beat {
                    if let Some(current) = &best[source] {
                        runner_up[source] = runner_up[source].min(cost.max(current.cost));
                    }
                    continue;
                }
                let labels = &search.state.analysis_labels;
                if start_repeats(label_index, origin, traversed, &label_end, labels) {
                    continue;
                }

                // Ties go to the route search's order: fewer edges, then
                // lexicographically smaller ids (the row's key).
                let key = |label: u32, origin: AnalysisPoint| {
                    let traversed =
                        1.0 - origin.fraction.clamp(0.0, 1.0) > SEED_TRAVERSED_FRACTION_EPSILON;
                    let mut ids = Vec::new();
                    if traversed {
                        ids.push(graph.edge_id(origin.edge as usize));
                    }
                    ids.extend(
                        chain(label, labels)
                            .into_iter()
                            .map(|edge| graph.edge_id(edge as usize)),
                    );
                    (ids.len(), ids)
                };
                // Two paths that share their finish meet on one label of a
                // row, which keeps the strictly cheaper; between other
                // finishes the row breaks ties.
                let finish_end = |label: u32, origin: AnalysisPoint| {
                    let (seed, last) = end_of(&label_end, label);
                    (seed, if last == NO_EDGE { origin.edge } else { last })
                };
                let shared = |current: &ColumnFinish| {
                    shares_finish(
                        automata,
                        finish_end(label_index, origin),
                        finish_end(current.label, candidates[current.candidate].point),
                    )
                };
                // Between two that tie but for rounding, the row keeps the
                // one its label took first (see `row_tie`).
                let mut resolved = false;
                let better = match &best[source] {
                    None => true,
                    Some(current)
                        if shared(current)
                            && within_tie((cost - current.cost).abs() * 100.0, current.cost) =>
                    {
                        let current_origin = candidates[current.candidate].point;
                        let full = |label: u32, origin: AnalysisPoint| {
                            let mut edges = vec![origin.edge];
                            edges.extend(chain(label, labels));
                            edges
                        };
                        match row_tie(
                            graph,
                            query,
                            automata,
                            (origin, &full(label_index, origin), index),
                            (
                                current_origin,
                                &full(current.label, current_origin),
                                current.candidate,
                            ),
                        ) {
                            Some(new_wins) => {
                                resolved = true;
                                new_wins
                            }
                            None => cost < current.cost,
                        }
                    }
                    Some(current) if shared(current) => cost < current.cost,
                    Some(current) => {
                        cost < current.cost - tie_window(current.cost)
                            || ((cost - current.cost).abs() <= tie_window(current.cost)
                                && key(label_index, origin)
                                    < key(current.label, candidates[current.candidate].point))
                    }
                };
                // The other finish's gap to the best, as `gaps` counts them.
                if let Some(current) = best[source].as_ref().filter(|_| !resolved) {
                    let scale = if shared(current) { 100.0 } else { 1.0 };
                    let (kept, other) = if better {
                        (cost, current.cost)
                    } else {
                        (current.cost, cost)
                    };
                    runner_up[source] = runner_up[source].min(kept + (other - kept) * scale);
                }
                if better {
                    best[source] = Some(ColumnFinish {
                        label: label_index,
                        candidate: index,
                        cost,
                    });
                    open_bests.push(OpenBest {
                        cost,
                        target: source,
                    });
                    settle_at = settle_at.min(cost);
                }
            }
        }

        let (seed, last) = end_of(&label_end, label_index);
        for (previous, _) in graph.in_edges(node as usize) {
            column.counters.visited_edge_count += 1;
            if query
                .cancellation
                .interrupted_at(column.counters.visited_edge_count)
            {
                column.interrupted = true;
                break 'search;
            }
            let Some((chain_state, penalty)) = prepend(label_state, previous, label.edge) else {
                continue;
            };
            let edge_cost = search.cost(previous);
            if !edge_cost.is_finite() {
                continue;
            }
            let turn = graph.turn_cost(previous, label.edge) + penalty;
            if !turn.is_finite() {
                continue;
            }
            let cost = label.cost + edge_cost + turn;
            let priority = cost + potential.bound(front(previous));
            if !priority.is_finite() {
                continue;
            }
            let end = (seed, if last == NO_EDGE { previous } else { last });
            note_gap(
                &mut gaps,
                search.state,
                &label_end,
                previous,
                chain_state,
                cost,
                end,
                label_index,
            );
            if search.push(previous, label_index, cost, 0.0, 0.0, priority, chain_state) {
                label_end.push(end);
            }
        }
    }

    // Each path, added up forwards as the row from its source adds it up,
    // unless another came within the tie window.
    for (source, finish) in best.into_iter().enumerate() {
        let Some(finish) = finish else {
            column.paths[source] = direct[source].as_ref().map(|(_, path)| path.clone());
            continue;
        };
        let labels = &search.state.analysis_labels;
        let mut close_call = tied[source]
            || within_tie(runner_up[source] - finish.cost, finish.cost)
            || tie_window(finish.cost) * 1.01 > COLUMN_TIE_GAP;
        let origin = candidates[finish.candidate].point;
        let edges = chain(finish.label, labels);
        // The path's labels within the tie window of one they dropped: those
        // that share their finish with it are settled as the row settles
        // them, if their sums tell (`row_choice`).
        let mut current = finish.label;
        let mut at = 1;
        let mut full = None::<Vec<u32>>;
        while !close_call && current != NO_LABEL {
            if let Some(call) = gaps
                .get(&current)
                .filter(|call| within_tie(call.gap, finish.cost))
            {
                close_call = call.dropped == NO_LABEL || {
                    let full = full.get_or_insert_with(|| {
                        let mut full = vec![origin.edge];
                        full.extend_from_slice(&edges);
                        full
                    });
                    let mut other = full[..=at].to_vec();
                    other.extend(chain(call.dropped, labels));
                    row_choice(graph, query, automata, origin, full, &other, at) != Some(true)
                };
            }
            current = labels[current as usize].pred;
            at += 1;
        }
        if close_call {
            column.tied.push(source);
            continue;
        }
        let destination = destinations[end_of(&label_end, finish.label).0 as usize];
        let path = forward_sums(graph, query, automata, origin, &edges, destination);
        column.paths[source] = Some(if keep_edges {
            let traversed = 1.0 - origin.fraction.clamp(0.0, 1.0) > SEED_TRAVERSED_FRACTION_EPSILON;
            let mut path_edges = Vec::with_capacity(edges.len() + 1);
            if traversed {
                path_edges.push(origin.edge);
            }
            path_edges.extend(edges);
            AnalysisPath {
                edges: path_edges,
                ..path
            }
        } else {
            path
        });
    }
    column
}

/// Which of two paths of one source a row keeps where they meet, when
/// they share their finish and tie but for rounding: `Some(true)` for the
/// first, `Some(false)` for the second, `None` when only the order the row
/// searched in would tell. Each is (origin, its edges from the origin's,
/// its candidate's index; candidates of a source are seeded in index
/// order). The row's label on the first edge of their common end keeps the
/// strictly cheaper of the two, as it adds them up, and else the one pushed
/// first: a seed (every seed is pushed before the search expands), the
/// earlier of two.
fn row_tie(
    graph: SearchGraph<'_>,
    query: &AnalysisQuery<'_>,
    automata: &ComplexAutomata,
    (first_origin, first, first_index): (AnalysisPoint, &[u32], usize),
    (second_origin, second, second_index): (AnalysisPoint, &[u32], usize),
) -> Option<bool> {
    let common = first
        .iter()
        .rev()
        .zip(second.iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let (first_at, second_at) = (first.len() - common, second.len() - common);
    if common == 0 || automata.has_states(first[first_at]) {
        return None;
    }
    let first_cost = forward_prefix_cost(graph, query, automata, first_origin, first, first_at);
    let second_cost = forward_prefix_cost(graph, query, automata, second_origin, second, second_at);
    if first_cost != second_cost {
        return Some(first_cost < second_cost);
    }
    match (first_at == 0, second_at == 0) {
        (true, true) => Some(first_index < second_index),
        (true, false) => Some(true),
        (false, true) => Some(false),
        (false, false) => None,
    }
}

/// Whether a row keeps `path` over `other` (both from `origin`'s edge, the
/// same up to `at`, after which they part, and the same again from some
/// edge on to their end): `None` when only the order the row searched in
/// would tell. The row's label on the first edge of their common end keeps
/// the strictly cheaper of the two, as it adds them up; between equal sums
/// over one edge each of the same two nodes (a road mapped twice), it keeps
/// the one through the edge of the lower index, which it queued first. The
/// backward row kept that one too: its label on `path[at]` keeps the first
/// of the two prepended there, and it queues a node's in-edges in index
/// order.
fn row_choice(
    graph: SearchGraph<'_>,
    query: &AnalysisQuery<'_>,
    automata: &ComplexAutomata,
    origin: AnalysisPoint,
    path: &[u32],
    other: &[u32],
    at: usize,
) -> Option<bool> {
    let common = path
        .iter()
        .rev()
        .zip(other.iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let (path_at, other_at) = (path.len() - common, other.len() - common);
    if common == 0
        || path_at <= at
        || other_at <= at
        || path_at == other_at && path_at == at + 1
        || path[at..=path_at]
            .iter()
            .chain(&other[at + 1..other_at])
            .any(|edge| automata.has_states(*edge))
    {
        return None;
    }
    let kept = forward_prefix_cost(graph, query, automata, origin, path, path_at);
    let dropped = forward_prefix_cost(graph, query, automata, origin, other, other_at);
    if kept != dropped {
        return Some(kept < dropped);
    }
    let (edge, twin) = (path[at + 1] as usize, other[at + 1] as usize);
    (path_at == at + 2
        && other_at == at + 2
        && graph.edge_source(edge) == graph.edge_source(twin)
        && graph.edge_target[edge] == graph.edge_target[twin])
        .then_some(edge < twin)
}

/// The cost of a row's label on `edges[upto]` along `edges` (the origin's
/// edge first), as the row adds it up: its seed, then each edge relaxed.
fn forward_prefix_cost(
    graph: SearchGraph<'_>,
    query: &AnalysisQuery<'_>,
    automata: &ComplexAutomata,
    origin: AnalysisPoint,
    edges: &[u32],
    upto: usize,
) -> f64 {
    let cost_of = |edge: u32| f64::from(query.edge_cost(graph, edge));
    let remaining = (1.0 - origin.fraction).clamp(0.0, 1.0);
    let mut traversed = remaining > SEED_TRAVERSED_FRACTION_EPSILON;
    let mut state = if traversed {
        automata.forward_next(&graph, ROOT, origin.edge)
    } else {
        ROOT
    };
    let mut cost = cost_of(origin.edge) * remaining + origin.approach;
    for pair in edges[..=upto].windows(2) {
        let (previous, next) = (pair[0], pair[1]);
        let paid = row_penalty(graph, query, automata, state, previous, traversed, next);
        cost = cost + cost_of(next) + graph.turn_cost(previous, next) + paid;
        state = automata.forward_next(&graph, state, next);
        traversed = true;
    }
    cost
}

/// `Expansion::restriction_penalty` of a move a found path makes (so not
/// banned): the SAR penalty, else nothing.
fn row_penalty(
    graph: SearchGraph<'_>,
    query: &AnalysisQuery<'_>,
    automata: &ComplexAutomata,
    state: u32,
    from: u32,
    traversed: bool,
    to: u32,
) -> f64 {
    match query.restriction_penalty {
        None => 0.0,
        Some(penalty) => {
            let simple = traversed && graph.simple_restricted(from, to, query.profile_bit);
            penalty * f64::from(u32::from(simple) + automata.forbidden_count(state, to))
        }
    }
}

/// The path from `origin` along `edges` (the last on `destination`'s edge)
/// added up as [`matrix_row`] adds up its labels and finish: its cost
/// without approach costs, distance and duration, with both access
/// stretches, to the same bits. No edges.
fn forward_sums(
    graph: SearchGraph<'_>,
    query: &AnalysisQuery<'_>,
    automata: &ComplexAutomata,
    origin: AnalysisPoint,
    edges: &[u32],
    destination: AnalysisPoint,
) -> AnalysisPath {
    let column = &query.column;
    let cost_of = |edge: u32| f64::from(query.edge_cost(graph, edge));
    let penalty = |state: u32, from: u32, traversed: bool, to: u32| {
        row_penalty(graph, query, automata, state, from, traversed, to)
    };
    let remaining = (1.0 - origin.fraction).clamp(0.0, 1.0);
    let mut traversed = remaining > SEED_TRAVERSED_FRACTION_EPSILON;
    let mut state = if traversed {
        automata.forward_next(&graph, ROOT, origin.edge)
    } else {
        ROOT
    };
    let mut cost = cost_of(origin.edge) * remaining + origin.approach;
    let mut duration_s = f64::from(column.duration(origin.edge)) * remaining;
    let mut distance_m = f64::from(graph.edge_length[origin.edge as usize]) * remaining;
    let mut previous = origin.edge;
    let (last, between) = edges.split_last().expect("a chain ends on its destination");
    debug_assert_eq!(*last, destination.edge);
    for &next in between {
        let paid = penalty(state, previous, traversed, next);
        cost = cost + cost_of(next) + graph.turn_cost(previous, next) + paid;
        duration_s = duration_s
            + graph.junction_delay(column, previous, next)
            + f64::from(column.duration(next));
        distance_m += f64::from(graph.edge_length[next as usize]);
        state = automata.forward_next(&graph, state, next);
        previous = next;
        traversed = true;
    }
    let paid = penalty(state, previous, traversed, destination.edge);
    let (turn, junction_s) = if traversed {
        (
            graph.turn_cost(previous, destination.edge),
            graph.junction_delay(column, previous, destination.edge),
        )
    } else {
        (0.0, 0.0)
    };
    let fraction = destination.fraction.clamp(0.0, 1.0);
    let finish = cost + turn + cost_of(destination.edge) * fraction + destination.approach + paid;
    AnalysisPath {
        edges: Vec::new(),
        cost: finish - origin.approach - destination.approach,
        distance_m: distance_m + f64::from(graph.edge_length[destination.edge as usize]) * fraction,
        duration_s: duration_s
            + junction_s
            + f64::from(column.duration(destination.edge)) * fraction,
    }
    .with_access(origin.access, destination.access)
}

/// Records that `edge` was reached at (`cost`, `duration_s`, `distance_m`),
/// keeping the least of each. `edge_aux` maps a reached edge to its entry;
/// every reached edge is also labelled, so the state's touched list resets
/// it.
fn reach(
    state: &mut SearchState,
    reached: &mut Vec<ReachedEdge>,
    edge: u32,
    (cost, duration_s, distance_m): (f64, f64, f64),
    origin: u16,
) {
    let slot = state.edge_aux.get_mut(edge);
    if *slot == NO_LABEL {
        *slot = reached.len() as u32;
        reached.push(ReachedEdge {
            edge,
            cost,
            duration_s,
            distance_m,
            origins: [origin; 3],
        });
    } else {
        reached[*slot as usize].merge((cost, duration_s, distance_m), origin);
    }
}

/// Every edge reachable from the origin candidates within the largest
/// contour, plus the points where each contour crosses a relaxed edge.
/// `seeding` orders labels by cost or duration and gives each origin point
/// its origin and start offset.
pub(crate) fn isochrone(
    graph: SearchGraph<'_>,
    state: &mut SearchState,
    query: &AnalysisQuery<'_>,
    origins: &[AnalysisPoint],
    contours: &[AnalysisContour],
    seeding: IsochroneSeeding<'_>,
) -> IsochroneOutcome {
    if seeding.reverse {
        return reverse_isochrone(graph, state, query, origins, contours, seeding);
    }
    let contour_reach = ContourReach::of(contours);
    let within = |cost: f64, duration_s: f64, distance_m: f64| {
        contour_reach.within(cost, duration_s, distance_m)
    };
    state.edge_aux.ensure_len(state.edge_label.capacity());
    let mut search = Expansion {
        g: graph,
        q: query,
        automata: graph.complex_automata(query.profile_bit),
        state,
        seq: 0,
        limit: None,
        within_queued: 0,
        within_flags: Vec::new(),
        first_label: 0,
        pending_within: false,
    };
    let mut outcome = IsochroneOutcome::default();
    // The origin of each label, by label index.
    let mut label_origin = Vec::<u16>::new();
    let cross = |crossings: &mut Vec<BoundaryCrossing>,
                 edge: u32,
                 start_fraction: f64,
                 costs: (f64, f64),
                 durations: (f64, f64),
                 distances: (f64, f64),
                 origin: u16| {
        for (index, contour) in contours.iter().enumerate() {
            let (start, end) = contour.metric.of(costs, durations, distances);
            if !(start < contour.limit && contour.limit < end) || end - start <= f64::EPSILON {
                continue;
            }
            let ratio = ((contour.limit - start) / (end - start)).clamp(0.0, 1.0);
            crossings.push(BoundaryCrossing {
                contour: index,
                edge,
                start_fraction,
                end_fraction: start_fraction + (1.0 - start_fraction) * ratio,
                start_metric: start,
                origin,
            });
        }
    };

    for (point, origin) in origins.iter().enumerate() {
        let edge_cost = search.cost(origin.edge);
        if !edge_cost.is_finite() {
            continue;
        }
        // A farther candidate starts at its approach cost. The approach is a
        // penalty, not travel, so time starts at zero (as in matrix rows),
        // or at the origin's start offset. A costed access stretch
        // (`crate::access`) is travel: time and distance start after it.
        let (origin_index, offset_s) = (seeding.origin(point), seeding.offset_s(point));
        let start_s = offset_s + origin.access.duration_s;
        let start_m = origin.access.distance_m;
        let remaining = (1.0 - origin.fraction).clamp(0.0, 1.0);
        let cost = origin.approach + edge_cost * remaining;
        let duration_s = start_s + search.duration(origin.edge) * remaining;
        let distance_m = start_m + f64::from(graph.edge_length[origin.edge as usize]) * remaining;
        cross(
            &mut outcome.crossings,
            origin.edge,
            origin.fraction,
            (origin.approach, cost),
            (start_s, duration_s),
            (start_m, distance_m),
            origin_index,
        );
        // A seed is labelled even beyond every contour (its successors are
        // then out of range too), but only reported when within one.
        let state = search.next_state(ROOT, origin.edge);
        if search.push_by(
            origin.edge,
            NO_LABEL,
            cost,
            duration_s,
            distance_m,
            seeding.key(cost, duration_s),
            state,
            seeding.by_duration,
        ) {
            label_origin.resize(search.state.analysis_labels.len(), 0);
            *label_origin.last_mut().unwrap() = origin_index;
        }
        if within(cost, duration_s, distance_m) {
            reach(
                search.state,
                &mut outcome.reached,
                origin.edge,
                (cost, duration_s, distance_m),
                origin_index,
            );
        }
    }

    'search: while let Some((label_index, label, label_state, _)) = search.pop() {
        outcome.counters.settled_edge_count += 1;
        let origin = label_origin[label_index as usize];
        let node = graph.edge_target[label.edge as usize];
        for next in search.out_edges(node) {
            outcome.counters.visited_edge_count += 1;
            if query
                .max_visited_edge_count
                .is_some_and(|max| outcome.counters.visited_edge_count > max)
                || query
                    .cancellation
                    .interrupted_at(outcome.counters.visited_edge_count)
            {
                outcome.truncated = true;
                break 'search;
            }
            // Isochrone seeds count as traversed.
            let Some(penalty) = search.restriction_penalty(label_state, label.edge, true, next)
            else {
                continue;
            };
            let edge_cost = search.cost(next);
            if !edge_cost.is_finite() {
                continue;
            }
            // A SAR restriction penalty is paid at the junction, like the turn.
            let turn = graph.turn_cost(label.edge, next) + penalty;
            if !turn.is_finite() {
                continue;
            }
            let cost = label.cost + edge_cost + turn;
            // The junction's time is spent before entering `next`, as its turn
            // cost is.
            let entered_s = label.duration_s + search.junction_delay(label.edge, next);
            let duration_s = entered_s + search.duration(next);
            let distance_m = label.distance_m + f64::from(graph.edge_length[next as usize]);
            let metrics = (
                (label.cost + turn, cost),
                (entered_s, duration_s),
                (label.distance_m, distance_m),
            );
            // Re-entering an edge already on this path is never an
            // improvement (it was reached cheaper), so it only matters when it
            // would record a second boundary crossing on that edge, which the
            // tile-backed expansion never produced. Walk the path only then.
            let crosses = contours.iter().any(|contour| {
                let (start, end) = contour.metric.of(metrics.0, metrics.1, metrics.2);
                start < contour.limit && contour.limit < end && end - start > f64::EPSILON
            });
            if crosses && search.path_contains(label_index, next) {
                continue;
            }
            cross(
                &mut outcome.crossings,
                next,
                0.0,
                metrics.0,
                metrics.1,
                metrics.2,
                origin,
            );
            if !within(cost, duration_s, distance_m) {
                continue;
            }
            let state = search.next_state(label_state, next);
            if search.push_by(
                next,
                label_index,
                cost,
                duration_s,
                distance_m,
                seeding.key(cost, duration_s),
                state,
                seeding.by_duration,
            ) {
                label_origin.resize(search.state.analysis_labels.len(), 0);
                *label_origin.last_mut().unwrap() = origin;
            }
            reach(
                search.state,
                &mut outcome.reached,
                next,
                (cost, duration_s, distance_m),
                origin,
            );
        }
    }
    outcome
}

/// Where contour crossings lie on an edge relaxed backwards: the edge is
/// covered from `start_fraction` (at the first value of each pair, nearer
/// the origin) back towards its start (at the second value), and a contour
/// in between is reached at a lower fraction.
fn reverse_crossings(
    crossings: &mut Vec<BoundaryCrossing>,
    contours: &[AnalysisContour],
    edge: u32,
    start_fraction: f64,
    (costs, durations, distances): ((f64, f64), (f64, f64), (f64, f64)),
    origin: u16,
) {
    for (index, contour) in contours.iter().enumerate() {
        let (start, end) = contour.metric.of(costs, durations, distances);
        if !(start < contour.limit && contour.limit < end) || end - start <= f64::EPSILON {
            continue;
        }
        let ratio = ((contour.limit - start) / (end - start)).clamp(0.0, 1.0);
        crossings.push(BoundaryCrossing {
            contour: index,
            edge,
            start_fraction,
            end_fraction: start_fraction * (1.0 - ratio),
            start_metric: start,
            origin,
        });
    }
}

/// Whether a label at `existing` (duration, cost) dominates one at `label`
/// in a fastest-time search: it is faster, or tied on time (up to f32
/// summation noise, 1e-6 of it) and no dearer. Paths from many origins at zero, as
/// an area's roads are, tie on time often; the cheaper one keeps cost
/// contours from depending on which was queued first.
pub(crate) fn faster_or_tied_cheaper(existing: (f64, f64), label: (f64, f64)) -> bool {
    let window = 1e-6 * label.0.abs().max(1.0);
    existing.0 < label.0 - window || (existing.0 <= label.0 + window && existing.1 <= label.1)
}
/// [`isochrone`] towards the origins: every edge from which some origin is
/// reachable within the largest contour, each at the least cost, duration
/// and distance from its start node to an origin, plus the points where each
/// contour crosses an edge. A label covers its edge and the chain of edges
/// after it; it grows by prepending an in-edge of its edge's start node,
/// paying that edge, the turn onto the label's edge and its junction delay,
/// with restrictions checked on the chain (the backward automaton, as the
/// route search's backward side does). An origin point covers its edge from
/// the start up to the point, plus its approach cost; its access stretch is
/// the last travel of the trip, and its start offset is added as time.
pub(crate) fn reverse_isochrone(
    graph: SearchGraph<'_>,
    state: &mut SearchState,
    query: &AnalysisQuery<'_>,
    origins: &[AnalysisPoint],
    contours: &[AnalysisContour],
    seeding: IsochroneSeeding<'_>,
) -> IsochroneOutcome {
    let contour_reach = ContourReach::of(contours);
    let within = |cost: f64, duration_s: f64, distance_m: f64| {
        contour_reach.within(cost, duration_s, distance_m)
    };
    state.edge_aux.ensure_len(state.edge_label.capacity());
    let automata = graph.complex_automata(query.profile_bit);
    let mut search = Expansion {
        g: graph,
        q: query,
        automata,
        state,
        seq: 0,
        limit: None,
        within_queued: 0,
        within_flags: Vec::new(),
        first_label: 0,
        pending_within: false,
    };
    let mut outcome = IsochroneOutcome::default();
    let mut label_origin = Vec::<u16>::new();
    // Ordered by time, paths that tie on time keep the cheaper one, so that
    // which of them is labelled first does not decide what cost and distance
    // contours measure (nor which chain the duplicate-crossing check walks).
    let by_duration = seeding.by_duration;
    let dominates = |cost: f64, duration_s: f64| {
        move |existing: &AnalysisLabel| {
            if !by_duration {
                return existing.cost <= cost;
            }
            faster_or_tied_cheaper((existing.duration_s, existing.cost), (duration_s, cost))
        }
    };
    // The backward restriction state of `previous` prepended to a chain in
    // `state` that starts with `edge`, with the SAR penalty of the
    // restrictions that completes; `None` when one bans it.
    let prepend = |chain_state: u32, previous: u32, edge: u32| -> Option<(u32, f64)> {
        let simple = graph.simple_restricted(previous, edge, query.profile_bit);
        match query.restriction_penalty {
            None => {
                if simple {
                    return None;
                }
                automata
                    .backward_prepend(&graph, chain_state, previous)
                    .map(|next| (next, 0.0))
            }
            Some(penalty) => {
                let (next, complex) = automata.backward_step(&graph, chain_state, previous);
                Some((next, penalty * f64::from(u32::from(simple) + complex)))
            }
        }
    };

    for (point, origin) in origins.iter().enumerate() {
        let edge_cost = search.cost(origin.edge);
        if !edge_cost.is_finite() {
            continue;
        }
        let (origin_index, offset_s) = (seeding.origin(point), seeding.offset_s(point));
        let start_s = offset_s + origin.access.duration_s;
        let start_m = origin.access.distance_m;
        let covered = origin.fraction.clamp(0.0, 1.0);
        let cost = origin.approach + edge_cost * covered;
        let duration_s = start_s + search.duration(origin.edge) * covered;
        let distance_m = start_m + f64::from(graph.edge_length[origin.edge as usize]) * covered;
        reverse_crossings(
            &mut outcome.crossings,
            contours,
            origin.edge,
            covered,
            (
                (origin.approach, cost),
                (start_s, duration_s),
                (start_m, distance_m),
            ),
            origin_index,
        );
        // A one-edge chain never holds a whole forbidden sequence.
        let chain_state = automata.backward_step(&graph, ROOT, origin.edge).0;
        if search.push_unless(
            origin.edge,
            NO_LABEL,
            (cost, duration_s, distance_m),
            seeding.key(cost, duration_s),
            chain_state,
            dominates(cost, duration_s),
        ) {
            label_origin.resize(search.state.analysis_labels.len(), 0);
            *label_origin.last_mut().unwrap() = origin_index;
        }
        if within(cost, duration_s, distance_m) {
            reach(
                search.state,
                &mut outcome.reached,
                origin.edge,
                (cost, duration_s, distance_m),
                origin_index,
            );
        }
    }

    'search: while let Some((label_index, label, label_state, _)) = search.pop() {
        outcome.counters.settled_edge_count += 1;
        let origin = label_origin[label_index as usize];
        let node = graph.edge_source(label.edge as usize);
        for (previous, _) in graph.in_edges(node as usize) {
            outcome.counters.visited_edge_count += 1;
            if query
                .max_visited_edge_count
                .is_some_and(|max| outcome.counters.visited_edge_count > max)
                || query
                    .cancellation
                    .interrupted_at(outcome.counters.visited_edge_count)
            {
                outcome.truncated = true;
                break 'search;
            }
            let Some((chain_state, penalty)) = prepend(label_state, previous, label.edge) else {
                continue;
            };
            let edge_cost = search.cost(previous);
            if !edge_cost.is_finite() {
                continue;
            }
            // A SAR restriction penalty is paid at the junction, like the turn.
            let turn = graph.turn_cost(previous, label.edge) + penalty;
            if !turn.is_finite() {
                continue;
            }
            let cost = label.cost + edge_cost + turn;
            // The junction's time is spent after leaving `previous`, as its
            // turn cost is.
            let left_s = label.duration_s + search.junction_delay(previous, label.edge);
            let duration_s = left_s + search.duration(previous);
            let distance_m = label.distance_m + f64::from(graph.edge_length[previous as usize]);
            let metrics = (
                (label.cost + turn, cost),
                (left_s, duration_s),
                (label.distance_m, distance_m),
            );
            // As forward: an edge already on the chain matters only where it
            // would record a second crossing.
            let crosses = contours.iter().any(|contour| {
                let (start, end) = contour.metric.of(metrics.0, metrics.1, metrics.2);
                start < contour.limit && contour.limit < end && end - start > f64::EPSILON
            });
            if crosses && search.path_contains(label_index, previous) {
                continue;
            }
            reverse_crossings(
                &mut outcome.crossings,
                contours,
                previous,
                1.0,
                metrics,
                origin,
            );
            if !within(cost, duration_s, distance_m) {
                continue;
            }
            if search.push_unless(
                previous,
                label_index,
                (cost, duration_s, distance_m),
                seeding.key(cost, duration_s),
                chain_state,
                dominates(cost, duration_s),
            ) {
                label_origin.resize(search.state.analysis_labels.len(), 0);
                *label_origin.last_mut().unwrap() = origin;
            }
            reach(
                search.state,
                &mut outcome.reached,
                previous,
                (cost, duration_s, distance_m),
                origin,
            );
        }
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Many targets take the bucketed nearest search, which must give every
    /// cell the bound the search over all targets gives, bit for bit.
    #[test]
    fn target_field_buckets_give_the_nearest_of_all_targets() {
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut unit = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 11) as f64 / (1u64 << 53) as f64
        };
        for count in [FIELD_BUCKETED_TARGETS + 1, 1_000, 5_000] {
            // Clustered and spread points over a region the size of a
            // province.
            let points = (0..count)
                .map(|index| {
                    let spread = if index % 3 == 0 { 0.05 } else { 1.0 };
                    let lat = (50.0 + spread * unit()).to_radians();
                    let lng = (19.5 + 1.5 * spread * unit()).to_radians();
                    [lat.cos() * lng.cos(), lat.cos() * lng.sin(), lat.sin()]
                })
                .collect::<Vec<_>>();
            let mut field = TargetField::new(&points);
            for subset in [&points[..], &points[..count / 2 + 1]] {
                field.build(subset);
                let projected = subset
                    .iter()
                    .map(|point| field.project(*point))
                    .collect::<Vec<_>>();
                let half_diagonal =
                    0.5 * (field.cell.0 * field.cell.0 + field.cell.1 * field.cell.1).sqrt();
                for row in 0..FIELD_SIDE {
                    for column in 0..FIELD_SIDE {
                        let centre = (
                            field.min.0 + (column as f64 + 0.5) * field.cell.0,
                            field.min.1 + (row as f64 + 0.5) * field.cell.1,
                        );
                        let nearest = projected
                            .iter()
                            .map(|(x, y)| ((x - centre.0).powi(2) + (y - centre.1).powi(2)).sqrt())
                            .fold(f64::INFINITY, f64::min);
                        let expected = (nearest - half_diagonal - 1e-3).max(0.0);
                        assert_eq!(
                            field.bounds[row * FIELD_SIDE + column].to_bits(),
                            expected.to_bits(),
                            "{count} targets, cell {row} {column}"
                        );
                    }
                }
            }
        }
    }
}
