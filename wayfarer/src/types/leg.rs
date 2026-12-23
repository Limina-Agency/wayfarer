//! One leg between two points: its request, result, maneuvers, attribution, summaries, diagnostics and errors.

use super::*;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct LegRequest {
    pub origin: GeoPoint,
    pub destination: GeoPoint,
    pub profile: MobilityProfile,
    #[serde(default)]
    pub options: RouteOptions,
    #[serde(default)]
    pub origin_options: RouteEndpointOptions,
    #[serde(default)]
    pub destination_options: RouteEndpointOptions,
}

wayfarer_package::with_setters!(LegRequest {
    with_origin(origin: GeoPoint),
    with_destination(destination: GeoPoint),
    with_profile(profile: MobilityProfile),
    with_options(options: RouteOptions),
    with_origin_options(origin_options: RouteEndpointOptions),
    with_destination_options(destination_options: RouteEndpointOptions),
});

impl LegRequest {
    pub fn new(origin: GeoPoint, destination: GeoPoint, profile: MobilityProfile) -> Self {
        Self {
            origin,
            destination,
            profile,
            options: RouteOptions::default(),
            origin_options: RouteEndpointOptions::default(),
            destination_options: RouteEndpointOptions::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RouteStatus {
    Routed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct LegResult {
    pub status: RouteStatus,
    pub origin: CorrelatedLocation,
    pub destination: CorrelatedLocation,
    pub edge_ids: Vec<u64>,
    pub distance_m: f64,
    pub cost: f64,
    pub duration_s: f64,
    pub geometry: Vec<GeoPoint>,
    /// `geometry` as an encoded polyline at precision 6, when the request
    /// asks for `geometryFormat: "polyline6"`; `geometry` is then empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub polyline6: Option<String>,
    /// `geometry` as a GeoJSON `LineString`, when the request asks for
    /// `geometryFormat: "geojson"`; `geometry` is then empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub geojson: Option<GeoJsonLineString>,
    pub legs: Vec<RouteLeg>,
    pub maneuvers: Vec<RouteManeuver>,
    #[serde(default)]
    pub alternatives: Vec<RouteAlternative>,
    #[serde(default)]
    pub recosts: Vec<RouteRecostSummary>,
    #[serde(default)]
    pub policy_summary: RoutePolicySummary,
    #[serde(default)]
    pub cost_summary: RouteCostSummary,
    pub diagnostics: RouteDiagnostics,
    /// Where the route's legal access is qualified (`destination`,
    /// `permissive`, …), on every route (see `crate::sar`).
    #[serde(default)]
    pub qualified_access: Vec<crate::sar::RouteQualifiedAccess>,
    /// The SAR relaxations the route used; requests with SAR only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sar: Option<crate::sar::RouteSarReport>,
    /// The costed off-network access stretches the leg's totals include;
    /// requests with `offNetwork` (or a costed SAR `off_network`) only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub off_network: Option<crate::access::RouteOffNetworkSummary>,
    /// The leg's total climb and descent, on packages with elevation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elevation: Option<RouteElevation>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RouteCostDriverKind {
    ProfileTime,
    RoadType,
    Surface,
    TrackQuality,
    RoadUse,
    Overlay,
    Avoidance,
    Turns,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RouteCostDriverSummary {
    pub kind: RouteCostDriverKind,
    pub cost: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RouteCostSummary {
    pub attributed_edge_count: usize,
    pub costed_edge_count: usize,
    pub total_cost: f64,
    #[serde(default)]
    pub dominant_driver: Option<RouteCostDriverSummary>,
    pub profile_time_penalty_count: usize,
    pub max_profile_time_factor: f64,
    pub overlay_multiplier_count: usize,
    pub max_overlay_multiplier: f64,
    pub turn_penalty_total: f64,
    pub avoided_penalty_count: usize,
    pub road_use_penalty_count: usize,
    pub max_road_use_penalty: f64,
    #[serde(default)]
    pub conditional_restriction_edge_count: usize,
}

impl Default for RouteCostSummary {
    fn default() -> Self {
        Self {
            attributed_edge_count: 0,
            costed_edge_count: 0,
            total_cost: 0.0,
            dominant_driver: None,
            profile_time_penalty_count: 0,
            max_profile_time_factor: 1.0,
            overlay_multiplier_count: 0,
            max_overlay_multiplier: 1.0,
            turn_penalty_total: 0.0,
            avoided_penalty_count: 0,
            road_use_penalty_count: 0,
            max_road_use_penalty: 1.0,
            conditional_restriction_edge_count: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RoutePolicySummary {
    pub profile: MobilityProfile,
    #[serde(default)]
    pub max_visited_edge_count: Option<usize>,
    pub blocked_edge_count: usize,
    pub avoided_edge_count: usize,
    #[serde(default)]
    pub avoided_range_count: usize,
    pub warning_edge_count: usize,
    pub cost_multiplier_edge_count: usize,
    #[serde(default)]
    pub cost_multiplier_range_count: usize,
    pub avoid_tracks: f64,
    pub avoid_paths: f64,
    #[serde(default)]
    pub avoid_motorways: f64,
    pub avoid_destination_only: f64,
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
    pub prefer_known_route_refs: f64,
    pub emergency_override_strength: f64,
    #[serde(default)]
    pub speed_preference: RouteSpeedPreference,
    #[serde(default)]
    pub fixed_speed_kph: Option<f64>,
    #[serde(default)]
    pub top_speed_kph: Option<f64>,
    #[serde(default)]
    pub conditional_restriction_eval_at_ms: Option<i64>,
    pub requested_alternative_count: usize,
    pub max_shared_edge_ratio: f64,
    pub max_cost_ratio: f64,
    pub minimum_warning_difference: usize,
    #[serde(default)]
    pub dynamic_overlay_split_edge_count: usize,
    #[serde(default)]
    pub dynamic_overlay_partial_split_edge_count: usize,
    #[serde(default)]
    pub dynamic_overlay_virtual_connector_count: usize,
    /// The effective SAR surcharges; requests with SAR only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sar: Option<crate::sar::RouteSarPolicy>,
}

impl Default for RoutePolicySummary {
    #[allow(deprecated)]
    fn default() -> Self {
        Self {
            profile: MobilityProfile::Default,
            max_visited_edge_count: None,
            blocked_edge_count: 0,
            avoided_edge_count: 0,
            avoided_range_count: 0,
            warning_edge_count: 0,
            cost_multiplier_edge_count: 0,
            cost_multiplier_range_count: 0,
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
            requested_alternative_count: 0,
            max_shared_edge_ratio: default_max_shared_edge_ratio(),
            max_cost_ratio: default_max_alternative_cost_ratio(),
            minimum_warning_difference: 0,
            dynamic_overlay_split_edge_count: 0,
            dynamic_overlay_partial_split_edge_count: 0,
            dynamic_overlay_virtual_connector_count: 0,
            sar: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RouteRecostSummary {
    pub profile: MobilityProfile,
    pub accessible: bool,
    pub distance_m: f64,
    #[serde(default)]
    pub cost: Option<f64>,
    #[serde(default)]
    pub duration_s: Option<f64>,
    pub blocked_edge_count: usize,
    pub inaccessible_edge_count: usize,
    pub destination_only_penalty_count: usize,
    pub ford_penalty_count: usize,
    #[serde(default)]
    pub toll_penalty_count: usize,
    #[serde(default)]
    pub ferry_penalty_count: usize,
    #[serde(default)]
    pub gate_penalty_count: usize,
    #[serde(default)]
    pub access_restriction_penalty_count: usize,
    pub overlay_multiplier_count: usize,
    pub turn_penalty_total: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RouteAlternativeLabel {
    Alternative,
    Safer,
    WarningBearing,
    BlockedPrimaryFallback,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RouteFailure {
    pub error: RouteError,
    pub diagnostics: Box<RouteDiagnostics>,
    /// The leg that failed, for a leg's search failing inside
    /// [`crate::RoutingEngine::route`].
    pub segment_index: Option<usize>,
}

impl std::fmt::Display for RouteFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.error.fmt(f)
    }
}

impl std::error::Error for RouteFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

impl From<RouteFailure> for RouteError {
    fn from(failure: RouteFailure) -> Self {
        failure.error
    }
}

impl RouteFailure {
    pub fn new(error: RouteError, diagnostics: RouteDiagnostics) -> Self {
        Self {
            error,
            diagnostics: Box::new(diagnostics),
            segment_index: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RouteAlternative {
    pub label: RouteAlternativeLabel,
    pub edge_ids: Vec<u64>,
    pub distance_m: f64,
    pub cost: f64,
    pub duration_s: f64,
    pub shared_edge_ratio: f64,
    pub warning_edge_count: usize,
    #[serde(default)]
    pub quality_score: f64,
    #[serde(default)]
    pub quality_reasons: Vec<String>,
    pub geometry: Vec<GeoPoint>,
    /// `geometry` as an encoded polyline at precision 6, when the request
    /// asks for `geometryFormat: "polyline6"`; `geometry` is then empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub polyline6: Option<String>,
    /// `geometry` as a GeoJSON `LineString`, when the request asks for
    /// `geometryFormat: "geojson"`; `geometry` is then empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub geojson: Option<GeoJsonLineString>,
    pub legs: Vec<RouteLeg>,
    pub maneuvers: Vec<RouteManeuver>,
    pub diagnostics: RouteDiagnostics,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RouteLeg {
    pub distance_m: f64,
    pub duration_s: f64,
    pub geometry: Vec<GeoPoint>,
    /// `geometry` as an encoded polyline at precision 6, when the request
    /// asks for `geometryFormat: "polyline6"`; `geometry` is then empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub polyline6: Option<String>,
    /// `geometry` as a GeoJSON `LineString`, when the request asks for
    /// `geometryFormat: "geojson"`; `geometry` is then empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub geojson: Option<GeoJsonLineString>,
    pub edges: Vec<RouteEdgeAttribution>,
    #[serde(default)]
    pub shape_segments: Vec<RouteShapeSegment>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RouteShapeQualityFlag {
    ClippedOriginEdge,
    ClippedDestinationEdge,
    WaypointSplit,
    DuplicatedEdgeSuppressed,
    ShapeFallbackUsed,
    SameEdgeDirect,
    #[deprecated(since = "0.8.0", note = "renamed `Connector*` before 1.0")]
    SsvgPartialEdgeSplit,
    #[deprecated(since = "0.8.0", note = "renamed `Connector*` before 1.0")]
    SsvgConnector,
    /// The leg starts away from where the previous leg ended (the waypoint
    /// snapped to different places for its two legs).
    WaypointGap,
    /// A costed off-network access stretch between a requested point and
    /// the road network (`crate::access`); no edge of its own.
    OffNetworkAccess,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RouteShapeSegment {
    pub edge_id: u64,
    pub begin_shape_index: usize,
    pub end_shape_index: usize,
    pub start_fraction: f64,
    pub end_fraction: f64,
    #[serde(default)]
    pub quality_flags: Vec<RouteShapeQualityFlag>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dynamic_overlay: Option<RouteShapeDynamicOverlay>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RouteShapeDynamicOverlayKind {
    PartialEdgeFragment,
    EndpointConnector,
    RoadEntryConnector,
    RoadToRoadBypassConnector,
    CrossCountryConnector,
    /// A costed off-network access stretch (`crate::access`).
    AccessLeg,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RouteShapeDynamicOverlay {
    pub kind: RouteShapeDynamicOverlayKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connector_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connector_type: Option<RouteDynamicVirtualEdgeKind>,
    #[serde(default)]
    pub source_chunk_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub distance_meters: Option<f64>,
    /// Travel time, for access stretches (a connector's is its cost).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_seconds: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_endpoint: Option<RouteDynamicEndpointKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_point: Option<GeoPoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_edge_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_fraction: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_endpoint: Option<RouteDynamicEndpointKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_point: Option<GeoPoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_edge_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_fraction: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RouteEdgeAttribution {
    pub edge_id: u64,
    pub shared_edge_info_id: u64,
    /// The OpenStreetMap way the edge lies on, where the package records one (none where
    /// the compiler joined ways into one edge): what a map names the road by, so a route
    /// can be drawn on that road's own surface or deck rather than found by position.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub osm_way_id: Option<i64>,
    pub road_type: RoadType,
    pub name: Option<String>,
    pub ref_name: Option<String>,
    pub route_refs: Vec<String>,
    pub surface: Option<String>,
    pub tracktype: Option<String>,
    pub smoothness: Option<String>,
    #[serde(default)]
    pub maxspeed_kph: Option<f32>,
    #[serde(default)]
    pub inferred_speed_kph: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed_source: Option<RouteSpeedSource>,
    #[serde(default)]
    pub lane_count: Option<u8>,
    #[serde(default)]
    pub lanes: Option<String>,
    #[serde(default)]
    pub turn_lanes: Option<String>,
    #[serde(default)]
    pub turn_lanes_forward: Option<String>,
    #[serde(default)]
    pub turn_lanes_backward: Option<String>,
    #[serde(default)]
    pub lane_connectivity_available: bool,
    #[serde(default)]
    pub speed_source_provenance: Option<String>,
    #[serde(default)]
    pub free_flow_speed_kph: Option<f32>,
    #[serde(default)]
    pub constrained_speed_kph: Option<f32>,
    #[serde(default)]
    pub admin_country_id: Option<String>,
    #[serde(default)]
    pub admin_region_id: Option<String>,
    #[serde(default)]
    pub timezone_id: Option<String>,
    #[serde(default)]
    pub conditional_restrictions: Vec<String>,
    #[serde(default)]
    pub opposing_edge_id: Option<u64>,
    #[serde(default)]
    pub layer: Option<i16>,
    #[serde(default)]
    pub level: Option<String>,
    /// The way's OSM `incline` in percent, positive uphill in the direction
    /// of travel; absent where the way has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incline_percent: Option<i8>,
    #[serde(default)]
    pub destination: Option<String>,
    #[serde(default)]
    pub destination_ref: Option<String>,
    #[serde(default)]
    pub destination_street: Option<String>,
    #[serde(default)]
    pub junction_ref: Option<String>,
    pub is_bridge: bool,
    pub is_tunnel: bool,
    pub has_ford: bool,
    #[serde(default)]
    pub is_toll: bool,
    #[serde(default)]
    pub is_ferry: bool,
    #[serde(default)]
    pub has_gate: bool,
    #[serde(default)]
    pub is_access_restricted: bool,
    #[serde(default)]
    pub is_destination_only: bool,
    #[serde(default)]
    pub is_link: bool,
    pub is_roundabout: bool,
    #[serde(default)]
    pub roundabout_exit_count: u16,
    pub has_warning_overlay: bool,
    #[serde(default)]
    pub warning_ranges: Vec<RouteEdgeRange>,
    #[serde(default)]
    pub junction_outgoing_edge_count: usize,
    #[serde(default)]
    pub junction_incoming_edge_count: usize,
    /// Signed angles (degrees, negative to the left) from the approach to each
    /// other edge the profile may take at the junction this edge starts at
    /// (U-turns excluded); empty on a leg's first edge.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub junction_branch_angles_deg: Vec<i16>,
    /// Signed angles (degrees) from the arrival of each other edge the profile
    /// may use into that junction to this edge's departure.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub junction_joining_angles_deg: Vec<i16>,
    pub distance_m: f64,
    /// Time on this edge's traversed stretch.
    pub duration_s: f64,
    /// Time lost at the junction this edge starts at, entering it from the
    /// leg's previous edge (turning, yielding, signals); 0 on a leg's first
    /// edge. A leg's duration is its edges' `duration_s` plus their
    /// `junction_delay_s`.
    #[serde(default)]
    pub junction_delay_s: f64,
    pub traversal_direction: TraversalDirection,
    /// Left out of a service route's JSON when its `include` list does not
    /// name `costBreakdown`.
    #[serde(default)]
    #[cfg_attr(
        feature = "schema",
        schemars(skip_serializing_if = "omitted_by_include")
    )]
    pub cost_breakdown: RouteCostBreakdown,
}

/// For the schema only: the service leaves `costBreakdown` out of a route's
/// JSON by its `include` list, never the engine.
#[cfg(feature = "schema")]
fn omitted_by_include(_: &RouteCostBreakdown) -> bool {
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RouteManeuverKind {
    Start,
    Continue,
    Keep,
    Fork,
    Merge,
    Roundabout,
    Turn,
    UTurn,
    Hazard,
    /// Arrival at an intermediate waypoint of a multi-leg route.
    Waypoint,
    Destination,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RouteGuidanceQualityFlag {
    MissingRoadName,
    InferredHeading,
    ComplexJunction,
    WeakManeuverClassification,
    CombinedShortConnector,
    OverlayWarningOnClippedShape,
    #[deprecated(since = "0.8.0", note = "renamed `Connector*` before 1.0")]
    SsvgConnector,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RouteManeuver {
    pub kind: RouteManeuverKind,
    pub instruction: String,
    #[serde(default)]
    pub concise_instruction: String,
    #[serde(default)]
    pub pre_transition_instruction: Option<String>,
    #[serde(default)]
    pub post_transition_instruction: Option<String>,
    #[serde(default)]
    pub alert_instruction: Option<String>,
    #[serde(default)]
    pub cardinal_direction: Option<String>,
    #[serde(default)]
    pub bearing_deg: Option<u16>,
    #[serde(default)]
    pub road_refs: Vec<String>,
    #[serde(default)]
    pub sign_text: Option<String>,
    #[serde(default)]
    pub branch_text: Option<String>,
    #[serde(default)]
    pub lane_count: Option<u8>,
    #[serde(default)]
    pub roundabout_exit_number: Option<u16>,
    #[serde(default)]
    pub instruction_key: String,
    #[serde(default)]
    pub instruction_parameters: BTreeMap<String, String>,
    #[serde(default)]
    pub quality_flags: Vec<RouteGuidanceQualityFlag>,
    pub distance_m: f64,
    pub duration_s: f64,
    pub begin_shape_index: usize,
    pub end_shape_index: usize,
    pub road_name: Option<String>,
    pub turn_angle_deg: Option<i16>,
    /// The lanes of the road approaching the maneuver's junction, left to
    /// right, from that road's `turn:lanes` tags; empty when it has none or
    /// the maneuver is not at a junction.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lanes: Vec<RouteLane>,
    /// The leg of a multi-leg route this maneuver belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leg_index: Option<usize>,
}

/// Lane markings anchored to a directed edge of this leg.
#[derive(Debug)]
pub struct RouteLaneApproach<'a> {
    pub edge: &'a RouteEdgeAttribution,
    /// Selected OSM tag key, absent when this direction has no lane markings.
    pub source_tag: Option<&'a str>,
    /// Left to right looking in the direction of travel.
    pub lanes: &'a [RouteLane],
    /// One-based indexes with explicit arrows matching the immediate maneuver.
    /// Empty when evidence is insufficient. These are marking matches only.
    pub marked_lane_indexes: Vec<usize>,
}

impl RouteLeg {
    /// Resolves a junction maneuver from this leg. Older responses and
    /// endpoints without an approach anchor return None.
    pub fn lane_approach<'a>(
        &'a self,
        maneuver: &'a RouteManeuver,
    ) -> Option<RouteLaneApproach<'a>> {
        let id = maneuver
            .instruction_parameters
            .get("lane_approach_edge_id")?
            .parse::<u64>()
            .ok()?;
        let index = maneuver
            .instruction_parameters
            .get("lane_approach_edge_index")?
            .parse::<usize>()
            .ok()?;
        let edge = self.edges.get(index).filter(|edge| edge.edge_id == id)?;
        let lanes = maneuver.lanes.as_slice();
        let source_tag = maneuver
            .instruction_parameters
            .get("turn_lanes_source")
            .map(String::as_str);
        let marked_lane_indexes = crate::guidance::marked_lane_indexes(edge, lanes, maneuver.kind);
        Some(RouteLaneApproach {
            edge,
            source_tag,
            lanes,
            marked_lane_indexes,
        })
    }
}

/// One lane of the road approaching a maneuver's junction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RouteLane {
    /// The lane's marked directions, in tag order; `none` for an unmarked
    /// lane. Marks the engine does not know are left out.
    pub indications: Vec<RouteLaneIndication>,
    /// Whether the lane serves the maneuver.
    pub valid: bool,
}

/// A direction marked on a lane (an OSM `turn:lanes` value).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RouteLaneIndication {
    /// No marking (`none` or an empty value): usually straight on.
    None,
    Through,
    SlightLeft,
    Left,
    SharpLeft,
    SlightRight,
    Right,
    SharpRight,
    Reverse,
    MergeToLeft,
    MergeToRight,
}

impl Default for RouteManeuver {
    fn default() -> Self {
        Self {
            kind: RouteManeuverKind::Continue,
            instruction: String::new(),
            concise_instruction: String::new(),
            pre_transition_instruction: None,
            post_transition_instruction: None,
            alert_instruction: None,
            cardinal_direction: None,
            bearing_deg: None,
            road_refs: Vec::new(),
            sign_text: None,
            branch_text: None,
            lane_count: None,
            roundabout_exit_number: None,
            instruction_key: String::new(),
            instruction_parameters: BTreeMap::new(),
            quality_flags: Vec::new(),
            distance_m: 0.0,
            duration_s: 0.0,
            begin_shape_index: 0,
            end_shape_index: 0,
            road_name: None,
            turn_angle_deg: None,
            lanes: Vec::new(),
            leg_index: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RouteDiagnostics {
    pub origin_candidate_count: usize,
    pub destination_candidate_count: usize,
    pub rejected_candidate_count: usize,
    #[serde(default)]
    pub origin_rejected_candidate_count: usize,
    #[serde(default)]
    pub destination_rejected_candidate_count: usize,
    #[serde(default)]
    pub origin_best_candidate_score_basis_points: Option<u32>,
    #[serde(default)]
    pub destination_best_candidate_score_basis_points: Option<u32>,
    #[serde(default)]
    pub origin_best_outbound_reach_edge_count: Option<usize>,
    #[serde(default)]
    pub destination_best_inbound_reach_edge_count: Option<usize>,
    #[serde(default)]
    pub relaxed_correlation_retry_count: usize,
    #[serde(default)]
    pub origin_relaxed_correlation_retry_count: usize,
    #[serde(default)]
    pub destination_relaxed_correlation_retry_count: usize,
    #[serde(default)]
    pub origin_rejected_candidates: Vec<RejectedCorrelationCandidate>,
    #[serde(default)]
    pub destination_rejected_candidates: Vec<RejectedCorrelationCandidate>,
    /// The correlation distance the origin's snapping widened to (300 m,
    /// 1 km, or a SAR request's `off_network` reach) because no candidate
    /// within `max_correlation_distance_m` was connected to the network;
    /// absent when it did not widen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_expanded_correlation_distance_m: Option<u32>,
    /// [`Self::origin_expanded_correlation_distance_m`] for the destination.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination_expanded_correlation_distance_m: Option<u32>,
    pub blocked_edge_count: usize,
    pub avoided_edge_count: usize,
    #[serde(default)]
    pub inaccessible_edge_count: usize,
    #[serde(default)]
    pub destination_only_penalty_count: usize,
    #[serde(default)]
    pub destination_only_relaxed_retry_count: usize,
    #[serde(default)]
    pub ford_penalty_count: usize,
    #[serde(default)]
    pub toll_penalty_count: usize,
    #[serde(default)]
    pub ferry_penalty_count: usize,
    #[serde(default)]
    pub gate_penalty_count: usize,
    #[serde(default)]
    pub access_restriction_penalty_count: usize,
    #[serde(default)]
    pub overlay_multiplier_count: usize,
    #[serde(default)]
    #[deprecated(
        since = "0.8.0",
        note = "renamed `connector_*` before 1.0; diagnostics carry no compatibility promise"
    )]
    pub ssvg_partial_edge_fragment_used_count: usize,
    #[serde(default)]
    #[deprecated(
        since = "0.8.0",
        note = "renamed `connector_*` before 1.0; diagnostics carry no compatibility promise"
    )]
    pub ssvg_connector_used_count: usize,
    #[serde(default)]
    #[deprecated(
        since = "0.8.0",
        note = "renamed `connector_*` before 1.0; diagnostics carry no compatibility promise"
    )]
    pub ssvg_endpoint_connector_used_count: usize,
    #[serde(default)]
    #[deprecated(
        since = "0.8.0",
        note = "renamed `connector_*` before 1.0; diagnostics carry no compatibility promise"
    )]
    pub ssvg_road_entry_connector_used_count: usize,
    #[serde(default)]
    #[deprecated(
        since = "0.8.0",
        note = "renamed `connector_*` before 1.0; diagnostics carry no compatibility promise"
    )]
    pub ssvg_road_bypass_connector_used_count: usize,
    #[serde(default)]
    #[deprecated(
        since = "0.8.0",
        note = "renamed `connector_*` before 1.0; diagnostics carry no compatibility promise"
    )]
    pub ssvg_cross_country_connector_used_count: usize,
    #[serde(default)]
    #[deprecated(
        since = "0.8.0",
        note = "renamed `connector_*` before 1.0; diagnostics carry no compatibility promise"
    )]
    pub ssvg_connector_distance_meters: u64,
    #[serde(default)]
    #[deprecated(
        since = "0.8.0",
        note = "renamed `connector_*` before 1.0; diagnostics carry no compatibility promise"
    )]
    pub ssvg_connector_cost: u64,
    pub restricted_transition_count: usize,
    #[serde(default)]
    pub normal_edge_expanded_count: usize,
    #[serde(default)]
    pub alternative_attempt_count: usize,
    #[serde(default)]
    pub accepted_alternative_count: usize,
    #[serde(default)]
    pub rejected_alternative_duplicate_count: usize,
    #[serde(default)]
    pub rejected_alternative_shared_edge_count: usize,
    #[serde(default)]
    pub rejected_alternative_cost_ratio_count: usize,
    #[serde(default)]
    pub rejected_alternative_warning_difference_count: usize,
    #[serde(default)]
    pub rejected_alternative_search_failed_count: usize,
    #[serde(default)]
    pub correlation_duration_ns: u64,
    #[serde(default)]
    pub search_duration_ns: u64,
    #[serde(default)]
    pub route_leg_build_duration_ns: u64,
    #[serde(default)]
    pub total_compute_duration_ns: u64,
    pub visited_edge_count: usize,
    pub settled_node_count: usize,
    pub final_path_edge_count: usize,
    #[serde(default)]
    pub forward_visited_edge_count: usize,
    pub correlation_mode: CorrelationMode,
    /// The visited-edge budget ran out after a route was found: the route is
    /// the best found so far, not proven optimal.
    #[serde(default)]
    pub search_budget_exceeded: bool,
    /// With `search_budget_exceeded`, how much dearer than optimal the route
    /// can be, in thousandths of a cost unit (rounded up), by the lower bound
    /// the search stops on: an upper bound for unidirectional searches, with
    /// the exact stop (`WAYFARER_EXACT_STOP`), and with the default
    /// bidirectional stop (the CCH potentials are consistent).
    #[serde(default)]
    pub search_optimality_gap_millicost: Option<u64>,
}

/// Why a bicycle or truck route finds no edge on most packages: those
/// profiles have a slot only in packages compiled with their attribute group.
fn missing_slot_hint(profile: MobilityProfile) -> &'static str {
    match profile {
        MobilityProfile::Bicycle => {
            " (a package has it only when compiled with the bicycle attribute group, `--attributes bicycle`)"
        }
        MobilityProfile::Truck => {
            " (a package has it only when compiled with the truck attribute group, `--attributes truck`)"
        }
        _ => "",
    }
}

/// A route's or leg's total climb and descent, from the package's
/// elevation (the `elevation` group): each edge's climb and descent in its
/// direction of travel, prorated over the part of it travelled. Edges off
/// the terrain count as level.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RouteElevation {
    pub ascent_m: f64,
    pub descent_m: f64,
}

impl RouteElevation {
    /// The sum of `parts`, `None` when none has elevation.
    pub fn sum(parts: impl IntoIterator<Item = Option<Self>>) -> Option<Self> {
        parts.into_iter().flatten().reduce(|total, part| Self {
            ascent_m: total.ascent_m + part.ascent_m,
            descent_m: total.descent_m + part.descent_m,
        })
    }
}

#[derive(Debug, Clone, Error, PartialEq)]
pub enum RouteError {
    #[error("road graph is not ready for routing")]
    GraphNotReady,
    #[error("no routable candidate found for {endpoint}")]
    NoCandidate { endpoint: &'static str },
    #[error(
        "road graph has no edges accessible to mobility profile {profile:?}{}",
        missing_slot_hint(*profile)
    )]
    ImpossibleMobilityProfile { profile: MobilityProfile },
    #[error("origin and destination are in disconnected road graph components")]
    Disconnected,
    #[error(
        "route corridor is blocked after rejecting {blocked_edge_count} blocked edges and visiting {visited_edge_count} edges"
    )]
    BlockedCorridor {
        blocked_edge_count: usize,
        visited_edge_count: usize,
    },
    #[error("no path found after visiting {visited_edge_count} edges")]
    NoPath { visited_edge_count: usize },
    #[error(
        "route search budget exceeded after visiting {visited_edge_count} edges; max is {max_visited_edge_count}"
    )]
    SearchBudgetExceeded {
        visited_edge_count: usize,
        max_visited_edge_count: usize,
    },
    #[error("road graph is missing metadata for edge {edge_id}")]
    MissingEdgeMetadata { edge_id: u64 },
    /// `RouteOptions::cancellation` stopped the request: a token was
    /// cancelled, or (`deadline_exceeded`) its deadline passed.
    #[error("{}", if *.deadline_exceeded { "request deadline exceeded" } else { "request cancelled" })]
    Cancelled { deadline_exceeded: bool },
    /// The request asks for a SAR relaxation that needs package data this
    /// package does not have (see `RoutingPackage::sar_capability`).
    #[error("SAR relaxation {relaxation} is unavailable: the routing package has no SAR data")]
    SarUnavailable {
        relaxation: crate::sar::SarRelaxationKind,
    },
    /// The request's options are invalid (e.g. a SAR surcharge below the
    /// package minimum).
    #[error("invalid route request: {reason}")]
    InvalidRequest { reason: &'static str },
    /// No sample of a trace matched a road (`RoutingEngine::map_match`).
    #[error("no trace sample matched a road")]
    NoMatch,
    /// The request exceeds a bound in [`crate::limits`].
    #[error("route request exceeds its bounds: {what}")]
    RequestTooLarge { what: &'static str },
}

impl RouteError {
    /// The error's stable code, the one table every surface uses: the C
    /// library's and the command line's `code`, and the start of a matrix
    /// cell's `failureReason`.
    ///
    /// | Code | Error |
    /// |---|---|
    /// | `graph_not_ready` | [`Self::GraphNotReady`] |
    /// | `no_candidate` | [`Self::NoCandidate`] |
    /// | `impossible_mobility_profile` | [`Self::ImpossibleMobilityProfile`] |
    /// | `disconnected` | [`Self::Disconnected`] |
    /// | `blocked_corridor` | [`Self::BlockedCorridor`] |
    /// | `no_path` | [`Self::NoPath`] |
    /// | `search_budget_exceeded` | [`Self::SearchBudgetExceeded`] |
    /// | `missing_edge_metadata` | [`Self::MissingEdgeMetadata`] |
    /// | `cancelled` | [`Self::Cancelled`] by a token |
    /// | `deadline_exceeded` | [`Self::Cancelled`] by its deadline |
    /// | `sar_unavailable` | [`Self::SarUnavailable`] |
    /// | `invalid_request` | [`Self::InvalidRequest`] |
    /// | `request_too_large` | [`Self::RequestTooLarge`] |
    /// | `no_match` | [`Self::NoMatch`] |
    ///
    /// Codes are never renamed or reused within 1.x; new errors bring new
    /// codes, so hosts treat a code they do not know as a failure.
    pub fn code(&self) -> &'static str {
        match self {
            Self::GraphNotReady => "graph_not_ready",
            Self::NoCandidate { .. } => "no_candidate",
            Self::ImpossibleMobilityProfile { .. } => "impossible_mobility_profile",
            Self::Disconnected => "disconnected",
            Self::BlockedCorridor { .. } => "blocked_corridor",
            Self::NoPath { .. } => "no_path",
            Self::SearchBudgetExceeded { .. } => "search_budget_exceeded",
            Self::MissingEdgeMetadata { .. } => "missing_edge_metadata",
            Self::Cancelled {
                deadline_exceeded: false,
            } => "cancelled",
            Self::Cancelled {
                deadline_exceeded: true,
            } => "deadline_exceeded",
            Self::SarUnavailable { .. } => "sar_unavailable",
            Self::InvalidRequest { .. } => "invalid_request",
            Self::RequestTooLarge { .. } => "request_too_large",
            Self::NoMatch => "no_match",
        }
    }

    pub fn is_no_candidate(&self) -> bool {
        matches!(self, Self::NoCandidate { .. })
    }

    pub fn is_impossible_mobility_profile(&self) -> bool {
        matches!(self, Self::ImpossibleMobilityProfile { .. })
    }

    pub fn is_no_path(&self) -> bool {
        matches!(self, Self::NoPath { .. })
    }

    pub fn is_blocked_corridor(&self) -> bool {
        matches!(self, Self::BlockedCorridor { .. })
    }

    pub fn is_disconnected(&self) -> bool {
        matches!(self, Self::Disconnected)
    }

    pub fn is_search_budget_exceeded(&self) -> bool {
        matches!(self, Self::SearchBudgetExceeded { .. })
    }

    pub fn is_cancelled(&self) -> bool {
        matches!(self, Self::Cancelled { .. })
    }

    pub fn is_sar_unavailable(&self) -> bool {
        matches!(self, Self::SarUnavailable { .. })
    }

    pub fn is_invalid_request(&self) -> bool {
        matches!(
            self,
            Self::InvalidRequest { .. } | Self::RequestTooLarge { .. }
        )
    }
}
