//! Reads GeoJSON (RFC 7946): a `FeatureCollection`, one `Feature`, a bare
//! geometry or a `GeometryCollection`, or newline-delimited features
//! (GeoJSONSeq). A legacy `crs` member must name WGS 84.

use serde_json::{Map, Value};
use wayfarer::GeoPoint;

use super::time::parse_time_ms;
use super::{InputFeature, InputGeometry};

/// The features of a GeoJSON text.
pub(crate) fn read(text: &str) -> Result<Vec<InputFeature>, String> {
    let text = text.trim_start_matches('\u{feff}');
    match serde_json::from_str::<Value>(text) {
        Ok(value) => {
            check_crs(&value)?;
            let mut features = Vec::new();
            collect(&value, &mut features)?;
            Ok(features)
        }
        // GeoJSON text sequences: one feature per line (RFC 8142 puts a
        // record separator before each).
        Err(error) if text.lines().filter(|line| !line.trim().is_empty()).count() > 1 => {
            let mut features = Vec::new();
            for (number, line) in text.lines().enumerate() {
                let line = line.trim().trim_start_matches('\u{1e}');
                if line.is_empty() {
                    continue;
                }
                let value: Value = serde_json::from_str(line).map_err(|_| {
                    format!(
                        "not GeoJSON ({error}), nor GeoJSONSeq (line {})",
                        number + 1
                    )
                })?;
                collect(&value, &mut features)?;
            }
            Ok(features)
        }
        Err(error) => Err(format!("not GeoJSON: {error}")),
    }
}

/// Refuses a `crs` member naming anything but WGS 84 longitude, latitude.
fn check_crs(value: &Value) -> Result<(), String> {
    let Some(name) = value
        .pointer("/crs/properties/name")
        .and_then(Value::as_str)
    else {
        return Ok(());
    };
    let wgs84 = ["CRS84", "EPSG::4326", "EPSG:4326", "CRS:84"];
    if wgs84.iter().any(|known| name.ends_with(known)) {
        Ok(())
    } else {
        Err(format!(
            "the layer's crs is {name}; reproject it to EPSG:4326 \
             (ogr2ogr -t_srs EPSG:4326 out.geojson in.geojson)"
        ))
    }
}

fn collect(value: &Value, features: &mut Vec<InputFeature>) -> Result<(), String> {
    let kind = value.get("type").and_then(Value::as_str).unwrap_or("");
    match kind {
        "FeatureCollection" => {
            let list = value
                .get("features")
                .and_then(Value::as_array)
                .ok_or("a FeatureCollection without `features`")?;
            for (index, feature) in list.iter().enumerate() {
                features.push(
                    feature_of(feature).map_err(|error| format!("feature {index}: {error}"))?,
                );
            }
            Ok(())
        }
        "Feature" => {
            features.push(feature_of(value)?);
            Ok(())
        }
        "GeometryCollection" => {
            for geometry in value
                .get("geometries")
                .and_then(Value::as_array)
                .ok_or("a GeometryCollection without `geometries`")?
            {
                collect(geometry, features)?;
            }
            Ok(())
        }
        "" => Err("not GeoJSON: no `type`".into()),
        _ => {
            features.push(InputFeature {
                id: None,
                geometry: Some(geometry_of(value)?),
                properties: Vec::new(),
                times: Vec::new(),
            });
            Ok(())
        }
    }
}

fn feature_of(value: &Value) -> Result<InputFeature, String> {
    if value.get("type").and_then(Value::as_str) != Some("Feature") {
        return Err("not a Feature".into());
    }
    let geometry = match value.get("geometry") {
        None | Some(Value::Null) => None,
        Some(geometry) => Some(geometry_of(geometry)?),
    };
    let properties: Vec<(String, Value)> = match value.get("properties") {
        Some(Value::Object(map)) => ordered(map),
        _ => Vec::new(),
    };
    let times = vertex_times(value);
    Ok(InputFeature {
        id: value.get("id").filter(|id| !id.is_null()).cloned(),
        geometry,
        properties,
        times,
    })
}

/// A JSON object's members, in the order `serde_json::Map` iterates them
/// (by name, unless some dependency turns on `preserve_order`).
fn ordered(map: &Map<String, Value>) -> Vec<(String, Value)> {
    map.iter()
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect()
}

/// Per-vertex times of a line: `properties.coordTimes` (as togeojson
/// writes) or `properties.coordinateProperties.times`, ISO 8601 or epoch.
fn vertex_times(feature: &Value) -> Vec<Option<i64>> {
    let list = feature
        .pointer("/properties/coordTimes")
        .or_else(|| feature.pointer("/properties/coordinateProperties/times"))
        .and_then(Value::as_array);
    let Some(list) = list else {
        return Vec::new();
    };
    // A MultiLineString's times are one list per line.
    let flat: Vec<&Value> = if list.iter().all(Value::is_array) {
        list.iter().filter_map(Value::as_array).flatten().collect()
    } else {
        list.iter().collect()
    };
    flat.into_iter().map(parse_time_value).collect()
}

/// A time as text (ISO 8601) or a number (epoch seconds or milliseconds).
pub(crate) fn parse_time_value(value: &Value) -> Option<i64> {
    match value {
        Value::String(text) => parse_time_ms(text),
        Value::Number(number) => number.as_f64().and_then(|n| parse_time_ms(&n.to_string())),
        _ => None,
    }
}

fn position(value: &Value) -> Result<GeoPoint, String> {
    let array = value.as_array().ok_or("a position is not an array")?;
    match array.as_slice() {
        [lng, lat, ..] => {
            let lng = lng.as_f64().ok_or("a longitude is not a number")?;
            let lat = lat.as_f64().ok_or("a latitude is not a number")?;
            Ok(GeoPoint::new(lat, lng))
        }
        _ => Err("a position needs a longitude and a latitude".into()),
    }
}

fn positions(value: &Value) -> Result<Vec<GeoPoint>, String> {
    value
        .as_array()
        .ok_or("coordinates are not an array")?
        .iter()
        .map(position)
        .collect()
}

fn rings(value: &Value) -> Result<Vec<Vec<GeoPoint>>, String> {
    value
        .as_array()
        .ok_or("coordinates are not an array")?
        .iter()
        .map(positions)
        .collect()
}

fn geometry_of(value: &Value) -> Result<InputGeometry, String> {
    let kind = value
        .get("type")
        .and_then(Value::as_str)
        .ok_or("a geometry without `type`")?;
    let coordinates = || {
        value
            .get("coordinates")
            .ok_or("a geometry without `coordinates`")
    };
    Ok(match kind {
        "Point" => InputGeometry::Point(position(coordinates()?)?),
        "MultiPoint" => InputGeometry::MultiPoint(positions(coordinates()?)?),
        "LineString" => InputGeometry::LineString(positions(coordinates()?)?),
        "MultiLineString" => InputGeometry::MultiLineString(rings(coordinates()?)?),
        "Polygon" => InputGeometry::Polygon(rings(coordinates()?)?),
        "MultiPolygon" => InputGeometry::MultiPolygon(
            coordinates()?
                .as_array()
                .ok_or("coordinates are not an array")?
                .iter()
                .map(rings)
                .collect::<Result<_, _>>()?,
        ),
        other => return Err(format!("unsupported geometry type `{other}`")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_collection_keeps_ids_properties_and_geometry() {
        let features = read(
            r#"{"type":"FeatureCollection","features":[
              {"type":"Feature","id":"h1","geometry":{"type":"Point","coordinates":[19.9,50.1,210]},"properties":{"beds":40}},
              {"type":"Feature","geometry":null,"properties":null},
              {"type":"Feature","geometry":{"type":"MultiPolygon","coordinates":[[[[0,0],[1,0],[1,1],[0,0]],[[0.2,0.2],[0.4,0.2],[0.2,0.4],[0.2,0.2]]]]},"properties":{}}
            ]}"#,
        )
        .unwrap();
        assert_eq!(features.len(), 3);
        assert_eq!(features[0].id, Some(json!("h1")));
        assert_eq!(
            features[0].geometry,
            Some(InputGeometry::Point(GeoPoint::new(50.1, 19.9)))
        );
        assert_eq!(features[0].property("BEDS"), Some(&json!(40)));
        assert_eq!(features[1].geometry, None);
        let Some(InputGeometry::MultiPolygon(polygons)) = &features[2].geometry else {
            panic!("not a multipolygon");
        };
        assert_eq!(polygons[0].len(), 2);
    }

    #[test]
    fn bare_geometries_collections_and_sequences_read() {
        assert_eq!(
            read(r#"{"type":"LineString","coordinates":[[0,1],[2,3]]}"#).unwrap()[0].geometry,
            Some(InputGeometry::LineString(vec![
                GeoPoint::new(1.0, 0.0),
                GeoPoint::new(3.0, 2.0)
            ]))
        );
        let collection = r#"{"type":"GeometryCollection","geometries":[
            {"type":"Point","coordinates":[0,1]},{"type":"Point","coordinates":[2,3]}]}"#;
        assert_eq!(read(collection).unwrap().len(), 2);
        let sequence = "\u{1e}{\"type\":\"Feature\",\"geometry\":{\"type\":\"Point\",\"coordinates\":[0,1]},\"properties\":{}}\n\
                        {\"type\":\"Feature\",\"geometry\":{\"type\":\"Point\",\"coordinates\":[2,3]},\"properties\":{}}\n";
        assert_eq!(read(sequence).unwrap().len(), 2);
        assert!(read("not json").is_err());
        assert!(read(r#"{"type":"Circle","coordinates":[0,0]}"#).is_err());
    }

    #[test]
    fn a_projected_crs_is_refused() {
        let projected = r#"{"type":"FeatureCollection","crs":{"type":"name","properties":{"name":"urn:ogc:def:crs:EPSG::2180"}},"features":[]}"#;
        assert!(read(projected).unwrap_err().contains("EPSG:4326"));
        let wgs84 = r#"{"type":"FeatureCollection","crs":{"type":"name","properties":{"name":"urn:ogc:def:crs:OGC:1.3:CRS84"}},"features":[]}"#;
        assert!(read(wgs84).unwrap().is_empty());
    }

    #[test]
    fn line_times_come_from_coord_times() {
        let features = read(
            r#"{"type":"Feature","geometry":{"type":"LineString","coordinates":[[0,0],[0,1]]},
                "properties":{"coordTimes":["2024-05-01T10:00:00Z", 1714557605000]}}"#,
        )
        .unwrap();
        assert_eq!(
            features[0].times,
            vec![Some(1_714_557_600_000), Some(1_714_557_605_000)]
        );
    }
}
