//! `wayfarer raster`: a travel-time raster (GeoTIFF) from facilities over
//! the road network and the ground between the roads
//! (`docs/travel-time-rasters.md`).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use clap::Args;
use serde_json::{Value, json};
use wayfarer::raster::{
    GeoTiffCompression, GeoTiffWriter, RASTER_MAX_FACILITY_ID, RasterBand, RasterFacility,
    RasterGrid, RasterOffRoadOptions, RasterTimeUnit, TravelTimeRasterRequest,
};
use wayfarer::wire::{self, Warning};
use wayfarer::{GeoPoint, MobilityProfile, RouteIsochroneDirection, RoutingEngine};

use crate::gis::ColumnArgs;
use crate::gis::closures::ClosureArgs;
use crate::gis::points::{InputPoint, from_flags, read_points};
use crate::query::{parse_point, parse_profile};
use crate::{Failure, print_json};

/// Minutes to the nearest facility for every cell of a grid, written as a
/// GeoTIFF, with a JSON summary on stdout.
#[derive(Debug, Args)]
#[command(
    after_long_help = "Example (minutes by car to the nearer of two hospitals, 3\" cells):\n\n    wayfarer raster malopolskie.mrt --from 50.0614,19.9366 --from 49.9842,20.0544 \\\n        --profile wheeled --max-minutes 60 --bbox 19.7,49.9,20.3,50.2 --cell-arcsec 3 \\\n        --band time --band facility -o access.tif"
)]
pub(crate) struct RasterArgs {
    /// The routing package.
    #[arg(value_name = "routing.mrt")]
    package: PathBuf,
    /// A facility, `lat,lng` (repeatable).
    #[arg(long, value_parser = parse_point, allow_hyphen_values = true, conflicts_with = "request")]
    from: Vec<GeoPoint>,
    /// A point layer of facilities (GeoJSON, CSV, GPX; `-` for stdin), after
    /// any `--from`. Integer ids (`--id-field`) go into the facility band;
    /// other ids are numbered and the summary maps them.
    #[arg(long, value_name = "FILE", conflicts_with = "request")]
    points: Option<PathBuf>,
    #[command(flatten)]
    columns: ColumnArgs,
    /// The profile on the roads: wheeled, on_foot, tracked, emergency,
    /// legged, bicycle or truck. The off-road leg is always walked.
    #[arg(long, default_value = "wheeled", value_parser = parse_profile)]
    profile: MobilityProfile,
    /// The cut-off in minutes: cells farther in time are nodata.
    #[arg(long, required_unless_present = "request")]
    max_minutes: Option<f64>,
    /// The area, `minLng,minLat,maxLng,maxLat`, moved out to the lattice of
    /// `--cell-arcsec`.
    #[arg(long, value_parser = parse_bbox, required_unless_present = "request", allow_hyphen_values = true)]
    bbox: Option<[f64; 4]>,
    /// The cell size in arc-seconds on the global lattice anchored at 0°,0°
    /// (a multiple of 1/120; 1″ is about 31 m north-south, 3″ about 93 m).
    #[arg(long, value_name = "S", default_value_t = 3.0)]
    cell_arcsec: f64,
    /// A band, in order (repeatable): time, road-distance or facility.
    /// Default: time.
    #[arg(long = "band", value_parser = parse_band)]
    bands: Vec<RasterBand>,
    /// Measure travel to the nearest facility instead of from it.
    #[arg(long)]
    reverse: bool,
    /// The time band in seconds instead of minutes.
    #[arg(long)]
    seconds: bool,
    /// Walking speed across open ground, m/s (default: the pace model's
    /// flat speed, 1.041).
    #[arg(long, value_name = "MPS")]
    pace_mps: Option<f64>,
    /// The factor on the straight-line leg's time (default 2).
    #[arg(long, value_name = "FACTOR")]
    time_factor: Option<f64>,
    /// The farthest a cell may be from the road it joins, metres (default
    /// 10,000).
    #[arg(long, value_name = "METRES")]
    max_off_road_m: Option<f64>,
    /// Fail when the grid has more cells (default and most: 100 million).
    #[arg(long)]
    max_cells: Option<usize>,
    /// A terrain file (`wayfarer terrain compile`): the off-road leg is
    /// priced over its surface for walkers instead of a straight line.
    #[arg(long, value_name = "FILE")]
    terrain: Option<PathBuf>,
    #[command(flatten)]
    closures: ClosureArgs,
    /// The request as JSON (a file, or `-` for stdin) instead of the flags
    /// above; `--terrain` and `--closures` still apply.
    #[arg(long, value_name = "FILE")]
    request: Option<PathBuf>,
    /// Write uncompressed strips (default: Deflate).
    #[arg(long)]
    no_compress: bool,
    /// The GeoTIFF to write.
    #[arg(short, long, value_name = "FILE")]
    output: PathBuf,
    /// The warnings the request drew, for the result JSON.
    #[arg(skip)]
    warnings: std::cell::RefCell<Vec<Warning>>,
}

/// `minLng,minLat,maxLng,maxLat`.
fn parse_bbox(text: &str) -> Result<[f64; 4], String> {
    let values = text
        .split(',')
        .map(|part| part.trim().parse::<f64>())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| format!("`{text}` is not `minLng,minLat,maxLng,maxLat`"))?;
    values
        .try_into()
        .map_err(|_| format!("`{text}` is not `minLng,minLat,maxLng,maxLat`"))
}

fn parse_band(text: &str) -> Result<RasterBand, String> {
    serde_json::from_value(Value::String(text.replace('-', "_")))
        .map_err(|_| format!("unknown band `{text}` (time, road-distance, facility)"))
}

/// A raster request from its JSON: the one place the CLI parses it.
pub(crate) fn parse_request(
    text: &str,
) -> Result<wire::Parsed<TravelTimeRasterRequest>, wire::WireError> {
    wire::from_str(text)
}

/// The facilities' band ids: the layer's when every id is an integer the
/// band holds, else their indexes, with the layer's ids by index.
fn facility_ids(points: &[InputPoint]) -> (Vec<Option<u32>>, Option<Vec<Value>>) {
    let integers = points
        .iter()
        .map(|point| {
            point
                .id
                .as_u64()
                .filter(|id| *id <= u64::from(RASTER_MAX_FACILITY_ID))
                .map(|id| id as u32)
        })
        .collect::<Option<Vec<_>>>();
    match integers {
        Some(ids) => (ids.into_iter().map(Some).collect(), None),
        None => (
            vec![None; points.len()],
            Some(points.iter().map(|point| point.id.clone()).collect()),
        ),
    }
}

impl RasterArgs {
    fn request(&self) -> Result<(TravelTimeRasterRequest, Option<Vec<Value>>), Failure> {
        if let Some(path) = &self.request {
            let (mut request, warnings) = crate::query::read_request(path, parse_request)?;
            self.warnings.borrow_mut().extend(warnings);
            self.closures.extend(&mut request.overlays)?;
            return Ok((request, None));
        }
        let mut points = from_flags(&self.from);
        if let Some(path) = &self.points {
            points.extend(read_points(path, &self.columns)?);
        }
        if points.is_empty() {
            return Err(Failure::new("give facilities with --from or --points"));
        }
        let (ids, names) = if self.points.is_some() {
            facility_ids(&points)
        } else {
            (vec![None; points.len()], None)
        };
        let facilities = points
            .iter()
            .zip(ids)
            .map(|(point, id)| RasterFacility {
                point: point.point,
                id,
            })
            .collect();
        let minutes = self.max_minutes.expect("required without --request");
        let mut request = TravelTimeRasterRequest::new(
            facilities,
            self.profile,
            minutes * 60.0,
            RasterGrid::new(
                self.bbox.expect("required without --request"),
                self.cell_arcsec,
            ),
        )
        .with_off_road(RasterOffRoadOptions {
            pace_mps: self.pace_mps,
            time_factor: self.time_factor,
            max_distance_m: self.max_off_road_m,
        });
        if !self.bands.is_empty() {
            request = request.with_bands(self.bands.clone());
        }
        if self.reverse {
            request = request.with_direction(RouteIsochroneDirection::Reverse);
        }
        if self.seconds {
            request = request.with_time_unit(RasterTimeUnit::Seconds);
        }
        if let Some(max_cells) = self.max_cells {
            request = request.with_max_cells(max_cells);
        }
        self.closures.extend(&mut request.overlays)?;
        Ok((request, names))
    }
}

/// The surface of a terrain file over a raster's area, as a pricer: the
/// default walker and vehicle rules, no layers, the area widened by the
/// farthest off-road leg.
fn terrain_pricer(
    path: &Path,
    request: &TravelTimeRasterRequest,
) -> Result<wayfarer::portals::TerrainPricer, Failure> {
    use wayfarer_terrain::incident::{Aoi, Incident, Settings};
    use wayfarer_terrain::profile::Rules;
    use wayfarer_terrain::surface::NO_INCIDENT;
    use wayfarer_terrain::terrain::Terrain;
    let failed =
        |error: wayfarer_terrain::Error| Failure::new(format!("{}: {error}", path.display()));
    let bytes = std::fs::read(path)
        .map_err(|error| Failure::new(format!("{}: {error}", path.display())))?;
    let terrain = Terrain::read(&bytes).map_err(failed)?;
    let [min_lng, min_lat, max_lng, max_lat] = request.grid.bbox;
    let margin_m = request
        .off_road
        .max_distance_m
        .unwrap_or(wayfarer::raster::RASTER_DEFAULT_MAX_OFF_ROAD_M)
        .min(request.max_time_s * 2.0);
    let dlat = margin_m / 111_195.0;
    let dlng =
        dlat / wayfarer_package::math::cos(min_lat.abs().max(max_lat.abs()).min(85.0).to_radians());
    let aoi = Aoi::from_degrees(
        ((min_lat - dlat).max(-90.0), (max_lat + dlat).min(90.0)),
        ((min_lng - dlng).max(-180.0), (max_lng + dlng).min(180.0)),
    )
    .map_err(failed)?;
    let mut incident = Incident::new(
        NO_INCIDENT,
        &terrain,
        Some(aoi),
        vec![Rules::walker_default(), Rules::vehicle()],
        Settings::default(),
    )
    .map_err(failed)?;
    incident
        .surface_at(request.departure_at_ms.unwrap_or(0) / 1_000)
        .map_err(failed)?;
    wayfarer::portals::TerrainPricer::from_incident(&incident).map_err(failed)
}

pub(crate) fn run(args: RasterArgs) -> Result<(), Failure> {
    let (request, names) = args.request()?;
    let engine = RoutingEngine::open(&args.package)
        .map_err(|error| Failure::new(format!("{}: {error}", args.package.display())))?;
    let pricer = match &args.terrain {
        Some(path) => Some(Arc::new(terrain_pricer(path, &request)?)),
        None => None,
    };
    // Written beside the output and moved into place, so a failed raster
    // leaves no half file.
    let partial = args.output.with_extension("tif.partial");
    let file = std::fs::File::create(&partial)
        .map_err(|error| Failure::new(format!("{}: {error}", partial.display())))?;
    let compression = if args.no_compress {
        GeoTiffCompression::None
    } else {
        GeoTiffCompression::Deflate
    };
    let mut writer =
        GeoTiffWriter::new(std::io::BufWriter::new(file)).with_compression(compression);
    let token = wayfarer::CancelToken::new();
    {
        let token = token.clone();
        // A second Ctrl-C still ends the process at once.
        let _ = ctrlc::try_set_handler(move || token.cancel());
    }
    let mut request = request;
    request.options.cancellation = request.options.cancellation.clone().with_token(token);
    let result = match &pricer {
        Some(pricer) => engine.travel_time_raster_on_terrain(request, pricer, &mut writer),
        None => engine.travel_time_raster(request, &mut writer),
    };
    drop(writer);
    let summary = match result {
        Ok(summary) => summary,
        Err(error) => {
            let _ = std::fs::remove_file(&partial);
            return Err(Failure::new(error.to_string()));
        }
    };
    std::fs::rename(&partial, &args.output)
        .map_err(|error| Failure::new(format!("{}: {error}", args.output.display())))?;
    let bytes = std::fs::metadata(&args.output)
        .map(|meta| meta.len())
        .unwrap_or(0);
    let mut value = serde_json::to_value(&summary)
        .map_err(|error| Failure::new(format!("Failed to encode output: {error}")))?;
    if let Some(object) = value.as_object_mut() {
        object.insert("output".into(), json!(args.output.display().to_string()));
        object.insert("bytes".into(), json!(bytes));
        if let Some(names) = names {
            object.insert("facilityIds".into(), Value::Array(names));
        }
    }
    wire::stamp_value(&mut value, &args.warnings.borrow());
    print_json(&value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: RasterArgs,
    }

    fn parse(args: &[&str]) -> Result<RasterArgs, clap::Error> {
        Wrapper::try_parse_from(std::iter::once("raster").chain(args.iter().copied()))
            .map(|wrapper| wrapper.args)
    }

    #[test]
    fn flags_make_a_request() {
        let args = parse(&[
            "a.mrt",
            "--from",
            "50.06,19.94",
            "--from",
            "49.98,20.05",
            "--profile",
            "on_foot",
            "--max-minutes",
            "45",
            "--bbox",
            "19.7,49.9,20.3,50.2",
            "--cell-arcsec",
            "1.5",
            "--band",
            "time",
            "--band",
            "road-distance",
            "--band",
            "facility",
            "--reverse",
            "-o",
            "out.tif",
        ])
        .unwrap();
        let (request, names) = args.request().unwrap();
        assert!(names.is_none());
        assert_eq!(request.facilities.len(), 2);
        assert_eq!(request.facilities[1].point, GeoPoint::new(49.98, 20.05));
        assert_eq!(request.max_time_s, 2_700.0);
        assert_eq!(request.grid.bbox, [19.7, 49.9, 20.3, 50.2]);
        assert_eq!(request.grid.cell_arc_seconds, 1.5);
        assert_eq!(
            request.bands,
            [
                RasterBand::Time,
                RasterBand::RoadDistance,
                RasterBand::Facility
            ]
        );
        assert_eq!(request.direction, RouteIsochroneDirection::Reverse);
        // A request file replaces the flags; the output stays required.
        assert!(parse(&["a.mrt", "--request", "r.json", "-o", "out.tif"]).is_ok());
        assert!(parse(&["a.mrt", "--request", "r.json"]).is_err());
        assert!(parse(&["a.mrt", "--from", "50,19", "-o", "x.tif"]).is_err());
        assert!(
            parse(&[
                "a.mrt",
                "--max-minutes",
                "5",
                "--bbox",
                "1,2,3",
                "-o",
                "x.tif"
            ])
            .is_err()
        );
        assert!(parse_band("roads").is_err());
    }

    #[test]
    fn layer_ids_go_into_the_facility_band_when_they_fit() {
        let point = |id: Value| InputPoint {
            id,
            point: GeoPoint::new(50.0, 20.0),
            properties: Vec::new(),
        };
        let (ids, names) = facility_ids(&[point(json!(12)), point(json!(7))]);
        assert_eq!(ids, vec![Some(12), Some(7)]);
        assert!(names.is_none());
        let (ids, names) = facility_ids(&[point(json!(12)), point(json!("szpital"))]);
        assert_eq!(ids, vec![None, None]);
        assert_eq!(names, Some(vec![json!(12), json!("szpital")]));
    }

    #[test]
    fn the_request_json_parses_in_one_place() {
        let parsed = parse_request(
            r#"{"facilities":[{"point":{"lat":50.06,"lng":19.94},"id":3}],
                "profile":"wheeled","maxTimeS":1800,
                "grid":{"bbox":[19.8,50.0,20.1,50.1],"cellArcSeconds":3},
                "bands":["time","facility"],"offRoad":{"timeFactor":1.5}}"#,
        )
        .unwrap();
        assert!(parsed.warnings.is_empty(), "{:?}", parsed.warnings);
        let request = parsed.request;
        assert_eq!(request.facilities[0].id, Some(3));
        assert_eq!(request.off_road.time_factor, Some(1.5));
        assert!(parse_request(r#"{"facilities":[]}"#).is_err());
    }
}
