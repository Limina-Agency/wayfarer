//! `wayfarer route | matrix | nearest | trip | isochrone | match | snap`: requests on a
//! routing package, from flags or from the request JSON the C ABI takes
//! (`--request`), with the result as JSON (or GeoJSON) on stdout.

use std::collections::BTreeSet;
use std::io::Read;
use std::path::{Path, PathBuf};

use clap::Args;
use serde::de::DeserializeOwned;
use serde_json::Value;
use wayfarer::{
    GeoPoint, GeometryFormat, MapMatchRequest, MobilityProfile, NearestDirection, NearestRequest,
    OptimizeTripRequest, RouteAreaIsochroneRequest, RouteIsochroneContour, RouteIsochroneDirection,
    RouteIsochroneMetric, RouteIsochroneRequest, RouteMatrixRequest, RouteRequest, RoutingEngine,
    SnapRequest, TripEnd, TripMetric, TripStart,
};
use wayfarer_service::geojson::route_feature_collection;
use wayfarer_service::{
    RouteResultPart, RouteWorkflowRequest, RouteWorkflowSourceContext, RoutingSourceId,
    compile_route_workflow,
};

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

/// The package and the request source every query takes.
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
}

impl Common {
    fn engine(&self) -> Result<RoutingEngine, Failure> {
        RoutingEngine::open(&self.package)
            .map_err(|error| Failure::new(format!("{}: {error}", self.package.display())))
    }

    /// The `--request` JSON, if given.
    fn request<T: DeserializeOwned>(&self) -> Result<Option<T>, Failure> {
        let Some(path) = &self.request else {
            return Ok(None);
        };
        let text = read_text(path)?;
        serde_json::from_str(&text)
            .map(Some)
            .map_err(|error| Failure::new(format!("{}: {error}", path.display())))
    }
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

/// Route through two or more points (`--from`, any `--via`, `--to`), or a
/// route request with overlays (`--request`).
#[derive(Debug, Args)]
pub(crate) struct RouteArgs {
    #[command(flatten)]
    common: Common,
    /// The origin, `lat,lng`.
    #[arg(long, value_parser = parse_point, required_unless_present_any = ["request", "area"], allow_hyphen_values = true)]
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
    #[arg(long, value_parser = parse_point, required_unless_present = "request", allow_hyphen_values = true)]
    to: Option<GeoPoint>,
    /// Print the route as a GeoJSON FeatureCollection (the line and its
    /// locations) instead of the route JSON.
    #[arg(long)]
    geojson: bool,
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
    let mut request = match args.common.request::<RouteWorkflowRequest>()? {
        Some(request) => request,
        None => {
            let points = args
                .from
                .into_iter()
                .chain(args.via.iter().copied())
                .chain(args.to);
            RouteRequest::through(points, args.common.profile).into()
        }
    };
    if let Some(format) = args.geometry_format {
        request.route.geometry_format = format;
    }
    if let Some(include) = args.include {
        request.include = Some(include);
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
    if args.geojson {
        let collection = route_feature_collection(&result)
            .map_err(|error| Failure::new(format!("route geometry: {error}")))?;
        print_json(&collection)
    } else {
        print_json(&result)
    }
}

/// Distances and durations from every `--source` to every `--target`.
#[derive(Debug, Args)]
pub(crate) struct MatrixArgs {
    #[command(flatten)]
    common: Common,
    /// A source, `lat,lng` (repeatable).
    #[arg(long = "source", value_parser = parse_point, required_unless_present = "request", allow_hyphen_values = true)]
    sources: Vec<GeoPoint>,
    /// A target, `lat,lng` (repeatable).
    #[arg(long = "target", value_parser = parse_point, required_unless_present = "request", allow_hyphen_values = true)]
    targets: Vec<GeoPoint>,
}

pub(crate) fn matrix(args: MatrixArgs) -> Result<(), Failure> {
    let engine = args.common.engine()?;
    let request = match args.common.request::<RouteMatrixRequest>()? {
        Some(request) => request,
        None => RouteMatrixRequest::new(args.sources, args.targets, args.common.profile),
    };
    print_json(&engine.matrix(request))
}

/// The `k` of the `--target`s cheapest to reach from `--source` (or to reach
/// it from), by route cost.
#[derive(Debug, Args)]
pub(crate) struct NearestArgs {
    #[command(flatten)]
    common: Common,
    /// The source, `lat,lng`.
    #[arg(long, value_parser = parse_point, required_unless_present = "request", allow_hyphen_values = true)]
    source: Option<GeoPoint>,
    /// A target, `lat,lng` (repeatable; hits name targets by their index in
    /// this order, from 0).
    #[arg(long = "target", value_parser = parse_point, required_unless_present = "request", allow_hyphen_values = true)]
    targets: Vec<GeoPoint>,
    /// How many targets to return (at most the number of targets).
    #[arg(short, long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..))]
    k: u32,
    /// Which way travel is measured: from_source (the targets the source
    /// reaches soonest) or to_source (the targets that reach it soonest).
    #[arg(long, default_value = "from_source", value_parser = parse_direction)]
    direction: NearestDirection,
}

/// A nearest-targets direction by its JSON name.
fn parse_direction(text: &str) -> Result<NearestDirection, String> {
    serde_json::from_value(Value::String(text.to_string()))
        .map_err(|_| format!("unknown direction `{text}` (from_source, to_source)"))
}

pub(crate) fn nearest(args: NearestArgs) -> Result<(), Failure> {
    let engine = args.common.engine()?;
    let request = match args.common.request::<NearestRequest>()? {
        Some(request) => request,
        None => NearestRequest {
            direction: args.direction,
            ..NearestRequest::new(
                args.source.expect("required without --request"),
                args.targets,
                args.k as usize,
                args.common.profile,
            )
        },
    };
    let result = engine
        .nearest(request)
        .map_err(|error| Failure::new(error.to_string()))?;
    print_json(&result)
}

/// The order to visit the `--stop`s in that costs least (up to 12 stops,
/// solved exactly over the matrix between them).
#[derive(Debug, Args)]
pub(crate) struct TripArgs {
    #[command(flatten)]
    common: Common,
    /// A stop, `lat,lng` (repeatable, 2 to 12; the order names stops by
    /// their index in this order, from 0).
    #[arg(long = "stop", value_parser = parse_point, required_unless_present = "request", allow_hyphen_values = true)]
    stops: Vec<GeoPoint>,
    /// Where the trip starts: first (the first stop) or any.
    #[arg(long, default_value = "first", value_parser = parse_trip_start)]
    start: TripStart,
    /// Where the trip ends: last (the last stop), any, or return_to_start.
    #[arg(long, default_value = "last", value_parser = parse_trip_end)]
    end: TripEnd,
    /// What the order minimises: cost, time_seconds or distance_m.
    #[arg(long, default_value = "cost", value_parser = parse_trip_metric)]
    metric: TripMetric,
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
    let request = match args.common.request::<OptimizeTripRequest>()? {
        Some(request) => request,
        None => OptimizeTripRequest {
            start: args.start,
            end: args.end,
            metric: args.metric,
            ..OptimizeTripRequest::new(args.stops, args.common.profile)
        },
    };
    let result = engine
        .optimize_trip(request)
        .map_err(|error| Failure::new(error.to_string()))?;
    print_json(&result)
}

/// What is reachable from `--from` within `--minutes` or `--distance-m` (or a
/// request).
#[derive(Debug, Args)]
pub(crate) struct IsochroneArgs {
    #[command(flatten)]
    common: Common,
    /// The origin, `lat,lng`.
    #[arg(long, value_parser = parse_point, required_unless_present_any = ["request", "area"], allow_hyphen_values = true)]
    from: Option<GeoPoint>,
    /// A vertex of an area to start from instead of `--from`, `lat,lng`
    /// (repeat for each, at least 3): every road inside the area starts at
    /// zero. With `--reverse`, how soon one reaches the area from anywhere.
    #[arg(long, value_parser = parse_point, conflicts_with_all = ["from", "request"], allow_hyphen_values = true)]
    area: Vec<GeoPoint>,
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
}

impl IsochroneArgs {
    /// The contours the flags ask for: time first, then distance, each in the
    /// order given.
    fn contours(&self) -> Vec<RouteIsochroneContour> {
        let time = self.minutes.iter().map(|minutes| RouteIsochroneContour {
            contour: minutes * 60.0,
            metric: RouteIsochroneMetric::TimeSeconds,
        });
        let distance = self.distance_m.iter().map(|&metres| RouteIsochroneContour {
            contour: metres,
            metric: RouteIsochroneMetric::DistanceM,
        });
        time.chain(distance).collect()
    }
}

pub(crate) fn isochrone(args: IsochroneArgs) -> Result<(), Failure> {
    let engine = args.common.engine()?;
    if !args.area.is_empty() {
        let mut request =
            RouteAreaIsochroneRequest::new(args.area.clone(), args.common.profile, args.contours());
        if args.reverse {
            request.direction = RouteIsochroneDirection::Reverse;
        }
        let result = engine
            .area_isochrone(request)
            .map_err(|error| Failure::new(error.to_string()))?;
        return print_json(&result);
    }
    let request = match args.common.request::<RouteIsochroneRequest>()? {
        Some(request) => request,
        None => {
            let mut request = RouteIsochroneRequest::new(
                args.from.expect("required without --request"),
                args.common.profile,
                args.contours(),
            );
            if args.reverse {
                request.direction = RouteIsochroneDirection::Reverse;
            }
            request
        }
    };
    let result = engine
        .isochrone(request)
        .map_err(|error| Failure::new(error.to_string()))?;
    print_json(&result)
}

/// Match a GPS trace (a map-match request, `--request`) onto the roads.
#[derive(Debug, Args)]
pub(crate) struct MatchArgs {
    /// The routing package.
    #[arg(value_name = "routing.mrt")]
    package: PathBuf,
    /// The map-match request as JSON (a file, or `-` for stdin):
    /// `{"samples": [{"position": {"lat", "lng"}, "sampledAtMs"}], "profile"}`.
    #[arg(long, value_name = "FILE")]
    request: PathBuf,
}

pub(crate) fn map_match(args: MatchArgs) -> Result<(), Failure> {
    let engine = RoutingEngine::open(&args.package)
        .map_err(|error| Failure::new(format!("{}: {error}", args.package.display())))?;
    let text = read_text(&args.request)?;
    let request: MapMatchRequest = serde_json::from_str(&text)
        .map_err(|error| Failure::new(format!("{}: {error}", args.request.display())))?;
    let result = engine
        .map_match(request)
        .map_err(|error| Failure::new(error.to_string()))?;
    print_json(&result)
}

/// Where a point meets the roads the profile may use.
#[derive(Debug, Args)]
pub(crate) struct SnapArgs {
    #[command(flatten)]
    common: Common,
    /// The point, `lat,lng`.
    #[arg(long, value_parser = parse_point, required_unless_present = "request", allow_hyphen_values = true)]
    at: Option<GeoPoint>,
    /// How far from the point candidates may lie, in metres.
    #[arg(long)]
    max_distance_m: Option<u32>,
}

pub(crate) fn snap(args: SnapArgs) -> Result<(), Failure> {
    let engine = args.common.engine()?;
    let request = match args.common.request::<SnapRequest>()? {
        Some(request) => request,
        None => SnapRequest {
            max_distance_m: args.max_distance_m,
            ..SnapRequest::new(
                args.at.expect("required without --request"),
                args.common.profile,
            )
        },
    };
    print_json(&engine.snap(request))
}

#[cfg(test)]
mod tests {
    use super::*;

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
