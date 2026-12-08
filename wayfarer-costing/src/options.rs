//! The request's costing options and the per-edge cost breakdown.

use serde::{Deserialize, Serialize};

use crate::bounded;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RouteCostingOptions {
    #[serde(default)]
    pub avoid_tracks: f64,
    #[serde(default)]
    pub avoid_paths: f64,
    #[serde(default)]
    pub avoid_motorways: f64,
    #[serde(default)]
    pub avoid_destination_only: f64,
    #[serde(default = "default_allow_ford")]
    pub allow_ford: bool,
    #[serde(default)]
    pub avoid_tolls: f64,
    #[serde(default)]
    pub avoid_ferries: f64,
    #[serde(default)]
    pub avoid_gates: f64,
    #[serde(default)]
    pub avoid_access_restricted: f64,
    #[serde(default)]
    pub prefer_paved: f64,
    #[serde(default)]
    pub prefer_known_route_refs: f64,
    #[serde(default)]
    pub emergency_override_strength: f64,
    #[serde(default)]
    pub speed_preference: RouteSpeedPreference,
    #[serde(default)]
    pub fixed_speed_kph: Option<f64>,
    #[serde(default)]
    pub top_speed_kph: Option<f64>,
    /// When `*:conditional` tags are evaluated (UTC ms); `None`: never, so
    /// none applies. The engine sets it from the request's
    /// `departure_at_ms` when it is absent.
    #[serde(default)]
    pub conditional_restriction_eval_at_ms: Option<i64>,
    /// The package's offset from UTC at `conditional_restriction_eval_at_ms`,
    /// in seconds: conditions such as `Mo-Fr 07:00-09:00` are local times.
    /// The engine sets it from the package's time zone at every request; it
    /// is not part of the JSON request.
    #[serde(skip)]
    pub conditional_restriction_utc_offset_s: i32,
    /// The bicycle profile's options (other profiles ignore them).
    #[serde(default)]
    pub bicycle: crate::BicycleOptions,
    /// The truck profile's dimensions, weights and load (other profiles
    /// ignore them).
    #[serde(default)]
    pub truck: crate::TruckOptions,
}

wayfarer_package::with_setters!(RouteCostingOptions {
    with_avoid_tracks(avoid_tracks: f64),
    with_avoid_paths(avoid_paths: f64),
    with_avoid_motorways(avoid_motorways: f64),
    with_avoid_destination_only(avoid_destination_only: f64),
    with_allow_ford(allow_ford: bool),
    with_avoid_tolls(avoid_tolls: f64),
    with_avoid_ferries(avoid_ferries: f64),
    with_avoid_gates(avoid_gates: f64),
    with_avoid_access_restricted(avoid_access_restricted: f64),
    with_prefer_paved(prefer_paved: f64),
    with_prefer_known_route_refs(prefer_known_route_refs: f64),
    with_emergency_override_strength(emergency_override_strength: f64),
    with_speed_preference(speed_preference: RouteSpeedPreference),
    with_fixed_speed_kph(fixed_speed_kph: Some(f64)),
    with_top_speed_kph(top_speed_kph: Some(f64)),
    with_conditional_restriction_eval_at_ms(conditional_restriction_eval_at_ms: Some(i64)),
    with_conditional_restriction_utc_offset_s(conditional_restriction_utc_offset_s: i32),
    with_bicycle(bicycle: crate::BicycleOptions),
    with_truck(truck: crate::TruckOptions),
});

impl Default for RouteCostingOptions {
    fn default() -> Self {
        Self {
            avoid_tracks: 0.0,
            avoid_paths: 0.0,
            avoid_motorways: 0.0,
            avoid_destination_only: 0.0,
            allow_ford: true,
            avoid_tolls: 0.0,
            avoid_ferries: 0.0,
            avoid_gates: 0.0,
            avoid_access_restricted: 0.0,
            prefer_paved: 0.0,
            prefer_known_route_refs: 0.0,
            emergency_override_strength: 0.0,
            speed_preference: RouteSpeedPreference::default(),
            fixed_speed_kph: None,
            top_speed_kph: None,
            conditional_restriction_eval_at_ms: None,
            conditional_restriction_utc_offset_s: 0,
            bicycle: crate::BicycleOptions::default(),
            truck: crate::TruckOptions::default(),
        }
    }
}

impl RouteCostingOptions {
    pub fn normalized(self) -> Self {
        Self {
            avoid_tracks: bounded(self.avoid_tracks),
            avoid_paths: bounded(self.avoid_paths),
            avoid_motorways: bounded(self.avoid_motorways),
            avoid_destination_only: bounded(self.avoid_destination_only),
            allow_ford: self.allow_ford,
            avoid_tolls: bounded(self.avoid_tolls),
            avoid_ferries: bounded(self.avoid_ferries),
            avoid_gates: bounded(self.avoid_gates),
            avoid_access_restricted: bounded(self.avoid_access_restricted),
            prefer_paved: bounded(self.prefer_paved),
            prefer_known_route_refs: bounded(self.prefer_known_route_refs),
            emergency_override_strength: bounded(self.emergency_override_strength),
            speed_preference: self.speed_preference,
            fixed_speed_kph: normalized_speed_kph(self.fixed_speed_kph),
            top_speed_kph: normalized_speed_kph(self.top_speed_kph),
            conditional_restriction_eval_at_ms: self
                .conditional_restriction_eval_at_ms
                .filter(|value| *value >= 0),
            conditional_restriction_utc_offset_s: self.conditional_restriction_utc_offset_s,
            bicycle: self.bicycle.normalized(),
            truck: self.truck.normalized(),
        }
    }

    /// The local date and time `*:conditional` tags are evaluated at:
    /// `conditional_restriction_eval_at_ms` shifted by
    /// `conditional_restriction_utc_offset_s`; `None` without an evaluation
    /// time.
    pub fn conditional_restriction_local_time(&self) -> Option<chrono::NaiveDateTime> {
        let utc_ms = self.conditional_restriction_eval_at_ms?;
        let local_ms = utc_ms
            .checked_add(i64::from(self.conditional_restriction_utc_offset_s).checked_mul(1000)?)?;
        chrono::DateTime::<chrono::Utc>::from_timestamp_millis(local_ms)
            .map(|datetime| datetime.naive_utc())
    }
}

fn default_allow_ford() -> bool {
    true
}

pub fn normalized_speed_kph(speed: Option<f64>) -> Option<f64> {
    speed
        .filter(|value| value.is_finite() && *value > 0.0)
        .map(|value| value.clamp(1.0, 300.0))
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RouteSpeedPreference {
    #[default]
    PostedOrInferred,
    Posted,
    Inferred,
    FreeFlow,
    Constrained,
    RoadTypeDefault,
}

impl RouteSpeedPreference {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PostedOrInferred => "posted_or_inferred",
            Self::Posted => "posted",
            Self::Inferred => "inferred",
            Self::FreeFlow => "free_flow",
            Self::Constrained => "constrained",
            Self::RoadTypeDefault => "road_type_default",
        }
    }
}

fn default_cost_factor() -> f64 {
    1.0
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RouteCostBreakdown {
    pub base_distance_cost: f64,
    pub speed_time_s: f64,
    #[serde(default = "default_cost_factor")]
    pub profile_time_factor: f64,
    pub road_type_factor: f64,
    pub surface_factor: f64,
    pub tracktype_factor: f64,
    pub smoothness_factor: f64,
    pub ford_factor: f64,
    pub bridge_tunnel_factor: f64,
    #[serde(default = "default_cost_factor")]
    pub toll_penalty: f64,
    #[serde(default = "default_cost_factor")]
    pub ferry_penalty: f64,
    #[serde(default = "default_cost_factor")]
    pub gate_penalty: f64,
    #[serde(default = "default_cost_factor")]
    pub access_restriction_penalty: f64,
    pub destination_only_penalty: f64,
    pub avoided_edge_penalty: f64,
    pub overlay_multiplier: f64,
    pub route_ref_factor: f64,
    /// The SAR relaxation's factor on an edge the profile may not legally
    /// use (1 elsewhere).
    #[serde(default = "default_cost_factor")]
    pub sar_factor: f64,
    pub turn_penalty: f64,
    pub total_cost: f64,
}

impl RouteCostBreakdown {
    pub fn edge_cost_without_turn(self) -> f64 {
        self.base_distance_cost
            * self.profile_time_factor
            * self.road_type_factor
            * self.surface_factor
            * self.tracktype_factor
            * self.smoothness_factor
            * self.ford_factor
            * self.bridge_tunnel_factor
            * self.toll_penalty
            * self.ferry_penalty
            * self.gate_penalty
            * self.access_restriction_penalty
            * self.destination_only_penalty
            * self.avoided_edge_penalty
            * self.overlay_multiplier
            * self.route_ref_factor
            * self.sar_factor
    }

    /// Phase 0 time-dominated metric.
    ///
    /// The base cost term is now real travel time in seconds, not distance. We
    /// keep `base_distance_cost` = `distance_m` for truthful reporting/attribution
    /// and express the time as a per-meter factor so that
    ///   `base_distance_cost * profile_time_factor == speed_time_s` (duration_s).
    /// The whole edge cost therefore becomes `duration_s * penalty_factors`.
    ///
    /// This deliberately removes the old `clamp(1.0, 12.0)` behavior, whose 1.0
    /// floor made every edge at >= 30 km/h cost the same per meter (speed above
    /// 30 km/h was free). The factor is now the true seconds-per-meter of the
    /// edge (`1 / speed_mps`), so a faster edge yields a smaller factor and hence
    /// strictly lower cost per meter.
    pub fn calculate_profile_time_factor(base_distance_cost: f64, speed_time_s: f64) -> f64 {
        if !base_distance_cost.is_finite()
            || !speed_time_s.is_finite()
            || base_distance_cost <= f64::EPSILON
            || speed_time_s <= f64::EPSILON
        {
            return 1.0;
        }

        speed_time_s / base_distance_cost
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RouteSpeedSource {
    Posted,
    Inferred,
    FreeFlow,
    Constrained,
    Conditional,
    Fixed,
    Default,
}

impl Default for RouteCostBreakdown {
    fn default() -> Self {
        Self {
            base_distance_cost: 0.0,
            speed_time_s: 0.0,
            profile_time_factor: 1.0,
            road_type_factor: 1.0,
            surface_factor: 1.0,
            tracktype_factor: 1.0,
            smoothness_factor: 1.0,
            ford_factor: 1.0,
            bridge_tunnel_factor: 1.0,
            toll_penalty: 1.0,
            ferry_penalty: 1.0,
            gate_penalty: 1.0,
            access_restriction_penalty: 1.0,
            destination_only_penalty: 1.0,
            avoided_edge_penalty: 1.0,
            overlay_multiplier: 1.0,
            route_ref_factor: 1.0,
            sar_factor: 1.0,
            turn_penalty: 0.0,
            total_cost: 0.0,
        }
    }
}
