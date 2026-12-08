//! A result as a GIS layer: features with a geometry and ordered
//! properties, written as GeoJSON (RFC 7946) or CSV, to stdout or a file.
//!
//! Property names are camelCase, as in the route and SAR GeoJSON. A CSV
//! carries the properties as columns (the union of every feature's, in first
//! seen order) and, for point features, `lat` and `lng` columns; line and
//! polygon geometry stays out of a CSV.

use std::cell::RefCell;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use clap::{Args, ValueEnum};
use serde::Serialize;
use serde::ser::SerializeMap;
use serde_json::{Value, json};
use wayfarer::GeoPoint;
use wayfarer::wire::{self, Warning};

use crate::Failure;

/// A feature's geometry, in `[lng, lat]` positions when written.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Geometry {
    Point(GeoPoint),
    LineString(Vec<GeoPoint>),
    /// A GeoJSON geometry the engine built (an isochrone's `MultiPolygon`).
    Raw(Value),
    /// A feature with no geometry (a matrix cell between points that did
    /// not snap, say): `null` in GeoJSON.
    None,
}

fn position(point: GeoPoint) -> Value {
    json!([point.lng, point.lat])
}

fn positions(points: &[GeoPoint]) -> Value {
    Value::Array(points.iter().copied().map(position).collect())
}

impl Geometry {
    fn to_json(&self) -> Value {
        match self {
            Self::Point(point) => json!({ "type": "Point", "coordinates": position(*point) }),
            Self::LineString(points) => {
                json!({ "type": "LineString", "coordinates": positions(points) })
            }
            Self::Raw(value) => value.clone(),
            Self::None => Value::Null,
        }
    }
}

/// One feature: its geometry and its properties in the order they are
/// written.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Feature {
    pub(crate) geometry: Geometry,
    pub(crate) properties: Vec<(String, Value)>,
}

impl Feature {
    pub(crate) fn new(geometry: Geometry) -> Self {
        Self {
            geometry,
            properties: Vec::new(),
        }
    }

    /// Adds a property (`null` for `None`).
    pub(crate) fn with(mut self, name: &str, value: impl Into<Value>) -> Self {
        self.set(name, value);
        self
    }

    /// Sets a property, replacing one of the same name.
    pub(crate) fn set(&mut self, name: &str, value: impl Into<Value>) {
        let value = value.into();
        match self.properties.iter_mut().find(|(key, _)| key == name) {
            Some((_, existing)) => *existing = value,
            None => self.properties.push((name.to_string(), value)),
        }
    }

    /// Adds the input feature's own properties after the ones already set;
    /// a name already set keeps its value.
    pub(crate) fn with_input_properties(mut self, properties: &[(String, Value)]) -> Self {
        for (name, value) in properties {
            if !self.properties.iter().any(|(key, _)| key == name) {
                self.properties.push((name.clone(), value.clone()));
            }
        }
        self
    }
}

/// Properties as a JSON object in their own order (`serde_json::Map` would
/// sort them).
struct OrderedProperties<'a>(&'a [(String, Value)]);

impl Serialize for OrderedProperties<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (name, value) in self.0 {
            map.serialize_entry(name, value)?;
        }
        map.end()
    }
}

struct FeatureJson<'a>(&'a Feature);

impl Serialize for FeatureJson<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(3))?;
        map.serialize_entry("type", "Feature")?;
        map.serialize_entry("geometry", &self.0.geometry.to_json())?;
        map.serialize_entry("properties", &OrderedProperties(&self.0.properties))?;
        map.end()
    }
}

/// A list of features, written as one GeoJSON `FeatureCollection` or one
/// CSV table.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Layer {
    pub(crate) features: Vec<Feature>,
}

impl Layer {
    pub(crate) fn push(&mut self, feature: Feature) {
        self.features.push(feature);
    }

    /// The layer as a GeoJSON `FeatureCollection`, one feature per line.
    pub(crate) fn write_geojson(&self, out: &mut impl Write) -> std::io::Result<()> {
        out.write_all(b"{\"type\":\"FeatureCollection\",\"features\":[")?;
        for (index, feature) in self.features.iter().enumerate() {
            out.write_all(if index == 0 { b"\n" } else { b",\n" })?;
            serde_json::to_writer(&mut *out, &FeatureJson(feature))?;
        }
        out.write_all(b"\n]}\n")
    }

    /// The CSV columns: `lat` and `lng` first when any feature is a point,
    /// then every property name in first seen order.
    fn columns(&self) -> (bool, Vec<&str>) {
        let points = self
            .features
            .iter()
            .any(|feature| matches!(feature.geometry, Geometry::Point(_)));
        let mut names: Vec<&str> = Vec::new();
        for feature in &self.features {
            for (name, _) in &feature.properties {
                if !names.contains(&name.as_str()) {
                    names.push(name);
                }
            }
        }
        if points {
            names.retain(|name| *name != "lat" && *name != "lng");
        }
        (points, names)
    }

    /// The layer as CSV (RFC 4180, comma-separated, `\n` line ends): a
    /// header, then one row per feature. Missing and `null` values are empty
    /// cells; arrays and objects are written as JSON text.
    pub(crate) fn write_csv(&self, out: &mut impl Write) -> std::io::Result<()> {
        let (points, names) = self.columns();
        let mut header: Vec<String> = Vec::new();
        if points {
            header.push("lat".into());
            header.push("lng".into());
        }
        header.extend(names.iter().map(|name| name.to_string()));
        write_csv_row(out, &header)?;
        for feature in &self.features {
            let mut row = Vec::with_capacity(header.len());
            if points {
                match feature.geometry {
                    Geometry::Point(point) => {
                        row.push(number_text(point.lat));
                        row.push(number_text(point.lng));
                    }
                    _ => {
                        row.push(String::new());
                        row.push(String::new());
                    }
                }
            }
            for name in &names {
                let value = feature
                    .properties
                    .iter()
                    .find(|(key, _)| key == name)
                    .map(|(_, value)| value);
                row.push(value.map_or_else(String::new, csv_text));
            }
            write_csv_row(out, &row)?;
        }
        Ok(())
    }
}

fn number_text(value: f64) -> String {
    serde_json::Number::from_f64(value).map_or_else(String::new, |number| number.to_string())
}

fn csv_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => number.to_string(),
        other => other.to_string(),
    }
}

fn write_csv_row(out: &mut impl Write, cells: &[String]) -> std::io::Result<()> {
    for (index, cell) in cells.iter().enumerate() {
        if index > 0 {
            out.write_all(b",")?;
        }
        if cell.contains([',', '"', '\n', '\r']) {
            out.write_all(b"\"")?;
            out.write_all(cell.replace('"', "\"\"").as_bytes())?;
            out.write_all(b"\"")?;
        } else {
            out.write_all(cell.as_bytes())?;
        }
    }
    out.write_all(b"\n")
}

/// What a query writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum OutputFormat {
    /// The result JSON, as the C ABI returns it.
    Json,
    /// A GeoJSON FeatureCollection, for GIS tools.
    Geojson,
    /// A CSV table (one row per feature; points get `lat` and `lng`).
    Csv,
}

/// Where and how a query writes its result.
#[derive(Debug, Clone, Default, Args)]
pub(crate) struct OutputArgs {
    /// The output format: json (the result JSON), geojson or csv. Without
    /// it, taken from `--output`'s extension (.geojson, .csv; anything else
    /// is json).
    #[arg(long, value_enum, value_name = "FORMAT")]
    format: Option<OutputFormat>,
    /// Shorthand for `--format geojson`.
    #[arg(long, conflicts_with = "format")]
    geojson: bool,
    /// Write the result to this file instead of stdout.
    #[arg(short, long, value_name = "FILE")]
    output: Option<PathBuf>,
    /// The warnings the request drew, for the result JSON.
    #[arg(skip)]
    warnings: RefCell<Vec<Warning>>,
}

impl OutputArgs {
    /// The format the flags ask for.
    pub(crate) fn format(&self) -> OutputFormat {
        if self.geojson {
            return OutputFormat::Geojson;
        }
        if let Some(format) = self.format {
            return format;
        }
        let extension = self
            .output
            .as_deref()
            .and_then(Path::extension)
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase);
        match extension.as_deref() {
            Some("geojson" | "geojsonl" | "geojsons") => OutputFormat::Geojson,
            Some("csv") => OutputFormat::Csv,
            _ => OutputFormat::Json,
        }
    }

    /// Whether the result goes out as a layer (GeoJSON or CSV).
    pub(crate) fn wants_layer(&self) -> bool {
        self.format() != OutputFormat::Json
    }

    fn open(&self) -> Result<Box<dyn Write>, Failure> {
        Ok(match &self.output {
            Some(path) if path != Path::new("-") => {
                Box::new(BufWriter::new(File::create(path).map_err(|error| {
                    Failure::new(format!("{}: {error}", path.display()))
                })?))
            }
            _ => Box::new(BufWriter::new(std::io::stdout().lock())),
        })
    }

    fn finish(&self, result: std::io::Result<()>) -> Result<(), Failure> {
        // A reader that stops early (`| head`) is not an error.
        if self.output.is_none()
            && let Err(error) = &result
            && error.kind() == std::io::ErrorKind::BrokenPipe
        {
            return Ok(());
        }
        result.map_err(|error| {
            let target = self
                .output
                .as_ref()
                .map_or_else(|| "stdout".to_string(), |path| path.display().to_string());
            Failure::new(format!("{target}: {error}"))
        })
    }

    /// Adds warnings a request drew, for [`OutputArgs::write_result`].
    pub(crate) fn add_warnings(&self, warnings: Vec<Warning>) {
        self.warnings.borrow_mut().extend(warnings);
    }

    /// Writes a result as pretty JSON, with `apiVersion` and the request's
    /// warnings in front, as the C library returns it ([`wire::stamped`]).
    pub(crate) fn write_result(&self, result: &impl Serialize) -> Result<(), Failure> {
        self.write_json(&wire::stamped(result, &self.warnings.borrow()))
    }

    /// Writes `value` as pretty JSON.
    pub(crate) fn write_json(&self, value: &impl Serialize) -> Result<(), Failure> {
        let mut out = self.open()?;
        let result = serde_json::to_writer_pretty(&mut out, value)
            .map_err(std::io::Error::from)
            .and_then(|()| out.write_all(b"\n"))
            .and_then(|()| out.flush());
        self.finish(result)
    }

    /// Writes `layer` as GeoJSON or CSV, whichever the flags ask for (JSON
    /// is not a layer format: the caller writes the result JSON instead).
    pub(crate) fn write_layer(&self, layer: &Layer) -> Result<(), Failure> {
        let mut out = self.open()?;
        let result = match self.format() {
            OutputFormat::Csv => layer.write_csv(&mut out),
            OutputFormat::Geojson | OutputFormat::Json => layer.write_geojson(&mut out),
        }
        .and_then(|()| out.flush());
        self.finish(result)
    }

    /// Writes the result JSON (stamped), or the layer `to_layer` builds from it.
    pub(crate) fn write<T: Serialize>(
        &self,
        result: &T,
        to_layer: impl FnOnce(&T) -> Result<Layer, Failure>,
    ) -> Result<(), Failure> {
        if self.wants_layer() {
            self.write_layer(&to_layer(result)?)
        } else {
            self.write_result(result)
        }
    }
}

/// A point as `GeoPoint` from `[lng, lat]`, for tests.
#[cfg(test)]
pub(crate) fn lng_lat(lng: f64, lat: f64) -> GeoPoint {
    GeoPoint::new(lat, lng)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Layer {
        let mut layer = Layer::default();
        layer.push(
            Feature::new(Geometry::Point(lng_lat(19.9, 50.1)))
                .with("id", "a,1")
                .with("durationS", 12.5)
                .with("note", Value::Null),
        );
        layer.push(
            Feature::new(Geometry::LineString(vec![
                lng_lat(19.9, 50.1),
                lng_lat(19.8, 50.0),
            ]))
            .with("id", 2)
            .with("extra", json!(["x", "y"])),
        );
        layer
    }

    #[test]
    fn geojson_keeps_property_order_and_lng_lat() {
        let mut bytes = Vec::new();
        sample().write_geojson(&mut bytes).unwrap();
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.contains(r#""properties":{"id":"a,1","durationS":12.5,"note":null}"#));
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["type"], "FeatureCollection");
        assert_eq!(
            value["features"][0]["geometry"]["coordinates"],
            json!([19.9, 50.1])
        );
        assert_eq!(value["features"][1]["geometry"]["type"], "LineString");
        let mut empty = Vec::new();
        Layer::default().write_geojson(&mut empty).unwrap();
        let value: Value = serde_json::from_slice(&empty).unwrap();
        assert_eq!(value["features"], json!([]));
    }

    #[test]
    fn csv_has_the_union_of_columns_and_points_get_coordinates() {
        let mut bytes = Vec::new();
        sample().write_csv(&mut bytes).unwrap();
        assert_eq!(
            String::from_utf8(bytes).unwrap(),
            "lat,lng,id,durationS,note,extra\n\
             50.1,19.9,\"a,1\",12.5,,\n\
             ,,2,,,\"[\"\"x\"\",\"\"y\"\"]\"\n"
        );
    }

    #[test]
    fn set_replaces_and_input_properties_do_not_override() {
        let feature = Feature::new(Geometry::None)
            .with("id", 1)
            .with("cost", 2)
            .with_input_properties(&[("cost".into(), json!(9)), ("name".into(), json!("x"))]);
        assert_eq!(
            feature.properties,
            vec![
                ("id".to_string(), json!(1)),
                ("cost".to_string(), json!(2)),
                ("name".to_string(), json!("x")),
            ]
        );
    }

    #[test]
    fn the_format_follows_the_flag_then_the_extension() {
        let args = |format, geojson, output: Option<&str>| OutputArgs {
            format,
            geojson,
            output: output.map(PathBuf::from),
            warnings: Default::default(),
        };
        assert_eq!(args(None, false, None).format(), OutputFormat::Json);
        assert_eq!(args(None, true, None).format(), OutputFormat::Geojson);
        assert_eq!(
            args(None, false, Some("out.GeoJSON")).format(),
            OutputFormat::Geojson
        );
        assert_eq!(args(None, false, Some("m.csv")).format(), OutputFormat::Csv);
        assert_eq!(
            args(None, false, Some("r.json")).format(),
            OutputFormat::Json
        );
        assert_eq!(
            args(Some(OutputFormat::Csv), false, Some("x.geojson")).format(),
            OutputFormat::Csv
        );
    }
}
