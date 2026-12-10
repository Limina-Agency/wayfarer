//! `wayfarer scenario` and `wayfarer criticality`: a hazard scenario's
//! before and after, and a criticality scan's ranking, from the request JSON
//! (the C ABI's `wayfarer_scenario` and `wayfarer_criticality` take the
//! same), as the result JSON or a GIS layer.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use clap::Args;
use serde_json::{Value, json};
use wayfarer::wire;
use wayfarer::{
    CancelToken, GeoJsonMultiPolygon, GeoPoint, RouteCancellation, RoutingEngine, ScenarioBase,
    ScenarioStatus,
};
use wayfarer_service::{
    CriticalityWorkflowRequest, CriticalityWorkflowResult, ScenarioWorkflowRequest,
    ScenarioWorkflowResult,
};

use crate::Failure;
use crate::gis::closures::ClosureArgs;
use crate::gis::layer::{Feature, Geometry, Layer, OutputArgs};

/// Compare a matrix, nearest facilities or an isochrone with and without a
/// hazard scenario (a flood extent, a fire perimeter, closed bridges): per
/// cell or place the travel before and after, or per contour the area and
/// roads lost.
#[derive(Debug, Args)]
pub(crate) struct ScenarioArgs {
    /// The routing package.
    #[arg(value_name = "routing.mrt")]
    package: PathBuf,
    /// The scenario request as JSON (a file, or `-` for stdin; see
    /// schema/scenario-request.json).
    #[arg(long, value_name = "FILE")]
    request: PathBuf,
    /// Closure layers join the scenario's overlays.
    #[command(flatten)]
    closures: ClosureArgs,
    #[command(flatten)]
    output: OutputArgs,
}

/// Close candidate roads one at a time (listed edges, OSM ways, geometry,
/// or every bridge, tunnel or ford in a box) and rank them by what each
/// closure costs a set of trips.
#[derive(Debug, Args)]
pub(crate) struct CriticalityArgs {
    /// The routing package.
    #[arg(value_name = "routing.mrt")]
    package: PathBuf,
    /// The scan request as JSON (a file, or `-` for stdin; see
    /// schema/criticality-request.json).
    #[arg(long, value_name = "FILE")]
    request: PathBuf,
    /// Closure layers join the standing conditions (roads already closed in
    /// the baseline and every candidate's run).
    #[command(flatten)]
    closures: ClosureArgs,
    #[command(flatten)]
    output: OutputArgs,
}

pub(crate) fn scenario(args: ScenarioArgs) -> Result<(), Failure> {
    let engine = open(&args.package)?;
    let mut request = read_request(
        &args.request,
        &args.output,
        ScenarioWorkflowRequest::from_wire,
    )?;
    args.closures.extend(&mut request.scenario.overlays)?;
    let base = request.scenario.base.clone();
    let points = request.scenario.points_of_interest.clone();
    let result = wayfarer_service::compare_scenario(&engine, request)
        .map_err(|error| Failure::new(error.to_string()))?;
    args.output
        .write(&result, |result| Ok(scenario_layer(result, &base, &points)))
}

pub(crate) fn criticality(args: CriticalityArgs) -> Result<(), Failure> {
    let engine = open(&args.package)?;
    let mut request = read_request(
        &args.request,
        &args.output,
        CriticalityWorkflowRequest::from_wire,
    )?;
    args.closures.extend(&mut request.criticality.overlays)?;
    // Ctrl-C ends the scan with the candidates evaluated so far; a second
    // one exits.
    let token = CancelToken::new();
    let signals = Arc::new(AtomicUsize::new(0));
    let handler_token = token.clone();
    let _ = ctrlc::set_handler(move || {
        if signals.fetch_add(1, Ordering::Relaxed) == 0 {
            handler_token.cancel();
        } else {
            std::process::exit(130);
        }
    });
    request.criticality.cancellation = RouteCancellation::default().with_token(token);
    let result = wayfarer_service::scan_criticality(&engine, request)
        .map_err(|error| Failure::new(error.to_string()))?;
    if !result.criticality.complete {
        eprintln!(
            "warning: the scan stopped after {} of {} candidates",
            result.criticality.evaluated_candidate_count, result.criticality.candidate_count
        );
    }
    args.output
        .write(&result, |result| Ok(criticality_layer(result)))
}

fn open(package: &Path) -> Result<RoutingEngine, Failure> {
    RoutingEngine::open(package)
        .map_err(|error| Failure::new(format!("{}: {error}", package.display())))
}

/// Parses a request file through the wire layer (`parse`, the request
/// type's `from_wire`, which checks the engine request's keys beside
/// `overlaySets`): the one place the CLI reads hazard request JSON. Its
/// warnings go to stderr and into the result.
fn read_request<T>(
    path: &Path,
    output: &OutputArgs,
    parse: impl FnOnce(&str) -> Result<wire::Parsed<T>, wire::WireError>,
) -> Result<T, Failure> {
    let (request, warnings) = crate::query::read_request(path, parse)?;
    output.add_warnings(warnings);
    Ok(request)
}

fn status(status: ScenarioStatus) -> Value {
    serde_json::to_value(status).expect("a status serializes")
}

fn polygon(polygon: &GeoJsonMultiPolygon) -> Geometry {
    Geometry::Raw(serde_json::to_value(polygon).expect("a polygon serializes"))
}

/// A scenario result as a layer: matrix cells and nearest places as points
/// with their before and after travel, isochrone contours as their before,
/// after, lost and gained polygons, points of interest as points.
///
/// A matrix cell sits at its target, or at its source when the matrix has
/// one target and several sources (many places to one hospital).
fn scenario_layer(
    result: &ScenarioWorkflowResult,
    base: &ScenarioBase,
    points_of_interest: &[GeoPoint],
) -> Layer {
    let scenario = &result.scenario;
    let mut layer = Layer::default();
    match (
        base,
        &scenario.matrix,
        &scenario.nearest,
        &scenario.isochrone,
    ) {
        (ScenarioBase::Matrix(request), Some(matrix), _, _) => {
            let at_source = request.targets.len() == 1 && request.sources.len() > 1;
            for cell in &matrix.cells {
                let point = if at_source {
                    request.sources.get(cell.source_index)
                } else {
                    request.targets.get(cell.target_index)
                };
                layer.push(
                    Feature::new(point.map_or(Geometry::None, |point| Geometry::Point(*point)))
                        .with("sourceIndex", cell.source_index)
                        .with("targetIndex", cell.target_index)
                        .with("status", status(cell.status))
                        .with("beforeDurationS", cell.before.duration_s)
                        .with("afterDurationS", cell.after.duration_s)
                        .with("deltaS", cell.delta_s)
                        .with("beforeDistanceM", cell.before.distance_m)
                        .with("afterDistanceM", cell.after.distance_m)
                        .with("deltaDistanceM", cell.delta_distance_m),
                );
            }
        }
        (ScenarioBase::Nearest(request), _, Some(nearest), _) => {
            for place in &nearest.places {
                let (before, after) = (place.before.first(), place.after.first());
                let point = request.places.get(place.place_index);
                layer.push(
                    Feature::new(point.map_or(Geometry::None, |point| Geometry::Point(*point)))
                        .with("placeIndex", place.place_index)
                        .with("status", status(place.status))
                        .with("beforeFacilityIndex", before.map(|f| f.facility_index))
                        .with("afterFacilityIndex", after.map(|f| f.facility_index))
                        .with("beforeDurationS", before.map(|f| f.duration_s))
                        .with("afterDurationS", after.map(|f| f.duration_s))
                        .with("extraS", place.extra_s)
                        .with("beforeDistanceM", before.map(|f| f.distance_m))
                        .with("afterDistanceM", after.map(|f| f.distance_m))
                        .with("facilityChanged", place.facility_changed),
                );
            }
        }
        (ScenarioBase::Isochrone(_), _, _, Some(isochrone)) => {
            for (index, contour) in isochrone.contours.iter().enumerate() {
                let metric = serde_json::to_value(contour.metric).expect("a metric serializes");
                let sides = [
                    (
                        "before",
                        isochrone
                            .before
                            .buckets
                            .get(index)
                            .and_then(|bucket| bucket.polygon.as_ref()),
                        contour.area_before_m2,
                    ),
                    (
                        "after",
                        isochrone
                            .after
                            .buckets
                            .get(index)
                            .and_then(|bucket| bucket.polygon.as_ref()),
                        contour.area_after_m2,
                    ),
                    ("lost", contour.lost_polygon.as_ref(), contour.area_lost_m2),
                    (
                        "gained",
                        contour.gained_polygon.as_ref(),
                        contour.area_gained_m2,
                    ),
                ];
                for (part, geometry, area) in sides {
                    let Some(geometry) = geometry else {
                        continue;
                    };
                    layer.push(
                        Feature::new(polygon(geometry))
                            .with("part", part)
                            .with("contour", contour.contour)
                            .with("metric", metric.clone())
                            .with("areaM2", area)
                            .with("lostEdgeCount", contour.lost_edge_count)
                            .with("gainedEdgeCount", contour.gained_edge_count),
                    );
                }
            }
            for point in &isochrone.points_of_interest {
                let at = points_of_interest.get(point.point_index);
                for (contour, point_status) in isochrone.contours.iter().zip(&point.statuses) {
                    layer.push(
                        Feature::new(at.map_or(Geometry::None, |at| Geometry::Point(*at)))
                            .with("pointIndex", point.point_index)
                            .with("contour", contour.contour)
                            .with("status", status(*point_status)),
                    );
                }
            }
        }
        _ => {}
    }
    layer
}

/// A criticality result as a layer: each returned candidate as a line (or
/// multi-line) with its rank and impact.
fn criticality_layer(result: &CriticalityWorkflowResult) -> Layer {
    let mut layer = Layer::default();
    for candidate in &result.criticality.candidates {
        let geometry = match candidate.geometry.as_slice() {
            [] => Geometry::None,
            [line] => Geometry::LineString(line.clone()),
            lines => Geometry::Raw(json!({
                "type": "MultiLineString",
                "coordinates": lines
                    .iter()
                    .map(|line| line.iter().map(|point| [point.lng, point.lat]).collect::<Vec<_>>())
                    .collect::<Vec<_>>(),
            })),
        };
        layer.push(
            Feature::new(geometry)
                .with("rank", candidate.rank)
                .with("candidateIndex", candidate.candidate_index)
                .with(
                    "source",
                    serde_json::to_value(candidate.source).expect("a source serializes"),
                )
                .with("id", candidate.id.clone())
                .with("osmWayId", candidate.osm_way_id)
                .with("name", candidate.name.clone())
                .with("edgeCount", candidate.edge_ids.len())
                .with("affectedPairCount", candidate.affected_pair_count)
                .with("cutOffPairCount", candidate.cut_off_pair_count)
                .with("changedPairCount", candidate.changed_pair_count)
                .with("totalExtraS", candidate.total_extra_s)
                .with("worstExtraS", candidate.worst_extra_s)
                .with("totalExtraDistanceM", candidate.total_extra_distance_m)
                .with("facilityChangedCount", candidate.facility_changed_count),
        );
    }
    layer
}
