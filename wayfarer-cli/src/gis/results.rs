//! Query results as layers ([`Layer`]): one function per result type,
//! naming points by the input layer's ids.

use clap::ValueEnum;
use serde_json::Value;
use wayfarer::{
    GeoPoint, MapMatchResult, NearestResult, OptimizeTripResult, RouteIsochroneBucket,
    RouteIsochroneMetric, RouteMatrixCellStatus, RouteMatrixResult, RoutingEngine, SnapResult,
};

use super::layer::{Feature, Geometry, Layer};
use super::paths::path_line;
use super::points::InputPoint;

/// How a layer draws the way between two points.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub(crate) enum LineStyle {
    /// A straight line from one point to the other (a desire line).
    #[default]
    Straight,
    /// The path's road shapes (from its edge ids).
    Paths,
    /// No geometry: the attributes alone.
    None,
}

/// The geometry between `from` and `to` in `style`, the path through
/// `edge_ids` for [`LineStyle::Paths`] (straight when it has none). None
/// between a point and itself.
fn connection(
    engine: &RoutingEngine,
    style: LineStyle,
    from: GeoPoint,
    to: GeoPoint,
    edge_ids: &[u64],
) -> Geometry {
    if from == to {
        return Geometry::None;
    }
    match style {
        LineStyle::None => Geometry::None,
        LineStyle::Straight => Geometry::LineString(vec![from, to]),
        LineStyle::Paths => path_line(engine, edge_ids).map_or_else(
            || Geometry::LineString(vec![from, to]),
            Geometry::LineString,
        ),
    }
}

fn status_name(status: RouteMatrixCellStatus) -> Value {
    serde_json::to_value(status).unwrap_or(Value::Null)
}

fn metric_name(metric: RouteIsochroneMetric) -> Value {
    serde_json::to_value(metric).unwrap_or(Value::Null)
}

fn id_of(points: &[InputPoint], index: usize) -> Value {
    points
        .get(index)
        .map_or_else(|| Value::from(index), |point| point.id.clone())
}

/// A matrix as one feature per cell (long format): `sourceId`, `targetId`,
/// `status`, `distanceM`, `durationS`, `cost`, and `failureReason` where
/// a cell failed.
pub(crate) fn matrix_layer(
    engine: &RoutingEngine,
    result: &RouteMatrixResult,
    sources: &[InputPoint],
    targets: &[InputPoint],
    style: LineStyle,
) -> Layer {
    let mut layer = Layer::default();
    for cell in &result.cells {
        let geometry = match (
            sources.get(cell.source_index),
            targets.get(cell.target_index),
        ) {
            (Some(source), Some(target)) => {
                connection(engine, style, source.point, target.point, &cell.edge_ids)
            }
            _ => Geometry::None,
        };
        let mut feature = Feature::new(geometry)
            .with("sourceId", id_of(sources, cell.source_index))
            .with("targetId", id_of(targets, cell.target_index))
            .with("status", status_name(cell.status))
            .with("distanceM", cell.distance_m)
            .with("durationS", cell.duration_s)
            .with("cost", cell.cost);
        if let Some(reason) = &cell.failure_reason {
            feature.set("failureReason", reason.clone());
        }
        layer.push(feature);
    }
    layer
}

/// One source's nearest targets as features: one per hit (`sourceId`,
/// `targetId`, `rank` from 1, `cost`, `distanceM`, `durationS`), or one
/// point at the source with an `error` when it found none.
pub(crate) fn nearest_features(
    engine: &RoutingEngine,
    source: &InputPoint,
    targets: &[InputPoint],
    result: Result<&NearestResult, &str>,
    style: LineStyle,
    layer: &mut Layer,
) {
    let failed = |message: &str| {
        Feature::new(Geometry::Point(source.point))
            .with("sourceId", source.id.clone())
            .with("targetId", Value::Null)
            .with("rank", Value::Null)
            .with("error", message.to_string())
    };
    let result = match result {
        Ok(result) if !result.hits.is_empty() => result,
        Ok(_) => return layer.push(failed("no target is reachable")),
        Err(message) => return layer.push(failed(message)),
    };
    for (rank, hit) in result.hits.iter().enumerate() {
        let to = targets
            .get(hit.target_index)
            .map_or(source.point, |target| target.point);
        layer.push(
            Feature::new(connection(engine, style, source.point, to, &hit.edge_ids))
                .with("sourceId", source.id.clone())
                .with("targetId", id_of(targets, hit.target_index))
                .with("rank", rank + 1)
                .with("cost", hit.cost)
                .with("distanceM", hit.distance_m)
                .with("durationS", hit.duration_s),
        );
    }
}

/// A trip as its stops in visiting order (`stopId`, `sequence` from 1,
/// and the `distanceM` and `durationS` travelled to reach each, then the
/// stop's own properties) followed, unless `stops_only`, by its legs
/// (`sequence`, `fromId`, `toId`, `cost`, `distanceM`, `durationS`).
pub(crate) fn trip_layer(
    engine: &RoutingEngine,
    result: &OptimizeTripResult,
    stops: &[InputPoint],
    style: LineStyle,
    stops_only: bool,
) -> Layer {
    let mut layer = Layer::default();
    let (mut distance, mut duration) = (0.0, 0.0);
    for (sequence, index) in result.order.iter().enumerate() {
        if sequence > 0
            && let Some(leg) = result.legs.get(sequence - 1)
        {
            distance += leg.distance_m;
            duration += leg.duration_s;
        }
        let Some(stop) = stops.get(*index) else {
            continue;
        };
        layer.push(
            Feature::new(Geometry::Point(stop.point))
                .with("stopId", stop.id.clone())
                .with("sequence", sequence + 1)
                .with("distanceM", distance)
                .with("durationS", duration)
                .with_input_properties(&stop.properties),
        );
    }
    if stops_only {
        return layer;
    }
    for (sequence, leg) in result.legs.iter().enumerate() {
        let (Some(from), Some(to)) = (stops.get(leg.from_index), stops.get(leg.to_index)) else {
            continue;
        };
        layer.push(
            Feature::new(connection(
                engine,
                style,
                from.point,
                to.point,
                &leg.edge_ids,
            ))
            .with("sequence", sequence + 1)
            .with("fromId", from.id.clone())
            .with("toId", to.id.clone())
            .with("cost", leg.cost)
            .with("distanceM", leg.distance_m)
            .with("durationS", leg.duration_s),
        );
    }
    layer
}

/// An isochrone's buckets as polygon features (`metric`, `contour` in the
/// metric's unit, `minutes` for time contours), each after `prefix`'s
/// properties (the origin's id, say). A bucket with no polygon is left
/// out.
pub(crate) fn isochrone_features(
    buckets: &[RouteIsochroneBucket],
    prefix: &[(String, Value)],
    layer: &mut Layer,
) {
    for bucket in buckets {
        let Some(polygon) = &bucket.polygon else {
            continue;
        };
        if polygon.coordinates.is_empty() {
            continue;
        }
        let geometry = serde_json::to_value(polygon).map_or(Geometry::None, Geometry::Raw);
        let mut feature = Feature {
            geometry,
            properties: prefix.to_vec(),
        }
        .with("metric", metric_name(bucket.metric))
        .with("contour", bucket.contour);
        if bucket.metric == RouteIsochroneMetric::TimeSeconds {
            feature.set("minutes", bucket.contour / 60.0);
        }
        layer.push(feature);
    }
}

/// A snap as one point: where it snapped (or the input point when it did
/// not), with `id`, `snapped`, `snapDistanceM`, `edgeId`, then the input's
/// properties.
pub(crate) fn snap_feature(point: &InputPoint, result: &SnapResult) -> Feature {
    let best = result.candidates.first();
    Feature::new(Geometry::Point(
        best.map_or(point.point, |candidate| candidate.snapped_point),
    ))
    .with("id", point.id.clone())
    .with("snapped", best.is_some())
    .with("snapDistanceM", best.map(|candidate| candidate.distance_m))
    .with("edgeId", best.map(|candidate| candidate.edge_id))
    .with_input_properties(&point.properties)
}

/// A map match as features: each sub-path's line (`kind` path, `trackId`,
/// `subPath`, `distanceM`, `matchedSamples`, `breakReason`) and, with
/// `samples`, each matched sample's snapped point (`kind` sample,
/// `trackId`, `sampleIndex`, `subPath`, `edgeId`, `distanceM`, `rawLat`,
/// `rawLng`).
pub(crate) fn match_features(
    track: &Value,
    result: &MapMatchResult,
    paths: bool,
    samples: bool,
    layer: &mut Layer,
) {
    if paths {
        for (index, sub_path) in result.sub_paths.iter().enumerate() {
            if sub_path.geometry.len() < 2 {
                continue;
            }
            layer.push(
                Feature::new(Geometry::LineString(sub_path.geometry.clone()))
                    .with("kind", "path")
                    .with("trackId", track.clone())
                    .with("subPath", index)
                    .with("distanceM", sub_path.distance_meters)
                    .with("matchedSamples", sub_path.matched_sample_count)
                    .with("breakReason", sub_path.break_reason.clone()),
            );
        }
    }
    if samples {
        for sample in &result.samples {
            layer.push(
                Feature::new(Geometry::Point(sample.snapped_position))
                    .with("kind", "sample")
                    .with("trackId", track.clone())
                    .with("sampleIndex", sample.sample_index)
                    .with("subPath", sample.sub_path_index)
                    .with("edgeId", sample.matched_edge_id)
                    .with("distanceM", sample.distance_meters)
                    .with("rawLat", sample.raw_position.lat)
                    .with("rawLng", sample.raw_position.lng),
            );
        }
    }
}

/// A failed track as one feature with its id and `error`.
pub(crate) fn failed_track(track: &Value, message: &str) -> Feature {
    Feature::new(Geometry::None)
        .with("kind", "error")
        .with("trackId", track.clone())
        .with("error", message.to_string())
}
