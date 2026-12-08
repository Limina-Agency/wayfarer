//! Scenario comparison: a base query run without and with a scenario's
//! overlays ([`RoutingEngine::compare_scenario`]).

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::{checked_matrix, is_false};
use crate::correlator::Correlator;
use crate::isochrone::polygon;
use crate::limits::MAX_NEAREST_TARGETS;
use crate::search::RoutingEngine;
use crate::trip::{invalid_point, validate_query_overlays};
use crate::types::{
    CorrelationPolicy, GeoPoint, MobilityProfile, NearestDirection, RouteError,
    RouteIsochroneBucket, RouteIsochroneDirection, RouteIsochroneMetric,
    RouteIsochronePolygonOptions, RouteIsochroneRequest, RouteIsochroneResult, RouteMatrixCell,
    RouteMatrixCellStatus, RouteMatrixRequest, RouteMatrixResult, RouteOptions,
};
use crate::{GeoJsonMultiPolygon, RouteCancellation, RouteOverlay};

/// The most points of interest one isochrone scenario may check.
pub const MAX_SCENARIO_POINTS_OF_INTEREST: usize = 10_000;

/// By default, a change in travel time of less than this many seconds counts
/// as unchanged (see [`ScenarioRequest::min_change_s`]).
pub const DEFAULT_SCENARIO_MIN_CHANGE_S: f64 = 1.0;

/// The query a scenario changes. Its own overlays, options and departure
/// time hold in both runs; the scenario's overlays join them in the second.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub enum ScenarioBase {
    /// Travel between every source and every target
    /// ([`RoutingEngine::matrix`]).
    Matrix(RouteMatrixRequest),
    /// Each place's nearest facilities ([`ScenarioNearestRequest`]).
    Nearest(ScenarioNearestRequest),
    /// Everywhere reachable within the contours
    /// ([`RoutingEngine::isochrone`]).
    Isochrone(RouteIsochroneRequest),
}

/// The `k` facilities cheapest to travel to from each place (or, with
/// `to_source`, from which to travel to it): for each place, what a
/// [`crate::NearestRequest`] from it to every facility answers, read off one
/// matrix between the places and the facilities.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct ScenarioNearestRequest {
    pub places: Vec<GeoPoint>,
    pub facilities: Vec<GeoPoint>,
    /// How many facilities to keep per place, at least 1 and at most the
    /// facility count (default 1).
    #[serde(default = "one")]
    pub k: usize,
    pub profile: MobilityProfile,
    /// `from_source` (the default): from each place to the facilities;
    /// `to_source`: from the facilities to each place.
    #[serde(default)]
    pub direction: NearestDirection,
    #[serde(default)]
    pub options: RouteOptions,
    /// Overlays that hold in both runs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overlays: Vec<RouteOverlay>,
    /// As for a matrix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub departure_at_ms: Option<i64>,
}

fn one() -> usize {
    1
}

impl ScenarioNearestRequest {
    /// The nearest facility (`k` 1) from each place, with default options.
    pub fn new(places: Vec<GeoPoint>, facilities: Vec<GeoPoint>, profile: MobilityProfile) -> Self {
        Self {
            places,
            facilities,
            k: 1,
            profile,
            direction: NearestDirection::FromSource,
            options: RouteOptions::default(),
            overlays: Vec::new(),
            departure_at_ms: None,
        }
    }

    pub fn with_places(mut self, places: impl IntoIterator<Item = GeoPoint>) -> Self {
        self.places = places.into_iter().collect();
        self
    }

    pub fn with_facilities(mut self, facilities: impl IntoIterator<Item = GeoPoint>) -> Self {
        self.facilities = facilities.into_iter().collect();
        self
    }

    pub fn with_profile(mut self, profile: MobilityProfile) -> Self {
        self.profile = profile;
        self
    }

    pub fn with_k(mut self, k: usize) -> Self {
        self.k = k;
        self
    }

    pub fn with_direction(mut self, direction: NearestDirection) -> Self {
        self.direction = direction;
        self
    }

    pub fn with_options(mut self, options: RouteOptions) -> Self {
        self.options = options;
        self
    }

    /// Replaces the overlays that hold in both runs.
    pub fn with_overlays(mut self, overlays: impl IntoIterator<Item = RouteOverlay>) -> Self {
        self.overlays = overlays.into_iter().collect();
        self
    }

    /// Adds an overlay that holds in both runs.
    pub fn with_overlay(mut self, overlay: RouteOverlay) -> Self {
        self.overlays.push(overlay);
        self
    }

    pub fn with_departure_at_ms(mut self, departure_at_ms: i64) -> Self {
        self.departure_at_ms = Some(departure_at_ms);
        self
    }

    /// The matrix the request is read off: places by facilities, or
    /// facilities by places towards the places.
    fn matrix(&self) -> RouteMatrixRequest {
        let (sources, targets) = match self.direction {
            NearestDirection::FromSource => (self.places.clone(), self.facilities.clone()),
            NearestDirection::ToSource => (self.facilities.clone(), self.places.clone()),
        };
        let mut request = RouteMatrixRequest::new(sources, targets, self.profile);
        request.options = self.options.clone();
        request.overlays = self.overlays.clone();
        request.departure_at_ms = self.departure_at_ms;
        request
    }

    fn validate(&self) -> Result<(), RouteError> {
        if self.facilities.len() > MAX_NEAREST_TARGETS {
            return Err(RouteError::RequestTooLarge {
                what: "nearest targets",
            });
        }
        if self.k == 0 || self.k > self.facilities.len() {
            return Err(RouteError::InvalidRequest {
                reason: "k must be between 1 and the facility count",
            });
        }
        if self.places.is_empty() {
            return Err(RouteError::InvalidRequest {
                reason: "a nearest scenario needs at least one place",
            });
        }
        self.matrix().validate()
    }
}

/// A base query and a scenario to compare it under
/// ([`RoutingEngine::compare_scenario`]).
///
/// ```json
/// { "base": { "matrix": { "sources": [...], "targets": [...], "profile": "wheeled" } },
///   "overlays": [ { "geometryKind": "polygon", "points": [...], "policy": "no_go",
///                   "projectionDistanceM": 1 } ],
///   "onlyChanged": true }
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct ScenarioRequest {
    /// The query: exactly one of `matrix`, `nearest` or `isochrone`.
    pub base: ScenarioBase,
    /// The scenario: closures (`no_go`), slow-go areas, discounts and
    /// openings, as geometry or package edges, added to the base query's
    /// own overlays in the second run. With none, both runs are the base
    /// query and nothing changes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overlays: Vec<RouteOverlay>,
    /// Isochrone scenarios only: points to check, each reported as still
    /// reached, cut off, reconnected or never reached for every contour. A
    /// point is reached when a road it snaps onto (within the base request's
    /// correlation distance) is reached at the point's position.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub points_of_interest: Vec<GeoPoint>,
    /// Leaves out the cells and places whose status is `unchanged` or
    /// `unreachable` (the summary still counts them).
    #[serde(default, skip_serializing_if = "is_false")]
    pub only_changed: bool,
    /// A change in travel time smaller than this (seconds, at least 0)
    /// counts as `unchanged`; by default 1 s. Slow-go overlays change cost,
    /// not time: a path they make dearer but keep is `unchanged`, and its
    /// `deltaCost` says by how much.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_change_s: Option<f64>,
    /// Stops both runs (not part of the JSON form), as the base request's
    /// `options.cancellation` does; both apply.
    #[serde(skip)]
    pub cancellation: RouteCancellation,
}

impl ScenarioRequest {
    /// `base` under `overlays`.
    pub fn new(base: ScenarioBase, overlays: Vec<RouteOverlay>) -> Self {
        Self {
            base,
            overlays,
            points_of_interest: Vec::new(),
            only_changed: false,
            min_change_s: None,
            cancellation: RouteCancellation::default(),
        }
    }

    pub fn with_base(mut self, base: ScenarioBase) -> Self {
        self.base = base;
        self
    }

    /// Replaces the scenario's overlays.
    pub fn with_overlays(mut self, overlays: impl IntoIterator<Item = RouteOverlay>) -> Self {
        self.overlays = overlays.into_iter().collect();
        self
    }

    /// Adds an overlay to the scenario.
    pub fn with_overlay(mut self, overlay: RouteOverlay) -> Self {
        self.overlays.push(overlay);
        self
    }

    pub fn with_points_of_interest(
        mut self,
        points_of_interest: impl IntoIterator<Item = GeoPoint>,
    ) -> Self {
        self.points_of_interest = points_of_interest.into_iter().collect();
        self
    }

    pub fn with_only_changed(mut self, only_changed: bool) -> Self {
        self.only_changed = only_changed;
        self
    }

    pub fn with_min_change_s(mut self, min_change_s: f64) -> Self {
        self.min_change_s = Some(min_change_s);
        self
    }

    pub fn with_cancellation(mut self, cancellation: RouteCancellation) -> Self {
        self.cancellation = cancellation;
        self
    }

    /// Checks the request: the base query's own checks with the scenario's
    /// overlays added (at most 256 overlays in all), a finite
    /// `min_change_s` of at least 0, and points of interest (at most
    /// [`MAX_SCENARIO_POINTS_OF_INTEREST`], valid coordinates) only for an
    /// isochrone. [`RoutingEngine::compare_scenario`] runs it first.
    pub fn validate(&self) -> Result<(), RouteError> {
        if self
            .min_change_s
            .is_some_and(|value| !value.is_finite() || value < 0.0)
        {
            return Err(RouteError::InvalidRequest {
                reason: "scenario minChangeS",
            });
        }
        let base_overlays = match &self.base {
            ScenarioBase::Matrix(request) => &request.overlays,
            ScenarioBase::Nearest(request) => &request.overlays,
            ScenarioBase::Isochrone(request) => &request.overlays,
        };
        let all = base_overlays
            .iter()
            .chain(&self.overlays)
            .cloned()
            .collect::<Vec<_>>();
        validate_query_overlays(&all)?;
        if !self.points_of_interest.is_empty() {
            if !matches!(self.base, ScenarioBase::Isochrone(_)) {
                return Err(RouteError::InvalidRequest {
                    reason: "points of interest need an isochrone scenario",
                });
            }
            if self.points_of_interest.len() > MAX_SCENARIO_POINTS_OF_INTEREST {
                return Err(RouteError::RequestTooLarge {
                    what: "points of interest",
                });
            }
            if self.points_of_interest.iter().copied().any(invalid_point) {
                return Err(RouteError::InvalidRequest {
                    reason: "point of interest coordinates",
                });
            }
        }
        match &self.base {
            ScenarioBase::Matrix(request) => request.validate(),
            ScenarioBase::Nearest(request) => request.validate(),
            ScenarioBase::Isochrone(request) => crate::isochrone::validate_request(request),
        }
    }
}

/// How one cell, place or point fares under the scenario.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ScenarioStatus {
    /// Reachable in both runs, within `minChangeS` of the same time.
    Unchanged,
    /// Reachable in both runs, at least `minChangeS` slower.
    Slower,
    /// Reachable in both runs, at least `minChangeS` faster (a discount or
    /// an opening).
    Faster,
    /// Reachable without the scenario, not with it.
    CutOff,
    /// Reachable with the scenario only.
    Reconnected,
    /// Reachable in neither run.
    Unreachable,
}

impl ScenarioStatus {
    /// The status of travel taking `before` and `after` seconds (none when
    /// unreachable).
    fn of(before: Option<f64>, after: Option<f64>, min_change_s: f64) -> Self {
        match (before, after) {
            (Some(before), Some(after)) if after - before >= min_change_s.max(f64::EPSILON) => {
                Self::Slower
            }
            (Some(before), Some(after)) if before - after >= min_change_s.max(f64::EPSILON) => {
                Self::Faster
            }
            (Some(_), Some(_)) => Self::Unchanged,
            (Some(_), None) => Self::CutOff,
            (None, Some(_)) => Self::Reconnected,
            (None, None) => Self::Unreachable,
        }
    }

    fn changed(self) -> bool {
        !matches!(self, Self::Unchanged | Self::Unreachable)
    }
}

/// Which kind of base query a result compares.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ScenarioKind {
    Matrix,
    Nearest,
    Isochrone,
}

/// What a scenario changes about its base query. `kind` names the one of
/// `matrix`, `nearest` and `isochrone` that is present.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct ScenarioResult {
    pub kind: ScenarioKind,
    /// The scenario's overlays (the base query's own aside).
    pub overlay_count: usize,
    /// The package edges the scenario's overlays cover, whatever their
    /// profiles and time windows: none means the scenario's geometry missed
    /// every road.
    pub overlay_edge_count: usize,
    /// The threshold applied (see [`ScenarioRequest::min_change_s`]).
    pub min_change_s: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matrix: Option<ScenarioMatrixResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nearest: Option<ScenarioNearestResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isochrone: Option<ScenarioIsochroneResult>,
}

/// One side of a comparison: a matrix cell as one run found it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct ScenarioTravel {
    pub status: RouteMatrixCellStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_s: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub distance_m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<f64>,
    /// The path, when the base matrix asks for `includeEdgeIds` (its
    /// default).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub edge_ids: Vec<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_reason: Option<String>,
}

impl ScenarioTravel {
    fn of(cell: &RouteMatrixCell) -> Self {
        Self {
            status: cell.status,
            duration_s: cell.duration_s,
            distance_m: cell.distance_m,
            cost: cell.cost,
            edge_ids: cell.edge_ids.clone(),
            failure_reason: cell.failure_reason.clone(),
        }
    }

    fn reachable_s(&self) -> Option<f64> {
        if self.status == RouteMatrixCellStatus::Reachable {
            self.duration_s
        } else {
            None
        }
    }
}

/// One matrix cell before and after.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct ScenarioCell {
    pub source_index: usize,
    pub target_index: usize,
    pub status: ScenarioStatus,
    pub before: ScenarioTravel,
    pub after: ScenarioTravel,
    /// After less before, when reachable in both runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta_s: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta_distance_m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta_cost: Option<f64>,
}

/// The cells of a matrix scenario counted by status, with the time totals
/// of the cells reachable in both runs.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct ScenarioMatrixSummary {
    pub cell_count: usize,
    pub unchanged_count: usize,
    pub slower_count: usize,
    pub faster_count: usize,
    pub cut_off_count: usize,
    pub reconnected_count: usize,
    pub unreachable_count: usize,
    /// Cells reachable in both runs: the totals below are over them.
    pub compared_count: usize,
    pub total_before_s: f64,
    pub total_after_s: f64,
    pub total_delta_s: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mean_delta_s: Option<f64>,
    /// The largest increase (or smallest decrease) of any compared cell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_delta_s: Option<f64>,
}

impl ScenarioMatrixSummary {
    fn add(&mut self, status: ScenarioStatus, times: Option<(f64, f64)>) {
        self.cell_count += 1;
        match status {
            ScenarioStatus::Unchanged => self.unchanged_count += 1,
            ScenarioStatus::Slower => self.slower_count += 1,
            ScenarioStatus::Faster => self.faster_count += 1,
            ScenarioStatus::CutOff => self.cut_off_count += 1,
            ScenarioStatus::Reconnected => self.reconnected_count += 1,
            ScenarioStatus::Unreachable => self.unreachable_count += 1,
        }
        if let Some((before, after)) = times {
            self.compared_count += 1;
            self.total_before_s += before;
            self.total_after_s += after;
            self.total_delta_s += after - before;
            self.max_delta_s = Some(self.max_delta_s.map_or(after - before, |max| {
                if after - before > max {
                    after - before
                } else {
                    max
                }
            }));
        }
    }

    fn finish(&mut self) {
        if self.compared_count > 0 {
            self.mean_delta_s = Some(self.total_delta_s / self.compared_count as f64);
        }
    }
}

/// A matrix before and after: every cell (or, with `onlyChanged`, the
/// changed ones), source-major.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct ScenarioMatrixResult {
    pub source_count: usize,
    pub target_count: usize,
    pub summary: ScenarioMatrixSummary,
    pub cells: Vec<ScenarioCell>,
}

/// One of a place's nearest facilities in one run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct ScenarioFacility {
    pub facility_index: usize,
    pub duration_s: f64,
    pub distance_m: f64,
    pub cost: f64,
}

/// One place's nearest facilities before and after.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct ScenarioPlace {
    pub place_index: usize,
    /// How travel to (or from) the nearest facility fares; `cut_off` when no
    /// facility is reachable with the scenario.
    pub status: ScenarioStatus,
    /// At most `k` facilities, cheapest first (ties by facility index), as
    /// a nearest request from the place answers.
    pub before: Vec<ScenarioFacility>,
    pub after: Vec<ScenarioFacility>,
    /// The nearest facility is another one with the scenario (or none).
    pub facility_changed: bool,
    /// The nearest facility's time after less before, when one is reachable
    /// in both runs (possibly a different facility).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_s: Option<f64>,
}

/// The places of a nearest scenario counted by status.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct ScenarioNearestSummary {
    pub place_count: usize,
    pub unchanged_count: usize,
    pub slower_count: usize,
    pub faster_count: usize,
    pub cut_off_count: usize,
    pub reconnected_count: usize,
    pub unreachable_count: usize,
    /// Places whose nearest facility is another one (or none) with the
    /// scenario.
    pub facility_changed_count: usize,
    /// Places with a reachable facility in both runs: the times below are
    /// over them.
    pub compared_count: usize,
    pub total_extra_s: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mean_extra_s: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_extra_s: Option<f64>,
}

/// Each place's nearest facilities before and after.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct ScenarioNearestResult {
    pub place_count: usize,
    pub facility_count: usize,
    pub k: usize,
    pub summary: ScenarioNearestSummary,
    pub places: Vec<ScenarioPlace>,
}

/// One contour's change.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct ScenarioIsochroneContour {
    pub contour: f64,
    pub metric: RouteIsochroneMetric,
    /// Edges reached (in full or in part) before and not at all after.
    pub lost_edge_count: usize,
    /// Edges reached after and not at all before.
    pub gained_edge_count: usize,
    /// With the base request's `includeEdgeIds` (its default), the lost and
    /// gained edges.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lost_edge_ids: Vec<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gained_edge_ids: Vec<u64>,
    /// With the base request's `polygons`: the areas both runs reach and the
    /// difference, drawn on one grid over both (see
    /// [`ScenarioIsochroneResult::polygons`]), in square metres.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area_before_m2: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area_after_m2: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area_lost_m2: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area_gained_m2: Option<f64>,
    /// The area reached before and not after, as a GeoJSON `MultiPolygon`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lost_polygon: Option<GeoJsonMultiPolygon>,
    /// The area reached after and not before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gained_polygon: Option<GeoJsonMultiPolygon>,
    /// Points of interest reached before and not after.
    pub cut_off_point_count: usize,
}

/// A point of interest before and after.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct ScenarioPointOfInterest {
    pub point_index: usize,
    /// Per contour, in the request's order: `unchanged` (reached in both
    /// runs), `cut_off`, `reconnected` or `unreachable`.
    pub statuses: Vec<ScenarioStatus>,
    /// The point snapped onto no road within the correlation distance:
    /// never reached.
    #[serde(default, skip_serializing_if = "is_false")]
    pub no_candidate: bool,
}

/// An isochrone before and after.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct ScenarioIsochroneResult {
    /// The base request's result, as [`RoutingEngine::isochrone`] returns it.
    pub before: RouteIsochroneResult,
    /// The result with the scenario's overlays added.
    pub after: RouteIsochroneResult,
    /// Per contour, in the request's order.
    pub contours: Vec<ScenarioIsochroneContour>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub points_of_interest: Vec<ScenarioPointOfInterest>,
    /// With the base request's `polygons`, the grid the differences were
    /// drawn on: the "before" polygons' cell size and spread unless the
    /// area both runs reach needs larger cells.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub polygons: Option<RouteIsochronePolygonOptions>,
}

impl RoutingEngine {
    /// Runs `request.base` without and with `request.overlays` and reports
    /// what changed: per matrix cell or place, the travel before and after
    /// and its [`ScenarioStatus`]; for an isochrone, the edges and area each
    /// contour loses and gains and the points of interest it cuts off. The
    /// two runs go in parallel and are exactly the base request and the base
    /// request with the overlays added. A request that fails
    /// [`ScenarioRequest::validate`] fails with its reason, and one that is
    /// cancelled with `Cancelled`; so do the base query's own failures (an
    /// isochrone origin off the network).
    pub fn compare_scenario(&self, request: ScenarioRequest) -> Result<ScenarioResult, RouteError> {
        request.validate()?;
        let min_change_s = request
            .min_change_s
            .unwrap_or(DEFAULT_SCENARIO_MIN_CHANGE_S);
        let overlay_edge_count = self.scenario_edge_count(&request.overlays);
        let mut result = ScenarioResult {
            kind: ScenarioKind::Matrix,
            overlay_count: request.overlays.len(),
            overlay_edge_count,
            min_change_s,
            matrix: None,
            nearest: None,
            isochrone: None,
        };
        let ScenarioRequest {
            base,
            overlays,
            points_of_interest,
            only_changed,
            cancellation,
            ..
        } = request;
        match base {
            ScenarioBase::Matrix(mut base) => {
                base.options.cancellation = base.options.cancellation.joined(&cancellation);
                let (before, after) = self.both(base, &overlays, |engine, request| {
                    checked_matrix(engine, request)
                })?;
                result.matrix = Some(compare_matrices(
                    &before,
                    &after,
                    min_change_s,
                    only_changed,
                ));
            }
            ScenarioBase::Nearest(mut base) => {
                base.options.cancellation = base.options.cancellation.joined(&cancellation);
                result.kind = ScenarioKind::Nearest;
                let matrix = base.matrix();
                let (before, after) = self.both(matrix, &overlays, |engine, request| {
                    checked_matrix(engine, request)
                })?;
                result.nearest = Some(compare_nearest(
                    &base,
                    &before,
                    &after,
                    min_change_s,
                    only_changed,
                ));
            }
            ScenarioBase::Isochrone(mut base) => {
                base.options.cancellation = base.options.cancellation.joined(&cancellation);
                result.kind = ScenarioKind::Isochrone;
                result.isochrone =
                    Some(self.compare_isochrones(base, &overlays, &points_of_interest)?);
            }
        }
        Ok(result)
    }

    /// The distinct package edges `overlays` cover.
    fn scenario_edge_count(&self, overlays: &[RouteOverlay]) -> usize {
        let mut edges = BTreeSet::new();
        for overlay in overlays {
            if overlay.edges.is_empty() {
                edges.extend(
                    crate::overlay::project_route_overlay_geometry(
                        self.route_graph_view(),
                        overlay.geometry_kind,
                        &overlay.points,
                        overlay.projection_distance_m,
                    )
                    .edge_ids,
                );
            } else {
                edges.extend(overlay.edges.iter().map(|edge| edge.edge_id));
            }
        }
        edges.len()
    }

    /// `run` on `base` and on `base` with `overlays` added, in parallel.
    fn both<R: ScenarioQuery, T: Send>(
        &self,
        base: R,
        overlays: &[RouteOverlay],
        run: impl Fn(&Self, R) -> Result<T, RouteError> + Sync,
    ) -> Result<(T, T), RouteError> {
        let mut after = base.clone();
        after.overlays_mut().extend(overlays.iter().cloned());
        let (before, after) = self
            .package()
            .in_matrix_pool(|| rayon::join(|| run(self, base), || run(self, after)));
        Ok((before?, after?))
    }

    fn compare_isochrones(
        &self,
        mut base: RouteIsochroneRequest,
        overlays: &[RouteOverlay],
        points_of_interest: &[GeoPoint],
    ) -> Result<ScenarioIsochroneResult, RouteError> {
        // The differences need every reached edge; the output keeps them
        // only when asked to, as the isochrone itself would.
        let include_edge_ids = base.include_edge_ids;
        base.include_edge_ids = true;
        let profile = base.profile;
        let polygons = base.polygons.clone();
        let direction = base.direction;
        let policy = CorrelationPolicy::from(&base.options);
        let (mut before, mut after) =
            self.both(base, overlays, |engine, request| engine.isochrone(request))?;
        let reached = |bucket: &RouteIsochroneBucket| {
            bucket
                .edge_ids
                .iter()
                .copied()
                .chain(bucket.boundary_fragments.iter().map(|f| f.edge_id))
                .collect::<BTreeSet<_>>()
        };
        let mut contours = before
            .buckets
            .iter()
            .zip(&after.buckets)
            .map(|(before, after)| {
                let (was, is) = (reached(before), reached(after));
                let lost = was.difference(&is).copied().collect::<Vec<_>>();
                let gained = is.difference(&was).copied().collect::<Vec<_>>();
                ScenarioIsochroneContour {
                    contour: before.contour,
                    metric: before.metric,
                    lost_edge_count: lost.len(),
                    gained_edge_count: gained.len(),
                    lost_edge_ids: if include_edge_ids { lost } else { Vec::new() },
                    gained_edge_ids: if include_edge_ids { gained } else { Vec::new() },
                    area_before_m2: None,
                    area_after_m2: None,
                    area_lost_m2: None,
                    area_gained_m2: None,
                    lost_polygon: None,
                    gained_polygon: None,
                    cut_off_point_count: 0,
                }
            })
            .collect::<Vec<_>>();
        // The differences on one grid, at the "before" polygons' cell size.
        let grid = polygons.map(|requested| {
            let applied = before.polygons.clone().unwrap_or_default();
            let options = RouteIsochronePolygonOptions {
                resolution_m: applied.resolution_m.or(requested.resolution_m),
                spread_m: applied.spread_m.or(requested.spread_m),
                denoise: requested.denoise,
            };
            let (applied, differences) = polygon::draw_differences(
                self.route_graph_view().routing_package().view(),
                profile,
                &options,
                &before.buckets,
                &after.buckets,
            );
            for (contour, difference) in contours.iter_mut().zip(differences) {
                contour.area_before_m2 = Some(difference.area_before_m2);
                contour.area_after_m2 = Some(difference.area_after_m2);
                contour.area_lost_m2 = Some(difference.area_lost_m2);
                contour.area_gained_m2 = Some(difference.area_gained_m2);
                contour.lost_polygon = Some(difference.lost);
                contour.gained_polygon = Some(difference.gained);
            }
            applied
        });
        let points = self.points_of_interest(
            points_of_interest,
            profile,
            direction,
            &policy,
            &before.buckets,
            &after.buckets,
        );
        for point in &points {
            for (contour, status) in contours.iter_mut().zip(&point.statuses) {
                if *status == ScenarioStatus::CutOff {
                    contour.cut_off_point_count += 1;
                }
            }
        }
        if !include_edge_ids {
            for bucket in before.buckets.iter_mut().chain(after.buckets.iter_mut()) {
                bucket.edge_ids = Vec::new();
                bucket.edge_origins = Vec::new();
            }
        }
        Ok(ScenarioIsochroneResult {
            before,
            after,
            contours,
            points_of_interest: points,
            polygons: grid,
        })
    }

    /// Whether each point is reached in each pair of buckets: a point is
    /// reached when one of its candidate roads is, in full or up to the
    /// point's position on it.
    fn points_of_interest(
        &self,
        points: &[GeoPoint],
        profile: MobilityProfile,
        direction: RouteIsochroneDirection,
        policy: &CorrelationPolicy,
        before: &[RouteIsochroneBucket],
        after: &[RouteIsochroneBucket],
    ) -> Vec<ScenarioPointOfInterest> {
        if points.is_empty() {
            return Vec::new();
        }
        let correlator = Correlator::new(self.route_graph_view());
        // Forward, a point is a destination; in reverse, an origin.
        let role = match direction {
            RouteIsochroneDirection::Forward => crate::access::AccessRole::Destination,
            RouteIsochroneDirection::Reverse => crate::access::AccessRole::Origin,
        };
        let sets = |buckets: &[RouteIsochroneBucket]| {
            buckets
                .iter()
                .map(|bucket| bucket.edge_ids.iter().copied().collect::<BTreeSet<_>>())
                .collect::<Vec<_>>()
        };
        let (before_sets, after_sets) = (sets(before), sets(after));
        let reaches = |bucket: &RouteIsochroneBucket,
                       full: &BTreeSet<u64>,
                       candidates: &[crate::CorrelatedLocation]| {
            candidates.iter().any(|candidate| {
                full.contains(&candidate.edge_id)
                    || bucket.boundary_fragments.iter().any(|fragment| {
                        let (low, high) = if fragment.start_fraction <= fragment.end_fraction {
                            (fragment.start_fraction, fragment.end_fraction)
                        } else {
                            (fragment.end_fraction, fragment.start_fraction)
                        };
                        fragment.edge_id == candidate.edge_id
                            && (low..=high).contains(&candidate.fraction_along_edge)
                    })
            })
        };
        points
            .iter()
            .enumerate()
            .map(|(point_index, point)| {
                let candidates = correlator
                    .search_expanding(*point, profile, role, policy, &Default::default())
                    .candidates;
                let statuses = before
                    .iter()
                    .zip(after)
                    .enumerate()
                    .map(|(index, (was, is))| {
                        let reached_before = reaches(was, &before_sets[index], &candidates);
                        let reached_after = reaches(is, &after_sets[index], &candidates);
                        ScenarioStatus::of(
                            reached_before.then_some(0.0),
                            reached_after.then_some(0.0),
                            f64::INFINITY,
                        )
                    })
                    .collect();
                ScenarioPointOfInterest {
                    point_index,
                    statuses,
                    no_candidate: candidates.is_empty(),
                }
            })
            .collect()
    }
}

/// The two requests a scenario runs: the base and the base with the
/// scenario's overlays.
trait ScenarioQuery: Clone + Send {
    fn overlays_mut(&mut self) -> &mut Vec<RouteOverlay>;
}

impl ScenarioQuery for RouteMatrixRequest {
    fn overlays_mut(&mut self) -> &mut Vec<RouteOverlay> {
        &mut self.overlays
    }
}

impl ScenarioQuery for RouteIsochroneRequest {
    fn overlays_mut(&mut self) -> &mut Vec<RouteOverlay> {
        &mut self.overlays
    }
}

fn compare_matrices(
    before: &RouteMatrixResult,
    after: &RouteMatrixResult,
    min_change_s: f64,
    only_changed: bool,
) -> ScenarioMatrixResult {
    let mut summary = ScenarioMatrixSummary::default();
    let mut cells = Vec::new();
    for (was, is) in before.cells.iter().zip(&after.cells) {
        let (before, after) = (ScenarioTravel::of(was), ScenarioTravel::of(is));
        let times = before.reachable_s().zip(after.reachable_s());
        let status = ScenarioStatus::of(before.reachable_s(), after.reachable_s(), min_change_s);
        summary.add(status, times);
        if only_changed && !status.changed() {
            continue;
        }
        let both = |side: fn(&ScenarioTravel) -> Option<f64>| {
            times.and_then(|_| Some(side(&after)? - side(&before)?))
        };
        cells.push(ScenarioCell {
            source_index: was.source_index,
            target_index: was.target_index,
            status,
            delta_s: times.map(|(before, after)| after - before),
            delta_distance_m: both(|side| side.distance_m),
            delta_cost: both(|side| side.cost),
            before,
            after,
        });
    }
    summary.finish();
    ScenarioMatrixResult {
        source_count: before.source_count,
        target_count: before.target_count,
        summary,
        cells,
    }
}

/// Each place's `k` cheapest reachable facilities in `matrix`, cheapest
/// first, ties by facility index (as `RoutingEngine::nearest` orders them).
fn nearest_facilities(
    request: &ScenarioNearestRequest,
    matrix: &RouteMatrixResult,
) -> Vec<Vec<ScenarioFacility>> {
    let mut places = vec![Vec::new(); request.places.len()];
    for cell in &matrix.cells {
        if cell.status != RouteMatrixCellStatus::Reachable {
            continue;
        }
        let (place, facility_index) = match request.direction {
            NearestDirection::FromSource => (cell.source_index, cell.target_index),
            NearestDirection::ToSource => (cell.target_index, cell.source_index),
        };
        let (Some(cost), Some(distance_m), Some(duration_s)) =
            (cell.cost, cell.distance_m, cell.duration_s)
        else {
            continue;
        };
        places[place].push(ScenarioFacility {
            facility_index,
            duration_s,
            distance_m,
            cost,
        });
    }
    for facilities in &mut places {
        facilities.sort_by(|a, b| {
            a.cost
                .total_cmp(&b.cost)
                .then(a.facility_index.cmp(&b.facility_index))
        });
        facilities.truncate(request.k);
    }
    places
}

fn compare_nearest(
    request: &ScenarioNearestRequest,
    before: &RouteMatrixResult,
    after: &RouteMatrixResult,
    min_change_s: f64,
    only_changed: bool,
) -> ScenarioNearestResult {
    let mut summary = ScenarioNearestSummary {
        place_count: request.places.len(),
        ..Default::default()
    };
    let mut places = Vec::new();
    for (place_index, (before, after)) in nearest_facilities(request, before)
        .into_iter()
        .zip(nearest_facilities(request, after))
        .enumerate()
    {
        let (was, is) = (before.first(), after.first());
        let status = ScenarioStatus::of(
            was.map(|facility| facility.duration_s),
            is.map(|facility| facility.duration_s),
            min_change_s,
        );
        let facility_changed = was.is_some()
            && was.map(|facility| facility.facility_index)
                != is.map(|facility| facility.facility_index);
        let extra_s = was.zip(is).map(|(was, is)| is.duration_s - was.duration_s);
        match status {
            ScenarioStatus::Unchanged => summary.unchanged_count += 1,
            ScenarioStatus::Slower => summary.slower_count += 1,
            ScenarioStatus::Faster => summary.faster_count += 1,
            ScenarioStatus::CutOff => summary.cut_off_count += 1,
            ScenarioStatus::Reconnected => summary.reconnected_count += 1,
            ScenarioStatus::Unreachable => summary.unreachable_count += 1,
        }
        summary.facility_changed_count += usize::from(facility_changed);
        if let Some(extra) = extra_s {
            summary.compared_count += 1;
            summary.total_extra_s += extra;
            summary.max_extra_s = Some(summary.max_extra_s.map_or(extra, |max| max.max(extra)));
        }
        if only_changed && !status.changed() && !facility_changed {
            continue;
        }
        places.push(ScenarioPlace {
            place_index,
            status,
            before,
            after,
            facility_changed,
            extra_s,
        });
    }
    if summary.compared_count > 0 {
        summary.mean_extra_s = Some(summary.total_extra_s / summary.compared_count as f64);
    }
    ScenarioNearestResult {
        place_count: request.places.len(),
        facility_count: request.facilities.len(),
        k: request.k,
        summary,
        places,
    }
}
