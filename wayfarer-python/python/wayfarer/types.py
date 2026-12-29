"""TypedDicts of Wayfarer's requests and results.

Generated from the JSON Schemas in the repository's ``schema/`` directory by
``wayfarer-python/scripts/generate_types.py``; do not edit by hand.

Each schema's root type is here under its Rust name (``RouteWorkflowRequest``)
and under the schema file's name (``RouteRequest`` for
``route-request.json``). Keys are camelCase and enum values snake_case, as on
the wire. Fields the schema does not require are ``NotRequired``; the engine
fills in their defaults.
"""

# ruff: noqa: E501
# No `from __future__ import annotations`: TypedDict reads Required and
# NotRequired at run time (`__required_keys__`) only from evaluated
# annotations, so names defined further down are quoted instead.
import sys
from typing import Any, Literal, Union

if sys.version_info >= (3, 11):
    from typing import NotRequired, Required, TypedDict
else:  # pragma: no cover
    from typing_extensions import NotRequired, Required, TypedDict

__all__ = [
    "AdrTunnelCode",
    "AreaIsochroneRequest",
    "AreaIsochroneResult",
    "AttributeGroups",
    "BicycleOptions",
    "BicycleType",
    "CandidateAccess",
    "CellEffort",
    "CompileProgress",
    "CompileRequest",
    "CompileResult",
    "CompileStage",
    "ContainerReport",
    "ContainerSpec",
    "CorrelatedLocation",
    "CorrelationMode",
    "CorrelationRejectReason",
    "CorrelationRoadClassPreference",
    "CorrelationScoreBreakdown",
    "CorrelationSide",
    "CoverageRequest",
    "CoverageResult",
    "CoveredEdge",
    "CriticalityAutoCandidates",
    "CriticalityBounds",
    "CriticalityCandidateSource",
    "CriticalityCandidates",
    "CriticalityFeature",
    "CriticalityGeometry",
    "CriticalityImpact",
    "CriticalityMode",
    "CriticalityRank",
    "CriticalityRequest",
    "CriticalityResult",
    "CriticalityStop",
    "CriticalityWorkflowRequest",
    "CriticalityWorkflowResult",
    "DirectRouteLeg",
    "DistanceRing",
    "EdgeEffort",
    "EdgeProbability",
    "EffortArea",
    "EffortAreaVariant0",
    "EffortAreaVariant1",
    "EffortAreaVariant2Variant0",
    "EffortAreaVariant2Variant1",
    "EffortCoverage",
    "ElevationReport",
    "GeoJsonLineString",
    "GeoJsonLineStringType",
    "GeoJsonMultiPolygon",
    "GeoJsonMultiPolygonType",
    "GeoPoint",
    "GeometryFormat",
    "HazmatClass",
    "IsochroneRequest",
    "IsochroneResult",
    "LegResult",
    "LikelyRoute",
    "MapMatchAlternative",
    "MapMatchOptions",
    "MapMatchRequest",
    "MapMatchResult",
    "MapMatchSubPath",
    "MatchedTraceSample",
    "MatrixRequest",
    "MatrixResult",
    "MemoryProfile",
    "MobilityProfile",
    "NamedPoint",
    "NavigationInput",
    "NavigationPositionSample",
    "NavigationProgress",
    "NavigationProgressOptions",
    "NavigationSample",
    "NearestDirection",
    "NearestHit",
    "NearestRequest",
    "NearestResult",
    "NetworkConnectivitySummary",
    "NetworkExportFileRequest",
    "NetworkExportFormat",
    "NetworkExportRequest",
    "NetworkExportResult",
    "NetworkExportSummary",
    "NetworkLayer",
    "NetworkLayerSummary",
    "OptimizeTripRequest",
    "OptimizeTripResult",
    "OverlaySet",
    "PaceModel",
    "PaceSource",
    "PaceSourceVariant0",
    "PaceSourceVariant1",
    "PaceTimePercentiles",
    "PaceTrailFactors",
    "PackageBuildReport",
    "PersonFactors",
    "PersonPercentile",
    "PreferredRoadSide",
    "ProbabilityMap",
    "ProjectRequest",
    "ProjectResult",
    "RasterBand",
    "RasterFacility",
    "RasterGrid",
    "RasterOffRoadApplied",
    "RasterOffRoadModel",
    "RasterOffRoadOptions",
    "RasterSampleFormat",
    "RasterTimeUnit",
    "RasterTimings",
    "ReachArea",
    "ReachPace",
    "ReachRequest",
    "ReachResult",
    "RejectedCorrelationCandidate",
    "RejectedTraceSample",
    "RoadType",
    "RouteAccessConfidence",
    "RouteAccessPricing",
    "RouteAccessQualifier",
    "RouteAccessStretch",
    "RouteAccessTruncation",
    "RouteAlternative",
    "RouteAlternativeLabel",
    "RouteAlternativePolicy",
    "RouteAlternatives",
    "RouteAlternativesVariant1",
    "RouteAreaIsochroneRequest",
    "RouteAreaIsochroneResult",
    "RouteCorridorEdge",
    "RouteCostBreakdown",
    "RouteCostDriverKind",
    "RouteCostDriverSummary",
    "RouteCostSummary",
    "RouteCostingOptions",
    "RouteDiagnostics",
    "RouteDynamicEndpointKind",
    "RouteDynamicOverlay",
    "RouteDynamicOverlayDiagnostics",
    "RouteDynamicSplitEdgeRange",
    "RouteDynamicVirtualEdge",
    "RouteDynamicVirtualEdgeKind",
    "RouteEdgeAttribution",
    "RouteEdgeAvoidanceRange",
    "RouteEdgeCostMultiplierRange",
    "RouteEdgeRange",
    "RouteEdgeSpeedOverrideRange",
    "RouteElevation",
    "RouteEndpointOptions",
    "RouteExplanation",
    "RouteExplanationKind",
    "RouteExplanationKindVariant1",
    "RouteExplanationSeverity",
    "RouteGuidanceQualityFlag",
    "RouteIsochroneBoundaryFragment",
    "RouteIsochroneBucket",
    "RouteIsochroneContour",
    "RouteIsochroneDirection",
    "RouteIsochroneMetric",
    "RouteIsochroneOrder",
    "RouteIsochroneOrigin",
    "RouteIsochronePolygonOptions",
    "RouteIsochroneRequest",
    "RouteIsochroneResult",
    "RouteLane",
    "RouteLaneIndication",
    "RouteLastVoicePrompt",
    "RouteLeg",
    "RouteLegChoice",
    "RouteLegChoiceReason",
    "RouteLegMode",
    "RouteLegTime",
    "RouteLegTotals",
    "RouteLocation",
    "RouteLocationMatch",
    "RouteManeuver",
    "RouteManeuverKind",
    "RouteMatrixCell",
    "RouteMatrixCellStatus",
    "RouteMatrixRequest",
    "RouteMatrixResult",
    "RouteNavigationInput",
    "RouteNavigationProgress",
    "RouteNavigationProgressOptions",
    "RouteNavigationSnapCandidate",
    "RouteNavigationSnapCandidateReason",
    "RouteNavigationSnapCandidateStatus",
    "RouteNavigationSnapDiagnostics",
    "RouteNavigationStatus",
    "RouteOffNetworkOptions",
    "RouteOffNetworkSummary",
    "RouteOptions",
    "RouteOverlay",
    "RouteOverlayDiagnostics",
    "RouteOverlayGeometryKind",
    "RouteOverlayGeometryProjection",
    "RouteOverlayPolicy",
    "RouteOverlaySet",
    "RouteOverlaySetBinding",
    "RouteOverlaySetEdge",
    "RouteOverlaySetGeometry",
    "RouteOverlaySetItem",
    "RouteOverlaySetItemKind",
    "RouteOverlaySetPackage",
    "RouteOverlaySource",
    "RouteOverlayUse",
    "RouteOverlayWindows",
    "RoutePolicySummary",
    "RouteQualifiedAccess",
    "RouteRecostSummary",
    "RouteRequest",
    "RouteResult",
    "RouteResultPart",
    "RouteSarOptions",
    "RouteSarPolicy",
    "RouteSarRelaxations",
    "RouteSarReport",
    "RouteSarUse",
    "RouteSarUseTotal",
    "RouteSegment",
    "RouteSegmentShape",
    "RouteSegmentSummary",
    "RouteSegmentVariant0",
    "RouteSegmentVariant1",
    "RouteShapeDynamicOverlay",
    "RouteShapeDynamicOverlayKind",
    "RouteShapeQualityFlag",
    "RouteShapeSegment",
    "RouteSpeedPreference",
    "RouteSpeedSource",
    "RouteStatus",
    "RouteSummaryDiagnostics",
    "RouteTarget",
    "RouteTargetVariant0",
    "RouteTargetVariant1",
    "RouteVoicePrompt",
    "RouteVoicePromptOptions",
    "RouteVoicePromptStage",
    "RouteWorkflowMobilityInput",
    "RouteWorkflowMobilityProvenance",
    "RouteWorkflowOverlayProvenance",
    "RouteWorkflowRequest",
    "RouteWorkflowResult",
    "RoutingSourceId",
    "SarBarriers",
    "SarConditional",
    "SarCoverageRequest",
    "SarCoverageResult",
    "SarLegalAccess",
    "SarMotorBlocking",
    "SarOffNetwork",
    "SarReachRequest",
    "SarReachResult",
    "SarRelaxationKind",
    "SarTeam",
    "SarTeamsRequest",
    "SarTeamsResult",
    "SarTurnRestrictions",
    "SarUnknownWidth",
    "SarVehicleOnPaths",
    "SarWrongWay",
    "SarZone",
    "SarZoneKind",
    "ScenarioBase",
    "ScenarioBaseVariant0",
    "ScenarioBaseVariant1",
    "ScenarioBaseVariant2",
    "ScenarioCell",
    "ScenarioFacility",
    "ScenarioIsochroneContour",
    "ScenarioIsochroneResult",
    "ScenarioKind",
    "ScenarioMatrixResult",
    "ScenarioMatrixSummary",
    "ScenarioNearestRequest",
    "ScenarioNearestResult",
    "ScenarioNearestSummary",
    "ScenarioPlace",
    "ScenarioPointOfInterest",
    "ScenarioRequest",
    "ScenarioResult",
    "ScenarioStatus",
    "ScenarioTravel",
    "ScenarioWorkflowRequest",
    "ScenarioWorkflowResult",
    "SearchEffort",
    "SearchSegment",
    "SegmentCoverage",
    "SegmentPlan",
    "SnapRequest",
    "SnapResult",
    "Stopping",
    "StoredPotential",
    "StoredPotentialSet",
    "StoredPotentials",
    "StoredTurnMetrics",
    "TeamArrival",
    "TeamAssignment",
    "TeamPace",
    "TeamPlanRequest",
    "TeamPlanResult",
    "TeamTerritory",
    "TeamTrack",
    "TrackCoverage",
    "TrafficDirection",
    "TrafficSpeedGeometry",
    "TrafficSpeedRule",
    "TrafficSpeeds",
    "TrafficTimeBand",
    "TravelTimeRasterRequest",
    "TravelTimeRasterSummary",
    "TraversalDirection",
    "TripEnd",
    "TripLeg",
    "TripMetric",
    "TripStart",
    "TruckOptions",
    "Warning",
    "WarningCode",
]


AdrTunnelCode = Literal["B", "C", "D", "E"]


class BicycleOptions(TypedDict, total=False):
    """The bicycle profile's request options."""
    bicycleType: NotRequired["BicycleType"]
    cyclingSpeedKph: NotRequired[Union[float, None]]
    maxGradePct: NotRequired[Union[float, None]]
    useHills: NotRequired[float]
    useRoads: NotRequired[float]


BicycleType = Literal["road", "hybrid", "city", "mountain"]


class GeoPoint(TypedDict, total=False):
    lat: Required[float]
    lng: Required[float]


HazmatClass = Literal["explosive", "flammable", "gas", "general", "water"]


MobilityProfile = Literal["default", "wheeled", "tracked", "emergency", "on_foot", "legged", "bicycle", "truck"]


RoadType = Literal["motorway", "primary", "secondary", "tertiary", "residential", "track", "path", "other"]


class RouteAlternativePolicy(TypedDict, total=False):
    maxCostRatio: NotRequired[float]
    maxSharedEdgeRatio: NotRequired[float]
    minimumWarningDifference: NotRequired[int]
    requestedAlternativeCount: NotRequired[int]


class RouteCostingOptions(TypedDict, total=False):
    allowFord: NotRequired[bool]
    avoidAccessRestricted: NotRequired[float]
    avoidDestinationOnly: NotRequired[float]
    avoidFerries: NotRequired[float]
    avoidGates: NotRequired[float]
    avoidMotorways: NotRequired[float]
    avoidPaths: NotRequired[float]
    avoidTolls: NotRequired[float]
    avoidTracks: NotRequired[float]
    bicycle: NotRequired["BicycleOptions"]
    conditionalRestrictionEvalAtMs: NotRequired[Union[int, None]]
    emergencyOverrideStrength: NotRequired[float]
    fixedSpeedKph: NotRequired[Union[float, None]]
    preferKnownRouteRefs: NotRequired[float]
    preferPaved: NotRequired[float]
    speedPreference: NotRequired["RouteSpeedPreference"]
    topSpeedKph: NotRequired[Union[float, None]]
    truck: NotRequired["TruckOptions"]


RouteDynamicEndpointKind = Literal["origin", "destination"]


class RouteDynamicOverlay(TypedDict, total=False):
    diagnostics: NotRequired["RouteDynamicOverlayDiagnostics"]
    splitEdgeRanges: NotRequired[list["RouteDynamicSplitEdgeRange"]]
    virtualEdges: NotRequired[list["RouteDynamicVirtualEdge"]]


class RouteDynamicOverlayDiagnostics(TypedDict, total=False):
    crossCountryConnectorCount: NotRequired[int]
    endpointConnectorCount: Required[int]
    fullBlockedEdgeCount: Required[int]
    partialSplitEdgeCount: Required[int]
    rejectedConnectorCount: NotRequired[int]
    roadBypassConnectorCount: Required[int]
    splitEdgeCount: Required[int]
    virtualConnectorCount: Required[int]


class RouteDynamicSplitEdgeRange(TypedDict, total=False):
    blockedRanges: NotRequired[list["RouteEdgeRange"]]
    edgeId: Required[int]
    usableRanges: NotRequired[list["RouteEdgeRange"]]


class RouteDynamicVirtualEdge(TypedDict, total=False):
    connectorId: Required[str]
    connectorType: Required["RouteDynamicVirtualEdgeKind"]
    cost: Required[float]
    distanceM: Required[float]
    edgeId: Required[int]
    geometry: NotRequired[list["GeoPoint"]]
    provenance: NotRequired[str]
    sourceChunkIds: NotRequired[list[str]]
    sourceEdgeId: NotRequired[Union[int, None]]
    sourceEndpoint: NotRequired[Union["RouteDynamicEndpointKind", None]]
    sourceFraction: NotRequired[Union[float, None]]
    sourcePoint: NotRequired[Union["GeoPoint", None]]
    targetEdgeId: NotRequired[Union[int, None]]
    targetEndpoint: NotRequired[Union["RouteDynamicEndpointKind", None]]
    targetFraction: NotRequired[Union[float, None]]
    targetPoint: NotRequired[Union["GeoPoint", None]]


RouteDynamicVirtualEdgeKind = Literal["endpoint", "road_entry", "road_to_road_bypass", "cross_country"]


class RouteEdgeAvoidanceRange(TypedDict, total=False):
    edgeId: Required[int]
    endFraction: Required[float]
    startFraction: Required[float]


class RouteEdgeCostMultiplierRange(TypedDict, total=False):
    edgeId: Required[int]
    endFraction: Required[float]
    multiplier: Required[float]
    startFraction: Required[float]


class RouteEdgeRange(TypedDict, total=False):
    edgeId: Required[int]
    endFraction: Required[float]
    startFraction: Required[float]


class RouteEdgeSpeedOverrideRange(TypedDict, total=False):
    """A speed override (km/h) on a stretch of an edge
    (`RouteOptions::edge_speed_override_ranges`).
    """
    edgeId: Required[int]
    endFraction: Required[float]
    speedKph: Required[float]
    startFraction: Required[float]


class RouteIsochroneContour(TypedDict, total=False):
    contour: Required[float]
    metric: Required["RouteIsochroneMetric"]


RouteIsochroneDirection = Literal["forward", "reverse"]


RouteIsochroneMetric = Literal["cost", "time_seconds", "distance_m"]


RouteIsochroneOrder = Literal["cost", "time"]


class RouteIsochronePolygonOptions(TypedDict, total=False):
    """How an isochrone draws its buckets as polygons (see
    `RouteIsochroneRequest::polygons`). The polygon is drawn on a square grid
    over the reached roads: a grid node is inside when it lies within
    `spread_m` of a reached road, where on a boundary fragment the spread
    shrinks to what remains of the contour at the profile's off-road pace
    (metres for a distance contour), down to nothing where the fragment ends.
    Rings follow the grid (marching squares), so the polygon is exact only to
    about a cell; they never touch, before or after rounding. The bucket's `edgeIds` and boundary fragments stay the
    exact answer; the polygon is a function of them and the package's road
    shapes. Every value is optional; the result's `polygons` echoes the
    values used.
    """
    denoise: NotRequired[Union[float, None]]
    resolutionM: NotRequired[Union[float, None]]
    spreadM: NotRequired[Union[float, None]]


class RouteOffNetworkOptions(TypedDict, total=False):
    """Costed off-network access legs on a request (`RouteOptions::off_network`).
    Every field is optional: `"offNetwork": {}` turns access legs on with the
    profile's defaults.
    """
    costFactor: NotRequired[Union[float, None]]
    maxCandidates: NotRequired[Union[int, None]]
    maxRadiusM: NotRequired[Union[float, None]]
    paceMps: NotRequired[Union[float, None]]


class RouteOptions(TypedDict, total=False):
    alternatives: NotRequired["RouteAlternativePolicy"]
    avoidedEdgeIds: NotRequired[list[int]]
    avoidedEdgeRanges: NotRequired[list["RouteEdgeAvoidanceRange"]]
    blockedEdgeIds: NotRequired[list[int]]
    blockedEdgeRanges: NotRequired[list["RouteEdgeRange"]]
    candidateLimit: NotRequired[int]
    costing: NotRequired["RouteCostingOptions"]
    dynamicOverlay: NotRequired[Union["RouteDynamicOverlay", None]]
    edgeCostMultiplierRanges: NotRequired[list["RouteEdgeCostMultiplierRange"]]
    edgeCostMultipliers: NotRequired[dict[str, float]]
    edgeSpeedOverrideRanges: NotRequired[list["RouteEdgeSpeedOverrideRange"]]
    edgeSpeedOverrides: NotRequired[dict[str, float]]
    language: NotRequired[Union[str, None]]
    maxCorrelationDistanceM: NotRequired[int]
    maxVisitedEdgeCount: NotRequired[Union[int, None]]
    offNetwork: NotRequired[Union["RouteOffNetworkOptions", None]]
    openedEdgeIds: NotRequired[list[int]]
    sar: NotRequired[Union["RouteSarOptions", None]]
    utcOffsetS: NotRequired[Union[int, None]]
    warningEdgeIds: NotRequired[list[int]]
    warningEdgeRanges: NotRequired[list["RouteEdgeRange"]]


class RouteOverlay(TypedDict, total=False):
    costMultiplier: NotRequired[Union[float, None]]
    edges: NotRequired[list["RouteEdgeRange"]]
    geometryKind: Required["RouteOverlayGeometryKind"]
    points: Required[list["GeoPoint"]]
    policy: Required["RouteOverlayPolicy"]
    profiles: NotRequired[list["MobilityProfile"]]
    projectionDistanceM: Required[int]
    source: NotRequired[Union["RouteOverlaySource", None]]
    speedKph: NotRequired[Union[float, None]]
    validFromMs: NotRequired[Union[int, None]]
    validToMs: NotRequired[Union[int, None]]


RouteOverlayGeometryKind = Literal["point", "line", "polygon"]


RouteOverlayPolicy = Literal["no_go", "slow_go", "warning", "discount", "open"]


class RouteOverlaySource(TypedDict, total=False):
    """Where an overlay came from, when it came from an overlay set."""
    author: NotRequired[Union[str, None]]
    itemId: Required[str]
    itemVersion: Required[int]
    setId: Required[str]
    setVersion: Required[int]


class RouteSarOptions(TypedDict, total=False):
    """The SAR option of a request (`RouteOptions::sar`). An absent relaxation
    is not relaxed. JSON names are snake_case with camelCase aliases.
    """
    relaxations: NotRequired["RouteSarRelaxations"]


class RouteSarRelaxations(TypedDict, total=False):
    """The relaxations of a SAR request, each absent unless named."""
    barriers: NotRequired[Union["SarBarriers", None]]
    conditional: NotRequired[Union["SarConditional", None]]
    legalAccess: NotRequired[Union["SarLegalAccess", None]]
    offNetwork: NotRequired[Union["SarOffNetwork", None]]
    turnRestrictions: NotRequired[Union["SarTurnRestrictions", None]]
    vehicleOnPaths: NotRequired[Union["SarVehicleOnPaths", None]]
    wrongWay: NotRequired[Union["SarWrongWay", None]]


RouteSpeedPreference = Literal["posted_or_inferred", "posted", "inferred", "free_flow", "constrained", "road_type_default"]


class SarBarriers(TypedDict, total=False):
    """R4."""
    gateS: NotRequired[float]
    lockedGateS: NotRequired[float]
    motorBlocking: NotRequired["SarMotorBlocking"]


class SarConditional(TypedDict, total=False):
    """R6: `ignore` (default true when the relaxation is named)."""
    ignore: NotRequired[bool]


class SarLegalAccess(TypedDict, total=False):
    """R1. `military` is relaxed only when listed; `private` or `customers`
    lift the destination-only confinement of the whole request (see
    `lifts_destination_only`).
    """
    factor: NotRequired[float]
    values: NotRequired[list[str]]


SarMotorBlocking = Literal["impassable", "foot_only"]


class SarOffNetwork(TypedDict, total=False):
    """R7."""
    costed: NotRequired[bool]
    maxLegM: NotRequired[float]


class SarTurnRestrictions(TypedDict, total=False):
    """R3: each violated simple or complex restriction costs `penalty_s`."""
    penaltyS: NotRequired[float]


SarUnknownWidth = Literal["deny", "allow"]


class SarVehicleOnPaths(TypedDict, total=False):
    """R5."""
    classes: NotRequired[list[str]]
    factor: NotRequired[float]
    minWidthM: NotRequired[float]
    unknownWidth: NotRequired["SarUnknownWidth"]


class SarWrongWay(TypedDict, total=False):
    """R2."""
    entryS: NotRequired[float]
    factor: NotRequired[float]


TrafficDirection = Literal["both", "forward", "backward"]


class TrafficSpeedGeometry(TypedDict, total=False):
    """A rule's area or line (see [`TrafficSpeedRule::geometry`])."""
    kind: Required["RouteOverlayGeometryKind"]
    points: Required[list["GeoPoint"]]
    projectionDistanceM: NotRequired[int]


class TrafficSpeedRule(TypedDict, total=False):
    """One rule: which edges, what speed, and when."""
    direction: NotRequired["TrafficDirection"]
    edgeIds: NotRequired[list[int]]
    factor: NotRequired[Union[float, None]]
    geometry: NotRequired[Union["TrafficSpeedGeometry", None]]
    highways: NotRequired[list[str]]
    id: NotRequired[Union[str, None]]
    osmWayIds: NotRequired[list[int]]
    profiles: NotRequired[list["MobilityProfile"]]
    roadClasses: NotRequired[list["RoadType"]]
    speedKph: NotRequired[Union[float, None]]
    times: NotRequired[list["TrafficTimeBand"]]


class TrafficSpeeds(TypedDict, total=False):
    """A traffic speeds document (see the [module docs](self))."""
    datasetHash: NotRequired[Union[str, None]]
    format: NotRequired[Union[str, None]]
    formatVersion: NotRequired[Union[int, None]]
    name: NotRequired[Union[str, None]]
    rules: Required[list["TrafficSpeedRule"]]


class TrafficTimeBand(TypedDict, total=False):
    """A weekly time band in the package's local time (see the
    [module docs](self)).
    """
    days: NotRequired[Union[str, None]]
    end: Required[str]
    start: Required[str]


class TruckOptions(TypedDict, total=False):
    """The truck profile's request options: the vehicle's dimensions, weights
    and load. The defaults are a 40 t articulated lorry.
    """
    adrTunnelCode: NotRequired[Union["AdrTunnelCode", None]]
    axleLoadT: NotRequired[float]
    hazmat: NotRequired[list["HazmatClass"]]
    heightM: NotRequired[float]
    lengthM: NotRequired[float]
    maxGradePct: NotRequired[Union[float, None]]
    powerKw: NotRequired[float]
    weightT: NotRequired[float]
    widthM: NotRequired[float]


class RouteAreaIsochroneRequest(TypedDict, total=False):
    """An isochrone whose origin is an area (polygon reachability): every road
    with a stretch inside the polygon starts at zero, so the buckets say how
    far one gets from anywhere in the area (`forward`) or, with `reverse`,
    how soon one reaches the area from anywhere (how fast any team can reach
    a search area). A road is covered at no cost over its stretch inside;
    forward, it is left from where its last stretch inside ends, and in
    reverse it is arrived at up to where its first stretch inside starts.
    Every other field means what it does on [`RouteIsochroneRequest`].
    """
    apiVersion: NotRequired[Literal[1]]
    area: Required[list["GeoPoint"]]
    contours: Required[list["RouteIsochroneContour"]]
    departureAtMs: NotRequired[Union[int, None]]
    direction: NotRequired["RouteIsochroneDirection"]
    includeEdgeIds: NotRequired[bool]
    maxExpansionEdgeCount: NotRequired[Union[int, None]]
    options: NotRequired["RouteOptions"]
    order: NotRequired["RouteIsochroneOrder"]
    overlays: NotRequired[list["RouteOverlay"]]
    polygons: NotRequired[Union["RouteIsochronePolygonOptions", None]]
    profile: Required["MobilityProfile"]
    trafficSpeeds: NotRequired[Union["TrafficSpeeds", None]]


class GeoJsonMultiPolygon(TypedDict, total=False):
    """A GeoJSON `MultiPolygon` geometry (RFC 7946): polygons of linear rings,
    each closed (its last position repeats its first), the first ring of a
    polygon its outer boundary (counterclockwise) and the others its holes
    (clockwise), in `[longitude, latitude]` positions rounded to 6 decimals,
    as [`GeoJsonLineString`]. No polygon at all is an empty `coordinates`.
    """
    coordinates: Required[list[list[list[list[float]]]]]
    type: Required["GeoJsonMultiPolygonType"]


GeoJsonMultiPolygonType = Literal["MultiPolygon"]


class RouteIsochroneBoundaryFragment(TypedDict, total=False):
    edgeId: Required[int]
    end: Required["GeoPoint"]
    endFraction: Required[float]
    endMetric: Required[float]
    origin: NotRequired[Union[int, None]]
    start: Required["GeoPoint"]
    startFraction: Required[float]
    startMetric: Required[float]


class RouteIsochroneBucket(TypedDict, total=False):
    boundaryFragments: Required[list["RouteIsochroneBoundaryFragment"]]
    contour: Required[float]
    edgeIds: Required[list[int]]
    edgeOrigins: NotRequired[list[int]]
    metric: Required["RouteIsochroneMetric"]
    polygon: NotRequired[Union["GeoJsonMultiPolygon", None]]


class Warning(TypedDict, total=False):
    """Something in a request that was accepted but should change."""
    code: Required["WarningCode"]
    message: Required[str]
    path: Required[str]


WarningCode = Literal["unknown_key", "alias", "deprecated"]


class RouteAreaIsochroneResult(TypedDict, total=False):
    """An area isochrone's buckets (see [`RouteAreaIsochroneRequest`]). A road
    wholly inside the area is in every bucket, at zero, and carries no
    boundary fragment.
    """
    apiVersion: Required[Literal[1]]
    areaEdgeCount: Required[int]
    buckets: Required[list["RouteIsochroneBucket"]]
    polygons: NotRequired[Union["RouteIsochronePolygonOptions", None]]
    settledNodeCount: Required[int]
    truncated: Required[bool]
    visitedEdgeCount: Required[int]
    warnings: Required[list["Warning"]]


CompileStage = Literal["prepare_input", "collect_roads", "index_nodes", "finalize_graph", "build_package", "cch_order", "write_package"]


class CompileProgress(TypedDict, total=False):
    """One progress report, for every stage alike. Reports arrive in stage order;
    within a stage `stage_fraction` never decreases, and `overall` never
    decreases over a compile. The last report of a successful compile is
    [`CompileStage::WritePackage`] at fraction 1 (`overall` 1).
    """
    apiVersion: Required[Literal[1]]
    message: Required[Union[str, None]]
    overall: Required[float]
    stage: Required["CompileStage"]
    stageFraction: Required[Union[float, None]]
    warnings: Required[list["Warning"]]


AttributeGroups = list[Literal["bicycle", "truck", "road_flags", "lane_connectivity", "elevation", "all", "none"]]


class ContainerSpec(TypedDict, total=False):
    """A container compile ([`CompileRequest::container`]): one container of a
    bundle (`docs/design/format-3.md`, section 6), cut by a container map or
    by a band along a border.
    """
    bandM: NotRequired[Union[int, None]]
    boundary: NotRequired[Union[str, None]]
    bundleId: NotRequired[Union[str, None]]
    container: NotRequired[Union[int, None]]
    frozenCut: NotRequired[Union[str, None]]
    haloM: NotRequired[int]
    map: NotRequired[Union[str, None]]
    neighbourId: NotRequired[Union[str, None]]
    regionId: NotRequired[Union[str, None]]


MemoryProfile = Literal["standard", "low"]


StoredPotential = Union["StoredPotentialSet", "MobilityProfile"]


StoredPotentialSet = Literal["topology", "all"]


StoredPotentials = list["StoredPotential"]


StoredTurnMetrics = list["MobilityProfile"]


class CompileRequest(TypedDict, total=False):
    """What to compile, where to, and how. The JSON form (camelCase, unknown
    fields rejected) is what the `wayfarer compile --request` command and the
    C ABI take:
    """
    additionalInputs: NotRequired[list[str]]
    apiVersion: NotRequired[Literal[1]]
    attributeGroups: NotRequired["AttributeGroups"]
    clip: NotRequired[Union[str, None]]
    container: NotRequired[Union["ContainerSpec", None]]
    country: NotRequired[Union[str, None]]
    graphId: NotRequired[Union[str, None]]
    input: Required[str]
    memory: NotRequired["MemoryProfile"]
    output: Required[str]
    profiles: NotRequired[Union[list["MobilityProfile"], None]]
    scratchDir: NotRequired[Union[str, None]]
    storedPotentials: NotRequired[Union["StoredPotentials", None]]
    storedTurnMetrics: NotRequired["StoredTurnMetrics"]
    terrain: NotRequired[Union[str, None]]
    threads: NotRequired[Union[int, None]]
    timeZone: NotRequired[Union[str, None]]


class ContainerReport(TypedDict, total=False):
    """What a container cut made ([`ContainerOptions`])."""
    bandNodeCount: Required[int]
    cutMs: Required[int]
    cutPairCount: Required[int]
    exceptionNodeCount: Required[int]
    frozenUnresolvedCount: Required[int]
    nearestNodeCount: Required[int]
    neighbourCount: Required[int]
    ownedNodeCount: Required[int]
    portalBoundColumns: Required[int]
    portalBoundsMs: Required[int]
    portalEdgesEntering: Required[int]
    portalEdgesLeaving: Required[int]
    stubNodeCount: Required[int]
    unmatchedPortalCount: Required[int]


class ElevationReport(TypedDict, total=False):
    """What the `elevation` group stored."""
    byteLen: Required[int]
    ms: Required[int]
    sampleCount: Required[int]
    terrainBlockCount: Required[int]
    terrainHash: Required[str]
    totalClimbM: Required[int]
    unknownCount: Required[int]


class PackageBuildReport(TypedDict, total=False):
    """What the package build made: counts of what it stored and its timings."""
    assembleMs: Required[int]
    barrierNodeCount: Required[int]
    byteLen: Required[int]
    cchOrderMs: Required[int]
    complexRestrictionCount: Required[int]
    container: NotRequired[Union["ContainerReport", None]]
    costTupleCount: Required[int]
    edgeCount: Required[int]
    elevation: NotRequired[Union["ElevationReport", None]]
    heuristicCostPerM: Required[list[list[Any]]]
    loneEdgeCount: Required[int]
    modeMaskExceptionCount: Required[int]
    nodeCount: Required[int]
    nodeInexactCount: Required[int]
    packedEdges: Required[bool]
    requestByteLen: Required[int]
    requestMs: Required[int]
    requestOpposingExceptionCount: Required[int]
    sarPathEdgeCountByWidth: Required[list[int]]
    shapeByteLen: Required[int]
    shapeExplicitCount: Required[int]
    shapeInexactCount: Required[int]
    shapePointCount: Required[int]
    sharedInfoCount: Required[int]
    simpleRestrictionCount: Required[int]
    skippedRestrictionCount: Required[int]
    skippedSimpleMissingToEdge: Required[int]
    storedPotentialsByteLen: Required[int]
    storedPotentialsMs: Required[int]
    storedTurnMetricsByteLen: Required[int]
    storedTurnMetricsMs: Required[int]
    tierExceptionCount: Required[int]
    totalMs: Required[int]
    wayIdWideCount: Required[int]


class CompileResult(TypedDict, total=False):
    """The package a compile wrote. Later releases may add fields."""
    apiVersion: Required[Literal[1]]
    byteLen: Required[int]
    contentHash: Required[str]
    costingModelVersion: Required[int]
    country: Required[Union[str, None]]
    datasetHash: Required[str]
    edgeCount: Required[int]
    formatVersion: Required[int]
    graphId: Required[str]
    inputWarnings: NotRequired[list[str]]
    nodeCount: Required[int]
    package: Required[str]
    report: Required["PackageBuildReport"]
    timeZone: NotRequired[Union[str, None]]
    warnings: Required[list["Warning"]]


class CriticalityAutoCandidates(TypedDict, total=False):
    """Candidates found in the package: every way inside `bbox` with one of
    `kinds`.
    """
    bbox: Required["CriticalityBounds"]
    kinds: NotRequired[list["CriticalityFeature"]]


class CriticalityBounds(TypedDict, total=False):
    """A latitude/longitude box."""
    maxLat: Required[float]
    maxLng: Required[float]
    minLat: Required[float]
    minLng: Required[float]


class CriticalityCandidates(TypedDict, total=False):
    """The road segments a scan closes, one candidate at a time. Candidates are
    numbered in this order: `edges`, then `osmWayIds`, then `geometries`, then
    what `auto` finds.
    """
    auto: NotRequired[Union["CriticalityAutoCandidates", None]]
    bothDirections: NotRequired[bool]
    edges: NotRequired[list[int]]
    geometries: NotRequired[list["CriticalityGeometry"]]
    osmWayIds: NotRequired[list[int]]


CriticalityFeature = Literal["bridge", "tunnel", "ford"]


class CriticalityGeometry(TypedDict, total=False):
    """A candidate given as geometry."""
    geometryKind: Required["RouteOverlayGeometryKind"]
    id: NotRequired[Union[str, None]]
    points: Required[list["GeoPoint"]]
    projectionDistanceM: Required[int]


CriticalityRank = Literal["cut_off", "total_extra_time", "worst_extra_time"]


NearestDirection = Literal["from_source", "to_source"]


class RouteOverlaySet(TypedDict, total=False):
    author: NotRequired[Union[str, None]]
    contentHash: NotRequired[Union[str, None]]
    createdAtMs: NotRequired[Union[int, None]]
    format: Required[str]
    formatVersion: Required[int]
    items: NotRequired[list["RouteOverlaySetItem"]]
    package: NotRequired[Union["RouteOverlaySetPackage", None]]
    setId: Required[str]
    version: Required[int]


class RouteOverlaySetEdge(TypedDict, total=False):
    edgeId: Required[int]
    endFraction: NotRequired[float]
    startFraction: NotRequired[float]


class RouteOverlaySetGeometry(TypedDict, total=False):
    kind: Required["RouteOverlayGeometryKind"]
    points: Required[list[list[float]]]
    projectionDistanceM: NotRequired[int]


class RouteOverlaySetItem(TypedDict, total=False):
    author: NotRequired[Union[str, None]]
    costMultiplier: NotRequired[Union[float, None]]
    deleted: NotRequired[bool]
    edges: NotRequired[list["RouteOverlaySetEdge"]]
    geometry: NotRequired[Union["RouteOverlaySetGeometry", None]]
    itemId: Required[str]
    kind: NotRequired[Union["RouteOverlaySetItemKind", None]]
    note: NotRequired[Union[str, None]]
    profiles: NotRequired[list["MobilityProfile"]]
    provenance: NotRequired[Union[str, None]]
    speedKph: NotRequired[Union[float, None]]
    validFromMs: NotRequired[Union[int, None]]
    validToMs: NotRequired[Union[int, None]]
    version: Required[int]


RouteOverlaySetItemKind = Literal["block", "slow", "warn", "discount", "open"]


class RouteOverlaySetPackage(TypedDict, total=False):
    datasetHash: Required[str]
    formatVersion: NotRequired[Union[int, None]]
    graphId: NotRequired[Union[str, None]]


class CriticalityWorkflowRequest(TypedDict, total=False):
    """A criticality scan with overlay sets ([`scan_criticality`]): the engine's
    request at the top level of the JSON, plus `overlaySets`.
    """
    apiVersion: NotRequired[Literal[1]]
    candidates: Required["CriticalityCandidates"]
    departureAtMs: NotRequired[Union[int, None]]
    destinations: NotRequired[list["GeoPoint"]]
    direction: NotRequired["NearestDirection"]
    facilities: NotRequired[list["GeoPoint"]]
    includeGeometry: NotRequired[bool]
    limit: NotRequired[Union[int, None]]
    maxCandidates: NotRequired[Union[int, None]]
    minChangeS: NotRequired[Union[float, None]]
    options: NotRequired["RouteOptions"]
    origins: NotRequired[list["GeoPoint"]]
    overlaySets: NotRequired[list["RouteOverlaySet"]]
    overlays: NotRequired[list["RouteOverlay"]]
    places: NotRequired[list["GeoPoint"]]
    profile: Required["MobilityProfile"]
    rankBy: NotRequired["CriticalityRank"]
    skipUnaffectedPairs: NotRequired[bool]
    timeBudgetMs: NotRequired[Union[int, None]]


CriticalityCandidateSource = Literal["edge", "osm_way", "geometry", "bridge", "tunnel", "ford"]


class CriticalityImpact(TypedDict, total=False):
    """What closing one candidate costs the trips."""
    affectedPairCount: Required[int]
    candidateIndex: Required[int]
    changedPairCount: Required[int]
    cutOffPairCount: Required[int]
    edgeIds: Required[list[int]]
    facilityChangedCount: Required[int]
    geometry: NotRequired[list[list["GeoPoint"]]]
    id: NotRequired[Union[str, None]]
    name: NotRequired[Union[str, None]]
    osmWayId: NotRequired[Union[int, None]]
    rank: Required[int]
    source: Required["CriticalityCandidateSource"]
    totalExtraDistanceM: Required[float]
    totalExtraS: Required[float]
    worstExtraS: Required[float]


CriticalityMode = Literal["matrix", "nearest"]


CriticalityStop = Literal["time_budget", "cancelled", "deadline_exceeded"]


class RouteOverlaySetBinding(TypedDict, total=False):
    """How a set's items reached a workflow (`RouteWorkflowResult::overlay_sets`)."""
    author: Required[Union[str, None]]
    boundItemCount: Required[int]
    boundToPackage: Required[bool]
    reprojectedItemCount: Required[int]
    setId: Required[str]
    setVersion: Required[int]
    skippedItemIds: Required[list[str]]
    tombstoneCount: Required[int]


class CriticalityWorkflowResult(TypedDict, total=False):
    """The engine's criticality result (its fields at the top level of the
    JSON) with how each overlay set reached it.
    """
    apiVersion: Required[Literal[1]]
    candidateCount: Required[int]
    candidates: Required[list["CriticalityImpact"]]
    complete: Required[bool]
    evaluatedCandidateCount: Required[int]
    mode: Required["CriticalityMode"]
    overlaySets: Required[list["RouteOverlaySetBinding"]]
    pairCount: Required[int]
    reachablePairCount: Required[int]
    recomputedCellCount: Required[int]
    skippedPairCount: Required[int]
    stopped: NotRequired[Union["CriticalityStop", None]]
    unevaluatedCandidateIndexes: NotRequired[list[int]]
    warnings: Required[list["Warning"]]


class RouteIsochroneOrigin(TypedDict, total=False):
    """One more origin of a multi-origin isochrone (see
    `RouteIsochroneRequest::origins`).
    """
    point: Required["GeoPoint"]
    startOffsetS: NotRequired[Union[float, None]]


class RouteIsochroneRequest(TypedDict, total=False):
    apiVersion: NotRequired[Literal[1]]
    contours: Required[list["RouteIsochroneContour"]]
    departureAtMs: NotRequired[Union[int, None]]
    direction: NotRequired["RouteIsochroneDirection"]
    includeEdgeIds: NotRequired[bool]
    includeOrigins: NotRequired[bool]
    maxExpansionEdgeCount: NotRequired[Union[int, None]]
    options: NotRequired["RouteOptions"]
    order: NotRequired["RouteIsochroneOrder"]
    origin: Required["GeoPoint"]
    origins: NotRequired[list["RouteIsochroneOrigin"]]
    overlays: NotRequired[list["RouteOverlay"]]
    polygons: NotRequired[Union["RouteIsochronePolygonOptions", None]]
    profile: Required["MobilityProfile"]
    trafficSpeeds: NotRequired[Union["TrafficSpeeds", None]]


class CandidateAccess(TypedDict, total=False):
    """The costed access stretch of one correlation candidate: from the
    requested `point` to the candidate's snap point: a straight line, its
    length the candidate's `distance_m`, priced at `cost_factor · d / pace`,
    unless the Rust-only `priced` holds a price and path found by the caller
    (a terrain search, `docs/design/portals.md`).
    """
    costFactor: Required[float]
    paceMps: Required[float]
    point: Required["GeoPoint"]


class CorrelatedLocation(TypedDict, total=False):
    access: NotRequired[Union["CandidateAccess", None]]
    componentSize: Required[Union[int, None]]
    confidence: Required[float]
    distanceM: Required[float]
    edgeId: Required[int]
    fractionAlongEdge: Required[float]
    headingDeg: Required[Union[int, None]]
    headingDeltaDeg: Required[Union[int, None]]
    inboundReachEdgeCount: Required[Union[int, None]]
    layer: Required[Union[int, None]]
    level: Required[Union[str, None]]
    opposingEdgeId: Required[Union[int, None]]
    outboundReachEdgeCount: Required[Union[int, None]]
    roadGroupKey: Required[Union[str, None]]
    sameRoadCandidateCount: Required[int]
    score: Required[float]
    scoreBreakdown: Required["CorrelationScoreBreakdown"]
    sharedEdgeInfoId: Required[int]
    side: Required["CorrelationSide"]
    snappedPoint: Required["GeoPoint"]
    sourceNodeId: Required[int]
    targetNodeId: Required[int]


class CorrelationScoreBreakdown(TypedDict, total=False):
    accessScore: Required[float]
    candidateTypeScore: Required[float]
    componentScore: Required[float]
    distanceScore: Required[float]
    headingScore: Required[float]
    layerScore: Required[float]
    levelScore: Required[float]
    reachScore: Required[float]
    roadClassScore: Required[float]
    sideScore: Required[float]
    totalScore: Required[float]


CorrelationSide = Literal["left", "right", "on_edge", "unknown"]


class RouteIsochroneResult(TypedDict, total=False):
    apiVersion: NotRequired[Literal[1]]
    buckets: Required[list["RouteIsochroneBucket"]]
    origin: Required["CorrelatedLocation"]
    origins: NotRequired[list["CorrelatedLocation"]]
    polygons: NotRequired[Union["RouteIsochronePolygonOptions", None]]
    settledNodeCount: Required[int]
    truncated: Required[bool]
    visitedEdgeCount: Required[int]
    warnings: NotRequired[list["Warning"]]


class MapMatchOptions(TypedDict, total=False):
    """Map-matching parameters. Fields missing from JSON take their defaults."""
    alternativeCount: NotRequired[int]
    attributes: NotRequired[bool]
    backtrackPenalty: NotRequired[float]
    betaM: NotRequired[float]
    breakageDistanceM: NotRequired[float]
    candidateLimit: NotRequired[int]
    gpsSigmaM: NotRequired[float]
    headingWeight: NotRequired[float]
    maxConsecutiveOutliers: NotRequired[int]
    maxCorrelationDistanceM: NotRequired[int]
    maxSpeedMps: NotRequired[float]
    maxTimeGapS: NotRequired[float]
    outlierCost: NotRequired[float]
    routeDistanceFactor: NotRequired[float]
    routeDistanceSlackM: NotRequired[float]
    transitionWeight: NotRequired[float]
    useReportedAccuracy: NotRequired[bool]


class NavigationPositionSample(TypedDict, total=False):
    accuracyMeters: NotRequired[Union[float, None]]
    headingDegrees: NotRequired[Union[float, None]]
    position: Required["GeoPoint"]
    provider: NotRequired[Union[str, None]]
    sampledAtMs: NotRequired[Union[int, None]]
    speedMetersPerSecond: NotRequired[Union[float, None]]


class MapMatchRequest(TypedDict, total=False):
    """A trace to match onto the road network ([`RoutingEngine::map_match`])."""
    apiVersion: NotRequired[Literal[1]]
    options: NotRequired["MapMatchOptions"]
    profile: Required["MobilityProfile"]
    samples: Required[list["NavigationPositionSample"]]


class MapMatchAlternative(TypedDict, total=False):
    costDelta: Required[float]
    matchedEdgeIds: Required[list[int]]
    matchedSampleCount: Required[int]
    rank: Required[int]
    totalCost: Required[float]


class MapMatchSubPath(TypedDict, total=False):
    """One connected stretch of the match, between trace breaks."""
    breakReason: NotRequired[Union[str, None]]
    distanceMeters: Required[float]
    durationS: NotRequired[Union[float, None]]
    edgeIds: Required[list[int]]
    edges: NotRequired[list["RouteEdgeAttribution"]]
    firstSampleIndex: Required[int]
    geometry: Required[list["GeoPoint"]]
    lastSampleIndex: Required[int]
    matchedSampleCount: Required[int]


class MatchedTraceSample(TypedDict, total=False):
    confidence: Required[float]
    distanceMeters: Required[float]
    edgeIndex: NotRequired[Union[int, None]]
    fractionAlongEdge: Required[float]
    headingDeltaDegrees: NotRequired[Union[int, None]]
    matchedEdgeId: Required[int]
    observedSpeedMps: NotRequired[Union[float, None]]
    rawPosition: Required["GeoPoint"]
    sampleIndex: Required[int]
    score: Required[float]
    scoreBreakdown: Required["CorrelationScoreBreakdown"]
    snappedPosition: Required["GeoPoint"]
    subPathIndex: Required[int]


class RejectedTraceSample(TypedDict, total=False):
    candidateLimit: Required[int]
    maxCorrelationDistanceMeters: Required[int]
    rawPosition: Required["GeoPoint"]
    reason: Required[str]
    sampleIndex: Required[int]


class RouteCostBreakdown(TypedDict, total=False):
    accessRestrictionPenalty: Required[float]
    avoidedEdgePenalty: Required[float]
    baseDistanceCost: Required[float]
    bridgeTunnelFactor: Required[float]
    destinationOnlyPenalty: Required[float]
    ferryPenalty: Required[float]
    fordFactor: Required[float]
    gatePenalty: Required[float]
    overlayMultiplier: Required[float]
    profileTimeFactor: Required[float]
    roadTypeFactor: Required[float]
    routeRefFactor: Required[float]
    sarFactor: Required[float]
    smoothnessFactor: Required[float]
    speedTimeS: Required[float]
    surfaceFactor: Required[float]
    tollPenalty: Required[float]
    totalCost: Required[float]
    tracktypeFactor: Required[float]
    turnPenalty: Required[float]


class RouteEdgeAttribution(TypedDict, total=False):
    adminCountryId: Required[Union[str, None]]
    adminRegionId: Required[Union[str, None]]
    conditionalRestrictions: Required[list[str]]
    constrainedSpeedKph: Required[Union[float, None]]
    costBreakdown: NotRequired["RouteCostBreakdown"]
    destination: Required[Union[str, None]]
    destinationRef: Required[Union[str, None]]
    destinationStreet: Required[Union[str, None]]
    distanceM: Required[float]
    durationS: Required[float]
    edgeId: Required[int]
    freeFlowSpeedKph: Required[Union[float, None]]
    hasFord: Required[bool]
    hasGate: Required[bool]
    hasWarningOverlay: Required[bool]
    inclinePercent: NotRequired[Union[int, None]]
    inferredSpeedKph: Required[Union[int, None]]
    isAccessRestricted: Required[bool]
    isBridge: Required[bool]
    isDestinationOnly: Required[bool]
    isFerry: Required[bool]
    isLink: Required[bool]
    isRoundabout: Required[bool]
    isToll: Required[bool]
    isTunnel: Required[bool]
    junctionBranchAnglesDeg: NotRequired[list[int]]
    junctionDelayS: Required[float]
    junctionIncomingEdgeCount: Required[int]
    junctionJoiningAnglesDeg: NotRequired[list[int]]
    junctionOutgoingEdgeCount: Required[int]
    junctionRef: Required[Union[str, None]]
    laneConnectivityAvailable: Required[bool]
    laneCount: Required[Union[int, None]]
    lanes: Required[Union[str, None]]
    layer: Required[Union[int, None]]
    level: Required[Union[str, None]]
    maxspeedKph: Required[Union[float, None]]
    name: Required[Union[str, None]]
    opposingEdgeId: Required[Union[int, None]]
    osmWayId: NotRequired[Union[int, None]]
    refName: Required[Union[str, None]]
    roadType: Required["RoadType"]
    roundaboutExitCount: Required[int]
    routeRefs: Required[list[str]]
    sharedEdgeInfoId: Required[int]
    smoothness: Required[Union[str, None]]
    speedSource: NotRequired[Union["RouteSpeedSource", None]]
    speedSourceProvenance: Required[Union[str, None]]
    surface: Required[Union[str, None]]
    timezoneId: Required[Union[str, None]]
    tracktype: Required[Union[str, None]]
    traversalDirection: Required["TraversalDirection"]
    turnLanes: Required[Union[str, None]]
    turnLanesBackward: Required[Union[str, None]]
    turnLanesForward: Required[Union[str, None]]
    warningRanges: Required[list["RouteEdgeRange"]]


RouteSpeedSource = Literal["posted", "inferred", "free_flow", "constrained", "conditional", "fixed", "default"]


TraversalDirection = Literal["forward", "backward"]


class MapMatchResult(TypedDict, total=False):
    alternatives: Required[list["MapMatchAlternative"]]
    apiVersion: Required[Literal[1]]
    matchedEdgeIds: Required[list[int]]
    matchedSampleCount: Required[int]
    rejectedSampleCount: Required[int]
    rejectedSamples: Required[list["RejectedTraceSample"]]
    sampleCount: Required[int]
    samples: Required[list["MatchedTraceSample"]]
    subPaths: Required[list["MapMatchSubPath"]]
    totalCost: Required[float]
    warnings: Required[list["Warning"]]


class RouteMatrixRequest(TypedDict, total=False):
    apiVersion: NotRequired[Literal[1]]
    departureAtMs: NotRequired[Union[int, None]]
    includeEdgeIds: NotRequired[bool]
    maxDistanceM: NotRequired[Union[float, None]]
    maxDurationS: NotRequired[Union[float, None]]
    options: NotRequired["RouteOptions"]
    overlays: NotRequired[list["RouteOverlay"]]
    profile: Required["MobilityProfile"]
    sources: Required[list["GeoPoint"]]
    targets: Required[list["GeoPoint"]]
    trafficSpeeds: NotRequired[Union["TrafficSpeeds", None]]


class RouteMatrixCell(TypedDict, total=False):
    cost: Required[Union[float, None]]
    distanceM: Required[Union[float, None]]
    durationS: Required[Union[float, None]]
    edgeIds: Required[list[int]]
    failureReason: Required[Union[str, None]]
    sourceIndex: Required[int]
    status: Required["RouteMatrixCellStatus"]
    targetIndex: Required[int]


RouteMatrixCellStatus = Literal["reachable", "unreachable", "no_candidate", "failed"]


class RouteMatrixResult(TypedDict, total=False):
    apiVersion: Required[Literal[1]]
    cells: Required[list["RouteMatrixCell"]]
    settledNodeCount: Required[int]
    sourceCount: Required[int]
    sourceExpandedCorrelationDistancesM: NotRequired[list[Union[int, None]]]
    sourceExpansionCount: Required[int]
    targetCount: Required[int]
    targetExpandedCorrelationDistancesM: NotRequired[list[Union[int, None]]]
    visitedEdgeCount: Required[int]
    warnings: Required[list["Warning"]]


RouteGuidanceQualityFlag = Literal["missing_road_name", "inferred_heading", "complex_junction", "weak_maneuver_classification", "combined_short_connector", "overlay_warning_on_clipped_shape", "ssvg_connector"]


class RouteLane(TypedDict, total=False):
    """One lane of the road approaching a maneuver's junction."""
    indications: Required[list["RouteLaneIndication"]]
    valid: Required[bool]


RouteLaneIndication = Literal["through", "slight_left", "left", "sharp_left", "slight_right", "right", "sharp_right", "reverse", "merge_to_left", "merge_to_right", "none"]


class RouteManeuver(TypedDict, total=False):
    alertInstruction: NotRequired[Union[str, None]]
    bearingDeg: NotRequired[Union[int, None]]
    beginShapeIndex: Required[int]
    branchText: NotRequired[Union[str, None]]
    cardinalDirection: NotRequired[Union[str, None]]
    conciseInstruction: NotRequired[str]
    distanceM: Required[float]
    durationS: Required[float]
    endShapeIndex: Required[int]
    instruction: Required[str]
    instructionKey: NotRequired[str]
    instructionParameters: NotRequired[dict[str, str]]
    kind: Required["RouteManeuverKind"]
    laneCount: NotRequired[Union[int, None]]
    lanes: NotRequired[list["RouteLane"]]
    legIndex: NotRequired[Union[int, None]]
    postTransitionInstruction: NotRequired[Union[str, None]]
    preTransitionInstruction: NotRequired[Union[str, None]]
    qualityFlags: NotRequired[list["RouteGuidanceQualityFlag"]]
    roadName: NotRequired[Union[str, None]]
    roadRefs: NotRequired[list[str]]
    roundaboutExitNumber: NotRequired[Union[int, None]]
    signText: NotRequired[Union[str, None]]
    turnAngleDeg: NotRequired[Union[int, None]]


RouteManeuverKind = Literal["start", "continue", "keep", "fork", "merge", "roundabout", "turn", "u_turn", "hazard", "destination", "waypoint"]


class RouteShapeDynamicOverlay(TypedDict, total=False):
    connectorId: NotRequired[Union[str, None]]
    connectorType: NotRequired[Union["RouteDynamicVirtualEdgeKind", None]]
    cost: NotRequired[Union[float, None]]
    distanceMeters: NotRequired[Union[float, None]]
    durationSeconds: NotRequired[Union[float, None]]
    kind: Required["RouteShapeDynamicOverlayKind"]
    sourceChunkIds: NotRequired[list[str]]
    sourceEdgeId: NotRequired[Union[int, None]]
    sourceEndpoint: NotRequired[Union["RouteDynamicEndpointKind", None]]
    sourceFraction: NotRequired[Union[float, None]]
    sourcePoint: NotRequired[Union["GeoPoint", None]]
    targetEdgeId: NotRequired[Union[int, None]]
    targetEndpoint: NotRequired[Union["RouteDynamicEndpointKind", None]]
    targetFraction: NotRequired[Union[float, None]]
    targetPoint: NotRequired[Union["GeoPoint", None]]


RouteShapeDynamicOverlayKind = Literal["partial_edge_fragment", "endpoint_connector", "road_entry_connector", "road_to_road_bypass_connector", "cross_country_connector", "access_leg"]


RouteShapeQualityFlag = Literal["clipped_origin_edge", "clipped_destination_edge", "waypoint_split", "duplicated_edge_suppressed", "shape_fallback_used", "same_edge_direct", "ssvg_partial_edge_split", "ssvg_connector", "waypoint_gap", "off_network_access"]


class RouteShapeSegment(TypedDict, total=False):
    beginShapeIndex: Required[int]
    dynamicOverlay: NotRequired[Union["RouteShapeDynamicOverlay", None]]
    edgeId: Required[int]
    endFraction: Required[float]
    endShapeIndex: Required[int]
    qualityFlags: NotRequired[list["RouteShapeQualityFlag"]]
    startFraction: Required[float]


class RouteNavigationInput(TypedDict, total=False):
    """What navigation follows: a route's geometry, maneuvers and shape
    segments (`from_route`), or a route from elsewhere (`new` and the
    `with_*` setters).
    """
    distanceMeters: NotRequired[Union[float, None]]
    durationSeconds: NotRequired[Union[float, None]]
    geometry: NotRequired[list["GeoPoint"]]
    maneuvers: NotRequired[list["RouteManeuver"]]
    polyline6: NotRequired[Union[str, None]]
    shapeSegmentDurationsSeconds: NotRequired[list[float]]
    shapeSegmentSpeedLimitsKph: NotRequired[list[Union[float, None]]]
    shapeSegments: NotRequired[list["RouteShapeSegment"]]


class RouteVoicePromptOptions(TypedDict, total=False):
    """When voice prompts are due. Each stage's distance to the maneuver is the
    speed times its seconds: the sample's own speed, or without one the
    route's expected speed there. A stage of 0 seconds is left out.
    """
    earlySeconds: NotRequired[float]
    gapSeconds: NotRequired[float]
    maxEarlyDistanceMeters: NotRequired[float]
    minNowDistanceMeters: NotRequired[float]
    nearSeconds: NotRequired[float]
    nowSeconds: NotRequired[float]


class RouteNavigationProgressOptions(TypedDict, total=False):
    approachingManeuverDistanceMeters: NotRequired[float]
    arrivalThresholdMeters: NotRequired[float]
    offRouteSustainMs: NotRequired[int]
    offRouteSustainSamples: NotRequired[int]
    offRouteThresholdMeters: NotRequired[float]
    voicePrompts: NotRequired["RouteVoicePromptOptions"]


class RouteLastVoicePrompt(TypedDict, total=False):
    """The last prompt given on a route and where, which each progress takes
    from the one before so that no prompt is given twice.
    """
    maneuverIndex: Required[int]
    routeFraction: Required[float]
    stage: Required["RouteVoicePromptStage"]


class RouteNavigationSnapCandidate(TypedDict, total=False):
    beginShapeIndex: Required[int]
    distanceAlongRouteMeters: Required[float]
    distanceMeters: Required[float]
    distanceScore: Required[float]
    edgeId: NotRequired[Union[int, None]]
    endShapeIndex: Required[int]
    headingDeltaDegrees: NotRequired[Union[int, None]]
    headingScore: Required[float]
    reason: Required["RouteNavigationSnapCandidateReason"]
    segmentIndex: Required[int]
    snappedPosition: Required["GeoPoint"]
    status: Required["RouteNavigationSnapCandidateStatus"]
    totalScore: Required[float]


RouteNavigationSnapCandidateReason = Literal["outside_progress_window", "weaker_heading_alignment", "farther_from_sample", "nearest_route_shape_segment", "within_progress_window"]


RouteNavigationSnapCandidateStatus = Literal["accepted", "rejected"]


class RouteNavigationSnapDiagnostics(TypedDict, total=False):
    acceptedCandidate: Required["RouteNavigationSnapCandidate"]
    candidateCount: Required[int]
    candidates: Required[list["RouteNavigationSnapCandidate"]]
    rejectedCandidateCount: Required[int]


RouteNavigationStatus = Literal["on_route", "approaching_maneuver", "off_route_candidate", "off_route", "arrived"]


class RouteVoicePrompt(TypedDict, total=False):
    """A prompt to speak with this sample."""
    distanceMeters: Required[float]
    maneuverIndex: Required[int]
    stage: Required["RouteVoicePromptStage"]
    thenManeuverIndex: NotRequired[Union[int, None]]


RouteVoicePromptStage = Literal["early", "near", "now"]


class RouteNavigationProgress(TypedDict, total=False):
    activeDynamicOverlay: NotRequired[Union["RouteShapeDynamicOverlay", None]]
    activeEdgeId: NotRequired[Union[int, None]]
    activeSegmentIndex: NotRequired[Union[int, None]]
    activeShapeIndex: Required[int]
    apiVersion: Required[Literal[1]]
    arrived: Required[bool]
    crossTrackErrorMeters: Required[float]
    currentManeuverIndex: NotRequired[Union[int, None]]
    distanceAlongRouteMeters: Required[float]
    distanceRemainingMeters: Required[float]
    distanceToNextManeuverMeters: NotRequired[Union[float, None]]
    durationRemainingSeconds: Required[float]
    durationToNextManeuverSeconds: NotRequired[Union[float, None]]
    effectiveOffRouteThresholdMeters: Required[float]
    lastVoicePrompt: NotRequired[Union["RouteLastVoicePrompt", None]]
    lowAccuracy: Required[bool]
    nextManeuverIndex: NotRequired[Union[int, None]]
    offRouteCandidate: Required[bool]
    offRouteCandidateSampleCount: Required[int]
    offRouteCandidateSinceMs: NotRequired[Union[int, None]]
    positionProvider: NotRequired[Union[str, None]]
    rawPosition: Required["GeoPoint"]
    rerouteSuggested: Required[bool]
    routeFraction: Required[float]
    sampleAgeMs: NotRequired[Union[int, None]]
    snapDiagnostics: Required["RouteNavigationSnapDiagnostics"]
    snappedPosition: Required["GeoPoint"]
    speedLimitKph: NotRequired[Union[float, None]]
    status: Required["RouteNavigationStatus"]
    upcomingManeuverIndices: Required[list[int]]
    voicePrompt: NotRequired[Union["RouteVoicePrompt", None]]
    warnings: Required[list["Warning"]]


class NearestRequest(TypedDict, total=False):
    """The `k` targets cheapest to travel to from `source` (or from which to
    travel to it), by route cost ([`crate::RoutingEngine::nearest`]).
    """
    apiVersion: NotRequired[Literal[1]]
    departureAtMs: NotRequired[Union[int, None]]
    direction: NotRequired["NearestDirection"]
    includeEdgeIds: NotRequired[bool]
    k: Required[int]
    options: NotRequired["RouteOptions"]
    overlays: NotRequired[list["RouteOverlay"]]
    profile: Required["MobilityProfile"]
    source: Required["GeoPoint"]
    targets: Required[list["GeoPoint"]]
    trafficSpeeds: NotRequired[Union["TrafficSpeeds", None]]


class NearestHit(TypedDict, total=False):
    """One of the nearest targets: its matrix cell's path between the source
    and the target, in the request's direction.
    """
    cost: Required[float]
    distanceM: Required[float]
    durationS: Required[float]
    edgeIds: Required[list[int]]
    targetIndex: Required[int]


class NearestResult(TypedDict, total=False):
    apiVersion: Required[Literal[1]]
    hits: Required[list["NearestHit"]]
    noCandidateTargetIndexes: Required[list[int]]
    rowCount: Required[int]
    targetCount: Required[int]
    visitedEdgeCount: Required[int]
    warnings: Required[list["Warning"]]


NetworkExportFormat = Literal["geojson", "geojsonseq", "geojsonl", "csv"]


NetworkLayer = Literal["edges", "components", "unreachable", "restrictions"]


class NetworkExportFileRequest(TypedDict, total=False):
    """A network export to a file (the C ABI's `wayfarer_export_network`):
    the export request's fields and the path to write to. Several layers go
    to `path` with `-<layer>` added to its name each.
    """
    apiVersion: NotRequired[Literal[1]]
    bbox: NotRequired[Union[list[float], None]]
    costing: NotRequired["RouteCostingOptions"]
    format: NotRequired[Union["NetworkExportFormat", None]]
    layers: NotRequired[list["NetworkLayer"]]
    path: Required[str]
    profiles: NotRequired[list["MobilityProfile"]]


class NetworkConnectivitySummary(TypedDict, total=False):
    """A profile's connectivity in numbers."""
    componentCount: Required[int]
    mainComponentEdgeCount: Required[int]
    mainComponentNodeCount: Required[int]
    profile: Required["MobilityProfile"]
    unreachableEdgeCount: Required[int]
    usableEdgeCount: Required[int]


class NetworkLayerSummary(TypedDict, total=False):
    """One layer written."""
    featureCount: Required[int]
    layer: Required["NetworkLayer"]
    path: NotRequired[Union[str, None]]


class NetworkExportSummary(TypedDict, total=False):
    """What an export wrote."""
    apiVersion: Required[Literal[1]]
    connectivity: NotRequired[list["NetworkConnectivitySummary"]]
    elapsedMs: Required[float]
    format: Required["NetworkExportFormat"]
    layers: Required[list["NetworkLayerSummary"]]
    profiles: Required[list["MobilityProfile"]]
    warnings: Required[list["Warning"]]


TripEnd = Literal["last", "any", "return_to_start"]


TripMetric = Literal["cost", "time_seconds", "distance_m"]


TripStart = Literal["first", "any"]


class OptimizeTripRequest(TypedDict, total=False):
    """Stops to visit in the order that costs least
    ([`RoutingEngine::optimize_trip`]).
    """
    apiVersion: NotRequired[Literal[1]]
    departureAtMs: NotRequired[Union[int, None]]
    end: NotRequired["TripEnd"]
    includeEdgeIds: NotRequired[bool]
    metric: NotRequired["TripMetric"]
    options: NotRequired["RouteOptions"]
    overlays: NotRequired[list["RouteOverlay"]]
    profile: Required["MobilityProfile"]
    start: NotRequired["TripStart"]
    stops: Required[list["GeoPoint"]]
    trafficSpeeds: NotRequired[Union["TrafficSpeeds", None]]


class TripLeg(TypedDict, total=False):
    """One leg of an optimised trip: the matrix cell between two consecutive
    stops.
    """
    cost: Required[float]
    distanceM: Required[float]
    durationS: Required[float]
    edgeIds: Required[list[int]]
    fromIndex: Required[int]
    toIndex: Required[int]


class OptimizeTripResult(TypedDict, total=False):
    apiVersion: Required[Literal[1]]
    cost: Required[float]
    distanceM: Required[float]
    durationS: Required[float]
    legs: Required[list["TripLeg"]]
    order: Required[list[int]]
    rowCount: Required[int]
    stopCount: Required[int]
    visitedEdgeCount: Required[int]
    warnings: Required[list["Warning"]]


class ProjectRequest(TypedDict, total=False):
    """Geometry to project onto package edges ([`RoutingEngine::project`]), as a
    route's overlays are.
    """
    apiVersion: NotRequired[Literal[1]]
    geometryKind: Required["RouteOverlayGeometryKind"]
    points: Required[list["GeoPoint"]]
    projectionDistanceM: Required[int]


class RouteOverlayGeometryProjection(TypedDict, total=False):
    """The package edges a geometry covers ([`crate::RoutingEngine::project`])."""
    apiVersion: Required[Literal[1]]
    confidenceBasisPoints: Required[int]
    edgeIds: Required[list[int]]
    edgeRanges: Required[list["RouteEdgeRange"]]
    insideEdgeCount: Required[int]
    intersectingEdgeCount: Required[int]
    nearEdgeCount: Required[int]
    partialEdgeRangeCount: Required[int]
    warnings: Required[list["Warning"]]


CorrelationRoadClassPreference = Literal["motorway", "primary", "secondary", "tertiary", "residential", "track", "path", "other"]


GeometryFormat = Literal["points", "polyline6", "geojson"]


PreferredRoadSide = Literal["left", "right", "either"]


class RouteEndpointOptions(TypedDict, total=False):
    avoidPrivateAccess: NotRequired[bool]
    avoidServiceRoads: NotRequired[bool]
    avoidedRoadClasses: NotRequired[list["CorrelationRoadClassPreference"]]
    headingDeg: NotRequired[Union[int, None]]
    headingToleranceDeg: NotRequired[Union[int, None]]
    minComponentSize: NotRequired[Union[int, None]]
    minInboundReachEdgeCount: NotRequired[Union[int, None]]
    minOutboundReachEdgeCount: NotRequired[Union[int, None]]
    preferAnyRouteRef: NotRequired[bool]
    preferredLayer: NotRequired[Union[int, None]]
    preferredLevel: NotRequired[Union[str, None]]
    preferredRoadClasses: NotRequired[list["CorrelationRoadClassPreference"]]
    preferredRouteRefs: NotRequired[list[str]]
    preferredSide: NotRequired["PreferredRoadSide"]
    requireLayerMatch: NotRequired[bool]
    requireLevelMatch: NotRequired[bool]


RouteLegMode = Literal["routed", "direct", "auto"]


class RouteLocation(TypedDict, total=False):
    options: NotRequired["RouteEndpointOptions"]
    point: Required["GeoPoint"]


RouteResultPart = Literal["segments", "legs", "edgeAttributions", "costBreakdown", "shapeSegments", "recosts"]


class RouteWorkflowMobilityInput(TypedDict, total=False):
    """Portable, precompiled mobility influence."""
    blockedEdgeIds: NotRequired[list[int]]
    blockedEdgeRanges: NotRequired[list["RouteEdgeRange"]]
    dynamicOverlay: NotRequired[Union["RouteDynamicOverlay", None]]
    edgeCostMultiplierRanges: NotRequired[list["RouteEdgeCostMultiplierRange"]]
    edgeCostMultipliers: NotRequired[dict[str, float]]
    legDynamicOverlays: NotRequired[dict[str, "RouteDynamicOverlay"]]
    provenance: NotRequired["RouteWorkflowMobilityProvenance"]
    warningEdgeIds: NotRequired[list[int]]
    warningEdgeRanges: NotRequired[list["RouteEdgeRange"]]


class RouteWorkflowMobilityProvenance(TypedDict, total=False):
    connectorCount: NotRequired[int]
    connectorIds: NotRequired[list[str]]
    connectorSourceChunkIds: NotRequired[list[str]]
    crossCountryConnectorCount: NotRequired[int]
    crossCountryNoCoverage: NotRequired[bool]
    elevationModelVersion: NotRequired[Union[str, None]]
    endpointConnectorCount: NotRequired[int]
    impactTierCounts: NotRequired[dict[str, int]]
    modelVersions: NotRequired[list[str]]
    partialEdgeSplitCount: NotRequired[int]
    patchIds: NotRequired[list[str]]
    policyVersion: NotRequired[Union[str, None]]
    roadBypassConnectorCount: NotRequired[int]
    slopeApplied: NotRequired[bool]
    sourceIds: NotRequired[list[str]]


class RouteWorkflowOverlayProvenance(TypedDict, total=False):
    policyVersion: NotRequired[Union[str, None]]
    sourceIds: NotRequired[list[str]]


class RouteWorkflowRequest(TypedDict, total=False):
    """A route request to a routing source: the engine's request (its fields at
    the top level of the JSON) plus overlay sets and mobility input.
    """
    apiVersion: NotRequired[Literal[1]]
    departureAtMs: NotRequired[Union[int, None]]
    geometryFormat: NotRequired["GeometryFormat"]
    include: NotRequired[Union[list["RouteResultPart"], None]]
    legDeparturesAtMs: NotRequired[list[Union[int, None]]]
    legDynamicOverlays: NotRequired[dict[str, "RouteDynamicOverlay"]]
    legs: NotRequired[list["RouteLegMode"]]
    locations: Required[list["RouteLocation"]]
    mobility: NotRequired[Union["RouteWorkflowMobilityInput", None]]
    options: NotRequired["RouteOptions"]
    overlayProvenance: NotRequired["RouteWorkflowOverlayProvenance"]
    overlaySets: NotRequired[list["RouteOverlaySet"]]
    overlays: NotRequired[list["RouteOverlay"]]
    profile: Required["MobilityProfile"]
    trafficSpeeds: NotRequired[Union["TrafficSpeeds", None]]


CorrelationMode = Literal["indexed"]


CorrelationRejectReason = Literal["inaccessible_profile", "snap_unavailable", "beyond_max_distance", "heading_outside_tolerance", "below_min_component_size", "below_min_reach", "layer_mismatch", "level_mismatch", "access_crosses_barrier"]


class DirectRouteLeg(TypedDict, total=False):
    """A synthesized straight-line leg, shaped so a caller can merge it beside a
    graph-routed segment without special-casing the merge.
    """
    distanceM: Required[float]
    durationS: Required[float]
    geojson: NotRequired[Union["GeoJsonLineString", None]]
    geometry: Required[list["GeoPoint"]]
    maneuver: Required["RouteManeuver"]
    polyline6: NotRequired[Union[str, None]]


class GeoJsonLineString(TypedDict, total=False):
    """A GeoJSON `LineString` geometry (RFC 7946): `[longitude, latitude]`
    positions, rounded to 6 decimals.
    """
    coordinates: Required[list[list[float]]]
    type: Required["GeoJsonLineStringType"]


GeoJsonLineStringType = Literal["LineString"]


class LegResult(TypedDict, total=False):
    alternatives: Required[list["RouteAlternative"]]
    cost: Required[float]
    costSummary: Required["RouteCostSummary"]
    destination: Required["CorrelatedLocation"]
    diagnostics: Required["RouteDiagnostics"]
    distanceM: Required[float]
    durationS: Required[float]
    edgeIds: Required[list[int]]
    elevation: NotRequired[Union["RouteElevation", None]]
    geojson: NotRequired[Union["GeoJsonLineString", None]]
    geometry: Required[list["GeoPoint"]]
    legs: Required[list["RouteLeg"]]
    maneuvers: Required[list["RouteManeuver"]]
    offNetwork: NotRequired[Union["RouteOffNetworkSummary", None]]
    origin: Required["CorrelatedLocation"]
    policySummary: Required["RoutePolicySummary"]
    polyline6: NotRequired[Union[str, None]]
    qualifiedAccess: Required[list["RouteQualifiedAccess"]]
    recosts: Required[list["RouteRecostSummary"]]
    sar: NotRequired[Union["RouteSarReport", None]]
    status: Required["RouteStatus"]


class RejectedCorrelationCandidate(TypedDict, total=False):
    componentSize: Required[Union[int, None]]
    distanceMillimeters: Required[Union[int, None]]
    edgeId: Required[Union[int, None]]
    headingDeltaDeg: Required[Union[int, None]]
    inboundReachEdgeCount: Required[Union[int, None]]
    layer: Required[Union[int, None]]
    level: Required[Union[str, None]]
    outboundReachEdgeCount: Required[Union[int, None]]
    reason: Required["CorrelationRejectReason"]


class RouteAccessConfidence(TypedDict, total=False):
    """How far to trust a terrain stretch, over the posts its path crosses
    (`docs/design/incident-surface.md` section 7).
    """
    atEdge: Required[bool]
    layerPermille: Required[int]
    maxRisk: Required[int]
    meanCertainty: Required[int]
    minCertainty: Required[int]
    riskyPermille: Required[int]
    teamPermille: Required[int]


class RouteAccessPricing(TypedDict, total=False):
    """What the pricer of a stretch reports about it (portals:
    `docs/design/portals.md`).
    """
    confidence: NotRequired[Union["RouteAccessConfidence", None]]
    source: Required[str]
    surfaceHash: NotRequired[Union[str, None]]
    truncated: NotRequired[Union["RouteAccessTruncation", None]]


RouteAccessQualifier = Literal["destination", "permissive", "permit", "delivery", "private", "customers", "unrecorded"]


class RouteAccessStretch(TypedDict, total=False):
    """One costed access stretch of a route leg."""
    cost: Required[float]
    costFactor: Required[float]
    distanceM: Required[float]
    durationS: Required[float]
    edgeId: Required[int]
    fraction: Required[float]
    joinPoint: Required["GeoPoint"]
    paceMps: Required[float]
    point: Required["GeoPoint"]
    pricing: NotRequired[Union["RouteAccessPricing", None]]


class RouteAccessTruncation(TypedDict, total=False):
    """Candidates a pricer ranked but the endpoint did not keep. The search over
    the kept candidates is exact; a cut candidate could still have given a
    cheaper route if its key, less the worst kept key, is less than the road
    cost it would save.
    """
    bestCutKeyS: Required[float]
    cut: Required[int]
    worstKeptKeyS: Required[float]


class RouteAlternative(TypedDict, total=False):
    cost: Required[float]
    diagnostics: Required["RouteDiagnostics"]
    distanceM: Required[float]
    durationS: Required[float]
    edgeIds: Required[list[int]]
    geojson: NotRequired[Union["GeoJsonLineString", None]]
    geometry: Required[list["GeoPoint"]]
    label: Required["RouteAlternativeLabel"]
    legs: Required[list["RouteLeg"]]
    maneuvers: Required[list["RouteManeuver"]]
    polyline6: NotRequired[Union[str, None]]
    qualityReasons: Required[list[str]]
    qualityScore: Required[float]
    sharedEdgeRatio: Required[float]
    warningEdgeCount: Required[int]


RouteAlternativeLabel = Literal["alternative", "safer", "warning_bearing", "blocked_primary_fallback"]


class RouteAlternativesVariant1(TypedDict, total=False):
    computed: Required[list["RouteAlternative"]]


RouteAlternatives = Union[Literal["not_requested", "unavailable_for_multi_leg", "unavailable_for_direct_leg"], "RouteAlternativesVariant1"]


RouteCostDriverKind = Literal["profile_time", "road_type", "surface", "track_quality", "road_use", "overlay", "avoidance", "turns"]


class RouteCostDriverSummary(TypedDict, total=False):
    cost: Required[float]
    kind: Required["RouteCostDriverKind"]


class RouteCostSummary(TypedDict, total=False):
    attributedEdgeCount: Required[int]
    avoidedPenaltyCount: Required[int]
    conditionalRestrictionEdgeCount: Required[int]
    costedEdgeCount: Required[int]
    dominantDriver: Required[Union["RouteCostDriverSummary", None]]
    maxOverlayMultiplier: Required[float]
    maxProfileTimeFactor: Required[float]
    maxRoadUsePenalty: Required[float]
    overlayMultiplierCount: Required[int]
    profileTimePenaltyCount: Required[int]
    roadUsePenaltyCount: Required[int]
    totalCost: Required[float]
    turnPenaltyTotal: Required[float]


class RouteDiagnostics(TypedDict, total=False):
    acceptedAlternativeCount: Required[int]
    accessRestrictionPenaltyCount: Required[int]
    alternativeAttemptCount: Required[int]
    avoidedEdgeCount: Required[int]
    blockedEdgeCount: Required[int]
    correlationDurationNs: Required[int]
    correlationMode: Required["CorrelationMode"]
    destinationBestCandidateScoreBasisPoints: Required[Union[int, None]]
    destinationBestInboundReachEdgeCount: Required[Union[int, None]]
    destinationCandidateCount: Required[int]
    destinationExpandedCorrelationDistanceM: NotRequired[Union[int, None]]
    destinationOnlyPenaltyCount: Required[int]
    destinationOnlyRelaxedRetryCount: Required[int]
    destinationRejectedCandidateCount: Required[int]
    destinationRejectedCandidates: Required[list["RejectedCorrelationCandidate"]]
    destinationRelaxedCorrelationRetryCount: Required[int]
    ferryPenaltyCount: Required[int]
    finalPathEdgeCount: Required[int]
    fordPenaltyCount: Required[int]
    forwardVisitedEdgeCount: Required[int]
    gatePenaltyCount: Required[int]
    inaccessibleEdgeCount: Required[int]
    normalEdgeExpandedCount: Required[int]
    originBestCandidateScoreBasisPoints: Required[Union[int, None]]
    originBestOutboundReachEdgeCount: Required[Union[int, None]]
    originCandidateCount: Required[int]
    originExpandedCorrelationDistanceM: NotRequired[Union[int, None]]
    originRejectedCandidateCount: Required[int]
    originRejectedCandidates: Required[list["RejectedCorrelationCandidate"]]
    originRelaxedCorrelationRetryCount: Required[int]
    overlayMultiplierCount: Required[int]
    rejectedAlternativeCostRatioCount: Required[int]
    rejectedAlternativeDuplicateCount: Required[int]
    rejectedAlternativeSearchFailedCount: Required[int]
    rejectedAlternativeSharedEdgeCount: Required[int]
    rejectedAlternativeWarningDifferenceCount: Required[int]
    rejectedCandidateCount: Required[int]
    relaxedCorrelationRetryCount: Required[int]
    restrictedTransitionCount: Required[int]
    routeLegBuildDurationNs: Required[int]
    searchBudgetExceeded: Required[bool]
    searchDurationNs: Required[int]
    searchOptimalityGapMillicost: Required[Union[int, None]]
    settledNodeCount: Required[int]
    ssvgConnectorCost: Required[int]
    ssvgConnectorDistanceMeters: Required[int]
    ssvgConnectorUsedCount: Required[int]
    ssvgCrossCountryConnectorUsedCount: Required[int]
    ssvgEndpointConnectorUsedCount: Required[int]
    ssvgPartialEdgeFragmentUsedCount: Required[int]
    ssvgRoadBypassConnectorUsedCount: Required[int]
    ssvgRoadEntryConnectorUsedCount: Required[int]
    tollPenaltyCount: Required[int]
    totalComputeDurationNs: Required[int]
    visitedEdgeCount: Required[int]


class RouteElevation(TypedDict, total=False):
    """A route's or leg's total climb and descent, from the package's
    elevation (the `elevation` group): each edge's climb and descent in its
    direction of travel, prorated over the part of it travelled. Edges off
    the terrain count as level.
    """
    ascentM: Required[float]
    descentM: Required[float]


class RouteExplanation(TypedDict, total=False):
    edgeCount: Required[Union[int, None]]
    kind: Required["RouteExplanationKind"]
    severity: Required["RouteExplanationSeverity"]
    value: Required[Union[float, None]]


class RouteExplanationKindVariant1(TypedDict, total=False):
    dominant_cost_driver: Required["RouteCostDriverKind"]


RouteExplanationKind = Union[Literal["dynamic_overlay", "mobility_policy", "speed_policy", "conditional_restrictions", "access_constraints"], "RouteExplanationKindVariant1"]


RouteExplanationSeverity = Literal["info", "cost", "warning"]


class RouteLeg(TypedDict, total=False):
    distanceM: Required[float]
    durationS: Required[float]
    edges: Required[list["RouteEdgeAttribution"]]
    geojson: NotRequired[Union["GeoJsonLineString", None]]
    geometry: Required[list["GeoPoint"]]
    polyline6: NotRequired[Union[str, None]]
    shapeSegments: Required[list["RouteShapeSegment"]]


class RouteLegChoice(TypedDict, total=False):
    """What one automatic leg ([`RouteLegMode::Auto`]) chose, and what it chose
    between.
    """
    direct: Required["RouteLegTotals"]
    legIndex: Required[int]
    mode: Required["RouteLegMode"]
    reason: Required["RouteLegChoiceReason"]
    routed: NotRequired[Union["RouteLegTotals", None]]


RouteLegChoiceReason = Literal["cheaper", "no_route", "direct_too_long", "direct_crosses_barrier", "direct_crosses_no_go", "direct_not_priced"]


class RouteLegTime(TypedDict, total=False):
    """When one leg of a route leaves and arrives (UTC ms)."""
    arrivalAtMs: Required[int]
    departureAtMs: Required[int]


class RouteLegTotals(TypedDict, total=False):
    """One way to travel an automatic leg."""
    cost: Required[float]
    distanceM: Required[float]
    durationS: Required[float]


class RouteLocationMatch(TypedDict, total=False):
    """Correlation evidence for a stop from both adjacent routed legs."""
    incoming: Required[Union["CorrelatedLocation", None]]
    outgoing: Required[Union["CorrelatedLocation", None]]


class RouteOffNetworkSummary(TypedDict, total=False):
    """The costed access stretches of a route leg (`LegResult::off_network`),
    which its distance, duration and cost include.
    """
    destination: NotRequired[Union["RouteAccessStretch", None]]
    origin: NotRequired[Union["RouteAccessStretch", None]]


class RouteOverlayDiagnostics(TypedDict, total=False):
    """Counters describing what the overlay pass did to a route, surfaced on the
    computed route's diagnostics. Populated by whoever applies the projections.
    """
    areaInsideEdgeCount: Required[int]
    areaIntersectingEdgeCount: Required[int]
    areaNearEdgeCount: Required[int]
    closureOverlayCount: Required[int]
    compileCacheHitCount: Required[int]
    compileCacheMissCount: Required[int]
    compileDurationNs: Required[int]
    decodedTileCount: Required[int]
    discountOverlayCount: Required[int]
    entityAvoidanceOverlayCount: Required[int]
    explicitEdgeReferenceCount: Required[int]
    hazardWarningOverlayCount: Required[int]
    ignoredOverlayCount: Required[int]
    lowConfidenceWarningOverlayCount: Required[int]
    noGoOverlayCount: Required[int]
    openOverlayCount: Required[int]
    partialEdgeRangeCount: Required[int]
    projectedGeometryCount: Required[int]
    projectedTileCount: Required[int]
    projectionBackend: Required[Union[str, None]]
    projectionConfidenceBasisPoints: Required[Union[int, None]]
    reportWarningOverlayCount: Required[int]
    reviewedOverlayCount: Required[int]
    slowGoOverlayCount: Required[int]
    subjectConstraintOverlayCount: Required[int]
    unreviewedWarningOverlayCount: Required[int]
    warningEdgeCount: Required[int]


class RouteOverlayUse(TypedDict, total=False):
    """One overlay the route crosses."""
    label: Required[str]
    overlayIndex: Required[int]
    policy: Required["RouteOverlayPolicy"]
    routeEdgeCount: Required[int]
    routeLengthM: Required[float]
    source: NotRequired[Union["RouteOverlaySource", None]]


class RouteOverlayWindows(TypedDict, total=False):
    """What the time windows of a request's overlays did."""
    endingWithinRoute: Required[list[str]]
    evaluatedAtMs: Required[int]
    inactiveOverlayItems: Required[list[str]]
    overlayWindowEndsWithinRoute: Required[bool]


class RoutePolicySummary(TypedDict, total=False):
    allowFord: Required[bool]
    avoidAccessRestricted: Required[float]
    avoidDestinationOnly: Required[float]
    avoidFerries: Required[float]
    avoidGates: Required[float]
    avoidMotorways: Required[float]
    avoidPaths: Required[float]
    avoidTolls: Required[float]
    avoidTracks: Required[float]
    avoidedEdgeCount: Required[int]
    avoidedRangeCount: Required[int]
    blockedEdgeCount: Required[int]
    conditionalRestrictionEvalAtMs: Required[Union[int, None]]
    costMultiplierEdgeCount: Required[int]
    costMultiplierRangeCount: Required[int]
    dynamicOverlayPartialSplitEdgeCount: Required[int]
    dynamicOverlaySplitEdgeCount: Required[int]
    dynamicOverlayVirtualConnectorCount: Required[int]
    emergencyOverrideStrength: Required[float]
    fixedSpeedKph: Required[Union[float, None]]
    maxCostRatio: Required[float]
    maxSharedEdgeRatio: Required[float]
    maxVisitedEdgeCount: Required[Union[int, None]]
    minimumWarningDifference: Required[int]
    preferKnownRouteRefs: Required[float]
    preferPaved: Required[float]
    profile: Required["MobilityProfile"]
    requestedAlternativeCount: Required[int]
    sar: NotRequired[Union["RouteSarPolicy", None]]
    speedPreference: Required["RouteSpeedPreference"]
    topSpeedKph: Required[Union[float, None]]
    warningEdgeCount: Required[int]


class RouteQualifiedAccess(TypedDict, total=False):
    """One stretch of a route whose legal access is qualified
    (`LegResult::qualified_access`, on every route).
    """
    conditional: Required[bool]
    edgeIds: Required[list[int]]
    endFraction: Required[float]
    legalTag: Required[str]
    lengthM: Required[float]
    osmWayId: Required[int]
    qualifier: Required["RouteAccessQualifier"]
    startFraction: Required[float]


class RouteRecostSummary(TypedDict, total=False):
    accessRestrictionPenaltyCount: Required[int]
    accessible: Required[bool]
    blockedEdgeCount: Required[int]
    cost: Required[Union[float, None]]
    destinationOnlyPenaltyCount: Required[int]
    distanceM: Required[float]
    durationS: Required[Union[float, None]]
    ferryPenaltyCount: Required[int]
    fordPenaltyCount: Required[int]
    gatePenaltyCount: Required[int]
    inaccessibleEdgeCount: Required[int]
    overlayMultiplierCount: Required[int]
    profile: Required["MobilityProfile"]
    tollPenaltyCount: Required[int]
    turnPenaltyTotal: Required[float]


class RouteSarPolicy(TypedDict, total=False):
    """The effective SAR surcharges of a request (`RoutePolicySummary::sar`)."""
    barrierGateS: NotRequired[Union[float, None]]
    barrierLockedGateS: NotRequired[Union[float, None]]
    enabled: Required[list["SarRelaxationKind"]]
    ignoreConditional: Required[bool]
    legalAccessFactor: NotRequired[Union[float, None]]
    legalAccessValues: NotRequired[list[str]]
    offNetworkMaxLegM: NotRequired[Union[float, None]]
    turnRestrictionPenaltyS: NotRequired[Union[float, None]]
    vehicleOnPathsClasses: NotRequired[list[str]]
    vehicleOnPathsFactor: NotRequired[Union[float, None]]
    vehicleOnPathsMinWidthM: NotRequired[Union[float, None]]
    vehicleOnPathsUnknownWidth: NotRequired[Union["SarUnknownWidth", None]]
    wrongWayEntryS: NotRequired[Union[float, None]]
    wrongWayFactor: NotRequired[Union[float, None]]


class RouteSarReport(TypedDict, total=False):
    """What a route did under SAR (`LegResult::sar`, SAR requests only)."""
    enabled: Required[list["SarRelaxationKind"]]
    totals: Required[list["RouteSarUseTotal"]]
    uses: Required[list["RouteSarUse"]]


class RouteSarUse(TypedDict, total=False):
    """One use of a relaxation on a route."""
    addedCostS: Required[float]
    confidence: NotRequired[list[str]]
    edgeIds: Required[list[int]]
    endFraction: Required[float]
    geometry: NotRequired[list["GeoPoint"]]
    kind: Required["SarRelaxationKind"]
    legalTag: NotRequired[Union[str, None]]
    lengthM: Required[float]
    osmWayId: NotRequired[Union[int, None]]
    startFraction: Required[float]


class RouteSarUseTotal(TypedDict, total=False):
    addedCostS: Required[float]
    count: Required[int]
    kind: Required["SarRelaxationKind"]
    lengthM: Required[float]


class RouteSegmentVariant0(TypedDict, total=False):
    routed: Required["LegResult"]


class RouteSegmentVariant1(TypedDict, total=False):
    direct: Required["DirectRouteLeg"]


RouteSegment = Union["RouteSegmentVariant0", "RouteSegmentVariant1"]


class RouteSegmentShape(TypedDict, total=False):
    routeSegmentIndex: Required[int]
    segment: Required["RouteShapeSegment"]


class RouteSegmentSummary(TypedDict, total=False):
    """One leg of a route in brief, for a result without `segments`."""
    cost: Required[float]
    distanceM: Required[float]
    durationS: Required[float]
    mode: Required["RouteLegMode"]


RouteStatus = Literal["routed"]


class RouteSummaryDiagnostics(TypedDict, total=False):
    accessRestrictionPenaltyCount: Required[int]
    destinationBestCandidateScoreBasisPoints: Required[Union[int, None]]
    destinationCandidateCount: Required[int]
    destinationOnlyPenaltyCount: Required[int]
    destinationRejectedCandidateCount: Required[int]
    directSegmentCount: Required[int]
    ferryPenaltyCount: Required[int]
    fordPenaltyCount: Required[int]
    gatePenaltyCount: Required[int]
    inaccessibleEdgeCount: Required[int]
    mobilityAdjustmentCount: Required[int]
    originBestCandidateScoreBasisPoints: Required[Union[int, None]]
    originCandidateCount: Required[int]
    originRejectedCandidateCount: Required[int]
    overlayMultiplierCount: Required[int]
    projectedOverlayCount: Required[int]
    rejectedCandidateCount: Required[int]
    routedSegmentCount: Required[int]
    segmentCount: Required[int]
    settledNodeCount: Required[int]
    ssvgConnectorUsedCount: Required[int]
    ssvgCrossCountryConnectorUsedCount: Required[int]
    ssvgEndpointConnectorUsedCount: Required[int]
    ssvgPartialEdgeFragmentUsedCount: Required[int]
    ssvgRoadBypassConnectorUsedCount: Required[int]
    ssvgRoadEntryConnectorUsedCount: Required[int]
    tollPenaltyCount: Required[int]
    visitedEdgeCount: Required[int]
    warningEdgeCount: Required[int]
    waypointGapCount: Required[int]


RoutingSourceId = str


SarRelaxationKind = Literal["legal_access", "wrong_way", "turn_restrictions", "barriers", "vehicle_on_paths", "conditional", "off_network"]


class RouteWorkflowResult(TypedDict, total=False):
    """The engine's route (its fields at the top level of the JSON) with the
    source it ran on and what the service added to the request.
    """
    alternatives: Required["RouteAlternatives"]
    apiVersion: Required[Literal[1]]
    cacheHit: Required[bool]
    cost: Required[float]
    costSummary: Required["RouteCostSummary"]
    diagnostics: Required["RouteSummaryDiagnostics"]
    distanceM: Required[float]
    durationS: Required[float]
    edgeAttributions: Required[list["RouteEdgeAttribution"]]
    edgeIds: Required[list[int]]
    elevation: NotRequired[Union["RouteElevation", None]]
    explanations: Required[list["RouteExplanation"]]
    geojson: NotRequired[Union["GeoJsonLineString", None]]
    geometry: Required[list["GeoPoint"]]
    include: NotRequired[Union[list["RouteResultPart"], None]]
    legChoices: NotRequired[list["RouteLegChoice"]]
    legTimes: NotRequired[list["RouteLegTime"]]
    locationMatches: Required[list["RouteLocationMatch"]]
    maneuvers: Required[list["RouteManeuver"]]
    mobilityProvenance: Required[Union["RouteWorkflowMobilityProvenance", None]]
    overlayDiagnostics: Required["RouteOverlayDiagnostics"]
    overlayProvenance: Required["RouteWorkflowOverlayProvenance"]
    overlaySets: Required[list["RouteOverlaySetBinding"]]
    overlayUses: Required[list["RouteOverlayUse"]]
    overlayWindows: NotRequired[Union["RouteOverlayWindows", None]]
    policySummary: Required[Union["RoutePolicySummary", None]]
    polyline6: NotRequired[Union[str, None]]
    qualifiedAccess: Required[list["RouteQualifiedAccess"]]
    recosts: Required[list["RouteRecostSummary"]]
    revision: Required[str]
    sar: NotRequired[Union["RouteSarReport", None]]
    segmentSummaries: NotRequired[Union[list["RouteSegmentSummary"], None]]
    segments: Required[list["RouteSegment"]]
    shapeSegments: Required[list["RouteSegmentShape"]]
    sourceId: Required["RoutingSourceId"]
    warnings: Required[list["Warning"]]


class CellEffort(TypedDict, total=False):
    """One grid cell's detection: row 0 is the grid's south row, column 0 its
    west column.
    """
    col: Required[int]
    row: Required[int]


class EdgeEffort(TypedDict, total=False):
    """One edge's detection (`edgeId`: either directed id, or the undirected
    key).
    """
    edgeId: Required[int]


class EdgeProbability(TypedDict, total=False):
    """One edge's probability of holding the person."""
    avoidOnly: NotRequired[bool]
    edgeId: Required[int]
    lengthM: Required[float]
    probability: Required[float]
    timeS: NotRequired[Union[float, None]]


class EffortAreaVariant0(TypedDict, total=False):
    """Per edge, as a host that already knows the network's edges scores
    them.
    """
    edges: Required[list["EdgeEffort"]]
    kind: Required[Literal["edges"]]


class EffortAreaVariant1(TypedDict, total=False):
    """A grid of equal cells in degrees from `southWest`, listing only the
    cells that were searched (the rest count as not searched). An edge
    takes the length-weighted mean of the cells along its shape: the
    chance of detecting a person anywhere on it.
    """
    cellLatDeg: Required[float]
    cellLngDeg: Required[float]
    cells: Required[list["CellEffort"]]
    kind: Required[Literal["grid"]]
    southWest: Required["GeoPoint"]


class EffortAreaVariant2Variant0(TypedDict, total=False):
    """The probability the search would have detected the person there, in
    [0, 1].
    """
    pod: Required[float]


class EffortAreaVariant2Variant1(TypedDict, total=False):
    """Seconds the place was seen (a camera's dwell time), at least 0: the
    probability of detection is `1 - exp(-seenS / tauS)` with the
    effort's `tau_s`.
    """
    seenS: Required[float]


EffortArea = Union["EffortAreaVariant0", "EffortAreaVariant1", Union["EffortAreaVariant2Variant0", "EffortAreaVariant2Variant1"]]


class ProbabilityMap(TypedDict, total=False):
    """Probability of area on the network: per edge, plus what lies beyond.
    Edges, `unlisted`, `rest_of_world` and `off_network` add up to 1.
    """
    edges: Required[list["EdgeProbability"]]
    offNetwork: NotRequired[float]
    restOfWorld: Required[float]
    unlisted: NotRequired[float]


class SearchEffort(TypedDict, total=False):
    """Search effort the host measured: a source (a drone, a camera, a team's
    own sweep) and where and how well it searched. Efforts and tracks are
    independent searches: an edge's misses multiply.
    """
    area: Required["EffortArea"]
    sourceId: Required[str]
    tauS: NotRequired[Union[float, None]]


class SearchSegment(TypedDict, total=False):
    """A search segment: an area one team searches in one assignment, as people
    drew it. It is taken as given: any winding, convex or not, never split,
    merged or clipped to the reach; overlapping segments each count the paths
    inside them, and a segment with no path inside still gets arrival times
    (to its access point, off the paths with `offTrail`).
    """
    accessPoint: NotRequired[Union["GeoPoint", None]]
    id: Required[str]
    polygon: Required[list["GeoPoint"]]
    probability: NotRequired[Union[float, None]]


class TeamTrack(TypedDict, total=False):
    """One team's GPS track of a search assignment."""
    pod: NotRequired[Union[float, None]]
    profile: NotRequired["MobilityProfile"]
    samples: Required[list["NavigationPositionSample"]]
    teamId: Required[str]


class CoverageRequest(TypedDict, total=False):
    """Searched tracks and host-measured effort against a probability map. See
    `docs/design/sar-planning.md` 2.6.
    """
    apiVersion: NotRequired[Literal[1]]
    defaultPod: NotRequired[float]
    efforts: NotRequired[list["SearchEffort"]]
    probability: Required["ProbabilityMap"]
    segments: NotRequired[list["SearchSegment"]]
    tracks: NotRequired[list["TeamTrack"]]


class CoveredEdge(TypedDict, total=False):
    """An edge a team or an effort searched."""
    edgeId: Required[int]
    effortPod: NotRequired[float]
    passes: Required[int]
    pod: Required[float]


class EffortCoverage(TypedDict, total=False):
    """What one effort covered, for the report."""
    coveredLengthM: Required[float]
    edgeCount: Required[int]
    meanPod: Required[float]
    sourceId: Required[str]


class SegmentCoverage(TypedDict, total=False):
    coverage: Required[float]
    coveredLengthM: Required[float]
    networkLengthM: Required[float]
    pod: Required[float]
    probabilityAfter: Required[float]
    probabilityBefore: Required[float]
    segmentId: Required[str]


class TrackCoverage(TypedDict, total=False):
    coveredLengthM: Required[float]
    failure: NotRequired[Union[str, None]]
    matchedSampleCount: Required[int]
    sampleCount: Required[int]
    teamId: Required[str]


class CoverageResult(TypedDict, total=False):
    apiVersion: Required[Literal[1]]
    coveredEdges: Required[list["CoveredEdge"]]
    efforts: NotRequired[list["EffortCoverage"]]
    probability: Required["ProbabilityMap"]
    probabilityOfSuccess: Required[float]
    segments: Required[list["SegmentCoverage"]]
    tracks: Required[list["TrackCoverage"]]
    warnings: Required[list["Warning"]]


class DistanceRing(TypedDict, total=False):
    """One point of a cumulative distance distribution: `probability` of lost
    persons of the category are found within `distance_m` of the LKP.
    """
    distanceM: Required[float]
    probability: Required[float]


class NamedPoint(TypedDict, total=False):
    """A point with the planner's label."""
    id: Required[str]
    point: Required["GeoPoint"]


class PaceModel(TypedDict, total=False):
    """A walking pace model. Serialized as JSON for calibration files."""
    flatSpeedMmS: Required[int]
    slopePermille: Required[list[int]]
    source: Required["PaceSource"]
    timePercentilesPermille: Required["PaceTimePercentiles"]
    trailPermille: Required["PaceTrailFactors"]
    version: Required[int]


class PaceSourceVariant0(TypedDict, total=False):
    """The built-in E4 calibration."""
    kind: Required[Literal["default"]]


class PaceSourceVariant1(TypedDict, total=False):
    """Calibrated from a team's GPS tracks."""
    curveRefitted: Required[bool]
    distanceM: Required[int]
    kind: Required[Literal["team"]]
    label: Required[str]
    movingS: Required[int]
    tracks: Required[int]


PaceSource = Union["PaceSourceVariant0", "PaceSourceVariant1"]


class PaceTimePercentiles(TypedDict, total=False):
    """Travel-time multipliers per percentile, per mille of the expected time."""
    p10: Required[int]
    p50: Required[int]
    p90: Required[int]


class PaceTrailFactors(TypedDict, total=False):
    """Trail factors, per mille of the slope curve's speed."""
    alpinePath: Required[int]
    mountainPath: Required[int]
    path: Required[int]
    paved: Required[int]
    steps: Required[int]
    track: Required[int]


class PersonFactors(TypedDict, total=False):
    """A person's travel time over the engine's model time, as three percentiles
    of a log-normal distribution: `p10` for a fast person (10 % are faster),
    `p50` typical, `p90` slow. The reach of a person with factor `F` is the
    isochrone at `budget / F`.
    """
    p10: Required[float]
    p50: Required[float]
    p90: Required[float]


class SarZone(TypedDict, total=False):
    """A zone the planner draws, as a closed polygon (the last point need not
    repeat the first).
    """
    factor: NotRequired[Union[float, None]]
    id: Required[str]
    kind: Required["SarZoneKind"]
    polygon: Required[list["GeoPoint"]]


SarZoneKind = Literal["no_go", "avoid", "weight"]


Stopping = Literal["uniform", "never"]


class ReachRequest(TypedDict, total=False):
    """Where could the person be now? See `docs/design/sar-planning.md` 2.1-2.4."""
    apiVersion: NotRequired[Literal[1]]
    atMs: NotRequired[Union[int, None]]
    avoidCompliance: NotRequired[float]
    bands: NotRequired[int]
    destinations: NotRequired[list["NamedPoint"]]
    distanceRings: NotRequired[list["DistanceRing"]]
    elapsedS: NotRequired[Union[float, None]]
    includeEdgeIds: NotRequired[bool]
    lastKnown: Required["GeoPoint"]
    lastSeenAtMs: NotRequired[Union[int, None]]
    maxEdges: NotRequired[Union[int, None]]
    maxExpansionEdgeCount: NotRequired[Union[int, None]]
    minEdgeProbability: NotRequired[float]
    movingFraction: NotRequired[float]
    offTrail: NotRequired[bool]
    options: NotRequired["RouteOptions"]
    outerShare: NotRequired[float]
    overlays: NotRequired[list["RouteOverlay"]]
    pace: NotRequired[Union["PaceModel", None]]
    personFactors: NotRequired[Union["PersonFactors", None]]
    polygons: NotRequired[Union["RouteIsochronePolygonOptions", None]]
    profile: NotRequired["MobilityProfile"]
    ringWeight: NotRequired[Union[float, None]]
    routeSectors: NotRequired[int]
    speedFactor: NotRequired[float]
    stopping: NotRequired["Stopping"]
    uncertaintyM: NotRequired[float]
    zones: NotRequired[list["SarZone"]]


class LikelyRoute(TypedDict, total=False):
    """A route the person may have taken from the LKP."""
    arrivalElapsedS: NotRequired[dict[str, float]]
    distanceM: NotRequired[Union[float, None]]
    durationS: NotRequired[Union[float, None]]
    edgeIds: NotRequired[list[int]]
    reachProbability: Required[float]
    reachable: Required[bool]
    target: Required["RouteTarget"]


PersonPercentile = Literal["fast", "typical", "slow"]


class ReachArea(TypedDict, total=False):
    """The network a person of one percentile could have reached."""
    contourS: Required[float]
    edgeCount: Required[int]
    edgeIds: NotRequired[list[int]]
    maxRadiusM: Required[float]
    networkLengthM: Required[float]
    person: Required["PersonPercentile"]
    polygon: NotRequired[Union["GeoJsonMultiPolygon", None]]


class ReachPace(TypedDict, total=False):
    """The pace a reach used."""
    networkRatio: NotRequired[Union[float, None]]
    personFactors: Required["PersonFactors"]
    slopeApplied: Required[bool]
    source: NotRequired[Union["PaceSource", None]]


class RouteCorridorEdge(TypedDict, total=False):
    """An edge many likely routes share."""
    edgeId: Required[int]
    routeCount: Required[int]
    share: Required[float]


class RouteTargetVariant0(TypedDict, total=False):
    """One of the request's destinations."""
    id: Required[str]
    kind: Required[Literal["destination"]]
    point: Required["GeoPoint"]


class RouteTargetVariant1(TypedDict, total=False):
    """The farthest point a fast person reaches in one bearing sector."""
    bearing_deg: Required[float]
    kind: Required[Literal["frontier"]]
    point: Required["GeoPoint"]
    sector: Required[int]


RouteTarget = Union["RouteTargetVariant0", "RouteTargetVariant1"]


class ReachResult(TypedDict, total=False):
    apiVersion: Required[Literal[1]]
    areas: Required[list["ReachArea"]]
    budgetS: Required[float]
    complyingAreas: NotRequired[list["ReachArea"]]
    corridors: Required[list["RouteCorridorEdge"]]
    elapsedS: Required[float]
    lastKnown: Required["GeoPoint"]
    movingS: Required[float]
    notes: NotRequired[list[str]]
    origins: Required[list["CorrelatedLocation"]]
    pace: Required["ReachPace"]
    probability: Required["ProbabilityMap"]
    routes: Required[list["LikelyRoute"]]
    truncated: Required[bool]
    warnings: Required[list["Warning"]]


class SarTeam(TypedDict, total=False):
    """A search team."""
    id: Required[str]
    pace: NotRequired[Union["PaceModel", None]]
    paceFactor: NotRequired[float]
    point: Required["GeoPoint"]
    profile: NotRequired["MobilityProfile"]
    startOffsetS: NotRequired[float]


class TeamPlanRequest(TypedDict, total=False):
    """Which team goes where first. See `docs/design/sar-planning.md` 2.5."""
    apiVersion: NotRequired[Literal[1]]
    atMs: NotRequired[Union[int, None]]
    includeEdgeIds: NotRequired[bool]
    offTrail: NotRequired[bool]
    options: NotRequired["RouteOptions"]
    overlays: NotRequired[list["RouteOverlay"]]
    pace: NotRequired[Union["PaceModel", None]]
    probability: NotRequired[Union["ProbabilityMap", None]]
    segments: Required[list["SearchSegment"]]
    shiftS: NotRequired[Union[float, None]]
    teams: Required[list["SarTeam"]]
    territoryBands: NotRequired[int]
    zones: NotRequired[list["SarZone"]]


class SegmentPlan(TypedDict, total=False):
    accessPoint: Required["GeoPoint"]
    edgeCount: Required[int]
    firstArrivalS: NotRequired[Union[float, None]]
    firstTeam: NotRequired[Union[str, None]]
    networkLengthM: Required[float]
    probability: Required[float]
    segmentId: Required[str]


class TeamArrival(TypedDict, total=False):
    """One cell of the arrival matrix."""
    arrivalS: NotRequired[Union[float, None]]
    distanceM: NotRequired[Union[float, None]]
    segmentId: Required[str]
    teamId: Required[str]


class TeamAssignment(TypedDict, total=False):
    arrivalS: Required[float]
    probability: Required[float]
    segmentId: Required[str]
    teamId: Required[str]


class TeamPace(TypedDict, total=False):
    """The travel-time multiplier a team's arrivals use."""
    paceRatio: Required[float]
    source: NotRequired[Union["PaceSource", None]]
    teamId: Required[str]
    timeFactor: Required[float]


class TeamTerritory(TypedDict, total=False):
    edgeCount: Required[int]
    edgeIds: NotRequired[list[int]]
    networkLengthM: Required[float]
    probability: Required[float]
    teamId: Required[str]


class TeamPlanResult(TypedDict, total=False):
    apiVersion: Required[Literal[1]]
    arrivals: Required[list["TeamArrival"]]
    assignments: Required[list["TeamAssignment"]]
    notes: NotRequired[list[str]]
    paces: Required[list["TeamPace"]]
    segments: Required[list["SegmentPlan"]]
    territories: NotRequired[list["TeamTerritory"]]
    warnings: Required[list["Warning"]]


class ScenarioBaseVariant0(TypedDict, total=False):
    """Travel between every source and every target
    ([`RoutingEngine::matrix`]).
    """
    matrix: Required["RouteMatrixRequest"]


class ScenarioBaseVariant1(TypedDict, total=False):
    """Each place's nearest facilities ([`ScenarioNearestRequest`])."""
    nearest: Required["ScenarioNearestRequest"]


class ScenarioBaseVariant2(TypedDict, total=False):
    """Everywhere reachable within the contours
    ([`RoutingEngine::isochrone`]).
    """
    isochrone: Required["RouteIsochroneRequest"]


ScenarioBase = Union["ScenarioBaseVariant0", "ScenarioBaseVariant1", "ScenarioBaseVariant2"]


class ScenarioNearestRequest(TypedDict, total=False):
    """The `k` facilities cheapest to travel to from each place (or, with
    `to_source`, from which to travel to it): for each place, what a
    [`crate::NearestRequest`] from it to every facility answers, read off one
    matrix between the places and the facilities.
    """
    departureAtMs: NotRequired[Union[int, None]]
    direction: NotRequired["NearestDirection"]
    facilities: Required[list["GeoPoint"]]
    k: NotRequired[int]
    options: NotRequired["RouteOptions"]
    overlays: NotRequired[list["RouteOverlay"]]
    places: Required[list["GeoPoint"]]
    profile: Required["MobilityProfile"]


class ScenarioWorkflowRequest(TypedDict, total=False):
    """A scenario with overlay sets ([`compare_scenario`]): the engine's request
    at the top level of the JSON, plus `overlaySets`.
    """
    apiVersion: NotRequired[Literal[1]]
    base: Required["ScenarioBase"]
    minChangeS: NotRequired[Union[float, None]]
    onlyChanged: NotRequired[bool]
    overlaySets: NotRequired[list["RouteOverlaySet"]]
    overlays: NotRequired[list["RouteOverlay"]]
    pointsOfInterest: NotRequired[list["GeoPoint"]]


class ScenarioCell(TypedDict, total=False):
    """One matrix cell before and after."""
    after: Required["ScenarioTravel"]
    before: Required["ScenarioTravel"]
    deltaCost: NotRequired[Union[float, None]]
    deltaDistanceM: NotRequired[Union[float, None]]
    deltaS: NotRequired[Union[float, None]]
    sourceIndex: Required[int]
    status: Required["ScenarioStatus"]
    targetIndex: Required[int]


class ScenarioFacility(TypedDict, total=False):
    """One of a place's nearest facilities in one run."""
    cost: Required[float]
    distanceM: Required[float]
    durationS: Required[float]
    facilityIndex: Required[int]


class ScenarioIsochroneContour(TypedDict, total=False):
    """One contour's change."""
    areaAfterM2: NotRequired[Union[float, None]]
    areaBeforeM2: NotRequired[Union[float, None]]
    areaGainedM2: NotRequired[Union[float, None]]
    areaLostM2: NotRequired[Union[float, None]]
    contour: Required[float]
    cutOffPointCount: Required[int]
    gainedEdgeCount: Required[int]
    gainedEdgeIds: NotRequired[list[int]]
    gainedPolygon: NotRequired[Union["GeoJsonMultiPolygon", None]]
    lostEdgeCount: Required[int]
    lostEdgeIds: NotRequired[list[int]]
    lostPolygon: NotRequired[Union["GeoJsonMultiPolygon", None]]
    metric: Required["RouteIsochroneMetric"]


class ScenarioIsochroneResult(TypedDict, total=False):
    """An isochrone before and after."""
    after: Required["RouteIsochroneResult"]
    before: Required["RouteIsochroneResult"]
    contours: Required[list["ScenarioIsochroneContour"]]
    pointsOfInterest: NotRequired[list["ScenarioPointOfInterest"]]
    polygons: NotRequired[Union["RouteIsochronePolygonOptions", None]]


ScenarioKind = Literal["matrix", "nearest", "isochrone"]


class ScenarioMatrixResult(TypedDict, total=False):
    """A matrix before and after: every cell (or, with `onlyChanged`, the
    changed ones), source-major.
    """
    cells: Required[list["ScenarioCell"]]
    sourceCount: Required[int]
    summary: Required["ScenarioMatrixSummary"]
    targetCount: Required[int]


class ScenarioMatrixSummary(TypedDict, total=False):
    """The cells of a matrix scenario counted by status, with the time totals
    of the cells reachable in both runs.
    """
    cellCount: Required[int]
    comparedCount: Required[int]
    cutOffCount: Required[int]
    fasterCount: Required[int]
    maxDeltaS: NotRequired[Union[float, None]]
    meanDeltaS: NotRequired[Union[float, None]]
    reconnectedCount: Required[int]
    slowerCount: Required[int]
    totalAfterS: Required[float]
    totalBeforeS: Required[float]
    totalDeltaS: Required[float]
    unchangedCount: Required[int]
    unreachableCount: Required[int]


class ScenarioNearestResult(TypedDict, total=False):
    """Each place's nearest facilities before and after."""
    facilityCount: Required[int]
    k: Required[int]
    placeCount: Required[int]
    places: Required[list["ScenarioPlace"]]
    summary: Required["ScenarioNearestSummary"]


class ScenarioNearestSummary(TypedDict, total=False):
    """The places of a nearest scenario counted by status."""
    comparedCount: Required[int]
    cutOffCount: Required[int]
    facilityChangedCount: Required[int]
    fasterCount: Required[int]
    maxExtraS: NotRequired[Union[float, None]]
    meanExtraS: NotRequired[Union[float, None]]
    placeCount: Required[int]
    reconnectedCount: Required[int]
    slowerCount: Required[int]
    totalExtraS: Required[float]
    unchangedCount: Required[int]
    unreachableCount: Required[int]


class ScenarioPlace(TypedDict, total=False):
    """One place's nearest facilities before and after."""
    after: Required[list["ScenarioFacility"]]
    before: Required[list["ScenarioFacility"]]
    extraS: NotRequired[Union[float, None]]
    facilityChanged: Required[bool]
    placeIndex: Required[int]
    status: Required["ScenarioStatus"]


class ScenarioPointOfInterest(TypedDict, total=False):
    """A point of interest before and after."""
    noCandidate: NotRequired[bool]
    pointIndex: Required[int]
    statuses: Required[list["ScenarioStatus"]]


ScenarioStatus = Literal["unchanged", "slower", "faster", "cut_off", "reconnected", "unreachable"]


class ScenarioTravel(TypedDict, total=False):
    """One side of a comparison: a matrix cell as one run found it."""
    cost: NotRequired[Union[float, None]]
    distanceM: NotRequired[Union[float, None]]
    durationS: NotRequired[Union[float, None]]
    edgeIds: NotRequired[list[int]]
    failureReason: NotRequired[Union[str, None]]
    status: Required["RouteMatrixCellStatus"]


class ScenarioWorkflowResult(TypedDict, total=False):
    """The engine's scenario result (its fields at the top level of the JSON)
    with how each overlay set reached it.
    """
    apiVersion: Required[Literal[1]]
    isochrone: NotRequired[Union["ScenarioIsochroneResult", None]]
    kind: Required["ScenarioKind"]
    matrix: NotRequired[Union["ScenarioMatrixResult", None]]
    minChangeS: Required[float]
    nearest: NotRequired[Union["ScenarioNearestResult", None]]
    overlayCount: Required[int]
    overlayEdgeCount: Required[int]
    overlaySets: Required[list["RouteOverlaySetBinding"]]
    warnings: Required[list["Warning"]]


class SnapRequest(TypedDict, total=False):
    """A point to snap onto the roads `profile` may use ([`RoutingEngine::snap`])."""
    apiVersion: NotRequired[Literal[1]]
    candidateLimit: NotRequired[Union[int, None]]
    maxDistanceM: NotRequired[Union[int, None]]
    options: NotRequired["RouteEndpointOptions"]
    point: Required["GeoPoint"]
    profile: Required["MobilityProfile"]


class SnapResult(TypedDict, total=False):
    """Where a point snaps, best candidate first."""
    apiVersion: Required[Literal[1]]
    candidates: Required[list["CorrelatedLocation"]]
    mode: Required["CorrelationMode"]
    rejectedCandidateCount: Required[int]
    warnings: Required[list["Warning"]]


RasterBand = Literal["time", "road_distance", "facility"]


class RasterFacility(TypedDict, total=False):
    """One facility."""
    id: NotRequired[Union[int, None]]
    point: Required["GeoPoint"]


class RasterGrid(TypedDict, total=False):
    """The raster's cells: square in degrees, on the global lattice of
    `cellArcSeconds` anchored at 0° N, 0° E, in WGS 84 (EPSG:4326).
    """
    bbox: Required[list[float]]
    cellArcSeconds: Required[float]


class RasterOffRoadOptions(TypedDict, total=False):
    """How the off-road leg is priced. Every field is optional."""
    maxDistanceM: NotRequired[Union[float, None]]
    paceMps: NotRequired[Union[float, None]]
    timeFactor: NotRequired[Union[float, None]]


RasterTimeUnit = Literal["minutes", "seconds"]


class TravelTimeRasterRequest(TypedDict, total=False):
    """A travel-time raster: see the [module docs](self)."""
    apiVersion: NotRequired[Literal[1]]
    bands: NotRequired[list["RasterBand"]]
    departureAtMs: NotRequired[Union[int, None]]
    direction: NotRequired["RouteIsochroneDirection"]
    facilities: Required[list["RasterFacility"]]
    grid: Required["RasterGrid"]
    maxCells: NotRequired[Union[int, None]]
    maxExpansionEdgeCount: NotRequired[Union[int, None]]
    maxTimeS: Required[float]
    offRoad: NotRequired["RasterOffRoadOptions"]
    options: NotRequired["RouteOptions"]
    overlays: NotRequired[list["RouteOverlay"]]
    profile: Required["MobilityProfile"]
    timeUnit: NotRequired["RasterTimeUnit"]


class RasterOffRoadApplied(TypedDict, total=False):
    """The off-road pricing as applied."""
    maxDistanceM: Required[float]
    model: Required["RasterOffRoadModel"]
    paceMps: Required[float]
    straightLineCells: NotRequired[Union[int, None]]
    surfaceHash: NotRequired[Union[str, None]]
    timeFactor: Required[float]


RasterOffRoadModel = Literal["straight_line", "terrain"]


RasterSampleFormat = Literal["float32", "uint32"]


class RasterTimings(TypedDict, total=False):
    """Milliseconds spent in each step."""
    cellsMs: Required[float]
    indexMs: Required[float]
    searchMs: Required[float]
    terrainMs: NotRequired[Union[float, None]]
    totalMs: Required[float]


class TravelTimeRasterSummary(TypedDict, total=False):
    """What a travel-time raster computed. The rows went to the sink."""
    apiVersion: Required[Literal[1]]
    bands: Required[list["RasterBand"]]
    bbox: Required[list[float]]
    cellArcSeconds: Required[float]
    cells: Required[int]
    facilities: Required[list["CorrelatedLocation"]]
    height: Required[int]
    nodata: Required[float]
    offRoad: Required["RasterOffRoadApplied"]
    reachedCells: Required[int]
    reachedEdgeCount: Required[int]
    roadPieceCount: Required[int]
    sampleFormat: Required["RasterSampleFormat"]
    timeUnit: Required["RasterTimeUnit"]
    timings: Required["RasterTimings"]
    truncated: Required[bool]
    visitedEdgeCount: Required[int]
    warnings: Required[list["Warning"]]
    width: Required[int]


# The schema files' names for their root types.
AreaIsochroneRequest = RouteAreaIsochroneRequest
AreaIsochroneResult = RouteAreaIsochroneResult
CriticalityRequest = CriticalityWorkflowRequest
CriticalityResult = CriticalityWorkflowResult
IsochroneRequest = RouteIsochroneRequest
IsochroneResult = RouteIsochroneResult
MatrixRequest = RouteMatrixRequest
MatrixResult = RouteMatrixResult
NavigationInput = RouteNavigationInput
NavigationProgressOptions = RouteNavigationProgressOptions
NavigationProgress = RouteNavigationProgress
NavigationSample = NavigationPositionSample
NetworkExportRequest = NetworkExportFileRequest
NetworkExportResult = NetworkExportSummary
OverlaySet = RouteOverlaySet
ProjectResult = RouteOverlayGeometryProjection
RouteRequest = RouteWorkflowRequest
RouteResult = RouteWorkflowResult
SarCoverageRequest = CoverageRequest
SarCoverageResult = CoverageResult
SarReachRequest = ReachRequest
SarReachResult = ReachResult
SarTeamsRequest = TeamPlanRequest
SarTeamsResult = TeamPlanResult
ScenarioRequest = ScenarioWorkflowRequest
ScenarioResult = ScenarioWorkflowResult
