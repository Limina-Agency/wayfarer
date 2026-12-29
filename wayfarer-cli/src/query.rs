//! `wayfarer route | matrix | nearest | trip | isochrone | match | snap`: requests on a
//! routing package, from flags, GIS layers or the request JSON the C ABI takes
//! (`--request`), with the result as JSON, GeoJSON or CSV (see `crate::gis`), on
//! stdout or in a file.

use std::collections::BTreeSet;
use std::io::Read;
use std::path::{Path, PathBuf};

use clap::Args;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use wayfarer::limits::{MAX_ISOCHRONE_ORIGINS, MAX_MATRIX_CELLS};
use wayfarer::wire::{self, Warning};
use wayfarer::{
    GeoPoint, GeometryFormat, MapMatchRequest, MobilityProfile, NearestDirection, NearestRequest,
    OptimizeTripRequest, RouteAreaIsochroneRequest, RouteError, RouteIsochroneContour,
    RouteIsochroneDirection, RouteIsochroneOrigin, RouteIsochronePolygonOptions,
    RouteIsochroneRequest, RouteMatrixRequest, RouteRequest, RoutingEngine, SnapRequest, TripEnd,
    TripMetric, TripStart,
};
use wayfarer_service::geojson::route_feature_collection;
use wayfarer_service::{
    RouteResultPart, RouteWorkflowRequest, RouteWorkflowSourceContext, RoutingSourceId,
    compile_route_workflow,
};

use crate::gis::closures::ClosureArgs;
use crate::gis::layer::{Feature, Geometry, Layer, OutputArgs, OutputFormat};
use crate::gis::points::{InputPoint, from_flags, points_or_flags, positions, read_points};
use crate::gis::results::{
    LineStyle, failed_track, isochrone_features, match_features, matrix_layer, nearest_features,
    snap_feature, trip_layer,
};
use crate::gis::track::{TrackArgs, read_tracks};
use crate::gis::{ColumnArgs, InputGeometry, read_features};
use crate::traffic::{DepartAt, TrafficArgs, parse_depart_at};
use crate::{Failure, print_json};

/// `lat,lng` in degrees.
pub(crate) fn parse_point(text: &str) -> Result<GeoPoint, String> {
    let (lat, lng) = text
        .split_once(',')
        .ok_or_else(|| format!("`{text}` is not `lat,lng`"))?;
    let parse = |value: &str| {
        value
            .trim()
            .parse::<f64>()
            .map_err(|_| format!("`{text}` is not `lat,lng`"))
    };
    Ok(GeoPoint::new(parse(lat)?, parse(lng)?))
}

/// A mobility profile by its JSON name (`wheeled`, `on_foot`, …).
pub(crate) fn parse_profile(text: &str) -> Result<MobilityProfile, String> {
    serde_json::from_value(Value::String(text.to_string())).map_err(|_| {
        format!("unknown profile `{text}` (wheeled, on_foot, tracked, emergency, legged, bicycle, truck)")
    })
}

/// The package, the request source and the output every query takes.
#[derive(Debug, Args)]
pub(crate) struct Common {
    /// The routing package.
    #[arg(value_name = "routing.mrt")]
    package: PathBuf,
    /// The mobility profile: wheeled, on_foot, tracked, emergency, legged,
    /// bicycle or truck (the last two on packages compiled with their
    /// attribute group).
    #[arg(long, default_value = "wheeled", value_parser = parse_profile)]
    profile: MobilityProfile,
    /// The request as JSON (a file, or `-` for stdin), as the C ABI takes it,
    /// instead of the point flags.
    #[arg(long, value_name = "FILE")]
    request: Option<PathBuf>,
    #[command(flatten)]
    columns: ColumnArgs,
    #[command(flatten)]
    output: OutputArgs,
}

impl Common {
    fn engine(&self) -> Result<RoutingEngine, Failure> {
        RoutingEngine::open(&self.package)
            .map_err(|error| Failure::new(format!("{}: {error}", self.package.display())))
    }

    /// The `--request` JSON, if given, read through the wire layer: its
    /// warnings go to stderr and into the result JSON.
    fn request<T: DeserializeOwned>(&self) -> Result<Option<T>, Failure> {
        self.request_with(|text| wire::from_str(text))
    }

    /// [`Common::request`] with another `wire` reader.
    fn request_with<T>(
        &self,
        parse: impl FnOnce(&str) -> Result<wire::Parsed<T>, wire::WireError>,
    ) -> Result<Option<T>, Failure> {
        let Some(path) = &self.request else {
            return Ok(None);
        };
        let (request, warnings) = read_request(path, parse)?;
        self.output.add_warnings(warnings);
        Ok(Some(request))
    }
}

/// Reads request JSON from `path` with `parse` (a `wire` reader), printing
/// its warnings to stderr.
pub(crate) fn read_request<T>(
    path: &Path,
    parse: impl FnOnce(&str) -> Result<wire::Parsed<T>, wire::WireError>,
) -> Result<(T, Vec<Warning>), Failure> {
    let text = read_text(path)?;
    let parsed =
        parse(&text).map_err(|error| Failure::new(format!("{}: {error}", path.display())))?;
    for warning in &parsed.warnings {
        let at = if warning.path.is_empty() {
            String::new()
        } else {
            format!(" at `{}`", warning.path)
        };
        eprintln!("warning: {}{at}: {}", path.display(), warning.message);
    }
    Ok((parsed.request, parsed.warnings))
}

/// Prints a result as the C library returns it: with `apiVersion` and the
/// request's warnings ([`wire::stamped`]).
pub(crate) fn print_result(
    result: &impl serde::Serialize,
    warnings: &[Warning],
) -> Result<(), Failure> {
    print_json(&wire::stamped(result, warnings))
}

pub(crate) fn read_text(path: &Path) -> Result<String, Failure> {
    if path == Path::new("-") {
        let mut text = String::new();
        std::io::stdin()
            .read_to_string(&mut text)
            .map_err(|error| Failure::new(format!("stdin: {error}")))?;
        Ok(text)
    } else {
        std::fs::read_to_string(path)
            .map_err(|error| Failure::new(format!("{}: {error}", path.display())))
    }
}

/// A batch result's JSON: each input's id with its result or error.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BatchEntry<'a, T: Serialize> {
    id: &'a Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<&'a T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'a str>,
}

fn batch_json<'a, T: Serialize>(
    entries: &'a [(Value, Result<T, String>)],
) -> Vec<BatchEntry<'a, T>> {
    entries
        .iter()
        .map(|(id, result)| BatchEntry {
            id,
            result: result.as_ref().ok(),
            error: result.as_ref().err().map(String::as_str),
        })
        .collect()
}

/// How a layer draws the lines between points (`--lines`).
#[derive(Debug, Args)]
pub(crate) struct LineArgs {
    /// How GeoJSON draws the way between two points: straight (a desire
    /// line), paths (the road shapes of the cheapest path) or none.
    #[arg(long, value_enum, default_value = "straight", value_name = "STYLE")]
    lines: LineStyle,
}

/// Route through two or more points (`--from`, any `--via`, `--to`, or a
/// `--stops` layer in order), or a route request with overlays
/// (`--request`).
#[derive(Debug, Args)]
pub(crate) struct RouteArgs {
    #[command(flatten)]
    common: Common,
    /// The origin, `lat,lng`.
    #[arg(long, value_parser = parse_point, required_unless_present_any = ["request", "area", "stops"], allow_hyphen_values = true)]
    from: Option<GeoPoint>,
    /// A vertex of an area to start from instead of `--from`, `lat,lng`
    /// (repeat for each, at least 3): every road inside the area starts at
    /// zero. With `--reverse`, how soon one reaches the area from anywhere.
    #[arg(long, value_parser = parse_point, conflicts_with_all = ["from", "request"], allow_hyphen_values = true)]
    area: Vec<GeoPoint>,
    /// A waypoint, `lat,lng` (repeatable, in order).
    #[arg(long, value_parser = parse_point, allow_hyphen_values = true)]
    via: Vec<GeoPoint>,
    /// The destination, `lat,lng`.
    #[arg(long, value_parser = parse_point, required_unless_present_any = ["request", "stops"], allow_hyphen_values = true)]
    to: Option<GeoPoint>,
    /// A point layer to route through in order (GeoJSON, CSV or GPX; 2 to
    /// 34 points), instead of `--from`, `--via` and `--to`.
    #[arg(long, value_name = "FILE", conflicts_with_all = ["from", "via", "to", "request"])]
    stops: Option<PathBuf>,
    #[command(flatten)]
    closures: ClosureArgs,
    #[command(flatten)]
    traffic: TrafficArgs,
    /// When the trip leaves a waypoint, as `--depart-at` takes it, or
    /// `arrival` to go on at once: one for each `--via` (or stop between the
    /// first and the last), in order. Each leg is then evaluated at its own
    /// departure instead of the trip's; a time before the arrival counts as
    /// `arrival`. Overrides a request's `legDeparturesAtMs`.
    #[arg(long, value_name = "TIME", value_parser = parse_via_departure)]
    via_depart_at: Vec<ViaDeparture>,
    /// How the route JSON carries its geometry: points, polyline6 or geojson
    /// (overrides the request's `geometryFormat`).
    #[arg(long, value_name = "FORMAT", value_parser = parse_geometry_format)]
    geometry_format: Option<GeometryFormat>,
    /// The optional parts of the route JSON to keep, comma-separated
    /// (segments, legs, edgeAttributions, costBreakdown, shapeSegments,
    /// recosts; empty for the core alone); overrides the request's
    /// `include`. Without it, everything.
    #[arg(long, value_name = "PARTS", value_parser = parse_include)]
    include: Option<BTreeSet<RouteResultPart>>,
    /// The language of the maneuvers' text, a language tag (`pl`, `de-AT`;
    /// overrides the request's `options.language`). Guidance is English in
    /// a language the engine lacks.
    #[arg(long, value_name = "TAG")]
    language: Option<String>,
}

/// When a trip leaves a waypoint (`--via-depart-at`).
#[derive(Debug, Clone, Copy)]
enum ViaDeparture {
    Arrival,
    At(DepartAt),
}

fn parse_via_departure(text: &str) -> Result<ViaDeparture, String> {
    if text == "arrival" {
        return Ok(ViaDeparture::Arrival);
    }
    parse_depart_at(text).map(ViaDeparture::At)
}

/// A geometry format by its JSON name.
fn parse_geometry_format(text: &str) -> Result<GeometryFormat, String> {
    serde_json::from_value(Value::String(text.to_string()))
        .map_err(|_| format!("unknown geometry format `{text}` (points, polyline6, geojson)"))
}

/// Comma-separated result parts by their JSON names.
fn parse_include(text: &str) -> Result<BTreeSet<RouteResultPart>, String> {
    text.split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(|part| {
            serde_json::from_value(Value::String(part.to_string())).map_err(|_| {
                format!(
                    "unknown result part `{part}` (segments, legs, edgeAttributions, \
                     costBreakdown, shapeSegments, recosts)"
                )
            })
        })
        .collect()
}

pub(crate) fn route(args: RouteArgs) -> Result<(), Failure> {
    let engine = args.common.engine()?;
    let stops = match &args.stops {
        Some(path) => Some(read_points(path, &args.common.columns)?),
        None => None,
    };
    let mut request = match args.common.request_with(RouteWorkflowRequest::from_wire)? {
        Some(request) => request,
        None => match &stops {
            Some(stops) => RouteRequest::through(positions(stops), args.common.profile).into(),
            None => {
                let points = args
                    .from
                    .into_iter()
                    .chain(args.via.iter().copied())
                    .chain(args.to);
                RouteRequest::through(points, args.common.profile).into()
            }
        },
    };
    args.closures.extend(&mut request.route.overlays)?;
    let route = &mut request.route;
    args.traffic.resolve(&engine)?.apply(
        &engine,
        route.profile,
        &mut route.options,
        &mut route.departure_at_ms,
        &mut route.traffic_speeds,
    );
    if !args.via_depart_at.is_empty() {
        let waypoints = route.locations.len().saturating_sub(2);
        if args.via_depart_at.len() != waypoints {
            return Err(Failure::new(format!(
                "{} --via-depart-at for {waypoints} waypoints; give one each (`arrival` to go \
                 on at once)",
                args.via_depart_at.len()
            )));
        }
        let departures = args.via_depart_at.iter().map(|departure| match departure {
            ViaDeparture::Arrival => None,
            ViaDeparture::At(at) => Some(at.utc_ms(&engine, route.options.utc_offset_s)),
        });
        route.leg_departures_at_ms = std::iter::once(None).chain(departures).collect();
    }
    if let Some(format) = args.geometry_format {
        request.route.geometry_format = format;
    }
    if let Some(include) = args.include {
        request.include = Some(include);
    }
    if let Some(language) = args.language {
        request.route.options.language = Some(language);
    }
    let package = engine.package();
    let source = RouteWorkflowSourceContext {
        source_id: RoutingSourceId::new(package.graph_id())
            .or_else(|_| RoutingSourceId::new("package"))
            .map_err(|error| Failure::new(error.to_string()))?,
        revision: package.dataset_hash().to_string(),
        cache_hit: false,
    };
    let result = compile_route_workflow(&engine, source, request)
        .map_err(|error| Failure::new(error.to_string()))?;
    let output = &args.common.output;
    match output.format() {
        OutputFormat::Json => output.write_result(&result),
        OutputFormat::Geojson => {
            let mut collection = route_feature_collection(&result)
                .map_err(|error| Failure::new(format!("route geometry: {error}")))?;
            if let Some(stops) = &stops {
                name_route_locations(&mut collection, stops);
            }
            output.write_json(&collection)
        }
        OutputFormat::Csv => {
            let route = &result.route;
            let mut layer = Layer::default();
            layer.push(
                Feature::new(Geometry::None)
                    .with("distanceM", route.distance_m)
                    .with("durationS", route.duration_s)
                    .with("cost", route.cost)
                    .with(
                        "legs",
                        result
                            .segment_summaries
                            .as_ref()
                            .map_or(route.segments.len(), Vec::len),
                    ),
            );
            output.write_layer(&layer)
        }
    }
}

/// Adds each location feature's `stopId` from the stops layer.
fn name_route_locations(collection: &mut Value, stops: &[InputPoint]) {
    let Some(features) = collection.get_mut("features").and_then(Value::as_array_mut) else {
        return;
    };
    for feature in features {
        let Some(properties) = feature.get_mut("properties").and_then(Value::as_object_mut) else {
            continue;
        };
        let Some(index) = properties.get("location").and_then(Value::as_u64) else {
            continue;
        };
        if let Some(stop) = stops.get(index as usize) {
            properties.insert("stopId".into(), stop.id.clone());
        }
    }
}

/// Distances and durations from every source to every target: `--source`
/// and `--target` points, or `--sources` and `--targets` layers (sources to
/// themselves without targets).
#[derive(Debug, Args)]
pub(crate) struct MatrixArgs {
    #[command(flatten)]
    common: Common,
    /// A source, `lat,lng` (repeatable).
    #[arg(long = "source", value_parser = parse_point, required_unless_present_any = ["request", "sources_file"], allow_hyphen_values = true)]
    sources: Vec<GeoPoint>,
    /// A target, `lat,lng` (repeatable).
    #[arg(long = "target", value_parser = parse_point, required_unless_present_any = ["request", "sources_file", "targets_file"], allow_hyphen_values = true)]
    targets: Vec<GeoPoint>,
    /// A point layer of sources (GeoJSON, CSV or GPX), instead of
    /// `--source`.
    #[arg(long = "sources", value_name = "FILE", conflicts_with_all = ["sources", "request"])]
    sources_file: Option<PathBuf>,
    /// A point layer of targets, instead of `--target` (default with
    /// `--sources`: the sources).
    #[arg(long = "targets", value_name = "FILE", conflicts_with_all = ["targets", "request"])]
    targets_file: Option<PathBuf>,
    #[command(flatten)]
    closures: ClosureArgs,
    #[command(flatten)]
    traffic: TrafficArgs,
    #[command(flatten)]
    lines: LineArgs,
}

pub(crate) fn matrix(args: MatrixArgs) -> Result<(), Failure> {
    let engine = args.common.engine()?;
    let columns = &args.common.columns;
    let (request, sources, targets) = match args.common.request::<RouteMatrixRequest>()? {
        Some(request) => {
            let sources = from_flags(&request.sources);
            let targets = from_flags(&request.targets);
            (request, sources, targets)
        }
        None => {
            let sources = points_or_flags(args.sources_file.as_deref(), &args.sources, columns)?;
            let targets = match (&args.targets_file, args.targets.is_empty()) {
                (Some(path), _) => read_points(path, columns)?,
                (None, false) => from_flags(&args.targets),
                (None, true) => sources.clone(),
            };
            let request = RouteMatrixRequest::new(
                positions(&sources),
                positions(&targets),
                args.common.profile,
            );
            (request, sources, targets)
        }
    };
    let mut request = request;
    args.closures.extend(&mut request.overlays)?;
    args.traffic.resolve(&engine)?.apply(
        &engine,
        request.profile,
        &mut request.options,
        &mut request.departure_at_ms,
        &mut request.traffic_speeds,
    );
    let output = &args.common.output;
    if output.wants_layer() && args.lines.lines != LineStyle::Paths {
        request.include_edge_ids = false;
    }
    request.validate().map_err(|error| match error {
        RouteError::RequestTooLarge { what: "matrix cells" } => Failure::new(format!(
            "request_too_large: {} sources × {} targets exceeds the limit of {MAX_MATRIX_CELLS} matrix cells",
            request.sources.len(),
            request.targets.len(),
        )),
        RouteError::InvalidRequest { reason } => Failure::new(format!("invalid_request:{reason}")),
        _ => Failure::new(format!("{}: {error}", error.code())),
    })?;
    let result = engine.matrix(request);
    // A request the engine refused fails every cell with the same reason.
    if let Some(first) = result.cells.first()
        && let Some(reason) = &first.failure_reason
        && reason.starts_with("invalid_request")
        && result
            .cells
            .iter()
            .all(|cell| cell.failure_reason.as_ref() == Some(reason))
    {
        return Err(Failure::new(reason.clone()));
    }
    output.write(&result, |result| {
        Ok(matrix_layer(
            &engine,
            result,
            &sources,
            &targets,
            args.lines.lines,
        ))
    })
}

/// The `k` of the targets cheapest to reach from a source (or to reach it
/// from), by route cost: one `--source`, or each point of a `--sources`
/// layer (the nearest facility to every address).
#[derive(Debug, Args)]
pub(crate) struct NearestArgs {
    #[command(flatten)]
    common: Common,
    /// The source, `lat,lng`.
    #[arg(long, value_parser = parse_point, required_unless_present_any = ["request", "sources"], allow_hyphen_values = true)]
    source: Option<GeoPoint>,
    /// A target, `lat,lng` (repeatable; hits name targets by their index in
    /// this order, from 0).
    #[arg(long = "target", value_parser = parse_point, required_unless_present_any = ["request", "targets_file"], allow_hyphen_values = true)]
    targets: Vec<GeoPoint>,
    /// A point layer of sources: the nearest targets of each (GeoJSON, CSV
    /// or GPX), instead of `--source`.
    #[arg(long, value_name = "FILE", conflicts_with_all = ["source", "request"])]
    sources: Option<PathBuf>,
    /// A point layer of targets (hits name them by their ids), instead of
    /// `--target`.
    #[arg(long = "targets", value_name = "FILE", conflicts_with_all = ["targets", "request"])]
    targets_file: Option<PathBuf>,
    /// How many targets to return (at most the number of targets).
    #[arg(short, long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..))]
    k: u32,
    /// Which way travel is measured: from_source (the targets the source
    /// reaches soonest) or to_source (the targets that reach it soonest).
    #[arg(long, default_value = "from_source", value_parser = parse_direction)]
    direction: NearestDirection,
    #[command(flatten)]
    closures: ClosureArgs,
    #[command(flatten)]
    traffic: TrafficArgs,
    #[command(flatten)]
    lines: LineArgs,
}

/// A nearest-targets direction by its JSON name.
fn parse_direction(text: &str) -> Result<NearestDirection, String> {
    serde_json::from_value(Value::String(text.to_string()))
        .map_err(|_| format!("unknown direction `{text}` (from_source, to_source)"))
}

pub(crate) fn nearest(args: NearestArgs) -> Result<(), Failure> {
    let engine = args.common.engine()?;
    let columns = &args.common.columns;
    let output = &args.common.output;
    let paths = !output.wants_layer() || args.lines.lines == LineStyle::Paths;
    let traffic = args.traffic.resolve(&engine)?;
    if let Some(mut request) = args.common.request::<NearestRequest>()? {
        args.closures.extend(&mut request.overlays)?;
        traffic.apply(
            &engine,
            request.profile,
            &mut request.options,
            &mut request.departure_at_ms,
            &mut request.traffic_speeds,
        );
        let source = from_flags(&[request.source]).remove(0);
        let targets = from_flags(&request.targets);
        let result = engine
            .nearest(request)
            .map_err(|error| Failure::new(error.to_string()))?;
        return output.write(&result, |result| {
            let mut layer = Layer::default();
            nearest_features(
                &engine,
                &source,
                &targets,
                Ok(result),
                args.lines.lines,
                &mut layer,
            );
            Ok(layer)
        });
    }
    let targets = points_or_flags(args.targets_file.as_deref(), &args.targets, columns)?;
    let mut overlays = Vec::new();
    args.closures.extend(&mut overlays)?;
    let request_for = |source: GeoPoint| {
        let mut request = NearestRequest {
            direction: args.direction,
            overlays: overlays.clone(),
            include_edge_ids: paths,
            ..NearestRequest::new(
                source,
                positions(&targets),
                args.k as usize,
                args.common.profile,
            )
        };
        traffic.apply(
            &engine,
            request.profile,
            &mut request.options,
            &mut request.departure_at_ms,
            &mut request.traffic_speeds,
        );
        request
    };
    let Some(path) = &args.sources else {
        let source = from_flags(&[args
            .source
            .expect("required without --request or --sources")])
        .remove(0);
        let result = engine
            .nearest(request_for(source.point))
            .map_err(|error| Failure::new(error.to_string()))?;
        return output.write(&result, |result| {
            let mut layer = Layer::default();
            nearest_features(
                &engine,
                &source,
                &targets,
                Ok(result),
                args.lines.lines,
                &mut layer,
            );
            Ok(layer)
        });
    };
    let sources = read_points(path, columns)?;
    let results: Vec<(Value, Result<_, String>)> = sources
        .iter()
        .map(|source| {
            let result = engine
                .nearest(request_for(source.point))
                .map_err(|error| error.to_string());
            (source.id.clone(), result)
        })
        .collect();
    if !output.wants_layer() {
        return output.write_json(&batch_json(&results));
    }
    let mut layer = Layer::default();
    for (source, (_, result)) in sources.iter().zip(&results) {
        nearest_features(
            &engine,
            source,
            &targets,
            result.as_ref().map_err(String::as_str),
            args.lines.lines,
            &mut layer,
        );
    }
    output.write_layer(&layer)
}

/// The order to visit the stops in that costs least (up to 12 stops,
/// solved exactly over the matrix between them).
#[derive(Debug, Args)]
pub(crate) struct TripArgs {
    #[command(flatten)]
    common: Common,
    /// A stop, `lat,lng` (repeatable, 2 to 12; the order names stops by
    /// their index in this order, from 0).
    #[arg(long = "stop", value_parser = parse_point, required_unless_present_any = ["request", "stops_file"], allow_hyphen_values = true)]
    stops: Vec<GeoPoint>,
    /// A point layer of stops (GeoJSON, CSV or GPX; 2 to 12), instead of
    /// `--stop`; the first and last are the layer's first and last.
    #[arg(long = "stops", value_name = "FILE", conflicts_with_all = ["stops", "request"])]
    stops_file: Option<PathBuf>,
    /// Where the trip starts: first (the first stop) or any.
    #[arg(long, default_value = "first", value_parser = parse_trip_start)]
    start: TripStart,
    /// Where the trip ends: last (the last stop), any, or return_to_start.
    #[arg(long, default_value = "last", value_parser = parse_trip_end)]
    end: TripEnd,
    /// What the order minimises: cost, time_seconds or distance_m.
    #[arg(long, default_value = "cost", value_parser = parse_trip_metric)]
    metric: TripMetric,
    #[command(flatten)]
    closures: ClosureArgs,
    #[command(flatten)]
    traffic: TrafficArgs,
    #[command(flatten)]
    lines: LineArgs,
}

/// A JSON enum value by its name, or `error` listing the names.
fn parse_name<T: DeserializeOwned>(text: &str, what: &str, names: &str) -> Result<T, String> {
    serde_json::from_value(Value::String(text.to_string()))
        .map_err(|_| format!("unknown {what} `{text}` ({names})"))
}

fn parse_trip_start(text: &str) -> Result<TripStart, String> {
    parse_name(text, "start", "first, any")
}

fn parse_trip_end(text: &str) -> Result<TripEnd, String> {
    parse_name(text, "end", "last, any, return_to_start")
}

fn parse_trip_metric(text: &str) -> Result<TripMetric, String> {
    parse_name(text, "metric", "cost, time_seconds, distance_m")
}

pub(crate) fn trip(args: TripArgs) -> Result<(), Failure> {
    let engine = args.common.engine()?;
    let (mut request, stops) = match args.common.request::<OptimizeTripRequest>()? {
        Some(request) => {
            let stops = from_flags(&request.stops);
            (request, stops)
        }
        None => {
            let stops = points_or_flags(
                args.stops_file.as_deref(),
                &args.stops,
                &args.common.columns,
            )?;
            let request = OptimizeTripRequest::new(positions(&stops), args.common.profile)
                .with_start(args.start)
                .with_end(args.end)
                .with_metric(args.metric);
            (request, stops)
        }
    };
    args.closures.extend(&mut request.overlays)?;
    args.traffic.resolve(&engine)?.apply(
        &engine,
        request.profile,
        &mut request.options,
        &mut request.departure_at_ms,
        &mut request.traffic_speeds,
    );
    let result = engine
        .optimize_trip(request)
        .map_err(|error| Failure::new(error.to_string()))?;
    let output = &args.common.output;
    // A CSV is the visiting order: one row per stop.
    let stops_only = output.format() == OutputFormat::Csv;
    output.write(&result, |result| {
        Ok(trip_layer(
            &engine,
            result,
            &stops,
            args.lines.lines,
            stops_only,
        ))
    })
}

/// What is reachable from an origin within `--minutes` or `--distance-m`:
/// one `--from`, every point of an `--origins` layer together (or each on
/// its own with `--each`), an `--area`, each polygon of an `--areas`
/// layer, or a request.
#[derive(Debug, Args)]
pub(crate) struct IsochroneArgs {
    #[command(flatten)]
    common: Common,
    /// The origin, `lat,lng`.
    #[arg(long, value_parser = parse_point, required_unless_present_any = ["request", "area", "origins", "areas"], allow_hyphen_values = true)]
    from: Option<GeoPoint>,
    /// A vertex of an area to start from instead of `--from`, `lat,lng`
    /// (repeat for each, at least 3): every road inside the area starts at
    /// zero. With `--reverse`, how soon one reaches the area from anywhere.
    #[arg(long, value_parser = parse_point, conflicts_with_all = ["from", "request"], allow_hyphen_values = true)]
    area: Vec<GeoPoint>,
    /// A point layer of origins (GeoJSON, CSV or GPX): everywhere reachable
    /// from any of them (at most 64), or with `--each` from each one.
    #[arg(long, value_name = "FILE", conflicts_with_all = ["from", "area", "request"])]
    origins: Option<PathBuf>,
    /// One isochrone per origin of `--origins` (each facility's catchment)
    /// instead of one for them all.
    #[arg(long, requires = "origins", conflicts_with_all = ["from", "area", "areas", "request"])]
    each: bool,
    /// A polygon layer of areas to start from: one area isochrone per
    /// polygon (its exterior ring).
    #[arg(long, value_name = "FILE", conflicts_with_all = ["from", "area", "origins", "request"])]
    areas: Option<PathBuf>,
    /// A travel-time contour in minutes (repeatable).
    #[arg(long, required_unless_present_any = ["request", "distance_m"])]
    minutes: Vec<f64>,
    /// A distance contour in metres along the cheapest path (repeatable; may
    /// be combined with `--minutes`).
    #[arg(long, value_name = "METRES")]
    distance_m: Vec<f64>,
    /// Measure travel to `--from` (or the area) instead of from it (where
    /// could someone have come from).
    #[arg(long)]
    reverse: bool,
    /// The polygons' grid cell size in metres (GeoJSON and CSV output draw
    /// polygons; default: the reached area's size over 256, 10 to 500 m).
    #[arg(long, value_name = "METRES")]
    resolution_m: Option<f64>,
    #[command(flatten)]
    closures: ClosureArgs,
    #[command(flatten)]
    traffic: TrafficArgs,
}

impl IsochroneArgs {
    /// The contours the flags ask for: time first, then distance, each in the
    /// order given.
    fn contours(&self) -> Vec<RouteIsochroneContour> {
        let time = self
            .minutes
            .iter()
            .map(|minutes| RouteIsochroneContour::time_s(minutes * 60.0));
        let distance = self
            .distance_m
            .iter()
            .map(|&metres| RouteIsochroneContour::distance_m(metres));
        time.chain(distance).collect()
    }

    fn direction(&self) -> RouteIsochroneDirection {
        if self.reverse {
            RouteIsochroneDirection::Reverse
        } else {
            RouteIsochroneDirection::Forward
        }
    }

    /// The polygon options a request gets: its own, else (for a layer, or
    /// with `--resolution-m`) the defaults with the flag's resolution.
    fn polygons(
        &self,
        existing: Option<RouteIsochronePolygonOptions>,
    ) -> Option<RouteIsochronePolygonOptions> {
        let wanted = self.common.output.wants_layer() || self.resolution_m.is_some();
        match existing {
            Some(mut options) => {
                if self.resolution_m.is_some() {
                    options.resolution_m = self.resolution_m;
                }
                Some(options)
            }
            None if wanted => Some(RouteIsochronePolygonOptions {
                resolution_m: self.resolution_m,
                ..RouteIsochronePolygonOptions::default()
            }),
            None => None,
        }
    }

    fn point_request(&self, origin: GeoPoint) -> RouteIsochroneRequest {
        let mut request = RouteIsochroneRequest::new(origin, self.common.profile, self.contours());
        request.direction = self.direction();
        request
    }

    fn area_request(&self, area: Vec<GeoPoint>) -> RouteAreaIsochroneRequest {
        let mut request =
            RouteAreaIsochroneRequest::new(area, self.common.profile, self.contours());
        request.direction = self.direction();
        request.polygons = self.polygons(None);
        request
    }
}

pub(crate) fn isochrone(args: IsochroneArgs) -> Result<(), Failure> {
    let engine = args.common.engine()?;
    let traffic = args.traffic.resolve(&engine)?;
    let output = &args.common.output;
    let mut overlays = Vec::new();
    args.closures.extend(&mut overlays)?;
    if !args.area.is_empty() {
        let mut request = args.area_request(args.area.clone());
        request.overlays = overlays;
        traffic.apply(
            &engine,
            request.profile,
            &mut request.options,
            &mut request.departure_at_ms,
            &mut request.traffic_speeds,
        );
        let result = engine
            .area_isochrone(request)
            .map_err(|error| Failure::new(error.to_string()))?;
        return output.write(&result, |result| {
            let mut layer = Layer::default();
            isochrone_features(&result.buckets, &[], &mut layer);
            Ok(layer)
        });
    }
    if let Some(path) = &args.areas {
        let areas = read_areas(path)?;
        let results: Vec<(Value, Result<_, String>)> = areas
            .into_iter()
            .map(|(id, ring)| {
                let mut request = args.area_request(ring);
                request.overlays = overlays.clone();
                traffic.apply(
                    &engine,
                    request.profile,
                    &mut request.options,
                    &mut request.departure_at_ms,
                    &mut request.traffic_speeds,
                );
                (
                    id,
                    engine
                        .area_isochrone(request)
                        .map_err(|error| error.to_string()),
                )
            })
            .collect();
        return write_isochrone_batch(output, &results, |result| &result.buckets, "areaId");
    }
    if let Some(path) = &args.origins {
        let origins = read_points(path, &args.common.columns)?;
        if origins.is_empty() {
            return Err(Failure::new(format!("{}: no origins", path.display())));
        }
        if args.each {
            let results: Vec<(Value, Result<_, String>)> = origins
                .iter()
                .map(|origin| {
                    let mut request = args.point_request(origin.point);
                    request.polygons = args.polygons(None);
                    request.overlays = overlays.clone();
                    traffic.apply(
                        &engine,
                        request.profile,
                        &mut request.options,
                        &mut request.departure_at_ms,
                        &mut request.traffic_speeds,
                    );
                    (
                        origin.id.clone(),
                        engine.isochrone(request).map_err(|error| error.to_string()),
                    )
                })
                .collect();
            return write_isochrone_batch(output, &results, |result| &result.buckets, "originId");
        }
        if origins.len() > MAX_ISOCHRONE_ORIGINS {
            return Err(Failure::new(format!(
                "{}: {} origins, more than an isochrone takes together ({MAX_ISOCHRONE_ORIGINS}); \
                 use --each for one isochrone per origin",
                path.display(),
                origins.len()
            )));
        }
        let mut request = args.point_request(origins[0].point);
        request.origins = origins[1..]
            .iter()
            .map(|origin| RouteIsochroneOrigin::new(origin.point))
            .collect();
        request.polygons = args.polygons(None);
        request.overlays = overlays;
        traffic.apply(
            &engine,
            request.profile,
            &mut request.options,
            &mut request.departure_at_ms,
            &mut request.traffic_speeds,
        );
        let result = engine
            .isochrone(request)
            .map_err(|error| Failure::new(error.to_string()))?;
        return output.write(&result, |result| {
            let mut layer = Layer::default();
            isochrone_features(&result.buckets, &[], &mut layer);
            Ok(layer)
        });
    }
    let mut request = match args.common.request::<RouteIsochroneRequest>()? {
        Some(request) => request,
        None => args.point_request(args.from.expect("required without --request")),
    };
    request.overlays.extend(overlays);
    traffic.apply(
        &engine,
        request.profile,
        &mut request.options,
        &mut request.departure_at_ms,
        &mut request.traffic_speeds,
    );
    request.polygons = args.polygons(request.polygons.take());
    let result = engine
        .isochrone(request)
        .map_err(|error| Failure::new(error.to_string()))?;
    output.write(&result, |result| {
        let mut layer = Layer::default();
        isochrone_features(&result.buckets, &[], &mut layer);
        Ok(layer)
    })
}

/// A batch of isochrones: the JSON list of each id's result or error, or
/// one layer of every result's polygons (an `error` feature for each that
/// failed).
fn write_isochrone_batch<T: Serialize>(
    output: &OutputArgs,
    results: &[(Value, Result<T, String>)],
    buckets: impl Fn(&T) -> &Vec<wayfarer::RouteIsochroneBucket>,
    id_name: &str,
) -> Result<(), Failure> {
    if !output.wants_layer() {
        return output.write_json(&batch_json(results));
    }
    let mut layer = Layer::default();
    for (id, result) in results {
        let prefix = [(id_name.to_string(), id.clone())];
        match result {
            Ok(result) => isochrone_features(buckets(result), &prefix, &mut layer),
            Err(message) => layer.push(
                Feature {
                    geometry: Geometry::None,
                    properties: prefix.to_vec(),
                }
                .with("error", message.clone()),
            ),
        }
    }
    output.write_layer(&layer)
}

/// The polygons of an areas layer, each as its id (as for points) and its
/// exterior ring; a MultiPolygon's parts are areas of their own, named
/// `id-1`, `id-2`, ….
fn read_areas(path: &Path) -> Result<Vec<(Value, Vec<GeoPoint>)>, Failure> {
    let features = read_features(path, &ColumnArgs::default(), None)?;
    let mut areas = Vec::new();
    for (index, feature) in features.into_iter().enumerate() {
        let id = feature
            .id
            .clone()
            .or_else(|| feature.property("id").cloned())
            .unwrap_or_else(|| Value::from(index));
        match feature.geometry {
            Some(InputGeometry::Polygon(rings)) => {
                areas.extend(rings.into_iter().next().map(|ring| (id, ring)));
            }
            Some(InputGeometry::MultiPolygon(polygons)) => {
                let single = polygons.len() == 1;
                for (part, rings) in polygons.into_iter().enumerate() {
                    let part_id = if single {
                        id.clone()
                    } else {
                        let base = id.as_str().map_or_else(|| id.to_string(), str::to_string);
                        Value::from(format!("{base}-{}", part + 1))
                    };
                    areas.extend(rings.into_iter().next().map(|ring| (part_id, ring)));
                }
            }
            Some(other) => {
                return Err(Failure::new(format!(
                    "{}: feature {index}: a {}, not a polygon",
                    path.display(),
                    other.kind()
                )));
            }
            None => {}
        }
    }
    if areas.is_empty() {
        return Err(Failure::new(format!("{}: no polygons", path.display())));
    }
    Ok(areas)
}

/// Match GPS traces onto the roads: a map-match request (`--request`) or
/// the tracks of a layer (`--track`: GPX tracks, GeoJSON lines or points,
/// CSV rows).
#[derive(Debug, Args)]
pub(crate) struct MatchArgs {
    /// The routing package.
    #[arg(value_name = "routing.mrt")]
    package: PathBuf,
    /// The map-match request as JSON (a file, or `-` for stdin):
    /// `{"samples": [{"position": {"lat", "lng"}, "sampledAtMs"}], "profile"}`.
    #[arg(long, value_name = "FILE", required_unless_present = "track")]
    request: Option<PathBuf>,
    /// A track layer: GPX, GeoJSON (lines with `coordTimes`, or points with
    /// a time property) or CSV; each line, or each `--group-field` value of
    /// the points, is one track.
    #[arg(long, value_name = "FILE", conflicts_with = "request")]
    track: Option<PathBuf>,
    /// The mobility profile of `--track`.
    #[arg(long, default_value = "wheeled", value_parser = parse_profile, conflicts_with = "request")]
    profile: MobilityProfile,
    #[command(flatten)]
    track_args: TrackArgs,
    /// In GeoJSON, add each matched sample's snapped point to the matched
    /// lines (a CSV is the samples alone).
    #[arg(long)]
    samples: bool,
    #[command(flatten)]
    output: OutputArgs,
}

pub(crate) fn map_match(args: MatchArgs) -> Result<(), Failure> {
    let engine = RoutingEngine::open(&args.package)
        .map_err(|error| Failure::new(format!("{}: {error}", args.package.display())))?;
    let output = &args.output;
    let csv = output.format() == OutputFormat::Csv;
    let (paths, samples) = (!csv, csv || args.samples);
    let Some(path) = &args.track else {
        let path = args.request.as_ref().expect("required without --track");
        let (request, warnings) = read_request(path, wire::from_str::<MapMatchRequest>)?;
        output.add_warnings(warnings);
        let result = engine
            .map_match(request)
            .map_err(|error| Failure::new(error.to_string()))?;
        return output.write(&result, |result| {
            let mut layer = Layer::default();
            match_features(&Value::from(0), result, paths, samples, &mut layer);
            Ok(layer)
        });
    };
    let tracks = read_tracks(path, &args.track_args)?;
    let results: Vec<(Value, Result<_, String>)> = tracks
        .into_iter()
        .map(|track| {
            let request = MapMatchRequest::new(track.samples, args.profile);
            (
                track.id,
                engine.map_match(request).map_err(|error| error.to_string()),
            )
        })
        .collect();
    if !output.wants_layer() {
        if let [(_, result)] = results.as_slice() {
            let result = result
                .as_ref()
                .map_err(|error| Failure::new(error.clone()))?;
            return output.write_result(result);
        }
        return output.write_json(&batch_json(&results));
    }
    let mut layer = Layer::default();
    for (id, result) in &results {
        match result {
            Ok(result) => match_features(id, result, paths, samples, &mut layer),
            Err(message) => layer.push(failed_track(id, message)),
        }
    }
    output.write_layer(&layer)
}

/// Where a point meets the roads the profile may use: `--at`, or every
/// point of a `--points` layer.
#[derive(Debug, Args)]
pub(crate) struct SnapArgs {
    #[command(flatten)]
    common: Common,
    /// The point, `lat,lng`.
    #[arg(long, value_parser = parse_point, required_unless_present_any = ["request", "points"], allow_hyphen_values = true)]
    at: Option<GeoPoint>,
    /// A point layer to snap (GeoJSON, CSV or GPX), instead of `--at`.
    #[arg(long, value_name = "FILE", conflicts_with_all = ["at", "request"])]
    points: Option<PathBuf>,
    /// How far from the point candidates may lie, in metres.
    #[arg(long)]
    max_distance_m: Option<u32>,
}

pub(crate) fn snap(args: SnapArgs) -> Result<(), Failure> {
    let engine = args.common.engine()?;
    let output = &args.common.output;
    let request_for = |point: GeoPoint| SnapRequest {
        max_distance_m: args.max_distance_m,
        ..SnapRequest::new(point, args.common.profile)
    };
    if let Some(path) = &args.points {
        let points = read_points(path, &args.common.columns)?;
        let results: Vec<_> = points
            .iter()
            .map(|point| engine.snap(request_for(point.point)))
            .collect();
        if !output.wants_layer() {
            let entries: Vec<Value> = points
                .iter()
                .zip(&results)
                .map(|(point, result)| json!({ "id": point.id, "result": result }))
                .collect();
            return output.write_json(&entries);
        }
        let mut layer = Layer::default();
        for (point, result) in points.iter().zip(&results) {
            layer.push(snap_feature(point, result));
        }
        return output.write_layer(&layer);
    }
    let request = match args.common.request::<SnapRequest>()? {
        Some(request) => request,
        None => request_for(args.at.expect("required without --request")),
    };
    let point = from_flags(&[request.point]).remove(0);
    let result = engine.snap(request);
    output.write(&result, |result| {
        let mut layer = Layer::default();
        layer.push(snap_feature(&point, result));
        Ok(layer)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use wayfarer::RouteIsochroneMetric;

    #[test]
    fn points_and_profiles_parse() {
        assert_eq!(
            parse_point("50.06, 19.94").unwrap(),
            GeoPoint::new(50.06, 19.94)
        );
        assert_eq!(
            parse_point("-33.9,18.4").unwrap(),
            GeoPoint::new(-33.9, 18.4)
        );
        assert!(parse_point("50.06").is_err());
        assert_eq!(parse_profile("on_foot").unwrap(), MobilityProfile::OnFoot);
        assert!(parse_profile("car").is_err());
        assert_eq!(
            parse_direction("to_source").unwrap(),
            NearestDirection::ToSource
        );
        assert!(parse_direction("towards").is_err());
        assert_eq!(
            parse_trip_end("return_to_start").unwrap(),
            TripEnd::ReturnToStart
        );
        assert_eq!(parse_trip_start("any").unwrap(), TripStart::Any);
        assert_eq!(
            parse_trip_metric("time_seconds").unwrap(),
            TripMetric::TimeSeconds
        );
        assert!(parse_trip_end("first").is_err());
    }

    #[test]
    fn isochrone_areas_come_from_repeated_vertices() {
        use clap::Parser;
        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: IsochroneArgs,
        }
        let parse = |extra: &[&str]| {
            let base = ["isochrone", "a.mrt", "--minutes", "5"];
            Wrapper::try_parse_from(base.iter().chain(extra)).map(|wrapper| wrapper.args)
        };
        let args = parse(&["--area", "1,1", "--area", "1,2", "--area", "-2,2"]).unwrap();
        assert_eq!(args.area.len(), 3);
        assert_eq!(args.area[2], GeoPoint::new(-2.0, 2.0));
        assert!(args.from.is_none());
        assert!(parse(&["--area", "1,1", "--from", "1,1"]).is_err());
        assert!(parse(&[]).is_err());
    }

    #[test]
    fn isochrone_flags_give_time_then_distance_contours() {
        use clap::Parser;
        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: IsochroneArgs,
        }
        let Wrapper { args } = Wrapper::try_parse_from([
            "isochrone",
            "a.mrt",
            "--from",
            "1,1",
            "--distance-m",
            "800",
            "--minutes",
            "5",
            "--distance-m",
            "400",
            "--reverse",
        ])
        .unwrap();
        assert!(args.reverse);
        assert!(args.area.is_empty());
        let contours: Vec<_> = args
            .contours()
            .into_iter()
            .map(|contour| (contour.metric, contour.contour))
            .collect();
        assert_eq!(
            contours,
            [
                (RouteIsochroneMetric::TimeSeconds, 300.0),
                (RouteIsochroneMetric::DistanceM, 800.0),
                (RouteIsochroneMetric::DistanceM, 400.0),
            ]
        );
    }
}
