//! Turn costs over a package's sections, and the turn metrics made of them:
//! what a turn CCH ([`wayfarer_package::turn_cch`]) weighs its arcs with.
//! The engine evaluates turn costs while it searches; the compiler does to
//! store a package's turn metrics
//! ([`wayfarer_package::turn_metric`], `docs/design/stored-turn-metrics.md`),
//! so both read them from here.
//!
//! A turn `e → f` of a metric weighs its cost ([`turn_cost`]), the profile's
//! barrier at the node between ([`barrier_cost`]) and the stored cost of
//! `f`, rounded down to f32; it is unusable when the profile's simple
//! restrictions ban it, or, to a vehicle, one of several turns the path has
//! come through ([`turn_states`]).

use rayon::prelude::*;
use wayfarer_package::MobilityProfile;
use wayfarer_package::barrier::{BarrierAccess, BarrierEffect};
use wayfarer_package::cch::{CchGraph, round_down};
use wayfarer_package::cch_push::customize_pushing;
use wayfarer_package::format::{
    EDGE_FLAG_BARRIER_AT_TARGET, EDGE_FLAG_LINK, EDGE_FLAG_SHAPE_REVERSED,
    EDGE_FLAG_SIMPLE_RESTRICTION_FROM, NO_HEADING, NO_TOKEN, PackageFile, RoutingPackageError,
    Sections,
};
use wayfarer_package::turn_cch::{
    DerivedOrder, TurnGraph, TurnStates, TurnTopology, derived_ranks,
};
use wayfarer_package::turn_metric::{DirectedArcs, TurnMetrics, is_customized, metric_bit};

use crate::{
    EdgeCostFlags, TURN_COST_SECONDS_PER_METRE_EQUIVALENT, U_TURN_COST_METRE_EQUIVALENTS,
    heading_delta, sorted_token_sets_intersect,
};

/// The revision of what a stored turn metric counts beyond the stored costs:
/// [`turn_cost`], [`barrier_cost`] with [`gate_s`], and which turns the
/// restrictions ban. Bump it with any change to them (a test pins their
/// values): an engine reads only metrics of its own revision, and builds
/// the others when asked to.
pub const TURN_COST_REVISION: u32 = 2;

/// Seconds a vehicle loses passing a gate.
pub const GATE_VEHICLE_S: f64 = 30.0;
/// Seconds a walker loses passing a gate or a stile.
pub const GATE_ON_FOOT_S: f64 = 10.0;

/// The seconds `profile` loses passing a gate.
pub fn gate_s(profile: MobilityProfile) -> f64 {
    match profile {
        MobilityProfile::OnFoot | MobilityProfile::Legged => GATE_ON_FOOT_S,
        _ => GATE_VEHICLE_S,
    }
}

/// The cost of turning from edge `previous` onto `next`, seconds: by angle,
/// less along one road and more onto a lower class.
#[inline]
pub fn turn_cost(g: &Sections<'_>, previous: u32, next: u32) -> f64 {
    let from = TurnFrom::edge(g, previous);
    from.cost(g, next, from.turn(g, next))
}

/// How a path turns from one edge onto the next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Turn {
    /// Straight on along one segment (a closed loop).
    Along,
    /// A U-turn onto the segment's opposing edge.
    Back,
    /// Onto another segment, by this many degrees where both headings are
    /// known.
    Onto(Option<u16>),
}

/// What the turns out of one edge read of it: a search that looks at each
/// of an edge's successors reads it once.
#[derive(Debug, Clone, Copy)]
pub struct TurnFrom {
    edge: u32,
    shared_info: u32,
    flags: u8,
    heading_end: u16,
}

impl TurnFrom {
    #[inline]
    pub fn edge(g: &Sections<'_>, previous: u32) -> Self {
        let index = previous as usize;
        Self {
            edge: previous,
            shared_info: g.edge_shared_info[index],
            flags: g.edge_flags[index],
            heading_end: g.heading_end(index),
        }
    }

    /// The turn onto `next`.
    #[inline]
    pub fn turn(&self, g: &Sections<'_>, next: u32) -> Turn {
        let next = next as usize;
        if self.shared_info == g.edge_shared_info[next] {
            let reversed = (self.flags ^ g.edge_flags[next]) & EDGE_FLAG_SHAPE_REVERSED;
            return if reversed == 0 {
                Turn::Along
            } else {
                Turn::Back
            };
        }
        let (heading_out, heading_in) = (self.heading_end, g.heading_start[next]);
        Turn::Onto(
            (heading_out != NO_HEADING && heading_in != NO_HEADING)
                .then(|| heading_delta(heading_out, heading_in)),
        )
    }

    /// The cost of `turn`, the one onto `next` ([`turn_cost`]).
    #[inline]
    pub fn cost(&self, g: &Sections<'_>, next: u32, turn: Turn) -> f64 {
        let delta = match turn {
            Turn::Along | Turn::Onto(None) => return 0.0,
            Turn::Back => {
                return U_TURN_COST_METRE_EQUIVALENTS * TURN_COST_SECONDS_PER_METRE_EQUIVALENT;
            }
            Turn::Onto(Some(delta)) => delta,
        };
        if delta < 35 {
            return 0.0;
        }
        let next = next as usize;
        turn_cost_of(
            delta,
            (self.flags | g.edge_flags[next]) & EDGE_FLAG_LINK != 0,
            || {
                same_corridor(
                    g,
                    self.shared_info as usize,
                    g.edge_shared_info[next] as usize,
                )
            },
            // Read here: most turns are none.
            g.road_rank[self.edge as usize],
            g.road_rank[next],
        )
    }
}

/// The cost of a turn by `delta` degrees between two segments: `link` when
/// one is a link road, `same_corridor` when they are one road, and their
/// road ranks.
#[inline]
fn turn_cost_of(
    delta: u16,
    link: bool,
    same_corridor: impl FnOnce() -> bool,
    rank_previous: u8,
    rank_next: u8,
) -> f64 {
    let base = if delta < 35 {
        return 0.0;
    } else if delta < 100 {
        35.0
    } else if delta < 155 {
        90.0
    } else {
        180.0
    };
    let mut cost: f64 = if link && delta < 155 {
        (base * 0.5f64).max(15.0)
    } else {
        base
    };
    if delta < 100 && same_corridor() {
        cost *= 0.7;
    } else if !link && rank_previous > rank_next {
        cost *= 1.0 + f64::from(rank_previous - rank_next) * 0.2;
    }
    cost * TURN_COST_SECONDS_PER_METRE_EQUIVALENT
}

/// Whether two shared infos are one road: of one way, or sharing a ref, a
/// name or a route.
fn same_corridor(g: &Sections<'_>, left: usize, right: usize) -> bool {
    let token_eq = |a: u32, b: u32| a != NO_TOKEN && a == b;
    g.si_way.same_way(left, right)
        || token_eq(g.si_ref[left], g.si_ref[right])
        || token_eq(g.si_name[left], g.si_name[right])
        || sorted_token_sets_intersect(g.si_route_refs.get(left), g.si_route_refs.get(right))
}

/// Whether a simple (from, to) restriction bans the turn to the profile with
/// `profile_bit`.
#[inline]
pub fn simple_restricted(g: &Sections<'_>, from_edge: u32, to_edge: u32, profile_bit: u16) -> bool {
    g.edge_flags[from_edge as usize] & EDGE_FLAG_SIMPLE_RESTRICTION_FROM != 0
        && simple_restricted_rows(g, from_edge, to_edge, profile_bit)
}

/// [`simple_restricted`] of an edge whose flag says it has restrictions.
pub fn simple_restricted_rows(
    g: &Sections<'_>,
    from_edge: u32,
    to_edge: u32,
    profile_bit: u16,
) -> bool {
    let from = g.simple_from;
    let start = from.partition_point(|edge| *edge < from_edge);
    (start..from.len())
        .take_while(|row| from[*row] == from_edge)
        .any(|row| g.simple_to[row] == to_edge && g.simple_mask.get(row) & profile_bit != 0)
}

/// What the barrier between `previous` and `next` costs the profile with
/// `profile_bit`, which loses `gate_s` at a gate (infinite: it is closed to
/// it); 0 when the turn passes none.
#[inline]
pub fn barrier_cost(
    g: &Sections<'_>,
    previous: u32,
    next: u32,
    profile_bit: u16,
    gate_s: f64,
) -> f64 {
    if g.edge_flags[previous as usize] & EDGE_FLAG_BARRIER_AT_TARGET == 0 {
        return 0.0;
    }
    let node = g.edge_target[previous as usize];
    let Some((_, access)) = g.barrier_at(node) else {
        return 0.0;
    };
    let cost = barrier_access_cost(access, profile_bit, gate_s);
    if cost == 0.0 || !barrier_applies(g, node, previous, next) {
        return 0.0;
    }
    cost
}

/// What passing a barrier of `access` costs the profile.
#[inline]
pub fn barrier_access_cost(access: BarrierAccess, profile_bit: u16, gate_s: f64) -> f64 {
    match access.effect(profile_bit) {
        BarrierEffect::Free => 0.0,
        BarrierEffect::Gate => gate_s,
        BarrierEffect::Closed => f64::INFINITY,
    }
}

/// Whether a barrier at `node` applies to the transition from compact edge
/// `previous` onto `next`: when
/// either edge's way ends at the node, or when no way ends there (every way
/// passes through, so the barrier closes them all). A U-turn on one segment
/// does not pass the barrier.
pub fn barrier_applies(g: &Sections<'_>, node: u32, previous: u32, next: u32) -> bool {
    if g.edge_shared_info[previous as usize] == g.edge_shared_info[next as usize] {
        return false;
    }
    let node = node as usize;
    let incident = || {
        let outgoing = g.first_out[node]..g.first_out[node + 1];
        let incoming = g.in_edges(node).map(|(edge, _)| edge);
        outgoing.chain(incoming)
    };
    // A way passes through the node when another of its segments (another
    // shared info of the same way) meets there.
    let passes_through = |shared: usize| {
        incident().any(|edge| {
            let other = g.edge_shared_info[edge as usize] as usize;
            other != shared && g.si_way.same_way(shared, other)
        })
    };
    let ends = |edge: u32| !passes_through(g.edge_shared_info[edge as usize] as usize);
    if ends(previous) || ends(next) {
        return true;
    }
    incident().all(|edge| !ends(edge))
}

/// The weight of turn `e → f` in a metric on the edge costs `cost`:
/// infinite when it is unusable. `barriers`: what the profile loses at a
/// gate, or `None` to leave barriers out.
#[inline]
pub fn turn_weight(
    g: &Sections<'_>,
    cost: &[f32],
    profile_bit: u16,
    barriers: Option<f64>,
    e: u32,
    f: u32,
) -> f32 {
    let c = cost[f as usize];
    if !c.is_finite() || simple_restricted(g, e, f, profile_bit) {
        return f32::INFINITY;
    }
    let mut turn = turn_cost(g, e, f);
    if let Some(gate_s) = barriers {
        turn += barrier_cost(g, e, f, profile_bit, gate_s);
    }
    round_down(turn + f64::from(c))
}

/// The vertices of `g`'s turn graph. Its restrictions of several turns are
/// those of vehicles: walkers' and cyclists' metrics leave theirs out (few
/// apply to them), as the metric bounds their routes' searches edge by edge,
/// whatever came before.
pub fn turn_states(g: &Sections<'_>) -> TurnStates {
    let vehicles = (PROFILES.into_iter().filter(|profile| is_vehicle(*profile)))
        .fold(0, |bits, profile| bits | g.profiles.bit(profile));
    TurnStates::of(g, vehicles)
}

/// The weight of the turn from vertex `v` of `states` onto edge `f`
/// ([`turn_weight`], or infinite where the way to `v` bans it).
#[inline]
pub fn state_turn_weight(
    g: &Sections<'_>,
    states: &TurnStates,
    cost: &[f32],
    profile_bit: u16,
    barriers: Option<f64>,
    v: u32,
    f: u32,
) -> f32 {
    if states.bans(v, f, profile_bit) {
        return f32::INFINITY;
    }
    turn_weight(g, cost, profile_bit, barriers, states.edge(v), f)
}

/// Calls `add(to, weight)` for every turn out of vertex `v` of `states`
/// ([`state_turn_weight`]).
#[inline]
pub fn turns_of(
    g: &Sections<'_>,
    states: &TurnStates,
    cost: &[f32],
    profile_bit: u16,
    barriers: Option<f64>,
    v: u32,
    add: &mut dyn FnMut(u32, f32),
) {
    let head = g.edge_target[states.edge(v) as usize] as usize;
    for f in g.first_out[head]..g.first_out[head + 1] {
        let weight = state_turn_weight(g, states, cost, profile_bit, barriers, v, f);
        add(states.next(v, f), weight);
    }
}

/// Whether a strict matrix pass leaves `edge` out: a destination-only one.
#[inline]
pub fn destination_only(g: &Sections<'_>, edge: usize) -> bool {
    let tuple = g.cost_tuple(g.edge_shared_info[edge] as usize);
    EdgeCostFlags(g.si_cost_flags[tuple]).has(EdgeCostFlags::DESTINATION_ONLY)
}

/// The edge costs of a metric on stored column `column`; `masked` leaves
/// the destination-only edges out.
pub fn metric_costs(g: &Sections<'_>, column: usize, masked: bool) -> Vec<f32> {
    g.edge_cost[column * g.edge_count..(column + 1) * g.edge_count]
        .par_iter()
        .enumerate()
        .map(|(edge, cost)| {
            if masked && destination_only(g, edge) {
                f32::INFINITY
            } else {
                *cost
            }
        })
        .collect()
}

/// `g`'s node graph.
pub fn node_graph<'g>(g: &Sections<'g>) -> CchGraph<'g> {
    CchGraph {
        first_out: g.first_out,
        edge_target: g.edge_target,
        lone_in_edge: g.lone_in_edge,
        lone_in_present: g.lone_in_present,
    }
}

/// The profiles a package has slots for.
pub const PROFILES: [MobilityProfile; 7] = [
    MobilityProfile::Wheeled,
    MobilityProfile::OnFoot,
    MobilityProfile::Tracked,
    MobilityProfile::Legged,
    MobilityProfile::Emergency,
    MobilityProfile::Bicycle,
    MobilityProfile::Truck,
];

/// Whether `profile` drives a motor vehicle.
#[allow(deprecated)]
pub fn is_vehicle(profile: MobilityProfile) -> bool {
    match profile {
        MobilityProfile::Default
        | MobilityProfile::Wheeled
        | MobilityProfile::Tracked
        | MobilityProfile::Emergency
        | MobilityProfile::Truck => true,
        MobilityProfile::OnFoot | MobilityProfile::Legged | MobilityProfile::Bicycle => false,
    }
}

/// A turn metric a package can store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoredTurnMetric {
    pub profile: MobilityProfile,
    /// That of strict matrix passes, whose destination-only edges are
    /// unusable, not of routes.
    pub masked: bool,
}

impl StoredTurnMetric {
    /// The metric `profile`'s requests gain from: a vehicle's large matrices
    /// (whose strict pass leaves destination-only edges out, but an
    /// emergency vehicle's), a walker's or cyclist's routes. A vehicle's
    /// routes are searched faster on the node potentials.
    pub fn of(profile: MobilityProfile) -> Self {
        Self {
            profile,
            masked: is_vehicle(profile) && profile != MobilityProfile::Emergency,
        }
    }

    /// The metric's bit in the stored sections' `param`
    /// ([`metric_bit`]); `None` when the package has no slot or no stored
    /// column for the profile.
    pub fn bit(&self, g: &Sections<'_>) -> Option<u32> {
        g.profiles.column(self.profile)?;
        let bit = g.profiles.bit(self.profile);
        (bit != 0)
            .then(|| metric_bit(bit.trailing_zeros() as usize, self.masked))
            .flatten()
    }
}

/// The turn metrics to store for the package of `g`: a topology built from
/// it, and each of `metrics` customized on it. A profile needs a stored
/// column; profiles of one slot give one metric. `check` runs between the
/// steps, and an error of its ends the build.
pub fn build_turn_metrics(
    g: &Sections<'_>,
    metrics: &[StoredTurnMetric],
    check: &dyn Fn() -> Result<(), RoutingPackageError>,
) -> Result<TurnMetrics, RoutingPackageError> {
    let unsupported = |what: &str| RoutingPackageError::Unsupported(what.into());
    let mut wanted = Vec::new();
    for metric in metrics {
        let bit = metric.bit(g).ok_or_else(|| {
            unsupported("stored turn metrics need each profile's cost column (add it to the stored profiles)")
        })?;
        if !wanted.iter().any(|(known, _)| *known == bit) {
            wanted.push((bit, *metric));
        }
    }
    wanted.sort_by_key(|(bit, _)| *bit);
    let too_large = || unsupported("the turn CCH exceeds 2^31 arcs");
    let states = turn_states(g);
    let topology = {
        let graph = node_graph(g);
        let node_rank = g
            .cch_ranks()
            .ok_or_else(|| unsupported("stored turn metrics need a node order"))?;
        let turns = TurnGraph::build(&graph, &states).ok_or_else(too_large)?;
        let ranks = derived_ranks(&graph, &node_rank, DerivedOrder::Head, &states);
        drop(node_rank);
        check()?;
        TurnTopology::build(turns, ranks).ok_or_else(too_large)?
    };
    let metrics = wanted
        .into_iter()
        .map(|(bit, metric)| {
            check()?;
            let (up, down) = customize(g, &states, &topology, metric);
            Ok((bit, up, down))
        })
        .collect::<Result<_, RoutingPackageError>>()?;
    Ok(TurnMetrics {
        revision: TURN_COST_REVISION,
        rank: topology.ranks(),
        parent: topology.parents(),
        metrics,
    })
}

/// `metric` customized on the package's turn `topology`: its usable arcs up
/// and down.
fn customize(
    g: &Sections<'_>,
    states: &TurnStates,
    topology: &TurnTopology,
    metric: StoredTurnMetric,
) -> (DirectedArcs, DirectedArcs) {
    let inputs = MetricInputs::of(g, metric);
    let (up, down) = customize_pushing(&topology.arcs, &topology.levels, |e, add| {
        inputs.turns_of(g, states, e, add);
    })
    .expect("the topology of the package's turns");
    drop(inputs);
    DirectedArcs::both(&topology.arcs, up, down)
}

/// What a stored metric is customized from.
struct MetricInputs {
    costs: Vec<f32>,
    profile_bit: u16,
    gate_s: f64,
}

impl MetricInputs {
    fn of(g: &Sections<'_>, metric: StoredTurnMetric) -> Self {
        let column = g.profiles.column(metric.profile).expect("a stored column");
        Self {
            costs: metric_costs(g, column, metric.masked),
            profile_bit: g.profiles.bit(metric.profile),
            gate_s: gate_s(metric.profile),
        }
    }

    fn turns_of(
        &self,
        g: &Sections<'_>,
        states: &TurnStates,
        v: u32,
        add: &mut dyn FnMut(u32, f32),
    ) {
        let barriers = Some(self.gate_s);
        turns_of(g, states, &self.costs, self.profile_bit, barriers, v, add);
    }
}

/// Whether the turn metrics `file` stores are the ones its graph gives, bit
/// for bit; metrics of another [`TURN_COST_REVISION`] are not checked (this
/// build doesn't read them). Builds no topology
/// ([`is_customized`]): it takes 4 bytes per usable arc of one direction
/// and up to 24 per edge.
pub fn check_stored(file: &PackageFile) -> Result<(), RoutingPackageError> {
    let g = file.view();
    let stored = g.turns;
    if stored.is_empty() || stored.revision != TURN_COST_REVISION {
        return Ok(());
    }
    let invalid = |what: &str| {
        Err(RoutingPackageError::Invalid(format!(
            "the stored turn {what} the one the package's graph gives"
        )))
    };
    let states = turn_states(&g);
    let order = g
        .cch_ranks()
        .map(|ranks| derived_ranks(&node_graph(&g), &ranks, DerivedOrder::Head, &states));
    if order.as_deref() != Some(stored.rank) {
        return invalid("order is not");
    }
    drop(order);
    let mut checked = 0;
    for metric in stored_metrics(&g) {
        let bit = metric.bit(&g).unwrap_or(0);
        let Some((up, down)) = stored.metric(bit) else {
            continue;
        };
        let inputs = MetricInputs::of(&g, metric);
        if !is_customized(stored.rank, up, down, |v, add| {
            inputs.turns_of(&g, &states, v, add)
        }) {
            return invalid("metric is not");
        }
        checked |= bit;
    }
    if checked != stored.metrics {
        return invalid("metrics name a profile without a column: none is");
    }
    Ok(())
}

/// The metrics the package stores, each under the first profile of its slot.
pub fn stored_metrics(g: &Sections<'_>) -> Vec<StoredTurnMetric> {
    let mut seen = 0;
    let mut metrics = Vec::new();
    for profile in PROFILES {
        for masked in [false, true] {
            let metric = StoredTurnMetric { profile, masked };
            let bit = metric.bit(g).unwrap_or(0);
            if g.turns.metrics & bit & !seen != 0 {
                seen |= bit;
                metrics.push(metric);
            }
        }
    }
    metrics
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every turn cost and gate, hashed: a change needs a new
    /// [`TURN_COST_REVISION`], or engines would read metrics that count the
    /// old costs.
    #[test]
    fn the_turn_costs_are_their_revisions() {
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        let mut add = |value: f64| {
            for byte in value.to_bits().to_le_bytes() {
                hash = (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
            }
        };
        for delta in 0..=180 {
            for (link, same) in [(false, false), (false, true), (true, false), (true, true)] {
                for (previous, next) in (1..=8).flat_map(|p| (1..=8).map(move |n| (p, n))) {
                    add(turn_cost_of(delta, link, || same, previous, next));
                }
            }
        }
        add(U_TURN_COST_METRE_EQUIVALENTS * TURN_COST_SECONDS_PER_METRE_EQUIVALENT);
        for profile in PROFILES {
            add(gate_s(profile));
        }
        assert_eq!((TURN_COST_REVISION, hash), (2, 2_950_986_054_050_757_497));
    }
}
