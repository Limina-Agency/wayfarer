//! Travel-time rasters: minutes to the nearest facility for every cell of a
//! grid, over the road network and the ground between the roads.
//!
//! A [`TravelTimeRasterRequest`] names facilities (health posts, staging
//! areas, a last known position), a profile, a cut-off and a grid on the
//! global arc-second lattice. [`RoutingEngine::travel_time_raster`] runs one
//! fastest-time expansion from every facility at once (forward, or towards
//! them with [`RouteIsochroneDirection::Reverse`]), keeps every road stretch
//! it reaches with the network time along it, and gives each cell
//!
//! ```text
//! time(cell) = min over reached road points p of (network time at p + off-road leg cell → p)
//! ```
//!
//! The off-road leg is walked, whatever the network profile: by default at
//! the built-in pace model's flat moving speed, times the costed access
//! leg's walking factor (2), so about 1.9 km/h across open ground, in a
//! straight line. With a terrain ([`RoutingEngine::travel_time_raster_on_terrain`],
//! feature `terrain`) the leg is priced over an incident surface instead (see
//! `docs/travel-time-rasters.md`).
//!
//! The minimum over a road stretch is taken in closed form, so a cell joins
//! the road at its best point, not only at the nearest one. Cells beyond the
//! cut-off, or farther than [`RasterOffRoadOptions::max_distance_m`] from
//! every reached road, are nodata.
//!
//! Rows are computed in parallel and handed to a [`RasterSink`] in order,
//! north to south, so a raster of any size is streamed: [`GeoTiffWriter`]
//! writes a GeoTIFF as the rows come, and [`RasterBuffer`] keeps them in
//! memory. The values use only `+ - * / sqrt`, `libm` and integer lattice
//! positions, so the same request gives the same bytes on every platform and
//! thread count.
//!
//! ```no_run
//! use wayfarer::raster::{GeoTiffWriter, RasterFacility, RasterGrid, TravelTimeRasterRequest};
//! use wayfarer::{GeoPoint, MobilityProfile, RoutingEngine};
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let engine = RoutingEngine::open("malopolskie.mrt".as_ref())?;
//! let request = TravelTimeRasterRequest::new(
//!     vec![
//!         RasterFacility::new(GeoPoint::new(50.0614, 19.9366)),
//!         RasterFacility::new(GeoPoint::new(49.9842, 20.0544)),
//!     ],
//!     MobilityProfile::Wheeled,
//!     3_600.0,
//!     RasterGrid::new([19.7, 49.9, 20.3, 50.2], 3.0),
//! );
//! let file = std::fs::File::create("access.tif")?;
//! let mut writer = GeoTiffWriter::new(std::io::BufWriter::new(file));
//! let summary = engine.travel_time_raster(request, &mut writer)?;
//! println!("{} of {} cells reached", summary.reached_cells, summary.cells);
//! # Ok(())
//! # }
//! ```

use std::io;
use std::time::Instant;

use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::correlator::Correlator;
use crate::isochrone::{OriginCandidates, access_role, origin_candidates, origin_fallbacks};
use crate::limits::{MAX_RASTER_CELLS, MAX_RASTER_FACILITIES};
use crate::package::search::analysis::IsochroneOutcome;
use crate::search::RoutingEngine;
use crate::trip::{
    apply_query_overlays, invalid_point, validate_query_options, validate_query_overlays,
};
use crate::types::{
    CorrelatedLocation, CorrelationPolicy, GeoPoint, MobilityProfile, RouteError,
    RouteIsochroneContour, RouteIsochroneDirection, RouteIsochroneMetric, RouteIsochroneOrder,
    RouteIsochroneOrigin, RouteIsochroneRequest, RouteOptions,
};

pub mod geotiff;
mod index;
#[cfg(feature = "terrain")]
mod terrain;

pub use geotiff::{GeoTiffCompression, GeoTiffWriter};

use index::{Frame, PieceIndex};

/// Lattice ticks per arc-second (the terrain lattice's, `wayfarer_layer`).
pub const TICKS_PER_ARCSEC: i64 = 120;
/// Lattice ticks per degree.
pub const TICKS_PER_DEG: i64 = 3_600 * TICKS_PER_ARCSEC;
/// The nodata value of a Float32 raster.
pub const RASTER_NODATA_F32: f32 = -9_999.0;
/// The nodata value of a UInt32 raster (a facility band alone).
pub const RASTER_NODATA_U32: u32 = u32::MAX;
/// The largest facility id: every id is exact in a Float32 band.
pub const RASTER_MAX_FACILITY_ID: u32 = 1 << 24;
/// The longest cut-off, seconds (one day).
pub const RASTER_MAX_TIME_S: f64 = 86_400.0;
/// The largest cell, arc-seconds (one degree).
pub const RASTER_MAX_CELL_ARCSEC: f64 = 3_600.0;
/// The default farthest off-road leg, metres.
pub const RASTER_DEFAULT_MAX_OFF_ROAD_M: f64 = 10_000.0;
/// The farthest off-road leg a request may allow, metres.
pub const RASTER_MAX_OFF_ROAD_M: f64 = 50_000.0;
/// The default factor on the off-road leg's time: the costed access leg's
/// walking factor ([`wayfarer_costing::ACCESS_COST_FACTOR_WALKING`]).
pub const RASTER_DEFAULT_OFF_ROAD_FACTOR: f64 = wayfarer_costing::ACCESS_COST_FACTOR_WALKING;

/// A travel-time raster: see the [module docs](self).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct TravelTimeRasterRequest {
    /// Where travel starts (or, in reverse, ends): 1 to
    /// [`MAX_RASTER_FACILITIES`]. Each snaps to its nearest road as an
    /// isochrone origin does.
    pub facilities: Vec<RasterFacility>,
    /// The profile on the road network. The off-road leg is always walked.
    pub profile: MobilityProfile,
    /// The cut-off, seconds: cells farther in time are nodata. Above 0 and
    /// at most [`RASTER_MAX_TIME_S`].
    pub max_time_s: f64,
    /// The cells.
    pub grid: RasterGrid,
    /// `reverse` measures travel to the nearest facility ("how long to get
    /// to a clinic") instead of from it ("how soon can a team be there"):
    /// the off-road leg is walked to the road, then the road travelled to
    /// the facility, along one-way streets as a route there would go.
    #[serde(default, skip_serializing_if = "is_forward")]
    pub direction: RouteIsochroneDirection,
    /// The bands, in order, each once: by default the time alone.
    #[serde(default = "default_bands")]
    pub bands: Vec<RasterBand>,
    /// The unit of the time band (minutes by default).
    #[serde(default, skip_serializing_if = "RasterTimeUnit::is_minutes")]
    pub time_unit: RasterTimeUnit,
    /// How the off-road leg is priced.
    #[serde(default)]
    pub off_road: RasterOffRoadOptions,
    /// Costing, SAR and access options, as an isochrone takes them.
    /// `offNetwork` prices each facility's own stretch to its road.
    #[serde(default)]
    pub options: RouteOptions,
    /// Closures and other overlays, applied as an isochrone applies them.
    /// An overlay that closes part of an edge leaves the rest of that edge
    /// timed as if it were whole (approximate within one edge).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overlays: Vec<crate::RouteOverlay>,
    /// The time overlay windows and conditional restrictions are evaluated
    /// at (UTC ms), as on an isochrone request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub departure_at_ms: Option<i64>,
    /// Fails the request with `request_too_large` when the grid has more
    /// cells (at most [`MAX_RASTER_CELLS`], the default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_cells: Option<usize>,
    /// The network search's budget of visited edges, as an isochrone's
    /// `maxExpansionEdgeCount`; the summary says when it truncated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_expansion_edge_count: Option<usize>,
}

fn is_forward(direction: &RouteIsochroneDirection) -> bool {
    *direction == RouteIsochroneDirection::Forward
}

fn default_bands() -> Vec<RasterBand> {
    vec![RasterBand::Time]
}

impl TravelTimeRasterRequest {
    /// A forward request for the time band in minutes, with default options.
    pub fn new(
        facilities: Vec<RasterFacility>,
        profile: MobilityProfile,
        max_time_s: f64,
        grid: RasterGrid,
    ) -> Self {
        Self {
            facilities,
            profile,
            max_time_s,
            grid,
            direction: RouteIsochroneDirection::Forward,
            bands: default_bands(),
            time_unit: RasterTimeUnit::Minutes,
            off_road: RasterOffRoadOptions::default(),
            options: RouteOptions::default(),
            overlays: Vec::new(),
            departure_at_ms: None,
            max_cells: None,
            max_expansion_edge_count: None,
        }
    }

    pub fn with_direction(mut self, direction: RouteIsochroneDirection) -> Self {
        self.direction = direction;
        self
    }

    pub fn with_bands(mut self, bands: Vec<RasterBand>) -> Self {
        self.bands = bands;
        self
    }

    pub fn with_time_unit(mut self, time_unit: RasterTimeUnit) -> Self {
        self.time_unit = time_unit;
        self
    }

    pub fn with_off_road(mut self, off_road: RasterOffRoadOptions) -> Self {
        self.off_road = off_road;
        self
    }

    pub fn with_options(mut self, options: RouteOptions) -> Self {
        self.options = options;
        self
    }

    pub fn with_overlay(mut self, overlay: crate::RouteOverlay) -> Self {
        self.overlays.push(overlay);
        self
    }

    pub fn with_departure_at_ms(mut self, departure_at_ms: i64) -> Self {
        self.departure_at_ms = Some(departure_at_ms);
        self
    }

    pub fn with_max_cells(mut self, max_cells: usize) -> Self {
        self.max_cells = Some(max_cells);
        self
    }

    pub fn with_max_expansion_edge_count(mut self, count: usize) -> Self {
        self.max_expansion_edge_count = Some(count);
        self
    }
}

/// One facility.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RasterFacility {
    pub point: GeoPoint,
    /// What the facility band holds where this facility is the nearest: at
    /// most [`RASTER_MAX_FACILITY_ID`]. By default its index in
    /// `facilities`, from 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u32>,
}

impl RasterFacility {
    pub fn new(point: GeoPoint) -> Self {
        Self { point, id: None }
    }

    pub fn with_id(mut self, id: u32) -> Self {
        self.id = Some(id);
        self
    }
}

/// The raster's cells: square in degrees, on the global lattice of
/// `cellArcSeconds` anchored at 0° N, 0° E, in WGS 84 (EPSG:4326).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RasterGrid {
    /// The area, `[minLng, minLat, maxLng, maxLat]` in degrees. The raster
    /// covers it with whole cells: each side moves out to the next cell
    /// edge on the lattice.
    pub bbox: [f64; 4],
    /// The cell size, arc-seconds: a whole number of 1/120″ (the terrain
    /// lattice's tick), at most [`RASTER_MAX_CELL_ARCSEC`]. 1″ is about
    /// 31 m north-south, 3″ about 93 m.
    pub cell_arc_seconds: f64,
}

impl RasterGrid {
    pub fn new(bbox: [f64; 4], cell_arc_seconds: f64) -> Self {
        Self {
            bbox,
            cell_arc_seconds,
        }
    }
}

/// A band of the raster.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RasterBand {
    /// Travel time to (or from) the nearest facility, in the request's
    /// `timeUnit`.
    Time,
    /// Straight-line distance from the cell's centre to the nearest road
    /// the search reached and a walker may join, metres (nodata beyond
    /// `offRoad.maxDistanceM`).
    RoadDistance,
    /// The id of the facility with the least time (an allocation raster).
    Facility,
}

impl RasterBand {
    /// The band's description, as written into the GeoTIFF.
    pub fn description(self, unit: RasterTimeUnit) -> &'static str {
        match (self, unit) {
            (Self::Time, RasterTimeUnit::Minutes) => "travel time (minutes)",
            (Self::Time, RasterTimeUnit::Seconds) => "travel time (seconds)",
            (Self::RoadDistance, _) => "distance to the nearest road (metres)",
            (Self::Facility, _) => "nearest facility id",
        }
    }

    /// The band's unit, as written into the GeoTIFF.
    pub fn unit(self, unit: RasterTimeUnit) -> &'static str {
        match (self, unit) {
            (Self::Time, RasterTimeUnit::Minutes) => "min",
            (Self::Time, RasterTimeUnit::Seconds) => "s",
            (Self::RoadDistance, _) => "m",
            (Self::Facility, _) => "",
        }
    }
}

/// The unit of the time band.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RasterTimeUnit {
    #[default]
    Minutes,
    Seconds,
}

impl RasterTimeUnit {
    fn is_minutes(&self) -> bool {
        *self == Self::Minutes
    }

    fn per_second(self) -> f64 {
        match self {
            Self::Minutes => 1.0 / 60.0,
            Self::Seconds => 1.0,
        }
    }
}

/// How the off-road leg is priced. Every field is optional.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase", default)]
pub struct RasterOffRoadOptions {
    /// Walking speed across open ground, m/s, above 0 and at most 10. By
    /// default the built-in pace model's flat moving speed (1.041 m/s,
    /// `wayfarer_costing::pace`); a team with its own calibration passes its
    /// `flatSpeedMmS / 1000`. Ignored on a terrain, which has its own.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pace_mps: Option<f64>,
    /// Multiplies the straight-line leg's time, 1 to 100: open ground is
    /// slower than its straight line at a path pace (detours, vegetation,
    /// slope). By default 2, the costed access leg's walking factor
    /// (FEAT-X1). Ignored on a terrain.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_factor: Option<f64>,
    /// The farthest a cell may be from the road it joins, metres, straight
    /// line: above 0 and at most [`RASTER_MAX_OFF_ROAD_M`], by default
    /// [`RASTER_DEFAULT_MAX_OFF_ROAD_M`]. On a terrain it bounds the roads
    /// that seed the surface search.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_distance_m: Option<f64>,
}

impl RasterOffRoadOptions {
    fn resolve(&self) -> (f64, f64, f64) {
        let pace = self
            .pace_mps
            .unwrap_or(f64::from(wayfarer_costing::pace::DEFAULT_FLAT_SPEED_MM_S) / 1_000.0);
        let factor = self.time_factor.unwrap_or(RASTER_DEFAULT_OFF_ROAD_FACTOR);
        let max = self.max_distance_m.unwrap_or(RASTER_DEFAULT_MAX_OFF_ROAD_M);
        (pace, factor, max)
    }
}

/// How the off-road leg was priced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RasterOffRoadModel {
    /// A straight line at `paceMps / timeFactor`.
    StraightLine,
    /// A least-cost search over an incident surface, seeded from the roads.
    Terrain,
}

/// The off-road pricing as applied.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RasterOffRoadApplied {
    pub model: RasterOffRoadModel,
    pub pace_mps: f64,
    pub time_factor: f64,
    pub max_distance_m: f64,
    /// On a terrain: the surface's content hash.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface_hash: Option<String>,
    /// On a terrain: cells outside the surface, priced by the straight line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub straight_line_cells: Option<u64>,
}

/// The sample type of a raster.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum RasterSampleFormat {
    /// Every band as a 32-bit float (facility ids are exact up to
    /// [`RASTER_MAX_FACILITY_ID`]); nodata [`RASTER_NODATA_F32`].
    Float32,
    /// The facility band alone, as 32-bit unsigned integers; nodata
    /// [`RASTER_NODATA_U32`].
    UInt32,
}

/// The shape and georeferencing of a raster, given to a [`RasterSink`]
/// before its first row.
#[derive(Debug, Clone, PartialEq)]
pub struct RasterLayout {
    pub width: u32,
    pub height: u32,
    /// The west edge of the first column, in lattice ticks
    /// ([`TICKS_PER_DEG`] per degree).
    pub west_ticks: i64,
    /// The north edge of the first row, in lattice ticks.
    pub north_ticks: i64,
    /// The cell size, in lattice ticks.
    pub cell_ticks: i64,
    pub bands: Vec<RasterBand>,
    pub time_unit: RasterTimeUnit,
    pub sample_format: RasterSampleFormat,
    /// Dataset metadata (name, value) for the file: the request's profile,
    /// direction, cut-off and off-road model.
    pub metadata: Vec<(String, String)>,
}

impl RasterLayout {
    /// The cell size in degrees.
    pub fn cell_deg(&self) -> f64 {
        self.cell_ticks as f64 / TICKS_PER_DEG as f64
    }

    /// The west edge in degrees.
    pub fn west_deg(&self) -> f64 {
        self.west_ticks as f64 / TICKS_PER_DEG as f64
    }

    /// The north edge in degrees.
    pub fn north_deg(&self) -> f64 {
        self.north_ticks as f64 / TICKS_PER_DEG as f64
    }

    /// `[minLng, minLat, maxLng, maxLat]` of the cells, degrees.
    pub fn bbox(&self) -> [f64; 4] {
        let deg = |ticks: i64| ticks as f64 / TICKS_PER_DEG as f64;
        [
            deg(self.west_ticks),
            deg(self.north_ticks - self.height as i64 * self.cell_ticks),
            deg(self.west_ticks + self.width as i64 * self.cell_ticks),
            deg(self.north_ticks),
        ]
    }

    /// The nodata value, as the file states it.
    pub fn nodata(&self) -> f64 {
        match self.sample_format {
            RasterSampleFormat::Float32 => f64::from(RASTER_NODATA_F32),
            RasterSampleFormat::UInt32 => f64::from(RASTER_NODATA_U32),
        }
    }

    /// The centre of cell (`row`, `col`): latitude and longitude, degrees.
    pub fn centre(&self, row: u32, col: u32) -> (f64, f64) {
        let two_deg = (2 * TICKS_PER_DEG) as f64;
        (
            (2 * self.north_ticks - (2 * i64::from(row) + 1) * self.cell_ticks) as f64 / two_deg,
            (2 * self.west_ticks + (2 * i64::from(col) + 1) * self.cell_ticks) as f64 / two_deg,
        )
    }
}

/// One row of samples, pixel-interleaved: for each cell from west to east,
/// one value per band in the layout's band order.
#[derive(Debug, Clone, PartialEq)]
pub enum RasterSamples {
    Float32(Vec<f32>),
    UInt32(Vec<u32>),
}

impl RasterSamples {
    pub fn len(&self) -> usize {
        match self {
            Self::Float32(values) => values.len(),
            Self::UInt32(values) => values.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Where a raster's rows go, in order from north to south.
pub trait RasterSink {
    /// Called once, before the first row.
    fn begin(&mut self, layout: &RasterLayout) -> io::Result<()>;
    /// Row `row` (0 is the northernmost).
    fn write_row(&mut self, row: u32, samples: &RasterSamples) -> io::Result<()>;
    /// Called once, after the last row.
    fn finish(&mut self) -> io::Result<()>;
}

/// A [`RasterSink`] that keeps the whole raster in memory.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RasterBuffer {
    pub layout: Option<RasterLayout>,
    /// Every row in order, pixel-interleaved.
    pub samples: Option<RasterSamples>,
}

impl RasterBuffer {
    pub fn new() -> Self {
        Self::default()
    }

    /// The value of band `band` (an index into the layout's bands) at
    /// (`row`, `col`), as a float; `None` for nodata.
    pub fn value(&self, row: u32, col: u32, band: usize) -> Option<f64> {
        let layout = self.layout.as_ref()?;
        let at = (row as usize * layout.width as usize + col as usize) * layout.bands.len() + band;
        match self.samples.as_ref()? {
            RasterSamples::Float32(values) => {
                let value = *values.get(at)?;
                (value != RASTER_NODATA_F32).then_some(f64::from(value))
            }
            RasterSamples::UInt32(values) => {
                let value = *values.get(at)?;
                (value != RASTER_NODATA_U32).then_some(f64::from(value))
            }
        }
    }
}

impl RasterSink for RasterBuffer {
    fn begin(&mut self, layout: &RasterLayout) -> io::Result<()> {
        self.layout = Some(layout.clone());
        self.samples = Some(match layout.sample_format {
            RasterSampleFormat::Float32 => RasterSamples::Float32(Vec::new()),
            RasterSampleFormat::UInt32 => RasterSamples::UInt32(Vec::new()),
        });
        Ok(())
    }

    fn write_row(&mut self, _row: u32, samples: &RasterSamples) -> io::Result<()> {
        match (self.samples.as_mut(), samples) {
            (Some(RasterSamples::Float32(all)), RasterSamples::Float32(row)) => {
                all.extend_from_slice(row)
            }
            (Some(RasterSamples::UInt32(all)), RasterSamples::UInt32(row)) => {
                all.extend_from_slice(row)
            }
            _ => return Err(io::Error::other("row of another sample format")),
        }
        Ok(())
    }

    fn finish(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Milliseconds spent in each step.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RasterTimings {
    /// Snapping the facilities and the network search.
    pub search_ms: f64,
    /// Cutting reached roads into timed pieces and indexing them.
    pub index_ms: f64,
    /// The surface search, on a terrain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terrain_ms: Option<f64>,
    /// Computing and writing the rows.
    pub cells_ms: f64,
    pub total_ms: f64,
}

/// What a travel-time raster computed. The rows went to the sink.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct TravelTimeRasterSummary {
    pub width: u32,
    pub height: u32,
    pub cell_arc_seconds: f64,
    /// `[minLng, minLat, maxLng, maxLat]` of the cells (the request's box
    /// moved out to the lattice), degrees.
    pub bbox: [f64; 4],
    pub bands: Vec<RasterBand>,
    pub time_unit: RasterTimeUnit,
    pub sample_format: RasterSampleFormat,
    pub nodata: f64,
    pub cells: u64,
    /// Cells with a time within the cut-off.
    pub reached_cells: u64,
    /// Where each facility snapped, in order.
    pub facilities: Vec<CorrelatedLocation>,
    pub off_road: RasterOffRoadApplied,
    /// Directed edges the search reached within the cut-off.
    pub reached_edge_count: usize,
    pub visited_edge_count: usize,
    /// Timed road pieces (shape segments) cells could join.
    pub road_piece_count: usize,
    /// The search stopped at `maxExpansionEdgeCount`: some roads within the
    /// cut-off are missing, and cells near them read too long or nodata.
    pub truncated: bool,
    pub timings: RasterTimings,
}

/// Why a travel-time raster failed.
#[derive(Debug, thiserror::Error)]
pub enum RasterError {
    /// The request was refused or its search failed (`invalid_request`,
    /// `no_candidate`, `cancelled`, …).
    #[error(transparent)]
    Route(#[from] RouteError),
    /// The sink could not take a row.
    #[error("raster output: {0}")]
    Output(#[from] io::Error),
    /// The terrain could not be read for this request.
    #[error("terrain: {0}")]
    Terrain(String),
}

/// The cells of a valid grid, on the lattice.
#[derive(Debug, Clone, Copy)]
pub(crate) struct GridSpec {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) west_ticks: i64,
    pub(crate) north_ticks: i64,
    pub(crate) cell_ticks: i64,
}

/// `InvalidRequest` or `RequestTooLarge` for a request out of bounds; the
/// cells of its grid otherwise.
pub(crate) fn validate(request: &TravelTimeRasterRequest) -> Result<GridSpec, RouteError> {
    let invalid = |reason| Err(RouteError::InvalidRequest { reason });
    if request.facilities.is_empty() {
        return invalid("raster facilities");
    }
    if request.facilities.len() > MAX_RASTER_FACILITIES {
        return Err(RouteError::RequestTooLarge {
            what: "raster facilities",
        });
    }
    if request.facilities.iter().any(|facility| {
        invalid_point(facility.point) || facility.id.is_some_and(|id| id > RASTER_MAX_FACILITY_ID)
    }) {
        return invalid("raster facility");
    }
    if !(request.max_time_s.is_finite()
        && request.max_time_s > 0.0
        && request.max_time_s <= RASTER_MAX_TIME_S)
    {
        return invalid("raster max_time_s");
    }
    if request.bands.is_empty()
        || request
            .bands
            .iter()
            .enumerate()
            .any(|(index, band)| request.bands[..index].contains(band))
    {
        return invalid("raster bands");
    }
    let off_road = &request.off_road;
    let within = |value: Option<f64>, least_exclusive: f64, most: f64| {
        value.is_none_or(|value| value.is_finite() && value > least_exclusive && value <= most)
    };
    if !within(off_road.pace_mps, 0.0, 10.0)
        || !off_road
            .time_factor
            .is_none_or(|factor| factor.is_finite() && (1.0..=100.0).contains(&factor))
        || !within(off_road.max_distance_m, 0.0, RASTER_MAX_OFF_ROAD_M)
    {
        return invalid("raster off_road");
    }
    let grid = grid_spec(&request.grid)?;
    let cells = u64::from(grid.width) * u64::from(grid.height);
    let limit = request
        .max_cells
        .unwrap_or(MAX_RASTER_CELLS)
        .min(MAX_RASTER_CELLS);
    if cells > limit as u64 {
        return Err(RouteError::RequestTooLarge {
            what: "raster cells",
        });
    }
    validate_query_overlays(&request.overlays)?;
    validate_query_options(&request.options)?;
    Ok(grid)
}

/// The lattice cells covering a grid's box.
fn grid_spec(grid: &RasterGrid) -> Result<GridSpec, RouteError> {
    let invalid = |reason| Err(RouteError::InvalidRequest { reason });
    let size = grid.cell_arc_seconds;
    if !(size.is_finite() && size > 0.0 && size <= RASTER_MAX_CELL_ARCSEC) {
        return invalid("raster cell_arc_seconds");
    }
    let ticks = size * TICKS_PER_ARCSEC as f64;
    let cell_ticks = ticks.round();
    if cell_ticks < 1.0 || (ticks - cell_ticks).abs() > 1e-6 {
        return invalid("raster cell_arc_seconds must be a whole number of 1/120 arc-seconds");
    }
    let cell_ticks = cell_ticks as i64;
    let [min_lng, min_lat, max_lng, max_lat] = grid.bbox;
    if !grid.bbox.iter().all(|value| value.is_finite())
        || !(-180.0..=180.0).contains(&min_lng)
        || !(-180.0..=180.0).contains(&max_lng)
        || !(-90.0..=90.0).contains(&min_lat)
        || !(-90.0..=90.0).contains(&max_lat)
        || min_lng >= max_lng
        || min_lat >= max_lat
    {
        return invalid("raster bbox");
    }
    // Each side moves out to the next cell edge; a side already on one
    // (up to the rounding of its decimal degrees) stays.
    let cells = |deg: f64| deg * TICKS_PER_DEG as f64 / cell_ticks as f64;
    let floor_cell = |deg: f64| (cells(deg) + 1e-9).floor() as i64;
    let ceil_cell = |deg: f64| (cells(deg) - 1e-9).ceil() as i64;
    let (west, east) = (floor_cell(min_lng), ceil_cell(max_lng));
    let (south, north) = (floor_cell(min_lat), ceil_cell(max_lat));
    let (width, height) = (east - west, north - south);
    if width <= 0 || height <= 0 {
        return invalid("raster bbox");
    }
    if width as u64 * height as u64 > MAX_RASTER_CELLS as u64 || width > u32::MAX as i64 {
        return Err(RouteError::RequestTooLarge {
            what: "raster cells",
        });
    }
    Ok(GridSpec {
        width: width as u32,
        height: height as u32,
        west_ticks: west * cell_ticks,
        north_ticks: north * cell_ticks,
        cell_ticks,
    })
}

/// The off-road pricing of one request, resolved.
#[derive(Debug, Clone, Copy)]
pub(crate) struct OffRoad {
    /// Seconds per metre of straight-line leg.
    pub(crate) s_per_m: f64,
    /// The farthest leg, metres.
    pub(crate) max_m: f64,
}

/// What `RoutingEngine::raster_on` prices the off-road leg with.
pub(crate) enum Ground<'a> {
    Straight,
    #[cfg(feature = "terrain")]
    Terrain(&'a crate::portals::TerrainPricer),
    #[cfg(not(feature = "terrain"))]
    #[allow(dead_code)]
    Never(std::marker::PhantomData<&'a ()>),
}

impl RoutingEngine {
    /// A travel-time raster (see the [module docs](self)), its rows written
    /// to `sink` from north to south. Fails before the first row for an
    /// invalid request, an unsnappable facility or a cancelled search, and
    /// at any row for a cancelled request or a sink error.
    pub fn travel_time_raster(
        &self,
        request: TravelTimeRasterRequest,
        sink: &mut dyn RasterSink,
    ) -> Result<TravelTimeRasterSummary, RasterError> {
        self.raster_on(request, Ground::Straight, sink)
    }

    /// [`Self::travel_time_raster`] with the off-road leg priced over the
    /// pricer's incident surface: one multi-source least-cost search over
    /// the surface's walker profile, seeded at every post a reached road
    /// crosses where a walker may leave it, at the road's network time plus
    /// the pricer's walker switch cost. Each cell reads the post nearest its
    /// centre. Cells outside the surface fall back to the straight line.
    #[cfg(feature = "terrain")]
    pub fn travel_time_raster_on_terrain(
        &self,
        request: TravelTimeRasterRequest,
        pricer: &crate::portals::TerrainPricer,
        sink: &mut dyn RasterSink,
    ) -> Result<TravelTimeRasterSummary, RasterError> {
        self.raster_on(request, Ground::Terrain(pricer), sink)
    }

    fn raster_on(
        &self,
        request: TravelTimeRasterRequest,
        ground: Ground<'_>,
        sink: &mut dyn RasterSink,
    ) -> Result<TravelTimeRasterSummary, RasterError> {
        let started = Instant::now();
        let grid = validate(&request)?;
        let mut isochrone = isochrone_request(&request);
        self.ready_for(&isochrone)?;
        self.validate_sar(&isochrone.options, isochrone.profile)?;
        apply_query_overlays(
            self,
            &isochrone.overlays,
            isochrone.profile,
            isochrone.departure_at_ms,
            &mut isochrone.options,
        )?;
        isochrone.options.cancellation.check()?;
        let cancellation = isochrone.options.cancellation.clone();

        // Snap every facility and search the network once.
        let policy = CorrelationPolicy::from(&isochrone.options);
        let correlator = Correlator::new(self.route_graph_view());
        let origins = origin_candidates(&isochrone, |point| {
            correlator
                .search_expanding(
                    point,
                    isochrone.profile,
                    access_role(&isochrone),
                    &policy,
                    &Default::default(),
                )
                .candidates
        })
        .map_err(|error| match error {
            RouteError::NoCandidate { .. } => RouteError::NoCandidate {
                endpoint: "facility",
            },
            other => other,
        })?;
        let outcomes = self.raster_outcomes(&isochrone, &origins)?;
        let search_ms = elapsed_ms(started);

        // Timed road pieces near the grid, indexed.
        let indexed = Instant::now();
        let (pace, factor, max_m) = request.off_road.resolve();
        let off_road = OffRoad {
            s_per_m: factor / pace,
            max_m,
        };
        let terrain_on = !matches!(ground, Ground::Straight);
        // Without a terrain no leg outlasts the cut-off.
        let reach_m = if terrain_on {
            max_m
        } else {
            max_m.min(request.max_time_s / off_road.s_per_m)
        };
        let frame = Frame::new(&grid, reach_m);
        let reverse = request.direction == RouteIsochroneDirection::Reverse;
        let view = self.route_graph_view();
        let mut reached_edges = rustc_hash::FxHashSet::default();
        let mut visited_edge_count = 0;
        let mut truncated = false;
        let mut pieces = Vec::new();
        for outcome in &outcomes {
            visited_edge_count += outcome.counters.visited_edge_count;
            truncated |= outcome.truncated;
            reached_edges.extend(outcome.reached.iter().map(|edge| edge.edge));
        }
        index::cut_pieces(
            view,
            &outcomes,
            reverse,
            request.max_time_s,
            &frame,
            &mut pieces,
        );
        let road_piece_count = pieces.len();
        let index = PieceIndex::new(pieces);
        let index_ms = elapsed_ms(indexed);

        let facility_ids = request
            .facilities
            .iter()
            .enumerate()
            .map(|(index, facility)| facility.id.unwrap_or(index as u32))
            .collect::<Vec<_>>();

        #[cfg(feature = "terrain")]
        let (field, terrain_ms) = match &ground {
            Ground::Terrain(pricer) => {
                let at = Instant::now();
                let field = terrain::Field::build(
                    pricer,
                    &index,
                    &frame,
                    reverse,
                    request.max_time_s,
                    &cancellation,
                )?;
                (Some(field), Some(elapsed_ms(at)))
            }
            _ => (None, None),
        };
        #[cfg(not(feature = "terrain"))]
        let terrain_ms = None;

        let layout = layout(&request, &grid, terrain_on);
        sink.begin(&layout)?;
        let cells_started = Instant::now();
        let context = RowContext {
            layout: &layout,
            index: &index,
            frame: &frame,
            off_road,
            max_time_s: request.max_time_s,
            per_second: request.time_unit.per_second(),
            facility_ids: &facility_ids,
            #[cfg(feature = "terrain")]
            field: field.as_ref(),
        };
        // Rows in parallel, a chunk at a time, written in order.
        let chunk_rows = (1 << 16) / (grid.width as usize).max(1);
        let chunk_rows = chunk_rows.clamp(1, 256) as u32;
        let mut reached_cells = 0u64;
        let mut straight_line_cells = 0u64;
        let mut row = 0u32;
        while row < grid.height {
            cancellation.check()?;
            let end = (row + chunk_rows).min(grid.height);
            let rows = (row..end)
                .into_par_iter()
                .map(|row| context.row(row))
                .collect::<Vec<_>>();
            for (offset, computed) in rows.into_iter().enumerate() {
                reached_cells += computed.reached;
                straight_line_cells += computed.straight_line;
                sink.write_row(row + offset as u32, &computed.samples)?;
            }
            row = end;
        }
        sink.finish()?;
        let cells_ms = elapsed_ms(cells_started);

        let mut facilities = origins.snapped.clone();
        facilities.truncate(request.facilities.len());
        #[cfg(feature = "terrain")]
        let surface_hash = match &ground {
            Ground::Terrain(pricer) => {
                Some(wayfarer_terrain::hex(&pricer.surface().content_hash()))
            }
            _ => None,
        };
        #[cfg(not(feature = "terrain"))]
        let surface_hash = None;
        Ok(TravelTimeRasterSummary {
            width: grid.width,
            height: grid.height,
            cell_arc_seconds: grid.cell_ticks as f64 / TICKS_PER_ARCSEC as f64,
            bbox: layout.bbox(),
            bands: request.bands.clone(),
            time_unit: request.time_unit,
            sample_format: layout.sample_format,
            nodata: layout.nodata(),
            cells: u64::from(grid.width) * u64::from(grid.height),
            reached_cells,
            facilities,
            off_road: RasterOffRoadApplied {
                model: if terrain_on {
                    RasterOffRoadModel::Terrain
                } else {
                    RasterOffRoadModel::StraightLine
                },
                pace_mps: pace,
                time_factor: factor,
                max_distance_m: max_m,
                straight_line_cells: terrain_on.then_some(straight_line_cells),
                surface_hash,
            },
            reached_edge_count: reached_edges.len(),
            visited_edge_count,
            road_piece_count,
            truncated,
            timings: RasterTimings {
                search_ms,
                index_ms,
                terrain_ms,
                cells_ms,
                total_ms: elapsed_ms(started),
            },
        })
    }

    /// The fastest-time search of a raster's facilities: one search, or on
    /// a package that confines destination-only roads, the strict search of
    /// the facilities that can leave and the relaxed search of each one a
    /// destination-only road traps (as a multi-origin isochrone).
    fn raster_outcomes(
        &self,
        request: &RouteIsochroneRequest,
        origins: &OriginCandidates,
    ) -> Result<Vec<IsochroneOutcome>, RouteError> {
        if !self
            .package()
            .confines_destination_only(&request.options, request.profile)
        {
            return Ok(vec![
                self.isochrone_outcome_with(request, origins, true, None, true)?,
            ]);
        }
        let view = self.route_graph_view().routing_package().view();
        let mut pass = |set: &[usize], allow_destination_only: bool, budget: Option<usize>| {
            let outcome = self.isochrone_outcome_with(
                request,
                &origins.only(set),
                allow_destination_only,
                budget,
                true,
            )?;
            let reach = crate::isochrone::outcome_reach(
                outcome.reached.iter().map(|edge| {
                    (
                        view.edge_id(edge.edge as usize),
                        edge.cost,
                        edge.duration_s,
                        edge.distance_m,
                    )
                }),
                request,
            );
            Ok((reach, outcome))
        };
        let (strict, relaxed) = origin_fallbacks(origins.snapped.len(), &mut pass)?;
        Ok(strict.into_iter().chain(relaxed).collect())
    }
}

/// The isochrone a raster searches: every facility an origin, ordered by
/// time, one time contour at the cut-off.
fn isochrone_request(request: &TravelTimeRasterRequest) -> RouteIsochroneRequest {
    let mut isochrone = RouteIsochroneRequest::new(
        request.facilities[0].point,
        request.profile,
        vec![RouteIsochroneContour {
            contour: request.max_time_s,
            metric: RouteIsochroneMetric::TimeSeconds,
        }],
    );
    isochrone.origins = request.facilities[1..]
        .iter()
        .map(|facility| RouteIsochroneOrigin::new(facility.point))
        .collect();
    isochrone.options = request.options.clone();
    isochrone.overlays = request.overlays.clone();
    isochrone.departure_at_ms = request.departure_at_ms;
    isochrone.order = RouteIsochroneOrder::Time;
    isochrone.direction = request.direction;
    isochrone.max_expansion_edge_count = request.max_expansion_edge_count;
    isochrone
}

fn layout(request: &TravelTimeRasterRequest, grid: &GridSpec, terrain: bool) -> RasterLayout {
    let sample_format = if request.bands == [RasterBand::Facility] {
        RasterSampleFormat::UInt32
    } else {
        RasterSampleFormat::Float32
    };
    let mut metadata = vec![
        ("WAYFARER_PROFILE".to_string(), json_name(&request.profile)),
        (
            "WAYFARER_DIRECTION".to_string(),
            json_name(&request.direction),
        ),
        (
            "WAYFARER_MAX_TIME_S".to_string(),
            format!("{}", request.max_time_s),
        ),
        (
            "WAYFARER_FACILITIES".to_string(),
            request.facilities.len().to_string(),
        ),
        (
            "WAYFARER_OFF_ROAD".to_string(),
            if terrain { "terrain" } else { "straight_line" }.to_string(),
        ),
    ];
    metadata.sort();
    RasterLayout {
        width: grid.width,
        height: grid.height,
        west_ticks: grid.west_ticks,
        north_ticks: grid.north_ticks,
        cell_ticks: grid.cell_ticks,
        bands: request.bands.clone(),
        time_unit: request.time_unit,
        sample_format,
        metadata,
    }
}

/// The JSON name of an enum value, for the file's metadata.
fn json_name(value: &impl Serialize) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(name)) => name,
        Ok(other) => other.to_string(),
        Err(_) => String::new(),
    }
}

fn elapsed_ms(since: Instant) -> f64 {
    since.elapsed().as_secs_f64() * 1e3
}

/// One computed row.
struct Row {
    samples: RasterSamples,
    reached: u64,
    straight_line: u64,
}

/// What every row reads.
struct RowContext<'a> {
    layout: &'a RasterLayout,
    index: &'a PieceIndex,
    frame: &'a Frame,
    off_road: OffRoad,
    max_time_s: f64,
    per_second: f64,
    facility_ids: &'a [u32],
    #[cfg(feature = "terrain")]
    field: Option<&'a terrain::Field>,
}

impl RowContext<'_> {
    fn row(&self, row: u32) -> Row {
        let layout = self.layout;
        let bands = &layout.bands;
        let width = layout.width as usize;
        let mut floats = Vec::new();
        let mut ints = Vec::new();
        match layout.sample_format {
            RasterSampleFormat::Float32 => floats.reserve(width * bands.len()),
            RasterSampleFormat::UInt32 => ints.reserve(width * bands.len()),
        }
        let wants_time = bands
            .iter()
            .any(|band| matches!(band, RasterBand::Time | RasterBand::Facility));
        let wants_distance = bands.contains(&RasterBand::RoadDistance);
        let (lat, _) = layout.centre(row, 0);
        let local = self.frame.row(lat);
        let mut search = index::Search::default();
        let mut reached = 0;
        let mut straight_line = 0;
        for col in 0..layout.width {
            let (lat, lng) = layout.centre(row, col);
            let at = self.frame.point(lat, lng);
            let best = if wants_time {
                let terrain = self.terrain_time(lat, lng);
                match terrain {
                    Some(best) => best,
                    None => {
                        straight_line += 1;
                        self.index
                            .fastest(&mut search, &local, at, self.off_road, self.max_time_s)
                    }
                }
            } else {
                None
            };
            let best = best.filter(|(time_s, _)| *time_s <= self.max_time_s);
            if best.is_some() {
                reached += 1;
            }
            let distance = if wants_distance {
                self.index
                    .nearest(&mut search, &local, at, self.off_road.max_m)
            } else {
                None
            };
            for band in bands {
                match layout.sample_format {
                    RasterSampleFormat::Float32 => floats.push(match band {
                        RasterBand::Time => best.map_or(RASTER_NODATA_F32, |(time_s, _)| {
                            (time_s * self.per_second) as f32
                        }),
                        RasterBand::RoadDistance => {
                            distance.map_or(RASTER_NODATA_F32, |metres| metres as f32)
                        }
                        RasterBand::Facility => best.map_or(RASTER_NODATA_F32, |(_, facility)| {
                            self.facility_ids[facility as usize] as f32
                        }),
                    }),
                    RasterSampleFormat::UInt32 => {
                        ints.push(best.map_or(RASTER_NODATA_U32, |(_, facility)| {
                            self.facility_ids[facility as usize]
                        }))
                    }
                }
            }
        }
        Row {
            samples: match layout.sample_format {
                RasterSampleFormat::Float32 => RasterSamples::Float32(floats),
                RasterSampleFormat::UInt32 => RasterSamples::UInt32(ints),
            },
            reached,
            straight_line: if self.terrain_active() {
                straight_line
            } else {
                0
            },
        }
    }

    /// On a terrain, the cell's time and facility from the surface search:
    /// `Some(None)` where the surface does not reach it, `None` off the
    /// surface (and without a terrain).
    #[allow(clippy::option_option)]
    fn terrain_time(&self, lat: f64, lng: f64) -> Option<Option<(f64, u32)>> {
        #[cfg(feature = "terrain")]
        if let Some(field) = self.field {
            return field.sample(lat, lng);
        }
        let _ = (lat, lng);
        None
    }

    fn terrain_active(&self) -> bool {
        #[cfg(feature = "terrain")]
        if self.field.is_some() {
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests;
