//! Trip optimisation for small stop sets: the order to visit up to
//! [`MAX_TRIP_STOPS`] stops in that costs least to travel, solved exactly
//! over the matrix between every pair of stops (FEAT-A5).
//!
//! The matrix between the stops is searched once (stops as both sources and
//! targets), so each leg is that matrix's cell: directed, so one-way streets
//! and turn restrictions count, and costed as a route between the two stops
//! would be. Held–Karp dynamic programming over subsets of the stops then
//! finds the cheapest order: `O(2^n · n^2)` steps, about 600,000 for 12
//! stops, so the search of the matrix is the whole cost of a request.
//!
//! The answer is exact with respect to the matrix and deterministic: among
//! orders of equal cost, the lexicographically smallest (by stop index)
//! wins. The dynamic programme runs backwards (the cheapest way to finish
//! from each stop having visited a subset), so the order can then be read
//! forwards, taking at each step the smallest stop that still completes an
//! optimal trip.
//!
//! The order's geometry comes from routing through it:
//! [`OptimizeTripRequest::route_request`] builds that request.

use serde::{Deserialize, Serialize};

use crate::limits::MAX_TRIP_STOPS;
use crate::search::RoutingEngine;
use crate::trip::{RouteOverlay, RouteRequest, apply_query_overlays, invalid_point};
use crate::types::{
    GeoPoint, MobilityProfile, RouteError, RouteMatrixCell, RouteMatrixCellStatus,
    RouteMatrixRequest, RouteOptions,
};

/// Where an optimised trip starts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum TripStart {
    /// At the first stop.
    #[default]
    First,
    /// At whichever stop makes the trip cheapest.
    Any,
}

/// Where an optimised trip ends.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum TripEnd {
    /// At the last stop.
    #[default]
    Last,
    /// At whichever stop makes the trip cheapest.
    Any,
    /// Back at the stop it started from: a round trip. With
    /// [`TripStart::Any`] it starts at the first stop, since a round trip
    /// costs the same from each of its stops.
    ReturnToStart,
}

/// What an optimised trip minimises, summed over its legs. Each leg is the
/// cheapest path by route cost whatever the metric, as a matrix cell is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum TripMetric {
    /// Route cost, what routing itself minimises.
    #[default]
    Cost,
    /// Travel time in seconds.
    TimeSeconds,
    /// Distance in metres.
    DistanceM,
}

/// Stops to visit in the order that costs least
/// ([`RoutingEngine::optimize_trip`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OptimizeTripRequest {
    /// 2 to [`MAX_TRIP_STOPS`] stops, each visited once.
    pub stops: Vec<GeoPoint>,
    pub profile: MobilityProfile,
    /// Where the trip starts: the first stop (the default) or any.
    #[serde(default)]
    pub start: TripStart,
    /// Where the trip ends: the last stop (the default), any, or back at
    /// its start.
    #[serde(default)]
    pub end: TripEnd,
    /// What the order minimises (default: route cost).
    #[serde(default)]
    pub metric: TripMetric,
    #[serde(default)]
    pub options: RouteOptions,
    /// Closures and other overlays, as geometry or package edges, applied as
    /// a route applies them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overlays: Vec<RouteOverlay>,
    /// The time overlay windows are evaluated at (UTC ms), unless the
    /// costing options set `conditional_restriction_eval_at_ms`; absent
    /// both, the time of the request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub departure_at_ms: Option<i64>,
    /// Traffic speeds (see [`crate::traffic`]): rules that set edge speeds by
    /// road class, area, edge or OSM way, in weekly time bands of the
    /// package's local time, evaluated once at the request's evaluation time
    /// (`departure_at_ms`). Absent: the profile's own speeds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub traffic_speeds: Option<crate::TrafficSpeedsRef>,
    /// `false` leaves out the legs' `edge_ids` (the search is the same; the
    /// output is smaller).
    #[serde(default = "include_edge_ids", skip_serializing_if = "is_true")]
    pub include_edge_ids: bool,
}

wayfarer_package::with_setters!(OptimizeTripRequest {
    with_stops(stops: impl IntoIterator<Item = GeoPoint>),
    with_profile(profile: MobilityProfile),
    with_start(start: TripStart),
    with_end(end: TripEnd),
    with_metric(metric: TripMetric),
    with_options(options: RouteOptions),
    with_overlays(overlays: impl IntoIterator<Item = RouteOverlay>),
    with_departure_at_ms(departure_at_ms: Some(i64)),
    with_include_edge_ids(include_edge_ids: bool),
});

fn include_edge_ids() -> bool {
    true
}

fn is_true(value: &bool) -> bool {
    *value
}

impl OptimizeTripRequest {
    /// A trip through `stops` from the first to the last, minimising route
    /// cost.
    pub fn new(stops: Vec<GeoPoint>, profile: MobilityProfile) -> Self {
        Self {
            stops,
            profile,
            start: TripStart::First,
            end: TripEnd::Last,
            metric: TripMetric::Cost,
            options: RouteOptions::default(),
            overlays: Vec::new(),
            departure_at_ms: None,
            traffic_speeds: None,
            include_edge_ids: true,
        }
    }

    /// Checks the request against [`crate::limits`]: 2 to
    /// [`MAX_TRIP_STOPS`] stops, valid coordinates, and the overlays and
    /// options a matrix accepts. [`RoutingEngine::optimize_trip`] runs it
    /// first.
    pub fn validate(&self) -> Result<(), RouteError> {
        if self.stops.len() > MAX_TRIP_STOPS {
            return Err(RouteError::RequestTooLarge { what: "trip stops" });
        }
        if self.stops.len() < 2 {
            return Err(RouteError::InvalidRequest {
                reason: "a trip needs at least two stops",
            });
        }
        if self.stops.iter().copied().any(invalid_point) {
            return Err(RouteError::InvalidRequest {
                reason: "location coordinates",
            });
        }
        self.matrix().validate()
    }

    /// The route through `result`'s order, for its geometry, maneuvers and
    /// legs: the stops in that order (and the first again on a round trip),
    /// with this request's profile, options, overlays and departure time.
    /// Its legs are routed as any route's are, so they may differ slightly
    /// from the matrix cells the order was chosen by.
    pub fn route_request(&self, result: &OptimizeTripResult) -> RouteRequest {
        let mut points = result
            .order
            .iter()
            .map(|stop| self.stops[*stop])
            .collect::<Vec<_>>();
        if self.end == TripEnd::ReturnToStart
            && let Some(first) = points.first().copied()
        {
            points.push(first);
        }
        let mut request = RouteRequest::through(points, self.profile);
        request.options = self.options.clone();
        request.overlays = self.overlays.clone();
        request.departure_at_ms = self.departure_at_ms;
        request.traffic_speeds = self.traffic_speeds.clone();
        request
    }

    /// The matrix between every pair of stops.
    fn matrix(&self) -> RouteMatrixRequest {
        RouteMatrixRequest {
            sources: self.stops.clone(),
            targets: self.stops.clone(),
            profile: self.profile,
            options: self.options.clone(),
            overlays: self.overlays.clone(),
            departure_at_ms: self.departure_at_ms,
            traffic_speeds: self.traffic_speeds.clone(),
            include_edge_ids: self.include_edge_ids,
            max_duration_s: None,
            max_distance_m: None,
        }
    }
}

/// One leg of an optimised trip: the matrix cell between two consecutive
/// stops.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct TripLeg {
    pub from_index: usize,
    pub to_index: usize,
    pub cost: f64,
    pub distance_m: f64,
    pub duration_s: f64,
    pub edge_ids: Vec<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct OptimizeTripResult {
    pub stop_count: usize,
    /// Every stop's index once, in visiting order. A round trip's return to
    /// the first is its last leg, not repeated here.
    pub order: Vec<usize>,
    /// One per pair of consecutive stops in `order`, and on a round trip
    /// one more back to the first.
    pub legs: Vec<TripLeg>,
    /// The legs' route cost, summed.
    pub cost: f64,
    /// The legs' distance, summed.
    pub distance_m: f64,
    /// The legs' travel time, summed.
    pub duration_s: f64,
    /// Matrix rows searched.
    pub row_count: usize,
    /// Out-edges examined, summed over every search.
    pub visited_edge_count: usize,
}

impl RoutingEngine {
    /// The order to visit `request.stops` in that minimises
    /// `request.metric` over the matrix between every pair of stops, with
    /// the start and end the request fixes, and each leg's cell. Exact:
    /// Held–Karp over the matrix, ties to the lexicographically smallest
    /// order. A request that fails [`OptimizeTripRequest::validate`] fails
    /// with its reason; so does one that is cancelled, one with a stop that
    /// has no road within reach (`no_candidate`), one whose matrix exceeds
    /// its visited-edge budget, and one with no order whose every leg is
    /// reachable (`disconnected` when every missing leg crosses road graph
    /// components, `no_path` otherwise).
    pub fn optimize_trip(
        &self,
        mut request: OptimizeTripRequest,
    ) -> Result<OptimizeTripResult, RouteError> {
        request.validate()?;
        let access = self.route_graph_view();
        if !access.is_ready() {
            return Err(RouteError::GraphNotReady);
        }
        if !access.has_route_edges_for_profile(request.profile) {
            return Err(RouteError::ImpossibleMobilityProfile {
                profile: request.profile,
            });
        }
        self.validate_sar(&request.options, request.profile)?;
        // Overlays are applied once, here, so that a failure is the
        // request's error rather than every cell's.
        apply_query_overlays(
            self,
            &request.overlays,
            request.traffic_speeds.as_ref(),
            request.profile,
            request.departure_at_ms,
            &mut request.options,
        )?;
        request.overlays.clear();
        request.traffic_speeds = None;
        request.options.cancellation.check()?;

        let matrix = self.matrix(request.matrix());
        request.options.cancellation.check()?;
        let n = request.stops.len();
        let cell = |from: usize, to: usize| &matrix.cells[from * n + to];
        if (0..n).any(|stop| {
            (0..n)
                .filter(|other| *other != stop)
                .all(|other| cell(stop, other).status == RouteMatrixCellStatus::NoCandidate)
        }) {
            return Err(RouteError::NoCandidate { endpoint: "stop" });
        }
        // A leg the search gave up on may be cheaper than any it found, so
        // no order is known to be optimal.
        if let Some(failed) = matrix
            .cells
            .iter()
            .find(|cell| cell.source_index != cell.target_index && is_failed(cell))
        {
            return Err(match failed.failure_reason.as_deref() {
                Some("search_budget_exceeded") => RouteError::SearchBudgetExceeded {
                    visited_edge_count: matrix.visited_edge_count,
                    max_visited_edge_count: request.options.max_visited_edge_count.unwrap_or(0),
                },
                _ => RouteError::NoPath {
                    visited_edge_count: matrix.visited_edge_count,
                },
            });
        }

        let weights = (0..n)
            .map(|from| {
                (0..n)
                    .map(|to| leg_weight(cell(from, to), request.metric))
                    .collect()
            })
            .collect::<Vec<Vec<f64>>>();
        let Some(order) = cheapest_order(&weights, request.start, request.end) else {
            let disconnected = matrix.cells.iter().all(|cell| {
                cell.status == RouteMatrixCellStatus::Reachable
                    || cell.source_index == cell.target_index
                    || cell.failure_reason.as_deref() == Some("disconnected")
            });
            return Err(if disconnected {
                RouteError::Disconnected
            } else {
                RouteError::NoPath {
                    visited_edge_count: matrix.visited_edge_count,
                }
            });
        };

        let mut stops = order.clone();
        if request.end == TripEnd::ReturnToStart {
            stops.push(order[0]);
        }
        let legs = stops
            .windows(2)
            .map(|pair| {
                let leg = cell(pair[0], pair[1]);
                TripLeg {
                    from_index: pair[0],
                    to_index: pair[1],
                    cost: leg.cost.unwrap_or_default(),
                    distance_m: leg.distance_m.unwrap_or_default(),
                    duration_s: leg.duration_s.unwrap_or_default(),
                    edge_ids: leg.edge_ids.clone(),
                }
            })
            .collect::<Vec<_>>();
        Ok(OptimizeTripResult {
            stop_count: n,
            order,
            cost: legs.iter().map(|leg| leg.cost).sum(),
            distance_m: legs.iter().map(|leg| leg.distance_m).sum(),
            duration_s: legs.iter().map(|leg| leg.duration_s).sum(),
            legs,
            row_count: matrix.source_expansion_count,
            visited_edge_count: matrix.visited_edge_count,
        })
    }
}

fn is_failed(cell: &RouteMatrixCell) -> bool {
    cell.status == RouteMatrixCellStatus::Failed
}

/// A leg's weight by `metric`; infinite when the leg is unreachable.
fn leg_weight(cell: &RouteMatrixCell, metric: TripMetric) -> f64 {
    if cell.source_index == cell.target_index {
        return 0.0;
    }
    if cell.status != RouteMatrixCellStatus::Reachable {
        return f64::INFINITY;
    }
    match metric {
        TripMetric::Cost => cell.cost,
        TripMetric::TimeSeconds => cell.duration_s,
        TripMetric::DistanceM => cell.distance_m,
    }
    .unwrap_or(f64::INFINITY)
}

/// The order of every stop that minimises the sum of `weights[from][to]`
/// over its legs (and the leg back to its first stop when `end` is
/// [`TripEnd::ReturnToStart`]), starting and ending as `start` and `end`
/// allow; the lexicographically smallest among equal sums. `None` when
/// every order has an infinite (unreachable) leg. `weights` is square, with
/// 1 to [`MAX_TRIP_STOPS`] rows.
///
/// `rest[mask][v]` is the least weight that finishes the trip from stop `v`
/// having visited the stops in `mask` (which holds `v`): over the stops not
/// in it, then to the end. Filled from the full mask down, it is the
/// minimum of `weights[v][u] + rest[mask | u][u]` over the unvisited `u`,
/// so reading the order forwards and taking the smallest `u` whose sum
/// equals `rest[mask][v]` exactly gives the smallest optimal order.
pub(crate) fn cheapest_order(
    weights: &[Vec<f64>],
    start: TripStart,
    end: TripEnd,
) -> Option<Vec<usize>> {
    let n = weights.len();
    assert!(
        (1..=MAX_TRIP_STOPS).contains(&n) && weights.iter().all(|row| row.len() == n),
        "a square matrix of 1 to {MAX_TRIP_STOPS} stops"
    );
    let full = (1usize << n) - 1;
    // A round trip costs the same from each of its stops: start at the
    // first.
    let start = if end == TripEnd::ReturnToStart {
        TripStart::First
    } else {
        start
    };
    let finish = |stop: usize| match end {
        TripEnd::Last if stop == n - 1 => 0.0,
        TripEnd::Last => f64::INFINITY,
        TripEnd::Any => 0.0,
        TripEnd::ReturnToStart if n == 1 => 0.0,
        TripEnd::ReturnToStart => weights[stop][0],
    };
    let mut rest = vec![f64::INFINITY; (full + 1) * n];
    for mask in (1..=full).rev() {
        for stop in (0..n).filter(|stop| mask & (1 << stop) != 0) {
            rest[mask * n + stop] = if mask == full {
                finish(stop)
            } else {
                let mut best = f64::INFINITY;
                for next in (0..n).filter(|next| mask & (1 << next) == 0) {
                    let through = weights[stop][next] + rest[(mask | (1 << next)) * n + next];
                    if through < best {
                        best = through;
                    }
                }
                best
            };
        }
    }

    let starts = match start {
        TripStart::First => 0..1,
        TripStart::Any => 0..n,
    };
    let mut first = None;
    let mut best = f64::INFINITY;
    for stop in starts {
        let total = rest[(1 << stop) * n + stop];
        if total < best {
            best = total;
            first = Some(stop);
        }
    }
    let mut stop = first?;
    let mut mask = 1 << stop;
    let mut order = Vec::with_capacity(n);
    order.push(stop);
    while mask != full {
        let remaining = rest[mask * n + stop];
        let next = (0..n)
            .find(|next| {
                mask & (1 << next) == 0
                    && weights[stop][*next] + rest[(mask | (1 << next)) * n + next] == remaining
            })
            .expect("a finite rest is the sum of some next stop's leg and rest");
        mask |= 1 << next;
        order.push(next);
        stop = next;
    }
    Some(order)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every order the start and end allow, by brute force: the least
    /// total and the lexicographically smallest order with it.
    fn brute_force(
        weights: &[Vec<f64>],
        start: TripStart,
        end: TripEnd,
    ) -> Option<(f64, Vec<usize>)> {
        fn permutations(items: &mut Vec<usize>, k: usize, out: &mut Vec<Vec<usize>>) {
            if k == items.len() {
                out.push(items.clone());
                return;
            }
            for i in k..items.len() {
                items.swap(k, i);
                permutations(items, k + 1, out);
                items.swap(k, i);
            }
        }
        let n = weights.len();
        let mut all = Vec::new();
        permutations(&mut (0..n).collect(), 0, &mut all);
        all.sort();
        let mut best: Option<(f64, Vec<usize>)> = None;
        for order in all {
            let round = end == TripEnd::ReturnToStart;
            if (start == TripStart::First || round) && order[0] != 0 {
                continue;
            }
            if end == TripEnd::Last && order[n - 1] != n - 1 {
                continue;
            }
            let mut total: f64 = order.windows(2).map(|pair| weights[pair[0]][pair[1]]).sum();
            if round && n > 1 {
                total += weights[order[n - 1]][order[0]];
            }
            if total.is_finite() && best.as_ref().is_none_or(|(least, _)| total < *least) {
                best = Some((total, order));
            }
        }
        best
    }

    fn total(weights: &[Vec<f64>], order: &[usize], end: TripEnd) -> f64 {
        let mut total: f64 = order.windows(2).map(|pair| weights[pair[0]][pair[1]]).sum();
        if end == TripEnd::ReturnToStart && order.len() > 1 {
            total += weights[order[order.len() - 1]][order[0]];
        }
        total
    }

    /// A deterministic xorshift generator.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
    }

    const ENDS: [(TripStart, TripEnd); 6] = [
        (TripStart::First, TripEnd::Last),
        (TripStart::First, TripEnd::Any),
        (TripStart::First, TripEnd::ReturnToStart),
        (TripStart::Any, TripEnd::Last),
        (TripStart::Any, TripEnd::Any),
        (TripStart::Any, TripEnd::ReturnToStart),
    ];

    /// Held–Karp agrees with brute force on random asymmetric matrices, with
    /// small integer weights (so many ties) and unreachable legs: the same
    /// total and the same smallest order.
    #[test]
    fn cheapest_order_matches_brute_force() {
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        for n in 1..=7 {
            for round in 0..40u32 {
                let weights = (0..n)
                    .map(|from| {
                        (0..n)
                            .map(|to| match rng.next() % 12 {
                                _ if from == to => 0.0,
                                0 if !round.is_multiple_of(2) => f64::INFINITY,
                                value => value as f64,
                            })
                            .collect()
                    })
                    .collect::<Vec<Vec<f64>>>();
                for (start, end) in ENDS {
                    let expected = brute_force(&weights, start, end);
                    let order = cheapest_order(&weights, start, end);
                    let context = format!("n={n} {start:?} {end:?} {weights:?}");
                    match expected {
                        None => assert_eq!(order, None, "{context}"),
                        Some((least, smallest)) => {
                            let order = order.expect(&context);
                            assert_eq!(total(&weights, &order, end), least, "{context}");
                            assert_eq!(order, smallest, "{context}");
                        }
                    }
                }
            }
        }
    }

    /// Twelve stops, the limit, solve; the order is a permutation that
    /// starts and ends where it must and is no worse than the given order.
    #[test]
    fn twelve_stops_solve() {
        let mut rng = Rng(42);
        let n = MAX_TRIP_STOPS;
        let weights = (0..n)
            .map(|from| {
                (0..n)
                    .map(|to| {
                        if from == to {
                            0.0
                        } else {
                            (rng.next() % 1_000) as f64
                        }
                    })
                    .collect()
            })
            .collect::<Vec<Vec<f64>>>();
        for (start, end) in ENDS {
            let order = cheapest_order(&weights, start, end).unwrap();
            let mut sorted = order.clone();
            sorted.sort_unstable();
            assert_eq!(sorted, (0..n).collect::<Vec<_>>());
            if start == TripStart::First || end == TripEnd::ReturnToStart {
                assert_eq!(order[0], 0);
            }
            if end == TripEnd::Last {
                assert_eq!(order[n - 1], n - 1);
            }
            let identity = (0..n).collect::<Vec<_>>();
            assert!(total(&weights, &order, end) <= total(&weights, &identity, end));
        }
    }

    /// Points on a line, given out of order: the trip visits them in line
    /// order, whichever way the ends allow.
    #[test]
    fn stops_on_a_line_are_visited_in_line_order() {
        let positions = [0.0, 5.0, 2.0, 9.0, 7.0];
        let weights = positions
            .iter()
            .map(|from: &f64| positions.iter().map(|to| (to - from).abs()).collect())
            .collect::<Vec<Vec<f64>>>();
        assert_eq!(
            cheapest_order(&weights, TripStart::First, TripEnd::Any),
            Some(vec![0, 2, 1, 4, 3])
        );
        assert_eq!(
            cheapest_order(&weights, TripStart::First, TripEnd::Last),
            Some(vec![0, 2, 1, 3, 4])
        );
        assert_eq!(
            cheapest_order(&weights, TripStart::Any, TripEnd::Any),
            Some(vec![0, 2, 1, 4, 3])
        );
    }
}
