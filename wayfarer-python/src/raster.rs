//! Travel-time rasters (`wayfarer::raster`): written to a GeoTIFF, as
//! `wayfarer raster` writes them, or kept in memory for NumPy. With a
//! terrain file the off-road leg is priced over its surface.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use wayfarer::raster::{
    GeoTiffCompression, GeoTiffWriter, RasterBuffer, RasterError, RasterSamples, RasterSink,
    TravelTimeRasterRequest, TravelTimeRasterSummary,
};
use wayfarer::{RouteCancellation, RoutingEngine};

use crate::{Failure, Kind};

/// Where a raster's rows go.
pub(crate) enum Output {
    /// A GeoTIFF at this path, Deflate-compressed or not.
    File { path: PathBuf, compress: bool },
    /// Memory: the samples come back as little-endian bytes.
    Memory,
}

/// A raster's summary, and its samples when kept in memory.
pub(crate) struct Computed {
    pub(crate) summary: Value,
    pub(crate) samples: Option<Vec<u8>>,
}

impl Failure {
    pub(crate) fn raster(error: RasterError) -> Self {
        match error {
            RasterError::Route(error) => Self::route(&error),
            RasterError::Output(error) => Self::new(
                Kind::InvalidRequest,
                "io",
                format!("raster output: {error}"),
            ),
            RasterError::Terrain(message) => Self::new(
                Kind::InvalidRequest,
                "terrain",
                format!("terrain: {message}"),
            ),
        }
    }
}

/// Computes the raster of `request` into `output`, on `terrain`'s surface
/// when given.
pub(crate) fn compute(
    engine: &RoutingEngine,
    mut request: TravelTimeRasterRequest,
    terrain: Option<&Path>,
    output: Output,
    cancellation: RouteCancellation,
) -> Result<Computed, Failure> {
    request.options.cancellation = cancellation;
    let pricer = terrain
        .map(|path| terrain_pricer(path, &request))
        .transpose()?;
    let run = |request: TravelTimeRasterRequest,
               sink: &mut dyn RasterSink|
     -> Result<TravelTimeRasterSummary, Failure> {
        match &pricer {
            Some(pricer) => engine.travel_time_raster_on_terrain(request, pricer, sink),
            None => engine.travel_time_raster(request, sink),
        }
        .map_err(Failure::raster)
    };
    match output {
        Output::File { path, compress } => {
            // Written beside the output and renamed into place, so a failed
            // or cancelled raster leaves no half file under its name.
            let io = |error: std::io::Error| {
                Failure::new(
                    Kind::InvalidRequest,
                    "io",
                    format!("{}: {error}", path.display()),
                )
            };
            let (partial, file) =
                wayfarer_package::temp_file::create_beside(&path, "partial").map_err(io)?;
            let compression = if compress {
                GeoTiffCompression::Deflate
            } else {
                GeoTiffCompression::None
            };
            let mut writer =
                GeoTiffWriter::new(std::io::BufWriter::new(file)).with_compression(compression);
            let result = run(request, &mut writer);
            drop(writer);
            let summary = match result {
                Ok(summary) => summary,
                Err(failure) => {
                    let _ = std::fs::remove_file(&partial);
                    return Err(failure);
                }
            };
            if let Err(error) = std::fs::rename(&partial, &path) {
                let _ = std::fs::remove_file(&partial);
                return Err(io(error));
            }
            let bytes = std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
            let mut summary = to_value(&summary)?;
            summary["output"] = json!(path.display().to_string());
            summary["bytes"] = json!(bytes);
            Ok(Computed {
                summary,
                samples: None,
            })
        }
        Output::Memory => {
            let mut buffer = RasterBuffer::new();
            let summary = run(request, &mut buffer)?;
            let samples = match buffer.samples {
                Some(RasterSamples::Float32(values)) => values
                    .iter()
                    .flat_map(|value| value.to_le_bytes())
                    .collect(),
                Some(RasterSamples::UInt32(values)) => values
                    .iter()
                    .flat_map(|value| value.to_le_bytes())
                    .collect(),
                None => Vec::new(),
            };
            Ok(Computed {
                summary: to_value(&summary)?,
                samples: Some(samples),
            })
        }
    }
}

fn to_value(summary: &TravelTimeRasterSummary) -> Result<Value, Failure> {
    serde_json::to_value(summary).map_err(|error| Failure::internal(error.to_string()))
}

/// The surface of a terrain file over a raster's area, as a pricer: the
/// default walker and vehicle rules, no layers, the area widened by the
/// farthest off-road leg. The same surface `wayfarer raster --terrain`
/// prices over.
fn terrain_pricer(
    path: &Path,
    request: &TravelTimeRasterRequest,
) -> Result<wayfarer::portals::TerrainPricer, Failure> {
    use wayfarer_terrain::incident::{Aoi, Incident, Settings};
    use wayfarer_terrain::profile::Rules;
    use wayfarer_terrain::surface::NO_INCIDENT;
    use wayfarer_terrain::terrain::Terrain;
    let failed = |error: wayfarer_terrain::Error| {
        Failure::new(
            Kind::InvalidRequest,
            "terrain",
            format!("{}: {error}", path.display()),
        )
    };
    let bytes = std::fs::read(path).map_err(|error| {
        Failure::new(
            Kind::InvalidRequest,
            "io",
            format!("{}: {error}", path.display()),
        )
    })?;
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
