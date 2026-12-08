//! `wayfarer export`: the package's network as GIS layers (its edges with
//! what each profile sees, and the components, unreachable edges and
//! restrictions mappers can fix), streamed as GeoJSON, GeoJSON text
//! sequences or CSV with WKT.

use std::io::Write;
use std::path::PathBuf;

use clap::Args;
use serde_json::Value;
use wayfarer::RoutingEngine;
use wayfarer::network::{
    NetworkExportError, NetworkExportFormat, NetworkExportRequest, NetworkLayer,
};
use wayfarer::wire::{self, Warning};

use crate::Failure;
use crate::query::parse_profile;

/// Export the package's road network as GIS layers: every edge (or those
/// in `--bbox`) with its road class, length, names, flags and each
/// profile's access, one-way, speed, time and cost (`edges`), and the
/// data-quality layers `components` (islands per profile), `unreachable`
/// (edges a profile can enter but not leave, or the reverse) and
/// `restrictions` (turn and conditional restrictions, flagged where they
/// look inconsistent). Features are streamed: a country exports in
/// bounded memory. With `-o`, prints what was written as JSON.
#[derive(Debug, Args)]
pub(crate) struct ExportArgs {
    /// The routing package.
    #[arg(value_name = "routing.mrt")]
    package: PathBuf,
    /// The layers: edges, components, unreachable, restrictions or all
    /// (repeatable or comma-separated; default edges). Several layers with
    /// `-o FILE` go to FILE-<layer>.<ext> each.
    #[arg(long = "layer", value_name = "LAYER", value_delimiter = ',')]
    layers: Vec<String>,
    /// The profiles to report (repeatable or comma-separated; default every
    /// profile the package routes).
    #[arg(long = "profile", value_name = "PROFILE", value_delimiter = ',', value_parser = parse_profile)]
    profiles: Vec<wayfarer::MobilityProfile>,
    /// Only what lies in this box: minLng,minLat,maxLng,maxLat.
    #[arg(long, value_name = "BOX", value_parser = parse_bbox, allow_hyphen_values = true)]
    bbox: Option<[f64; 4]>,
    /// geojson, geojsonseq (RFC 8142, record separators), geojsonl
    /// (newline-delimited) or csv (WKT geometry); default from the output's
    /// extension (.geojson, .geojsons, .geojsonl/.ndjson, .csv), else
    /// geojson.
    #[arg(long, value_name = "FORMAT", value_parser = parse_format)]
    format: Option<NetworkExportFormat>,
    /// Where to write (default stdout; `-` is stdout too).
    #[arg(short, long, value_name = "FILE")]
    output: Option<PathBuf>,
    /// The export request as JSON (a file, or `-` for stdin), as the
    /// library takes it (`layers`, `profiles`, `bbox`, `format`, `costing`);
    /// the flags above override its fields.
    #[arg(long, value_name = "FILE")]
    request: Option<PathBuf>,
    /// The warnings the request drew, for the result JSON.
    #[arg(skip)]
    warnings: std::cell::RefCell<Vec<Warning>>,
}

/// `minLng,minLat,maxLng,maxLat` in degrees.
fn parse_bbox(text: &str) -> Result<[f64; 4], String> {
    let values = text
        .split(',')
        .map(|value| value.trim().parse::<f64>())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| format!("`{text}` is not minLng,minLat,maxLng,maxLat"))?;
    <[f64; 4]>::try_from(values).map_err(|_| format!("`{text}` is not minLng,minLat,maxLng,maxLat"))
}

/// An export format by its name.
fn parse_format(text: &str) -> Result<NetworkExportFormat, String> {
    let name = match text {
        "ndjson" | "jsonl" => "geojsonl",
        "geojsons" => "geojsonseq",
        other => other,
    };
    serde_json::from_value(Value::String(name.to_string()))
        .map_err(|_| format!("unknown format `{text}` (geojson, geojsonseq, geojsonl, csv)"))
}

/// Layer names, `all` for every layer.
fn parse_layers(names: &[String]) -> Result<Vec<NetworkLayer>, String> {
    let mut layers = Vec::new();
    for name in names.iter().map(|name| name.trim()) {
        if name == "all" {
            layers.extend(NetworkLayer::ALL);
            continue;
        }
        let layer = serde_json::from_value(Value::String(name.to_string())).map_err(|_| {
            format!("unknown layer `{name}` (edges, components, unreachable, restrictions, all)")
        })?;
        layers.push(layer);
    }
    Ok(layers)
}

impl ExportArgs {
    /// The request from `--request` and the flags.
    fn export_request(&self) -> Result<NetworkExportRequest, Failure> {
        let mut request = match &self.request {
            Some(path) => {
                let (request, warnings) = crate::query::read_request(path, |text| {
                    wire::from_str::<NetworkExportRequest>(text)
                })?;
                self.warnings.borrow_mut().extend(warnings);
                request
            }
            None => NetworkExportRequest::new(),
        };
        if !self.layers.is_empty() {
            request.layers = parse_layers(&self.layers)?;
        }
        if !self.profiles.is_empty() {
            request.profiles = self.profiles.clone();
        }
        if self.bbox.is_some() {
            request.bbox = self.bbox;
        }
        if self.format.is_some() {
            request.format = self.format;
        } else if request.format.is_none()
            && let Some(path) = &self.output
        {
            request.format = Some(NetworkExportFormat::from_path(path).ok_or_else(|| {
                Failure::new(format!(
                    "{}: can't tell the format from the extension; pass --format",
                    path.display()
                ))
            })?);
        }
        Ok(request)
    }
}

fn failure(error: NetworkExportError) -> Failure {
    Failure::new(error.to_string())
}

pub(crate) fn run(mut args: ExportArgs) -> Result<(), Failure> {
    if args.output.as_deref() == Some(std::path::Path::new("-")) {
        args.output = None;
    }
    let request = args.export_request()?;
    let engine = RoutingEngine::open(&args.package)
        .map_err(|error| Failure::new(format!("{}: {error}", args.package.display())))?;
    match &args.output {
        Some(path) => {
            let summary = engine
                .export_network_to_path(&request, path)
                .map_err(failure)?;
            crate::query::print_result(&summary, &args.warnings.borrow())
        }
        None => {
            let stdout = std::io::stdout();
            let mut out = std::io::BufWriter::with_capacity(1 << 20, stdout.lock());
            match engine.write_network(&request, &mut out) {
                Ok(_) => out
                    .flush()
                    .map_err(|error| Failure::new(format!("stdout: {error}"))),
                // A reader that stops early (`| head`) is not a failure.
                Err(NetworkExportError::Io { source, .. })
                    if source.kind() == std::io::ErrorKind::BrokenPipe =>
                {
                    Ok(())
                }
                Err(error) => Err(failure(error)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boxes_formats_and_layers_parse() {
        assert_eq!(
            parse_bbox("7.41,-43.72,7.43,43.75").unwrap(),
            [7.41, -43.72, 7.43, 43.75]
        );
        assert!(parse_bbox("7.41,43.72,7.43").is_err());
        assert_eq!(
            parse_format("ndjson").unwrap(),
            NetworkExportFormat::Geojsonl
        );
        assert_eq!(parse_format("csv").unwrap(), NetworkExportFormat::Csv);
        assert!(parse_format("shp").is_err());
        assert_eq!(
            parse_layers(&["edges".into(), "restrictions".into()]).unwrap(),
            vec![NetworkLayer::Edges, NetworkLayer::Restrictions]
        );
        assert_eq!(parse_layers(&["all".into()]).unwrap().len(), 4);
        assert!(parse_layers(&["roads".into()]).is_err());
    }
}
