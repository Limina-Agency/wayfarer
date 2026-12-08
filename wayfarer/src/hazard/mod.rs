//! Hazard analysis on the road network: what a scenario (a flood extent, a
//! fire perimeter, closed bridges) changes about a query, and which roads a
//! set of trips depends on most.
//!
//! - [`RoutingEngine::compare_scenario`] runs a base query (a matrix, the
//!   nearest facilities of many places, or an isochrone) twice, without and
//!   with the scenario's overlays, and reports the difference: per cell or
//!   place, the travel before and after and whether it got slower, faster,
//!   cut off or reconnected; for an isochrone, the area and edges lost and
//!   gained and which points of interest fall out of reach.
//! - [`RoutingEngine::scan_criticality`] closes candidate road segments one
//!   at a time and ranks them by what each closure costs a set of trips:
//!   pairs cut off, total and worst extra time.
//!
//! Both are exact: each run is the engine's own request (the "after" run is
//! the base request with the scenario's overlays added, a criticality
//! candidate's run is the base matrix with the candidate's edges blocked),
//! so the numbers equal what those requests return on their own, up to the
//! choice between paths of exactly equal cost that every matrix has.

mod criticality;
mod scenario;

pub use criticality::{
    CriticalityAutoCandidates, CriticalityBounds, CriticalityCandidateSource,
    CriticalityCandidates, CriticalityFeature, CriticalityGeometry, CriticalityImpact,
    CriticalityMode, CriticalityRank, CriticalityRequest, CriticalityResult, CriticalityStop,
    DEFAULT_CRITICALITY_MAX_CANDIDATES,
};
pub use scenario::{
    DEFAULT_SCENARIO_MIN_CHANGE_S, MAX_SCENARIO_POINTS_OF_INTEREST, ScenarioBase, ScenarioCell,
    ScenarioFacility, ScenarioIsochroneContour, ScenarioIsochroneResult, ScenarioKind,
    ScenarioMatrixResult, ScenarioMatrixSummary, ScenarioNearestRequest, ScenarioNearestResult,
    ScenarioNearestSummary, ScenarioPlace, ScenarioPointOfInterest, ScenarioRequest,
    ScenarioResult, ScenarioStatus, ScenarioTravel,
};

use crate::search::RoutingEngine;
use crate::types::{RouteError, RouteMatrixRequest, RouteMatrixResult};

/// Runs `request` as a whole: a request that fails its checks fails here
/// instead of failing every cell, and so does one its cancellation stopped
/// (a cancelled matrix fails each searchable cell).
fn checked_matrix(
    engine: &RoutingEngine,
    request: RouteMatrixRequest,
) -> Result<RouteMatrixResult, RouteError> {
    request.validate()?;
    let cancellation = request.options.cancellation.clone();
    let result = engine.matrix(request);
    cancellation.check()?;
    Ok(result)
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn is_true(value: &bool) -> bool {
    *value
}

fn yes() -> bool {
    true
}
