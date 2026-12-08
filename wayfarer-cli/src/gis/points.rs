//! Point layers: sources, targets, stops, origins and points to snap.

use std::path::Path;

use serde_json::Value;
use wayfarer::GeoPoint;

use super::{ColumnArgs, InputGeometry, read_features};
use crate::Failure;

/// A point of an input layer, with the id results name it by and its
/// properties.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct InputPoint {
    /// `--id-field`'s value, else the feature's `id`, else an `id`
    /// property, else the feature's index from 0.
    pub(crate) id: Value,
    pub(crate) point: GeoPoint,
    pub(crate) properties: Vec<(String, Value)>,
}

/// Points given as `lat,lng` flags, named by their index.
pub(crate) fn from_flags(points: &[GeoPoint]) -> Vec<InputPoint> {
    points
        .iter()
        .enumerate()
        .map(|(index, point)| InputPoint {
            id: Value::from(index),
            point: *point,
            properties: Vec::new(),
        })
        .collect()
}

/// The points of a layer file (`-` for stdin). Every feature must be a
/// point (a one-point MultiPoint counts).
pub(crate) fn read_points(path: &Path, columns: &ColumnArgs) -> Result<Vec<InputPoint>, Failure> {
    let features = read_features(path, columns, None)?;
    let mut points = Vec::with_capacity(features.len());
    for (index, feature) in features.into_iter().enumerate() {
        let at = |message: String| {
            Failure::new(format!("{}: feature {index}: {message}", path.display()))
        };
        let point = match &feature.geometry {
            Some(InputGeometry::Point(point)) => *point,
            Some(InputGeometry::MultiPoint(list)) if list.len() == 1 => list[0],
            Some(InputGeometry::MultiPoint(list)) => {
                return Err(at(format!(
                    "a MultiPoint of {} points; explode it into points first \
                     (ogr2ogr -explodecollections)",
                    list.len()
                )));
            }
            Some(other) => {
                return Err(at(format!(
                    "a {}, not a point (take its centroids or vertices first)",
                    other.kind()
                )));
            }
            None => return Err(at("no geometry".into())),
        };
        let id = match &columns.id_field {
            Some(field) => feature
                .property(field)
                .cloned()
                .ok_or_else(|| at(format!("no property `{field}`")))?,
            None => feature
                .id
                .clone()
                .or_else(|| feature.property("id").cloned())
                .unwrap_or_else(|| Value::from(index)),
        };
        points.push(InputPoint {
            id,
            point,
            properties: feature.properties,
        });
    }
    Ok(points)
}

/// The points of `file` when given, else of the `lat,lng` flags.
pub(crate) fn points_or_flags(
    file: Option<&Path>,
    flags: &[GeoPoint],
    columns: &ColumnArgs,
) -> Result<Vec<InputPoint>, Failure> {
    match file {
        Some(path) => read_points(path, columns),
        None => Ok(from_flags(flags)),
    }
}

/// The bare positions of `points`.
pub(crate) fn positions(points: &[InputPoint]) -> Vec<GeoPoint> {
    points.iter().map(|point| point.point).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Write;

    fn file(name: &str, text: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        std::fs::File::create(&path)
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
        (dir, path)
    }

    #[test]
    fn ids_come_from_the_field_the_feature_or_the_index() {
        let (_dir, path) = file(
            "p.geojson",
            r#"{"type":"FeatureCollection","features":[
              {"type":"Feature","id":5,"geometry":{"type":"Point","coordinates":[19.9,50.1]},"properties":{"code":"a"}},
              {"type":"Feature","geometry":{"type":"MultiPoint","coordinates":[[19.8,50.0]]},"properties":{"id":"x","code":"b"}},
              {"type":"Feature","geometry":{"type":"Point","coordinates":[19.7,49.9]},"properties":{"code":"c"}}
            ]}"#,
        );
        let points = read_points(&path, &ColumnArgs::default()).unwrap();
        let ids: Vec<_> = points.iter().map(|point| point.id.clone()).collect();
        assert_eq!(ids, vec![json!(5), json!("x"), json!(2)]);
        assert_eq!(points[1].point, GeoPoint::new(50.0, 19.8));
        let columns = ColumnArgs {
            id_field: Some("code".into()),
            ..ColumnArgs::default()
        };
        let points = read_points(&path, &columns).unwrap();
        assert_eq!(points[2].id, json!("c"));
        let columns = ColumnArgs {
            id_field: Some("missing".into()),
            ..ColumnArgs::default()
        };
        assert!(read_points(&path, &columns).is_err());
    }

    #[test]
    fn lines_and_multipoints_are_refused() {
        let (_dir, path) = file(
            "l.geojson",
            r#"{"type":"LineString","coordinates":[[0,0],[1,1]]}"#,
        );
        let error = read_points(&path, &ColumnArgs::default()).unwrap_err();
        assert!(error.message.contains("not a point"), "{}", error.message);
        let (_dir, path) = file(
            "m.geojson",
            r#"{"type":"MultiPoint","coordinates":[[0,0],[1,1]]}"#,
        );
        let error = read_points(&path, &ColumnArgs::default()).unwrap_err();
        assert!(error.message.contains("explode"), "{}", error.message);
    }
}
