//! Streaming writers of the network layers: GeoJSON (RFC 7946) feature
//! collections, GeoJSON text sequences (RFC 8142, a record separator before
//! each feature) or newline-delimited GeoJSON, and CSV (RFC 4180) with the
//! geometry as WKT in a `WKT` column, which GDAL and QGIS read as the
//! geometry. Features are written one at a time into a reused buffer; no
//! document tree is built. Properties are flat (one column per profile and
//! value), so every format carries the same fields and GIS tools can style
//! by any of them.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde::{Deserialize, Serialize};

use super::diagnostics::{
    NetworkConnectivity, NetworkReachability, NetworkRestriction, NetworkRestrictionKind,
    profile_name,
};
use super::{NetworkEdge, NetworkExportRequest, NetworkLayer};
use crate::search::RoutingEngine;
use crate::types::{GeoPoint, MobilityProfile, RouteError};

/// The connectivity and restrictions an export's layers need.
type Diagnostics = (
    Option<Vec<NetworkConnectivity>>,
    Option<Vec<NetworkRestriction>>,
);

/// Features between cancellation checks.
const CHECK_EVERY: u64 = 4096;

/// How exported features are encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum NetworkExportFormat {
    /// One GeoJSON FeatureCollection (`.geojson`, `.json`).
    #[default]
    Geojson,
    /// GeoJSON text sequence, RFC 8142: each feature after an ASCII record
    /// separator (0x1E) and before a line feed (`.geojsons`, GDAL's
    /// convention).
    Geojsonseq,
    /// Newline-delimited GeoJSON: one feature per line (`.geojsonl`,
    /// `.ndjson`, `.jsonl`).
    Geojsonl,
    /// CSV with a header, the geometry as WKT in the first column (`WKT`).
    Csv,
}

impl NetworkExportFormat {
    /// The format a file name's extension names, if any.
    pub fn from_path(path: &Path) -> Option<Self> {
        let extension = path.extension()?.to_str()?.to_ascii_lowercase();
        match extension.as_str() {
            "geojson" | "json" => Some(Self::Geojson),
            "geojsons" | "geojsonseq" => Some(Self::Geojsonseq),
            "geojsonl" | "ndjson" | "jsonl" => Some(Self::Geojsonl),
            "csv" => Some(Self::Csv),
            _ => None,
        }
    }

    /// The format's usual extension.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Geojson => "geojson",
            Self::Geojsonseq => "geojsons",
            Self::Geojsonl => "geojsonl",
            Self::Csv => "csv",
        }
    }
}

/// Why a network export failed.
#[derive(Debug, thiserror::Error)]
pub enum NetworkExportError {
    /// The request was invalid or cancelled.
    #[error(transparent)]
    Request(#[from] RouteError),
    /// Writing failed.
    #[error("{context}: {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },
}

impl NetworkExportError {
    fn io(context: impl Into<String>) -> impl FnOnce(std::io::Error) -> Self {
        let context = context.into();
        move |source| Self::Io { context, source }
    }
}

/// One layer written.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct NetworkLayerSummary {
    pub layer: NetworkLayer,
    /// The file it was written to (exports to a path).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub feature_count: u64,
}

/// What an export wrote.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct NetworkExportSummary {
    pub format: NetworkExportFormat,
    pub profiles: Vec<MobilityProfile>,
    pub layers: Vec<NetworkLayerSummary>,
    /// Per profile, its connectivity's counts (with the `components` or
    /// `unreachable` layer).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub connectivity: Vec<NetworkConnectivitySummary>,
    pub elapsed_ms: f64,
}

/// A profile's connectivity in numbers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct NetworkConnectivitySummary {
    pub profile: MobilityProfile,
    pub usable_edge_count: usize,
    pub component_count: usize,
    pub main_component_node_count: usize,
    pub main_component_edge_count: usize,
    /// Usable edges outside the largest component (in the box).
    pub unreachable_edge_count: usize,
}

impl From<&NetworkConnectivity> for NetworkConnectivitySummary {
    fn from(connectivity: &NetworkConnectivity) -> Self {
        Self {
            profile: connectivity.profile,
            usable_edge_count: connectivity.usable_edge_count,
            component_count: connectivity.component_count,
            main_component_node_count: connectivity
                .main_component
                .as_ref()
                .map_or(0, |main| main.node_count),
            main_component_edge_count: connectivity
                .main_component
                .as_ref()
                .map_or(0, |main| main.edge_count),
            unreachable_edge_count: connectivity.unreachable.len(),
        }
    }
}

/// A property value.
#[derive(Clone, Copy)]
enum Value<'a> {
    Null,
    Bool(bool),
    Int(i64),
    /// A number with at most this many decimals.
    Num(f64, u32),
    Str(&'a str),
}

impl<'a> Value<'a> {
    fn opt_int(value: Option<impl Into<i64>>) -> Self {
        value.map_or(Self::Null, |value| Self::Int(value.into()))
    }

    fn opt_num(value: Option<f64>, decimals: u32) -> Self {
        value.map_or(Self::Null, |value| Self::Num(value, decimals))
    }

    fn opt_str(value: Option<&'a str>) -> Self {
        value.map_or(Self::Null, Self::Str)
    }

    fn id(value: u64) -> Self {
        Self::Int(i64::try_from(value).unwrap_or(i64::MAX))
    }
}

/// A feature's geometry.
enum Geometry<'a> {
    Line(&'a [GeoPoint]),
    MultiLine(&'a [Vec<GeoPoint>]),
}

/// Writes `value` with at most `decimals` decimals, trailing zeros dropped.
fn push_number(out: &mut Vec<u8>, value: f64, decimals: u32) {
    if !value.is_finite() {
        out.extend_from_slice(b"null");
        return;
    }
    let scale = 10i64.pow(decimals);
    let scaled = value * scale as f64;
    if scaled.abs() >= 9.0e15 {
        let _ = write!(out, "{value}");
        return;
    }
    let scaled = scaled.round() as i64;
    if scaled < 0 {
        out.push(b'-');
    }
    let magnitude = scaled.unsigned_abs();
    push_uint(out, magnitude / scale as u64);
    let mut fraction = magnitude % scale as u64;
    if fraction != 0 {
        let mut digits = decimals;
        while fraction.is_multiple_of(10) {
            fraction /= 10;
            digits -= 1;
        }
        out.push(b'.');
        let mut buffer = [b'0'; 20];
        let mut at = digits as usize;
        while fraction > 0 {
            at -= 1;
            buffer[at] = b'0' + (fraction % 10) as u8;
            fraction /= 10;
        }
        out.extend_from_slice(&buffer[..digits as usize]);
    }
}

fn push_uint(out: &mut Vec<u8>, mut value: u64) {
    let mut buffer = [0u8; 20];
    let mut at = buffer.len();
    loop {
        at -= 1;
        buffer[at] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    out.extend_from_slice(&buffer[at..]);
}

fn push_int(out: &mut Vec<u8>, value: i64) {
    if value < 0 {
        out.push(b'-');
    }
    push_uint(out, value.unsigned_abs());
}

fn push_json_string(out: &mut Vec<u8>, text: &str) {
    out.push(b'"');
    let bytes = text.as_bytes();
    let mut start = 0;
    for (at, byte) in bytes.iter().enumerate() {
        let escape: &[u8] = match byte {
            b'"' => b"\\\"",
            b'\\' => b"\\\\",
            b'\n' => b"\\n",
            b'\r' => b"\\r",
            b'\t' => b"\\t",
            0..=0x1f => b"",
            _ => continue,
        };
        out.extend_from_slice(&bytes[start..at]);
        if escape.is_empty() {
            let _ = write!(out, "\\u{:04x}", byte);
        } else {
            out.extend_from_slice(escape);
        }
        start = at + 1;
    }
    out.extend_from_slice(&bytes[start..]);
    out.push(b'"');
}

fn push_csv_field(out: &mut Vec<u8>, text: &str) {
    if text.contains([',', '"', '\n', '\r']) {
        out.push(b'"');
        for part in text.split_inclusive('"') {
            out.extend_from_slice(part.as_bytes());
            if part.ends_with('"') {
                out.push(b'"');
            }
        }
        out.push(b'"');
    } else {
        out.extend_from_slice(text.as_bytes());
    }
}

/// Coordinates keep 7 decimals: the package's E7 positions exactly.
const COORDINATE_DECIMALS: u32 = 7;

/// A line of at least two positions (a degenerate one repeats its point).
fn line_points(points: &[GeoPoint]) -> impl Iterator<Item = &GeoPoint> {
    let repeat = usize::from(points.len() == 1);
    points.iter().chain(points.iter().take(repeat))
}

fn push_json_line(out: &mut Vec<u8>, points: &[GeoPoint]) {
    out.push(b'[');
    for (at, point) in line_points(points).enumerate() {
        if at > 0 {
            out.push(b',');
        }
        out.push(b'[');
        push_number(out, point.lng, COORDINATE_DECIMALS);
        out.push(b',');
        push_number(out, point.lat, COORDINATE_DECIMALS);
        out.push(b']');
    }
    out.push(b']');
}

fn push_wkt_line(out: &mut Vec<u8>, points: &[GeoPoint]) {
    out.push(b'(');
    for (at, point) in line_points(points).enumerate() {
        if at > 0 {
            out.extend_from_slice(b", ");
        }
        push_number(out, point.lng, COORDINATE_DECIMALS);
        out.push(b' ');
        push_number(out, point.lat, COORDINATE_DECIMALS);
    }
    out.push(b')');
}

/// Writes features of any layer into one output, a feature at a time.
struct FeatureWriter<'w> {
    out: &'w mut dyn Write,
    format: NetworkExportFormat,
    /// Whether every feature carries a `networkLayer` property (several layers in
    /// one GeoJSON output).
    tag_layer: bool,
    /// The column names of the layer being written.
    columns: Vec<String>,
    /// Features written in the output so far (for the separators).
    written: u64,
    buffer: Vec<u8>,
    context: String,
}

impl<'w> FeatureWriter<'w> {
    fn new(
        out: &'w mut dyn Write,
        format: NetworkExportFormat,
        tag_layer: bool,
        context: String,
    ) -> Self {
        Self {
            out,
            format,
            tag_layer,
            columns: Vec::new(),
            written: 0,
            buffer: Vec::with_capacity(4096),
            context,
        }
    }

    fn flush_buffer(&mut self) -> Result<(), NetworkExportError> {
        self.out
            .write_all(&self.buffer)
            .map_err(NetworkExportError::io(self.context.clone()))?;
        self.buffer.clear();
        Ok(())
    }

    /// Starts the output; `name` is the collection's name (GeoJSON).
    fn begin(&mut self, name: &str) -> Result<(), NetworkExportError> {
        if self.format == NetworkExportFormat::Geojson {
            self.buffer
                .extend_from_slice(b"{\"type\":\"FeatureCollection\",\"name\":");
            push_json_string(&mut self.buffer, name);
            self.buffer.extend_from_slice(b",\"features\":[\n");
            self.flush_buffer()?;
        }
        Ok(())
    }

    /// Starts a layer with these columns (a CSV output writes its header).
    fn layer(&mut self, columns: Vec<String>) -> Result<(), NetworkExportError> {
        self.columns = columns;
        if self.format == NetworkExportFormat::Csv {
            self.buffer.extend_from_slice(b"WKT");
            for column in &self.columns {
                self.buffer.push(b',');
                push_csv_field(&mut self.buffer, column);
            }
            self.buffer.extend_from_slice(b"\r\n");
            self.flush_buffer()?;
        }
        Ok(())
    }

    fn feature(
        &mut self,
        layer: NetworkLayer,
        geometry: Geometry<'_>,
        values: &[Value<'_>],
    ) -> Result<(), NetworkExportError> {
        debug_assert_eq!(values.len(), self.columns.len());
        let out = &mut self.buffer;
        match self.format {
            NetworkExportFormat::Csv => {
                out.push(b'"');
                match geometry {
                    Geometry::Line(points) => {
                        out.extend_from_slice(b"LINESTRING ");
                        push_wkt_line(out, points);
                    }
                    Geometry::MultiLine(lines) => {
                        out.extend_from_slice(b"MULTILINESTRING (");
                        for (at, line) in lines.iter().enumerate() {
                            if at > 0 {
                                out.extend_from_slice(b", ");
                            }
                            push_wkt_line(out, line);
                        }
                        out.push(b')');
                    }
                }
                out.push(b'"');
                for value in values {
                    out.push(b',');
                    match value {
                        Value::Null => {}
                        Value::Bool(value) => {
                            out.extend_from_slice(if *value { b"true" } else { b"false" })
                        }
                        Value::Int(value) => push_int(out, *value),
                        Value::Num(value, decimals) => {
                            if value.is_finite() {
                                push_number(out, *value, *decimals)
                            }
                        }
                        Value::Str(text) => push_csv_field(out, text),
                    }
                }
                out.extend_from_slice(b"\r\n");
            }
            format => {
                match format {
                    NetworkExportFormat::Geojson if self.written > 0 => {
                        out.extend_from_slice(b",\n")
                    }
                    NetworkExportFormat::Geojsonseq => out.push(0x1e),
                    _ => {}
                }
                out.extend_from_slice(b"{\"type\":\"Feature\",\"geometry\":");
                match geometry {
                    Geometry::Line(points) => {
                        out.extend_from_slice(b"{\"type\":\"LineString\",\"coordinates\":");
                        push_json_line(out, points);
                    }
                    Geometry::MultiLine(lines) => {
                        out.extend_from_slice(b"{\"type\":\"MultiLineString\",\"coordinates\":[");
                        for (at, line) in lines.iter().enumerate() {
                            if at > 0 {
                                out.push(b',');
                            }
                            push_json_line(out, line);
                        }
                        out.push(b']');
                    }
                }
                out.extend_from_slice(b"},\"properties\":{");
                let mut first = true;
                if self.tag_layer {
                    out.extend_from_slice(b"\"networkLayer\":");
                    push_json_string(out, layer.name());
                    first = false;
                }
                for (column, value) in self.columns.iter().zip(values) {
                    if !first {
                        out.push(b',');
                    }
                    first = false;
                    push_json_string(out, column);
                    out.push(b':');
                    match value {
                        Value::Null => out.extend_from_slice(b"null"),
                        Value::Bool(value) => {
                            out.extend_from_slice(if *value { b"true" } else { b"false" })
                        }
                        Value::Int(value) => push_int(out, *value),
                        Value::Num(value, decimals) => push_number(out, *value, *decimals),
                        Value::Str(text) => push_json_string(out, text),
                    }
                }
                out.extend_from_slice(b"}}");
                if format != NetworkExportFormat::Geojson {
                    out.push(b'\n');
                }
            }
        }
        self.written += 1;
        if self.buffer.len() >= 1 << 16 {
            self.flush_buffer()?;
        }
        Ok(())
    }

    fn finish(mut self) -> Result<(), NetworkExportError> {
        if self.format == NetworkExportFormat::Geojson {
            if self.written > 0 {
                self.buffer.push(b'\n');
            }
            self.buffer.extend_from_slice(b"]}\n");
        }
        self.flush_buffer()?;
        self.out
            .flush()
            .map_err(NetworkExportError::io(self.context.clone()))
    }
}

/// A profile's JSON name as a camelCase column prefix (`on_foot` → `onFoot`).
fn column_prefix(profile: MobilityProfile) -> String {
    let mut prefix = String::new();
    let mut upper = false;
    for ch in profile_name(profile).chars() {
        if ch == '_' {
            upper = true;
        } else if upper {
            prefix.extend(ch.to_uppercase());
            upper = false;
        } else {
            prefix.push(ch);
        }
    }
    prefix
}

fn edge_columns(profiles: &[MobilityProfile], elevation: bool) -> Vec<String> {
    let mut columns = [
        "edgeId",
        "opposingEdgeId",
        "sharedEdgeInfoId",
        "osmWayId",
        "fromOsmNodeId",
        "toOsmNodeId",
        "roadClass",
        "highway",
        "name",
        "ref",
        "lengthM",
        "direction",
        "bridge",
        "tunnel",
        "ferry",
        "toll",
        "ford",
        "roundabout",
        "link",
        "destinationOnly",
        "surface",
        "tracktype",
        "smoothness",
        "maxspeedKph",
        "inferredSpeedKph",
        "lanes",
        "layer",
    ]
    .map(str::to_string)
    .to_vec();
    if elevation {
        columns.extend(
            [
                "climbM",
                "descentM",
                "gradePct",
                "maxUpGradePct",
                "maxDownGradePct",
            ]
            .map(str::to_string),
        );
    }
    columns.push("conditional".to_string());
    for profile in profiles {
        let prefix = column_prefix(*profile);
        for suffix in ["Access", "Oneway", "SpeedKph", "DurationS", "Cost"] {
            columns.push(format!("{prefix}{suffix}"));
        }
    }
    columns
}

fn enum_name(value: impl Serialize) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_default()
}

/// Every profile's JSON name, `;`-separated.
fn joined_profiles(profiles: &[MobilityProfile]) -> String {
    profiles
        .iter()
        .map(|profile| profile_name(*profile))
        .collect::<Vec<_>>()
        .join(";")
}

/// `text`, or null when empty.
fn empty_to_null(text: &str) -> Value<'_> {
    if text.is_empty() {
        Value::Null
    } else {
        Value::Str(text)
    }
}

fn joined<T: ToString>(values: &[T]) -> String {
    values
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(";")
}

fn write_edge(
    writer: &mut FeatureWriter<'_>,
    edge: &NetworkEdge,
    elevation: bool,
    road_classes: &mut [String; 8],
) -> Result<(), NetworkExportError> {
    let class = &mut road_classes[edge.road_class as usize];
    if class.is_empty() {
        *class = enum_name(edge.road_class);
    }
    let conditional = (!edge.conditional_restrictions.is_empty())
        .then(|| edge.conditional_restrictions.join(" | "));
    let mut values = Vec::with_capacity(writer.columns.len());
    values.extend([
        Value::id(edge.edge_id),
        edge.opposing_edge_id.map_or(Value::Null, Value::id),
        Value::id(edge.shared_edge_info_id),
        Value::opt_int(edge.osm_way_id),
        Value::opt_int(edge.from_osm_node_id),
        Value::opt_int(edge.to_osm_node_id),
        Value::Str(class),
        Value::opt_str(edge.highway.as_deref()),
        Value::opt_str(edge.name.as_deref()),
        Value::opt_str(edge.ref_name.as_deref()),
        Value::Num(edge.length_m, 2),
        Value::Str(match edge.direction {
            wayfarer_package::TraversalDirection::Forward => "forward",
            wayfarer_package::TraversalDirection::Backward => "backward",
        }),
        Value::Bool(edge.bridge),
        Value::Bool(edge.tunnel),
        Value::Bool(edge.ferry),
        Value::Bool(edge.toll),
        Value::Bool(edge.ford),
        Value::Bool(edge.roundabout),
        Value::Bool(edge.link),
        Value::Bool(edge.destination_only),
        Value::opt_str(edge.surface.as_deref()),
        Value::opt_str(edge.tracktype.as_deref()),
        Value::opt_str(edge.smoothness.as_deref()),
        Value::opt_num(edge.maxspeed_kph, 1),
        Value::opt_num(edge.inferred_speed_kph, 1),
        Value::opt_int(edge.lanes),
        Value::opt_int(edge.layer),
    ]);
    if elevation {
        let e = edge.elevation;
        values.extend([
            Value::opt_num(e.map(|e| e.climb_m), 1),
            Value::opt_num(e.map(|e| e.descent_m), 1),
            Value::opt_num(e.map(|e| e.grade_pct), 2),
            Value::opt_num(e.map(|e| e.max_up_grade_pct), 1),
            Value::opt_num(e.map(|e| e.max_down_grade_pct), 1),
        ]);
    }
    values.push(Value::opt_str(conditional.as_deref()));
    for profile in &edge.profiles {
        values.extend([
            Value::Bool(profile.access),
            Value::Bool(profile.oneway),
            Value::opt_num(profile.speed_kph, 2),
            Value::opt_num(profile.duration_s, 3),
            Value::opt_num(profile.cost, 3),
        ]);
    }
    writer.feature(NetworkLayer::Edges, Geometry::Line(&edge.geometry), &values)
}

/// The edge's line in its direction of travel, from the package.
fn edge_line(view: &wayfarer_package::format::Sections<'_>, edge: u32, shape: &mut Vec<GeoPoint>) {
    view.edge_shape(edge, shape);
    if view.edge_flags[edge as usize] & wayfarer_package::format::EDGE_FLAG_SHAPE_REVERSED != 0 {
        shape.reverse();
    }
}

/// What an edge of a diagnostics layer shows besides its line: its way,
/// class, name and length.
struct EdgeFacts {
    osm_way_id: Option<i64>,
    road_class: String,
    name: Option<String>,
    length_m: f64,
}

fn edge_facts(
    request: &wayfarer_package::request::RequestView<'_>,
    edge: u32,
) -> Option<EdgeFacts> {
    let record = request.leg_record(edge)?;
    Some(EdgeFacts {
        osm_way_id: (record.shared_info.osm_way_id != 0).then_some(record.shared_info.osm_way_id),
        road_class: enum_name(record.shared_info.road_type),
        name: record.shared_info.name.as_deref().map(str::to_string),
        length_m: f64::from(record.edge.distance_m),
    })
}

/// The package's sections and request sections.
fn views(
    engine: &RoutingEngine,
) -> Result<
    (
        wayfarer_package::format::Sections<'_>,
        wayfarer_package::request::RequestView<'_>,
    ),
    RouteError,
> {
    let file = engine.package().file();
    let request = file.request_view().ok_or(RouteError::GraphNotReady)?;
    Ok((file.view(), request))
}

impl RoutingEngine {
    /// Writes one layer's features to `writer` (which is started).
    fn write_layer(
        &self,
        request: &NetworkExportRequest,
        layer: NetworkLayer,
        writer: &mut FeatureWriter<'_>,
        connectivity: Option<&[NetworkConnectivity]>,
        restrictions: Option<&[NetworkRestriction]>,
    ) -> Result<u64, NetworkExportError> {
        let check = |count: u64| -> Result<(), NetworkExportError> {
            if count.is_multiple_of(CHECK_EVERY) {
                request.cancellation.check()?;
            }
            Ok(())
        };
        let mut count = 0u64;
        match layer {
            NetworkLayer::Edges => {
                let edges = self.network_edges(request)?;
                let profiles = edges.profiles();
                let elevation = edges.has_elevation();
                writer.layer(edge_columns(&profiles, elevation))?;
                let mut road_classes: [String; 8] = Default::default();
                for edge in edges {
                    check(count)?;
                    write_edge(writer, &edge, elevation, &mut road_classes)?;
                    count += 1;
                }
            }
            NetworkLayer::Components => {
                writer.layer(
                    [
                        "profile",
                        "componentId",
                        "nodeCount",
                        "edgeCount",
                        "lengthM",
                        "osmWayIds",
                    ]
                    .map(str::to_string)
                    .to_vec(),
                )?;
                let (view, request_view) = views(self)?;
                let mut shape = Vec::new();
                for profile in connectivity.unwrap_or_default() {
                    let name = profile_name(profile.profile);
                    for component in &profile.components {
                        check(count)?;
                        // Each stretch once: an edge whose opposing edge is
                        // also in the component is drawn by the smaller id.
                        let mut lines = Vec::new();
                        for edge_id in &component.edge_ids {
                            let Some(edge) = view.edge_for_id(*edge_id) else {
                                continue;
                            };
                            let opposing = request_view
                                .opposing_edge(edge)
                                .map(|back| view.edge_id(back as usize));
                            if opposing.is_some_and(|back| {
                                back < *edge_id && component.edge_ids.binary_search(&back).is_ok()
                            }) {
                                continue;
                            }
                            edge_line(&view, edge, &mut shape);
                            lines.push(shape.clone());
                        }
                        let way_ids = joined(&component.osm_way_ids);
                        writer.feature(
                            layer,
                            Geometry::MultiLine(&lines),
                            &[
                                Value::Str(&name),
                                Value::Int(i64::from(component.id)),
                                Value::Int(component.node_count as i64),
                                Value::Int(component.edge_count as i64),
                                Value::Num(component.length_m, 1),
                                Value::Str(&way_ids),
                            ],
                        )?;
                        count += 1;
                    }
                }
            }
            NetworkLayer::Unreachable => {
                writer.layer(
                    [
                        "edgeId",
                        "profile",
                        "reachability",
                        "componentId",
                        "osmWayId",
                        "roadClass",
                        "name",
                        "lengthM",
                    ]
                    .map(str::to_string)
                    .to_vec(),
                )?;
                let (view, request_view) = views(self)?;
                let mut shape = Vec::new();
                for profile in connectivity.unwrap_or_default() {
                    let name = profile_name(profile.profile);
                    for edge in &profile.unreachable {
                        check(count)?;
                        let Some(compact) = view.edge_for_id(edge.edge_id) else {
                            continue;
                        };
                        let Some(facts) = edge_facts(&request_view, compact) else {
                            continue;
                        };
                        edge_line(&view, compact, &mut shape);
                        writer.feature(
                            layer,
                            Geometry::Line(&shape),
                            &[
                                Value::id(edge.edge_id),
                                Value::Str(&name),
                                Value::Str(match edge.reachability {
                                    NetworkReachability::CannotLeave => "cannot_leave",
                                    NetworkReachability::CannotEnter => "cannot_enter",
                                    NetworkReachability::Isolated => "isolated",
                                }),
                                Value::opt_int(edge.component_id),
                                Value::opt_int(facts.osm_way_id),
                                Value::Str(&facts.road_class),
                                Value::opt_str(facts.name.as_deref()),
                                Value::Num(facts.length_m, 2),
                            ],
                        )?;
                        count += 1;
                    }
                }
            }
            NetworkLayer::Restrictions => {
                writer.layer(
                    [
                        "kind",
                        "profiles",
                        "edgeIds",
                        "osmWayIds",
                        "viaOsmNodeId",
                        "conditions",
                        "inconsistent",
                        "issues",
                    ]
                    .map(str::to_string)
                    .to_vec(),
                )?;
                for restriction in restrictions.unwrap_or_default() {
                    check(count)?;
                    let profiles = joined_profiles(&restriction.profiles);
                    let edge_ids = joined(&restriction.edge_ids);
                    let way_ids = joined(&restriction.osm_way_ids);
                    let conditions = restriction.conditions.join(" | ");
                    let issues = restriction
                        .issues
                        .iter()
                        .map(|issue| issue.label())
                        .collect::<Vec<_>>()
                        .join(";");
                    writer.feature(
                        layer,
                        Geometry::Line(&restriction.geometry),
                        &[
                            Value::Str(match restriction.kind {
                                NetworkRestrictionKind::Turn => "turn",
                                NetworkRestrictionKind::ViaWay => "via_way",
                                NetworkRestrictionKind::Conditional => "conditional",
                            }),
                            empty_to_null(&profiles),
                            Value::Str(&edge_ids),
                            empty_to_null(&way_ids),
                            Value::opt_int(restriction.via_osm_node_id),
                            empty_to_null(&conditions),
                            Value::Bool(restriction.inconsistent),
                            empty_to_null(&issues),
                        ],
                    )?;
                    count += 1;
                }
            }
        }
        Ok(count)
    }

    /// The diagnostics the request's layers need, worked out once.
    fn network_diagnostics_for(
        &self,
        request: &NetworkExportRequest,
        layers: &[NetworkLayer],
    ) -> Result<Diagnostics, RouteError> {
        let connectivity = layers
            .iter()
            .any(|layer| matches!(layer, NetworkLayer::Components | NetworkLayer::Unreachable))
            .then(|| self.network_connectivity(request))
            .transpose()?;
        let restrictions = layers
            .contains(&NetworkLayer::Restrictions)
            .then(|| self.network_restrictions(request))
            .transpose()?;
        Ok((connectivity, restrictions))
    }

    /// Writes the request's layers to `out` in its format, a feature at a
    /// time. Several layers go into one output only as GeoJSON (one
    /// collection) or a GeoJSON sequence, each feature with a `networkLayer`
    /// property; CSV takes one layer (`InvalidRequest` otherwise).
    pub fn write_network(
        &self,
        request: &NetworkExportRequest,
        out: &mut dyn Write,
    ) -> Result<NetworkExportSummary, NetworkExportError> {
        let started = Instant::now();
        request.validate()?;
        let layers = request.resolved_layers();
        let format = request.format.unwrap_or_default();
        if layers.len() > 1 && format == NetworkExportFormat::Csv {
            return Err(RouteError::InvalidRequest {
                reason: "a CSV export takes one layer; write the others to files of their own",
            }
            .into());
        }
        let profiles = super::resolve_profiles(self.package(), request)?;
        let (connectivity, restrictions) = self.network_diagnostics_for(request, &layers)?;
        let tag_layer = layers.len() > 1;
        let name = if tag_layer {
            "network"
        } else {
            layers[0].name()
        };
        let mut writer = FeatureWriter::new(out, format, tag_layer, "output".to_string());
        writer.begin(name)?;
        let mut summaries = Vec::new();
        for layer in &layers {
            let feature_count = self.write_layer(
                request,
                *layer,
                &mut writer,
                connectivity.as_deref(),
                restrictions.as_deref(),
            )?;
            summaries.push(NetworkLayerSummary {
                layer: *layer,
                path: None,
                feature_count,
            });
        }
        writer.finish()?;
        Ok(NetworkExportSummary {
            format,
            profiles,
            layers: summaries,
            connectivity: connectivity
                .iter()
                .flatten()
                .map(NetworkConnectivitySummary::from)
                .collect(),
            elapsed_ms: started.elapsed().as_secs_f64() * 1e3,
        })
    }

    /// Writes the request's layers to files in its format: one layer to
    /// `path`, several each to `path` with `-<layer>` added to its name
    /// (`network.geojson` → `network-edges.geojson`, …). Each file is
    /// written beside its name and renamed into place once whole, so a
    /// failed or cancelled export leaves no partial file under it.
    pub fn export_network_to_path(
        &self,
        request: &NetworkExportRequest,
        path: &Path,
    ) -> Result<NetworkExportSummary, NetworkExportError> {
        let started = Instant::now();
        request.validate()?;
        let layers = request.resolved_layers();
        let format = request
            .format
            .or_else(|| NetworkExportFormat::from_path(path))
            .unwrap_or_default();
        let profiles = super::resolve_profiles(self.package(), request)?;
        let (connectivity, restrictions) = self.network_diagnostics_for(request, &layers)?;
        let mut summaries = Vec::new();
        for layer in &layers {
            let target = if layers.len() == 1 {
                path.to_path_buf()
            } else {
                layer_path(path, *layer)
            };
            let partial = partial_path(&target);
            let context = partial.display().to_string();
            let file =
                std::fs::File::create(&partial).map_err(NetworkExportError::io(context.clone()))?;
            let mut out = std::io::BufWriter::with_capacity(1 << 20, file);
            let written = (|| {
                let mut writer = FeatureWriter::new(&mut out, format, false, context.clone());
                writer.begin(layer.name())?;
                let count = self.write_layer(
                    request,
                    *layer,
                    &mut writer,
                    connectivity.as_deref(),
                    restrictions.as_deref(),
                )?;
                writer.finish()?;
                Ok::<_, NetworkExportError>(count)
            })();
            drop(out);
            let feature_count = match written {
                Ok(count) => count,
                Err(error) => {
                    let _ = std::fs::remove_file(&partial);
                    return Err(error);
                }
            };
            std::fs::rename(&partial, &target)
                .map_err(NetworkExportError::io(target.display().to_string()))?;
            summaries.push(NetworkLayerSummary {
                layer: *layer,
                path: Some(target.display().to_string()),
                feature_count,
            });
        }
        Ok(NetworkExportSummary {
            format,
            profiles,
            layers: summaries,
            connectivity: connectivity
                .iter()
                .flatten()
                .map(NetworkConnectivitySummary::from)
                .collect(),
            elapsed_ms: started.elapsed().as_secs_f64() * 1e3,
        })
    }
}

/// `path` with `-<layer>` before its extension.
pub fn layer_path(path: &Path, layer: NetworkLayer) -> PathBuf {
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let name = match path.extension() {
        Some(extension) => format!("{stem}-{}.{}", layer.name(), extension.to_string_lossy()),
        None => format!("{stem}-{}", layer.name()),
    };
    path.with_file_name(name)
}

fn partial_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".partial");
    path.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn number(value: f64, decimals: u32) -> String {
        let mut out = Vec::new();
        push_number(&mut out, value, decimals);
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn numbers_keep_their_decimals_without_trailing_zeros() {
        assert_eq!(number(7.4275, 7), "7.4275");
        assert_eq!(number(-0.0000001, 7), "-0.0000001");
        assert_eq!(number(43.0, 7), "43");
        assert_eq!(number(12.345, 2), "12.35");
        assert_eq!(number(-12.0, 1), "-12");
        assert_eq!(number(0.04, 1), "0");
        assert_eq!(number(f64::NAN, 2), "null");
        assert_eq!(number(1.0e300, 2).parse::<f64>().unwrap(), 1.0e300);
    }

    #[test]
    fn strings_are_escaped() {
        let mut out = Vec::new();
        push_json_string(&mut out, "a\"b\\c\nd\u{1}é");
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "\"a\\\"b\\\\c\\nd\\u0001é\""
        );
        let mut out = Vec::new();
        push_csv_field(&mut out, "Rue \"A\", 1");
        assert_eq!(String::from_utf8(out).unwrap(), "\"Rue \"\"A\"\", 1\"");
    }

    #[test]
    fn formats_follow_extensions_and_layers_get_their_own_files() {
        let format = |name: &str| NetworkExportFormat::from_path(Path::new(name));
        assert_eq!(format("a.geojson"), Some(NetworkExportFormat::Geojson));
        assert_eq!(format("a.GeoJSONs"), Some(NetworkExportFormat::Geojsonseq));
        assert_eq!(format("a.ndjson"), Some(NetworkExportFormat::Geojsonl));
        assert_eq!(format("a.csv"), Some(NetworkExportFormat::Csv));
        assert_eq!(format("a.gpkg"), None);
        assert_eq!(
            layer_path(Path::new("out/net.geojson"), NetworkLayer::Components),
            Path::new("out/net-components.geojson")
        );
        assert_eq!(column_prefix(MobilityProfile::OnFoot), "onFoot");
    }
}
