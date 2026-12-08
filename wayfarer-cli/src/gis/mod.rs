//! GIS files in and out of the query commands, with no GDAL: point layers,
//! closure layers and GPS tracks in (GeoJSON, CSV, GPX), result layers out
//! (GeoJSON, CSV). `ogr2ogr` converts anything else (GeoPackage,
//! Shapefile, GeoParquet) to and from these.
//!
//! Every reader takes WGS 84 longitude and latitude (EPSG:4326, as RFC 7946
//! requires) and refuses coordinates outside it with a hint to reproject.

pub(crate) mod closures;
pub(crate) mod csv;
pub(crate) mod geojson;
pub(crate) mod gpx;
pub(crate) mod layer;
pub(crate) mod paths;
pub(crate) mod points;
pub(crate) mod results;
pub(crate) mod time;
pub(crate) mod track;
pub(crate) mod wkt;

use std::path::Path;

use clap::Args;
use serde_json::Value;
use wayfarer::GeoPoint;

use crate::Failure;
use crate::query::read_text;

/// A geometry read from a file, in degrees.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum InputGeometry {
    Point(GeoPoint),
    MultiPoint(Vec<GeoPoint>),
    LineString(Vec<GeoPoint>),
    MultiLineString(Vec<Vec<GeoPoint>>),
    /// The exterior ring, then any holes.
    Polygon(Vec<Vec<GeoPoint>>),
    MultiPolygon(Vec<Vec<Vec<GeoPoint>>>),
}

impl InputGeometry {
    fn points(&self) -> Box<dyn Iterator<Item = GeoPoint> + '_> {
        match self {
            Self::Point(point) => Box::new(std::iter::once(*point)),
            Self::MultiPoint(points) | Self::LineString(points) => Box::new(points.iter().copied()),
            Self::MultiLineString(lines) | Self::Polygon(lines) => {
                Box::new(lines.iter().flatten().copied())
            }
            Self::MultiPolygon(polygons) => Box::new(polygons.iter().flatten().flatten().copied()),
        }
    }

    /// The GeoJSON type name, for messages.
    pub(crate) fn kind(&self) -> &'static str {
        match self {
            Self::Point(_) => "Point",
            Self::MultiPoint(_) => "MultiPoint",
            Self::LineString(_) => "LineString",
            Self::MultiLineString(_) => "MultiLineString",
            Self::Polygon(_) => "Polygon",
            Self::MultiPolygon(_) => "MultiPolygon",
        }
    }
}

/// One feature of an input layer: its id (as the file gives it, if it
/// does), its geometry (none for a feature without one) and its other
/// properties, in file order.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct InputFeature {
    pub(crate) id: Option<Value>,
    pub(crate) geometry: Option<InputGeometry>,
    pub(crate) properties: Vec<(String, Value)>,
    /// Per-vertex times (UTC ms) where the file carries them: a GPX track's
    /// `<time>`s, or a GeoJSON line's `coordTimes` / `times`.
    pub(crate) times: Vec<Option<i64>>,
}

impl InputFeature {
    pub(crate) fn property(&self, name: &str) -> Option<&Value> {
        self.properties
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value)
    }
}

/// Which file format an input is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InputFormat {
    GeoJson,
    Csv,
    Gpx,
}

impl InputFormat {
    /// By the file's extension, or for stdin and unknown extensions by its
    /// first character (`{` GeoJSON, `<` GPX, anything else CSV).
    fn detect(path: &Path, text: &str) -> Self {
        let extension = path
            .extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase);
        match extension.as_deref() {
            Some("geojson" | "json") => Self::GeoJson,
            Some("csv" | "tsv" | "txt") => Self::Csv,
            Some("gpx") => Self::Gpx,
            _ => match text
                .trim_start_matches('\u{feff}')
                .trim_start()
                .chars()
                .next()
            {
                Some('{' | '[') => Self::GeoJson,
                Some('<') => Self::Gpx,
                _ => Self::Csv,
            },
        }
    }
}

/// The column and field names a layer's ids, coordinates and times are read
/// from, where the defaults don't find them.
#[derive(Debug, Clone, Default, Args)]
pub(crate) struct ColumnArgs {
    /// The property (GeoJSON) or column (CSV) that names each point. Without
    /// it: a GeoJSON feature's `id`, else an `id` property or column, else
    /// the feature's index from 0.
    #[arg(long, value_name = "NAME")]
    pub(crate) id_field: Option<String>,
    /// The CSV column with latitudes (default: lat, latitude or y).
    #[arg(long, value_name = "NAME")]
    pub(crate) lat_column: Option<String>,
    /// The CSV column with longitudes (default: lng, lon, long, longitude or
    /// x).
    #[arg(long, value_name = "NAME")]
    pub(crate) lng_column: Option<String>,
}

/// Reads a layer's features from a file (`-` for stdin).
pub(crate) fn read_features(
    path: &Path,
    columns: &ColumnArgs,
    time_column: Option<&str>,
) -> Result<Vec<InputFeature>, Failure> {
    let text = read_text(path)?;
    let at = |message: String| Failure::new(format!("{}: {message}", path.display()));
    let features = match InputFormat::detect(path, &text) {
        InputFormat::GeoJson => geojson::read(&text).map_err(at)?,
        InputFormat::Csv => csv::read_features(&text, columns, time_column).map_err(at)?,
        InputFormat::Gpx => gpx::read(&text).map_err(at)?,
    };
    for (index, feature) in features.iter().enumerate() {
        if let Some(geometry) = &feature.geometry {
            check_wgs84(geometry).map_err(|message| at(format!("feature {index}: {message}")))?;
        }
    }
    Ok(features)
}

/// Fails on coordinates outside longitude -180..180 and latitude -90..90,
/// which mean a projected layer (or swapped columns).
fn check_wgs84(geometry: &InputGeometry) -> Result<(), String> {
    for point in geometry.points() {
        if !point.lat.is_finite()
            || !point.lng.is_finite()
            || point.lat.abs() > 90.0
            || point.lng.abs() > 180.0
        {
            return Err(format!(
                "coordinate ({}, {}) is not WGS 84 longitude and latitude; reproject the \
                 layer to EPSG:4326 (ogr2ogr -t_srs EPSG:4326 out.geojson in.gpkg)",
                point.lng, point.lat
            ));
        }
    }
    Ok(())
}

/// A CSV cell or GPX text as a JSON value: a number when it is one written
/// plainly (no leading zeros, so codes like `007` stay text), else text.
pub(crate) fn text_value(text: &str) -> Value {
    let trimmed = text.trim();
    let digits = trimmed.strip_prefix('-').unwrap_or(trimmed);
    let plain = !digits.is_empty()
        && digits.chars().all(|c| c.is_ascii_digit() || c == '.')
        && digits.chars().filter(|c| *c == '.').count() <= 1
        && !digits.starts_with('.')
        && !digits.ends_with('.')
        && !(digits.len() > 1 && digits.starts_with('0') && !digits.starts_with("0."));
    if plain {
        if let Ok(integer) = trimmed.parse::<i64>() {
            return Value::from(integer);
        }
        if let Ok(number) = trimmed.parse::<f64>()
            && let Some(number) = serde_json::Number::from_f64(number)
        {
            return Value::Number(number);
        }
    }
    Value::String(text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn formats_come_from_the_extension_then_the_content() {
        let detect = |path: &str, text: &str| InputFormat::detect(Path::new(path), text);
        assert_eq!(detect("a.geojson", ""), InputFormat::GeoJson);
        assert_eq!(detect("a.JSON", ""), InputFormat::GeoJson);
        assert_eq!(detect("a.csv", "{"), InputFormat::Csv);
        assert_eq!(detect("a.gpx", ""), InputFormat::Gpx);
        assert_eq!(detect("-", "\u{feff} {\"type\":1}"), InputFormat::GeoJson);
        assert_eq!(detect("-", "<?xml"), InputFormat::Gpx);
        assert_eq!(detect("-", "id,lat,lng"), InputFormat::Csv);
    }

    #[test]
    fn plain_numbers_become_numbers_and_codes_stay_text() {
        assert_eq!(text_value("12"), json!(12));
        assert_eq!(text_value("-3.5"), json!(-3.5));
        assert_eq!(text_value("0.25"), json!(0.25));
        assert_eq!(text_value("0"), json!(0));
        assert_eq!(text_value("007"), json!("007"));
        assert_eq!(text_value("1e5"), json!("1e5"));
        assert_eq!(text_value("A-1"), json!("A-1"));
        assert_eq!(text_value(""), json!(""));
        assert_eq!(text_value("1."), json!("1."));
    }

    #[test]
    fn projected_coordinates_are_refused() {
        assert!(check_wgs84(&InputGeometry::Point(GeoPoint::new(50.0, 19.9))).is_ok());
        let error =
            check_wgs84(&InputGeometry::Point(GeoPoint::new(5_550_000.0, 420_000.0))).unwrap_err();
        assert!(error.contains("EPSG:4326"), "{error}");
    }
}
