//! The edge-cost model routing packages are built and queried with: costing
//! options, per-profile speeds and factors, attribute classes, conditional
//! restrictions and turn costs. The route compiler bakes each profile's
//! default costs with it; the engine derives columns for other options and
//! layers a request's blocks, avoidances and multipliers on through
//! [`EdgeOverrides`].
//!
//! ```
//! use wayfarer_costing::{
//!     COSTING_MODEL_VERSION, SurfaceCostClass, road_type_default_speed_kph, surface_cost_class,
//!     time_condition_active,
//! };
//! use wayfarer_package::RoadType;
//!
//! // OSM tags are classified once, at build time, into small enums.
//! assert_eq!(surface_cost_class(Some("asphalt")), SurfaceCostClass::Paved);
//! assert_eq!(surface_cost_class(Some("sett")), SurfaceCostClass::Cobblestone);
//!
//! // Free-flow defaults per road type, in km/h.
//! assert_eq!(road_type_default_speed_kph(RoadType::Motorway), 90.0);
//!
//! // Conditional restrictions are evaluated against a time of day.
//! assert_eq!(time_condition_active("07:00-09:00", 8 * 60), Some(true));
//!
//! // Packages record the model their stored costs were baked with.
//! println!("costing model {COSTING_MODEL_VERSION}");
//! ```
//!
//! # Stability
//!
//! [`COSTING_MODEL_VERSION`] is bumped whenever a change here changes any cost
//! or duration the compiler stores, and such a change ships the compiler and
//! the engine together. The engine opens packages of its own model and of
//! older ones: an older model's package is re-costed from its stored costing
//! inputs with the engine's model (each column once, on first use) and routes
//! like a recompiled one until it is recompiled. A newer model fails to open
//! as too new. Turn costs and junction delays
//! ([`junction`]) are not stored: the engine evaluates them at query time from
//! stored inputs ([`turns`]), and the search bounds ignore them, so a change that only
//! raises them changes routes and durations on existing packages without a
//! bump. A package that stores turn metrics counts turn costs in them:
//! [`turns::TURN_COST_REVISION`] says which.

use wayfarer_package::format::road_type_rank;
use wayfarer_package::{GraphViewEdge, MobilityProfile, RoadEdge, RoadType, SharedEdgeInfo};

mod classes;
mod conditional;
mod grade;
pub mod junction;
mod options;
pub mod pace;
mod policy;
mod speed;
pub mod turns;
mod vehicles;
mod walking;

pub use classes::*;
pub use conditional::*;
pub use grade::*;
pub use junction::{JunctionDelay, JunctionTransition, edge_speed_mps};
pub use options::*;
pub use policy::*;
pub use speed::*;
pub use vehicles::*;
pub use walking::*;

/// Phase 0 time metric: legacy turn/transition penalties were expressed in the
/// distance cost domain (meter-equivalents, since the old base edge cost equaled
/// `distance_m` for edges >= 30 km/h). The base edge cost is now travel time in
/// seconds, so a turn penalty is converted to seconds by treating each
/// meter-equivalent of penalty as the time to cover it at a 30 km/h reference
/// speed — the same reference the old `profile_time_factor` used as its floor.
/// This keeps turn costs in the same (time) units as edge costs so they compose
/// correctly, while preserving the relative weighting of turns versus travel.
pub const TURN_COST_SECONDS_PER_METRE_EQUIVALENT: f64 = 3_600.0 / 30_000.0;

/// The old name of [`TURN_COST_SECONDS_PER_METRE_EQUIVALENT`].
#[deprecated(since = "0.8.0", note = "use `TURN_COST_SECONDS_PER_METRE_EQUIVALENT`")]
pub const TURN_COST_SECONDS_PER_LEGACY_UNIT: f64 = TURN_COST_SECONDS_PER_METRE_EQUIVALENT;

/// The cost, in meter-equivalents, of reversing onto the opposing edge of the
/// same segment: the cost of any turn of 155 degrees or more, so a U-turn in
/// the middle of a road costs what one at a junction does.
pub const U_TURN_COST_METRE_EQUIVALENTS: f64 = 180.0;

/// The old name of [`U_TURN_COST_METRE_EQUIVALENTS`].
#[deprecated(since = "0.8.0", note = "use `U_TURN_COST_METRE_EQUIVALENTS`")]
pub const U_TURN_LEGACY_COST: f64 = U_TURN_COST_METRE_EQUIVALENTS;

// Upper speed clamps (km/h) per vehicle-like profile. These are the fastest
// speeds each profile's `edge_duration_s` can ever realize; they are reused by
// `profile_max_speed_mps` to derive the admissible time heuristic,
// so a single source of truth keeps the heuristic's `v_max` from drifting below
// the true maximum modeled speed.
pub const WHEELED_MAX_SPEED_KPH: f64 = 140.0;
pub const TRACKED_MAX_SPEED_KPH: f64 = 55.0;
pub const EMERGENCY_MAX_SPEED_KPH: f64 = 140.0;
pub const ONFOOT_MAX_SPEED_KPH: f64 = 5.5;
pub const LEGGED_MAX_SPEED_KPH: f64 = 7.0;

/// Speed (m/s) assumed for a straight-line leg, which by definition leaves the
/// road graph and therefore has no edge to read a speed from.
///
/// Rather than invent a second speed model, the profile's existing on-graph
/// model is evaluated against the worst ground it still calls traversable — an
/// unimproved dirt track. Vehicle profiles get the `Track` default speed scaled
/// by their own dirt-surface factor; pedestrian profiles get their track walking
/// speed scaled the same way. `Emergency` may use either drivetrain, so it takes
/// the faster of the two vehicle estimates.
///
/// The result is deliberately pessimistic: a direct leg crosses unsurveyed
/// ground, and reporting a road-speed ETA for it would be a lie. It is an
/// estimate, not a measurement.
pub fn profile_off_road_speed_mps(profile: MobilityProfile) -> f64 {
    // No tracktype and no smoothness: open ground carries neither tag, so only
    // the surface class (and the pedestrian walkway class) applies.
    let classes = EdgeCostClasses {
        surface: SurfaceCostClass::Dirt,
        walkway: WalkwayCostClass::Track,
        ..EdgeCostClasses::default()
    };
    let track_speed_kph = road_type_default_speed_kph(RoadType::Track);
    let wheeled_kph = track_speed_kph * wheeled_surface_speed_factor(classes.surface, false);
    let tracked_kph = track_speed_kph * tracked_surface_speed_factor(classes.surface, false);
    let speed_kph = match ProfilePolicy::from_profile(profile) {
        ProfilePolicy::Wheeled(_) => wheeled_kph,
        ProfilePolicy::Tracked(_) => tracked_kph,
        ProfilePolicy::Emergency(_) => wheeled_kph.max(tracked_kph),
        ProfilePolicy::OnFoot(_) => walking_speed_kph(classes, false),
        ProfilePolicy::Legged(_) => legged_speed_kph(classes, false),
        ProfilePolicy::Bicycle(_) => {
            BicycleOptions::default().cruising_speed_kph()
                * bicycle_surface_factor(BicycleType::default(), classes, RoadType::Track)
        }
        ProfilePolicy::Truck(_) => wheeled_kph.min(20.0),
    };
    speed_kph.max(1.0) * 1000.0 / 3600.0
}

/// Cost per second of a costed off-network access leg for a walking profile
/// (OnFoot, Legged), on top of its time: twice the time, so a walker meets
/// the road network rather than cutting across blocks beside a street.
pub const ACCESS_COST_FACTOR_WALKING: f64 = 2.0;
/// [`ACCESS_COST_FACTOR_WALKING`] for the vehicle profiles (Wheeled,
/// Tracked, Emergency).
pub const ACCESS_COST_FACTOR_VEHICLE: f64 = 1.5;

/// How a profile's costed off-network access leg is priced: the pace it moves
/// at (m/s) and the cost per second of that time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AccessPricing {
    /// Travel speed across open ground, m/s.
    pub pace_mps: f64,
    /// Cost per second of access time (at least 1).
    pub cost_factor: f64,
}

/// The default pricing of a costed access leg for `profile`.
///
/// The pace is [`profile_off_road_speed_mps`], so access legs, direct legs and
/// the SAR `off_network` report agree on time. That pace is close to (for
/// Legged, above) the profile's pace on paths, so a cost factor on top keeps
/// roads preferred: [`ACCESS_COST_FACTOR_WALKING`] for walkers (a cost pace
/// of 0.6 to 0.8 m/s) and [`ACCESS_COST_FACTOR_VEHICLE`] for vehicles. Query
/// time only: nothing here is baked into packages, so
/// [`COSTING_MODEL_VERSION`] does not depend on it.
pub fn profile_access(profile: MobilityProfile) -> AccessPricing {
    let cost_factor = match ProfilePolicy::from_profile(profile) {
        ProfilePolicy::OnFoot(_) | ProfilePolicy::Legged(_) => ACCESS_COST_FACTOR_WALKING,
        ProfilePolicy::Wheeled(_)
        | ProfilePolicy::Tracked(_)
        | ProfilePolicy::Emergency(_)
        | ProfilePolicy::Bicycle(_)
        | ProfilePolicy::Truck(_) => ACCESS_COST_FACTOR_VEHICLE,
    };
    AccessPricing {
        pace_mps: profile_off_road_speed_mps(profile),
        cost_factor,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CostedEdge {
    pub cost: f64,
    pub duration_s: f64,
    pub is_avoided: bool,
    pub is_destination_only_penalized: bool,
    pub has_ford_penalty: bool,
    pub has_toll_penalty: bool,
    pub has_ferry_penalty: bool,
    pub has_gate_penalty: bool,
    pub has_access_restriction_penalty: bool,
    pub has_overlay_multiplier: bool,
    pub breakdown: RouteCostBreakdown,
}

#[derive(Debug, Clone, PartialEq)]
pub enum EdgeCostDecision {
    Allowed(CostedEdge),
    Blocked,
    NotAccessible,
}

/// The version of the edge-cost model. Packages record the model their stored
/// costs were baked with, and the engine opens only packages of its own model.
/// Bump it whenever a change to this crate changes any cost or duration the
/// compiler stores.
pub const COSTING_MODEL_VERSION: u32 = 1;

/// Per-edge request inputs the model leaves to its caller: blocked edges, the
/// avoidance penalty and the cost multiplier of each edge. The compiler bakes
/// costs with [`NoOverrides`]; the engine passes the request's.
pub trait EdgeOverrides {
    /// Whether the edge is blocked outright.
    fn edge_blocked(&self, edge_id: u64) -> bool;
    /// The avoidance penalty factor (1 when the edge is not avoided).
    fn avoidance_penalty(&self, edge_id: u64) -> f64;
    /// The cost multiplier (1 when the edge has none): slow-go factors and
    /// discounts (factors in (0, 1)) together.
    fn overlay_multiplier(&self, edge_id: u64) -> f64;
    /// The factor a discount applies to the edge's duration (1 without one):
    /// a discount lowers cost and duration alike, a slow-go factor only cost.
    fn duration_factor(&self, _edge_id: u64) -> f64 {
        1.0
    }
    /// The edge's travel time under a request speed override, given its
    /// length and its time without one (`duration_s` when it has none).
    fn overridden_duration_s(&self, _edge_id: u64, _distance_m: f64, duration_s: f64) -> f64 {
        duration_s
    }
    /// Whether the request opens the edge: it is costed for the profile even
    /// where its legal access, a destination-only rule or a conditional
    /// closure would close it.
    fn edge_opened(&self, _edge_id: u64) -> bool {
        false
    }
    /// Whether active conditional closures (`access:conditional=no @ …`) are
    /// ignored (the SAR `conditional` relaxation).
    fn ignores_conditional_access(&self) -> bool {
        false
    }
    /// The SAR relaxations (R1 `legal_access`, R2 `wrong_way`, R5
    /// `vehicle_on_paths`) that open edges the profile may not legally use,
    /// at a factor on their cost.
    fn sar_relaxations(&self) -> Option<wayfarer_package::sar::SarEdgeRelaxations> {
        None
    }
}

/// No per-edge request inputs: the package's default costing.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoOverrides;

impl EdgeOverrides for NoOverrides {
    fn edge_blocked(&self, _edge_id: u64) -> bool {
        false
    }

    fn avoidance_penalty(&self, _edge_id: u64) -> f64 {
        1.0
    }

    fn overlay_multiplier(&self, _edge_id: u64) -> f64 {
        1.0
    }
}

/// The edge-cost model: a profile's speeds, factors, penalties and turn costs
/// under a set of costing options.
#[derive(Debug, Clone, Copy)]
pub struct CostModel<'a> {
    costing: &'a RouteCostingOptions,
    profile_policy: ProfilePolicy,
    allow_destination_only: bool,
    junction: Option<JunctionDelay>,
    /// The bicycle's or truck's speeds by grade under these options.
    grades: GradeSpeeds,
}

impl<'a> CostModel<'a> {
    pub fn new(profile: MobilityProfile, costing: &'a RouteCostingOptions) -> Self {
        Self::with_destination_only_policy(profile, costing, true)
    }

    pub fn with_destination_only_policy(
        profile: MobilityProfile,
        costing: &'a RouteCostingOptions,
        allow_destination_only: bool,
    ) -> Self {
        Self {
            costing,
            profile_policy: ProfilePolicy::from_profile(profile),
            allow_destination_only,
            junction: JunctionDelay::for_profile(profile),
            grades: GradeSpeeds::for_profile(profile, costing),
        }
    }

    pub fn edge_cost(
        &self,
        record: &GraphViewEdge,
        overrides: &impl EdgeOverrides,
    ) -> EdgeCostDecision {
        self.edge_cost_inputs(&EdgeCostInputs::from_record(record), overrides)
    }

    /// Whether destination-only edges are usable (false on the strict pass of
    /// a request that avoids them fully).
    pub fn allows_destination_only(&self) -> bool {
        self.allow_destination_only
    }

    /// The edge costing function shared by record costing and the compact
    /// graph's derived columns.
    pub fn edge_cost_inputs(
        &self,
        record: &EdgeCostInputs<'_>,
        overrides: &impl EdgeOverrides,
    ) -> EdgeCostDecision {
        if overrides.edge_blocked(record.edge_id) {
            return EdgeCostDecision::Blocked;
        }
        // An opened edge is usable whatever its legal access says.
        let opened = overrides.edge_opened(record.edge_id);
        let mut flags = record.flags;
        if !opened && !overrides.ignores_conditional_access() {
            match active_conditional_access(
                record.conditional_restrictions,
                self.costing_options(),
                self.profile_policy,
            ) {
                ConditionalAccess::Closed => return EdgeCostDecision::NotAccessible,
                ConditionalAccess::DestinationOnly => flags.0 |= EdgeCostFlags::DESTINATION_ONLY,
                ConditionalAccess::Unchanged => {}
            }
        }
        // A SAR relaxation opens an edge the profile may not legally use, at
        // its cost with legal access times the relaxation's factor.
        let mut sar_factor = 1.0;
        if !opened && record.mobility_mode_mask & self.profile_policy.mobility_mode_mask() == 0 {
            match overrides
                .sar_relaxations()
                .and_then(|relaxations| relaxations.factor(record.sar_facts()))
            {
                Some(factor) => sar_factor = factor,
                None => return EdgeCostDecision::NotAccessible,
            }
        }
        if record.has_ford() && !self.costing_options().allow_ford {
            return EdgeCostDecision::NotAccessible;
        }
        // A truck's dimensions, weights and load against the way's limits.
        if !opened
            && matches!(self.profile_policy, ProfilePolicy::Truck(_))
            && truck_exceeds_limits(&record.profile_attrs, &self.costing_options().truck)
        {
            return EdgeCostDecision::NotAccessible;
        }
        // A grade limit: a bicycle's on climbs, a truck's either way.
        if let (false, Some(elevation)) = (opened, record.elevation.as_ref()) {
            let limit = match self.profile_policy {
                ProfilePolicy::Bicycle(_) => self
                    .costing_options()
                    .bicycle
                    .max_grade_pct
                    .map(|pct| (pct, false)),
                ProfilePolicy::Truck(_) => self
                    .costing_options()
                    .truck
                    .max_grade_pct
                    .map(|pct| (pct, true)),
                _ => None,
            };
            if let Some((pct, both_ways)) = limit
                && exceeds_max_grade(elevation, pct, both_ways)
            {
                return EdgeCostDecision::NotAccessible;
            }
        }
        if !opened && flags.has(EdgeCostFlags::DESTINATION_ONLY) && !self.allow_destination_only {
            return EdgeCostDecision::NotAccessible;
        }

        let classes = record.classes;
        let base_distance_cost = f64::from(record.distance_m).max(0.0);
        let speed_time_s = overrides.overridden_duration_s(
            record.edge_id,
            base_distance_cost,
            self.profile_policy
                .edge_duration_s(record, self.costing_options(), &self.grades),
        );
        let road_type_factor = self
            .profile_policy
            .road_type_cost_factor(record, self.costing_options());
        // Walking and cycling pace already slow on rough surfaces
        // (`walking_speed_kph`, `bicycle_speed_kph`); the vehicle surface,
        // track-grade and smoothness penalties on top would steer walks off
        // tracks Valhalla's pedestrian costing uses.
        let walking = matches!(
            self.profile_policy,
            ProfilePolicy::OnFoot(_) | ProfilePolicy::Bicycle(_)
        );
        let surface_factor =
            if walking {
                1.0
            } else {
                surface_factor(classes.surface)
            } * prefer_paved_surface_factor(classes.surface, self.costing_options());
        let tracktype_factor = if walking {
            1.0
        } else {
            tracktype_factor(classes.tracktype)
        };
        let smoothness_factor = if walking {
            1.0
        } else {
            smoothness_factor(classes.smoothness)
        };
        let ford_factor = if record.has_ford() { 1.4 } else { 1.0 };
        let bridge_tunnel_factor = bridge_tunnel_factor(flags.has(EdgeCostFlags::TUNNEL));
        let toll_penalty = if flags.has(EdgeCostFlags::TOLL) {
            1.0 + bounded(self.costing_options().avoid_tolls) * 3.0
        } else {
            1.0
        };
        let ferry_penalty = if flags.has(EdgeCostFlags::FERRY) {
            1.0 + bounded(self.costing_options().avoid_ferries) * 8.0
        } else {
            1.0
        };
        let gate_penalty = if flags.has(EdgeCostFlags::GATE) {
            1.0 + bounded(self.costing_options().avoid_gates) * 2.0
        } else {
            1.0
        };
        let access_restriction_penalty = if flags.has(EdgeCostFlags::ACCESS_RESTRICTED) {
            1.0 + bounded(self.costing_options().avoid_access_restricted) * 3.0
        } else {
            1.0
        };
        let destination_only_penalty = if flags.has(EdgeCostFlags::DESTINATION_ONLY) {
            1.0 + bounded(self.costing_options().avoid_destination_only) * 4.0
        } else {
            1.0
        };
        let avoided_edge_penalty = overrides.avoidance_penalty(record.edge_id);
        let is_avoided = avoided_edge_penalty > 1.0;
        let overlay_multiplier = overrides.overlay_multiplier(record.edge_id);
        let route_ref_factor = if classes.has_route_refs {
            1.0 - bounded(self.costing_options().prefer_known_route_refs) * 0.25
        } else {
            1.0
        };

        let mut breakdown = RouteCostBreakdown {
            base_distance_cost,
            speed_time_s,
            profile_time_factor: RouteCostBreakdown::calculate_profile_time_factor(
                base_distance_cost,
                speed_time_s,
            ),
            road_type_factor,
            surface_factor,
            tracktype_factor,
            smoothness_factor,
            ford_factor,
            bridge_tunnel_factor,
            toll_penalty,
            ferry_penalty,
            gate_penalty,
            access_restriction_penalty,
            destination_only_penalty,
            avoided_edge_penalty,
            overlay_multiplier,
            route_ref_factor,
            sar_factor,
            turn_penalty: 0.0,
            total_cost: 0.0,
        };
        breakdown.total_cost = breakdown.edge_cost_without_turn();

        EdgeCostDecision::Allowed(CostedEdge {
            cost: breakdown.total_cost,
            duration_s: speed_time_s * overrides.duration_factor(record.edge_id),
            is_avoided,
            is_destination_only_penalized: destination_only_penalty > 1.0,
            has_ford_penalty: ford_factor > 1.0,
            has_toll_penalty: toll_penalty > 1.0,
            has_ferry_penalty: ferry_penalty > 1.0,
            has_gate_penalty: gate_penalty > 1.0,
            has_access_restriction_penalty: access_restriction_penalty > 1.0,
            has_overlay_multiplier: (overlay_multiplier - 1.0).abs() > f64::EPSILON,
            breakdown,
        })
    }

    #[doc(hidden)]
    pub fn transition_cost(&self, previous: &RoadEdge, next: &RoadEdge) -> f64 {
        self.transition_cost_breakdown(previous, next)
    }

    pub fn transition_cost_for_records(
        &self,
        previous: &GraphViewEdge,
        next: &GraphViewEdge,
    ) -> f64 {
        self.transition_cost_with_shared_info(
            &previous.edge,
            &previous.shared_info,
            &next.edge,
            &next.shared_info,
            &|| same_signed_corridor(&previous.shared_info, &next.shared_info),
        )
    }

    #[doc(hidden)]
    pub fn transition_cost_breakdown(&self, previous: &RoadEdge, next: &RoadEdge) -> f64 {
        heading_transition_cost(previous, next)
    }

    #[doc(hidden)]
    pub fn transition_cost_with_shared_info(
        &self,
        previous: &RoadEdge,
        previous_info: &SharedEdgeInfo,
        next: &RoadEdge,
        next_info: &SharedEdgeInfo,
        same_corridor: &dyn Fn() -> bool,
    ) -> f64 {
        // One segment: straight on along it (a closed loop), or a U-turn onto
        // its opposing edge.
        if previous.shared_edge_info_id == next.shared_edge_info_id {
            if previous.traversal_direction == next.traversal_direction {
                return 0.0;
            }
            return U_TURN_COST_METRE_EQUIVALENTS * TURN_COST_SECONDS_PER_METRE_EQUIVALENT;
        }
        let base_cost = heading_transition_cost(previous, next);
        if base_cost <= 0.0 {
            return 0.0;
        }
        let legacy_cost = match transition_heading_delta(previous, next) {
            None => base_cost,
            Some(delta) => {
                let link_transition = link_transition(previous_info, next_info);
                let mut cost = if link_transition && delta < 155 {
                    (base_cost * 0.5).max(15.0)
                } else {
                    base_cost
                };
                if same_corridor() && delta < 100 {
                    cost *= 0.7;
                } else if !link_transition && delta >= 35 {
                    cost *= road_class_turn_factor(previous_info.road_type, next_info.road_type);
                }
                cost
            }
        };
        // Phase 0 time metric: convert the legacy distance-domain turn penalty
        // into seconds so it composes with the now time-domain edge cost.
        legacy_cost * TURN_COST_SECONDS_PER_METRE_EQUIVALENT
    }

    fn costing_options(&self) -> &RouteCostingOptions {
        self.costing
    }

    pub fn edge_duration_s(&self, record: &GraphViewEdge) -> f64 {
        self.profile_policy.edge_duration_s(
            &EdgeCostInputs::from_record(record),
            self.costing_options(),
            &self.grades,
        )
    }

    /// [`Self::edge_duration_s`] with the record's cost classes already
    /// derived (`EdgeCostClasses::from_shared_info` of its shared info).
    pub fn edge_duration_s_with_classes(
        &self,
        record: &GraphViewEdge,
        classes: EdgeCostClasses,
    ) -> f64 {
        self.profile_policy.edge_duration_s(
            &EdgeCostInputs::from_parts(&record.edge, &record.shared_info, classes)
                .with_elevation(record.elevation),
            self.costing_options(),
            &self.grades,
        )
    }

    /// The junction delay (seconds) of moving from `previous` onto `next`:
    /// zero for walking profiles and for continuing along one segment (see
    /// [`junction`]). Speeds are the records' durations under this model.
    pub fn junction_delay_for_records(
        &self,
        previous: &GraphViewEdge,
        next: &GraphViewEdge,
    ) -> f64 {
        self.junction_delay_for_records_with(previous, next, &NoOverrides)
    }

    /// [`Self::junction_delay_for_records`] with the edges' speeds under the
    /// request's speed overrides and discounts.
    pub fn junction_delay_for_records_with(
        &self,
        previous: &GraphViewEdge,
        next: &GraphViewEdge,
        overrides: &impl EdgeOverrides,
    ) -> f64 {
        self.junction_delay_for_records_with_classes(
            previous,
            EdgeCostClasses::from_shared_info(&previous.shared_info),
            next,
            EdgeCostClasses::from_shared_info(&next.shared_info),
            overrides,
        )
    }

    /// [`Self::junction_delay_for_records_with`] with both records' cost
    /// classes already derived.
    pub fn junction_delay_for_records_with_classes(
        &self,
        previous: &GraphViewEdge,
        previous_classes: EdgeCostClasses,
        next: &GraphViewEdge,
        next_classes: EdgeCostClasses,
        overrides: &impl EdgeOverrides,
    ) -> f64 {
        self.junction_delay_for_records_memo(
            (previous, previous_classes, &mut None),
            (next, next_classes, &mut None),
            overrides,
        )
    }

    /// [`Self::junction_delay_for_records_with_classes`] remembering each
    /// record's junction speed in its `Option` (filled when computed, read
    /// when already filled), so a leg computes each edge's speed once for
    /// the junctions on both its ends.
    pub fn junction_delay_for_records_memo(
        &self,
        (previous, previous_classes, previous_speed): (
            &GraphViewEdge,
            EdgeCostClasses,
            &mut Option<f64>,
        ),
        (next, next_classes, next_speed): (&GraphViewEdge, EdgeCostClasses, &mut Option<f64>),
        overrides: &impl EdgeOverrides,
    ) -> f64 {
        let Some(model) = self.junction else {
            return 0.0;
        };
        let turn_deg = if previous.edge.shared_edge_info_id == next.edge.shared_edge_info_id {
            if previous.edge.traversal_direction == next.edge.traversal_direction {
                return 0.0;
            }
            Some(180)
        } else {
            transition_heading_delta(&previous.edge, &next.edge)
        };
        let speed = |record: &GraphViewEdge, classes: EdgeCostClasses, memo: &mut Option<f64>| {
            *memo.get_or_insert_with(|| {
                let length_m = f64::from(record.edge.distance_m);
                let edge_id = record.edge.edge_id;
                let duration_s = overrides.overridden_duration_s(
                    edge_id,
                    length_m.max(0.0),
                    self.edge_duration_s_with_classes(record, classes),
                ) * overrides.duration_factor(edge_id);
                edge_speed_mps(length_m, duration_s)
            })
        };
        let previous_speed_mps = speed(previous, previous_classes, previous_speed);
        let next_speed_mps = speed(next, next_classes, next_speed);
        model.delay_s(&JunctionTransition {
            turn_deg,
            previous_speed_mps,
            previous_length_m: f64::from(previous.edge.distance_m),
            next_speed_mps,
            next_length_m: f64::from(next.edge.distance_m),
            control: previous.edge.end_control,
            minor_approach: previous.edge.end_minor_approach,
        })
    }
}

pub fn transition_heading_delta(previous: &RoadEdge, next: &RoadEdge) -> Option<u16> {
    Some(heading_delta(
        previous.end_heading_deg?,
        next.start_heading_deg?,
    ))
}

pub fn heading_transition_cost(previous: &RoadEdge, next: &RoadEdge) -> f64 {
    let Some(delta) = transition_heading_delta(previous, next) else {
        return 0.0;
    };
    if delta < 35 {
        0.0
    } else if delta < 100 {
        35.0
    } else if delta < 155 {
        90.0
    } else {
        180.0
    }
}

pub fn link_transition(previous_info: &SharedEdgeInfo, next_info: &SharedEdgeInfo) -> bool {
    previous_info.is_link || next_info.is_link
}

pub fn same_signed_corridor(previous_info: &SharedEdgeInfo, next_info: &SharedEdgeInfo) -> bool {
    previous_info.osm_way_id != 0 && previous_info.osm_way_id == next_info.osm_way_id
        || non_empty_eq(
            previous_info.ref_name.as_deref(),
            next_info.ref_name.as_deref(),
        )
        || non_empty_eq(previous_info.name.as_deref(), next_info.name.as_deref())
        || previous_info.route_refs.iter().any(|left| {
            let left = left.trim();
            !left.is_empty()
                && next_info
                    .route_refs
                    .iter()
                    .any(|right| left.eq_ignore_ascii_case(right.trim()))
        })
}

pub fn sorted_token_sets_intersect(left: &[u32], right: &[u32]) -> bool {
    let (mut left_iter, mut right_iter) = (left.iter().peekable(), right.iter().peekable());
    while let (Some(left_token), Some(right_token)) = (left_iter.peek(), right_iter.peek()) {
        match left_token.cmp(right_token) {
            std::cmp::Ordering::Equal => return true,
            std::cmp::Ordering::Less => {
                left_iter.next();
            }
            std::cmp::Ordering::Greater => {
                right_iter.next();
            }
        }
    }
    false
}

pub fn non_empty_eq(left: Option<&str>, right: Option<&str>) -> bool {
    match (left.map(str::trim), right.map(str::trim)) {
        (Some(left), Some(right)) if !left.is_empty() && !right.is_empty() => {
            left.eq_ignore_ascii_case(right)
        }
        _ => false,
    }
}

pub fn road_class_turn_factor(previous: RoadType, next: RoadType) -> f64 {
    let previous_rank = road_type_rank(previous);
    let next_rank = road_type_rank(next);
    if previous_rank <= next_rank {
        return 1.0;
    }
    1.0 + f64::from(previous_rank - next_rank) * 0.2
}
