//! Terrain files (`wayfarer-terrain-compiler`): compiled from DEM and
//! land-cover tiles and an OSM extract, as `wayfarer terrain compile` does,
//! for travel-time rasters priced over the ground and for elevation at
//! compile time (`wayfarer.compile(..., terrain=...)`).

use std::path::PathBuf;
use std::time::{Duration, Instant};

use pyo3::prelude::*;
use serde_json::{Value, json};
use wayfarer::RouteError;
use wayfarer_terrain::lattice::Spacing;
use wayfarer_terrain_compiler::{Error, Options, Progress, Region, Sources, Stage, TerrainJob};

use crate::{CallError, CancelToken, Failure, Kind, deadline, to_python};

impl Failure {
    fn terrain(error: &Error) -> Self {
        match error {
            Error::Cancelled => Self::new(Kind::Cancelled, "cancelled", error.to_string()),
            Error::Options(_) => {
                Self::new(Kind::InvalidRequest, "invalid_argument", error.to_string())
            }
            Error::Source(_) => Self::new(Kind::Compile, "source", error.to_string()),
            _ => Self::new(Kind::Compile, "compile_failed", error.to_string()),
        }
    }
}

fn progress_value(progress: &Progress) -> Value {
    json!({
        "stage": match progress.stage {
            Stage::ReadingOsm => "reading_osm",
            Stage::Blocks => "blocks",
        },
        "blocksDone": progress.blocks_done,
        "blocksTotal": progress.blocks_total,
        "fraction": progress.fraction(),
    })
}

/// Compiles a terrain file. `heights` are tiers of DEM sources, best first
/// (each a list of `.tif` files or directories of them: GEM-15, then
/// GLO-30); `land_cover` ESA WorldCover tiles; `osm` an `.osm.pbf` for the
/// land-cover override and the linear features. `bbox` is
/// `(min_lng, min_lat, max_lng, max_lat)`. Returns the report (blocks,
/// posts, coverage counts, file size and hash). `progress` is called on
/// this thread with `{"stage", "blocksDone", "blocksTotal", "fraction"}`;
/// an exception it raises cancels the compile. A failed or stopped compile
/// leaves no file.
#[pyfunction]
#[pyo3(signature = (heights, output, bbox, *, land_cover = Vec::new(), osm = None, spacing = 120, threads = None, cache_mib = 64, scratch_dir = None, attribution = None, progress = None, timeout = None, cancel = None))]
pub(crate) fn compile_terrain(
    py: Python<'_>,
    heights: Vec<Vec<PathBuf>>,
    output: PathBuf,
    bbox: (f64, f64, f64, f64),
    land_cover: Vec<PathBuf>,
    osm: Option<PathBuf>,
    spacing: i64,
    threads: Option<usize>,
    cache_mib: usize,
    scratch_dir: Option<PathBuf>,
    attribution: Option<String>,
    progress: Option<Bound<'_, PyAny>>,
    timeout: Option<f64>,
    cancel: Option<PyRef<'_, CancelToken>>,
) -> PyResult<Py<PyAny>> {
    let outcome = (|| -> Result<Value, CallError> {
        if heights.is_empty() || heights.iter().any(Vec::is_empty) {
            return Err(Failure::invalid("heights: give one or more tiers of DEM tiles").into());
        }
        let (min_lng, min_lat, max_lng, max_lat) = bbox;
        let region = Region::Bbox {
            south: min_lat,
            west: min_lng,
            north: max_lat,
            east: max_lng,
        };
        let spacing =
            Spacing::new(spacing).map_err(|error| Failure::invalid(format!("spacing: {error}")))?;
        let mut sources = py
            .detach(|| Sources::from_paths(&heights, &land_cover))
            .map_err(|error| Failure::terrain(&error))?;
        if let Some(pbf) = osm {
            sources = sources.with_osm(pbf);
        }
        if let Some(text) = attribution {
            sources.attribution = text;
        }
        let options = Options {
            spacing,
            cache_bytes: cache_mib << 20,
            threads,
            scratch_dir,
        };
        let deadline = deadline(timeout)?;
        let user = cancel.as_deref().map(|cancel| cancel.token.clone());
        if user
            .as_ref()
            .is_some_and(wayfarer::CancelToken::is_cancelled)
        {
            return Err(Failure::terrain(&Error::Cancelled).into());
        }
        let token = wayfarer_terrain_compiler::CancelToken::new();
        let job = TerrainJob::start(sources, region, options, output.clone(), token.clone());
        let mut last: Option<Value> = None;
        let mut interrupted: Option<PyErr> = None;
        let mut timed_out = false;
        loop {
            let finished = py.detach(|| {
                let until = Instant::now() + Duration::from_millis(100);
                while !job.is_finished() && Instant::now() < until {
                    std::thread::sleep(Duration::from_millis(10));
                }
                job.is_finished()
            });
            if interrupted.is_none()
                && let Some(callback) = &progress
            {
                let current = progress_value(&job.progress());
                if last.as_ref() != Some(&current) {
                    let argument = pythonize::pythonize(py, &current).map_err(PyErr::from)?;
                    if let Err(error) = callback.call1((argument,)) {
                        token.cancel();
                        interrupted = Some(error);
                    }
                    last = Some(current);
                }
            }
            if finished {
                break;
            }
            if interrupted.is_none()
                && let Err(error) = py.check_signals()
            {
                token.cancel();
                interrupted = Some(error);
            }
            if user
                .as_ref()
                .is_some_and(wayfarer::CancelToken::is_cancelled)
            {
                token.cancel();
            }
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) && !token.is_cancelled()
            {
                token.cancel();
                timed_out = true;
            }
        }
        let result = py.detach(|| job.wait());
        if let Some(error) = interrupted {
            if result.is_ok() {
                let _ = std::fs::remove_file(&output);
            }
            return Err(CallError::Python(error));
        }
        let report = match result {
            Ok(report) => report,
            Err(Error::Cancelled) if timed_out => {
                return Err(Failure::route(&RouteError::Cancelled {
                    deadline_exceeded: true,
                })
                .into());
            }
            Err(error) => return Err(Failure::terrain(&error).into()),
        };
        Ok(json!({
            "file": output.display().to_string(),
            "blocks": report.blocks,
            "posts": report.posts,
            "heightsByTier": report.heights_by_tier,
            "postsWithoutHeight": report.posts_without_height,
            "steepFromLaterTier": report.steep_from_later_tier,
            "postsWithCover": report.posts_with_cover,
            "postsWithConfidentCover": report.posts_with_confident_cover,
            "postsWithOsmCover": report.posts_with_osm_cover,
            "postsWithLines": report.posts_with_lines,
            "osm": report.osm.as_ref().map(|osm| json!({
                "areas": osm.areas,
                "multipolygons": osm.multipolygons,
                "ringsJoined": osm.rings_joined,
                "ringsDropped": osm.rings_dropped,
                "lines": osm.lines,
            })),
            "tilesDecoded": report.tiles_decoded,
            "cachePeakBytes": report.cache_peak_bytes,
            "fileBytes": report.file_bytes,
            "terrainHash": wayfarer_terrain::hex(&report.terrain_hash),
            "seconds": report.seconds,
        }))
    })();
    match outcome {
        Ok(value) => to_python(py, &value),
        Err(error) => Err(error.into_py_err(py)),
    }
}
