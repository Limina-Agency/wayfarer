//! Closure layers: a flood extent, fire perimeter or blocked roads as the
//! request's overlays. Each point, line and polygon (each part of a Multi*)
//! becomes one overlay; a polygon covers the roads inside its exterior ring
//! (holes are dropped, with a warning: the roads in them stay closed).
//!
//! A feature's properties may set its own `policy` (no_go, slow_go,
//! warning, discount, open), `costMultiplier`, `speedKph`,
//! `projectionDistanceM` and `profiles` (a list or comma-separated names);
//! the flags set the rest.

use std::path::{Path, PathBuf};

use clap::Args;
use serde_json::Value;
use wayfarer::limits::{
    MAX_ROUTE_OVERLAY_POINTS, MAX_ROUTE_OVERLAYS, MAX_ROUTE_PROJECTION_DISTANCE_M,
};
use wayfarer::{
    GeoPoint, MobilityProfile, RouteOverlay, RouteOverlayGeometryKind, RouteOverlayPolicy,
};

use super::{ColumnArgs, InputGeometry, read_features};
use crate::Failure;

/// The default projection distance of a closure: the overlay-set default,
/// enough to cover the road a line is drawn along. A polygon covers the
/// roads inside it whatever the distance.
pub(crate) const PROJECTION_DISTANCE_M: u32 = 20;

/// Closure layers and how their features close roads.
#[derive(Debug, Clone, Args)]
pub(crate) struct ClosureArgs {
    /// A layer whose features close roads (GeoJSON, CSV with WKT, GPX;
    /// repeatable): polygons close the roads inside, lines and points the
    /// roads within `--closure-distance-m`.
    #[arg(long = "closures", value_name = "FILE")]
    pub(crate) files: Vec<PathBuf>,
    /// What the closures do, unless a feature's `policy` says otherwise:
    /// no_go, slow_go (with `--closure-cost-multiplier`), warning, discount
    /// or open.
    #[arg(long, default_value = "no_go", value_parser = parse_policy, requires = "files")]
    pub(crate) closure_policy: RouteOverlayPolicy,
    /// How far from a line or point closure roads are covered, in metres,
    /// 1 to 100,000 (default 20; a polygon covers the roads inside it),
    /// unless a feature's `projectionDistanceM` says otherwise.
    #[arg(long, value_name = "METRES", requires = "files", value_parser = clap::value_parser!(u32).range(1..=i64::from(MAX_ROUTE_PROJECTION_DISTANCE_M)))]
    pub(crate) closure_distance_m: Option<u32>,
    /// The cost multiplier of slow_go and discount closures, unless a
    /// feature's `costMultiplier` says otherwise.
    #[arg(long, value_name = "FACTOR", requires = "files")]
    pub(crate) closure_cost_multiplier: Option<f64>,
}

fn parse_policy(text: &str) -> Result<RouteOverlayPolicy, String> {
    serde_json::from_value(Value::String(text.to_string()))
        .map_err(|_| format!("unknown policy `{text}` (no_go, slow_go, warning, discount, open)"))
}

impl ClosureArgs {
    /// Every closure layer's overlays, in file and feature order.
    pub(crate) fn overlays(&self) -> Result<Vec<RouteOverlay>, Failure> {
        let mut overlays = Vec::new();
        for path in &self.files {
            overlays.extend(read_overlays(path, self)?);
        }
        if overlays.len() > MAX_ROUTE_OVERLAYS {
            return Err(Failure::new(format!(
                "the closure layers make {} overlays, more than a request takes ({}); \
                 dissolve the layer into fewer features first (ogr2ogr -dialect sqlite \
                 -sql \"SELECT ST_Union(geometry) FROM layer\")",
                overlays.len(),
                MAX_ROUTE_OVERLAYS
            )));
        }
        let points: usize = overlays.iter().map(|overlay| overlay.points.len()).sum();
        if points > MAX_ROUTE_OVERLAY_POINTS {
            return Err(Failure::new(format!(
                "the closure layers have {points} points, more than a request takes \
                 ({MAX_ROUTE_OVERLAY_POINTS}); simplify them first (ogr2ogr -simplify 0.0001)"
            )));
        }
        Ok(overlays)
    }

    /// Adds the closure layers' overlays to a request's.
    pub(crate) fn extend(&self, overlays: &mut Vec<RouteOverlay>) -> Result<(), Failure> {
        if self.files.is_empty() {
            return Ok(());
        }
        let mut added = self.overlays()?;
        overlays.append(&mut added);
        if overlays.len() > MAX_ROUTE_OVERLAYS {
            return Err(Failure::new(format!(
                "the request and the closure layers have {} overlays together, more than a \
                 request takes ({MAX_ROUTE_OVERLAYS})",
                overlays.len()
            )));
        }
        Ok(())
    }
}

/// The overlays of one closure layer.
pub(crate) fn read_overlays(
    path: &Path,
    defaults: &ClosureArgs,
) -> Result<Vec<RouteOverlay>, Failure> {
    let features = read_features(path, &ColumnArgs::default(), None)?;
    let mut overlays = Vec::new();
    let mut dropped_holes = 0usize;
    for (index, feature) in features.iter().enumerate() {
        let at = |message: String| {
            Failure::new(format!("{}: feature {index}: {message}", path.display()))
        };
        let Some(geometry) = &feature.geometry else {
            continue;
        };
        let policy = match feature.property("policy") {
            Some(Value::String(text)) => parse_policy(text).map_err(at)?,
            Some(Value::Null) | None => defaults.closure_policy,
            Some(other) => return Err(at(format!("policy {other} is not a name"))),
        };
        let number = |name: &str| -> Result<Option<f64>, Failure> {
            match feature.property(name) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::Number(number)) => Ok(number.as_f64()),
                Some(Value::String(text)) if text.trim().is_empty() => Ok(None),
                Some(Value::String(text)) => text
                    .trim()
                    .parse::<f64>()
                    .map(Some)
                    .map_err(|_| at(format!("{name} `{text}` is not a number"))),
                Some(other) => Err(at(format!("{name} {other} is not a number"))),
            }
        };
        let cost_multiplier = number("costMultiplier")?.or(defaults.closure_cost_multiplier);
        let speed_kph = number("speedKph")?;
        let distance = number("projectionDistanceM")?
            .map(|metres| {
                if metres.is_finite()
                    && (1.0..=f64::from(MAX_ROUTE_PROJECTION_DISTANCE_M)).contains(&metres)
                {
                    Ok(metres.round() as u32)
                } else {
                    Err(at(format!(
                        "projectionDistanceM {metres} is not 1 to {MAX_ROUTE_PROJECTION_DISTANCE_M}"
                    )))
                }
            })
            .transpose()?
            .or(defaults.closure_distance_m);
        let profiles = profiles(feature.property("profiles")).map_err(at)?;
        let mut parts: Vec<(RouteOverlayGeometryKind, Vec<GeoPoint>)> = Vec::new();
        let mut polygon = |rings: &[Vec<GeoPoint>], parts: &mut Vec<_>| {
            if let Some(outer) = rings.first() {
                parts.push((RouteOverlayGeometryKind::Polygon, outer.clone()));
            }
            dropped_holes += rings.len().saturating_sub(1);
        };
        match geometry {
            InputGeometry::Point(point) => {
                parts.push((RouteOverlayGeometryKind::Point, vec![*point]))
            }
            InputGeometry::MultiPoint(points) => parts.extend(
                points
                    .iter()
                    .map(|point| (RouteOverlayGeometryKind::Point, vec![*point])),
            ),
            InputGeometry::LineString(points) => {
                parts.push((RouteOverlayGeometryKind::Line, points.clone()));
            }
            InputGeometry::MultiLineString(lines) => parts.extend(
                lines
                    .iter()
                    .map(|line| (RouteOverlayGeometryKind::Line, line.clone())),
            ),
            InputGeometry::Polygon(rings) => polygon(rings, &mut parts),
            InputGeometry::MultiPolygon(polygons) => {
                for rings in polygons {
                    polygon(rings, &mut parts);
                }
            }
        }
        for (kind, points) in parts {
            let minimum = match kind {
                RouteOverlayGeometryKind::Point => 1,
                RouteOverlayGeometryKind::Line => 2,
                RouteOverlayGeometryKind::Polygon => 3,
            };
            if points.len() < minimum {
                return Err(at(format!("a {kind:?} part with {} points", points.len())));
            }
            if points.len() > MAX_ROUTE_OVERLAY_POINTS {
                return Err(at(format!(
                    "a part with {} points, more than an overlay takes ({MAX_ROUTE_OVERLAY_POINTS}); \
                     simplify the layer first (ogr2ogr -simplify 0.0001)",
                    points.len()
                )));
            }
            let projection_distance_m = distance.unwrap_or(PROJECTION_DISTANCE_M);
            let mut overlay = RouteOverlay::new(kind, points, policy, projection_distance_m);
            overlay.cost_multiplier = cost_multiplier;
            overlay.speed_kph = speed_kph;
            overlay.profiles = profiles.clone();
            overlays.push(overlay);
        }
    }
    if dropped_holes > 0 {
        eprintln!(
            "warning: {}: {dropped_holes} polygon hole(s) dropped; the roads inside them are \
             covered too",
            path.display()
        );
    }
    Ok(overlays)
}

/// `profiles` as a list of names or one comma-separated string.
fn profiles(value: Option<&Value>) -> Result<Vec<MobilityProfile>, String> {
    let names: Vec<String> = match value {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::String(text)) => text
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_string)
            .collect(),
        Some(Value::Array(list)) => list
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| format!("profile {item} is not a name"))
            })
            .collect::<Result<_, _>>()?,
        Some(other) => return Err(format!("profiles {other} is not a list")),
    };
    names
        .iter()
        .map(|name| crate::query::parse_profile(name))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn layer(text: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("closures.geojson");
        std::fs::File::create(&path)
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
        (dir, path)
    }

    fn args(path: &Path) -> ClosureArgs {
        ClosureArgs {
            files: vec![path.to_path_buf()],
            closure_policy: RouteOverlayPolicy::NoGo,
            closure_distance_m: None,
            closure_cost_multiplier: None,
        }
    }

    #[test]
    fn parts_become_overlays_with_defaults_and_feature_overrides() {
        let (_dir, path) = layer(
            r#"{"type":"FeatureCollection","features":[
              {"type":"Feature","geometry":{"type":"MultiPolygon","coordinates":[
                 [[[19,50],[19.1,50],[19.1,50.1],[19,50]],[[19.02,50.02],[19.04,50.02],[19.02,50.04],[19.02,50.02]]],
                 [[[20,50],[20.1,50],[20.1,50.1],[20,50]]]]},"properties":{}},
              {"type":"Feature","geometry":{"type":"LineString","coordinates":[[19,50],[19.01,50.01]]},
               "properties":{"policy":"slow_go","costMultiplier":"3","projectionDistanceM":5,"profiles":"wheeled, truck"}},
              {"type":"Feature","geometry":{"type":"Point","coordinates":[19,50]},"properties":{"policy":"open","speedKph":10,"profiles":["on_foot"]}},
              {"type":"Feature","geometry":null,"properties":{}}
            ]}"#,
        );
        let overlays = args(&path).overlays().unwrap();
        assert_eq!(overlays.len(), 4);
        assert_eq!(overlays[0].geometry_kind, RouteOverlayGeometryKind::Polygon);
        assert_eq!(overlays[0].points.len(), 4);
        assert_eq!(overlays[0].policy, RouteOverlayPolicy::NoGo);
        assert_eq!(overlays[0].projection_distance_m, PROJECTION_DISTANCE_M);
        assert_eq!(overlays[1].geometry_kind, RouteOverlayGeometryKind::Polygon);
        assert_eq!(overlays[2].geometry_kind, RouteOverlayGeometryKind::Line);
        assert_eq!(overlays[2].policy, RouteOverlayPolicy::SlowGo);
        assert_eq!(overlays[2].cost_multiplier, Some(3.0));
        assert_eq!(overlays[2].projection_distance_m, 5);
        assert_eq!(
            overlays[2].profiles,
            vec![MobilityProfile::Wheeled, MobilityProfile::Truck]
        );
        assert_eq!(overlays[3].geometry_kind, RouteOverlayGeometryKind::Point);
        assert_eq!(overlays[3].policy, RouteOverlayPolicy::Open);
        assert_eq!(overlays[3].speed_kph, Some(10.0));
        assert_eq!(overlays[3].projection_distance_m, PROJECTION_DISTANCE_M);
    }

    #[test]
    fn flags_set_the_defaults() {
        let (_dir, path) = layer(r#"{"type":"LineString","coordinates":[[19,50],[19.01,50.01]]}"#);
        let mut args = args(&path);
        args.closure_policy = RouteOverlayPolicy::SlowGo;
        args.closure_distance_m = Some(40);
        args.closure_cost_multiplier = Some(4.0);
        let overlays = args.overlays().unwrap();
        assert_eq!(overlays[0].policy, RouteOverlayPolicy::SlowGo);
        assert_eq!(overlays[0].projection_distance_m, 40);
        assert_eq!(overlays[0].cost_multiplier, Some(4.0));
    }

    #[test]
    fn bad_features_and_too_many_overlays_fail() {
        let (_dir, path) = layer(
            r#"{"type":"Feature","geometry":{"type":"Point","coordinates":[19,50]},"properties":{"policy":"flood"}}"#,
        );
        assert!(args(&path).overlays().is_err());
        let (_dir, path) = layer(r#"{"type":"LineString","coordinates":[[19,50]]}"#);
        assert!(args(&path).overlays().is_err());
        let points: Vec<String> = (0..=MAX_ROUTE_OVERLAYS)
            .map(|index| format!("[19.{index:03},50]"))
            .collect();
        let (_dir, path) = layer(&format!(
            r#"{{"type":"MultiPoint","coordinates":[{}]}}"#,
            points.join(",")
        ));
        let error = args(&path).overlays().unwrap_err();
        assert!(error.message.contains("dissolve"), "{}", error.message);
        let mut existing = vec![];
        let (_dir, path) = layer(r#"{"type":"Point","coordinates":[19,50]}"#);
        args(&path).extend(&mut existing).unwrap();
        assert_eq!(existing.len(), 1);
    }
}
