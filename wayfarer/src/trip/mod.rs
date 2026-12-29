//! Routes through two or more locations: [`RoutingEngine::route`].
//!
//! A request lists its locations, how each leg between them is travelled
//! (on the road network, as a straight line for off-network stretches, or
//! whichever of the two costs less) and the overlays (closures, slow-go areas, hazards, discounts, openings)
//! that apply to it, as geometry or as package edges. Each routed leg is one
//! search ([`RoutingEngine::route_leg`]); a waypoint is snapped once, so the
//! leg leaving it starts where the previous leg arrived, facing on. The legs
//! are stitched into one result: geometry, maneuvers (a waypoint arrival
//! between legs), costs, recosts, the overlays the route crosses and a short
//! explanation of what shaped it.

use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::direct_leg::{DirectRouteLeg, direct_leg_duration_s, direct_route_leg_in};
use crate::geometry::{GeoJsonLineString, GeometryFormat, PolylineError, decode_polyline6};
use crate::overlay::project_route_overlay_geometry;
use crate::phrasebook::Phrasebook;
use crate::sar::{RouteQualifiedAccess, RouteSarReport};
use crate::time::LegClock;
use crate::{
    CorrelatedLocation, GeoPoint, LegRequest, LegResult, MobilityProfile, RouteAlternative,
    RouteCostDriverKind, RouteCostSummary, RouteDiagnostics, RouteDynamicOverlay,
    RouteEdgeAttribution, RouteEdgeCostMultiplierRange, RouteEdgeRange, RouteEndpointOptions,
    RouteError, RouteFailure, RouteManeuver, RouteOptions, RouteOverlayDiagnostics,
    RouteOverlayGeometryKind, RouteOverlayGeometryProjection, RoutePolicySummary,
    RouteRecostSummary, RouteShapeSegment, RoutingEngine,
};

mod assemble;
mod auto_leg;
mod validate;

use assemble::{assemble_result, encode_geometry};
use auto_leg::AutoLegs;
pub use auto_leg::{RouteLegChoice, RouteLegChoiceReason, RouteLegTotals};
pub(crate) use validate::{
    apply_query_overlays, invalid_point, validate_query_options, validate_query_overlays,
};
use validate::{validate_options, validate_request};

pub const MAX_ROUTE_LOCATIONS: usize = 34;
pub const MAX_ROUTE_OVERLAYS: usize = 256;
pub const MAX_ROUTE_OVERLAY_POINTS: usize = 100_000;
pub const MAX_ROUTE_PROVENANCE_VALUES: usize = 4_096;
pub const MAX_ROUTE_STRING_BYTES: usize = 256;
pub const MAX_ROUTE_TOTAL_STRING_BYTES: usize = 1_048_576;
pub const MAX_ROUTE_OUTPUT_GEOMETRY_POINTS: usize = 1_000_000;
pub const MAX_ROUTE_OUTPUT_EDGE_IDS: usize = 1_000_000;
pub const MAX_ROUTE_OUTPUT_MANEUVERS: usize = 100_000;
pub const MAX_ROUTE_OUTPUT_RECOSTS: usize = 16;
pub const MAX_ROUTE_LOCATION_HINTS: usize = 4_096;
pub const MAX_ROUTE_PROJECTION_DISTANCE_M: u32 = 100_000;
/// The fastest speed override (km/h) an overlay may set.
pub const MAX_ROUTE_OVERLAY_SPEED_KPH: f64 = 300.0;
/// How far a leg leaving a waypoint may depart from the direction the previous
/// leg arrived in, when the waypoint itself sets no heading.
pub const WAYPOINT_CONTINUITY_HEADING_TOLERANCE_DEG: u16 = 45;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RouteLocation {
    pub point: GeoPoint,
    #[serde(default)]
    pub options: RouteEndpointOptions,
}

wayfarer_package::with_setters!(RouteLocation {
    with_point(point: GeoPoint),
    with_options(options: RouteEndpointOptions),
});

impl RouteLocation {
    pub fn new(point: GeoPoint) -> Self {
        Self {
            point,
            options: RouteEndpointOptions::default(),
        }
    }
}

/// How a leg is travelled.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RouteLegMode {
    /// Over the road network.
    #[default]
    Routed,
    /// In a straight line over open ground, whatever lies there.
    Direct,
    /// Whichever of the two costs less, or the straight line when the network
    /// has no route. The line costs what an off-network stretch does
    /// (`RouteOptions::off_network`): with a cost factor of 2, a walker goes
    /// straight when the roads cost more than twice the time across. A factor
    /// of 1 compares with the time itself. It is never longer than twice the
    /// off-network radius, and crosses no motorway and no active `no_go`
    /// overlay. Water, rail and buildings are not known, so it may cross a
    /// river: pass known water as `no_go` polygons. A request with an
    /// automatic leg has off-network legs on, with the profile's defaults
    /// when it sets none. `RouteResult::leg_choices` says what was chosen.
    Auto,
}

/// What an overlay does to the edges it covers.
/// Inside one request: a block wins over a discount and a slow-go; an
/// `open` wins over legal closure and over a block whose `valid_from_ms` is
/// earlier than its own (an absent one is earliest); overlapping discounts
/// multiply, slow-go factors take the largest, and of several speed
/// overrides on one edge the slowest stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RouteOverlayPolicy {
    /// Blocked.
    NoGo,
    /// Dearer: `cost_multiplier` above 1 (default 2), cost only.
    SlowGo,
    /// A hazard warning on the route; costs are unchanged.
    Warning,
    /// Cheaper: `cost_multiplier` in (0, 1) scales cost and duration, and
    /// `speed_kph` sets the speed (cost follows the time). Costed exactly;
    /// goal-directed bounds are scaled by the least cost ratio.
    Discount,
    /// Usable by the request's profile (when `profiles` lists it, or lists
    /// none) whatever its legal access says, at `speed_kph` if given. The
    /// edge must be in the package; endpoints do not snap onto it.
    Open,
}

/// Where an overlay came from, when it came from an overlay set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RouteOverlaySource {
    pub set_id: String,
    pub set_version: u64,
    pub item_id: String,
    pub item_version: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
}

impl RouteOverlaySource {
    /// Item `item_id` at `item_version` of overlay set `set_id` at
    /// `set_version`.
    pub fn new(
        set_id: impl Into<String>,
        set_version: u64,
        item_id: impl Into<String>,
        item_version: u64,
    ) -> Self {
        Self {
            set_id: set_id.into(),
            set_version,
            item_id: item_id.into(),
            item_version,
            author: None,
        }
    }
}

wayfarer_package::with_setters!(RouteOverlaySource {
    with_author(author: Some(impl Into<String>)),
});

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RouteOverlay {
    pub geometry_kind: RouteOverlayGeometryKind,
    pub points: Vec<GeoPoint>,
    pub policy: RouteOverlayPolicy,
    pub projection_distance_m: u32,
    #[serde(default)]
    pub cost_multiplier: Option<f64>,
    /// `discount` and `open`: the speed (km/h) on the covered edges.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed_kph: Option<f64>,
    /// The profiles the overlay applies to; empty: every profile.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub profiles: Vec<MobilityProfile>,
    /// The overlay is active from this time (UTC ms) on; absent: always.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_from_ms: Option<i64>,
    /// The overlay is active before this time (UTC ms); absent: always.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_to_ms: Option<i64>,
    /// Explicit edges (an overlay set bound to this package): used instead
    /// of projecting `points`, which may then be empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub edges: Vec<RouteEdgeRange>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<RouteOverlaySource>,
}

wayfarer_package::with_setters!(RouteOverlay {
    with_geometry_kind(geometry_kind: RouteOverlayGeometryKind),
    with_points(points: impl IntoIterator<Item = GeoPoint>),
    with_policy(policy: RouteOverlayPolicy),
    with_projection_distance_m(projection_distance_m: u32),
    with_cost_multiplier(cost_multiplier: Some(f64)),
    with_speed_kph(speed_kph: Some(f64)),
    with_profiles(profiles: impl IntoIterator<Item = MobilityProfile>),
    with_valid_from_ms(valid_from_ms: Some(i64)),
    with_valid_to_ms(valid_to_ms: Some(i64)),
    with_edges(edges: impl IntoIterator<Item = RouteEdgeRange>),
    with_source(source: Some(RouteOverlaySource)),
});

impl RouteOverlay {
    /// A geometry overlay with no time window, profile list or source.
    pub fn new(
        geometry_kind: RouteOverlayGeometryKind,
        points: Vec<GeoPoint>,
        policy: RouteOverlayPolicy,
        projection_distance_m: u32,
    ) -> Self {
        Self {
            geometry_kind,
            points,
            policy,
            projection_distance_m,
            cost_multiplier: None,
            speed_kph: None,
            profiles: Vec::new(),
            valid_from_ms: None,
            valid_to_ms: None,
            edges: Vec::new(),
            source: None,
        }
    }

    /// Whether the overlay is active at `time_ms` (its window holds it).
    pub fn active_at(&self, time_ms: i64) -> bool {
        self.valid_from_ms.is_none_or(|from| from <= time_ms)
            && self.valid_to_ms.is_none_or(|to| time_ms < to)
    }

    /// Whether the overlay applies to `profile` and, with `evaluated_at_ms`,
    /// is active at that time.
    fn applies(&self, profile: MobilityProfile, evaluated_at_ms: Option<i64>) -> bool {
        (self.profiles.is_empty() || self.profiles.contains(&profile))
            && evaluated_at_ms.is_none_or(|time| self.active_at(time))
    }

    /// A `slow_go` overlay's cost multiplier.
    fn slow_go_multiplier(&self) -> f64 {
        self.cost_multiplier.unwrap_or(2.0)
    }

    fn has_window(&self) -> bool {
        self.valid_from_ms.is_some() || self.valid_to_ms.is_some()
    }

    /// The overlay's label in reports: its set item id, else its index.
    fn label(&self, index: usize) -> String {
        self.source.as_ref().map_or_else(
            || format!("overlay[{index}]"),
            |source| source.item_id.clone(),
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RouteSegment {
    Routed(Box<LegResult>),
    Direct(Box<DirectRouteLeg>),
}

impl RouteSegment {
    pub fn as_routed(&self) -> Option<&LegResult> {
        match self {
            Self::Routed(route) => Some(route),
            Self::Direct(_) => None,
        }
    }

    /// The leg's points; empty when the request asked for an encoded
    /// `geometryFormat`.
    pub fn geometry(&self) -> &[GeoPoint] {
        match self {
            Self::Routed(route) => &route.geometry,
            Self::Direct(leg) => &leg.geometry,
        }
    }

    /// The leg's length.
    pub fn distance_m(&self) -> f64 {
        match self {
            Self::Routed(route) => route.distance_m,
            Self::Direct(leg) => leg.distance_m,
        }
    }

    /// The leg's travel time.
    pub fn duration_s(&self) -> f64 {
        match self {
            Self::Routed(route) => route.duration_s,
            Self::Direct(leg) => leg.duration_s,
        }
    }

    /// The leg's cost (a direct leg's is its duration).
    pub fn cost(&self) -> f64 {
        match self {
            Self::Routed(route) => route.cost,
            Self::Direct(leg) => leg.duration_s,
        }
    }

    fn maneuvers(&self) -> &[RouteManeuver] {
        match self {
            Self::Routed(route) => &route.maneuvers,
            Self::Direct(leg) => std::slice::from_ref(&leg.maneuver),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RouteSummaryDiagnostics {
    pub segment_count: usize,
    pub routed_segment_count: usize,
    pub direct_segment_count: usize,
    pub visited_edge_count: usize,
    pub settled_node_count: usize,
    pub projected_overlay_count: usize,
    pub mobility_adjustment_count: usize,
    pub inaccessible_edge_count: usize,
    pub destination_only_penalty_count: usize,
    pub ford_penalty_count: usize,
    pub toll_penalty_count: usize,
    pub ferry_penalty_count: usize,
    pub gate_penalty_count: usize,
    pub access_restriction_penalty_count: usize,
    pub overlay_multiplier_count: usize,
    pub warning_edge_count: usize,
    #[deprecated(
        since = "0.8.0",
        note = "renamed `connector_*` before 1.0; diagnostics carry no compatibility promise"
    )]
    pub ssvg_partial_edge_fragment_used_count: usize,
    #[deprecated(
        since = "0.8.0",
        note = "renamed `connector_*` before 1.0; diagnostics carry no compatibility promise"
    )]
    pub ssvg_connector_used_count: usize,
    #[deprecated(
        since = "0.8.0",
        note = "renamed `connector_*` before 1.0; diagnostics carry no compatibility promise"
    )]
    pub ssvg_endpoint_connector_used_count: usize,
    #[deprecated(
        since = "0.8.0",
        note = "renamed `connector_*` before 1.0; diagnostics carry no compatibility promise"
    )]
    pub ssvg_road_entry_connector_used_count: usize,
    #[deprecated(
        since = "0.8.0",
        note = "renamed `connector_*` before 1.0; diagnostics carry no compatibility promise"
    )]
    pub ssvg_road_bypass_connector_used_count: usize,
    #[deprecated(
        since = "0.8.0",
        note = "renamed `connector_*` before 1.0; diagnostics carry no compatibility promise"
    )]
    pub ssvg_cross_country_connector_used_count: usize,
    pub origin_candidate_count: usize,
    pub destination_candidate_count: usize,
    pub rejected_candidate_count: usize,
    pub origin_rejected_candidate_count: usize,
    pub destination_rejected_candidate_count: usize,
    pub origin_best_candidate_score_basis_points: Option<u32>,
    pub destination_best_candidate_score_basis_points: Option<u32>,
    /// Waypoints whose outgoing leg starts away from where the incoming one
    /// ended (each such leg's first shape segment is flagged `WaypointGap`).
    pub waypoint_gap_count: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RouteAlternatives {
    NotRequested,
    Computed(Vec<RouteAlternative>),
    UnavailableForMultiLeg,
    UnavailableForDirectLeg,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RouteSegmentShape {
    pub route_segment_index: usize,
    pub segment: RouteShapeSegment,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RouteExplanationSeverity {
    Info,
    Cost,
    Warning,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RouteExplanationKind {
    DominantCostDriver(RouteCostDriverKind),
    DynamicOverlay,
    MobilityPolicy,
    SpeedPolicy,
    ConditionalRestrictions,
    AccessConstraints,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RouteExplanation {
    pub kind: RouteExplanationKind,
    pub severity: RouteExplanationSeverity,
    pub edge_count: Option<usize>,
    pub value: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RouteResult {
    /// One per leg, in order: a routed leg's full single-leg result, or a
    /// direct leg.
    pub segments: Vec<RouteSegment>,
    /// How each of the request's locations snapped onto the road network,
    /// from the leg arriving at it and the leg leaving it.
    pub location_matches: Vec<RouteLocationMatch>,
    pub edge_ids: Vec<u64>,
    pub geometry: Vec<GeoPoint>,
    /// `geometry` as an encoded polyline at precision 6, when the request
    /// asks for `geometryFormat: "polyline6"`; `geometry` is then empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub polyline6: Option<String>,
    /// `geometry` as a GeoJSON `LineString`, when the request asks for
    /// `geometryFormat: "geojson"`; `geometry` is then empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub geojson: Option<GeoJsonLineString>,
    pub distance_m: f64,
    pub duration_s: f64,
    pub cost: f64,
    pub maneuvers: Vec<RouteManeuver>,
    pub recosts: Vec<RouteRecostSummary>,
    pub edge_attributions: Vec<RouteEdgeAttribution>,
    pub shape_segments: Vec<RouteSegmentShape>,
    pub alternatives: RouteAlternatives,
    pub policy_summary: Option<RoutePolicySummary>,
    pub cost_summary: RouteCostSummary,
    pub explanations: Vec<RouteExplanation>,
    pub overlay_diagnostics: RouteOverlayDiagnostics,
    /// Counts over the whole request (unstable: diagnostics carry no
    /// compatibility promise).
    pub diagnostics: RouteSummaryDiagnostics,
    /// Overlays the route uses: every applied overlay with at least one
    /// route edge, with its set item id and versions when it has them.
    pub overlay_uses: Vec<RouteOverlayUse>,
    /// Overlay time windows (`RouteOverlay::valid_from_ms`), when
    /// any overlay has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overlay_windows: Option<RouteOverlayWindows>,
    /// When each leg leaves and arrives, for a request with
    /// `leg_departures_at_ms`; empty otherwise. The route's `duration_s` is
    /// travel alone: a wait at a waypoint is the gap between one leg's
    /// arrival and the next one's departure.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub leg_times: Vec<RouteLegTime>,
    /// What each automatic leg (`RouteLegMode::Auto`) chose, in leg order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub leg_choices: Vec<RouteLegChoice>,
    /// Qualified legal access along every routed leg, in route order (see
    /// `LegResult::qualified_access`).
    pub qualified_access: Vec<RouteQualifiedAccess>,
    /// The SAR relaxations the routed legs used, merged; SAR requests only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sar: Option<RouteSarReport>,
    /// The route's total climb and descent over its routed legs, on
    /// packages with elevation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elevation: Option<crate::types::RouteElevation>,
}

impl RouteResult {
    /// The route's points: `geometry`, or decoded from the `polyline6` or
    /// `geojson` that replaced it.
    pub fn points(&self) -> Result<Vec<GeoPoint>, PolylineError> {
        match (&self.polyline6, &self.geojson) {
            (Some(encoded), _) if self.geometry.is_empty() => decode_polyline6(encoded),
            (None, Some(line)) if self.geometry.is_empty() => Ok(line.to_points()),
            _ => Ok(self.geometry.clone()),
        }
    }
}

/// One overlay the route crosses.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RouteOverlayUse {
    /// The overlay's index in the request's overlays (overlay-set items
    /// follow them).
    pub overlay_index: usize,
    pub label: String,
    pub policy: RouteOverlayPolicy,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<RouteOverlaySource>,
    pub route_edge_count: usize,
    pub route_length_m: f64,
}

/// When one leg of a route leaves and arrives (UTC ms).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct RouteLegTime {
    /// The leg's own departure, or the previous leg's arrival when that is
    /// later or the leg has none. The leg is evaluated at this time (within
    /// seconds of it after a direct leg, which is timed to the location
    /// itself before the next leg has snapped).
    pub departure_at_ms: i64,
    pub arrival_at_ms: i64,
}

/// What the time windows of a request's overlays did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RouteOverlayWindows {
    /// The time the windows were evaluated at (UTC ms): with
    /// `leg_departures_at_ms`, the first leg's.
    pub evaluated_at_ms: i64,
    /// Overlays outside their window (on every leg), by label: not applied.
    pub inactive_overlay_items: Vec<String>,
    /// Applied overlays whose window ends before the estimated arrival
    /// (evaluation time plus the route's duration, or the arrival of a leg
    /// they apply to). The search is static: it does not see an item expire
    /// en route.
    pub overlay_window_ends_within_route: bool,
    pub ending_within_route: Vec<String>,
}

/// Correlation evidence for a stop from both adjacent routed legs.
///
/// Keeping both sides avoids the old direct-to-routed gap where a waypoint was
/// considered unsnapped merely because its incoming leg was direct, even though
/// its outgoing routed leg successfully correlated it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RouteLocationMatch {
    pub incoming: Option<CorrelatedLocation>,
    pub outgoing: Option<CorrelatedLocation>,
}

impl RouteLocationMatch {
    pub fn preferred(&self) -> Option<&CorrelatedLocation> {
        self.incoming.as_ref().or(self.outgoing.as_ref())
    }
}

/// A route through two or more locations.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RouteRequest {
    /// The origin, any waypoints in order, and the destination (2 to
    /// [`MAX_ROUTE_LOCATIONS`]).
    pub locations: Vec<RouteLocation>,
    pub profile: MobilityProfile,
    #[serde(default)]
    pub options: RouteOptions,
    /// How each leg is travelled, one per pair of consecutive locations;
    /// empty: every leg is routed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub legs: Vec<RouteLegMode>,
    /// Closures and other overlays, as geometry or package edges.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overlays: Vec<RouteOverlay>,
    /// When the trip departs (UTC ms): the time overlay windows and
    /// conditional restrictions (`no @ (Mo-Fr 07:00-09:00)`, read in the
    /// package's local time) are evaluated at, unless the costing options
    /// set `conditional_restriction_eval_at_ms`. Absent both, no conditional
    /// restriction applies and an overlay with a time window is refused:
    /// the engine doesn't read the clock, so pass the current time for
    /// "now".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub departure_at_ms: Option<i64>,
    /// When each leg leaves (UTC ms), one per pair of consecutive
    /// locations: overlay windows, conditional restrictions and traffic
    /// speeds are then evaluated for each leg at its own departure instead
    /// of once for the request. A leg leaves at its time, or when the
    /// previous leg arrives if that is later; `None` (JSON `null`) leaves on
    /// arrival, and for the first leg at `departure_at_ms`. The first leg
    /// needs one of the two, and `conditional_restriction_eval_at_ms` can't
    /// be set too. The result has each leg's times (`leg_times`). Empty:
    /// every leg is evaluated at `departure_at_ms`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub leg_departures_at_ms: Vec<Option<i64>>,
    /// Traffic speeds (see [`crate::traffic`]): rules that set edge speeds by
    /// road class, area, edge or OSM way, in weekly time bands of the
    /// package's local time, evaluated once at the request's evaluation time
    /// (`departure_at_ms`), or at each leg's with `leg_departures_at_ms`.
    /// Absent: the profile's own speeds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub traffic_speeds: Option<crate::TrafficSpeedsRef>,
    /// Dynamic overlays (split edges, connectors) for one routed leg only,
    /// keyed by leg index, so a leg's connectors are not exposed to the
    /// others' endpoints.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub leg_dynamic_overlays: BTreeMap<usize, RouteDynamicOverlay>,
    /// How the result carries its geometry: as `points` (the default), or
    /// encoded as `polyline6` or `geojson` wherever the result has one
    /// (the route, each segment, leg, alternative and direct leg), with
    /// `geometry` left empty there.
    #[serde(default, skip_serializing_if = "GeometryFormat::is_points")]
    pub geometry_format: GeometryFormat,
}

wayfarer_package::with_setters!(RouteRequest {
    with_locations(locations: impl IntoIterator<Item = RouteLocation>),
    with_profile(profile: MobilityProfile),
    with_options(options: RouteOptions),
    with_legs(legs: impl IntoIterator<Item = RouteLegMode>),
    with_departure_at_ms(departure_at_ms: Some(i64)),
    with_leg_departures_at_ms(leg_departures_at_ms: impl IntoIterator<Item = Option<i64>>),
    with_leg_dynamic_overlays(leg_dynamic_overlays: impl IntoIterator<Item = (usize, RouteDynamicOverlay)>),
    with_geometry_format(geometry_format: GeometryFormat),
    with_overlays(overlays: impl IntoIterator<Item = RouteOverlay>),
});

impl RouteRequest {
    /// A routed trip from `origin` to `destination`.
    pub fn new(origin: GeoPoint, destination: GeoPoint, profile: MobilityProfile) -> Self {
        Self::through([origin, destination], profile)
    }

    /// A routed trip through `points` in order (origin, waypoints,
    /// destination).
    pub fn through(points: impl IntoIterator<Item = GeoPoint>, profile: MobilityProfile) -> Self {
        Self {
            locations: points.into_iter().map(RouteLocation::new).collect(),
            profile,
            options: RouteOptions::default(),
            legs: Vec::new(),
            overlays: Vec::new(),
            departure_at_ms: None,
            leg_departures_at_ms: Vec::new(),
            traffic_speeds: None,
            leg_dynamic_overlays: BTreeMap::new(),
            geometry_format: GeometryFormat::Points,
        }
    }

    /// Adds an overlay (`with_overlays` replaces them all).
    pub fn with_overlay(mut self, overlay: RouteOverlay) -> Self {
        self.overlays.push(overlay);
        self
    }

    /// How leg `index` is travelled.
    pub fn leg_mode(&self, index: usize) -> RouteLegMode {
        self.legs.get(index).copied().unwrap_or_default()
    }
}

fn invalid(reason: &'static str) -> RouteFailure {
    RouteFailure::new(
        RouteError::InvalidRequest { reason },
        RouteDiagnostics::default(),
    )
}

fn too_large(what: &'static str) -> RouteFailure {
    RouteFailure::new(
        RouteError::RequestTooLarge { what },
        RouteDiagnostics::default(),
    )
}

/// [`RoutingEngine::route`].
pub(crate) fn route(
    engine: &RoutingEngine,
    request: RouteRequest,
) -> Result<RouteResult, RouteFailure> {
    validate_request(&request)?;
    engine
        .validate_hills(&request.options, request.profile)
        .map_err(|error| RouteFailure::new(error, RouteDiagnostics::default()))?;
    validate_sar(engine, &request.options, request.profile)?;
    let geometry_format = request.geometry_format;
    let leg_count = request.locations.len() - 1;
    let legs = (0..leg_count)
        .map(|index| request.leg_mode(index))
        .collect::<Vec<_>>();
    let RouteRequest {
        locations,
        profile,
        mut options,
        overlays,
        departure_at_ms,
        leg_departures_at_ms,
        leg_dynamic_overlays,
        traffic_speeds,
        ..
    } = request;
    let alternatives_requested = options.alternatives.requested_alternative_count > 0;
    if legs.len() > 1 || legs.contains(&RouteLegMode::Direct) {
        options.alternatives.requested_alternative_count = 0;
    }

    let auto_legs = legs
        .contains(&RouteLegMode::Auto)
        .then(|| AutoLegs::new(engine, profile, &mut options));

    // Overlay windows, conditional tags and traffic speeds are evaluated at
    // one time for the whole request, or at each leg's own departure.
    let mut clock = if leg_departures_at_ms.is_empty() {
        None
    } else {
        LegClock::new(departure_at_ms, &leg_departures_at_ms)
    };
    let projections = OverlayProjections::new(engine, &overlays, profile);
    let phrasebook = Phrasebook::for_language(options.language.as_deref());
    // The overlays applied to every leg, or to each leg in turn.
    let mut applied = Vec::<Vec<usize>>::new();
    let mut evaluated_at_ms = None;
    let mut traffic_speeds = traffic_speeds;
    if clock.is_none() {
        let evaluation_at_ms =
            crate::time::resolve_evaluation_time(engine, departure_at_ms, &mut options);
        evaluated_at_ms = window_evaluation_time(&overlays, evaluation_at_ms)
            .map_err(|error| RouteFailure::new(error, RouteDiagnostics::default()))?;
        applied.push(projections.apply(evaluated_at_ms, &mut options));
        validate_options(&options)?;
        // Traffic speeds at the same evaluation time, after the request's own
        // edge constraints were checked (see `traffic::apply_traffic_speeds`).
        crate::traffic::apply_traffic_speeds(
            engine,
            traffic_speeds.as_ref(),
            profile,
            &mut options,
        )
        .map_err(|error| RouteFailure::new(error, RouteDiagnostics::default()))?;
    } else if let Some(document) = &traffic_speeds {
        // Bound once for all legs.
        let bound = document
            .bind(engine)
            .map_err(|error| RouteFailure::new(error, RouteDiagnostics::default()))?;
        traffic_speeds = Some(bound.into());
    }

    let mut leg_choices = Vec::new();
    let mut segments = Vec::<Option<RouteSegment>>::with_capacity(legs.len());
    for (segment_index, leg) in legs.iter().copied().enumerate() {
        if leg == RouteLegMode::Direct {
            if let Some(clock) = &mut clock {
                // Its ends follow the legs around it, routed later: until
                // then it runs to the location itself.
                let origin = segment_index
                    .checked_sub(1)
                    .and_then(|previous| segments[previous].as_ref())
                    .and_then(|segment| segment.geometry().last().copied())
                    .unwrap_or(locations[segment_index].point);
                let destination = locations[segment_index + 1].point;
                clock.arrive(direct_leg_duration_s(origin, destination, profile));
                applied.push(Vec::new());
            }
            segments.push(None);
            continue;
        }
        let mut leg_options = options.clone();
        if let Some(clock) = &clock {
            let departure_at_ms = clock.departure_at_ms();
            crate::time::resolve_evaluation_time(engine, Some(departure_at_ms), &mut leg_options);
            applied.push(projections.apply(Some(departure_at_ms), &mut leg_options));
            validate_options(&leg_options)
                .and_then(|()| {
                    crate::traffic::apply_traffic_speeds(
                        engine,
                        traffic_speeds.as_ref(),
                        profile,
                        &mut leg_options,
                    )
                    .map_err(|error| RouteFailure::new(error, RouteDiagnostics::default()))
                })
                .map_err(|failure| on_leg(failure, segment_index))?;
        }
        if let Some(overlay) = leg_dynamic_overlays.get(&segment_index) {
            merge_dynamic_overlay(&mut leg_options.dynamic_overlay, overlay.clone());
            validate_options(&leg_options)?;
        }
        let request = LegRequest {
            origin: locations[segment_index].point,
            destination: locations[segment_index + 1].point,
            profile,
            options: leg_options,
            origin_options: locations[segment_index].options.clone(),
            destination_options: locations[segment_index + 1].options.clone(),
        };
        // A waypoint is snapped once: the leg leaving it starts where the leg
        // arriving at it ended, facing on, so it neither lands on another edge
        // nor turns back unannounced. When that cannot route, the waypoint is
        // snapped afresh (and any gap shows in the stitched result). A
        // waypoint reached by a costed access stretch is left the same way,
        // by a stretch of its own (`crate::access`).
        let continued = segment_index
            .checked_sub(1)
            .and_then(|previous| segments[previous].as_ref())
            .and_then(RouteSegment::as_routed)
            .filter(|previous| previous.destination.access.is_none())
            .map(|previous| continuing_request(&request, &previous.destination))
            .and_then(|continued| engine.route_leg(continued).ok());
        let route = match continued {
            Some(route) => Ok(route),
            None => engine.route_leg(request),
        };
        let (segment, duration_s) =
            match auto_legs.as_ref().filter(|_| leg == RouteLegMode::Auto) {
                Some(auto_legs) => {
                    let [origin, destination] =
                        [segment_index, segment_index + 1].map(|index| locations[index].point);
                    let direct = auto_legs.direct(origin, destination, phrasebook);
                    // The overlays active when this leg leaves, as its search had.
                    let active_at_ms = clock.as_ref().map(LegClock::departure_at_ms);
                    let active = overlays
                        .iter()
                        .filter(|overlay| {
                            overlay.applies(profile, active_at_ms.or(evaluated_at_ms))
                        })
                        .collect::<Vec<_>>();
                    auto_legs
                        .choose(segment_index, &direct, route, &active)
                        .map(|(segment, choice)| {
                            let duration_s = segment
                                .as_ref()
                                .map_or(choice.direct.duration_s, RouteSegment::duration_s);
                            leg_choices.push(choice);
                            (segment, duration_s)
                        })
                }
                None => route.map(|route| {
                    let duration_s = route.duration_s;
                    (Some(RouteSegment::Routed(Box::new(route))), duration_s)
                }),
            }
            .map_err(|failure| on_leg(failure, segment_index))?;
        if let Some(clock) = &mut clock {
            clock.arrive(duration_s);
            if segment.is_none() {
                // A straight line takes no road an overlay covers.
                applied[segment_index].clear();
            }
        }
        segments.push(segment);
    }

    for index in 0..segments.len() {
        if segments[index].is_some() {
            continue;
        }
        let origin = index
            .checked_sub(1)
            .and_then(|previous| segments[previous].as_ref())
            .and_then(|segment| segment.geometry().last().copied())
            .unwrap_or(locations[index].point);
        let destination = segments
            .get(index + 1)
            .and_then(Option::as_ref)
            .and_then(|segment| segment.geometry().first().copied())
            .unwrap_or(locations[index + 1].point);
        let direct = match auto_legs
            .as_ref()
            .filter(|_| legs[index] == RouteLegMode::Auto)
        {
            Some(auto_legs) => auto_legs.direct(origin, destination, phrasebook),
            None => direct_route_leg_in(origin, destination, profile, phrasebook),
        };
        segments[index] = Some(RouteSegment::Direct(Box::new(direct)));
    }
    let segments = segments.into_iter().flatten().collect::<Vec<_>>();
    // Each leg's times from the legs as built.
    let leg_times = LegClock::new(departure_at_ms, &leg_departures_at_ms)
        .filter(|_| clock.is_some())
        .map(|mut clock| {
            segments
                .iter()
                .map(|segment| clock.arrive(segment.duration_s()))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let mut result = assemble_result(
        segments,
        projections.diagnostics(&applied),
        alternatives_requested,
        phrasebook,
    )?;
    result.leg_choices = leg_choices;
    result.leg_times = leg_times;
    result.overlay_uses = overlay_uses(&applied, &projections, &result.segments);
    result.overlay_windows = match (evaluated_at_ms, result.leg_times.as_slice()) {
        (Some(evaluated_at_ms), _) => {
            let arrival_ms =
                evaluated_at_ms.saturating_add((result.duration_s * 1000.0).ceil() as i64);
            Some(overlay_windows(
                &overlays,
                &applied,
                &[RouteLegTime {
                    departure_at_ms: evaluated_at_ms,
                    arrival_at_ms: arrival_ms,
                }],
            ))
        }
        (None, []) => None,
        (None, leg_times) => overlays
            .iter()
            .any(RouteOverlay::has_window)
            .then(|| overlay_windows(&overlays, &applied, leg_times)),
    };
    encode_geometry(&mut result, geometry_format);
    Ok(result)
}

/// The time `overlays`' windows are evaluated at: the request's evaluation
/// time when any has a window (`None` when none has). A windowed overlay
/// without a time is refused: the engine doesn't read the clock.
fn window_evaluation_time(
    overlays: &[RouteOverlay],
    evaluation_at_ms: Option<i64>,
) -> Result<Option<i64>, RouteError> {
    if !overlays.iter().any(RouteOverlay::has_window) {
        return Ok(None);
    }
    evaluation_at_ms
        .map(Some)
        .ok_or(RouteError::InvalidRequest {
            reason: "an overlay with a time window needs departureAtMs",
        })
}

/// The request's SAR option against the package (`RouteSarCapability`):
/// typed `SarUnavailable` for a relaxation without package data, an invalid
/// request for a surcharge below the package minimum or a non-Wheeled
/// profile.
fn validate_sar(
    engine: &RoutingEngine,
    options: &RouteOptions,
    profile: MobilityProfile,
) -> Result<(), RouteFailure> {
    crate::sar::validate_request(
        options.sar.as_ref(),
        profile,
        &engine.package().sar_capability(),
    )
    .map_err(|error| match error {
        RouteError::SarUnavailable { relaxation } => RouteFailure::new(
            RouteError::SarUnavailable { relaxation },
            RouteDiagnostics::default(),
        ),
        RouteError::InvalidRequest { reason } => invalid(reason),
        _ => invalid("sar options"),
    })
}

/// `failure`, of leg `segment_index`.
fn on_leg(mut failure: RouteFailure, segment_index: usize) -> RouteFailure {
    failure.segment_index = Some(segment_index);
    failure
}

/// The overlays applied to leg `index`: `applied` has one list for every leg
/// or one per leg.
fn applied_on(applied: &[Vec<usize>], index: usize) -> &[usize] {
    match applied {
        [all] => all,
        each => each.get(index).map_or(&[], Vec::as_slice),
    }
}

/// What the overlays' windows did, over the stretches they were evaluated
/// for: the whole route, or each leg (`applied` is as in [`applied_on`]).
fn overlay_windows(
    overlays: &[RouteOverlay],
    applied: &[Vec<usize>],
    stretches: &[RouteLegTime],
) -> RouteOverlayWindows {
    let ending_within_route = overlays
        .iter()
        .enumerate()
        .filter(|(index, overlay)| {
            overlay.valid_to_ms.is_some_and(|to| {
                stretches.iter().enumerate().any(|(stretch, times)| {
                    to < times.arrival_at_ms && applied_on(applied, stretch).contains(index)
                })
            })
        })
        .map(|(index, overlay)| overlay.label(index))
        .collect::<Vec<_>>();
    RouteOverlayWindows {
        evaluated_at_ms: stretches[0].departure_at_ms,
        inactive_overlay_items: overlays
            .iter()
            .enumerate()
            .filter(|(_, overlay)| {
                !stretches
                    .iter()
                    .any(|times| overlay.active_at(times.departure_at_ms))
            })
            .map(|(index, overlay)| overlay.label(index))
            .collect(),
        overlay_window_ends_within_route: !ending_within_route.is_empty(),
        ending_within_route,
    }
}

/// Every applied overlay the route crosses on the legs it applies to, with
/// how much of the route.
fn overlay_uses(
    applied: &[Vec<usize>],
    projections: &OverlayProjections<'_>,
    segments: &[RouteSegment],
) -> Vec<RouteOverlayUse> {
    applied
        .iter()
        .flatten()
        .copied()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter_map(|index| {
            let edge_ids = &projections.get(index).edge_ids;
            let edges = segments
                .iter()
                .enumerate()
                .filter(|(leg, _)| applied_on(applied, *leg).contains(&index))
                .filter_map(|(_, segment)| segment.as_routed())
                .flat_map(|route| route.legs.iter().flat_map(|leg| &leg.edges))
                .filter(|edge| edge_ids.contains(&edge.edge_id))
                .collect::<Vec<_>>();
            if edges.is_empty() {
                return None;
            }
            let definition = &projections.overlays[index];
            Some(RouteOverlayUse {
                overlay_index: index,
                label: definition.label(index),
                policy: definition.policy,
                source: definition.source.clone(),
                route_edge_count: edges.len(),
                route_length_m: edges.iter().map(|edge| edge.distance_m).sum(),
            })
        })
        .collect()
}

/// `request` departing from where the previous leg arrived (`arrival`), in the
/// direction it arrived in unless the waypoint sets a heading of its own.
fn continuing_request(request: &LegRequest, arrival: &CorrelatedLocation) -> LegRequest {
    let mut continued = request.clone();
    continued.origin = arrival.snapped_point;
    if continued.origin_options.heading_deg.is_none()
        && let Some(heading) = arrival.heading_deg
    {
        continued.origin_options.heading_deg = Some(heading);
        continued.origin_options.heading_tolerance_deg = continued
            .origin_options
            .heading_tolerance_deg
            .or(Some(WAYPOINT_CONTINUITY_HEADING_TOLERANCE_DEG));
    }
    continued
}

/// A request's overlays on the package's edges, each projected when it is
/// first applied and kept, so that the legs of a route share them.
struct OverlayProjections<'a> {
    engine: &'a RoutingEngine,
    overlays: &'a [RouteOverlay],
    profile: MobilityProfile,
    projected: Vec<OnceCell<RouteOverlayGeometryProjection>>,
}

impl<'a> OverlayProjections<'a> {
    fn new(
        engine: &'a RoutingEngine,
        overlays: &'a [RouteOverlay],
        profile: MobilityProfile,
    ) -> Self {
        Self {
            engine,
            overlays,
            profile,
            projected: vec![OnceCell::new(); overlays.len()],
        }
    }

    /// The edges overlay `index` covers.
    fn get(&self, index: usize) -> &RouteOverlayGeometryProjection {
        self.projected[index].get_or_init(|| {
            let overlay = &self.overlays[index];
            if overlay.edges.is_empty() {
                return project_route_overlay_geometry(
                    self.engine.route_graph_view(),
                    overlay.geometry_kind,
                    &overlay.points,
                    overlay.projection_distance_m,
                );
            }
            RouteOverlayGeometryProjection {
                edge_ids: overlay.edges.iter().map(|edge| edge.edge_id).collect(),
                edge_ranges: overlay
                    .edges
                    .iter()
                    .filter(|edge| edge.start_fraction > 0.0 || edge.end_fraction < 1.0)
                    .copied()
                    .collect(),
                confidence_basis_points: 10_000,
                ..Default::default()
            }
        })
    }

    /// Applies the overlays to `options` and returns the indexes of the ones
    /// applied. An overlay is skipped when its `profiles` leave out the
    /// request's, (with `evaluated_at_ms`) its window does not hold that
    /// time, or it covers no edge. Precedence is fixed (see
    /// [`RouteOverlayPolicy`]): a block is dropped on an edge an `open` with a
    /// later `valid_from_ms` covers; a block wins over everything else (the
    /// engine's blocks do); discounts multiply and slow-go factors take the
    /// largest; the slowest speed override stands.
    fn apply(&self, evaluated_at_ms: Option<i64>, options: &mut RouteOptions) -> Vec<usize> {
        let applied = self
            .overlays
            .iter()
            .enumerate()
            .filter(|(_, overlay)| overlay.applies(self.profile, evaluated_at_ms))
            .filter(|(index, _)| !self.get(*index).edge_ids.is_empty())
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        apply_projected(self, &applied, options);
        applied
    }

    /// What the overlays did over the whole request, each counted once
    /// however many legs it applies to (`applied` is as in [`applied_on`]).
    fn diagnostics(&self, applied: &[Vec<usize>]) -> RouteOverlayDiagnostics {
        let applied = applied.iter().flatten().copied().collect::<BTreeSet<_>>();
        let mut diagnostics = RouteOverlayDiagnostics {
            projection_backend: Some(
                self.engine
                    .route_graph_view()
                    .overlay_projection_backend()
                    .to_string(),
            ),
            ..RouteOverlayDiagnostics::default()
        };
        for (index, overlay) in self.overlays.iter().enumerate() {
            // Never projected: left out by its profiles or its window.
            let Some(projection) = self.projected[index].get() else {
                diagnostics.ignored_overlay_count += 1;
                continue;
            };
            diagnostics.explicit_edge_reference_count += overlay.edges.len();
            if !applied.contains(&index) {
                continue;
            }
            diagnostics.projected_geometry_count += 1;
            diagnostics.area_inside_edge_count += projection.inside_edge_count;
            diagnostics.area_intersecting_edge_count += projection.intersecting_edge_count;
            diagnostics.area_near_edge_count += projection.near_edge_count;
            diagnostics.partial_edge_range_count += projection.partial_edge_range_count;
            diagnostics.projection_confidence_basis_points = Some(
                diagnostics
                    .projection_confidence_basis_points
                    .map_or(projection.confidence_basis_points, |current| {
                        current.min(projection.confidence_basis_points)
                    }),
            );
            match overlay.policy {
                RouteOverlayPolicy::NoGo => diagnostics.no_go_overlay_count += 1,
                RouteOverlayPolicy::SlowGo => diagnostics.slow_go_overlay_count += 1,
                RouteOverlayPolicy::Warning => diagnostics.hazard_warning_overlay_count += 1,
                RouteOverlayPolicy::Discount => diagnostics.discount_overlay_count += 1,
                RouteOverlayPolicy::Open => diagnostics.open_overlay_count += 1,
            }
        }
        diagnostics
    }
}

/// Adds the edges of the overlays in `applied` to `options`
/// ([`OverlayProjections::apply`]).
fn apply_projected(
    projections: &OverlayProjections<'_>,
    applied: &[usize],
    options: &mut RouteOptions,
) {
    let projected = applied
        .iter()
        .map(|index| (&projections.overlays[*index], projections.get(*index)))
        .collect::<Vec<_>>();
    // Each opened edge with its latest opening time (absent: earliest).
    let mut opened = BTreeMap::<u64, Option<i64>>::new();
    for (definition, overlay) in &projected {
        if definition.policy == RouteOverlayPolicy::Open {
            let from = definition.valid_from_ms;
            for edge_id in &overlay.edge_ids {
                let entry = opened.entry(*edge_id).or_insert(from);
                *entry = (*entry).max(from);
            }
        }
    }
    // An open from after the block's start wins over the block.
    let opened_after = |edge_id: u64, block_from: Option<i64>| {
        opened
            .get(&edge_id)
            .is_some_and(|open_from| *open_from > block_from)
    };
    let set_speed = |options: &mut RouteOptions, edge_id: u64, speed_kph: f64| {
        options
            .edge_speed_overrides
            .entry(edge_id)
            .and_modify(|current| *current = current.min(speed_kph))
            .or_insert(speed_kph);
    };
    for (definition, overlay) in &projected {
        let ranged = overlay
            .edge_ranges
            .iter()
            .map(|range| range.edge_id)
            .collect::<BTreeSet<_>>();
        match definition.policy {
            RouteOverlayPolicy::NoGo => {
                let from = definition.valid_from_ms;
                options.blocked_edge_ids.extend(
                    overlay
                        .edge_ids
                        .iter()
                        .copied()
                        .filter(|edge_id| !opened_after(*edge_id, from)),
                );
                options.blocked_edge_ranges.extend(
                    overlay
                        .edge_ranges
                        .iter()
                        .filter(|range| !opened_after(range.edge_id, from))
                        .copied(),
                );
            }
            RouteOverlayPolicy::SlowGo => {
                let multiplier = definition.slow_go_multiplier();
                for edge_id in &overlay.edge_ids {
                    options
                        .edge_cost_multipliers
                        .entry(*edge_id)
                        .and_modify(|current| *current = current.max(multiplier))
                        .or_insert(multiplier);
                }
                options
                    .edge_cost_multiplier_ranges
                    .extend(
                        overlay
                            .edge_ranges
                            .iter()
                            .map(|range| RouteEdgeCostMultiplierRange {
                                edge_id: range.edge_id,
                                start_fraction: range.start_fraction,
                                end_fraction: range.end_fraction,
                                multiplier,
                            }),
                    );
            }
            RouteOverlayPolicy::Warning => {
                options.warning_edge_ids.extend(&overlay.edge_ids);
                options
                    .warning_edge_ranges
                    .extend(overlay.edge_ranges.iter().copied());
            }
            RouteOverlayPolicy::Discount => {
                // A projected range covers its stretch only; an edge without
                // one is covered whole. Discounts are ranges so that
                // overlapping ones multiply (one per overlay and edge).
                let whole = overlay
                    .edge_ids
                    .iter()
                    .filter(|edge_id| !ranged.contains(edge_id))
                    .map(|edge_id| RouteEdgeRange {
                        edge_id: *edge_id,
                        start_fraction: 0.0,
                        end_fraction: 1.0,
                    });
                let stretches = whole
                    .chain(overlay.edge_ranges.iter().copied())
                    .collect::<Vec<_>>();
                if let Some(multiplier) = definition.cost_multiplier {
                    options
                        .edge_cost_multiplier_ranges
                        .extend(stretches.iter().map(|range| RouteEdgeCostMultiplierRange {
                            edge_id: range.edge_id,
                            start_fraction: range.start_fraction,
                            end_fraction: range.end_fraction,
                            multiplier,
                        }));
                }
                if let Some(speed_kph) = definition.speed_kph {
                    for range in &stretches {
                        if range.start_fraction <= 0.0 && range.end_fraction >= 1.0 {
                            set_speed(options, range.edge_id, speed_kph);
                        } else {
                            options.edge_speed_override_ranges.push(
                                crate::RouteEdgeSpeedOverrideRange {
                                    edge_id: range.edge_id,
                                    start_fraction: range.start_fraction,
                                    end_fraction: range.end_fraction,
                                    speed_kph,
                                },
                            );
                        }
                    }
                }
            }
            RouteOverlayPolicy::Open => {
                // Opening applies to whole edges.
                options.opened_edge_ids.extend(&overlay.edge_ids);
                if let Some(speed_kph) = definition.speed_kph {
                    for edge_id in &overlay.edge_ids {
                        set_speed(options, *edge_id, speed_kph);
                    }
                }
            }
        }
    }
}

impl RouteDynamicOverlay {
    /// Adds `incoming`'s split ranges and connectors to `target` (or makes
    /// it `target`), refreshing the counts.
    pub fn merge_into(target: &mut Option<RouteDynamicOverlay>, incoming: RouteDynamicOverlay) {
        merge_dynamic_overlay(target, incoming);
    }
}

fn merge_dynamic_overlay(
    target: &mut Option<RouteDynamicOverlay>,
    mut incoming: RouteDynamicOverlay,
) {
    if let Some(existing) = target.as_mut() {
        existing
            .split_edge_ranges
            .append(&mut incoming.split_edge_ranges);
        existing.virtual_edges.append(&mut incoming.virtual_edges);
        existing.refresh_diagnostics();
    } else {
        incoming.refresh_diagnostics();
        *target = Some(incoming);
    }
}

#[cfg(test)]
mod tests {
    use super::assemble::{accumulate_product_diagnostics, merge_recost};
    use super::validate::validate_dynamic_overlay_totals;
    use super::*;
    use crate::RouteManeuverKind;
    use crate::direct_leg::direct_route_leg;

    #[test]
    fn legs_when_given_are_one_per_pair_of_locations() {
        let mut request = RouteRequest::new(
            GeoPoint::new(52.0, 21.0),
            GeoPoint::new(52.0, 21.1),
            MobilityProfile::Wheeled,
        );
        assert!(validate_request(&request).is_ok());
        request.legs = vec![RouteLegMode::Routed, RouteLegMode::Direct];
        assert_eq!(
            validate_request(&request).unwrap_err().error,
            RouteError::InvalidRequest {
                reason: "leg count must equal location count minus one"
            }
        );
        request.locations.truncate(1);
        assert!(validate_request(&request).is_err());
    }

    #[test]
    fn a_leg_dynamic_overlay_needs_a_routed_leg() {
        let mut request = RouteRequest::new(
            GeoPoint::new(52.0, 21.0),
            GeoPoint::new(52.0, 21.1),
            MobilityProfile::OnFoot,
        );
        request.legs = vec![RouteLegMode::Direct];
        request
            .leg_dynamic_overlays
            .insert(0, RouteDynamicOverlay::default());
        assert_eq!(
            validate_request(&request).unwrap_err().error,
            RouteError::InvalidRequest {
                reason: "leg dynamic overlay"
            }
        );
    }

    #[test]
    fn multi_leg_routes_never_claim_single_search_alternatives() {
        let direct =
            |a, b| RouteSegment::Direct(Box::new(direct_route_leg(a, b, MobilityProfile::OnFoot)));
        let result = assemble_result(
            vec![
                direct(GeoPoint::new(52.0, 21.0), GeoPoint::new(52.0, 21.1)),
                direct(GeoPoint::new(52.0, 21.1), GeoPoint::new(52.0, 21.2)),
            ],
            RouteOverlayDiagnostics::default(),
            true,
            Phrasebook::english(),
        )
        .unwrap();
        assert_eq!(
            result.alternatives,
            RouteAlternatives::UnavailableForMultiLeg
        );
        assert_eq!(result.diagnostics.direct_segment_count, 2);
    }

    #[test]
    fn dynamic_overlay_bounds_cover_the_whole_request() {
        let overlay_with_chunks = |edge_id, count| {
            let mut overlay = RouteDynamicOverlay::default();
            overlay.virtual_edges.push(crate::RouteDynamicVirtualEdge {
                edge_id,
                connector_id: format!("connector-{edge_id}"),
                connector_type: crate::RouteDynamicVirtualEdgeKind::CrossCountry,
                source_endpoint: None,
                source_point: None,
                source_edge_id: Some(1),
                source_fraction: Some(0.25),
                target_endpoint: None,
                target_point: None,
                target_edge_id: Some(2),
                target_fraction: Some(0.75),
                source_chunk_ids: vec!["chunk".to_string(); count],
                geometry: vec![GeoPoint::new(52.0, 21.0), GeoPoint::new(52.0, 21.1)],
                distance_m: 1.0,
                cost: 1.0,
                provenance: "test".to_string(),
            });
            overlay.refresh_diagnostics();
            overlay
        };
        let base = overlay_with_chunks(1, 2_049);
        let leg = overlay_with_chunks(2, 2_049);
        assert!(validate_dynamic_overlay_totals(Some(&base), std::iter::empty()).is_ok());
        assert_eq!(
            validate_dynamic_overlay_totals(Some(&base), std::iter::once(&leg))
                .unwrap_err()
                .error,
            RouteError::RequestTooLarge {
                what: "dynamic overlay provenance"
            }
        );
    }

    #[test]
    fn leg_leaving_a_waypoint_starts_where_the_previous_arrived() {
        let request = LegRequest::new(
            GeoPoint::new(52.0001, 21.0),
            GeoPoint::new(52.0, 21.1),
            MobilityProfile::Wheeled,
        );
        let arrival = CorrelatedLocation {
            edge_id: 1,
            compact_edge: Default::default(),
            shared_edge_info_id: 1,
            opposing_edge_id: Some(2),
            road_group_key: None,
            same_road_candidate_count: 1,
            source_node_id: 1,
            target_node_id: 2,
            snapped_point: GeoPoint::new(52.0, 21.0),
            distance_m: 11.0,
            fraction_along_edge: 0.5,
            heading_deg: Some(93),
            heading_delta_deg: None,
            side: crate::CorrelationSide::Left,
            component_size: None,
            outbound_reach_edge_count: None,
            inbound_reach_edge_count: None,
            layer: None,
            level: None,
            score: 1.0,
            score_breakdown: Default::default(),
            confidence: 1.0,
            access: None,
        };

        let continued = continuing_request(&request, &arrival);
        assert_eq!(continued.origin, arrival.snapped_point);
        assert_eq!(continued.origin_options.heading_deg, Some(93));
        assert_eq!(
            continued.origin_options.heading_tolerance_deg,
            Some(WAYPOINT_CONTINUITY_HEADING_TOLERANCE_DEG)
        );
        assert_eq!(continued.destination, request.destination);

        // A heading the waypoint sets is kept.
        let mut headed = request.clone();
        headed.origin_options = RouteEndpointOptions::default().with_heading(270);
        let continued = continuing_request(&headed, &arrival);
        assert_eq!(continued.origin_options.heading_deg, Some(270));
        assert_eq!(continued.origin_options.heading_tolerance_deg, None);
    }

    #[test]
    fn waypoint_gap_stays_in_the_stitched_geometry() {
        let direct =
            |a, b| RouteSegment::Direct(Box::new(direct_route_leg(a, b, MobilityProfile::OnFoot)));
        let joined_first = direct(GeoPoint::new(52.0, 21.0), GeoPoint::new(52.0, 21.001));
        let result = assemble_result(
            vec![
                joined_first.clone(),
                // Starts 7 m from where the first leg ended.
                direct(GeoPoint::new(52.0, 21.0011), GeoPoint::new(52.0, 21.002)),
            ],
            RouteOverlayDiagnostics::default(),
            false,
            Phrasebook::english(),
        )
        .unwrap();
        assert_eq!(result.diagnostics.waypoint_gap_count, 1);
        let first_len = joined_first.geometry().len();
        assert_eq!(result.geometry[first_len - 1], GeoPoint::new(52.0, 21.001));
        assert_eq!(result.geometry[first_len], GeoPoint::new(52.0, 21.0011));
        let second_leg_start = result
            .maneuvers
            .iter()
            .find(|maneuver| maneuver.leg_index == Some(1))
            .unwrap();
        assert_eq!(second_leg_start.begin_shape_index, first_len);
        let arrival = result
            .maneuvers
            .iter()
            .find(|maneuver| maneuver.kind == RouteManeuverKind::Waypoint);
        assert!(arrival.is_none_or(|arrival| arrival.leg_index == Some(0)));
    }

    #[allow(deprecated)]
    #[test]
    fn product_diagnostics_aggregate_engine_counts_without_phase_timings() {
        let engine = RouteDiagnostics {
            origin_candidate_count: 3,
            destination_candidate_count: 4,
            rejected_candidate_count: 2,
            origin_rejected_candidate_count: 1,
            destination_rejected_candidate_count: 1,
            origin_best_candidate_score_basis_points: Some(9_000),
            destination_best_candidate_score_basis_points: Some(8_500),
            inaccessible_edge_count: 5,
            destination_only_penalty_count: 6,
            ford_penalty_count: 7,
            toll_penalty_count: 8,
            ferry_penalty_count: 9,
            gate_penalty_count: 10,
            access_restriction_penalty_count: 11,
            overlay_multiplier_count: 12,
            ssvg_partial_edge_fragment_used_count: 13,
            ssvg_connector_used_count: 14,
            ssvg_endpoint_connector_used_count: 15,
            ssvg_road_entry_connector_used_count: 16,
            ssvg_road_bypass_connector_used_count: 17,
            ssvg_cross_country_connector_used_count: 18,
            ..RouteDiagnostics::default()
        };
        let mut summary = RouteSummaryDiagnostics::default();

        accumulate_product_diagnostics(&mut summary, &engine);

        assert_eq!(summary.inaccessible_edge_count, 5);
        assert_eq!(summary.overlay_multiplier_count, 12);
        assert_eq!(summary.ssvg_cross_country_connector_used_count, 18);
        assert_eq!(summary.origin_candidate_count, 3);
        assert_eq!(
            summary.destination_best_candidate_score_basis_points,
            Some(8_500)
        );
    }

    #[test]
    fn recost_merge_preserves_profile_and_sums_leg_evidence() {
        let recost = |cost: Option<f64>, blocked_edge_count| RouteRecostSummary {
            profile: MobilityProfile::Tracked,
            accessible: cost.is_some(),
            distance_m: 10.0,
            cost,
            duration_s: cost,
            blocked_edge_count,
            inaccessible_edge_count: 1,
            destination_only_penalty_count: 2,
            ford_penalty_count: 3,
            toll_penalty_count: 4,
            ferry_penalty_count: 5,
            gate_penalty_count: 6,
            access_restriction_penalty_count: 7,
            overlay_multiplier_count: 8,
            turn_penalty_total: 9.0,
        };
        let mut merged = Vec::new();
        merge_recost(&mut merged, &recost(Some(5.0), 1)).unwrap();
        merge_recost(&mut merged, &recost(Some(7.0), 2)).unwrap();

        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].distance_m, 20.0);
        assert_eq!(merged[0].cost, Some(12.0));
        assert_eq!(merged[0].blocked_edge_count, 3);
        assert_eq!(merged[0].turn_penalty_total, 18.0);
    }
}
