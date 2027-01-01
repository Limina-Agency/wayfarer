//! An offline routing engine over routing packages (`routing.mrt`): routes with
//! alternatives and maneuvers, matrices, trip optimisation, isochrones, map
//! matching and navigation progress, on a memory-mapped search graph. Requests
//! can carry dynamic overlays (blocks, avoidances, cost multipliers,
//! connectors) that are costed per request. This crate is library-only: the route compiler writes
//! packages, and the C ABI and service crates build on this one.
//!
//! ```no_run
//! use wayfarer::{
//!     GeoPoint, MobilityProfile, RouteMatrixRequest, RouteOverlay, RouteOverlayGeometryKind,
//!     RouteOverlayPolicy, RouteRequest, RoutingEngine,
//! };
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! // The package is memory-mapped, so opening it is cheap.
//! let engine = RoutingEngine::open("routing.mrt".as_ref())?;
//!
//! let from = GeoPoint::new(43.7397, 7.4275);
//! let via = GeoPoint::new(43.7350, 7.4210);
//! let to = GeoPoint::new(43.7290, 7.4160);
//!
//! // A road closed along a line (edges within 10 m of it are blocked).
//! let closure = RouteOverlay::new(
//!     RouteOverlayGeometryKind::Line,
//!     vec![GeoPoint::new(43.7330, 7.4190), GeoPoint::new(43.7325, 7.4200)],
//!     RouteOverlayPolicy::NoGo,
//!     10,
//! );
//! let request = RouteRequest::through([from, via, to], MobilityProfile::Wheeled)
//!     .with_overlay(closure);
//! let route = engine.route(request)?;
//! println!(
//!     "{:.0} m, {:.0} s, {} maneuvers",
//!     route.distance_m,
//!     route.duration_s,
//!     route.maneuvers.len()
//! );
//!
//! let matrix = engine.matrix(RouteMatrixRequest::new(vec![from, to], vec![to, from], MobilityProfile::OnFoot));
//! println!("{} cells", matrix.cells.len());
//! # Ok(())
//! # }
//! ```
//!
//! # Stability
//!
//! Version 0.x: the API may change between minor releases. An engine opens the
//! package formats `MIN_READ_FORMAT_VERSION..=`[`ROUTING_PACKAGE_FORMAT_VERSION`]
//! and packages of its own or an older costing model ([`COSTING_MODEL_VERSION`]);
//! an older model's package is re-costed from its stored costing inputs, so it
//! routes like a recompiled one, only slower until it is recompiled. The `reference` and `debug-env`
//! features are test and profiling support, not production paths.

// Query-time geometry (snapping, guidance, map matching) may use the platform
// libm: its results never reach a package. The compiler crates may not (see
// `clippy.toml` and `wayfarer_package::math`).
#![allow(clippy::disallowed_methods)]

pub mod access;
mod cancellation;
pub mod clock;
mod correlator;
mod costing;
mod debug;
mod direct_leg;
pub mod geometry;
#[cfg(feature = "reference")]
mod graph_access;
mod graph_view;
mod guidance;
mod hazard;
mod isochrone;
pub mod limits;
mod map_matching;
mod matrix;
mod navigation;
mod nearest;
pub mod network;
mod optimize_trip;
mod overlay;
pub mod pace_calibration;
mod package;
mod phrasebook;
mod queries;
mod query_pool;
pub mod raster;
#[cfg(feature = "reference")]
#[doc(hidden)]
pub mod reference;
// Prototype of a search across regions (feature `experimental-regions`): not
// a supported API, changes without notice.
#[cfg(feature = "terrain")]
pub mod portals;
#[cfg(feature = "experimental-regions")]
#[doc(hidden)]
pub mod regions;
mod route_leg;
pub mod sar;
mod search;
#[cfg(test)]
mod test_support;
mod time;
pub mod traffic;
mod transitions;
mod trip;
mod types;

/// Engine internals the workspace's harnesses, tests and service use. Not
/// part of the supported API: they change without notice.
#[doc(hidden)]
pub mod internals {
    pub use crate::correlator::{
        CandidateSearch, Correlator, EXPANDED_CORRELATION_DISTANCES_M,
        EXPANDED_CORRELATION_MIN_COMPONENT_SIZE,
    };
    pub use crate::direct_leg::{
        DIRECT_LEG_VERTEX_SPACING_M, MAX_DIRECT_LEG_SEGMENT_COUNT, densify_geodesic,
        direct_route_leg, polyline_length_m,
    };
    #[cfg(feature = "reference")]
    pub use crate::graph_access::{EdgeRecord, GraphAccess, RouteGraphIndex};
    pub use crate::graph_view::{EdgesById, GraphViewEdge, PackageGraphView};
    pub use crate::map_matching::{match_navigation_trace, match_navigation_trace_cancellable};
    pub use crate::overlay::project_route_overlay_geometry;
    pub use crate::package::columns::DerivedColumnProbe;

    /// Turns the CCH potentials of every search `on` (the default) or
    /// `off` (the straight-line bound alone) for the whole process. False
    /// for another name. For harnesses comparing the two in one process.
    pub fn set_potentials(name: &str) -> bool {
        crate::debug::set_potentials(name)
    }

    /// Sets how many edges a route search on this thread settles from its
    /// origins before it also searches from its destinations (0: both at
    /// once; `None`: the default). Any number finds the same costs. For
    /// tests of the later side on graphs too small to start it.
    pub fn set_forward_alone(edges: Option<usize>) {
        crate::debug::set_forward_alone(edges);
    }
}
pub use package::cch::PotentialStats;
pub use package::turn_cch::TurnPotentialStats;
pub use package::{
    PackageBytes, PackageCounts, PackageQuality, PackageQualityStatus, PackageSource,
    PackageValidation, ROUTING_PACKAGE_FORMAT_VERSION, RoutePackageMemoryProfile,
    RoutePackageMemoryStats, RoutingPackage, RoutingPackageError, RoutingPackageMetadata,
    RoutingPackageSection, RoutingPackageVerification, ValidationMode, WarmUp,
};

pub use cancellation::{CancelToken, RouteCancellation};
pub use direct_leg::DirectRouteLeg;
pub use geometry::{
    GeoJsonLineString, GeoJsonMultiPolygon, GeoJsonMultiPolygonType, GeometryFormat, PolylineError,
    decode_polyline6, encode_polyline6,
};
pub use hazard::{
    CriticalityAutoCandidates, CriticalityBounds, CriticalityCandidateSource,
    CriticalityCandidates, CriticalityFeature, CriticalityGeometry, CriticalityImpact,
    CriticalityMode, CriticalityRank, CriticalityRequest, CriticalityResult, CriticalityStop,
    DEFAULT_CRITICALITY_MAX_CANDIDATES, DEFAULT_SCENARIO_MIN_CHANGE_S, ScenarioBase, ScenarioCell,
    ScenarioFacility, ScenarioIsochroneContour, ScenarioIsochroneResult, ScenarioKind,
    ScenarioMatrixResult, ScenarioMatrixSummary, ScenarioNearestRequest, ScenarioNearestResult,
    ScenarioNearestSummary, ScenarioPlace, ScenarioPointOfInterest, ScenarioRequest,
    ScenarioResult, ScenarioStatus, ScenarioTravel,
};
pub use map_matching::{
    MapMatchAlternative, MapMatchOptions, MapMatchResult, MapMatchSubPath, MatchedTraceSample,
    RejectedTraceSample,
};
pub use navigation::{
    NavigationPositionSample, PreparedNavigationRoute, RouteLastVoicePrompt, RouteNavigationInput,
    RouteNavigationProgress, RouteNavigationProgressOptions, RouteNavigationSnapCandidate,
    RouteNavigationSnapCandidateReason, RouteNavigationSnapCandidateStatus,
    RouteNavigationSnapDiagnostics, RouteNavigationStatus, RouteVoicePrompt,
    RouteVoicePromptOptions, RouteVoicePromptStage, evaluate_route_navigation_progress,
};
pub use optimize_trip::{
    OptimizeTripRequest, OptimizeTripResult, TripEnd, TripLeg, TripMetric, TripStart,
};
pub use overlay::{
    RouteOverlayDiagnostics, RouteOverlayGeometryKind, RouteOverlayGeometryProjection,
};
pub use phrasebook::{GuidanceLanguage, guidance_language, guidance_languages};
pub use queries::{MapMatchRequest, ProjectRequest, SnapRequest, SnapResult};
pub use query_pool::{QueryPool, QueryPoolBusy, QueryPoolOptions, QueryPoolStats};
pub use sar::{
    RouteAccessQualifier, RouteQualifiedAccess, RouteSarCapability, RouteSarOptions,
    RouteSarPolicy, RouteSarRelaxations, RouteSarReport, RouteSarUse, RouteSarUseTotal,
    SarRelaxationKind,
};
pub use search::RoutingEngine;
pub use traffic::{
    BoundTrafficSpeeds, TrafficDirection, TrafficRuleReport, TrafficSpeedGeometry,
    TrafficSpeedRule, TrafficSpeeds, TrafficSpeedsError, TrafficSpeedsRef, TrafficSpeedsReport,
    TrafficTimeBand,
};
pub use transitions::{GATE_ON_FOOT_S, GATE_VEHICLE_S};
pub use trip::{
    RouteAlternatives, RouteExplanation, RouteExplanationKind, RouteExplanationSeverity,
    RouteLegChoice, RouteLegChoiceReason, RouteLegMode, RouteLegTime, RouteLegTotals,
    RouteLocation, RouteLocationMatch, RouteOverlay, RouteOverlayPolicy, RouteOverlaySource,
    RouteOverlayUse, RouteOverlayWindows, RouteRequest, RouteResult, RouteSegment,
    RouteSegmentShape, RouteSummaryDiagnostics, WAYPOINT_CONTINUITY_HEADING_TOLERANCE_DEG,
};
pub use types::{
    CompactEdgeHint, CorrelatedLocation, CorrelationMode, CorrelationPolicy,
    CorrelationRejectReason, CorrelationRoadClassPreference, CorrelationScoreBreakdown,
    CorrelationSide, GeoPoint, LegRequest, LegResult, MobilityProfile, NearestDirection,
    NearestHit, NearestRequest, NearestResult, PreferredRoadSide, RejectedCorrelationCandidate,
    RouteAlternative, RouteAlternativeLabel, RouteAlternativePolicy, RouteAreaIsochroneRequest,
    RouteAreaIsochroneResult, RouteCostBreakdown, RouteCostDriverKind, RouteCostDriverSummary,
    RouteCostSummary, RouteCostingOptions, RouteDiagnostics, RouteDynamicEndpointKind,
    RouteDynamicOverlay, RouteDynamicOverlayDiagnostics, RouteDynamicSplitEdgeRange,
    RouteDynamicVirtualEdge, RouteDynamicVirtualEdgeKind, RouteEdgeAttribution,
    RouteEdgeAvoidanceRange, RouteEdgeCostMultiplierRange, RouteEdgeRange,
    RouteEdgeSpeedOverrideRange, RouteElevation, RouteEndpointOptions, RouteError, RouteFailure,
    RouteGuidanceQualityFlag, RouteIsochroneBoundaryFragment, RouteIsochroneBucket,
    RouteIsochroneContour, RouteIsochroneDirection, RouteIsochroneMetric, RouteIsochroneOrder,
    RouteIsochroneOrigin, RouteIsochronePolygonOptions, RouteIsochroneRequest,
    RouteIsochroneResult, RouteLane, RouteLaneApproach, RouteLaneIndication, RouteLeg,
    RouteManeuver, RouteManeuverKind, RouteMatrixCell, RouteMatrixCellStatus, RouteMatrixRequest,
    RouteMatrixResult, RouteMatrixSummary, RouteOptions, RoutePolicySummary, RouteRecostSummary,
    RouteShapeDynamicOverlay, RouteShapeDynamicOverlayKind, RouteShapeQualityFlag,
    RouteShapeSegment, RouteSpeedPreference, RouteSpeedSource, RouteStatus,
};
pub use wayfarer_costing::COSTING_MODEL_VERSION;
/// The walking pace model (slope curve, trail factors, time percentiles);
/// [`pace_calibration`] fits one to a team's GPS tracks.
pub use wayfarer_costing::pace;
/// The JSON wire format: its version ([`wire::API_VERSION`]), the warnings a
/// request draws, and the `apiVersion` and `warnings` every result carries.
pub use wayfarer_package::wire;
#[doc(hidden)]
pub use wayfarer_package::with_setters;
