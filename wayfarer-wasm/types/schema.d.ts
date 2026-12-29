// The request and result types of the module's calls, generated from the
// JSON Schemas in schema/ by types/generate.py. Do not edit.

/**
 * How a route result carries its geometry.
 */
export type GeometryFormat = "points" | "polyline6" | "geojson";
/**
 * An optional part of a route result, named in a request's `include`.
 */
export type RouteResultPart = "segments" | "legs" | "edgeAttributions" | "costBreakdown" | "shapeSegments" | "recosts";
export type RouteDynamicVirtualEdgeKind = "endpoint" | "road_entry" | "road_to_road_bypass" | "cross_country";
export type RouteDynamicEndpointKind = "origin" | "destination";
/**
 * How a leg is travelled.
 */
export type RouteLegMode = "routed" | "direct" | "auto";
export type CorrelationRoadClassPreference =
  "motorway" | "primary" | "secondary" | "tertiary" | "residential" | "track" | "path" | "other";
export type PreferredRoadSide = "left" | "right" | "either";
/**
 * The kind of bicycle, which sets the default cruising speed and how much
 * rough surfaces slow it.
 */
export type BicycleType = "road" | "hybrid" | "city" | "mountain";
export type RouteSpeedPreference =
  "posted_or_inferred" | "posted" | "inferred" | "free_flow" | "constrained" | "road_type_default";
/**
 * An ADR tunnel restriction code of a dangerous load: the tunnel
 * categories it may not pass are its own and every stricter one (a code-C
 * load is denied in tunnels of categories C, D and E).
 */
export type AdrTunnelCode = "B" | "C" | "D" | "E";
/**
 * The dangerous goods a truck carries, as [`Hazmat`] bits: any load at all
 * ([`Hazmat::ALL`], denied by `hazmat=no`), and the classes a way may deny
 * separately.
 */
export type HazmatClass = ("explosive" | "flammable" | "gas") | "general" | "water";
/**
 * How R4 treats barriers that block motor vehicles (bollards, blocks).
 */
export type SarMotorBlocking = "impassable" | "foot_only";
/**
 * Whether R5 admits paths of unknown width.
 */
export type SarUnknownWidth = "deny" | "allow";
/**
 * The shape of an overlay's geometry.
 */
export type RouteOverlayGeometryKind = "point" | "line" | "polygon";
/**
 * What an item does.
 */
export type RouteOverlaySetItemKind = "block" | "slow" | "warn" | "discount" | "open";
export type MobilityProfile =
  "default" | "wheeled" | "tracked" | "emergency" | "on_foot" | "legged" | "bicycle" | "truck";
/**
 * What an overlay does to the edges it covers.
 * Inside one request: a block wins over a discount and a slow-go; an
 * `open` wins over legal closure and over a block whose `valid_from_ms` is
 * earlier than its own (an absent one is earliest); overlapping discounts
 * multiply, slow-go factors take the largest, and of several speed
 * overrides on one edge the slowest stands.
 */
export type RouteOverlayPolicy = "no_go" | "slow_go" | "warning" | "discount" | "open";
/**
 * Which way along its OSM way an edge must run (see
 * [`TrafficSpeedRule::direction`]).
 */
export type TrafficDirection = "both" | "forward" | "backward";
export type RoadType = "motorway" | "primary" | "secondary" | "tertiary" | "residential" | "track" | "path" | "other";
/**
 * Which way a nearest-targets request measures travel.
 */
export type NearestDirection = "from_source" | "to_source";
/**
 * Where an optimised trip ends.
 */
export type TripEnd = "last" | "any" | "return_to_start";
/**
 * What an optimised trip minimises, summed over its legs. Each leg is the
 * cheapest path by route cost whatever the metric, as a matrix cell is.
 */
export type TripMetric = "cost" | "time_seconds" | "distance_m";
/**
 * Where an optimised trip starts.
 */
export type TripStart = "first" | "any";
export type RouteIsochroneMetric = ("cost" | "time_seconds") | "distance_m";
/**
 * Which way an isochrone measures travel.
 */
export type RouteIsochroneDirection = "forward" | "reverse";
/**
 * How an isochrone expansion orders the paths it extends.
 */
export type RouteIsochroneOrder = "cost" | "time";
export type RouteAlternatives =
  | ("not_requested" | "unavailable_for_multi_leg" | "unavailable_for_direct_leg")
  | {
      computed: RouteAlternative[];
    };
export type CorrelationMode = "indexed";
export type CorrelationRejectReason =
  | "inaccessible_profile"
  | "snap_unavailable"
  | "beyond_max_distance"
  | "heading_outside_tolerance"
  | "below_min_component_size"
  | "below_min_reach"
  | "layer_mismatch"
  | "level_mismatch"
  | "access_crosses_barrier";
/**
 * The type member of a GeoJSON geometry; always `LineString` here.
 */
export type GeoJsonLineStringType = "LineString";
export type RouteAlternativeLabel = "alternative" | "safer" | "warning_bearing" | "blocked_primary_fallback";
export type RouteSpeedSource =
  "posted" | "inferred" | "free_flow" | "constrained" | "conditional" | "fixed" | "default";
export type TraversalDirection = "forward" | "backward";
export type RouteShapeDynamicOverlayKind =
  | (
      | "partial_edge_fragment"
      | "endpoint_connector"
      | "road_entry_connector"
      | "road_to_road_bypass_connector"
      | "cross_country_connector"
    )
  | "access_leg";
export type RouteShapeQualityFlag =
  | (
      | "clipped_origin_edge"
      | "clipped_destination_edge"
      | "waypoint_split"
      | "duplicated_edge_suppressed"
      | "shape_fallback_used"
      | "same_edge_direct"
    )
  | "ssvg_partial_edge_split"
  | "ssvg_connector"
  | "waypoint_gap"
  | "off_network_access";
export type RouteManeuverKind =
  | ("start" | "continue" | "keep" | "fork" | "merge" | "roundabout" | "turn" | "u_turn" | "hazard" | "destination")
  | "waypoint";
/**
 * A direction marked on a lane (an OSM `turn:lanes` value).
 */
export type RouteLaneIndication =
  | (
      | "through"
      | "slight_left"
      | "left"
      | "sharp_left"
      | "slight_right"
      | "right"
      | "sharp_right"
      | "reverse"
      | "merge_to_left"
      | "merge_to_right"
    )
  | "none";
export type RouteGuidanceQualityFlag =
  | (
      | "missing_road_name"
      | "inferred_heading"
      | "complex_junction"
      | "weak_maneuver_classification"
      | "combined_short_connector"
      | "overlay_warning_on_clipped_shape"
    )
  | "ssvg_connector";
export type RouteCostDriverKind =
  "profile_time" | "road_type" | "surface" | "track_quality" | "road_use" | "overlay" | "avoidance" | "turns";
export type RouteExplanationKind =
  | ("dynamic_overlay" | "mobility_policy" | "speed_policy" | "conditional_restrictions" | "access_constraints")
  | {
      dominant_cost_driver: RouteCostDriverKind;
    };
export type RouteExplanationSeverity = "info" | "cost" | "warning";
/**
 * Why an automatic leg is travelled the way it is.
 */
export type RouteLegChoiceReason =
  "cheaper" | "no_route" | "direct_too_long" | "direct_crosses_barrier" | "direct_crosses_no_go" | "direct_not_priced";
export type CorrelationSide = "left" | "right" | "on_edge" | "unknown";
/**
 * One SAR relaxation, by its request name.
 */
export type SarRelaxationKind =
  "legal_access" | "wrong_way" | "turn_restrictions" | "barriers" | "vehicle_on_paths" | "conditional" | "off_network";
/**
 * The qualifier of a legal right that is not plain `yes`.
 */
export type RouteAccessQualifier =
  "destination" | "permissive" | "permit" | "delivery" | "private" | "customers" | "unrecorded";
export type RouteSegment =
  | {
      routed: LegResult;
    }
  | {
      direct: DirectRouteLeg;
    };
export type RouteStatus = "routed";
/**
 * Stable identity used by the host to refer to a route source.
 *
 * It is intentionally unrelated to package ids. An application embedding the
 * engine can use any stable namespace it owns.
 */
export type RoutingSourceId = string;
/**
 * What a [`Warning`] is about.
 */
export type WarningCode = "unknown_key" | "alias" | "deprecated";
export type RouteMatrixCellStatus = "reachable" | "unreachable" | "no_candidate" | "failed";
/**
 * The type member of a GeoJSON polygon geometry; always `MultiPolygon` here.
 */
export type GeoJsonMultiPolygonType = "MultiPolygon";

/**
 * A route request to a routing source: the engine's request (its fields at
 * the top level of the JSON) plus overlay sets and mobility input.
 */
export interface RouteWorkflowRequest {
  /**
   * The wire version the request is written for; any other value fails with `unsupported_api_version`.
   */
  apiVersion?: 1;
  /**
   * When the trip departs (UTC ms): the time overlay windows and
   * conditional restrictions (`no @ (Mo-Fr 07:00-09:00)`, read in the
   * package's local time) are evaluated at, unless the costing options
   * set `conditional_restriction_eval_at_ms`. Absent both, no conditional
   * restriction applies and an overlay with a time window is refused:
   * the engine doesn't read the clock, so pass the current time for
   * "now".
   */
  departureAtMs?: number | null;
  /**
   * How the result carries its geometry: as `points` (the default), or
   * encoded as `polyline6` or `geojson` wherever the result has one
   * (the route, each segment, leg, alternative and direct leg), with
   * `geometry` left empty there.
   */
  geometryFormat?: GeometryFormat;
  /**
   * The optional parts of the result to keep ([`RouteResultPart`]);
   * absent, all of them. `[]` keeps the core alone.
   */
  include?: RouteResultPart[] | null;
  /**
   * When each leg leaves (UTC ms), one per pair of consecutive
   * locations: overlay windows, conditional restrictions and traffic
   * speeds are then evaluated for each leg at its own departure instead
   * of once for the request. A leg leaves at its time, or when the
   * previous leg arrives if that is later; `None` (JSON `null`) leaves on
   * arrival, and for the first leg at `departure_at_ms`. The first leg
   * needs one of the two, and `conditional_restriction_eval_at_ms` can't
   * be set too. The result has each leg's times (`leg_times`). Empty:
   * every leg is evaluated at `departure_at_ms`.
   */
  legDeparturesAtMs?: (number | null)[];
  /**
   * Dynamic overlays (split edges, connectors) for one routed leg only,
   * keyed by leg index, so a leg's connectors are not exposed to the
   * others' endpoints.
   */
  legDynamicOverlays?: {
    [k: string]: RouteDynamicOverlay;
  };
  /**
   * How each leg is travelled, one per pair of consecutive locations;
   * empty: every leg is routed.
   */
  legs?: RouteLegMode[];
  /**
   * The origin, any waypoints in order, and the destination (2 to
   * [`MAX_ROUTE_LOCATIONS`]).
   */
  locations: RouteLocation[];
  mobility?: RouteWorkflowMobilityInput | null;
  options?: RouteOptions;
  overlayProvenance?: RouteWorkflowOverlayProvenance;
  /**
   * Overlay sets (`crate::overlay_set`) whose live items join the
   * request's overlays, bound edges where a set is bound to this package,
   * re-projected geometry otherwise. Sets with one `setId` are merged
   * first.
   */
  overlaySets?: RouteOverlaySet[];
  /**
   * Closures and other overlays, as geometry or package edges.
   */
  overlays?: RouteOverlay[];
  profile: MobilityProfile;
  /**
   * Traffic speeds (see [`crate::traffic`]): rules that set edge speeds by
   * road class, area, edge or OSM way, in weekly time bands of the
   * package's local time, evaluated once at the request's evaluation time
   * (`departure_at_ms`), or at each leg's with `leg_departures_at_ms`.
   * Absent: the profile's own speeds.
   */
  trafficSpeeds?: TrafficSpeeds | null;
}
/**
 * This interface was referenced by `undefined`'s JSON-Schema definition
 * via the `patternProperty` "^\d+$".
 *
 * This interface was referenced by `undefined`'s JSON-Schema definition
 * via the `patternProperty` "^\d+$".
 */
export interface RouteDynamicOverlay {
  diagnostics?: RouteDynamicOverlayDiagnostics;
  splitEdgeRanges?: RouteDynamicSplitEdgeRange[];
  virtualEdges?: RouteDynamicVirtualEdge[];
}
export interface RouteDynamicOverlayDiagnostics {
  crossCountryConnectorCount?: number;
  endpointConnectorCount: number;
  fullBlockedEdgeCount: number;
  partialSplitEdgeCount: number;
  rejectedConnectorCount?: number;
  roadBypassConnectorCount: number;
  splitEdgeCount: number;
  virtualConnectorCount: number;
}
export interface RouteDynamicSplitEdgeRange {
  blockedRanges?: RouteEdgeRange[];
  edgeId: number;
  usableRanges?: RouteEdgeRange[];
}
export interface RouteEdgeRange {
  edgeId: number;
  endFraction: number;
  startFraction: number;
}
export interface RouteDynamicVirtualEdge {
  connectorId: string;
  connectorType: RouteDynamicVirtualEdgeKind;
  cost: number;
  distanceM: number;
  edgeId: number;
  geometry?: GeoPoint[];
  provenance?: string;
  sourceChunkIds?: string[];
  sourceEdgeId?: number | null;
  sourceEndpoint?: RouteDynamicEndpointKind | null;
  sourceFraction?: number | null;
  sourcePoint?: GeoPoint | null;
  targetEdgeId?: number | null;
  targetEndpoint?: RouteDynamicEndpointKind | null;
  targetFraction?: number | null;
  targetPoint?: GeoPoint | null;
}
export interface GeoPoint {
  lat: number;
  lng: number;
}
export interface RouteLocation {
  options?: RouteEndpointOptions;
  point: GeoPoint;
}
export interface RouteEndpointOptions {
  avoidPrivateAccess?: boolean;
  avoidServiceRoads?: boolean;
  avoidedRoadClasses?: CorrelationRoadClassPreference[];
  headingDeg?: number | null;
  headingToleranceDeg?: number | null;
  minComponentSize?: number | null;
  minInboundReachEdgeCount?: number | null;
  minOutboundReachEdgeCount?: number | null;
  preferAnyRouteRef?: boolean;
  preferredLayer?: number | null;
  preferredLevel?: string | null;
  preferredRoadClasses?: CorrelationRoadClassPreference[];
  preferredRouteRefs?: string[];
  preferredSide?: PreferredRoadSide & string;
  requireLayerMatch?: boolean;
  requireLevelMatch?: boolean;
}
/**
 * Portable, precompiled mobility influence.
 *
 * Loading patches and sampling an elevation source are deliberately outside
 * the route kernel. The hybrid-routing compiler turns those artifacts into
 * these edge/range adjustments and an optional dynamic overlay; therefore DEM
 * slope still changes route costs without giving this service package paths,
 * raster formats, or renderer imagery.
 */
export interface RouteWorkflowMobilityInput {
  blockedEdgeIds?: number[];
  blockedEdgeRanges?: RouteEdgeRange[];
  dynamicOverlay?: RouteDynamicOverlay | null;
  edgeCostMultiplierRanges?: RouteEdgeCostMultiplierRange[];
  edgeCostMultipliers?: {
    /**
     * This interface was referenced by `undefined`'s JSON-Schema definition
     * via the `patternProperty` "^\d+$".
     */
    [k: string]: number;
  };
  /**
   * Connector overlays keyed by their stable workflow leg index. These are
   * merged only for the corresponding routed leg, preventing endpoint nodes
   * from exposing another leg's origin/destination connectors.
   */
  legDynamicOverlays?: {
    [k: string]: RouteDynamicOverlay;
  };
  provenance?: RouteWorkflowMobilityProvenance;
  warningEdgeIds?: number[];
  warningEdgeRanges?: RouteEdgeRange[];
}
export interface RouteEdgeCostMultiplierRange {
  edgeId: number;
  endFraction: number;
  multiplier: number;
  startFraction: number;
}
export interface RouteWorkflowMobilityProvenance {
  connectorCount?: number;
  connectorIds?: string[];
  connectorSourceChunkIds?: string[];
  crossCountryConnectorCount?: number;
  crossCountryNoCoverage?: boolean;
  /**
   * Identifies the elevation/cost model already folded into range costs.
   */
  elevationModelVersion?: string | null;
  endpointConnectorCount?: number;
  impactTierCounts?: {
    [k: string]: number;
  };
  modelVersions?: string[];
  partialEdgeSplitCount?: number;
  patchIds?: string[];
  policyVersion?: string | null;
  roadBypassConnectorCount?: number;
  slopeApplied?: boolean;
  sourceIds?: string[];
}
export interface RouteOptions {
  alternatives?: RouteAlternativePolicy;
  avoidedEdgeIds?: number[];
  avoidedEdgeRanges?: RouteEdgeAvoidanceRange[];
  blockedEdgeIds?: number[];
  blockedEdgeRanges?: RouteEdgeRange[];
  /**
   * Correlation candidates kept per endpoint (at most 16).
   */
  candidateLimit?: number;
  costing?: RouteCostingOptions;
  dynamicOverlay?: RouteDynamicOverlay | null;
  edgeCostMultiplierRanges?: RouteEdgeCostMultiplierRange[];
  edgeCostMultipliers?: {
    /**
     * This interface was referenced by `undefined`'s JSON-Schema definition
     * via the `patternProperty` "^\d+$".
     */
    [k: string]: number;
  };
  /**
   * Speed overrides on stretches of edges: the stretch takes its length
   * at the given speed, the rest of the edge its own time.
   */
  edgeSpeedOverrideRanges?: RouteEdgeSpeedOverrideRange[];
  /**
   * Speed overrides (km/h) on whole edges: the edge's travel time becomes
   * its length at that speed, and its cost follows (cost is time times
   * the edge's factors). Faster than the profile's own speed is a
   * discount; it is costed exactly, with bounds scaled by the least
   * cost ratio.
   */
  edgeSpeedOverrides?: {
    /**
     * This interface was referenced by `undefined`'s JSON-Schema definition
     * via the `patternProperty` "^\d+$".
     */
    [k: string]: number;
  };
  /**
   * The language of the maneuvers' text, as a language tag (`"pl"`,
   * `"pl-PL"`, `"de"`): the language of its primary subtag, when the
   * engine has it ([`crate::guidance_languages`]); English otherwise and
   * when absent. Only the text changes: instruction keys and parameters
   * are the same in every language.
   */
  language?: string | null;
  maxCorrelationDistanceM?: number;
  /**
   * Budget for one search: the most out-edges it may examine before it
   * stops with `SearchBudgetExceeded`. A route is one search. A matrix
   * applies it to each search separately, never to the request as a
   * whole: to each cell when cells are searched pairwise (on a package
   * with CCH potentials, up to 64 searchable targets on foot and any
   * number with a vehicle; without them, up to 12 on foot and 50 with a
   * vehicle), and to each source row's shared expansion above that
   * cut-off. Cells a stopped search had not reached fail with
   * `search_budget_exceeded`; targets a stopped row had already reached
   * keep their best path so far. Isochrones ignore it and use
   * `RouteIsochroneRequest::max_expansion_edge_count`.
   */
  maxVisitedEdgeCount?: number | null;
  /**
   * Costed off-network access legs (`crate::access`): every location's
   * candidates within the access radius are priced by a straight stretch
   * from the point, which results include. Off when absent.
   */
  offNetwork?: RouteOffNetworkOptions | null;
  /**
   * Edges the request opens for its profile (an overlay `open`): costed
   * like an accessible edge of the profile even where legal access, a
   * destination-only rule or a conditional closure closes it. A block
   * still wins. Endpoints do not snap onto edges the profile cannot use.
   */
  openedEdgeIds?: number[];
  /**
   * Search-and-rescue relaxations (`crate::sar`); off when absent.
   */
  sar?: RouteSarOptions | null;
  /**
   * The local time of the request, as its offset east of UTC in seconds
   * (7200 for UTC+2, at most a day either way): conditional restrictions
   * and traffic speeds' time bands are read in it instead of the
   * package's time zone. A package has one time zone, so a request in
   * the other zone of an extract that spans two sets its offset here. It
   * holds for the whole request, daylight saving included. Without a
   * time to evaluate at it changes nothing.
   */
  utcOffsetS?: number | null;
  warningEdgeIds?: number[];
  warningEdgeRanges?: RouteEdgeRange[];
}
export interface RouteAlternativePolicy {
  maxCostRatio?: number;
  maxSharedEdgeRatio?: number;
  minimumWarningDifference?: number;
  requestedAlternativeCount?: number;
}
export interface RouteEdgeAvoidanceRange {
  edgeId: number;
  endFraction: number;
  startFraction: number;
}
export interface RouteCostingOptions {
  allowFord?: boolean;
  avoidAccessRestricted?: number;
  avoidDestinationOnly?: number;
  avoidFerries?: number;
  avoidGates?: number;
  avoidMotorways?: number;
  avoidPaths?: number;
  avoidTolls?: number;
  avoidTracks?: number;
  /**
   * The bicycle profile's options (other profiles ignore them).
   */
  bicycle?: BicycleOptions;
  /**
   * When `*:conditional` tags are evaluated (UTC ms); `None`: never, so
   * none applies. The engine sets it from the request's
   * `departure_at_ms` when it is absent.
   */
  conditionalRestrictionEvalAtMs?: number | null;
  emergencyOverrideStrength?: number;
  fixedSpeedKph?: number | null;
  preferKnownRouteRefs?: number;
  preferPaved?: number;
  speedPreference?: RouteSpeedPreference & string;
  topSpeedKph?: number | null;
  /**
   * The truck profile's dimensions, weights and load (other profiles
   * ignore them).
   */
  truck?: TruckOptions;
}
/**
 * The bicycle profile's request options.
 */
export interface BicycleOptions {
  bicycleType?: BicycleType & string;
  /**
   * Cruising speed on smooth asphalt, km/h (`None`: the bicycle type's).
   */
  cyclingSpeedKph?: number | null;
  /**
   * The steepest climb allowed over any 100 m, in per cent: steeper edges
   * are closed. Needs a package with elevation.
   */
  maxGradePct?: number | null;
  /**
   * Willingness to climb, 0 to 1 (as Valhalla's `use_hills`): below 1 a
   * climb costs more than its time (`crate::bicycle_hill_factor`), so 0
   * takes long flat detours and 1 minds hills only for the time they
   * take. Default 0.5. Read only on packages with elevation; any other
   * value needs one.
   */
  useHills?: number;
  /**
   * Willingness to ride with cars, 0 to 1 (as Valhalla's `use_roads`):
   * 0 keeps to cycleways and quiet streets at almost any detour, 1 takes
   * main roads as readily as anything else. Default 0.5.
   */
  useRoads?: number;
}
/**
 * The truck profile's request options: the vehicle's dimensions, weights
 * and load. The defaults are a 40 t articulated lorry.
 */
export interface TruckOptions {
  /**
   * The load's ADR tunnel restriction code, if it has one.
   */
  adrTunnelCode?: AdrTunnelCode | null;
  /**
   * Heaviest axle load in tonnes (default 11.5).
   */
  axleLoadT?: number;
  /**
   * The dangerous goods carried, as [`Hazmat`] bits (bit 0, any load,
   * whenever some class is carried). Built from a list of
   * [`HazmatClass`] names.
   */
  hazmat?: HazmatClass[];
  /**
   * Height in metres (default 4.0).
   */
  heightM?: number;
  /**
   * Length in metres (default 16.5).
   */
  lengthM?: number;
  /**
   * The steepest grade allowed over any 100 m, up or down, in per cent:
   * steeper edges are closed. Needs a package with elevation.
   */
  maxGradePct?: number | null;
  /**
   * Engine power in kW (default 280), which with the weight sets the
   * speed it holds on climbs (on packages with elevation).
   */
  powerKw?: number;
  /**
   * Gross weight in tonnes (default 40).
   */
  weightT?: number;
  /**
   * Width in metres (default 2.55).
   */
  widthM?: number;
}
/**
 * A speed override (km/h) on a stretch of an edge
 * (`RouteOptions::edge_speed_override_ranges`).
 */
export interface RouteEdgeSpeedOverrideRange {
  edgeId: number;
  endFraction: number;
  speedKph: number;
  startFraction: number;
}
/**
 * Costed off-network access legs on a request (`RouteOptions::off_network`).
 * Every field is optional: `"offNetwork": {}` turns access legs on with the
 * profile's defaults.
 */
export interface RouteOffNetworkOptions {
  /**
   * Cost per second of access time, at least 1 and at most
   * [`ACCESS_MAX_COST_FACTOR`]: above 1, roads stay preferred over open
   * ground at the same pace. Defaults to 2 for walkers and 1.5 for
   * vehicles.
   */
  costFactor?: number | null;
  /**
   * Directed candidate edges per point, 1 to [`ACCESS_MAX_CANDIDATES`]
   * (default [`ACCESS_DEFAULT_CANDIDATES`], or
   * [`ACCESS_PRICED_DEFAULT_CANDIDATES`] with a pricer). It replaces
   * `candidateLimit`.
   */
  maxCandidates?: number | null;
  /**
   * How far from a point to look for the road network, metres: finite,
   * above 0 and at most [`ACCESS_MAX_RADIUS_M`]. Defaults to
   * [`ACCESS_DEFAULT_RADIUS_WALKING_M`] for walkers and
   * [`ACCESS_DEFAULT_RADIUS_VEHICLE_M`] for vehicles. It replaces
   * `maxCorrelationDistanceM` and its widening.
   */
  maxRadiusM?: number | null;
  /**
   * Pace across open ground, m/s: above 0 and at most
   * [`ACCESS_MAX_PACE_MPS`]. Defaults to the profile's off-road pace (the
   * pace of direct legs).
   */
  paceMps?: number | null;
}
/**
 * The SAR option of a request (`RouteOptions::sar`). An absent relaxation
 * is not relaxed. JSON names are snake_case with camelCase aliases.
 */
export interface RouteSarOptions {
  relaxations?: RouteSarRelaxations;
}
/**
 * The relaxations of a SAR request, each absent unless named.
 */
export interface RouteSarRelaxations {
  barriers?: SarBarriers | null;
  conditional?: SarConditional | null;
  legalAccess?: SarLegalAccess | null;
  offNetwork?: SarOffNetwork | null;
  turnRestrictions?: SarTurnRestrictions | null;
  vehicleOnPaths?: SarVehicleOnPaths | null;
  wrongWay?: SarWrongWay | null;
}
/**
 * R4.
 */
export interface SarBarriers {
  gateS?: number;
  lockedGateS?: number;
  motorBlocking?: SarMotorBlocking & string;
}
/**
 * R6: `ignore` (default true when the relaxation is named).
 */
export interface SarConditional {
  ignore?: boolean;
}
/**
 * R1. `military` is relaxed only when listed; `private` or `customers`
 * lift the destination-only confinement of the whole request (see
 * `lifts_destination_only`).
 */
export interface SarLegalAccess {
  factor?: number;
  values?: string[];
}
/**
 * R7.
 */
export interface SarOffNetwork {
  /**
   * X6: cost the leg (`crate::access`, at the profile's off-road pace and
   * a cost factor of 1). The join is then chosen by total time among the
   * candidates within `max_leg_m`, and the route's cost, duration,
   * distance, geometry and maneuvers include the leg; the report's
   * `added_cost_s` is both the cost and the duration they add. Off by
   * default: the leg is reported and left out of the totals.
   */
  costed?: boolean;
  maxLegM?: number;
}
/**
 * R3: each violated simple or complex restriction costs `penalty_s`.
 */
export interface SarTurnRestrictions {
  penaltyS?: number;
}
/**
 * R5.
 */
export interface SarVehicleOnPaths {
  classes?: string[];
  factor?: number;
  minWidthM?: number;
  unknownWidth?: SarUnknownWidth & string;
}
/**
 * R2.
 */
export interface SarWrongWay {
  entryS?: number;
  factor?: number;
}
export interface RouteWorkflowOverlayProvenance {
  policyVersion?: string | null;
  sourceIds?: string[];
}
export interface RouteOverlaySet {
  author?: string | null;
  contentHash?: string | null;
  createdAtMs?: number | null;
  format: string;
  formatVersion: number;
  items?: RouteOverlaySetItem[];
  /**
   * The package the items' `edges` are bound to.
   */
  package?: RouteOverlaySetPackage | null;
  setId: string;
  version: number;
}
export interface RouteOverlaySetItem {
  /**
   * Who wrote the item; a merge fills it from the item's set.
   */
  author?: string | null;
  costMultiplier?: number | null;
  deleted?: boolean;
  /**
   * Edge ids of the bound package (`RouteOverlaySet::package`).
   */
  edges?: RouteOverlaySetEdge[];
  geometry?: RouteOverlaySetGeometry | null;
  itemId: string;
  /**
   * Absent only on a tombstone.
   */
  kind?: RouteOverlaySetItemKind | null;
  note?: string | null;
  /**
   * The profiles the item applies to; empty: every profile.
   */
  profiles?: MobilityProfile[];
  provenance?: string | null;
  speedKph?: number | null;
  validFromMs?: number | null;
  validToMs?: number | null;
  version: number;
}
export interface RouteOverlaySetEdge {
  edgeId: number;
  endFraction?: number;
  startFraction?: number;
}
export interface RouteOverlaySetGeometry {
  kind: RouteOverlayGeometryKind;
  /**
   * `[lat, lng]` pairs.
   */
  points: [number, number][];
  projectionDistanceM?: number;
}
export interface RouteOverlaySetPackage {
  datasetHash: string;
  formatVersion?: number | null;
  graphId?: string | null;
}
export interface RouteOverlay {
  costMultiplier?: number | null;
  /**
   * Explicit edges (an overlay set bound to this package): used instead
   * of projecting `points`, which may then be empty.
   */
  edges?: RouteEdgeRange[];
  geometryKind: RouteOverlayGeometryKind;
  points: GeoPoint[];
  policy: RouteOverlayPolicy;
  /**
   * The profiles the overlay applies to; empty: every profile.
   */
  profiles?: MobilityProfile[];
  projectionDistanceM: number;
  source?: RouteOverlaySource | null;
  /**
   * `discount` and `open`: the speed (km/h) on the covered edges.
   */
  speedKph?: number | null;
  /**
   * The overlay is active from this time (UTC ms) on; absent: always.
   */
  validFromMs?: number | null;
  /**
   * The overlay is active before this time (UTC ms); absent: always.
   */
  validToMs?: number | null;
}
/**
 * Where an overlay came from, when it came from an overlay set.
 */
export interface RouteOverlaySource {
  author?: string | null;
  itemId: string;
  itemVersion: number;
  setId: string;
  setVersion: number;
}
/**
 * A traffic speeds document (see the [module docs](self)).
 */
export interface TrafficSpeeds {
  /**
   * The dataset hash of the package the rules' `edgeIds` name: on another
   * package they are not applied. Absent: edge ids apply on any package.
   */
  datasetHash?: string | null;
  /**
   * [`TRAFFIC_SPEEDS_FORMAT`] when present.
   */
  format?: string | null;
  /**
   * [`TRAFFIC_SPEEDS_FORMAT_VERSION`] when present.
   */
  formatVersion?: number | null;
  /**
   * A label for reports.
   */
  name?: string | null;
  rules: TrafficSpeedRule[];
}
/**
 * One rule: which edges, what speed, and when.
 */
export interface TrafficSpeedRule {
  /**
   * Only edges running this way along their OSM way's drawing direction.
   */
  direction?: TrafficDirection;
  /**
   * These package edges (see [`TrafficSpeeds::dataset_hash`]).
   */
  edgeIds?: number[];
  /**
   * The speed as a factor of the speed the request's profile would
   * otherwise drive on each edge (0.5: half as fast; above 1: faster, up
   * to 10, and never above 300 km/h).
   */
  factor?: number | null;
  /**
   * Edges an area or line covers, projected as an overlay's geometry is.
   */
  geometry?: TrafficSpeedGeometry | null;
  /**
   * Edges whose OSM `highway` value is one of these (`trunk`,
   * `primary_link`, …).
   */
  highways?: string[];
  /**
   * A label for reports.
   */
  id?: string | null;
  /**
   * Edges on these OSM ways.
   */
  osmWayIds?: number[];
  /**
   * The profiles the rule applies to; empty: the motor vehicles
   * (`default`, `wheeled`, `tracked`, `emergency`, `truck`).
   */
  profiles?: MobilityProfile[];
  /**
   * Edges of these road classes.
   */
  roadClasses?: RoadType[];
  /**
   * The speed on the selected edges, km/h (up to 300). Exactly one of
   * `speedKph` and `factor`.
   */
  speedKph?: number | null;
  /**
   * When the rule holds, in the package's local time; empty: always.
   */
  times?: TrafficTimeBand[];
}
/**
 * A rule's area or line (see [`TrafficSpeedRule::geometry`]).
 */
export interface TrafficSpeedGeometry {
  kind: RouteOverlayGeometryKind;
  points: GeoPoint[];
  /**
   * How far from a point or line an edge may lie, metres (default 20;
   * a polygon selects the edges inside or crossing it).
   */
  projectionDistanceM?: number;
}
/**
 * A weekly time band in the package's local time (see the
 * [module docs](self)).
 */
export interface TrafficTimeBand {
  /**
   * Weekdays the band starts on, OSM style: `Mo-Fr`, `Sa,Su`, `Mo,We-Fr`.
   * Absent: every day.
   */
  days?: string | null;
  /**
   * `HH:MM`, from `00:00` to `24:00`; not after `start`: the band runs
   * past midnight into the next day.
   */
  end: string;
  /**
   * `HH:MM`, from `00:00` to `23:59`.
   */
  start: string;
}
export interface RouteMatrixRequest {
  /**
   * The wire version the request is written for; any other value fails with `unsupported_api_version`.
   */
  apiVersion?: 1;
  /**
   * The time overlay windows and conditional restrictions (read in the
   * package's local time) are evaluated at (UTC ms), unless the costing
   * options set `conditional_restriction_eval_at_ms`. Absent both, no
   * conditional restriction applies and an overlay with a time window is
   * refused: the engine doesn't read the clock.
   */
  departureAtMs?: number | null;
  /**
   * `false` leaves out the cells' `edge_ids` (the search is the same; the
   * output is smaller).
   */
  includeEdgeIds?: boolean;
  /**
   * A cut-off in metres along the path, as [`Self::max_duration_s`] is
   * in seconds; with both, a cell must be within both.
   */
  maxDistanceM?: number | null;
  /**
   * A cut-off in seconds: a cell whose path takes longer is not needed,
   * and is reported `unreachable` with the failure reason
   * `beyond_limit` (see [`RouteMatrixCell::beyond_limit`]). Every other
   * cell is the one the matrix gives without the cut-off. Searches stop
   * once nothing within it is left, so a catchment matrix (every school
   * within 30 minutes) costs a fraction of the full one.
   */
  maxDurationS?: number | null;
  options?: RouteOptions;
  /**
   * Closures and other overlays, as geometry or package edges, applied as
   * a route applies them.
   */
  overlays?: RouteOverlay[];
  profile: MobilityProfile;
  sources: GeoPoint[];
  targets: GeoPoint[];
  /**
   * Traffic speeds (see [`crate::traffic`]): rules that set edge speeds by
   * road class, area, edge or OSM way, in weekly time bands of the
   * package's local time, evaluated once at the request's evaluation time
   * (`departure_at_ms`). Absent: the profile's own speeds.
   */
  trafficSpeeds?: TrafficSpeeds | null;
}
/**
 * The `k` targets cheapest to travel to from `source` (or from which to
 * travel to it), by route cost ([`crate::RoutingEngine::nearest`]).
 */
export interface NearestRequest {
  /**
   * The wire version the request is written for; any other value fails with `unsupported_api_version`.
   */
  apiVersion?: 1;
  /**
   * The time overlay windows and conditional restrictions (read in the
   * package's local time) are evaluated at (UTC ms), unless the costing
   * options set `conditional_restriction_eval_at_ms`. Absent both, no
   * conditional restriction applies and an overlay with a time window is
   * refused: the engine doesn't read the clock.
   */
  departureAtMs?: number | null;
  direction?: NearestDirection & string;
  /**
   * `false` leaves out the hits' `edge_ids` (the search is the same; the
   * output is smaller).
   */
  includeEdgeIds?: boolean;
  /**
   * How many targets to return, at least 1 and at most `targets`' count.
   */
  k: number;
  options?: RouteOptions;
  /**
   * Closures and other overlays, as geometry or package edges, applied as
   * a route applies them.
   */
  overlays?: RouteOverlay[];
  profile: MobilityProfile;
  source: GeoPoint;
  targets: GeoPoint[];
  /**
   * Traffic speeds (see [`crate::traffic`]): rules that set edge speeds by
   * road class, area, edge or OSM way, in weekly time bands of the
   * package's local time, evaluated once at the request's evaluation time
   * (`departure_at_ms`). Absent: the profile's own speeds.
   */
  trafficSpeeds?: TrafficSpeeds | null;
}
/**
 * Stops to visit in the order that costs least
 * ([`RoutingEngine::optimize_trip`]).
 */
export interface OptimizeTripRequest {
  /**
   * The wire version the request is written for; any other value fails with `unsupported_api_version`.
   */
  apiVersion?: 1;
  /**
   * The time overlay windows are evaluated at (UTC ms), unless the
   * costing options set `conditional_restriction_eval_at_ms`; absent
   * both, the time of the request.
   */
  departureAtMs?: number | null;
  /**
   * Where the trip ends: the last stop (the default), any, or back at
   * its start.
   */
  end?: TripEnd & string;
  /**
   * `false` leaves out the legs' `edge_ids` (the search is the same; the
   * output is smaller).
   */
  includeEdgeIds?: boolean;
  /**
   * What the order minimises (default: route cost).
   */
  metric?: TripMetric & string;
  options?: RouteOptions;
  /**
   * Closures and other overlays, as geometry or package edges, applied as
   * a route applies them.
   */
  overlays?: RouteOverlay[];
  profile: MobilityProfile;
  /**
   * Where the trip starts: the first stop (the default) or any.
   */
  start?: TripStart & string;
  /**
   * 2 to [`MAX_TRIP_STOPS`] stops, each visited once.
   */
  stops: GeoPoint[];
  /**
   * Traffic speeds (see [`crate::traffic`]): rules that set edge speeds by
   * road class, area, edge or OSM way, in weekly time bands of the
   * package's local time, evaluated once at the request's evaluation time
   * (`departure_at_ms`). Absent: the profile's own speeds.
   */
  trafficSpeeds?: TrafficSpeeds | null;
}
export interface RouteIsochroneRequest {
  /**
   * The wire version the request is written for; any other value fails with `unsupported_api_version`.
   */
  apiVersion?: 1;
  contours: RouteIsochroneContour[];
  /**
   * The time overlay windows and conditional restrictions (read in the
   * package's local time) are evaluated at (UTC ms), unless the costing
   * options set `conditional_restriction_eval_at_ms`. Absent both, no
   * conditional restriction applies and an overlay with a time window is
   * refused: the engine doesn't read the clock.
   */
  departureAtMs?: number | null;
  /**
   * `reverse` measures travel to the origins instead of from them (see
   * [`RouteIsochroneDirection`]); every other field keeps its meaning,
   * with an edge's value taken at its start (the whole edge is still to
   * travel). A boundary fragment then runs against the edge's direction:
   * from `startFraction` (at `startMetric`, nearer the origin) back to
   * the lower `endFraction`, where the contour is reached.
   */
  direction?: RouteIsochroneDirection;
  /**
   * `false` leaves out the buckets' `edge_ids`; boundary fragments keep
   * theirs (the search is the same; the output is smaller).
   */
  includeEdgeIds?: boolean;
  /**
   * `true` reports which origin reaches each edge first on each bucket's
   * metric (`edgeOrigins`, parallel to `edgeIds`) and which origin's
   * path each boundary fragment ends (`origin`); 0 is `origin`, 1 the
   * first of `origins`, and so on.
   */
  includeOrigins?: boolean;
  /**
   * Expansion budget: the most out-edges the search may examine (the
   * result's `visited_edge_count`). When the next edge would exceed it, the
   * search stops and the result is marked `truncated`; its buckets then hold
   * only what was reached so far. `options.max_visited_edge_count` does not
   * apply to isochrones.
   */
  maxExpansionEdgeCount?: number | null;
  options?: RouteOptions;
  /**
   * How the expansion orders paths: by cost (default) or by travel time
   * (fastest-time contours, which start offsets need).
   */
  order?: RouteIsochroneOrder;
  /**
   * The first origin. With `origins`, it is origin 0 of several.
   */
  origin: GeoPoint;
  /**
   * More origins after `origin`, at most 64 in all
   * (`limits::MAX_ISOCHRONE_ORIGINS`): the isochrone is everywhere
   * reachable from any of them, each edge at its least value from any
   * origin. Each origin snaps as `origin` does, and a farther candidate's
   * approach cost is relative to its own origin's nearest one. Every
   * origin must snap, or the request fails with `no_candidate`.
   */
  origins?: RouteIsochroneOrigin[];
  /**
   * Closures and other overlays, as geometry or package edges, applied as
   * a route applies them.
   */
  overlays?: RouteOverlay[];
  /**
   * Draws each bucket as a GeoJSON `MultiPolygon` (`polygon`): the
   * area within a short walk of the roads the bucket reaches. Left out
   * (the default), buckets carry no polygon.
   */
  polygons?: RouteIsochronePolygonOptions | null;
  profile: MobilityProfile;
  /**
   * Traffic speeds (see [`crate::traffic`]): rules that set edge speeds by
   * road class, area, edge or OSM way, in weekly time bands of the
   * package's local time, evaluated once at the request's evaluation time
   * (`departure_at_ms`). Absent: the profile's own speeds.
   */
  trafficSpeeds?: TrafficSpeeds | null;
}
export interface RouteIsochroneContour {
  contour: number;
  metric: RouteIsochroneMetric;
}
/**
 * One more origin of a multi-origin isochrone (see
 * `RouteIsochroneRequest::origins`).
 */
export interface RouteIsochroneOrigin {
  point: GeoPoint;
  /**
   * Seconds after the other origins' start that this one starts ("team 3
   * leaves in 10 minutes"): its time contours are that much shorter.
   * Needs `order: time`; finite and not negative.
   */
  startOffsetS?: number | null;
}
/**
 * How an isochrone draws its buckets as polygons (see
 * `RouteIsochroneRequest::polygons`). The polygon is drawn on a square grid
 * over the reached roads: a grid node is inside when it lies within
 * `spread_m` of a reached road, where on a boundary fragment the spread
 * shrinks to what remains of the contour at the profile's off-road pace
 * (metres for a distance contour), down to nothing where the fragment ends.
 * Rings follow the grid (marching squares), so the polygon is exact only to
 * about a cell; they never touch, before or after rounding. The bucket's `edgeIds` and boundary fragments stay the
 * exact answer; the polygon is a function of them and the package's road
 * shapes. Every value is optional; the result's `polygons` echoes the
 * values used.
 */
export interface RouteIsochronePolygonOptions {
  /**
   * Drops each polygon whose area is less than this share of the largest
   * polygon's in its bucket (0 to 1; by default 0, which keeps every
   * one). Holes are kept.
   */
  denoise?: number | null;
  /**
   * The grid's cell size in metres, from 2 to 10,000. By default the
   * larger side of the reached area over 256, rounded up to whole metres
   * and kept within 10 m to 500 m.
   * A grid that would exceed `limits::MAX_ISOCHRONE_POLYGON_GRID_NODES`
   * nodes takes larger cells.
   */
  resolutionM?: number | null;
  /**
   * How far off a reached road the polygon reaches, in metres, at most
   * 10,000. By default 1.5 cells; never less than 0.75 of a cell, so
   * that every reached road meets the grid.
   */
  spreadM?: number | null;
}
/**
 * An isochrone whose origin is an area (polygon reachability): every road
 * with a stretch inside the polygon starts at zero, so the buckets say how
 * far one gets from anywhere in the area (`forward`) or, with `reverse`,
 * how soon one reaches the area from anywhere (how fast any team can reach
 * a search area). A road is covered at no cost over its stretch inside;
 * forward, it is left from where its last stretch inside ends, and in
 * reverse it is arrived at up to where its first stretch inside starts.
 * Every other field means what it does on [`RouteIsochroneRequest`].
 */
export interface RouteAreaIsochroneRequest {
  /**
   * The wire version the request is written for; any other value fails with `unsupported_api_version`.
   */
  apiVersion?: 1;
  /**
   * The area: a ring of 3 to 4096 points
   * (`limits::MAX_REQUEST_DYNAMIC_GEOMETRY_POINTS`), closed or not, that
   * spans some area. A ring that crosses itself counts by the even-odd
   * rule. A request whose area no road of the profile enters fails with
   * `no_candidate` for endpoint `area`.
   */
  area: GeoPoint[];
  contours: RouteIsochroneContour[];
  departureAtMs?: number | null;
  /**
   * `reverse` measures travel to the area instead of from it.
   */
  direction?: RouteIsochroneDirection;
  includeEdgeIds?: boolean;
  maxExpansionEdgeCount?: number | null;
  options?: RouteOptions;
  order?: RouteIsochroneOrder;
  overlays?: RouteOverlay[];
  polygons?: RouteIsochronePolygonOptions | null;
  profile: MobilityProfile;
  /**
   * Traffic speeds (see [`crate::traffic`]): rules that set edge speeds by
   * road class, area, edge or OSM way, in weekly time bands of the
   * package's local time, evaluated once at the request's evaluation time
   * (`departure_at_ms`). Absent: the profile's own speeds.
   */
  trafficSpeeds?: TrafficSpeeds | null;
}
/**
 * A point to snap onto the roads `profile` may use ([`RoutingEngine::snap`]).
 */
export interface SnapRequest {
  /**
   * The wire version the request is written for; any other value fails with `unsupported_api_version`.
   */
  apiVersion?: 1;
  /**
   * The most candidates to return (default: the routing default).
   */
  candidateLimit?: number | null;
  /**
   * How far from `point` candidates may lie (default: 75 m, as for a
   * route's locations).
   */
  maxDistanceM?: number | null;
  /**
   * Heading, side, layer and road-class preferences, as for a route's
   * locations.
   */
  options?: RouteEndpointOptions;
  point: GeoPoint;
  profile: MobilityProfile;
}
/**
 * A trace to match onto the road network ([`RoutingEngine::map_match`]).
 */
export interface MapMatchRequest {
  /**
   * The wire version the request is written for; any other value fails with `unsupported_api_version`.
   */
  apiVersion?: 1;
  options?: MapMatchOptions;
  profile: MobilityProfile;
  samples: NavigationPositionSample[];
}
/**
 * Map-matching parameters. Fields missing from JSON take their defaults.
 */
export interface MapMatchOptions {
  /**
   * Alternative endings of the match reported, at most 8.
   */
  alternativeCount?: number;
  /**
   * Whether each sub-path lists the road attributes of its edges
   * (`MapMatchSubPath::edges`, as a route leg's) with its expected
   * duration, and each matched sample its edge there and the speed the
   * trace moved at to reach it.
   */
  attributes?: boolean;
  /**
   * Cost (negative log-likelihood) of a U-turn onto the opposing edge, at a
   * node or mid-edge. Formerly the penalty for moving backwards along one
   * edge id.
   */
  backtrackPenalty?: number;
  /**
   * Scale (m) of the exponential transition in `|route - great circle|`.
   */
  betaM?: number;
  /**
   * A jump over this between consecutive matchable samples breaks the
   * trace (m).
   */
  breakageDistanceM?: number;
  /**
   * Candidates kept per sample: the most likely by emission.
   */
  candidateLimit?: number;
  /**
   * GPS noise standard deviation (m) of the Gaussian emission.
   */
  gpsSigmaM?: number;
  /**
   * Weight of the emission's heading term, `heading_weight * (1 - cos
   * delta)`.
   */
  headingWeight?: number;
  /**
   * Samples in a row the match may skip as outliers.
   */
  maxConsecutiveOutliers?: number;
  /**
   * Candidate search radius around each sample (m), widened to twice the
   * sample's reported accuracy.
   */
  maxCorrelationDistanceM?: number;
  /**
   * Route distance between timestamped samples is at most this speed
   * times their time apart, plus twice their sigmas (m/s).
   */
  maxSpeedMps?: number;
  /**
   * A time gap over this between consecutive matchable samples breaks the
   * trace (s).
   */
  maxTimeGapS?: number;
  /**
   * Cost of skipping one sample as an outlier.
   */
  outlierCost?: number;
  /**
   * Route searches between samples stop at this multiple of their great
   * circle distance, plus `route_distance_slack_m`.
   */
  routeDistanceFactor?: number;
  routeDistanceSlackM?: number;
  /**
   * Unused since the HMM matcher (`beta_m` weighs transitions); kept for
   * source compatibility.
   */
  transitionWeight?: number;
  /**
   * Whether a sample's reported accuracy, when larger than `gps_sigma_m`,
   * is its sigma.
   */
  useReportedAccuracy?: boolean;
}
export interface NavigationPositionSample {
  accuracyMeters?: number | null;
  headingDegrees?: number | null;
  position: GeoPoint;
  provider?: string | null;
  sampledAtMs?: number | null;
  speedMetersPerSecond?: number | null;
}
/**
 * Geometry to project onto package edges ([`RoutingEngine::project`]), as a
 * route's overlays are.
 */
export interface ProjectRequest {
  /**
   * The wire version the request is written for; any other value fails with `unsupported_api_version`.
   */
  apiVersion?: 1;
  geometryKind: RouteOverlayGeometryKind;
  points: GeoPoint[];
  /**
   * Edges within this distance of the geometry are covered (inside a
   * polygon, every edge is).
   */
  projectionDistanceM: number;
}
/**
 * The engine's route (its fields at the top level of the JSON) with the
 * source it ran on and what the service added to the request.
 *
 * With an `include` list, the parts it leaves out are empty, and its JSON
 * has no `costBreakdown` in edge attributions unless the list names it
 * (the Rust result keeps them).
 */
export interface RouteWorkflowResult {
  alternatives: RouteAlternatives;
  /**
   * The wire version of the result.
   */
  apiVersion: 1;
  cacheHit: boolean;
  cost: number;
  costSummary: RouteCostSummary;
  /**
   * Counts over the whole request (unstable: diagnostics carry no
   * compatibility promise).
   */
  diagnostics: RouteSummaryDiagnostics;
  distanceM: number;
  durationS: number;
  edgeAttributions: RouteEdgeAttribution[];
  edgeIds: number[];
  /**
   * The route's total climb and descent over its routed legs, on
   * packages with elevation.
   */
  elevation?: RouteElevation | null;
  explanations: RouteExplanation[];
  /**
   * `geometry` as a GeoJSON `LineString`, when the request asks for
   * `geometryFormat: "geojson"`; `geometry` is then empty.
   */
  geojson?: GeoJsonLineString | null;
  geometry: GeoPoint[];
  /**
   * The request's `include` list, when it has one.
   */
  include?: RouteResultPart[] | null;
  /**
   * What each automatic leg (`RouteLegMode::Auto`) chose, in leg order.
   */
  legChoices?: RouteLegChoice[];
  /**
   * When each leg leaves and arrives, for a request with
   * `leg_departures_at_ms`; empty otherwise. The route's `duration_s` is
   * travel alone: a wait at a waypoint is the gap between one leg's
   * arrival and the next one's departure.
   */
  legTimes?: RouteLegTime[];
  /**
   * How each of the request's locations snapped onto the road network,
   * from the leg arriving at it and the leg leaving it.
   */
  locationMatches: RouteLocationMatch[];
  maneuvers: RouteManeuver[];
  mobilityProvenance: RouteWorkflowMobilityProvenanceOutput | null;
  overlayDiagnostics: RouteOverlayDiagnostics;
  overlayProvenance: RouteWorkflowOverlayProvenanceOutput;
  /**
   * How each overlay set reached the request.
   */
  overlaySets: RouteOverlaySetBinding[];
  /**
   * Overlays the route uses: every applied overlay with at least one
   * route edge, with its set item id and versions when it has them.
   */
  overlayUses: RouteOverlayUse[];
  /**
   * Overlay time windows (`RouteOverlay::valid_from_ms`), when
   * any overlay has one.
   */
  overlayWindows?: RouteOverlayWindows | null;
  policySummary: RoutePolicySummary | null;
  /**
   * `geometry` as an encoded polyline at precision 6, when the request
   * asks for `geometryFormat: "polyline6"`; `geometry` is then empty.
   */
  polyline6?: string | null;
  /**
   * Qualified legal access along every routed leg, in route order (see
   * `LegResult::qualified_access`).
   */
  qualifiedAccess: RouteQualifiedAccess[];
  recosts: RouteRecostSummary[];
  revision: string;
  /**
   * The SAR relaxations the routed legs used, merged; SAR requests only.
   */
  sar?: RouteSarReport | null;
  /**
   * Each leg in brief, when `include` leaves out `segments`.
   */
  segmentSummaries?: RouteSegmentSummary[] | null;
  /**
   * One per leg, in order: a routed leg's full single-leg result, or a
   * direct leg.
   */
  segments: RouteSegment[];
  shapeSegments: RouteSegmentShape[];
  sourceId: RoutingSourceId;
  /**
   * What the request sent that was ignored, misspelled or deprecated.
   */
  warnings: Warning[];
}
export interface RouteAlternative {
  cost: number;
  diagnostics: RouteDiagnostics;
  distanceM: number;
  durationS: number;
  edgeIds: number[];
  /**
   * `geometry` as a GeoJSON `LineString`, when the request asks for
   * `geometryFormat: "geojson"`; `geometry` is then empty.
   */
  geojson?: GeoJsonLineString | null;
  geometry: GeoPoint[];
  label: RouteAlternativeLabel;
  legs: RouteLeg[];
  maneuvers: RouteManeuver[];
  /**
   * `geometry` as an encoded polyline at precision 6, when the request
   * asks for `geometryFormat: "polyline6"`; `geometry` is then empty.
   */
  polyline6?: string | null;
  qualityReasons: string[];
  qualityScore: number;
  sharedEdgeRatio: number;
  warningEdgeCount: number;
}
export interface RouteDiagnostics {
  acceptedAlternativeCount: number;
  accessRestrictionPenaltyCount: number;
  alternativeAttemptCount: number;
  avoidedEdgeCount: number;
  blockedEdgeCount: number;
  correlationDurationNs: number;
  correlationMode: CorrelationMode;
  destinationBestCandidateScoreBasisPoints: number | null;
  destinationBestInboundReachEdgeCount: number | null;
  destinationCandidateCount: number;
  /**
   * [`Self::origin_expanded_correlation_distance_m`] for the destination.
   */
  destinationExpandedCorrelationDistanceM?: number | null;
  destinationOnlyPenaltyCount: number;
  destinationOnlyRelaxedRetryCount: number;
  destinationRejectedCandidateCount: number;
  destinationRejectedCandidates: RejectedCorrelationCandidate[];
  destinationRelaxedCorrelationRetryCount: number;
  ferryPenaltyCount: number;
  finalPathEdgeCount: number;
  fordPenaltyCount: number;
  forwardVisitedEdgeCount: number;
  gatePenaltyCount: number;
  inaccessibleEdgeCount: number;
  normalEdgeExpandedCount: number;
  originBestCandidateScoreBasisPoints: number | null;
  originBestOutboundReachEdgeCount: number | null;
  originCandidateCount: number;
  /**
   * The correlation distance the origin's snapping widened to (300 m,
   * 1 km, or a SAR request's `off_network` reach) because no candidate
   * within `max_correlation_distance_m` was connected to the network;
   * absent when it did not widen.
   */
  originExpandedCorrelationDistanceM?: number | null;
  originRejectedCandidateCount: number;
  originRejectedCandidates: RejectedCorrelationCandidate[];
  originRelaxedCorrelationRetryCount: number;
  overlayMultiplierCount: number;
  rejectedAlternativeCostRatioCount: number;
  rejectedAlternativeDuplicateCount: number;
  rejectedAlternativeSearchFailedCount: number;
  rejectedAlternativeSharedEdgeCount: number;
  rejectedAlternativeWarningDifferenceCount: number;
  rejectedCandidateCount: number;
  relaxedCorrelationRetryCount: number;
  restrictedTransitionCount: number;
  routeLegBuildDurationNs: number;
  /**
   * The visited-edge budget ran out after a route was found: the route is
   * the best found so far, not proven optimal.
   */
  searchBudgetExceeded: boolean;
  searchDurationNs: number;
  /**
   * With `search_budget_exceeded`, how much dearer than optimal the route
   * can be, in thousandths of a cost unit (rounded up), by the lower bound
   * the search stops on: an upper bound for unidirectional searches, with
   * the exact stop (`WAYFARER_EXACT_STOP`), and with the default
   * bidirectional stop (the CCH potentials are consistent).
   */
  searchOptimalityGapMillicost: number | null;
  settledNodeCount: number;
  /**
   * @deprecated
   */
  ssvgConnectorCost: number;
  /**
   * @deprecated
   */
  ssvgConnectorDistanceMeters: number;
  /**
   * @deprecated
   */
  ssvgConnectorUsedCount: number;
  /**
   * @deprecated
   */
  ssvgCrossCountryConnectorUsedCount: number;
  /**
   * @deprecated
   */
  ssvgEndpointConnectorUsedCount: number;
  /**
   * @deprecated
   */
  ssvgPartialEdgeFragmentUsedCount: number;
  /**
   * @deprecated
   */
  ssvgRoadBypassConnectorUsedCount: number;
  /**
   * @deprecated
   */
  ssvgRoadEntryConnectorUsedCount: number;
  tollPenaltyCount: number;
  totalComputeDurationNs: number;
  visitedEdgeCount: number;
}
export interface RejectedCorrelationCandidate {
  componentSize: number | null;
  distanceMillimeters: number | null;
  edgeId: number | null;
  headingDeltaDeg: number | null;
  inboundReachEdgeCount: number | null;
  layer: number | null;
  level: string | null;
  outboundReachEdgeCount: number | null;
  reason: CorrelationRejectReason;
}
/**
 * A GeoJSON `LineString` geometry (RFC 7946): `[longitude, latitude]`
 * positions, rounded to 6 decimals.
 */
export interface GeoJsonLineString {
  coordinates: [number, number][];
  type: GeoJsonLineStringType;
}
export interface RouteLeg {
  distanceM: number;
  durationS: number;
  edges: RouteEdgeAttribution[];
  /**
   * `geometry` as a GeoJSON `LineString`, when the request asks for
   * `geometryFormat: "geojson"`; `geometry` is then empty.
   */
  geojson?: GeoJsonLineString | null;
  geometry: GeoPoint[];
  /**
   * `geometry` as an encoded polyline at precision 6, when the request
   * asks for `geometryFormat: "polyline6"`; `geometry` is then empty.
   */
  polyline6?: string | null;
  shapeSegments: RouteShapeSegment[];
}
export interface RouteEdgeAttribution {
  adminCountryId: string | null;
  adminRegionId: string | null;
  conditionalRestrictions: string[];
  constrainedSpeedKph: number | null;
  /**
   * Left out of a service route's JSON when its `include` list does not
   * name `costBreakdown`.
   */
  costBreakdown?: RouteCostBreakdown;
  destination: string | null;
  destinationRef: string | null;
  destinationStreet: string | null;
  distanceM: number;
  /**
   * Time on this edge's traversed stretch.
   */
  durationS: number;
  edgeId: number;
  freeFlowSpeedKph: number | null;
  hasFord: boolean;
  hasGate: boolean;
  hasWarningOverlay: boolean;
  /**
   * The way's OSM `incline` in percent, positive uphill in the direction
   * of travel; absent where the way has none.
   */
  inclinePercent?: number | null;
  inferredSpeedKph: number | null;
  isAccessRestricted: boolean;
  isBridge: boolean;
  isDestinationOnly: boolean;
  isFerry: boolean;
  isLink: boolean;
  isRoundabout: boolean;
  isToll: boolean;
  isTunnel: boolean;
  /**
   * Signed angles (degrees, negative to the left) from the approach to each
   * other edge the profile may take at the junction this edge starts at
   * (U-turns excluded); empty on a leg's first edge.
   */
  junctionBranchAnglesDeg?: number[];
  /**
   * Time lost at the junction this edge starts at, entering it from the
   * leg's previous edge (turning, yielding, signals); 0 on a leg's first
   * edge. A leg's duration is its edges' `duration_s` plus their
   * `junction_delay_s`.
   */
  junctionDelayS: number;
  junctionIncomingEdgeCount: number;
  /**
   * Signed angles (degrees) from the arrival of each other edge the profile
   * may use into that junction to this edge's departure.
   */
  junctionJoiningAnglesDeg?: number[];
  junctionOutgoingEdgeCount: number;
  junctionRef: string | null;
  laneConnectivityAvailable: boolean;
  laneCount: number | null;
  lanes: string | null;
  layer: number | null;
  level: string | null;
  maxspeedKph: number | null;
  name: string | null;
  opposingEdgeId: number | null;
  /**
   * The OpenStreetMap way the edge lies on, where the package records one (none where
   * the compiler joined ways into one edge): what a map names the road by, so a route
   * can be drawn on that road's own surface or deck rather than found by position.
   */
  osmWayId?: number | null;
  refName: string | null;
  roadType: RoadType;
  roundaboutExitCount: number;
  routeRefs: string[];
  sharedEdgeInfoId: number;
  smoothness: string | null;
  speedSource?: RouteSpeedSource | null;
  speedSourceProvenance: string | null;
  surface: string | null;
  timezoneId: string | null;
  tracktype: string | null;
  traversalDirection: TraversalDirection;
  turnLanes: string | null;
  turnLanesBackward: string | null;
  turnLanesForward: string | null;
  warningRanges: RouteEdgeRange[];
}
export interface RouteCostBreakdown {
  accessRestrictionPenalty: number;
  avoidedEdgePenalty: number;
  baseDistanceCost: number;
  bridgeTunnelFactor: number;
  destinationOnlyPenalty: number;
  ferryPenalty: number;
  fordFactor: number;
  gatePenalty: number;
  overlayMultiplier: number;
  profileTimeFactor: number;
  roadTypeFactor: number;
  routeRefFactor: number;
  /**
   * The SAR relaxation's factor on an edge the profile may not legally
   * use (1 elsewhere).
   */
  sarFactor: number;
  smoothnessFactor: number;
  speedTimeS: number;
  surfaceFactor: number;
  tollPenalty: number;
  totalCost: number;
  tracktypeFactor: number;
  turnPenalty: number;
}
export interface RouteShapeSegment {
  beginShapeIndex: number;
  dynamicOverlay?: RouteShapeDynamicOverlay | null;
  edgeId: number;
  endFraction: number;
  endShapeIndex: number;
  qualityFlags: RouteShapeQualityFlag[];
  startFraction: number;
}
export interface RouteShapeDynamicOverlay {
  connectorId?: string | null;
  connectorType?: RouteDynamicVirtualEdgeKind | null;
  cost?: number | null;
  distanceMeters?: number | null;
  /**
   * Travel time, for access stretches (a connector's is its cost).
   */
  durationSeconds?: number | null;
  kind: RouteShapeDynamicOverlayKind;
  sourceChunkIds: string[];
  sourceEdgeId?: number | null;
  sourceEndpoint?: RouteDynamicEndpointKind | null;
  sourceFraction?: number | null;
  sourcePoint?: GeoPoint | null;
  targetEdgeId?: number | null;
  targetEndpoint?: RouteDynamicEndpointKind | null;
  targetFraction?: number | null;
  targetPoint?: GeoPoint | null;
}
export interface RouteManeuver {
  alertInstruction: string | null;
  bearingDeg: number | null;
  beginShapeIndex: number;
  branchText: string | null;
  cardinalDirection: string | null;
  conciseInstruction: string;
  distanceM: number;
  durationS: number;
  endShapeIndex: number;
  instruction: string;
  instructionKey: string;
  instructionParameters: {
    [k: string]: string;
  };
  kind: RouteManeuverKind;
  laneCount: number | null;
  /**
   * The lanes of the road approaching the maneuver's junction, left to
   * right, from that road's `turn:lanes` tags; empty when it has none or
   * the maneuver is not at a junction.
   */
  lanes?: RouteLane[];
  /**
   * The leg of a multi-leg route this maneuver belongs to.
   */
  legIndex?: number | null;
  postTransitionInstruction: string | null;
  preTransitionInstruction: string | null;
  qualityFlags: RouteGuidanceQualityFlag[];
  roadName: string | null;
  roadRefs: string[];
  roundaboutExitNumber: number | null;
  signText: string | null;
  turnAngleDeg: number | null;
}
/**
 * One lane of the road approaching a maneuver's junction.
 */
export interface RouteLane {
  /**
   * The lane's marked directions, in tag order; `none` for an unmarked
   * lane. Marks the engine does not know are left out.
   */
  indications: RouteLaneIndication[];
  /**
   * Whether the lane serves the maneuver.
   */
  valid: boolean;
}
export interface RouteCostSummary {
  attributedEdgeCount: number;
  avoidedPenaltyCount: number;
  conditionalRestrictionEdgeCount: number;
  costedEdgeCount: number;
  dominantDriver: RouteCostDriverSummary | null;
  maxOverlayMultiplier: number;
  maxProfileTimeFactor: number;
  maxRoadUsePenalty: number;
  overlayMultiplierCount: number;
  profileTimePenaltyCount: number;
  roadUsePenaltyCount: number;
  totalCost: number;
  turnPenaltyTotal: number;
}
export interface RouteCostDriverSummary {
  cost: number;
  kind: RouteCostDriverKind;
}
export interface RouteSummaryDiagnostics {
  accessRestrictionPenaltyCount: number;
  destinationBestCandidateScoreBasisPoints: number | null;
  destinationCandidateCount: number;
  destinationOnlyPenaltyCount: number;
  destinationRejectedCandidateCount: number;
  directSegmentCount: number;
  ferryPenaltyCount: number;
  fordPenaltyCount: number;
  gatePenaltyCount: number;
  inaccessibleEdgeCount: number;
  mobilityAdjustmentCount: number;
  originBestCandidateScoreBasisPoints: number | null;
  originCandidateCount: number;
  originRejectedCandidateCount: number;
  overlayMultiplierCount: number;
  projectedOverlayCount: number;
  rejectedCandidateCount: number;
  routedSegmentCount: number;
  segmentCount: number;
  settledNodeCount: number;
  /**
   * @deprecated
   */
  ssvgConnectorUsedCount: number;
  /**
   * @deprecated
   */
  ssvgCrossCountryConnectorUsedCount: number;
  /**
   * @deprecated
   */
  ssvgEndpointConnectorUsedCount: number;
  /**
   * @deprecated
   */
  ssvgPartialEdgeFragmentUsedCount: number;
  /**
   * @deprecated
   */
  ssvgRoadBypassConnectorUsedCount: number;
  /**
   * @deprecated
   */
  ssvgRoadEntryConnectorUsedCount: number;
  tollPenaltyCount: number;
  visitedEdgeCount: number;
  warningEdgeCount: number;
  /**
   * Waypoints whose outgoing leg starts away from where the incoming one
   * ended (each such leg's first shape segment is flagged `WaypointGap`).
   */
  waypointGapCount: number;
}
/**
 * A route's or leg's total climb and descent, from the package's
 * elevation (the `elevation` group): each edge's climb and descent in its
 * direction of travel, prorated over the part of it travelled. Edges off
 * the terrain count as level.
 */
export interface RouteElevation {
  ascentM: number;
  descentM: number;
}
export interface RouteExplanation {
  edgeCount: number | null;
  kind: RouteExplanationKind;
  severity: RouteExplanationSeverity;
  value: number | null;
}
/**
 * What one automatic leg ([`RouteLegMode::Auto`]) chose, and what it chose
 * between.
 */
export interface RouteLegChoice {
  /**
   * The straight line. Its cost is its time times the off-network cost
   * factor (and the largest `slow_go` multiplier of the areas it
   * crosses), which is what the choice compares; a direct leg's own cost
   * in the result stays its duration.
   */
  direct: RouteLegTotals;
  /**
   * The leg, as an index into `segments`.
   */
  legIndex: number;
  /**
   * How the leg is travelled: `routed` or `direct`, never `auto`.
   */
  mode: RouteLegMode;
  reason: RouteLegChoiceReason;
  /**
   * The way over the road network, with its off-network stretches. Absent
   * when there is none.
   */
  routed?: RouteLegTotals | null;
}
/**
 * One way to travel an automatic leg.
 */
export interface RouteLegTotals {
  /**
   * The cost the choice compares.
   */
  cost: number;
  distanceM: number;
  durationS: number;
}
/**
 * When one leg of a route leaves and arrives (UTC ms).
 */
export interface RouteLegTime {
  arrivalAtMs: number;
  /**
   * The leg's own departure, or the previous leg's arrival when that is
   * later or the leg has none. The leg is evaluated at this time (within
   * seconds of it after a direct leg, which is timed to the location
   * itself before the next leg has snapped).
   */
  departureAtMs: number;
}
/**
 * Correlation evidence for a stop from both adjacent routed legs.
 *
 * Keeping both sides avoids the old direct-to-routed gap where a waypoint was
 * considered unsnapped merely because its incoming leg was direct, even though
 * its outgoing routed leg successfully correlated it.
 */
export interface RouteLocationMatch {
  incoming: CorrelatedLocation | null;
  outgoing: CorrelatedLocation | null;
}
export interface CorrelatedLocation {
  /**
   * The costed access stretch from the requested point, when the request
   * has `offNetwork` (see [`crate::access`]): searches then charge it in
   * full instead of a relative approach penalty, and results include it.
   */
  access?: CandidateAccess | null;
  componentSize: number | null;
  confidence: number;
  distanceM: number;
  edgeId: number;
  fractionAlongEdge: number;
  headingDeg: number | null;
  headingDeltaDeg: number | null;
  inboundReachEdgeCount: number | null;
  layer: number | null;
  level: string | null;
  opposingEdgeId: number | null;
  outboundReachEdgeCount: number | null;
  roadGroupKey: string | null;
  sameRoadCandidateCount: number;
  score: number;
  scoreBreakdown: CorrelationScoreBreakdown;
  sharedEdgeInfoId: number;
  side: CorrelationSide & string;
  snappedPoint: GeoPoint;
  sourceNodeId: number;
  targetNodeId: number;
}
/**
 * The costed access stretch of one correlation candidate: from the
 * requested `point` to the candidate's snap point: a straight line, its
 * length the candidate's `distance_m`, priced at `cost_factor · d / pace`,
 * unless the Rust-only `priced` holds a price and path found by the caller
 * (a terrain search, `docs/design/portals.md`).
 */
export interface CandidateAccess {
  costFactor: number;
  paceMps: number;
  /**
   * The requested point the stretch runs from (an origin) or to (a
   * destination).
   */
  point: GeoPoint;
}
export interface CorrelationScoreBreakdown {
  accessScore: number;
  candidateTypeScore: number;
  componentScore: number;
  distanceScore: number;
  headingScore: number;
  layerScore: number;
  levelScore: number;
  reachScore: number;
  roadClassScore: number;
  sideScore: number;
  totalScore: number;
}
export interface RouteWorkflowMobilityProvenanceOutput {
  connectorCount: number;
  connectorIds: string[];
  connectorSourceChunkIds: string[];
  crossCountryConnectorCount: number;
  crossCountryNoCoverage: boolean;
  /**
   * Identifies the elevation/cost model already folded into range costs.
   */
  elevationModelVersion: string | null;
  endpointConnectorCount: number;
  impactTierCounts: {
    [k: string]: number;
  };
  modelVersions: string[];
  partialEdgeSplitCount: number;
  patchIds: string[];
  policyVersion: string | null;
  roadBypassConnectorCount: number;
  slopeApplied: boolean;
  sourceIds: string[];
}
/**
 * Counters describing what the overlay pass did to a route, surfaced on the
 * computed route's diagnostics. Populated by whoever applies the projections.
 */
export interface RouteOverlayDiagnostics {
  areaInsideEdgeCount: number;
  areaIntersectingEdgeCount: number;
  areaNearEdgeCount: number;
  closureOverlayCount: number;
  compileCacheHitCount: number;
  compileCacheMissCount: number;
  compileDurationNs: number;
  decodedTileCount: number;
  discountOverlayCount: number;
  entityAvoidanceOverlayCount: number;
  explicitEdgeReferenceCount: number;
  hazardWarningOverlayCount: number;
  ignoredOverlayCount: number;
  lowConfidenceWarningOverlayCount: number;
  noGoOverlayCount: number;
  openOverlayCount: number;
  partialEdgeRangeCount: number;
  projectedGeometryCount: number;
  projectedTileCount: number;
  projectionBackend: string | null;
  projectionConfidenceBasisPoints: number | null;
  reportWarningOverlayCount: number;
  reviewedOverlayCount: number;
  slowGoOverlayCount: number;
  subjectConstraintOverlayCount: number;
  unreviewedWarningOverlayCount: number;
  warningEdgeCount: number;
}
export interface RouteWorkflowOverlayProvenanceOutput {
  policyVersion: string | null;
  sourceIds: string[];
}
/**
 * How a set's items reached a workflow (`RouteWorkflowResult::overlay_sets`).
 */
export interface RouteOverlaySetBinding {
  author: string | null;
  /**
   * Items applied by their bound edge ids.
   */
  boundItemCount: number;
  /**
   * The set's `package.datasetHash` is the routing package's: its edge ids
   * are used as they stand.
   */
  boundToPackage: boolean;
  /**
   * Items applied by projecting their geometry.
   */
  reprojectedItemCount: number;
  setId: string;
  setVersion: number;
  /**
   * Items with no geometry whose edges are bound to another package.
   */
  skippedItemIds: string[];
  tombstoneCount: number;
}
/**
 * One overlay the route crosses.
 */
export interface RouteOverlayUse {
  label: string;
  /**
   * The overlay's index in the request's overlays (overlay-set items
   * follow them).
   */
  overlayIndex: number;
  policy: RouteOverlayPolicy;
  routeEdgeCount: number;
  routeLengthM: number;
  source?: RouteOverlaySource | null;
}
/**
 * What the time windows of a request's overlays did.
 */
export interface RouteOverlayWindows {
  endingWithinRoute: string[];
  /**
   * The time the windows were evaluated at (UTC ms): with
   * `leg_departures_at_ms`, the first leg's.
   */
  evaluatedAtMs: number;
  /**
   * Overlays outside their window (on every leg), by label: not applied.
   */
  inactiveOverlayItems: string[];
  /**
   * Applied overlays whose window ends before the estimated arrival
   * (evaluation time plus the route's duration, or the arrival of a leg
   * they apply to). The search is static: it does not see an item expire
   * en route.
   */
  overlayWindowEndsWithinRoute: boolean;
}
export interface RoutePolicySummary {
  allowFord: boolean;
  avoidAccessRestricted: number;
  avoidDestinationOnly: number;
  avoidFerries: number;
  avoidGates: number;
  avoidMotorways: number;
  avoidPaths: number;
  avoidTolls: number;
  avoidTracks: number;
  avoidedEdgeCount: number;
  avoidedRangeCount: number;
  blockedEdgeCount: number;
  conditionalRestrictionEvalAtMs: number | null;
  costMultiplierEdgeCount: number;
  costMultiplierRangeCount: number;
  dynamicOverlayPartialSplitEdgeCount: number;
  dynamicOverlaySplitEdgeCount: number;
  dynamicOverlayVirtualConnectorCount: number;
  emergencyOverrideStrength: number;
  fixedSpeedKph: number | null;
  maxCostRatio: number;
  maxSharedEdgeRatio: number;
  maxVisitedEdgeCount: number | null;
  minimumWarningDifference: number;
  preferKnownRouteRefs: number;
  preferPaved: number;
  profile: MobilityProfile;
  requestedAlternativeCount: number;
  /**
   * The effective SAR surcharges; requests with SAR only.
   */
  sar?: RouteSarPolicy | null;
  speedPreference: RouteSpeedPreference & string;
  topSpeedKph: number | null;
  warningEdgeCount: number;
}
/**
 * The effective SAR surcharges of a request (`RoutePolicySummary::sar`).
 */
export interface RouteSarPolicy {
  /**
   * R4: a gate's and a locked gate's time.
   */
  barrierGateS?: number | null;
  barrierLockedGateS?: number | null;
  enabled: SarRelaxationKind[];
  ignoreConditional: boolean;
  legalAccessFactor?: number | null;
  /**
   * R1: the access values it opens and its factor.
   */
  legalAccessValues?: string[];
  offNetworkMaxLegM?: number | null;
  turnRestrictionPenaltyS?: number | null;
  /**
   * R5: the path classes it opens, its factor, the least known width and
   * whether unknown widths are allowed.
   */
  vehicleOnPathsClasses?: string[];
  vehicleOnPathsFactor?: number | null;
  vehicleOnPathsMinWidthM?: number | null;
  vehicleOnPathsUnknownWidth?: SarUnknownWidth | null;
  wrongWayEntryS?: number | null;
  /**
   * R2: its factor and entry time.
   */
  wrongWayFactor?: number | null;
}
/**
 * One stretch of a route whose legal access is qualified
 * (`LegResult::qualified_access`, on every route).
 */
export interface RouteQualifiedAccess {
  /**
   * Whether the qualifier holds only under a condition (a conditional
   * tag), at the time the request was evaluated or not.
   */
  conditional: boolean;
  /**
   * Consecutive route edges of one way with this qualifier.
   */
  edgeIds: number[];
  endFraction: number;
  /**
   * The tag that qualifies the access, as the package records it
   * (`access=permissive`, `motor_vehicle:conditional=delivery @ …`); for
   * `destination` without a recorded `access=destination` it is
   * `destination` (the key is not recorded), for `unrecorded` the way's
   * class (`highway=pedestrian`).
   */
  legalTag: string;
  lengthM: number;
  osmWayId: number;
  qualifier: RouteAccessQualifier;
  startFraction: number;
}
export interface RouteRecostSummary {
  accessRestrictionPenaltyCount: number;
  accessible: boolean;
  blockedEdgeCount: number;
  cost: number | null;
  destinationOnlyPenaltyCount: number;
  distanceM: number;
  durationS: number | null;
  ferryPenaltyCount: number;
  fordPenaltyCount: number;
  gatePenaltyCount: number;
  inaccessibleEdgeCount: number;
  overlayMultiplierCount: number;
  profile: MobilityProfile;
  tollPenaltyCount: number;
  turnPenaltyTotal: number;
}
/**
 * What a route did under SAR (`LegResult::sar`, SAR requests only).
 */
export interface RouteSarReport {
  /**
   * The relaxations the request enabled.
   */
  enabled: SarRelaxationKind[];
  /**
   * Per relaxation used: how often, how far, and the cost it added.
   */
  totals: RouteSarUseTotal[];
  /**
   * Every place the route uses a relaxation, in route order. An operator
   * must see these before driving.
   */
  uses: RouteSarUse[];
}
export interface RouteSarUseTotal {
  addedCostS: number;
  count: number;
  kind: SarRelaxationKind;
  lengthM: number;
}
/**
 * One use of a relaxation on a route.
 */
export interface RouteSarUse {
  /**
   * Cost the relaxation added (seconds): the R3 penalty, or for R7 the
   * leg's time at the off-road pace (which the route's own cost and
   * duration leave out), or with `costed` the leg's cost, which the
   * route's cost includes (and, at the costed leg's cost factor of 1,
   * its time, which the duration includes).
   */
  addedCostS: number;
  /**
   * Data-quality notes for the operator.
   */
  confidence?: string[];
  /**
   * The route edges involved: for `turn_restrictions` the restriction's
   * whole sequence (from, via…, to), for `conditional` the closed edge(s),
   * empty for `off_network`.
   */
  edgeIds: number[];
  endFraction: number;
  /**
   * For `off_network`: the requested point and the road point it joins.
   */
  geometry?: GeoPoint[];
  kind: SarRelaxationKind;
  /**
   * The rule broken: `restriction=simple` / `restriction=complex`, the
   * conditional tag, or `off_network`.
   */
  legalTag?: string | null;
  lengthM: number;
  osmWayId?: number | null;
  /**
   * The traversed piece of the first and last edge.
   */
  startFraction: number;
}
/**
 * One leg of a route in brief, for a result without `segments`.
 */
export interface RouteSegmentSummary {
  cost: number;
  distanceM: number;
  durationS: number;
  mode: RouteLegMode;
}
export interface LegResult {
  alternatives: RouteAlternative[];
  cost: number;
  costSummary: RouteCostSummary;
  destination: CorrelatedLocation;
  diagnostics: RouteDiagnostics;
  distanceM: number;
  durationS: number;
  edgeIds: number[];
  /**
   * The leg's total climb and descent, on packages with elevation.
   */
  elevation?: RouteElevation | null;
  /**
   * `geometry` as a GeoJSON `LineString`, when the request asks for
   * `geometryFormat: "geojson"`; `geometry` is then empty.
   */
  geojson?: GeoJsonLineString | null;
  geometry: GeoPoint[];
  legs: RouteLeg[];
  maneuvers: RouteManeuver[];
  /**
   * The costed off-network access stretches the leg's totals include;
   * requests with `offNetwork` (or a costed SAR `off_network`) only.
   */
  offNetwork?: RouteOffNetworkSummary | null;
  origin: CorrelatedLocation;
  policySummary: RoutePolicySummary;
  /**
   * `geometry` as an encoded polyline at precision 6, when the request
   * asks for `geometryFormat: "polyline6"`; `geometry` is then empty.
   */
  polyline6?: string | null;
  /**
   * Where the route's legal access is qualified (`destination`,
   * `permissive`, …), on every route (see `crate::sar`).
   */
  qualifiedAccess: RouteQualifiedAccess[];
  recosts: RouteRecostSummary[];
  /**
   * The SAR relaxations the route used; requests with SAR only.
   */
  sar?: RouteSarReport | null;
  status: RouteStatus;
}
/**
 * The costed access stretches of a route leg (`LegResult::off_network`),
 * which its distance, duration and cost include.
 */
export interface RouteOffNetworkSummary {
  destination?: RouteAccessStretch | null;
  origin?: RouteAccessStretch | null;
}
/**
 * One costed access stretch of a route leg.
 */
export interface RouteAccessStretch {
  cost: number;
  costFactor: number;
  distanceM: number;
  durationS: number;
  /**
   * The directed edge it joins, and where along it.
   */
  edgeId: number;
  fraction: number;
  /**
   * Where the stretch meets the road network.
   */
  joinPoint: GeoPoint;
  /**
   * The pricing it was costed with.
   */
  paceMps: number;
  /**
   * The requested point.
   */
  point: GeoPoint;
  /**
   * What a pricer reported, for a priced stretch.
   */
  pricing?: RouteAccessPricing | null;
}
/**
 * What the pricer of a stretch reports about it (portals:
 * `docs/design/portals.md`).
 */
export interface RouteAccessPricing {
  /**
   * How far to trust a terrain stretch.
   */
  confidence?: RouteAccessConfidence | null;
  /**
   * Who priced it: `terrain` for a least-cost search over an incident
   * surface.
   */
  source: string;
  /**
   * The surface's content hash (hex), for a terrain stretch.
   */
  surfaceHash?: string | null;
  /**
   * The candidates the pricer ranked behind the ones the endpoint kept.
   */
  truncated?: RouteAccessTruncation | null;
}
/**
 * How far to trust a terrain stretch, over the posts its path crosses
 * (`docs/design/incident-surface.md` section 7).
 */
export interface RouteAccessConfidence {
  /**
   * The path touches the edge of the surface: a larger area might give a
   * faster stretch.
   */
  atEdge: boolean;
  /**
   * Share of the length on posts a layer decided, and the team, per mille.
   */
  layerPermille: number;
  /**
   * Highest closure risk on the path (1/255) and the share of its length
   * with any risk, per mille.
   */
  maxRisk: number;
  /**
   * Length-weighted mean and least certainty of the fused land cover
   * (1/255).
   */
  meanCertainty: number;
  minCertainty: number;
  riskyPermille: number;
  teamPermille: number;
}
/**
 * Candidates a pricer ranked but the endpoint did not keep. The search over
 * the kept candidates is exact; a cut candidate could still have given a
 * cheaper route if its key, less the worst kept key, is less than the road
 * cost it would save.
 */
export interface RouteAccessTruncation {
  /**
   * The best cut candidate's key and the worst kept one's, in seconds:
   * access, switch and the rest of the edge.
   */
  bestCutKeyS: number;
  cut: number;
  worstKeptKeyS: number;
}
/**
 * A synthesized straight-line leg, shaped so a caller can merge it beside a
 * graph-routed segment without special-casing the merge.
 */
export interface DirectRouteLeg {
  /**
   * Length of `geometry`, summed over its own vertices.
   */
  distanceM: number;
  /**
   * Estimated traverse time at the profile's off-road speed.
   */
  durationS: number;
  /**
   * `geometry` as a GeoJSON `LineString`, when the request asks for
   * `geometryFormat: "geojson"`; `geometry` is then empty.
   */
  geojson?: GeoJsonLineString | null;
  /**
   * Densified great-circle vertices, origin first and destination last.
   */
  geometry: GeoPoint[];
  /**
   * The single maneuver covering the whole leg.
   */
  maneuver: RouteManeuver;
  /**
   * `geometry` as an encoded polyline at precision 6, when the request
   * asks for `geometryFormat: "polyline6"`; `geometry` is then empty.
   */
  polyline6?: string | null;
}
export interface RouteSegmentShape {
  routeSegmentIndex: number;
  segment: RouteShapeSegment;
}
/**
 * Something in a request that was accepted but should change.
 */
export interface Warning {
  code: WarningCode;
  /**
   * What to do about it, in English.
   */
  message: string;
  /**
   * Where in the request: keys joined by `.`, array indexes in brackets
   * (`locations[1].options.heading_deg`); empty for the request itself.
   */
  path: string;
}
export interface RouteMatrixResult {
  /**
   * The wire version of the result.
   */
  apiVersion: 1;
  cells: RouteMatrixCell[];
  settledNodeCount: number;
  sourceCount: number;
  /**
   * Per source, the correlation distance its snapping widened to (300 m,
   * 1 km, or a SAR request's `off_network` reach) because no candidate
   * within `max_correlation_distance_m` was connected to the network, or
   * none; empty (and absent from JSON) when no source widened.
   */
  sourceExpandedCorrelationDistancesM?: (number | null)[];
  /**
   * Source rows searched.
   */
  sourceExpansionCount: number;
  targetCount: number;
  /**
   * [`Self::source_expanded_correlation_distances_m`] for the targets.
   */
  targetExpandedCorrelationDistancesM?: (number | null)[];
  /**
   * Out-edges examined, summed over every search of the request (see
   * `RouteOptions::max_visited_edge_count` for what one search is).
   */
  visitedEdgeCount: number;
  /**
   * What the request sent that was ignored, misspelled or deprecated.
   */
  warnings: Warning[];
}
export interface RouteMatrixCell {
  cost: number | null;
  distanceM: number | null;
  durationS: number | null;
  edgeIds: number[];
  failureReason: string | null;
  sourceIndex: number;
  status: RouteMatrixCellStatus;
  targetIndex: number;
}
export interface NearestResult {
  /**
   * The wire version of the result.
   */
  apiVersion: 1;
  /**
   * At most `k` targets, cheapest first (ties by target index): the `k`
   * cheapest reachable cells of the matrix between the source and every
   * target. Fewer when fewer targets are reachable.
   */
  hits: NearestHit[];
  /**
   * Targets with no road within the correlation radius.
   */
  noCandidateTargetIndexes: number[];
  /**
   * Matrix rows searched (a row's cells may be searched one by one).
   */
  rowCount: number;
  targetCount: number;
  /**
   * Out-edges examined, summed over every search.
   */
  visitedEdgeCount: number;
  /**
   * What the request sent that was ignored, misspelled or deprecated.
   */
  warnings: Warning[];
}
/**
 * One of the nearest targets: its matrix cell's path between the source
 * and the target, in the request's direction.
 */
export interface NearestHit {
  cost: number;
  distanceM: number;
  durationS: number;
  edgeIds: number[];
  targetIndex: number;
}
export interface OptimizeTripResult {
  /**
   * The wire version of the result.
   */
  apiVersion: 1;
  /**
   * The legs' route cost, summed.
   */
  cost: number;
  /**
   * The legs' distance, summed.
   */
  distanceM: number;
  /**
   * The legs' travel time, summed.
   */
  durationS: number;
  /**
   * One per pair of consecutive stops in `order`, and on a round trip
   * one more back to the first.
   */
  legs: TripLeg[];
  /**
   * Every stop's index once, in visiting order. A round trip's return to
   * the first is its last leg, not repeated here.
   */
  order: number[];
  /**
   * Matrix rows searched.
   */
  rowCount: number;
  stopCount: number;
  /**
   * Out-edges examined, summed over every search.
   */
  visitedEdgeCount: number;
  /**
   * What the request sent that was ignored, misspelled or deprecated.
   */
  warnings: Warning[];
}
/**
 * One leg of an optimised trip: the matrix cell between two consecutive
 * stops.
 */
export interface TripLeg {
  cost: number;
  distanceM: number;
  durationS: number;
  edgeIds: number[];
  fromIndex: number;
  toIndex: number;
}
export interface RouteIsochroneResult {
  /**
   * The wire version of the result.
   */
  apiVersion: 1;
  buckets: RouteIsochroneBucket[];
  origin: CorrelatedLocation;
  /**
   * Where each of the request's `origins` snapped, in order (origin 0 is
   * `origin`).
   */
  origins?: CorrelatedLocation[];
  /**
   * With the request's `polygons`, the polygon options as applied: the
   * grid's cell size, the spread and the denoise share.
   */
  polygons?: RouteIsochronePolygonOptions | null;
  settledNodeCount: number;
  /**
   * The search stopped at `max_expansion_edge_count` before exhausting the
   * largest contour: buckets and boundary fragments are incomplete (every
   * edge listed is reachable, but some reachable edges are missing).
   */
  truncated: boolean;
  visitedEdgeCount: number;
  /**
   * What the request sent that was ignored, misspelled or deprecated.
   */
  warnings: Warning[];
}
export interface RouteIsochroneBucket {
  boundaryFragments: RouteIsochroneBoundaryFragment[];
  contour: number;
  edgeIds: number[];
  /**
   * With `includeOrigins`, the origin that reaches each of `edge_ids`
   * first on this bucket's metric, parallel to it.
   */
  edgeOrigins?: number[];
  metric: RouteIsochroneMetric;
  /**
   * With `polygons`, the bucket drawn as a GeoJSON `MultiPolygon` (see
   * `RouteIsochronePolygonOptions`); empty when the bucket reaches
   * nothing.
   */
  polygon?: GeoJsonMultiPolygon | null;
}
export interface RouteIsochroneBoundaryFragment {
  /**
   * The edge the contour crosses: it is reached from `start` (at
   * `startFraction`, where the path's value is `startMetric`) to `end`
   * (at `endFraction`, where it reaches the contour, `endMetric`). In a
   * reverse isochrone `endFraction` is below `startFraction`.
   */
  edgeId: number;
  end: GeoPoint;
  endFraction: number;
  endMetric: number;
  /**
   * With `includeOrigins`, the origin whose path the fragment ends.
   */
  origin?: number | null;
  start: GeoPoint;
  startFraction: number;
  startMetric: number;
}
/**
 * A GeoJSON `MultiPolygon` geometry (RFC 7946): polygons of linear rings,
 * each closed (its last position repeats its first), the first ring of a
 * polygon its outer boundary (counterclockwise) and the others its holes
 * (clockwise), in `[longitude, latitude]` positions rounded to 6 decimals,
 * as [`GeoJsonLineString`]. No polygon at all is an empty `coordinates`.
 */
export interface GeoJsonMultiPolygon {
  coordinates: [number, number][][][];
  type: GeoJsonMultiPolygonType;
}
/**
 * An area isochrone's buckets (see [`RouteAreaIsochroneRequest`]). A road
 * wholly inside the area is in every bucket, at zero, and carries no
 * boundary fragment.
 */
export interface RouteAreaIsochroneResult {
  /**
   * The wire version of the result.
   */
  apiVersion: 1;
  /**
   * How many directed edges the profile may use have a stretch inside the
   * area (the expansion's seeds).
   */
  areaEdgeCount: number;
  buckets: RouteIsochroneBucket[];
  polygons?: RouteIsochronePolygonOptions | null;
  settledNodeCount: number;
  truncated: boolean;
  visitedEdgeCount: number;
  /**
   * What the request sent that was ignored, misspelled or deprecated.
   */
  warnings: Warning[];
}
/**
 * Where a point snaps, best candidate first.
 */
export interface SnapResult {
  /**
   * The wire version of the result.
   */
  apiVersion: 1;
  candidates: CorrelatedLocation[];
  mode: CorrelationMode;
  /**
   * Edges within reach that the profile, layer or preferences ruled out.
   */
  rejectedCandidateCount: number;
  /**
   * What the request sent that was ignored, misspelled or deprecated.
   */
  warnings: Warning[];
}
export interface MapMatchResult {
  /**
   * Other endings of the match (another candidate of its last matched
   * sample) with a different edge sequence, cheapest first.
   */
  alternatives: MapMatchAlternative[];
  /**
   * The wire version of the result.
   */
  apiVersion: 1;
  /**
   * The sub-paths' edge ids, concatenated (connected within each
   * sub-path, not across breaks).
   */
  matchedEdgeIds: number[];
  matchedSampleCount: number;
  rejectedSampleCount: number;
  rejectedSamples: RejectedTraceSample[];
  sampleCount: number;
  samples: MatchedTraceSample[];
  subPaths: MapMatchSubPath[];
  /**
   * The match's negative log-likelihood (emissions, transitions, skipped
   * outliers and breaks).
   */
  totalCost: number;
  /**
   * What the request sent that was ignored, misspelled or deprecated.
   */
  warnings: Warning[];
}
export interface MapMatchAlternative {
  costDelta: number;
  matchedEdgeIds: number[];
  matchedSampleCount: number;
  rank: number;
  totalCost: number;
}
export interface RejectedTraceSample {
  candidateLimit: number;
  maxCorrelationDistanceMeters: number;
  rawPosition: GeoPoint;
  /**
   * `no_candidates` (no accessible edge within the radius) or `outlier`
   * (skipped by the match).
   */
  reason: string;
  sampleIndex: number;
}
export interface MatchedTraceSample {
  /**
   * `1 - distance / search radius`, as the correlator reports it.
   */
  confidence: number;
  distanceMeters: number;
  /**
   * With `attributes`: the index of the sample's edge in its sub-path's
   * `edges` (and `edge_ids`).
   */
  edgeIndex?: number | null;
  fractionAlongEdge: number;
  headingDeltaDegrees?: number | null;
  matchedEdgeId: number;
  /**
   * With `attributes`: the speed the trace moved at from the sub-path's
   * previous matched sample, along the path, over the time between their
   * timestamps (m/s); none for a sub-path's first sample or without both
   * timestamps.
   */
  observedSpeedMps?: number | null;
  rawPosition: GeoPoint;
  sampleIndex: number;
  /**
   * The sample's emission likelihood: 1 on the road along its heading,
   * `score_breakdown.distance_score * score_breakdown.heading_score`.
   */
  score: number;
  /**
   * The emission's factors: `distance_score` (Gaussian in distance) and
   * `heading_score` (1 without a usable heading); `total_score` is their
   * product and the correlator's other terms are 0.
   */
  scoreBreakdown: CorrelationScoreBreakdown;
  snappedPosition: GeoPoint;
  /**
   * Index of the sample's sub-path in `MapMatchResult::sub_paths`.
   */
  subPathIndex: number;
}
/**
 * One connected stretch of the match, between trace breaks.
 */
export interface MapMatchSubPath {
  /**
   * Why the trace broke before this sub-path: `time_gap`,
   * `distance_jump` or `no_transition` (none for the first).
   */
  breakReason?: string | null;
  distanceMeters: number;
  /**
   * With `attributes`: the sum of `edges`' durations and junction delays
   * (s).
   */
  durationS?: number | null;
  /**
   * Traversed directed edges in order, from the first matched sample's
   * edge to the last's; consecutive edges connect.
   */
  edgeIds: number[];
  /**
   * With `attributes`: each of `edge_ids`' road attributes, the first and
   * last clipped to the matched positions, costed with the profile's
   * default options (durations are expected ones, not the trace's).
   */
  edges?: RouteEdgeAttribution[];
  firstSampleIndex: number;
  /**
   * The path's geometry from the first matched position to the last.
   */
  geometry: GeoPoint[];
  lastSampleIndex: number;
  matchedSampleCount: number;
}
/**
 * The package edges a geometry covers ([`crate::RoutingEngine::project`]).
 */
export interface RouteOverlayGeometryProjection {
  /**
   * The wire version of the result.
   */
  apiVersion: 1;
  confidenceBasisPoints: number;
  edgeIds: number[];
  edgeRanges: RouteEdgeRange[];
  insideEdgeCount: number;
  intersectingEdgeCount: number;
  nearEdgeCount: number;
  partialEdgeRangeCount: number;
  /**
   * What the request sent that was ignored, misspelled or deprecated.
   */
  warnings: Warning[];
}
