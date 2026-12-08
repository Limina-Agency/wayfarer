//! Matrix and isochrone requests and results.

use super::*;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RouteMatrixRequest {
    pub sources: Vec<GeoPoint>,
    pub targets: Vec<GeoPoint>,
    pub profile: MobilityProfile,
    #[serde(default)]
    pub options: RouteOptions,
    /// Closures and other overlays, as geometry or package edges, applied as
    /// a route applies them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overlays: Vec<crate::RouteOverlay>,
    /// The time overlay windows and conditional restrictions (read in the
    /// package's local time) are evaluated at (UTC ms), unless the costing
    /// options set `conditional_restriction_eval_at_ms`. Absent both, no
    /// conditional restriction applies and an overlay with a time window is
    /// refused: the engine doesn't read the clock.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub departure_at_ms: Option<i64>,
    /// Traffic speeds (see [`crate::traffic`]): rules that set edge speeds by
    /// road class, area, edge or OSM way, in weekly time bands of the
    /// package's local time, evaluated once at the request's evaluation time
    /// (`departure_at_ms`). Absent: the profile's own speeds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub traffic_speeds: Option<crate::TrafficSpeedsRef>,
    /// `false` leaves out the cells' `edge_ids` (the search is the same; the
    /// output is smaller).
    #[serde(default = "include_edge_ids", skip_serializing_if = "is_true")]
    pub include_edge_ids: bool,
    /// A cut-off in seconds: a cell whose path takes longer is not needed,
    /// and is reported `unreachable` with the failure reason
    /// `beyond_limit` (see [`RouteMatrixCell::beyond_limit`]). Every other
    /// cell is the one the matrix gives without the cut-off. Searches stop
    /// once nothing within it is left, so a catchment matrix (every school
    /// within 30 minutes) costs a fraction of the full one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_duration_s: Option<f64>,
    /// A cut-off in metres along the path, as [`Self::max_duration_s`] is
    /// in seconds; with both, a cell must be within both.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_distance_m: Option<f64>,
}

wayfarer_package::with_setters!(RouteMatrixRequest {
    with_sources(sources: impl IntoIterator<Item = GeoPoint>),
    with_targets(targets: impl IntoIterator<Item = GeoPoint>),
    with_profile(profile: MobilityProfile),
    with_options(options: RouteOptions),
    with_overlays(overlays: impl IntoIterator<Item = crate::RouteOverlay>),
    with_departure_at_ms(departure_at_ms: Some(i64)),
    with_include_edge_ids(include_edge_ids: bool),
});

impl RouteMatrixRequest {
    pub fn new(sources: Vec<GeoPoint>, targets: Vec<GeoPoint>, profile: MobilityProfile) -> Self {
        Self {
            sources,
            targets,
            profile,
            options: RouteOptions::default(),
            overlays: Vec::new(),
            departure_at_ms: None,
            traffic_speeds: None,
            include_edge_ids: true,
            max_duration_s: None,
            max_distance_m: None,
        }
    }

    /// The request with a cut-off in seconds ([`Self::max_duration_s`]).
    pub fn with_max_duration_s(mut self, max_duration_s: Option<f64>) -> Self {
        self.max_duration_s = max_duration_s;
        self
    }

    /// The request with a cut-off in metres ([`Self::max_distance_m`]).
    pub fn with_max_distance_m(mut self, max_distance_m: Option<f64>) -> Self {
        self.max_distance_m = max_distance_m;
        self
    }
}

fn include_edge_ids() -> bool {
    true
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn is_true(value: &bool) -> bool {
    *value
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RouteMatrixCellStatus {
    Reachable,
    Unreachable,
    NoCandidate,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RouteMatrixCell {
    pub source_index: usize,
    pub target_index: usize,
    pub status: RouteMatrixCellStatus,
    #[serde(default)]
    pub distance_m: Option<f64>,
    #[serde(default)]
    pub duration_s: Option<f64>,
    #[serde(default)]
    pub cost: Option<f64>,
    #[serde(default)]
    pub edge_ids: Vec<u64>,
    #[serde(default)]
    pub failure_reason: Option<String>,
}

impl RouteMatrixCell {
    /// The failure reason of a cell beyond the request's cut-off
    /// ([`RouteMatrixRequest::max_duration_s`] and `max_distance_m`).
    pub const BEYOND_LIMIT: &'static str = "beyond_limit";

    /// Whether the cell has no path within the request's cut-off: its path
    /// takes longer or is longer than the cut-off allows, or there is none
    /// at all (a search that stops at the cut-off cannot tell the two
    /// apart). Its status is `unreachable`, its reason
    /// [`Self::BEYOND_LIMIT`].
    pub fn beyond_limit(&self) -> bool {
        self.status == RouteMatrixCellStatus::Unreachable
            && self.failure_reason.as_deref() == Some(Self::BEYOND_LIMIT)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RouteMatrixResult {
    pub source_count: usize,
    pub target_count: usize,
    pub cells: Vec<RouteMatrixCell>,
    /// Source rows searched.
    #[serde(default)]
    pub source_expansion_count: usize,
    /// Out-edges examined, summed over every search of the request (see
    /// `RouteOptions::max_visited_edge_count` for what one search is).
    #[serde(default)]
    pub visited_edge_count: usize,
    #[serde(default)]
    pub settled_node_count: usize,
    /// Per source, the correlation distance its snapping widened to (300 m,
    /// 1 km, or a SAR request's `off_network` reach) because no candidate
    /// within `max_correlation_distance_m` was connected to the network, or
    /// none; empty (and absent from JSON) when no source widened.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_expanded_correlation_distances_m: Vec<Option<u32>>,
    /// [`Self::source_expanded_correlation_distances_m`] for the targets.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub target_expanded_correlation_distances_m: Vec<Option<u32>>,
}

/// What [`crate::RoutingEngine::matrix_for_each`] returns once it has
/// handed over every cell: a [`RouteMatrixResult`] without its cells, and
/// the request's failure. A library type (the cells themselves are the
/// wire's [`RouteMatrixCell`]s).
#[derive(Debug, Clone, PartialEq)]
pub struct RouteMatrixSummary {
    pub source_count: usize,
    pub target_count: usize,
    /// [`RouteMatrixResult::source_expansion_count`].
    pub source_expansion_count: usize,
    /// [`RouteMatrixResult::visited_edge_count`].
    pub visited_edge_count: usize,
    pub settled_node_count: usize,
    /// [`RouteMatrixResult::source_expanded_correlation_distances_m`].
    pub source_expanded_correlation_distances_m: Vec<Option<u32>>,
    /// [`RouteMatrixResult::target_expanded_correlation_distances_m`].
    pub target_expanded_correlation_distances_m: Vec<Option<u32>>,
    /// Why the request failed as a whole (every cell handed over failed with
    /// it, or, for one too large, none was), or none.
    pub error: Option<RouteError>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RouteIsochroneMetric {
    Cost,
    TimeSeconds,
    /// Metres along the cheapest path (as time is: labels are ordered by
    /// cost whatever the metric).
    DistanceM,
}

/// How an isochrone expansion orders the paths it extends.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RouteIsochroneOrder {
    /// By cost, as routes choose: each edge is reached along its cheapest
    /// path, and time and distance contours measure that path.
    #[default]
    Cost,
    /// By travel time (fastest-time contours): each edge is reached along
    /// its fastest path, and cost and distance contours measure that path.
    /// Time starts at each origin's nearest road (farther candidates are
    /// not seeded), plus the origin's `startOffsetS`.
    Time,
}

impl RouteIsochroneOrder {
    fn is_cost(&self) -> bool {
        *self == Self::Cost
    }
}

/// Which way an isochrone measures travel.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RouteIsochroneDirection {
    /// From the origins: each edge at the cost, time or distance of getting
    /// there from the nearest origin.
    #[default]
    Forward,
    /// To the origins (arrive-at, "where could they have come from"): each
    /// edge at the cost, time or distance of getting from it to the nearest
    /// origin, along one-way streets and turn restrictions as a route there
    /// would go. Each origin snaps as a route destination does, its costed
    /// access stretch is the last of the trip, and a `startOffsetS` is added
    /// to that origin's values as time still to come after arriving.
    Reverse,
}

impl RouteIsochroneDirection {
    fn is_forward(&self) -> bool {
        *self == Self::Forward
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RouteIsochroneContour {
    pub contour: f64,
    pub metric: RouteIsochroneMetric,
}

impl RouteIsochroneContour {
    pub fn new(contour: f64, metric: RouteIsochroneMetric) -> Self {
        Self { contour, metric }
    }

    /// A contour at `seconds` of travel time.
    pub fn time_s(seconds: f64) -> Self {
        Self::new(seconds, RouteIsochroneMetric::TimeSeconds)
    }

    /// A contour at `metres` along the cheapest path.
    pub fn distance_m(metres: f64) -> Self {
        Self::new(metres, RouteIsochroneMetric::DistanceM)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RouteIsochroneRequest {
    /// The first origin. With `origins`, it is origin 0 of several.
    pub origin: GeoPoint,
    /// More origins after `origin`, at most 64 in all
    /// (`limits::MAX_ISOCHRONE_ORIGINS`): the isochrone is everywhere
    /// reachable from any of them, each edge at its least value from any
    /// origin. Each origin snaps as `origin` does, and a farther candidate's
    /// approach cost is relative to its own origin's nearest one. Every
    /// origin must snap, or the request fails with `no_candidate`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub origins: Vec<RouteIsochroneOrigin>,
    pub profile: MobilityProfile,
    pub contours: Vec<RouteIsochroneContour>,
    #[serde(default)]
    pub options: RouteOptions,
    /// Expansion budget: the most out-edges the search may examine (the
    /// result's `visited_edge_count`). When the next edge would exceed it, the
    /// search stops and the result is marked `truncated`; its buckets then hold
    /// only what was reached so far. `options.max_visited_edge_count` does not
    /// apply to isochrones.
    #[serde(default)]
    pub max_expansion_edge_count: Option<usize>,
    /// Closures and other overlays, as geometry or package edges, applied as
    /// a route applies them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overlays: Vec<crate::RouteOverlay>,
    /// The time overlay windows and conditional restrictions (read in the
    /// package's local time) are evaluated at (UTC ms), unless the costing
    /// options set `conditional_restriction_eval_at_ms`. Absent both, no
    /// conditional restriction applies and an overlay with a time window is
    /// refused: the engine doesn't read the clock.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub departure_at_ms: Option<i64>,
    /// Traffic speeds (see [`crate::traffic`]): rules that set edge speeds by
    /// road class, area, edge or OSM way, in weekly time bands of the
    /// package's local time, evaluated once at the request's evaluation time
    /// (`departure_at_ms`). Absent: the profile's own speeds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub traffic_speeds: Option<crate::TrafficSpeedsRef>,
    /// `false` leaves out the buckets' `edge_ids`; boundary fragments keep
    /// theirs (the search is the same; the output is smaller).
    #[serde(default = "include_edge_ids", skip_serializing_if = "is_true")]
    pub include_edge_ids: bool,
    /// How the expansion orders paths: by cost (default) or by travel time
    /// (fastest-time contours, which start offsets need).
    #[serde(default, skip_serializing_if = "RouteIsochroneOrder::is_cost")]
    pub order: RouteIsochroneOrder,
    /// `true` reports which origin reaches each edge first on each bucket's
    /// metric (`edgeOrigins`, parallel to `edgeIds`) and which origin's
    /// path each boundary fragment ends (`origin`); 0 is `origin`, 1 the
    /// first of `origins`, and so on.
    #[serde(default, skip_serializing_if = "is_false")]
    pub include_origins: bool,
    /// Draws each bucket as a GeoJSON `MultiPolygon` (`polygon`): the
    /// area within a short walk of the roads the bucket reaches. Left out
    /// (the default), buckets carry no polygon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub polygons: Option<RouteIsochronePolygonOptions>,
    /// `reverse` measures travel to the origins instead of from them (see
    /// [`RouteIsochroneDirection`]); every other field keeps its meaning,
    /// with an edge's value taken at its start (the whole edge is still to
    /// travel). A boundary fragment then runs against the edge's direction:
    /// from `startFraction` (at `startMetric`, nearer the origin) back to
    /// the lower `endFraction`, where the contour is reached.
    #[serde(default, skip_serializing_if = "RouteIsochroneDirection::is_forward")]
    pub direction: RouteIsochroneDirection,
}

wayfarer_package::with_setters!(RouteIsochroneRequest {
    with_origin(origin: GeoPoint),
    with_origins(origins: impl IntoIterator<Item = RouteIsochroneOrigin>),
    with_profile(profile: MobilityProfile),
    with_contours(contours: impl IntoIterator<Item = RouteIsochroneContour>),
    with_options(options: RouteOptions),
    with_max_expansion_edge_count(max_expansion_edge_count: Some(usize)),
    with_overlays(overlays: impl IntoIterator<Item = crate::RouteOverlay>),
    with_departure_at_ms(departure_at_ms: Some(i64)),
    with_include_edge_ids(include_edge_ids: bool),
    with_order(order: RouteIsochroneOrder),
    with_include_origins(include_origins: bool),
    with_polygons(polygons: Some(RouteIsochronePolygonOptions)),
    with_direction(direction: RouteIsochroneDirection),
});

/// How an isochrone draws its buckets as polygons (see
/// `RouteIsochroneRequest::polygons`). The polygon is drawn on a square grid
/// over the reached roads: a grid node is inside when it lies within
/// `spread_m` of a reached road, where on a boundary fragment the spread
/// shrinks to what remains of the contour at the profile's off-road pace
/// (metres for a distance contour), down to nothing where the fragment ends.
/// Rings follow the grid (marching squares), so the polygon is exact only to
/// about a cell; they never touch, before or after rounding. The bucket's `edgeIds` and boundary fragments stay the
/// exact answer; the polygon is a function of them and the package's road
/// shapes. Every value is optional; the result's `polygons` echoes the
/// values used.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RouteIsochronePolygonOptions {
    /// The grid's cell size in metres, from 2 to 10,000. By default the
    /// larger side of the reached area over 256, rounded up to whole metres
    /// and kept within 10 m to 500 m.
    /// A grid that would exceed `limits::MAX_ISOCHRONE_POLYGON_GRID_NODES`
    /// nodes takes larger cells.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution_m: Option<f64>,
    /// How far off a reached road the polygon reaches, in metres, at most
    /// 10,000. By default 1.5 cells; never less than 0.75 of a cell, so
    /// that every reached road meets the grid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spread_m: Option<f64>,
    /// Drops each polygon whose area is less than this share of the largest
    /// polygon's in its bucket (0 to 1; by default 0, which keeps every
    /// one). Holes are kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub denoise: Option<f64>,
}

wayfarer_package::with_setters!(RouteIsochronePolygonOptions {
    with_resolution_m(resolution_m: Some(f64)),
    with_spread_m(spread_m: Some(f64)),
    with_denoise(denoise: Some(f64)),
});

/// One more origin of a multi-origin isochrone (see
/// `RouteIsochroneRequest::origins`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RouteIsochroneOrigin {
    pub point: GeoPoint,
    /// Seconds after the other origins' start that this one starts ("team 3
    /// leaves in 10 minutes"): its time contours are that much shorter.
    /// Needs `order: time`; finite and not negative.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_offset_s: Option<f64>,
}

impl RouteIsochroneOrigin {
    pub fn new(point: GeoPoint) -> Self {
        Self {
            point,
            start_offset_s: None,
        }
    }
}

wayfarer_package::with_setters!(RouteIsochroneOrigin {
    with_start_offset_s(start_offset_s: Some(f64)),
});

impl RouteIsochroneRequest {
    pub fn new(
        origin: GeoPoint,
        profile: MobilityProfile,
        contours: Vec<RouteIsochroneContour>,
    ) -> Self {
        Self {
            origin,
            origins: Vec::new(),
            profile,
            contours,
            options: RouteOptions::default(),
            max_expansion_edge_count: None,
            overlays: Vec::new(),
            departure_at_ms: None,
            traffic_speeds: None,
            include_edge_ids: true,
            order: RouteIsochroneOrder::Cost,
            include_origins: false,
            polygons: None,
            direction: RouteIsochroneDirection::Forward,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RouteIsochroneBucket {
    pub contour: f64,
    pub metric: RouteIsochroneMetric,
    pub edge_ids: Vec<u64>,
    /// With `includeOrigins`, the origin that reaches each of `edge_ids`
    /// first on this bucket's metric, parallel to it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub edge_origins: Vec<u16>,
    #[serde(default)]
    pub boundary_fragments: Vec<RouteIsochroneBoundaryFragment>,
    /// With `polygons`, the bucket drawn as a GeoJSON `MultiPolygon` (see
    /// `RouteIsochronePolygonOptions`); empty when the bucket reaches
    /// nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub polygon: Option<crate::GeoJsonMultiPolygon>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RouteIsochroneBoundaryFragment {
    /// The edge the contour crosses: it is reached from `start` (at
    /// `startFraction`, where the path's value is `startMetric`) to `end`
    /// (at `endFraction`, where it reaches the contour, `endMetric`). In a
    /// reverse isochrone `endFraction` is below `startFraction`.
    pub edge_id: u64,
    pub start: GeoPoint,
    pub end: GeoPoint,
    pub start_fraction: f64,
    pub end_fraction: f64,
    pub start_metric: f64,
    pub end_metric: f64,
    /// With `includeOrigins`, the origin whose path the fragment ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RouteIsochroneResult {
    pub origin: CorrelatedLocation,
    /// Where each of the request's `origins` snapped, in order (origin 0 is
    /// `origin`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub origins: Vec<CorrelatedLocation>,
    pub buckets: Vec<RouteIsochroneBucket>,
    pub visited_edge_count: usize,
    pub settled_node_count: usize,
    /// The search stopped at `max_expansion_edge_count` before exhausting the
    /// largest contour: buckets and boundary fragments are incomplete (every
    /// edge listed is reachable, but some reachable edges are missing).
    #[serde(default)]
    pub truncated: bool,
    /// With the request's `polygons`, the polygon options as applied: the
    /// grid's cell size, the spread and the denoise share.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub polygons: Option<RouteIsochronePolygonOptions>,
}

/// An isochrone whose origin is an area (polygon reachability): every road
/// with a stretch inside the polygon starts at zero, so the buckets say how
/// far one gets from anywhere in the area (`forward`) or, with `reverse`,
/// how soon one reaches the area from anywhere (how fast any team can reach
/// a search area). A road is covered at no cost over its stretch inside;
/// forward, it is left from where its last stretch inside ends, and in
/// reverse it is arrived at up to where its first stretch inside starts.
/// Every other field means what it does on [`RouteIsochroneRequest`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RouteAreaIsochroneRequest {
    /// The area: a ring of 3 to 4096 points
    /// (`limits::MAX_REQUEST_DYNAMIC_GEOMETRY_POINTS`), closed or not, that
    /// spans some area. A ring that crosses itself counts by the even-odd
    /// rule. A request whose area no road of the profile enters fails with
    /// `no_candidate` for endpoint `area`.
    pub area: Vec<GeoPoint>,
    pub profile: MobilityProfile,
    pub contours: Vec<RouteIsochroneContour>,
    /// `reverse` measures travel to the area instead of from it.
    #[serde(default, skip_serializing_if = "RouteIsochroneDirection::is_forward")]
    pub direction: RouteIsochroneDirection,
    #[serde(default)]
    pub options: RouteOptions,
    #[serde(default)]
    pub max_expansion_edge_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overlays: Vec<crate::RouteOverlay>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub departure_at_ms: Option<i64>,
    /// Traffic speeds (see [`crate::traffic`]): rules that set edge speeds by
    /// road class, area, edge or OSM way, in weekly time bands of the
    /// package's local time, evaluated once at the request's evaluation time
    /// (`departure_at_ms`). Absent: the profile's own speeds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub traffic_speeds: Option<crate::TrafficSpeedsRef>,
    #[serde(default = "include_edge_ids", skip_serializing_if = "is_true")]
    pub include_edge_ids: bool,
    #[serde(default, skip_serializing_if = "RouteIsochroneOrder::is_cost")]
    pub order: RouteIsochroneOrder,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub polygons: Option<RouteIsochronePolygonOptions>,
}

wayfarer_package::with_setters!(RouteAreaIsochroneRequest {
    with_area(area: impl IntoIterator<Item = GeoPoint>),
    with_profile(profile: MobilityProfile),
    with_contours(contours: impl IntoIterator<Item = RouteIsochroneContour>),
    with_direction(direction: RouteIsochroneDirection),
    with_options(options: RouteOptions),
    with_max_expansion_edge_count(max_expansion_edge_count: Some(usize)),
    with_overlays(overlays: impl IntoIterator<Item = crate::RouteOverlay>),
    with_departure_at_ms(departure_at_ms: Some(i64)),
    with_include_edge_ids(include_edge_ids: bool),
    with_order(order: RouteIsochroneOrder),
    with_polygons(polygons: Some(RouteIsochronePolygonOptions)),
});

impl RouteAreaIsochroneRequest {
    /// A forward request with default options.
    pub fn new(
        area: Vec<GeoPoint>,
        profile: MobilityProfile,
        contours: Vec<RouteIsochroneContour>,
    ) -> Self {
        Self {
            area,
            profile,
            contours,
            direction: RouteIsochroneDirection::Forward,
            options: RouteOptions::default(),
            max_expansion_edge_count: None,
            overlays: Vec::new(),
            departure_at_ms: None,
            traffic_speeds: None,
            include_edge_ids: true,
            order: RouteIsochroneOrder::Cost,
            polygons: None,
        }
    }
}

/// An area isochrone's buckets (see [`RouteAreaIsochroneRequest`]). A road
/// wholly inside the area is in every bucket, at zero, and carries no
/// boundary fragment.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RouteAreaIsochroneResult {
    /// How many directed edges the profile may use have a stretch inside the
    /// area (the expansion's seeds).
    pub area_edge_count: usize,
    pub buckets: Vec<RouteIsochroneBucket>,
    pub visited_edge_count: usize,
    pub settled_node_count: usize,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub polygons: Option<RouteIsochronePolygonOptions>,
}

/// Which way a nearest-targets request measures travel.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum NearestDirection {
    /// From the source to each target (where can I get to soonest).
    #[default]
    FromSource,
    /// From each target to the source (which targets get here soonest).
    ToSource,
}

/// The `k` targets cheapest to travel to from `source` (or from which to
/// travel to it), by route cost ([`crate::RoutingEngine::nearest`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NearestRequest {
    pub source: GeoPoint,
    pub targets: Vec<GeoPoint>,
    /// How many targets to return, at least 1 and at most `targets`' count.
    pub k: usize,
    pub profile: MobilityProfile,
    #[serde(default)]
    pub direction: NearestDirection,
    #[serde(default)]
    pub options: RouteOptions,
    /// Closures and other overlays, as geometry or package edges, applied as
    /// a route applies them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overlays: Vec<crate::RouteOverlay>,
    /// The time overlay windows and conditional restrictions (read in the
    /// package's local time) are evaluated at (UTC ms), unless the costing
    /// options set `conditional_restriction_eval_at_ms`. Absent both, no
    /// conditional restriction applies and an overlay with a time window is
    /// refused: the engine doesn't read the clock.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub departure_at_ms: Option<i64>,
    /// Traffic speeds (see [`crate::traffic`]): rules that set edge speeds by
    /// road class, area, edge or OSM way, in weekly time bands of the
    /// package's local time, evaluated once at the request's evaluation time
    /// (`departure_at_ms`). Absent: the profile's own speeds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub traffic_speeds: Option<crate::TrafficSpeedsRef>,
    /// `false` leaves out the hits' `edge_ids` (the search is the same; the
    /// output is smaller).
    #[serde(default = "include_edge_ids", skip_serializing_if = "is_true")]
    pub include_edge_ids: bool,
}

wayfarer_package::with_setters!(NearestRequest {
    with_source(source: GeoPoint),
    with_targets(targets: impl IntoIterator<Item = GeoPoint>),
    with_k(k: usize),
    with_profile(profile: MobilityProfile),
    with_direction(direction: NearestDirection),
    with_options(options: RouteOptions),
    with_overlays(overlays: impl IntoIterator<Item = crate::RouteOverlay>),
    with_departure_at_ms(departure_at_ms: Some(i64)),
    with_include_edge_ids(include_edge_ids: bool),
});

impl NearestRequest {
    pub fn new(
        source: GeoPoint,
        targets: Vec<GeoPoint>,
        k: usize,
        profile: MobilityProfile,
    ) -> Self {
        Self {
            source,
            targets,
            k,
            profile,
            direction: NearestDirection::FromSource,
            options: RouteOptions::default(),
            overlays: Vec::new(),
            departure_at_ms: None,
            traffic_speeds: None,
            include_edge_ids: true,
        }
    }
}

/// One of the nearest targets: its matrix cell's path between the source
/// and the target, in the request's direction.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct NearestHit {
    pub target_index: usize,
    pub cost: f64,
    pub distance_m: f64,
    pub duration_s: f64,
    pub edge_ids: Vec<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct NearestResult {
    pub target_count: usize,
    /// At most `k` targets, cheapest first (ties by target index): the `k`
    /// cheapest reachable cells of the matrix between the source and every
    /// target. Fewer when fewer targets are reachable.
    pub hits: Vec<NearestHit>,
    /// Targets with no road within the correlation radius.
    #[serde(default)]
    pub no_candidate_target_indexes: Vec<usize>,
    /// Matrix rows searched (a row's cells may be searched one by one).
    pub row_count: usize,
    /// Out-edges examined, summed over every search.
    pub visited_edge_count: usize,
}
