//! A subset of OSRM's v1 HTTP API on a Wayfarer package: `route`, `table`,
//! `nearest`, `trip` and `match`, with OSRM's parameters, response shapes and
//! error codes (see `docs/server.md` for what is and is not supported).
//!
//! [`handle`] takes the parts of the URL and answers with the response JSON;
//! no sockets, so the mapping is tested on its own.

pub mod geometry;
pub mod query;
pub mod response;

use serde_json::{Map, Value, json};
use wayfarer::{
    GeoPoint, MapMatchRequest, MobilityProfile, NavigationPositionSample, OptimizeTripRequest,
    RouteAlternatives, RouteCancellation, RouteEndpointOptions, RouteError, RouteManeuver,
    RouteManeuverKind, RouteMatrixCellStatus, RouteMatrixRequest, RouteOptions, RouteRequest,
    RouteResult, RoutingEngine, SnapRequest, TripEnd, TripMetric, TripStart,
};

use crate::api::{MAX_MATCH_SAMPLES, error_code};
use crate::http::parse_query;
use geometry::round_to;
use query::{Options, Service, parse_coordinates, parse_options, parse_profile, travel_mode};
use response::{LegView, route_object, waypoint, waypoint_of};

/// An OSRM error answer: `code` (`InvalidUrl`, `NoRoute`, ...), `message`
/// and the HTTP status.
#[derive(Debug, Clone, PartialEq)]
pub struct OsrmError {
    pub status: u16,
    pub code: &'static str,
    pub message: String,
    /// The engine's own error code, when the engine refused the request.
    pub wayfarer_code: Option<&'static str>,
}

impl OsrmError {
    /// An error with status 400, as OSRM answers every error.
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status: 400,
            code,
            message: message.into(),
            wayfarer_code: None,
        }
    }

    /// The OSRM code for an engine error on `service`.
    pub fn from_route(error: &RouteError, service: Service) -> Self {
        let no_answer = match service {
            Service::Trip => "NoTrips",
            Service::Match => "NoMatch",
            Service::Table => "NoTable",
            Service::Route | Service::Nearest => "NoRoute",
        };
        let (status, code) = match error {
            RouteError::NoCandidate { .. } => (400, "NoSegment"),
            RouteError::Disconnected
            | RouteError::NoPath { .. }
            | RouteError::BlockedCorridor { .. }
            | RouteError::SearchBudgetExceeded { .. } => (400, no_answer),
            RouteError::NoMatch => (400, "NoMatch"),
            RouteError::RequestTooLarge { .. } => (400, "TooBig"),
            RouteError::InvalidRequest { .. } | RouteError::ImpossibleMobilityProfile { .. } => {
                (400, "InvalidValue")
            }
            RouteError::Cancelled {
                deadline_exceeded: true,
            } => (503, "Timeout"),
            RouteError::Cancelled {
                deadline_exceeded: false,
            } => (503, "Cancelled"),
            RouteError::GraphNotReady
            | RouteError::MissingEdgeMetadata { .. }
            | RouteError::SarUnavailable { .. } => (500, "InternalError"),
        };
        Self {
            status,
            code,
            message: error.to_string(),
            wayfarer_code: Some(error_code(error)),
        }
    }

    /// The error's JSON body.
    pub fn body(&self) -> Value {
        let mut body = json!({ "code": self.code, "message": self.message });
        if let Some(code) = self.wayfarer_code {
            body["wayfarer_code"] = json!(code);
        }
        body
    }
}

/// An answer: the response JSON and the options it accepted but ignored
/// (the server lists them in an `X-Wayfarer-Ignored` header).
#[derive(Debug, Clone, PartialEq)]
pub struct Answer {
    pub body: Value,
    pub ignored: Vec<&'static str>,
}

/// Answers `/{service}/{version}/{profile}/{coordinates}?{query}` (all as
/// sent, percent-decoded except the query) on `engine`.
pub fn handle(
    engine: &RoutingEngine,
    service: &str,
    version: &str,
    profile: &str,
    coordinates: &str,
    query: &str,
    cancellation: RouteCancellation,
) -> Result<Answer, OsrmError> {
    let service = Service::parse(service)?;
    if version != "v1" {
        return Err(OsrmError::new(
            "InvalidVersion",
            format!("version `{version}` is not supported (v1)"),
        ));
    }
    let profile = parse_profile(profile)?;
    let points = parse_coordinates(coordinates)?;
    let query = parse_query(query)
        .ok_or_else(|| OsrmError::new("InvalidQuery", "the query string does not decode"))?;
    let options = parse_options(service, points.len(), &query)?;
    let context = Context {
        engine,
        profile,
        points: &points,
        options: &options,
        cancellation,
    };
    let body = match service {
        Service::Route => context.route()?,
        Service::Table => context.table()?,
        Service::Nearest => context.nearest()?,
        Service::Trip => context.trip()?,
        Service::Match => context.map_match()?,
    };
    Ok(Answer {
        body,
        ignored: options.ignored.clone(),
    })
}

struct Context<'a> {
    engine: &'a RoutingEngine,
    profile: MobilityProfile,
    points: &'a [GeoPoint],
    options: &'a Options,
    cancellation: RouteCancellation,
}

impl Context<'_> {
    fn mode(&self) -> &'static str {
        travel_mode(self.profile)
    }

    /// Route options with the general options applied: the radius, the
    /// excluded classes and the cancellation.
    fn route_options(&self) -> RouteOptions {
        let mut options = RouteOptions::default();
        if let Some(radius) = self.options.general.max_radius_m() {
            options.max_correlation_distance_m = radius;
        }
        self.options.general.apply_exclude(&mut options.costing);
        options.cancellation = self.cancellation.clone();
        options
    }

    /// Endpoint options of coordinate `index`: its bearing.
    fn endpoint_options(&self, index: usize) -> RouteEndpointOptions {
        let mut options = RouteEndpointOptions::default();
        if let Some(Some((value, range))) = self.options.general.bearings.get(index) {
            options.heading_deg = Some(*value);
            options.heading_tolerance_deg = Some(*range);
        }
        options
    }

    /// A route through `indexes` of the coordinates, in order.
    fn route_through(
        &self,
        indexes: &[usize],
        alternatives: usize,
    ) -> Result<RouteResult, OsrmError> {
        let mut request = RouteRequest::through(
            indexes.iter().map(|&index| self.points[index]),
            self.profile,
        );
        for (location, &index) in request.locations.iter_mut().zip(indexes) {
            location.options = self.endpoint_options(index);
        }
        request.options = self.route_options();
        request.options.alternatives.requested_alternative_count = alternatives;
        self.engine
            .route(request)
            .map_err(|failure| OsrmError::from_route(&failure.error, Service::Route))
    }

    /// The route objects of a result: the route, then its alternatives.
    fn routes(&self, result: &RouteResult) -> Vec<Value> {
        let output = &self.options.output;
        let legs: Vec<LegView> = result.segments.iter().map(LegView::from_segment).collect();
        let mut routes = vec![Value::Object(route_object(&legs, output, self.mode()))];
        if let RouteAlternatives::Computed(alternatives) = &result.alternatives {
            routes.extend(alternatives.iter().map(|alternative| {
                Value::Object(route_object(
                    &[LegView::from_alternative(alternative)],
                    output,
                    self.mode(),
                ))
            }));
        }
        routes
    }

    /// The waypoint of a route's `position`-th location: where it snapped,
    /// named from the road the route leaves (or reaches) it on; `fallback`
    /// (the input coordinate) when the route has no match for it.
    fn route_waypoint(
        result: &RouteResult,
        position: usize,
        fallback: GeoPoint,
    ) -> Map<String, Value> {
        let legs = &result.segments;
        let maneuver = if position < legs.len() {
            LegView::from_segment(&legs[position]).maneuvers.first()
        } else {
            legs.last()
                .and_then(|leg| LegView::from_segment(leg).maneuvers.last())
        };
        let road = maneuver.and_then(|maneuver| maneuver.road_name.clone());
        match result
            .location_matches
            .get(position)
            .and_then(|matched| matched.preferred())
        {
            Some(location) => {
                let mut point = waypoint_of(location);
                if let Some(road) = road {
                    point.insert("name".into(), json!(road));
                }
                point
            }
            None => waypoint(fallback, 0.0, &road.unwrap_or_default()),
        }
    }

    fn route(&self) -> Result<Value, OsrmError> {
        if self.points.len() < 2 {
            return Err(OsrmError::new(
                "InvalidOptions",
                "a route needs at least two coordinates",
            ));
        }
        // Wayfarer computes alternatives for one-leg routes only (as OSRM).
        let alternatives = if self.points.len() == 2 {
            self.options.alternatives
        } else {
            0
        };
        let indexes: Vec<usize> = (0..self.points.len()).collect();
        let result = self.route_through(&indexes, alternatives)?;
        let mut body = Map::new();
        body.insert("code".into(), json!("Ok"));
        body.insert("routes".into(), Value::Array(self.routes(&result)));
        if !self.options.general.skip_waypoints {
            body.insert(
                "waypoints".into(),
                Value::Array(
                    (0..self.points.len())
                        .map(|position| {
                            Value::Object(Self::route_waypoint(
                                &result,
                                position,
                                self.points[position],
                            ))
                        })
                        .collect(),
                ),
            );
        }
        Ok(Value::Object(body))
    }

    /// Where coordinate `index` snaps; `NoSegment` when nowhere.
    fn snap(&self, index: usize, limit: usize) -> Result<wayfarer::SnapResult, OsrmError> {
        let request = SnapRequest {
            max_distance_m: Some(self.route_options().max_correlation_distance_m),
            candidate_limit: Some(limit),
            options: self.endpoint_options(index),
            ..SnapRequest::new(self.points[index], self.profile)
        };
        request
            .validate()
            .map_err(|error| OsrmError::from_route(&error, Service::Nearest))?;
        let result = self.engine.snap(request);
        if result.candidates.is_empty() {
            return Err(no_segment(index));
        }
        Ok(result)
    }

    fn table(&self) -> Result<Value, OsrmError> {
        let all: Vec<usize> = (0..self.points.len()).collect();
        let sources = self.options.sources.clone().unwrap_or_else(|| all.clone());
        let destinations = self.options.destinations.clone().unwrap_or(all);
        let mut request = RouteMatrixRequest::new(
            sources.iter().map(|&index| self.points[index]).collect(),
            destinations
                .iter()
                .map(|&index| self.points[index])
                .collect(),
            self.profile,
        );
        request.options = self.route_options();
        request
            .validate()
            .map_err(|error| OsrmError::from_route(&error, Service::Table))?;

        // Each coordinate's snap is its waypoint. Unlike OSRM (which snaps
        // at any distance), a coordinate with no road within the radius does
        // not fail the table: its cells are null (or the fallback speed's)
        // and its waypoint is the input coordinate, so a grid of points over
        // water or fields still gets a table.
        let mut snapped: Vec<Option<Map<String, Value>>> = vec![None; self.points.len()];
        let mut snapped_points: Vec<Option<GeoPoint>> = vec![None; self.points.len()];
        for &index in sources.iter().chain(&destinations) {
            if snapped[index].is_none() {
                snapped[index] = Some(match self.snap(index, 1) {
                    Ok(result) => {
                        let best = &result.candidates[0];
                        snapped_points[index] = Some(best.snapped_point);
                        waypoint_of(best)
                    }
                    Err(error) if error.code == "NoSegment" => {
                        waypoint(self.points[index], 0.0, "")
                    }
                    Err(error) => return Err(error),
                });
            }
        }

        let matrix = self.engine.matrix(request);
        let mut durations = vec![vec![Value::Null; destinations.len()]; sources.len()];
        let mut distances = durations.clone();
        let mut fallback_cells = Vec::new();
        for cell in &matrix.cells {
            match cell.failure_reason.as_deref() {
                Some("cancelled") => {
                    return Err(OsrmError::from_route(
                        &RouteError::Cancelled {
                            deadline_exceeded: false,
                        },
                        Service::Table,
                    ));
                }
                Some("deadline_exceeded") => {
                    return Err(OsrmError::from_route(
                        &RouteError::Cancelled {
                            deadline_exceeded: true,
                        },
                        Service::Table,
                    ));
                }
                _ => {}
            }
            let (row, column) = (cell.source_index, cell.target_index);
            if row >= sources.len() || column >= destinations.len() {
                continue;
            }
            let (duration, distance) = match (cell.status, cell.duration_s, cell.distance_m) {
                (RouteMatrixCellStatus::Reachable, Some(duration), Some(distance)) => {
                    (duration, distance)
                }
                _ => match self.options.fallback_speed {
                    Some(speed) => {
                        let at = |index: usize| {
                            if self.options.fallback_snapped {
                                snapped_points[index].unwrap_or(self.points[index])
                            } else {
                                self.points[index]
                            }
                        };
                        let distance = at(sources[row]).distance_to(at(destinations[column]));
                        fallback_cells.push(json!([row, column]));
                        (distance / speed, distance)
                    }
                    None => continue,
                },
            };
            let scale = self.options.scale_factor.unwrap_or(1.0);
            durations[row][column] = json!(round_to(duration * scale, 1));
            distances[row][column] = json!(round_to(distance, 1));
        }

        let mut body = Map::new();
        body.insert("code".into(), json!("Ok"));
        if self.options.table_durations {
            body.insert("durations".into(), json!(durations));
        }
        if self.options.table_distances {
            body.insert("distances".into(), json!(distances));
        }
        if !self.options.general.skip_waypoints {
            let waypoints = |indexes: &[usize]| {
                Value::Array(
                    indexes
                        .iter()
                        .map(|&index| Value::Object(snapped[index].clone().unwrap_or_default()))
                        .collect(),
                )
            };
            body.insert("sources".into(), waypoints(&sources));
            body.insert("destinations".into(), waypoints(&destinations));
        }
        if !fallback_cells.is_empty() {
            body.insert("fallback_speed_cells".into(), Value::Array(fallback_cells));
        }
        Ok(Value::Object(body))
    }

    fn nearest(&self) -> Result<Value, OsrmError> {
        if self.points.len() != 1 {
            return Err(OsrmError::new(
                "InvalidOptions",
                "nearest takes exactly one coordinate",
            ));
        }
        let number = self.options.number;
        // Both directions of a road snap alike; ask for more and keep one
        // per road segment.
        let limit = (number * 2).min(wayfarer::limits::MAX_REQUEST_CANDIDATES);
        let result = self.snap(0, limit)?;
        let mut seen = std::collections::BTreeSet::new();
        let mut candidates: Vec<_> = result
            .candidates
            .iter()
            .filter(|candidate| {
                let key = candidate
                    .opposing_edge_id
                    .map_or(candidate.edge_id, |opposing| {
                        opposing.min(candidate.edge_id)
                    });
                seen.insert(key)
            })
            .collect();
        candidates.sort_by(|a, b| a.distance_m.total_cmp(&b.distance_m));
        candidates.truncate(number);
        let mut body = Map::new();
        body.insert("code".into(), json!("Ok"));
        if !self.options.general.skip_waypoints {
            body.insert(
                "waypoints".into(),
                Value::Array(
                    candidates
                        .into_iter()
                        .map(|candidate| Value::Object(waypoint_of(candidate)))
                        .collect(),
                ),
            );
        }
        Ok(Value::Object(body))
    }

    fn trip(&self) -> Result<Value, OsrmError> {
        let options = self.options;
        let (start, end) = if options.roundtrip {
            // A round trip starts at the first coordinate, as OSRM's.
            (TripStart::First, TripEnd::ReturnToStart)
        } else {
            (
                if options.source_first {
                    TripStart::First
                } else {
                    TripStart::Any
                },
                if options.destination_last {
                    TripEnd::Last
                } else {
                    TripEnd::Any
                },
            )
        };
        let mut request = OptimizeTripRequest {
            start,
            end,
            metric: TripMetric::Cost,
            ..OptimizeTripRequest::new(self.points.to_vec(), self.profile)
        };
        request.options = self.route_options();
        let order = self
            .engine
            .optimize_trip(request)
            .map_err(|error| OsrmError::from_route(&error, Service::Trip))?
            .order;
        let mut indexes = order.clone();
        if options.roundtrip
            && let Some(&first) = order.first()
        {
            indexes.push(first);
        }
        let result = self
            .route_through(&indexes, 0)
            .map_err(|error| match error.code {
                "NoRoute" => OsrmError {
                    code: "NoTrips",
                    ..error
                },
                _ => error,
            })?;
        let mut body = Map::new();
        body.insert("code".into(), json!("Ok"));
        body.insert("trips".into(), Value::Array(self.routes(&result)));
        if !options.general.skip_waypoints {
            let waypoints = (0..self.points.len())
                .map(|input| {
                    let position = order
                        .iter()
                        .position(|&index| index == input)
                        .unwrap_or_default();
                    let mut point = Self::route_waypoint(&result, position, self.points[input]);
                    point.insert("trips_index".into(), json!(0));
                    point.insert("waypoint_index".into(), json!(position));
                    Value::Object(point)
                })
                .collect();
            body.insert("waypoints".into(), Value::Array(waypoints));
        }
        Ok(Value::Object(body))
    }

    fn map_match(&self) -> Result<Value, OsrmError> {
        let options = self.options;
        if self.points.len() > MAX_MATCH_SAMPLES {
            return Err(OsrmError::new(
                "TooBig",
                format!("a trace has at most {MAX_MATCH_SAMPLES} coordinates"),
            ));
        }
        let samples = self
            .points
            .iter()
            .enumerate()
            .map(|(index, point)| NavigationPositionSample {
                position: *point,
                heading_degrees: options
                    .general
                    .bearings
                    .get(index)
                    .copied()
                    .flatten()
                    .map(|(value, _)| f64::from(value)),
                speed_meters_per_second: None,
                sampled_at_ms: options
                    .timestamps
                    .as_ref()
                    .map(|timestamps| timestamps[index].saturating_mul(1000)),
                // OSRM's radius is the GPS standard error, as a reported
                // accuracy is.
                accuracy_meters: options
                    .general
                    .radiuses
                    .get(index)
                    .copied()
                    .flatten()
                    .flatten(),
                provider: None,
            })
            .collect();
        let mut request = MapMatchRequest::new(samples, self.profile);
        request.options.attributes = true;
        if options.gaps_ignore {
            // About 31 years: no time gap breaks the trace.
            request.options.max_time_gap_s = 1e9;
        }
        request.cancellation = self.cancellation.clone();
        let result = self
            .engine
            .map_match(request)
            .map_err(|error| OsrmError::from_route(&error, Service::Match))?;
        if result.sub_paths.is_empty() {
            return Err(OsrmError::from_route(&RouteError::NoMatch, Service::Match));
        }

        let mut matched: Vec<_> = result.samples.iter().collect();
        matched.sort_by_key(|sample| sample.sample_index);
        let mut tracepoints = vec![Value::Null; self.points.len()];
        let mut per_path: Vec<Vec<&wayfarer::MatchedTraceSample>> =
            vec![Vec::new(); result.sub_paths.len()];
        for sample in matched {
            let Some(path) = per_path.get_mut(sample.sub_path_index) else {
                continue;
            };
            let name = sample
                .edge_index
                .and_then(|index| result.sub_paths[sample.sub_path_index].edges.get(index))
                .and_then(|edge| edge.name.clone().or_else(|| edge.ref_name.clone()))
                .unwrap_or_default();
            let mut point = waypoint(sample.snapped_position, sample.distance_meters, &name);
            point.insert("matchings_index".into(), json!(sample.sub_path_index));
            point.insert("waypoint_index".into(), json!(path.len()));
            point.insert("alternatives_count".into(), json!(0));
            if let Some(slot) = tracepoints.get_mut(sample.sample_index) {
                *slot = Value::Object(point);
            }
            path.push(sample);
        }

        let mut matchings = Vec::new();
        for (path, samples) in result.sub_paths.iter().zip(&per_path) {
            let cuts: Vec<GeoPoint> = samples
                .iter()
                .map(|sample| sample.snapped_position)
                .collect();
            let pieces = split_line(&path.geometry, &cuts);
            let lengths: Vec<f64> = pieces.iter().map(|piece| line_length(piece)).collect();
            let measured: f64 = lengths.iter().sum();
            let total_duration = path.duration_s.unwrap_or_default();
            let share = |length: f64| {
                if measured > 0.0 {
                    length / measured
                } else {
                    1.0 / pieces.len() as f64
                }
            };
            let name = |edge: Option<&wayfarer::RouteEdgeAttribution>| {
                edge.and_then(|edge| edge.name.clone().or_else(|| edge.ref_name.clone()))
            };
            let maneuvers: Vec<[RouteManeuver; 2]> = pieces
                .iter()
                .zip(&lengths)
                .enumerate()
                .map(|(index, (piece, length))| {
                    let last = piece.len().saturating_sub(1);
                    let road = if index == 0 {
                        name(path.edges.first())
                    } else {
                        samples
                            .get(index)
                            .and_then(|sample| sample.edge_index)
                            .and_then(|edge| name(path.edges.get(edge)))
                    };
                    [
                        RouteManeuver {
                            kind: RouteManeuverKind::Start,
                            begin_shape_index: 0,
                            end_shape_index: last,
                            distance_m: path.distance_meters * share(*length),
                            duration_s: total_duration * share(*length),
                            road_name: road.clone(),
                            ..Default::default()
                        },
                        RouteManeuver {
                            kind: RouteManeuverKind::Destination,
                            begin_shape_index: last,
                            end_shape_index: last,
                            road_name: road,
                            ..Default::default()
                        },
                    ]
                })
                .collect();
            let legs: Vec<LegView> = pieces
                .iter()
                .zip(&lengths)
                .zip(&maneuvers)
                .map(|((piece, length), maneuvers)| LegView {
                    geometry: piece,
                    maneuvers,
                    edges: Vec::new(),
                    shapes: Vec::new(),
                    distance_m: path.distance_meters * share(*length),
                    duration_s: total_duration * share(*length),
                    cost: total_duration * share(*length),
                })
                .collect();
            let mut matching = route_object(&legs, &options.output, self.mode());
            let confidence = if samples.is_empty() {
                0.0
            } else {
                samples.iter().map(|sample| sample.confidence).sum::<f64>() / samples.len() as f64
            };
            matching.insert(
                "confidence".into(),
                json!(round_to(confidence.clamp(0.0, 1.0), 3)),
            );
            matchings.push(Value::Object(matching));
        }

        let mut body = Map::new();
        body.insert("code".into(), json!("Ok"));
        body.insert("matchings".into(), Value::Array(matchings));
        if !options.general.skip_waypoints {
            body.insert("tracepoints".into(), Value::Array(tracepoints));
        }
        Ok(Value::Object(body))
    }
}

fn no_segment(index: usize) -> OsrmError {
    OsrmError::new(
        "NoSegment",
        format!("could not find a matching segment for coordinate {index}"),
    )
}

fn line_length(points: &[GeoPoint]) -> f64 {
    points
        .windows(2)
        .map(|pair| pair[0].distance_to(pair[1]))
        .sum()
}

/// `points` cut at `cuts` (positions along it, in order): one piece per pair
/// of consecutive cuts, each from one cut's nearest point on the line to the
/// next's. With fewer than two cuts, the whole line.
pub fn split_line(points: &[GeoPoint], cuts: &[GeoPoint]) -> Vec<Vec<GeoPoint>> {
    if cuts.len() < 2 || points.len() < 2 {
        return vec![points.to_vec()];
    }
    let interior = &cuts[1..cuts.len() - 1];
    let mut pieces = Vec::with_capacity(cuts.len() - 1);
    let mut current = vec![points[0]];
    let mut segment = 0;
    for cut in interior {
        let (found, projected) = nearest_on_line(points, segment, *cut);
        current.extend_from_slice(&points[segment + 1..=found]);
        current.push(projected);
        current.dedup();
        pieces.push(current);
        current = vec![projected];
        segment = found;
    }
    current.extend_from_slice(&points[segment + 1..]);
    current.dedup();
    pieces.push(current);
    pieces
}

/// The segment (`from` or later) of `points` nearest to `point` and the
/// nearest point on it.
fn nearest_on_line(points: &[GeoPoint], from: usize, point: GeoPoint) -> (usize, GeoPoint) {
    let scale = wayfarer_package::math::cos(point.lat.to_radians());
    let local = |p: GeoPoint| ((p.lng - point.lng) * scale, p.lat - point.lat);
    let mut best = (from, points[from], f64::INFINITY);
    for index in from..points.len() - 1 {
        let (a, b) = (local(points[index]), local(points[index + 1]));
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let length = dx * dx + dy * dy;
        let t = if length == 0.0 {
            0.0
        } else {
            (-(a.0 * dx + a.1 * dy) / length).clamp(0.0, 1.0)
        };
        let (x, y) = (a.0 + t * dx, a.1 + t * dy);
        let distance = x * x + y * y;
        if distance < best.2 {
            let projected = GeoPoint::new(
                points[index].lat + t * (points[index + 1].lat - points[index].lat),
                points[index].lng + t * (points[index + 1].lng - points[index].lng),
            );
            best = (index, projected, distance);
        }
    }
    (best.0, best.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_errors_map_to_osrm_codes() {
        let code = |error: RouteError, service| OsrmError::from_route(&error, service);
        let error = code(
            RouteError::NoCandidate { endpoint: "origin" },
            Service::Route,
        );
        assert_eq!((error.status, error.code), (400, "NoSegment"));
        assert_eq!(error.wayfarer_code, Some("no_candidate"));
        assert_eq!(
            code(RouteError::Disconnected, Service::Route).code,
            "NoRoute"
        );
        assert_eq!(
            code(RouteError::Disconnected, Service::Trip).code,
            "NoTrips"
        );
        assert_eq!(code(RouteError::NoMatch, Service::Match).code, "NoMatch");
        assert_eq!(
            code(
                RouteError::RequestTooLarge { what: "cells" },
                Service::Table
            )
            .code,
            "TooBig"
        );
        let timeout = code(
            RouteError::Cancelled {
                deadline_exceeded: true,
            },
            Service::Route,
        );
        assert_eq!((timeout.status, timeout.code), (503, "Timeout"));
        assert_eq!(
            timeout.body(),
            json!({
                "code": "Timeout",
                "message": "request deadline exceeded",
                "wayfarer_code": "deadline_exceeded",
            })
        );
        assert_eq!(
            OsrmError::new("InvalidUrl", "x").body(),
            json!({"code": "InvalidUrl", "message": "x"})
        );
    }

    #[test]
    fn lines_split_at_their_cuts() {
        let line = [
            GeoPoint::new(0.0, 0.0),
            GeoPoint::new(0.0, 1.0),
            GeoPoint::new(0.0, 2.0),
            GeoPoint::new(0.0, 3.0),
        ];
        let cuts = [
            GeoPoint::new(0.0, 0.0),
            GeoPoint::new(0.0001, 1.5),
            GeoPoint::new(0.0, 3.0),
        ];
        let pieces = split_line(&line, &cuts);
        assert_eq!(pieces.len(), 2);
        assert_eq!(pieces[0], [line[0], line[1], GeoPoint::new(0.0, 1.5)]);
        assert_eq!(pieces[1], [GeoPoint::new(0.0, 1.5), line[2], line[3]]);
        assert_eq!(split_line(&line, &cuts[..1]), [line.to_vec()]);
        // A cut on a vertex does not repeat it.
        let pieces = split_line(&line, &[line[0], line[1], line[3]]);
        assert_eq!(pieces[0], [line[0], line[1]]);
        assert_eq!(pieces[1], [line[1], line[2], line[3]]);
    }
}
