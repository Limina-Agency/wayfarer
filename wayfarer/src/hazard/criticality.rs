//! Network criticality: close candidate road segments one at a time and rank
//! them by what each closure costs a set of trips
//! ([`RoutingEngine::scan_criticality`]).
//!
//! The baseline is one matrix between the origins and destinations (or the
//! places and facilities), with every cell's path. Closing a candidate can
//! only make travel dearer, so a pair whose baseline path uses none of the
//! candidate's edges keeps its cell: its path is still there, at the same
//! cost, and nothing cheaper appeared. Only the pairs whose paths cross the
//! candidate are searched again (an index from each edge to the pairs whose
//! paths use it finds them), as one matrix of their sources and targets with
//! the candidate's edges blocked. A matrix cell does not depend on the other
//! sources and targets, so the answer is the one a full matrix with the
//! candidate closed would give, up to the choice between paths of exactly
//! equal cost. `skipUnaffectedPairs: false` searches every reachable pair
//! again, to measure or check that.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use crate::clock;

use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};

use super::{checked_matrix, is_true, yes};
use crate::limits::{
    MAX_CRITICALITY_CANDIDATES, MAX_REQUEST_EDGE_CONSTRAINTS, MAX_ROUTE_OVERLAY_POINTS,
    MAX_ROUTE_PROJECTION_DISTANCE_M,
};
use crate::search::RoutingEngine;
use crate::trip::{apply_query_overlays, invalid_point, validate_query_overlays};
use crate::types::{
    GeoPoint, MobilityProfile, NearestDirection, RouteEdgeRange, RouteError, RouteMatrixCell,
    RouteMatrixCellStatus, RouteMatrixRequest, RouteOptions,
};
use crate::{
    RouteCancellation, RouteOverlay, RouteOverlayGeometryKind, RouteOverlayGeometryProjection,
    RouteOverlayPolicy,
};

/// By default, a scan considers at most this many candidates
/// ([`CriticalityRequest::max_candidates`]).
pub const DEFAULT_CRITICALITY_MAX_CANDIDATES: usize = 1_000;

/// The road segments a scan closes, one candidate at a time. Candidates are
/// numbered in this order: `edges`, then `osmWayIds`, then `geometries`, then
/// what `auto` finds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct CriticalityCandidates {
    /// Package edge ids, one candidate each (edge ids hold only on the
    /// package they came from).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub edges: Vec<u64>,
    /// With `edges`, also close each edge's opposing edge, so that the road
    /// is closed both ways (the default).
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub both_directions: bool,
    /// OSM way ids, one candidate each: every package edge of the way.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub osm_way_ids: Vec<i64>,
    /// Geometry, one candidate each: the edges it covers, as a closure
    /// overlay with this geometry covers them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub geometries: Vec<CriticalityGeometry>,
    /// Bridges, tunnels or fords inside a box, one candidate per OSM way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto: Option<CriticalityAutoCandidates>,
}

impl Default for CriticalityCandidates {
    fn default() -> Self {
        Self {
            edges: Vec::new(),
            both_directions: true,
            osm_way_ids: Vec::new(),
            geometries: Vec::new(),
            auto: None,
        }
    }
}

impl CriticalityCandidates {
    /// No candidates; add them with the `with_*` setters.
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_edges(mut self, edges: impl IntoIterator<Item = u64>) -> Self {
        self.edges = edges.into_iter().collect();
        self
    }

    pub fn with_both_directions(mut self, both_directions: bool) -> Self {
        self.both_directions = both_directions;
        self
    }

    pub fn with_osm_way_ids(mut self, osm_way_ids: impl IntoIterator<Item = i64>) -> Self {
        self.osm_way_ids = osm_way_ids.into_iter().collect();
        self
    }

    pub fn with_geometries(
        mut self,
        geometries: impl IntoIterator<Item = CriticalityGeometry>,
    ) -> Self {
        self.geometries = geometries.into_iter().collect();
        self
    }

    /// Adds a geometry candidate.
    pub fn with_geometry(mut self, geometry: CriticalityGeometry) -> Self {
        self.geometries.push(geometry);
        self
    }

    pub fn with_auto(mut self, auto: CriticalityAutoCandidates) -> Self {
        self.auto = Some(auto);
        self
    }

    fn listed_count(&self) -> usize {
        self.edges.len() + self.osm_way_ids.len() + self.geometries.len()
    }
}

/// A candidate given as geometry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct CriticalityGeometry {
    /// The host's name for the candidate, echoed in the result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub geometry_kind: RouteOverlayGeometryKind,
    pub points: Vec<GeoPoint>,
    /// Edges within this distance of the geometry are closed (inside a
    /// polygon, every edge is).
    pub projection_distance_m: u32,
}

impl CriticalityGeometry {
    pub fn new(
        geometry_kind: RouteOverlayGeometryKind,
        points: Vec<GeoPoint>,
        projection_distance_m: u32,
    ) -> Self {
        Self {
            id: None,
            geometry_kind,
            points,
            projection_distance_m,
        }
    }

    pub fn with_id(mut self, id: impl Into<String>) -> Self {
        self.id = Some(id.into());
        self
    }

    pub fn with_geometry_kind(mut self, geometry_kind: RouteOverlayGeometryKind) -> Self {
        self.geometry_kind = geometry_kind;
        self
    }

    pub fn with_points(mut self, points: impl IntoIterator<Item = GeoPoint>) -> Self {
        self.points = points.into_iter().collect();
        self
    }

    pub fn with_projection_distance_m(mut self, projection_distance_m: u32) -> Self {
        self.projection_distance_m = projection_distance_m;
        self
    }
}

/// Candidates found in the package: every way inside `bbox` with one of
/// `kinds`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct CriticalityAutoCandidates {
    pub bbox: CriticalityBounds,
    /// Default: bridges.
    #[serde(default = "bridges")]
    pub kinds: Vec<CriticalityFeature>,
}

fn bridges() -> Vec<CriticalityFeature> {
    vec![CriticalityFeature::Bridge]
}

impl CriticalityAutoCandidates {
    /// The bridges inside `bbox`.
    pub fn new(bbox: CriticalityBounds) -> Self {
        Self {
            bbox,
            kinds: bridges(),
        }
    }

    pub fn with_bbox(mut self, bbox: CriticalityBounds) -> Self {
        self.bbox = bbox;
        self
    }

    pub fn with_kinds(mut self, kinds: impl IntoIterator<Item = CriticalityFeature>) -> Self {
        self.kinds = kinds.into_iter().collect();
        self
    }
}

/// A latitude/longitude box.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct CriticalityBounds {
    pub min_lat: f64,
    pub min_lng: f64,
    pub max_lat: f64,
    pub max_lng: f64,
}

impl CriticalityBounds {
    pub fn new(min_lat: f64, min_lng: f64, max_lat: f64, max_lng: f64) -> Self {
        Self {
            min_lat,
            min_lng,
            max_lat,
            max_lng,
        }
    }

    fn is_valid(&self) -> bool {
        !invalid_point(GeoPoint::new(self.min_lat, self.min_lng))
            && !invalid_point(GeoPoint::new(self.max_lat, self.max_lng))
            && self.min_lat <= self.max_lat
            && self.min_lng <= self.max_lng
    }
}

/// What makes a road segment an automatic candidate (from its OSM tags, as
/// the package stores them).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum CriticalityFeature {
    /// `bridge=*`.
    Bridge,
    /// `tunnel=*`.
    Tunnel,
    /// A ford on the way (`ford=*`).
    Ford,
}

/// How candidates are ranked: by the first measure, ties by the others in
/// the listed order, then by candidate index.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum CriticalityRank {
    /// Pairs cut off, then total extra time, then worst extra time.
    #[default]
    CutOff,
    /// Total extra time, then pairs cut off, then worst extra time.
    TotalExtraTime,
    /// Worst extra time, then pairs cut off, then total extra time.
    WorstExtraTime,
}

/// A criticality scan ([`RoutingEngine::scan_criticality`]): the trips
/// (`origins` and `destinations`, every pair; or `places` and their nearest
/// of `facilities`), the profile and the standing conditions they travel
/// under, and the candidates to close one at a time.
///
/// ```json
/// { "origins": [...], "destinations": [...], "profile": "wheeled",
///   "candidates": { "auto": { "bbox": { "minLat": 49.9, "minLng": 19.8,
///                                       "maxLat": 50.1, "maxLng": 20.1 } } },
///   "timeBudgetMs": 60000, "limit": 20 }
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct CriticalityRequest {
    /// With `destinations`: every origin-destination pair is a trip.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub origins: Vec<GeoPoint>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub destinations: Vec<GeoPoint>,
    /// With `facilities`, instead of origins and destinations: each place's
    /// trip is to its nearest facility (by cost), whichever that is.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub places: Vec<GeoPoint>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub facilities: Vec<GeoPoint>,
    /// With places: `from_source` (the default) travels from each place to
    /// the facilities, `to_source` from the facilities to each place.
    #[serde(default)]
    pub direction: NearestDirection,
    pub profile: MobilityProfile,
    #[serde(default)]
    pub options: RouteOptions,
    /// Standing conditions (closures already in place, a flood extent),
    /// applied to the baseline and every candidate's run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overlays: Vec<RouteOverlay>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub departure_at_ms: Option<i64>,
    pub candidates: CriticalityCandidates,
    /// The most candidates the scan may have, at most
    /// [`MAX_CRITICALITY_CANDIDATES`] (default
    /// [`DEFAULT_CRITICALITY_MAX_CANDIDATES`]); a scan with more fails with
    /// `request_too_large` (narrow the box or list fewer).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_candidates: Option<usize>,
    /// Stops the scan this many milliseconds after it starts. The result
    /// then ranks the candidates evaluated so far, says how many, and lists
    /// the others in `unevaluatedCandidateIndexes`. The baseline must finish
    /// within it, or the scan fails with `deadline_exceeded`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_budget_ms: Option<u64>,
    #[serde(default)]
    pub rank_by: CriticalityRank,
    /// Return at most this many candidates, the highest ranked; by default
    /// every evaluated one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    /// A change in travel time smaller than this (seconds, at least 0) does
    /// not count a pair as changed; by default 1 s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_change_s: Option<f64>,
    /// Search again only the pairs whose baseline path crosses the candidate
    /// (the default); `false` searches every reachable pair again, for the
    /// same answer, slower.
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub skip_unaffected_pairs: bool,
    /// Draw each returned candidate's roads (`geometry`); the default.
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub include_geometry: bool,
    /// Stops the scan (not part of the JSON form), like the time budget: the
    /// result holds what was evaluated before it. The options'
    /// `cancellation` applies too.
    #[serde(skip)]
    pub cancellation: RouteCancellation,
}

impl CriticalityRequest {
    /// Every pair of `origins` and `destinations`, under `candidates`.
    pub fn matrix(
        origins: Vec<GeoPoint>,
        destinations: Vec<GeoPoint>,
        profile: MobilityProfile,
        candidates: CriticalityCandidates,
    ) -> Self {
        Self {
            origins,
            destinations,
            places: Vec::new(),
            facilities: Vec::new(),
            direction: NearestDirection::FromSource,
            profile,
            options: RouteOptions::default(),
            overlays: Vec::new(),
            departure_at_ms: None,
            candidates,
            max_candidates: None,
            time_budget_ms: None,
            rank_by: CriticalityRank::CutOff,
            limit: None,
            min_change_s: None,
            skip_unaffected_pairs: true,
            include_geometry: true,
            cancellation: RouteCancellation::default(),
        }
    }

    /// Each of `places` to its nearest of `facilities`, under `candidates`.
    pub fn nearest(
        places: Vec<GeoPoint>,
        facilities: Vec<GeoPoint>,
        profile: MobilityProfile,
        candidates: CriticalityCandidates,
    ) -> Self {
        Self::matrix(Vec::new(), Vec::new(), profile, candidates)
            .with_places(places)
            .with_facilities(facilities)
    }

    pub fn with_origins(mut self, origins: impl IntoIterator<Item = GeoPoint>) -> Self {
        self.origins = origins.into_iter().collect();
        self
    }

    pub fn with_destinations(mut self, destinations: impl IntoIterator<Item = GeoPoint>) -> Self {
        self.destinations = destinations.into_iter().collect();
        self
    }

    pub fn with_places(mut self, places: impl IntoIterator<Item = GeoPoint>) -> Self {
        self.places = places.into_iter().collect();
        self
    }

    pub fn with_facilities(mut self, facilities: impl IntoIterator<Item = GeoPoint>) -> Self {
        self.facilities = facilities.into_iter().collect();
        self
    }

    pub fn with_direction(mut self, direction: NearestDirection) -> Self {
        self.direction = direction;
        self
    }

    pub fn with_profile(mut self, profile: MobilityProfile) -> Self {
        self.profile = profile;
        self
    }

    pub fn with_options(mut self, options: RouteOptions) -> Self {
        self.options = options;
        self
    }

    /// Replaces the standing conditions.
    pub fn with_overlays(mut self, overlays: impl IntoIterator<Item = RouteOverlay>) -> Self {
        self.overlays = overlays.into_iter().collect();
        self
    }

    /// Adds a standing condition.
    pub fn with_overlay(mut self, overlay: RouteOverlay) -> Self {
        self.overlays.push(overlay);
        self
    }

    pub fn with_departure_at_ms(mut self, departure_at_ms: i64) -> Self {
        self.departure_at_ms = Some(departure_at_ms);
        self
    }

    pub fn with_candidates(mut self, candidates: CriticalityCandidates) -> Self {
        self.candidates = candidates;
        self
    }

    pub fn with_max_candidates(mut self, max_candidates: usize) -> Self {
        self.max_candidates = Some(max_candidates);
        self
    }

    pub fn with_time_budget_ms(mut self, time_budget_ms: u64) -> Self {
        self.time_budget_ms = Some(time_budget_ms);
        self
    }

    pub fn with_rank_by(mut self, rank_by: CriticalityRank) -> Self {
        self.rank_by = rank_by;
        self
    }

    pub fn with_limit(mut self, limit: usize) -> Self {
        self.limit = Some(limit);
        self
    }

    pub fn with_min_change_s(mut self, min_change_s: f64) -> Self {
        self.min_change_s = Some(min_change_s);
        self
    }

    pub fn with_skip_unaffected_pairs(mut self, skip_unaffected_pairs: bool) -> Self {
        self.skip_unaffected_pairs = skip_unaffected_pairs;
        self
    }

    pub fn with_include_geometry(mut self, include_geometry: bool) -> Self {
        self.include_geometry = include_geometry;
        self
    }

    pub fn with_cancellation(mut self, cancellation: RouteCancellation) -> Self {
        self.cancellation = cancellation;
        self
    }

    fn mode(&self) -> CriticalityMode {
        if self.places.is_empty() && self.facilities.is_empty() {
            CriticalityMode::Matrix
        } else {
            CriticalityMode::Nearest
        }
    }

    /// The baseline matrix, with paths.
    fn baseline(&self) -> RouteMatrixRequest {
        let (sources, targets) = match (self.mode(), self.direction) {
            (CriticalityMode::Matrix, _) => (self.origins.clone(), self.destinations.clone()),
            (CriticalityMode::Nearest, NearestDirection::FromSource) => {
                (self.places.clone(), self.facilities.clone())
            }
            (CriticalityMode::Nearest, NearestDirection::ToSource) => {
                (self.facilities.clone(), self.places.clone())
            }
        };
        let mut request = RouteMatrixRequest::new(sources, targets, self.profile);
        request.options = self.options.clone();
        request.overlays = self.overlays.clone();
        request.departure_at_ms = self.departure_at_ms;
        request.include_edge_ids = true;
        request
    }

    /// Checks the request: origins and destinations, or places and
    /// facilities (not both), no more pairs than a matrix may have
    /// (`limits::MAX_MATRIX_CELLS`), at most `max_candidates` listed
    /// candidates and a `max_candidates` of at most
    /// [`MAX_CRITICALITY_CANDIDATES`], valid geometry and box, a finite
    /// `min_change_s` of at least 0, and the overlays and options a matrix
    /// accepts. [`RoutingEngine::scan_criticality`] runs it first; it fails
    /// later only when `auto` finds more candidates than `max_candidates`.
    pub fn validate(&self) -> Result<(), RouteError> {
        let pairs = !self.origins.is_empty() || !self.destinations.is_empty();
        let places = !self.places.is_empty() || !self.facilities.is_empty();
        if pairs == places
            || (pairs && (self.origins.is_empty() || self.destinations.is_empty()))
            || (places && (self.places.is_empty() || self.facilities.is_empty()))
        {
            return Err(RouteError::InvalidRequest {
                reason: "a criticality scan needs origins and destinations, or places and facilities",
            });
        }
        let max = self
            .max_candidates
            .unwrap_or(DEFAULT_CRITICALITY_MAX_CANDIDATES);
        if max > MAX_CRITICALITY_CANDIDATES {
            return Err(RouteError::RequestTooLarge {
                what: "criticality maxCandidates",
            });
        }
        if self.candidates.listed_count() > max {
            return Err(RouteError::RequestTooLarge {
                what: "criticality candidates",
            });
        }
        if self
            .min_change_s
            .is_some_and(|value| !value.is_finite() || value < 0.0)
        {
            return Err(RouteError::InvalidRequest {
                reason: "criticality minChangeS",
            });
        }
        let geometry_points = self
            .candidates
            .geometries
            .iter()
            .map(|geometry| geometry.points.len())
            .sum::<usize>();
        if geometry_points > MAX_ROUTE_OVERLAY_POINTS
            || self
                .candidates
                .geometries
                .iter()
                .any(|geometry| geometry.projection_distance_m > MAX_ROUTE_PROJECTION_DISTANCE_M)
        {
            return Err(RouteError::RequestTooLarge {
                what: "criticality candidate geometry",
            });
        }
        if self.candidates.geometries.iter().any(|geometry| {
            geometry.points.is_empty() || geometry.points.iter().copied().any(invalid_point)
        }) {
            return Err(RouteError::InvalidRequest {
                reason: "criticality candidate geometry",
            });
        }
        if self
            .candidates
            .auto
            .as_ref()
            .is_some_and(|auto| !auto.bbox.is_valid() || auto.kinds.is_empty())
        {
            return Err(RouteError::InvalidRequest {
                reason: "criticality auto candidates",
            });
        }
        validate_query_overlays(&self.overlays)?;
        self.baseline().validate()
    }
}

/// Which trips a scan measures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum CriticalityMode {
    /// Every origin-destination pair.
    Matrix,
    /// Each place to its nearest facility.
    Nearest,
}

/// Why a scan stopped before evaluating every candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum CriticalityStop {
    /// The request's `timeBudgetMs` ran out.
    TimeBudget,
    /// A cancel token was cancelled.
    Cancelled,
    /// The cancellation's own deadline passed.
    DeadlineExceeded,
}

/// Where a candidate came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum CriticalityCandidateSource {
    Edge,
    OsmWay,
    Geometry,
    Bridge,
    Tunnel,
    Ford,
}

impl From<CriticalityFeature> for CriticalityCandidateSource {
    fn from(feature: CriticalityFeature) -> Self {
        match feature {
            CriticalityFeature::Bridge => Self::Bridge,
            CriticalityFeature::Tunnel => Self::Tunnel,
            CriticalityFeature::Ford => Self::Ford,
        }
    }
}

/// What closing one candidate costs the trips.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct CriticalityImpact {
    /// 1 for the most critical evaluated candidate.
    pub rank: usize,
    /// The candidate's place in the request's order (see
    /// [`CriticalityCandidates`]).
    pub candidate_index: usize,
    pub source: CriticalityCandidateSource,
    /// A geometry candidate's `id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub osm_way_id: Option<i64>,
    /// The name of the first of its roads that has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The package edges the candidate closes; empty when it names none
    /// (then nothing changes).
    pub edge_ids: Vec<u64>,
    /// The candidate's roads, as lines of points (joined where they meet),
    /// unless the request leaves geometry out.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub geometry: Vec<Vec<GeoPoint>>,
    /// Pairs (or places) whose baseline path crosses the candidate.
    pub affected_pair_count: usize,
    /// Of those, the pairs no longer reachable with it closed (places with
    /// no reachable facility).
    pub cut_off_pair_count: usize,
    /// Pairs cut off or at least `minChangeS` slower (or faster).
    pub changed_pair_count: usize,
    /// Extra travel time summed over the pairs still reachable.
    pub total_extra_s: f64,
    /// The largest extra time of a pair still reachable.
    pub worst_extra_s: f64,
    pub total_extra_distance_m: f64,
    /// Places whose nearest facility is another one (or none) with the
    /// candidate closed; 0 for origin-destination pairs.
    pub facility_changed_count: usize,
}

/// The candidates ranked by impact.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct CriticalityResult {
    pub mode: CriticalityMode,
    /// Origin-destination pairs, or places.
    pub pair_count: usize,
    /// Of those, reachable in the baseline (a place with a reachable
    /// facility).
    pub reachable_pair_count: usize,
    pub candidate_count: usize,
    pub evaluated_candidate_count: usize,
    /// Every candidate was evaluated.
    pub complete: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped: Option<CriticalityStop>,
    /// Matrix cells searched again over all evaluated candidates: per
    /// candidate, its affected sources by their targets, or each affected
    /// place with every facility.
    pub recomputed_cell_count: usize,
    /// Reachable pairs (or places) the evaluated candidates left alone
    /// because their baseline paths do not cross them (with
    /// `skipUnaffectedPairs`).
    pub skipped_pair_count: usize,
    /// Evaluated candidates, most critical first, at most `limit`.
    pub candidates: Vec<CriticalityImpact>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unevaluated_candidate_indexes: Vec<usize>,
}

/// A resolved candidate.
struct Candidate {
    source: CriticalityCandidateSource,
    id: Option<String>,
    osm_way_id: Option<i64>,
    /// Sorted, distinct.
    edges: Vec<u64>,
}

/// One trip of the baseline: a matrix cell, or a place's best cell.
#[derive(Clone, Copy)]
struct Trip {
    /// Duration and distance, when reachable.
    travel: Option<(f64, f64)>,
    /// A place's nearest facility.
    facility: Option<usize>,
}

/// What evaluating one candidate found.
#[derive(Default)]
struct Evaluation {
    affected: usize,
    cut_off: usize,
    changed: usize,
    total_extra_s: f64,
    worst_extra_s: f64,
    total_extra_distance_m: f64,
    facility_changed: usize,
    recomputed: usize,
    skipped: usize,
}

/// The parts of a scan every candidate reads.
struct Scan<'a> {
    request: &'a CriticalityRequest,
    mode: CriticalityMode,
    base: RouteMatrixRequest,
    /// Whether the candidate's edges go into the options' blocked edges
    /// (the standing overlays already folded into them) or run as a closure
    /// overlay after the standing ones (when one of those opens edges, whose
    /// order with blocks matters).
    blocks_in_options: bool,
    trips: Vec<Trip>,
    reachable: Vec<usize>,
    /// Per edge, the trips whose baseline path uses it.
    trips_by_edge: FxHashMap<u64, Vec<u32>>,
    min_change_s: f64,
    cancellation: RouteCancellation,
}

impl RoutingEngine {
    /// Closes each candidate road segment in turn and ranks the candidates
    /// by what the closure costs the request's trips (pairs cut off, total
    /// and worst extra time; see [`CriticalityRank`]). Candidates are
    /// evaluated in parallel; only the trips whose baseline path crosses a
    /// candidate are searched again (see the module docs). A time budget or
    /// cancellation stops the scan with the candidates evaluated so far.
    /// A request that fails [`CriticalityRequest::validate`] fails with its
    /// reason; so does one whose baseline fails or is stopped.
    pub fn scan_criticality(
        &self,
        request: CriticalityRequest,
    ) -> Result<CriticalityResult, RouteError> {
        request.validate()?;
        let budget = request
            .time_budget_ms
            .and_then(|ms| clock::now()?.checked_add(Duration::from_millis(ms)));
        let mut cancellation = request
            .cancellation
            .clone()
            .joined(&request.options.cancellation);
        if let Some(ms) = request.time_budget_ms {
            cancellation = cancellation.with_timeout(Duration::from_millis(ms));
        }
        let mode = request.mode();
        let mut base = request.baseline();
        base.options.cancellation = cancellation.clone();
        // Standing overlays fold into the options once, as nearest requests
        // fold theirs, unless one opens edges: an opening wins over a block
        // that starts earlier, so a candidate's closure then runs as an
        // overlay after them.
        let blocks_in_options = !base
            .overlays
            .iter()
            .any(|overlay| overlay.policy == RouteOverlayPolicy::Open);
        if blocks_in_options {
            apply_query_overlays(
                self,
                &base.overlays,
                None,
                base.profile,
                base.departure_at_ms,
                &mut base.options,
            )?;
            base.overlays.clear();
        }
        let baseline = checked_matrix(self, base.clone())?;
        let candidates = self.criticality_candidates(&request)?;

        let trips = baseline_trips(&request, mode, &baseline.cells);
        let mut trips_by_edge = FxHashMap::<u64, Vec<u32>>::default();
        for (index, path) in trip_paths(&request, mode, &baseline.cells, &trips) {
            let mut seen = FxHashSet::default();
            for edge in path {
                if seen.insert(*edge) {
                    trips_by_edge.entry(*edge).or_default().push(index as u32);
                }
            }
        }
        // Without dynamic overlay patches, paths name package edges only;
        // with them, a split edge's pieces may not, so every trip is
        // searched again.
        let skip = request.skip_unaffected_pairs && base.options.dynamic_overlay.is_none();
        let reachable = (0..trips.len())
            .filter(|index| trips[*index].travel.is_some())
            .collect::<Vec<_>>();
        let scan = Scan {
            request: &request,
            mode,
            base,
            blocks_in_options,
            trips,
            reachable,
            trips_by_edge,
            min_change_s: request
                .min_change_s
                .unwrap_or(super::scenario::DEFAULT_SCENARIO_MIN_CHANGE_S),
            cancellation: cancellation.clone(),
        };
        let evaluations = self.package().in_matrix_pool(|| {
            candidates
                .par_iter()
                .map(|candidate| self.evaluate_candidate(&scan, candidate, skip))
                .collect::<Vec<_>>()
        });

        let mut impacts = Vec::new();
        let mut unevaluated = Vec::new();
        let (mut recomputed, mut skipped) = (0, 0);
        for (index, (candidate, evaluation)) in candidates.iter().zip(evaluations).enumerate() {
            let Some(evaluation) = evaluation else {
                unevaluated.push(index);
                continue;
            };
            recomputed += evaluation.recomputed;
            skipped += evaluation.skipped;
            impacts.push(CriticalityImpact {
                rank: 0,
                candidate_index: index,
                source: candidate.source,
                id: candidate.id.clone(),
                osm_way_id: candidate.osm_way_id,
                name: None,
                edge_ids: candidate.edges.clone(),
                geometry: Vec::new(),
                affected_pair_count: evaluation.affected,
                cut_off_pair_count: evaluation.cut_off,
                changed_pair_count: evaluation.changed,
                total_extra_s: evaluation.total_extra_s,
                worst_extra_s: evaluation.worst_extra_s,
                total_extra_distance_m: evaluation.total_extra_distance_m,
                facility_changed_count: evaluation.facility_changed,
            });
        }
        rank(&mut impacts, request.rank_by);
        let evaluated_candidate_count = impacts.len();
        if let Some(limit) = request.limit {
            impacts.truncate(limit);
        }
        for impact in &mut impacts {
            self.describe_candidate(impact, request.include_geometry);
        }
        let stopped = (!unevaluated.is_empty()).then(|| {
            if budget.is_some_and(|budget| clock::now().is_some_and(|now| now >= budget)) {
                CriticalityStop::TimeBudget
            } else if cancellation.token_cancelled() {
                CriticalityStop::Cancelled
            } else {
                CriticalityStop::DeadlineExceeded
            }
        });
        Ok(CriticalityResult {
            mode,
            pair_count: scan.trips.len(),
            reachable_pair_count: scan.reachable.len(),
            candidate_count: candidates.len(),
            evaluated_candidate_count,
            complete: unevaluated.is_empty(),
            stopped,
            recomputed_cell_count: recomputed,
            skipped_pair_count: skipped,
            candidates: impacts,
            unevaluated_candidate_indexes: unevaluated,
        })
    }

    /// The request's candidates, in order (see [`CriticalityCandidates`]).
    fn criticality_candidates(
        &self,
        request: &CriticalityRequest,
    ) -> Result<Vec<Candidate>, RouteError> {
        let listed = &request.candidates;
        let view = self.route_graph_view();
        let mut candidates = Vec::new();
        for edge_id in &listed.edges {
            let mut edges = Vec::new();
            if view.edge_by_id(*edge_id).is_some() {
                edges.push(*edge_id);
                if listed.both_directions {
                    edges.extend(view.opposing_edge_id(*edge_id));
                }
            }
            candidates.push(Candidate {
                source: CriticalityCandidateSource::Edge,
                id: None,
                osm_way_id: None,
                edges: sorted(edges),
            });
        }
        if !listed.osm_way_ids.is_empty() {
            // One pass over the package's edges.
            let wanted = listed.osm_way_ids.iter().copied().collect::<FxHashSet<_>>();
            let mut by_way = FxHashMap::<i64, Vec<u64>>::default();
            let graph = view.routing_package().view();
            for edge in 0..graph.edge_target.len() {
                let way = graph.si_way.get(graph.edge_shared_info[edge] as usize);
                if wanted.contains(&way) {
                    by_way.entry(way).or_default().push(graph.edge_id(edge));
                }
            }
            for way in &listed.osm_way_ids {
                candidates.push(Candidate {
                    source: CriticalityCandidateSource::OsmWay,
                    id: None,
                    osm_way_id: Some(*way),
                    edges: sorted(by_way.get(way).cloned().unwrap_or_default()),
                });
            }
        }
        for geometry in &listed.geometries {
            let projection: RouteOverlayGeometryProjection =
                crate::overlay::project_route_overlay_geometry(
                    view,
                    geometry.geometry_kind,
                    &geometry.points,
                    geometry.projection_distance_m,
                );
            candidates.push(Candidate {
                source: CriticalityCandidateSource::Geometry,
                id: geometry.id.clone(),
                osm_way_id: None,
                edges: projection.edge_ids.into_iter().collect(),
            });
        }
        if let Some(auto) = &listed.auto {
            let bbox = auto.bbox;
            // Per feature and way (or, for a way without an id, per shared
            // road record), the edges inside the box.
            let mut found = BTreeMap::<(CriticalityFeature, i64, u64), Vec<u64>>::new();
            for record in view.candidate_edges_in_envelope(
                bbox.min_lat,
                bbox.min_lng,
                bbox.max_lat,
                bbox.max_lng,
            ) {
                let info = &record.shared_info;
                let Some(feature) = [
                    CriticalityFeature::Bridge,
                    CriticalityFeature::Tunnel,
                    CriticalityFeature::Ford,
                ]
                .into_iter()
                .filter(|feature| auto.kinds.contains(feature))
                .find(|feature| match feature {
                    CriticalityFeature::Bridge => info.is_bridge,
                    CriticalityFeature::Tunnel => info.is_tunnel,
                    CriticalityFeature::Ford => info.has_ford,
                }) else {
                    continue;
                };
                let key = if info.osm_way_id > 0 {
                    (feature, info.osm_way_id, 0)
                } else {
                    (feature, 0, info.shared_edge_info_id)
                };
                found.entry(key).or_default().push(record.edge.edge_id);
            }
            let max = request
                .max_candidates
                .unwrap_or(DEFAULT_CRITICALITY_MAX_CANDIDATES);
            if candidates.len() + found.len() > max {
                return Err(RouteError::RequestTooLarge {
                    what: "criticality candidates",
                });
            }
            for ((feature, way, _), edges) in found {
                candidates.push(Candidate {
                    source: feature.into(),
                    id: None,
                    osm_way_id: (way > 0).then_some(way),
                    edges: sorted(edges),
                });
            }
        }
        if candidates
            .iter()
            .any(|candidate| candidate.edges.len() > MAX_REQUEST_EDGE_CONSTRAINTS)
        {
            return Err(RouteError::RequestTooLarge {
                what: "criticality candidate edges",
            });
        }
        Ok(candidates)
    }

    /// Closes `candidate` and measures the trips it changes; `None` when the
    /// scan was stopped first.
    fn evaluate_candidate(
        &self,
        scan: &Scan<'_>,
        candidate: &Candidate,
        skip: bool,
    ) -> Option<Evaluation> {
        if scan.cancellation.is_cancelled() {
            return None;
        }
        // The trips whose baseline path crosses the candidate: the only
        // ones a closure can change, and with `skip` the only ones searched
        // again.
        let mut crossing = candidate
            .edges
            .iter()
            .filter_map(|edge| scan.trips_by_edge.get(edge))
            .flatten()
            .map(|trip| *trip as usize)
            .collect::<Vec<_>>();
        crossing.sort_unstable();
        crossing.dedup();
        let crossing_count = crossing.len();
        let affected = if skip {
            crossing
        } else {
            scan.reachable.clone()
        };
        let mut evaluation = Evaluation {
            affected: crossing_count,
            skipped: scan.reachable.len() - affected.len(),
            ..Evaluation::default()
        };
        if affected.is_empty() || candidate.edges.is_empty() {
            return Some(evaluation);
        }
        let mut request = scan.base.clone();
        if scan.blocks_in_options {
            request
                .options
                .blocked_edge_ids
                .extend(candidate.edges.iter().copied());
        } else {
            let mut closure = RouteOverlay::new(
                RouteOverlayGeometryKind::Point,
                Vec::new(),
                RouteOverlayPolicy::NoGo,
                0,
            );
            closure.edges = candidate
                .edges
                .iter()
                .map(|edge_id| RouteEdgeRange {
                    edge_id: *edge_id,
                    start_fraction: 0.0,
                    end_fraction: 1.0,
                })
                .collect();
            request.overlays.push(closure);
        }
        request.include_edge_ids = false;
        // The affected trips' sources and targets: a matrix of the pairs'
        // sources by their targets, or of the places with every facility.
        let target_count = scan.base.targets.len();
        let (sources, targets) = match (scan.mode, scan.request.direction) {
            (CriticalityMode::Matrix, _) => (
                distinct(affected.iter().map(|trip| trip / target_count)),
                distinct(affected.iter().map(|trip| trip % target_count)),
            ),
            (CriticalityMode::Nearest, NearestDirection::FromSource) => {
                (affected.clone(), (0..target_count).collect())
            }
            (CriticalityMode::Nearest, NearestDirection::ToSource) => {
                ((0..scan.base.sources.len()).collect(), affected.clone())
            }
        };
        request.sources = sources
            .iter()
            .map(|index| scan.base.sources[*index])
            .collect();
        request.targets = targets
            .iter()
            .map(|index| scan.base.targets[*index])
            .collect();
        let result = self.matrix(request);
        if scan.cancellation.is_cancelled() {
            return None;
        }
        evaluation.recomputed = result.cells.len();
        let cell = |source: usize, target: usize| -> &RouteMatrixCell {
            let source = sources.binary_search(&source).expect("an affected source");
            let target = targets.binary_search(&target).expect("an affected target");
            &result.cells[source * targets.len() + target]
        };
        for trip in affected {
            let before = scan.trips[trip];
            let Some((before_s, before_m)) = before.travel else {
                continue;
            };
            let after = match scan.mode {
                CriticalityMode::Matrix => Trip {
                    travel: travel(cell(trip / target_count, trip % target_count)),
                    facility: None,
                },
                CriticalityMode::Nearest => {
                    let facility_count = match scan.request.direction {
                        NearestDirection::FromSource => target_count,
                        NearestDirection::ToSource => scan.base.sources.len(),
                    };
                    best(
                        (0..facility_count).map(|facility| match scan.request.direction {
                            NearestDirection::FromSource => (facility, cell(trip, facility)),
                            NearestDirection::ToSource => (facility, cell(facility, trip)),
                        }),
                    )
                }
            };
            if before.facility != after.facility {
                evaluation.facility_changed += 1;
            }
            match after.travel {
                None => {
                    evaluation.cut_off += 1;
                    evaluation.changed += 1;
                }
                Some((after_s, after_m)) => {
                    let extra = after_s - before_s;
                    evaluation.total_extra_s += extra;
                    evaluation.total_extra_distance_m += after_m - before_m;
                    if extra > evaluation.worst_extra_s {
                        evaluation.worst_extra_s = extra;
                    }
                    if extra.abs() >= scan.min_change_s.max(f64::EPSILON) {
                        evaluation.changed += 1;
                    }
                }
            }
        }
        Some(evaluation)
    }

    /// Fills a returned candidate's name and (with `geometry`) its lines.
    fn describe_candidate(&self, impact: &mut CriticalityImpact, geometry: bool) {
        let view = self.route_graph_view();
        let mut shared = BTreeSet::new();
        let mut lines = Vec::new();
        for edge_id in &impact.edge_ids {
            let Some(record) = view.edge_by_id(*edge_id) else {
                continue;
            };
            let info = &record.shared_info;
            if impact.name.is_none() {
                impact.name = info.name.as_deref().map(str::to_string);
            }
            // Both directions share one stored shape.
            if geometry && shared.insert(info.shared_edge_info_id) {
                lines.push(
                    info.geometry
                        .iter()
                        .map(|(lat, lng)| GeoPoint::new(*lat, *lng))
                        .collect::<Vec<_>>(),
                );
            }
        }
        impact.geometry = join_lines(lines);
    }
}

/// The baseline's trips: each cell, or each place's best cell.
fn baseline_trips(
    request: &CriticalityRequest,
    mode: CriticalityMode,
    cells: &[RouteMatrixCell],
) -> Vec<Trip> {
    match mode {
        CriticalityMode::Matrix => cells
            .iter()
            .map(|cell| Trip {
                travel: travel(cell),
                facility: None,
            })
            .collect(),
        CriticalityMode::Nearest => {
            let (places, facilities) = (request.places.len(), request.facilities.len());
            (0..places)
                .map(|place| {
                    best((0..facilities).map(|facility| {
                        let index = match request.direction {
                            NearestDirection::FromSource => place * facilities + facility,
                            NearestDirection::ToSource => facility * places + place,
                        };
                        (facility, &cells[index])
                    }))
                })
                .collect()
        }
    }
}

/// Each reachable trip's baseline path.
fn trip_paths<'c>(
    request: &CriticalityRequest,
    mode: CriticalityMode,
    cells: &'c [RouteMatrixCell],
    trips: &[Trip],
) -> Vec<(usize, &'c [u64])> {
    trips
        .iter()
        .enumerate()
        .filter(|(_, trip)| trip.travel.is_some())
        .map(|(index, trip)| {
            let cell = match mode {
                CriticalityMode::Matrix => &cells[index],
                CriticalityMode::Nearest => {
                    let (places, facilities) = (request.places.len(), request.facilities.len());
                    let facility = trip.facility.expect("a reachable place has a facility");
                    match request.direction {
                        NearestDirection::FromSource => &cells[index * facilities + facility],
                        NearestDirection::ToSource => &cells[facility * places + index],
                    }
                }
            };
            (index, cell.edge_ids.as_slice())
        })
        .collect()
}

/// A reachable cell's duration and distance.
fn travel(cell: &RouteMatrixCell) -> Option<(f64, f64)> {
    if cell.status != RouteMatrixCellStatus::Reachable {
        return None;
    }
    Some((cell.duration_s?, cell.distance_m?))
}

/// The cheapest reachable facility, ties by index (as nearest requests
/// choose).
fn best<'c>(cells: impl Iterator<Item = (usize, &'c RouteMatrixCell)>) -> Trip {
    let mut best: Option<(f64, usize, (f64, f64))> = None;
    for (facility, cell) in cells {
        let (Some(travel), Some(cost)) = (travel(cell), cell.cost) else {
            continue;
        };
        if best.is_none_or(|(least, _, _)| cost < least) {
            best = Some((cost, facility, travel));
        }
    }
    Trip {
        travel: best.map(|(_, _, travel)| travel),
        facility: best.map(|(_, facility, _)| facility),
    }
}

fn sorted(mut edges: Vec<u64>) -> Vec<u64> {
    edges.sort_unstable();
    edges.dedup();
    edges
}

fn distinct(indexes: impl Iterator<Item = usize>) -> Vec<usize> {
    let mut indexes = indexes.collect::<Vec<_>>();
    indexes.sort_unstable();
    indexes.dedup();
    indexes
}

/// Orders `impacts` most critical first and numbers them.
fn rank(impacts: &mut [CriticalityImpact], by: CriticalityRank) {
    impacts.sort_by(|a, b| {
        let cut = b.cut_off_pair_count.cmp(&a.cut_off_pair_count);
        let total = b.total_extra_s.total_cmp(&a.total_extra_s);
        let worst = b.worst_extra_s.total_cmp(&a.worst_extra_s);
        match by {
            CriticalityRank::CutOff => cut.then(total).then(worst),
            CriticalityRank::TotalExtraTime => total.then(cut).then(worst),
            CriticalityRank::WorstExtraTime => worst.then(cut).then(total),
        }
        .then(a.candidate_index.cmp(&b.candidate_index))
    });
    for (index, impact) in impacts.iter_mut().enumerate() {
        impact.rank = index + 1;
    }
}

/// Joins lines that meet end to start (or end to end) into longer lines, in
/// order: one line per stretch of road.
fn join_lines(lines: Vec<Vec<GeoPoint>>) -> Vec<Vec<GeoPoint>> {
    let mut joined: Vec<Vec<GeoPoint>> = Vec::new();
    for line in lines.into_iter().filter(|line| line.len() >= 2) {
        joined.push(line);
        // Keep joining the newest line with an earlier one while one meets
        // it; the joined line takes the earlier one's place.
        let mut current = joined.len() - 1;
        loop {
            let line = &joined[current];
            let found = (0..joined.len()).find(|index| {
                let other = &joined[*index];
                *index != current
                    && (other.last() == line.first()
                        || other.last() == line.last()
                        || other.first() == line.last()
                        || other.first() == line.first())
            });
            let Some(position) = found else {
                break;
            };
            let (keep, drop) = (position.min(current), position.max(current));
            let removed = joined.remove(drop);
            let (mut other, mut line) = if drop == current {
                (std::mem::take(&mut joined[keep]), removed)
            } else {
                (removed, std::mem::take(&mut joined[keep]))
            };
            if other.last() == line.first() {
                other.extend(line.into_iter().skip(1));
            } else if other.last() == line.last() {
                line.reverse();
                other.extend(line.into_iter().skip(1));
            } else if other.first() == line.last() {
                line.extend(other.into_iter().skip(1));
                other = line;
            } else {
                line.reverse();
                line.extend(other.into_iter().skip(1));
                other = line;
            }
            joined[keep] = other;
            current = keep;
        }
    }
    joined
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(points: &[(f64, f64)]) -> Vec<GeoPoint> {
        points
            .iter()
            .map(|(lat, lng)| GeoPoint::new(*lat, *lng))
            .collect()
    }

    #[test]
    fn lines_join_where_they_meet_whichever_way_they_run() {
        let joined = join_lines(vec![
            line(&[(0.0, 0.0), (0.0, 1.0)]),
            line(&[(0.0, 2.0), (0.0, 1.0)]),
            line(&[(5.0, 5.0), (5.0, 6.0)]),
            line(&[(0.0, 2.0), (0.0, 3.0)]),
        ]);
        assert_eq!(joined.len(), 2);
        assert_eq!(
            joined[0],
            line(&[(0.0, 0.0), (0.0, 1.0), (0.0, 2.0), (0.0, 3.0)])
        );
        assert_eq!(joined[1], line(&[(5.0, 5.0), (5.0, 6.0)]));
    }

    #[test]
    fn ranks_follow_the_chosen_measure_then_the_others() {
        let impact = |index: usize, cut: usize, total: f64, worst: f64| CriticalityImpact {
            rank: 0,
            candidate_index: index,
            source: CriticalityCandidateSource::Edge,
            id: None,
            osm_way_id: None,
            name: None,
            edge_ids: Vec::new(),
            geometry: Vec::new(),
            affected_pair_count: 0,
            cut_off_pair_count: cut,
            changed_pair_count: 0,
            total_extra_s: total,
            worst_extra_s: worst,
            total_extra_distance_m: 0.0,
            facility_changed_count: 0,
        };
        let order = |by| {
            let mut impacts = vec![
                impact(0, 0, 500.0, 100.0),
                impact(1, 2, 10.0, 10.0),
                impact(2, 0, 100.0, 300.0),
                impact(3, 0, 0.0, 0.0),
            ];
            rank(&mut impacts, by);
            assert_eq!(impacts[0].rank, 1);
            impacts
                .iter()
                .map(|impact| impact.candidate_index)
                .collect::<Vec<_>>()
        };
        assert_eq!(order(CriticalityRank::CutOff), [1, 0, 2, 3]);
        assert_eq!(order(CriticalityRank::TotalExtraTime), [0, 2, 1, 3]);
        assert_eq!(order(CriticalityRank::WorstExtraTime), [2, 0, 1, 3]);
    }
}
