//! Isochrone buckets drawn as polygons (FEAT-A1).
//!
//! Each bucket's reached roads are drawn on one square grid in a local
//! metric frame: a grid node's value is how far it lies beyond the walk-in
//! reach of the nearest reached road (negative within it), and marching
//! squares draws the rings where that value crosses zero. Edges the bucket
//! reaches in full reach `spread` off the road all along; on a boundary
//! fragment the reach shrinks to what remains of the contour at the
//! profile's off-road pace, down to nothing where the contour ends.
//!
//! The polygons are a pure function of the buckets (`edge_ids` and boundary
//! fragments), the package's road shapes and the options: the reference
//! oracle's buckets draw the same polygons. The builder uses only
//! `+ - * / sqrt` and `wayfarer_package::math` and integer grid indexes, and
//! a node's value is a minimum, which does not depend on the order roads are
//! drawn in, so the output is the same on every platform and with any number
//! of threads.
//!
//! [`roads`] reads the roads and tells which of them each bucket adds to a
//! smaller one, and [`field`] draws them.

mod field;
mod roads;

use std::sync::OnceLock;

use field::{Bits, Field};
use rayon::prelude::*;

use crate::GeoJsonMultiPolygon;
use crate::limits::MAX_ISOCHRONE_POLYGON_GRID_NODES;
use crate::package::SearchGraph;
use crate::types::{
    GeoPoint, MobilityProfile, RouteError, RouteIsochroneBucket, RouteIsochroneMetric,
    RouteIsochronePolygonOptions, RouteIsochroneRequest, RouteIsochroneResult,
};

/// The default grid spans the reached area's larger side in about this many
/// cells.
const DEFAULT_GRID_CELLS: f64 = 256.0;
/// The default cell size's bounds, in metres.
const DEFAULT_RESOLUTION_M: (f64, f64) = (10.0, 500.0);
/// The bounds of a requested cell size, in metres: crossings stay apart by
/// more than the 6-decimal rounding of the output can move them (see
/// [`CROSSING_MARGIN`]).
const RESOLUTION_M: (f64, f64) = (2.0, 10_000.0);
/// The most a requested spread may be, in metres.
const MAX_SPREAD_M: f64 = 10_000.0;
/// The default spread, in cells.
const DEFAULT_SPREAD_CELLS: f64 = 1.5;
/// The least spread, in cells: no point is farther than 0.71 of a cell
/// from a grid node, so every reached road reaches one.
const MIN_SPREAD_CELLS: f64 = 0.75;
/// How close to a grid node a ring may cross a grid edge, in cells. Two
/// crossings of different edges then lie at least 0.14 of a cell apart
/// (0.28 m at the least cell size), more than rounding to 6 decimals moves
/// two positions together (at most about 0.16 m), so rings that do not
/// touch on the grid do not touch in the output either.
const CROSSING_MARGIN: f64 = 0.1;
/// Rows of cells, and segments, one parallel task of [`rings`] takes at least.
const RING_ROWS: usize = 64;
const RING_SEGMENTS: usize = 4_096;
/// Mean earth radius of `wayfarer_package::haversine_m`, for the local frame.
const EARTH_RADIUS_M: f64 = 6_371_000.0;

/// `InvalidRequest` for polygon options out of range (see
/// [`RouteIsochronePolygonOptions`]).
pub(crate) fn validate(options: &RouteIsochronePolygonOptions) -> Result<(), RouteError> {
    let within = |value: Option<f64>, (least, most): (f64, f64)| {
        value.is_none_or(|value| value.is_finite() && (least..=most).contains(&value))
    };
    if within(options.resolution_m, RESOLUTION_M)
        && within(options.spread_m, (0.0, MAX_SPREAD_M))
        && within(options.denoise, (0.0, 1.0))
    {
        Ok(())
    } else {
        Err(RouteError::InvalidRequest {
            reason: "isochrone polygon options",
        })
    }
}

/// Draws every bucket of `result` as a polygon when the request asks for
/// polygons, and records the options as applied. Needs the buckets' edge
/// ids, so it runs before `include_edge_ids: false` drops them.
pub(crate) fn draw(
    view: SearchGraph<'_>,
    request: &RouteIsochroneRequest,
    result: &mut RouteIsochroneResult,
) {
    let Some(options) = &request.polygons else {
        return;
    };
    let applied = draw_buckets(view, request.profile, options, &mut result.buckets);
    result.polygons = Some(applied);
}

/// How far off a road a contour's walk-in reaches per unit of the metric
/// left: metres per second (or per unit of cost, which is close to seconds)
/// at the profile's off-road pace, one metre per metre for distance.
fn walk_rate(metric: RouteIsochroneMetric, profile: MobilityProfile) -> f64 {
    match metric {
        RouteIsochroneMetric::DistanceM => 1.0,
        RouteIsochroneMetric::Cost | RouteIsochroneMetric::TimeSeconds => {
            crate::costing::profile_off_road_speed_mps(profile)
        }
    }
}

/// Draws each bucket on one grid over everything the buckets reach and
/// returns the options as applied.
fn draw_buckets(
    view: SearchGraph<'_>,
    profile: MobilityProfile,
    options: &RouteIsochronePolygonOptions,
    buckets: &mut [RouteIsochroneBucket],
) -> RouteIsochronePolygonOptions {
    let denoise = options.denoise.unwrap_or(0.0);
    let (steps, bounds) = roads::plan(&view, &buckets.iter().collect::<Vec<_>>(), false);
    let Some(grid) = Grid::over(&bounds, options) else {
        for bucket in buckets.iter_mut() {
            bucket.polygon = Some(GeoJsonMultiPolygon::from_rings(&[]));
        }
        return RouteIsochronePolygonOptions {
            resolution_m: Some(options.resolution_m.unwrap_or(DEFAULT_RESOLUTION_M.0)),
            spread_m: Some(options.spread_m.unwrap_or(
                DEFAULT_SPREAD_CELLS * options.resolution_m.unwrap_or(DEFAULT_RESOLUTION_M.0),
            )),
            denoise: Some(denoise),
        };
    };
    // The edges drawn so far, and where a bucket's fragments must not stay
    // for the next, a copy to draw them on.
    let mut edges = Field::new(&grid, false);
    let mut copy = None;
    let mut steps = steps.into_iter().peekable();
    while let Some(mut step) = steps.next() {
        if !step.continues {
            edges.clear();
        }
        step.draw_edges(&view, &mut edges);
        let bucket = &mut buckets[step.bucket];
        let field = if steps.peek().is_some_and(|next| next.continues) {
            let copy = copy.get_or_insert_with(|| Field::new(&grid, false));
            copy.measure_from(&edges);
            copy
        } else {
            edges.measure();
            &mut edges
        };
        step.draw_fragments(field, bucket, walk_rate(bucket.metric, profile));
        let polygons = grid.polygons(field.values(), denoise);
        bucket.polygon = Some(GeoJsonMultiPolygon::from_rings(&polygons));
    }
    RouteIsochronePolygonOptions {
        resolution_m: Some(grid.cell),
        spread_m: Some(grid.spread),
        denoise: Some(denoise),
    }
}

/// One bucket's change between two runs of an isochrone, drawn on one grid
/// (see [`draw_differences`]): the area each run reaches, the area only the
/// first reaches (lost) and the area only the second reaches (gained).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct BucketDifference {
    pub(crate) area_before_m2: f64,
    pub(crate) area_after_m2: f64,
    pub(crate) lost: GeoJsonMultiPolygon,
    pub(crate) area_lost_m2: f64,
    pub(crate) gained: GeoJsonMultiPolygon,
    pub(crate) area_gained_m2: f64,
}

/// Draws each pair of buckets (`before[i]`, `after[i]`) on one grid over
/// everything either reaches, with the options' spread and denoise: the
/// first's field and the second's give, node by node, the region inside the
/// first and outside the second (the larger of the first's value and the
/// negated second's) and the reverse, and marching squares draws both as
/// [`draw_buckets`] draws a bucket. Areas are the polygons' on the grid's
/// metric frame, so `area_before - area_lost + area_gained` is
/// `area_after` up to the rings' interpolation. Returns the options as
/// applied with the differences.
pub(crate) fn draw_differences(
    view: SearchGraph<'_>,
    profile: MobilityProfile,
    options: &RouteIsochronePolygonOptions,
    before: &[RouteIsochroneBucket],
    after: &[RouteIsochroneBucket],
) -> (RouteIsochronePolygonOptions, Vec<BucketDifference>) {
    let denoise = options.denoise.unwrap_or(0.0);
    debug_assert_eq!(before.len(), after.len(), "one request's contours");
    let pairs: Vec<&RouteIsochroneBucket> = before
        .iter()
        .zip(after)
        .flat_map(|(before, after)| [before, after])
        .collect();
    let (mut steps, bounds) = roads::plan(&view, &pairs, true);
    let empty = || BucketDifference {
        area_before_m2: 0.0,
        area_after_m2: 0.0,
        lost: GeoJsonMultiPolygon::from_rings(&[]),
        area_lost_m2: 0.0,
        gained: GeoJsonMultiPolygon::from_rings(&[]),
        area_gained_m2: 0.0,
    };
    let Some(grid) = Grid::over(&bounds, options) else {
        let cell = options.resolution_m.unwrap_or(DEFAULT_RESOLUTION_M.0);
        return (
            RouteIsochronePolygonOptions {
                resolution_m: Some(cell),
                spread_m: Some(options.spread_m.unwrap_or(DEFAULT_SPREAD_CELLS * cell)),
                denoise: Some(denoise),
            },
            before.iter().map(|_| empty()).collect(),
        );
    };
    // Both fields exact: a difference's edge runs through the inside of one.
    let (mut first, mut second) = (Field::new(&grid, true), Field::new(&grid, true));
    let mut only = Vec::new();
    let differences = steps
        .chunks_mut(2)
        .map(|steps| {
            for (step, field) in steps.iter_mut().zip([&mut first, &mut second]) {
                field.clear();
                step.draw_edges(&view, field);
                field.measure();
                let bucket = pairs[step.bucket];
                let rate = walk_rate(bucket.metric, profile);
                step.draw_fragments(field, bucket, rate);
            }
            let (first, second) = (first.values(), second.values());
            let (_, area_before_m2) = grid.polygons_with_area(first, denoise);
            let (_, area_after_m2) = grid.polygons_with_area(second, denoise);
            only.clear();
            only.extend(first.iter().zip(second).map(|(a, b)| a.max(-b)));
            let (lost, area_lost_m2) = grid.polygons_with_area(&only, denoise);
            only.clear();
            only.extend(first.iter().zip(second).map(|(a, b)| b.max(-a)));
            let (gained, area_gained_m2) = grid.polygons_with_area(&only, denoise);
            BucketDifference {
                area_before_m2,
                area_after_m2,
                lost: GeoJsonMultiPolygon::from_rings(&lost),
                area_lost_m2,
                gained: GeoJsonMultiPolygon::from_rings(&gained),
                area_gained_m2,
            }
        })
        .collect();
    (
        RouteIsochronePolygonOptions {
            resolution_m: Some(grid.cell),
            spread_m: Some(grid.spread),
            denoise: Some(denoise),
        },
        differences,
    )
}

/// A latitude/longitude box.
#[derive(Debug, Clone, Copy)]
struct Bounds {
    lat: (f64, f64),
    lng: (f64, f64),
}

impl Default for Bounds {
    fn default() -> Self {
        Self {
            lat: (f64::INFINITY, f64::NEG_INFINITY),
            lng: (f64::INFINITY, f64::NEG_INFINITY),
        }
    }
}

impl Bounds {
    fn add(&mut self, point: GeoPoint) {
        self.lat = (self.lat.0.min(point.lat), self.lat.1.max(point.lat));
        self.lng = (self.lng.0.min(point.lng), self.lng.1.max(point.lng));
    }

    fn join(&mut self, other: &Self) {
        self.lat = (self.lat.0.min(other.lat.0), self.lat.1.max(other.lat.1));
        self.lng = (self.lng.0.min(other.lng.0), self.lng.1.max(other.lng.1));
    }

    fn is_empty(&self) -> bool {
        !(self.lat.0 <= self.lat.1 && self.lng.0 <= self.lng.1)
    }
}

/// The grid: an equirectangular frame around the reached area's centre,
/// with nodes `cell` metres apart from `(x0, y0)`, `nx` by `ny`, row by row
/// from the south-west. The outer two cells and the spread around the
/// reached area are margin, so the border nodes are always outside.
#[derive(Debug, Clone)]
struct Grid {
    lat0: f64,
    lng0: f64,
    /// Metres per degree of latitude and of longitude.
    m_per_deg: (f64, f64),
    cell: f64,
    spread: f64,
    x0: f64,
    y0: f64,
    nx: usize,
    ny: usize,
}

impl Grid {
    /// The grid over `bounds`, or none when nothing was reached.
    fn over(bounds: &Bounds, options: &RouteIsochronePolygonOptions) -> Option<Self> {
        if bounds.is_empty() {
            return None;
        }
        let lat0 = (bounds.lat.0 + bounds.lat.1) / 2.0;
        let lng0 = (bounds.lng.0 + bounds.lng.1) / 2.0;
        let m_per_deg_lat = EARTH_RADIUS_M * std::f64::consts::PI / 180.0;
        let m_per_deg = (
            m_per_deg_lat,
            m_per_deg_lat * wayfarer_package::math::cos(lat0.to_radians()),
        );
        let (x_min, y_min) = (
            (bounds.lng.0 - lng0) * m_per_deg.1,
            (bounds.lat.0 - lat0) * m_per_deg.0,
        );
        let (x_max, y_max) = (
            (bounds.lng.1 - lng0) * m_per_deg.1,
            (bounds.lat.1 - lat0) * m_per_deg.0,
        );
        // The default in whole metres.
        let mut cell = options.resolution_m.unwrap_or_else(|| {
            ((x_max - x_min).max(y_max - y_min) / DEFAULT_GRID_CELLS)
                .ceil()
                .clamp(DEFAULT_RESOLUTION_M.0, DEFAULT_RESOLUTION_M.1)
        });
        loop {
            let spread = options
                .spread_m
                .unwrap_or(DEFAULT_SPREAD_CELLS * cell)
                .max(MIN_SPREAD_CELLS * cell);
            let margin = spread + 2.0 * cell;
            let x0 = ((x_min - margin) / cell).floor() * cell;
            let y0 = ((y_min - margin) / cell).floor() * cell;
            let nx = ((x_max + margin - x0) / cell).ceil() as usize + 1;
            let ny = ((y_max + margin - y0) / cell).ceil() as usize + 1;
            let nodes = nx.saturating_mul(ny);
            if nodes <= MAX_ISOCHRONE_POLYGON_GRID_NODES {
                return Some(Self {
                    lat0,
                    lng0,
                    m_per_deg,
                    cell,
                    spread,
                    x0,
                    y0,
                    nx,
                    ny,
                });
            }
            // Larger cells until the grid fits.
            cell *= (nodes as f64 / MAX_ISOCHRONE_POLYGON_GRID_NODES as f64)
                .sqrt()
                .max(1.01);
        }
    }

    fn to_xy(&self, point: GeoPoint) -> (f64, f64) {
        (
            (point.lng - self.lng0) * self.m_per_deg.1,
            (point.lat - self.lat0) * self.m_per_deg.0,
        )
    }

    fn to_geo(&self, (x, y): (f64, f64)) -> GeoPoint {
        GeoPoint::new(
            self.lat0 + y / self.m_per_deg.0,
            self.lng0 + x / self.m_per_deg.1,
        )
    }

    /// The polygons where `field` is at most zero, each its outer ring then
    /// its holes, in geographic coordinates (see [`rings`] and
    /// [`assemble`]).
    fn polygons(&self, field: &[f64], denoise: f64) -> Vec<Vec<Vec<GeoPoint>>> {
        self.polygons_with_area(field, denoise).0
    }

    /// [`Self::polygons`] with their area in square metres (outer rings
    /// less their holes).
    fn polygons_with_area(&self, field: &[f64], denoise: f64) -> (Vec<Vec<Vec<GeoPoint>>>, f64) {
        let polygons = assemble(rings(field, self.nx, self.ny), denoise);
        // Holes run clockwise: their signed areas subtract.
        let area = polygons
            .iter()
            .flatten()
            .map(|ring| signed_area(ring) / 2.0)
            .sum::<f64>()
            * self.cell
            * self.cell;
        let polygons = polygons
            .into_iter()
            .map(|polygon| {
                polygon
                    .into_iter()
                    .map(|ring| {
                        ring.into_iter()
                            .map(|(i, j)| {
                                self.to_geo((self.x0 + i * self.cell, self.y0 + j * self.cell))
                            })
                            .collect()
                    })
                    .collect()
            })
            .collect();
        (polygons, area)
    }
}

fn distance(a: (f64, f64), b: (f64, f64)) -> f64 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    (dx * dx + dy * dy).sqrt()
}

/// A ring in grid units (`(i, j)`, fractional along the cell edges), not
/// closed (the last vertex does not repeat the first).
type Ring = Vec<(f64, f64)>;

/// The rings of the region where `field` (`nx` by `ny` nodes, row by row)
/// is at most zero, by marching squares: each with the region on its left,
/// so outer boundaries run counterclockwise and holes clockwise. A saddle
/// cell joins its inside corners when the mean of its four nodes is inside.
/// Every border node must be outside. Rings start at their least crossing
/// and come in the order of their least crossings.
fn rings(field: &[f64], nx: usize, ny: usize) -> Vec<Ring> {
    // A crossing is named by its grid edge: 2 × the lower node's index, plus
    // 1 for an edge going north.
    debug_assert!(field.len() < u32::MAX as usize / 2);
    let inside = Bits::at_most(field, 0.0, nx);
    let mut segments: Vec<(u32, u32)> = (0..ny.saturating_sub(1))
        .into_par_iter()
        .with_min_len(RING_ROWS)
        .fold(Vec::new, |mut segments, j| {
            row_segments(field, &inside, nx, j, &mut segments);
            segments
        })
        .reduce(Vec::new, |mut segments, more| {
            segments.extend_from_slice(&more);
            segments
        });
    segments.par_sort_unstable();
    // The first segment that starts at or after each row's first node.
    let mut rows = vec![0; ny + 1];
    for (start, _) in &segments {
        rows[*start as usize / 2 / nx + 1] += 1;
    }
    for j in 0..ny {
        rows[j + 1] += rows[j];
    }
    // The segment that goes on where each one ends.
    let next: Vec<Option<u32>> = segments
        .par_iter()
        .with_min_len(RING_SEGMENTS)
        .map(|(_, end)| {
            let j = *end as usize / 2 / nx;
            segments[rows[j]..rows[j + 1]]
                .binary_search_by_key(end, |(start, _)| *start)
                .ok()
                .map(|index| (rows[j] + index) as u32)
        })
        .collect();
    let position = |id: u32| {
        let node = id as usize / 2;
        let (i, j) = (node % nx, node / nx);
        let (a, b, north) = if id.is_multiple_of(2) {
            (field[node], field[node + 1], false)
        } else {
            (field[node], field[node + nx], true)
        };
        // One end is at most zero and the other above it.
        let t = (a / (a - b)).clamp(CROSSING_MARGIN, 1.0 - CROSSING_MARGIN);
        if north {
            (i as f64, j as f64 + t)
        } else {
            (i as f64 + t, j as f64)
        }
    };
    let mut used = vec![false; segments.len()];
    let mut rings = Vec::new();
    for start in 0..segments.len() {
        if used[start] {
            continue;
        }
        let mut ring = Ring::new();
        let mut index = start;
        loop {
            used[index] = true;
            let point = position(segments[index].0);
            if ring.last() != Some(&point) {
                ring.push(point);
            }
            match next[index] {
                Some(following) if !used[following as usize] => index = following as usize,
                _ => break,
            }
        }
        while ring.len() > 1 && ring.first() == ring.last() {
            ring.pop();
        }
        if ring.len() >= 3 && signed_area(&ring) != 0.0 {
            rings.push(ring);
        }
    }
    rings
}

/// The segments across the cells between node rows `j` and `j + 1`, appended
/// to `segments`: each from the crossing where it leaves the region to the
/// one where it enters it.
fn row_segments(field: &[f64], inside: &Bits, nx: usize, j: usize, segments: &mut Vec<(u32, u32)>) {
    let (south, north) = (inside.row(j), inside.row(j + 1));
    // The nodes east of a word's.
    let east = |row: &[u64], at: usize| {
        row[at] >> 1 | row.get(at + 1).map_or(0, |next| next << (u64::BITS - 1))
    };
    for at in 0..south.len() {
        let corners = [south[at], east(south, at), east(north, at), north[at]];
        // The cells with corners on both sides.
        let any = corners.iter().fold(0, |any, corner| any | corner);
        let all = corners.iter().fold(!0, |all, corner| all & corner);
        let mut mixed = any & !all;
        while mixed != 0 {
            let bit = mixed.trailing_zeros();
            mixed &= mixed - 1;
            let i = at * 64 + bit as usize;
            if i + 1 >= nx {
                break;
            }
            // Corners counterclockwise from the south-west, and edge k
            // from corner k to corner k + 1.
            let ins = corners.map(|corner| corner >> bit & 1 != 0);
            let node = j * nx + i;
            let nodes = [node, node + 1, node + nx + 1, node + nx];
            let edge_id = |k: usize| {
                (match k {
                    0 => 2 * node,
                    1 => 2 * (node + 1) + 1,
                    2 => 2 * (node + nx),
                    _ => 2 * node + 1,
                }) as u32
            };
            let saddle = ins[0] == ins[2] && ins[1] == ins[3];
            for k in 0..4 {
                // Leaving the region across edge k: corner k in, k + 1 out.
                if !(ins[k] && !ins[(k + 1) % 4]) {
                    continue;
                }
                let entering = if saddle {
                    let mean = nodes.iter().map(|node| field[*node]).sum::<f64>() / 4.0;
                    if mean <= 0.0 {
                        // Joined: around the outside corner k + 1.
                        (k + 1) % 4
                    } else {
                        // Apart: around the inside corner k.
                        (k + 3) % 4
                    }
                } else {
                    // The one edge entering the region: corner m out, m + 1 in.
                    (0..4)
                        .find(|m| !ins[*m] && ins[(m + 1) % 4])
                        .expect("a mixed cell enters its region")
                };
                segments.push((edge_id(k), edge_id(entering)));
            }
        }
    }
}

/// Twice the ring's signed area: positive when counterclockwise.
fn signed_area(ring: &[(f64, f64)]) -> f64 {
    let mut area = 0.0;
    for (index, (x, y)) in ring.iter().enumerate() {
        let (next_x, next_y) = ring[(index + 1) % ring.len()];
        area += x * next_y - next_x * y;
    }
    area
}

/// Whether the side of a ring from `(xj, yj)` to `(xi, yi)` crosses the ray
/// east from `(x, y)`: a point is inside a ring an odd number of whose sides
/// do.
fn crosses((xj, yj): (f64, f64), (xi, yi): (f64, f64), (x, y): (f64, f64)) -> bool {
    (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi
}

/// A ring's sides by the rows of cells they touch, to tell which points are
/// inside it without looking at every side.
struct RingRows {
    /// The row of the first list.
    first: usize,
    /// Where each row's sides start, and the end.
    starts: Vec<u32>,
    /// The sides, each by the vertex it ends at.
    sides: Vec<u32>,
}

impl RingRows {
    fn new(ring: &[(f64, f64)]) -> Self {
        let rows = |side: usize| {
            let (a, b) = (
                ring[side.checked_sub(1).unwrap_or(ring.len() - 1)].1,
                ring[side].1,
            );
            // Grid units, never negative.
            a.min(b) as usize..=a.max(b) as usize
        };
        let (first, last) = (0..ring.len())
            .map(rows)
            .fold((usize::MAX, 0), |(first, last), rows| {
                (first.min(*rows.start()), last.max(*rows.end()))
            });
        let mut starts = vec![0u32; last - first + 2];
        for row in (0..ring.len()).flat_map(rows) {
            starts[row - first + 1] += 1;
        }
        for row in 1..starts.len() {
            starts[row] += starts[row - 1];
        }
        let mut next = starts.clone();
        let mut sides = vec![0; starts[starts.len() - 1] as usize];
        for side in 0..ring.len() {
            for row in rows(side) {
                let at = &mut next[row - first];
                sides[*at as usize] = side as u32;
                *at += 1;
            }
        }
        Self {
            first,
            starts,
            sides,
        }
    }

    /// Whether `point` is inside `ring`, this index's (even-odd rule).
    fn contains(&self, ring: &[(f64, f64)], point: (f64, f64)) -> bool {
        let Some(row) = (point.1 as usize).checked_sub(self.first) else {
            return false;
        };
        let Some(ends) = self.starts.get(row..row + 2) else {
            return false;
        };
        self.sides[ends[0] as usize..ends[1] as usize]
            .iter()
            .filter(|side| {
                let side = **side as usize;
                let before = side.checked_sub(1).unwrap_or(ring.len() - 1);
                crosses(ring[before], ring[side], point)
            })
            .count()
            % 2
            == 1
    }
}

/// A point strictly inside the ring's region near its boundary: the middle
/// of its first segment of non-zero length (rings of distinct regions
/// never meet there).
fn probe(ring: &[(f64, f64)]) -> (f64, f64) {
    (0..ring.len())
        .map(|index| (ring[index], ring[(index + 1) % ring.len()]))
        .find(|(a, b)| a != b)
        .map_or(ring[0], |(a, b)| ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0))
}

/// The rings as polygons: each counterclockwise ring an outer boundary, each
/// clockwise one a hole of the smallest outer ring around it. Polygons
/// smaller than `denoise` of the largest are dropped. Polygons come
/// largest first (ties by their least vertex), holes likewise.
fn assemble(rings: Vec<Ring>, denoise: f64) -> Vec<Vec<Ring>> {
    struct Shape {
        ring: Ring,
        area: f64,
        least: (f64, f64),
        bounds: ((f64, f64), (f64, f64)),
    }
    let shape = |ring: Ring| {
        let area = signed_area(&ring);
        let least = ring
            .iter()
            .copied()
            .min_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)))
            .unwrap_or_default();
        let bounds = ring.iter().fold(
            (
                (f64::INFINITY, f64::INFINITY),
                (f64::NEG_INFINITY, f64::NEG_INFINITY),
            ),
            |((x0, y0), (x1, y1)), (x, y)| ((x0.min(*x), y0.min(*y)), (x1.max(*x), y1.max(*y))),
        );
        Shape {
            ring,
            area,
            least,
            bounds,
        }
    };
    let order = |a: &Shape, b: &Shape| {
        b.area
            .abs()
            .total_cmp(&a.area.abs())
            .then(a.least.0.total_cmp(&b.least.0))
            .then(a.least.1.total_cmp(&b.least.1))
    };
    let (mut outers, mut holes): (Vec<_>, Vec<_>) = rings
        .into_iter()
        .map(shape)
        .partition(|shape| shape.area > 0.0);
    outers.sort_by(order);
    holes.sort_by(order);
    let mut polygons = outers
        .iter()
        .map(|_| Vec::<Shape>::new())
        .collect::<Vec<_>>();
    let rows: Vec<OnceLock<RingRows>> = outers.iter().map(|_| OnceLock::new()).collect();
    let owners: Vec<Option<usize>> = holes
        .par_iter()
        .map(|hole| {
            let point = probe(&hole.ring);
            let ((hx0, hy0), (hx1, hy1)) = hole.bounds;
            // Outers come largest first, so the last that holds it is the
            // smallest.
            outers.iter().zip(&rows).rposition(|(outer, rows)| {
                let ((x0, y0), (x1, y1)) = outer.bounds;
                x0 <= hx0
                    && y0 <= hy0
                    && hx1 <= x1
                    && hy1 <= y1
                    && rows
                        .get_or_init(|| RingRows::new(&outer.ring))
                        .contains(&outer.ring, point)
            })
        })
        .collect();
    for (hole, owner) in holes.into_iter().zip(owners) {
        if let Some(owner) = owner {
            polygons[owner].push(hole);
        }
    }
    let largest = outers.first().map_or(0.0, |outer| outer.area);
    outers
        .into_iter()
        .zip(polygons)
        .filter(|(outer, _)| outer.area >= denoise * largest)
        .map(|(outer, holes)| {
            std::iter::once(outer.ring)
                .chain(holes.into_iter().map(|hole| hole.ring))
                .collect()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A field of `nx` by `ny` nodes, inside (-1) where `inside(i, j)`.
    fn field(nx: usize, ny: usize, inside: impl Fn(usize, usize) -> bool) -> Vec<f64> {
        (0..ny)
            .flat_map(|j| (0..nx).map(move |i| (i, j)))
            .map(|(i, j)| if inside(i, j) { -1.0 } else { 1.0 })
            .collect()
    }

    fn area(ring: &Ring) -> f64 {
        signed_area(ring) / 2.0
    }

    #[test]
    fn a_block_is_one_counterclockwise_ring_through_the_edge_midpoints() {
        let field = field(6, 6, |i, j| (2..=3).contains(&i) && (2..=3).contains(&j));
        let rings = rings(&field, 6, 6);
        assert_eq!(rings.len(), 1);
        // Halfway between the inside and outside nodes: a 2 × 2 square with
        // its corners cut, 3.5 square cells.
        assert_eq!(area(&rings[0]), 3.5);
        assert!(
            rings[0]
                .iter()
                .all(|(x, y)| { (1.5..=3.5).contains(x) && (1.5..=3.5).contains(y) })
        );
    }

    #[test]
    fn an_unreached_block_is_a_clockwise_hole_of_the_ring_around_it() {
        let field = field(9, 9, |i, j| {
            (1..=7).contains(&i)
                && (1..=7).contains(&j)
                && !((3..=5).contains(&i) && (3..=5).contains(&j))
        });
        let mut rings = rings(&field, 9, 9);
        assert_eq!(rings.len(), 2);
        rings.sort_by(|a, b| area(b).total_cmp(&area(a)));
        assert!(area(&rings[0]) > 0.0);
        assert!(area(&rings[1]) < 0.0);
        let polygons = assemble(rings, 0.0);
        assert_eq!(polygons.len(), 1);
        assert_eq!(polygons[0].len(), 2);
    }

    #[test]
    fn an_island_in_a_hole_is_a_polygon_of_its_own() {
        let field = field(13, 13, |i, j| {
            let ring = |lo: usize, hi: usize| (lo..=hi).contains(&i) && (lo..=hi).contains(&j);
            (ring(1, 11) && !ring(3, 9)) || ring(5, 7)
        });
        let polygons = assemble(rings(&field, 13, 13), 0.0);
        assert_eq!(polygons.len(), 2);
        // The outer ring with its hole, then the island inside the hole.
        assert_eq!(polygons[0].len(), 2);
        assert_eq!(polygons[1].len(), 1);
        let hole = &polygons[0][1];
        assert!(RingRows::new(hole).contains(hole, polygons[1][0][0]));
        // Denoise drops the island, not the hole.
        let denoised = assemble(rings(&field, 13, 13), 0.5);
        assert_eq!(denoised.len(), 1);
        assert_eq!(denoised[0].len(), 2);
    }

    #[test]
    fn a_saddle_joins_or_parts_its_corners_by_the_cell_mean() {
        // Two diagonal inside nodes of one cell, at (2, 2) and (3, 3), less
        // deep than their neighbours are high: the cell's mean is outside.
        let mut values = field(6, 6, |i, j| (i, j) == (2, 2) || (i, j) == (3, 3));
        values[2 * 6 + 2] = -0.5;
        values[3 * 6 + 3] = -0.5;
        assert_eq!(rings(&values, 6, 6).len(), 2);
        // Deeper inside, the cell's mean is inside too: one ring.
        values[2 * 6 + 2] = -3.0;
        values[3 * 6 + 3] = -3.0;
        let joined = rings(&values, 6, 6);
        assert_eq!(joined.len(), 1);
        assert!(area(&joined[0]) > 0.0);
    }

    #[test]
    fn crossings_interpolate_the_field() {
        // One inside node at 3 × the depth of its neighbours' height: the
        // crossings sit three quarters of the way out.
        let mut values = vec![1.0; 25];
        values[2 * 5 + 2] = -3.0;
        let rings = rings(&values, 5, 5);
        assert_eq!(rings.len(), 1);
        let mut ring = rings[0].clone();
        ring.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
        assert_eq!(
            ring,
            vec![(1.25, 2.0), (2.0, 1.25), (2.0, 2.75), (2.75, 2.0)]
        );
        // Barely inside, it keeps its crossings a tenth of a cell away, so
        // they stay apart after rounding.
        values[2 * 5 + 2] = -1e-9;
        let mut ring = super::rings(&values, 5, 5)[0].clone();
        ring.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
        assert_eq!(ring, vec![(1.9, 2.0), (2.0, 1.9), (2.0, 2.1), (2.1, 2.0)]);
    }

    /// Marching squares cell by cell, each ring followed by searching every
    /// segment: what [`rings`] computes a word and a row at a time.
    fn plain_rings(field: &[f64], nx: usize, ny: usize) -> Vec<Ring> {
        let mut segments = Vec::new();
        for j in 0..ny - 1 {
            for i in 0..nx - 1 {
                let corners = [(i, j), (i + 1, j), (i + 1, j + 1), (i, j + 1)];
                let values = corners.map(|(i, j)| field[j * nx + i]);
                let ins = values.map(|value| value <= 0.0);
                let node = |(i, j): (usize, usize)| j * nx + i;
                let crossings = [
                    2 * node(corners[0]),
                    2 * node(corners[1]) + 1,
                    2 * node(corners[3]),
                    2 * node(corners[0]) + 1,
                ];
                let turn = |from: usize, by: usize| crossings[(from + by) % 4];
                for k in (0..4).filter(|k| ins[*k] && !ins[(k + 1) % 4]) {
                    let to = if ins[(k + 2) % 4] && !ins[(k + 3) % 4] {
                        let mean = values.iter().sum::<f64>() / 4.0;
                        turn(k, if mean <= 0.0 { 1 } else { 3 })
                    } else {
                        (1..4)
                            .find(|by| !ins[(k + by) % 4] && ins[(k + by + 1) % 4])
                            .map(|by| turn(k, by))
                            .unwrap()
                    };
                    segments.push((crossings[k], to));
                }
            }
        }
        segments.sort_unstable();
        let position = |id: usize| {
            let (node, north) = (id / 2, id % 2);
            let (a, b) = (field[node], field[node + if north == 1 { nx } else { 1 }]);
            let t = (a / (a - b)).clamp(CROSSING_MARGIN, 1.0 - CROSSING_MARGIN);
            let (i, j) = ((node % nx) as f64, (node / nx) as f64);
            if north == 1 { (i, j + t) } else { (i + t, j) }
        };
        let mut rings = Vec::new();
        while let Some((start, mut to)) = (!segments.is_empty()).then(|| segments.remove(0)) {
            let mut ring = vec![position(start)];
            while let Some(at) = segments.iter().position(|(from, _)| *from == to) {
                let (from, next) = segments.remove(at);
                ring.push(position(from));
                to = next;
            }
            ring.dedup();
            rings.push(ring);
        }
        rings
    }

    #[test]
    fn rings_are_those_a_plain_walk_draws() {
        let mut state = 17u64;
        let mut next = || {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (state >> 33) as f64 / (1u64 << 31) as f64
        };
        for (nx, ny, share) in [(7, 9, 0.5), (64, 20, 0.3), (65, 66, 0.5), (130, 40, 0.8)] {
            let mut values: Vec<f64> = (0..nx * ny).map(|_| share - next()).collect();
            for (node, value) in values.iter_mut().enumerate() {
                let (i, j) = (node % nx, node / nx);
                if i == 0 || j == 0 || i == nx - 1 || j == ny - 1 {
                    *value = 0.25;
                }
            }
            let drawn = rings(&values, nx, ny);
            assert!(drawn.len() > 2);
            assert_eq!(drawn, plain_rings(&values, nx, ny));
            // And which points each ring holds, looked up by row or not.
            for ring in &drawn {
                let rows = RingRows::new(ring);
                for _ in 0..50 {
                    let point = (next() * nx as f64, next() * ny as f64);
                    let sides = (0..ring.len())
                        .filter(|side| {
                            let before = side.checked_sub(1).unwrap_or(ring.len() - 1);
                            crosses(ring[before], ring[*side], point)
                        })
                        .count();
                    assert_eq!(rows.contains(ring, point), sides % 2 == 1);
                }
            }
        }
    }

    /// Residential streets on a lattice of 21 by 21 crossings about 200 m
    /// apart, a third of them one-way.
    fn streets() -> wayfarer_road_graph::RoadGraph {
        use wayfarer_package::{DirectionalAccess, RoadType};
        let at = |i: i64, j: i64| (50.0 + j as f64 * 0.0018, 20.0 + i as f64 * 0.0028);
        let id = |i: i64, j: i64| Some(j * 100 + i + 1);
        let mut builder = wayfarer_road_graph::RoadGraphBuilder::new("polygons");
        let mut way = 0;
        for (i, j) in (0..=20).flat_map(|j| (0..=20).map(move |i| (i, j))) {
            for (di, dj) in [(1, 0), (0, 1)] {
                let (to_i, to_j) = (i + di, j + dj);
                if to_i > 20 || to_j > 20 {
                    continue;
                }
                way += 1;
                let (from, to) = (at(i, j), at(to_i, to_j));
                let bend = (
                    (from.0 + to.0) / 2.0 + 0.0003 * dj as f64,
                    (from.1 + to.1) / 2.0 + 0.0004 * di as f64,
                );
                builder.push_way(wayfarer_road_graph::RoutableWay {
                    osm_way_id: way,
                    points: vec![from, bend, to],
                    source_node_ids: vec![id(i, j), Some(100_000 + way), id(to_i, to_j)],
                    road_type: RoadType::Residential,
                    directional_access: if way % 3 == 0 {
                        DirectionalAccess::Forward
                    } else {
                        DirectionalAccess::Both
                    },
                    highway: Some("residential".into()),
                    ..Default::default()
                });
            }
        }
        let mut graph = builder.finish();
        wayfarer_road_graph::enhance_road_graph(&mut graph);
        graph
    }

    #[test]
    fn contours_drawn_over_each_other_are_those_drawn_alone() {
        use crate::types::RouteIsochroneContour;
        let engine = crate::test_support::engine(&streets());
        let contours = |contours: &[(RouteIsochroneMetric, f64)]| {
            contours
                .iter()
                .map(|(metric, contour)| RouteIsochroneContour {
                    contour: *contour,
                    metric: *metric,
                })
                .collect::<Vec<_>>()
        };
        use RouteIsochroneMetric::{DistanceM, TimeSeconds};
        for asked in [
            // Each holds the one before it.
            contours(&[
                (TimeSeconds, 60.0),
                (TimeSeconds, 150.0),
                (TimeSeconds, 300.0),
            ]),
            // In another order, and of two metrics, not all nested.
            contours(&[
                (TimeSeconds, 200.0),
                (DistanceM, 900.0),
                (TimeSeconds, 90.0),
                (DistanceM, 2_500.0),
            ]),
        ] {
            let mut request = RouteIsochroneRequest::new(
                GeoPoint::new(50.0181, 20.0281),
                MobilityProfile::Wheeled,
                asked,
            );
            request.include_edge_ids = true;
            for resolution_m in [None, Some(30.0), Some(9.0)] {
                let options = RouteIsochronePolygonOptions {
                    resolution_m,
                    ..Default::default()
                };
                let mut buckets = engine.isochrone(request.clone()).unwrap().buckets;
                assert!(buckets.iter().all(|bucket| bucket.edge_ids.len() > 10));
                let view = engine.route_graph_view().routing_package().view();
                let refs = buckets.iter().collect::<Vec<_>>();
                let (steps, bounds) = roads::plan(&view, &refs, true);
                let grid = Grid::over(&bounds, &options).unwrap();
                let alone = steps
                    .into_iter()
                    .map(|mut step| {
                        let mut field = Field::new(&grid, true);
                        let bucket = refs[step.bucket];
                        step.draw_edges(&view, &mut field);
                        field.measure();
                        let rate = walk_rate(bucket.metric, request.profile);
                        step.draw_fragments(&mut field, bucket, rate);
                        let polygons = grid.polygons(field.values(), 0.0);
                        assert!(!polygons.is_empty());
                        GeoJsonMultiPolygon::from_rings(&polygons)
                    })
                    .collect::<Vec<_>>();
                draw_buckets(view, request.profile, &options, &mut buckets);
                for (bucket, alone) in buckets.iter().zip(alone) {
                    assert_eq!(bucket.polygon.as_ref(), Some(&alone));
                }
            }
        }
    }

    #[test]
    fn nothing_inside_is_no_ring() {
        assert!(rings(&[1.0; 16], 4, 4).is_empty());
        assert!(assemble(Vec::new(), 0.0).is_empty());
    }

    #[test]
    fn a_grid_beyond_the_node_cap_takes_larger_cells() {
        let mut bounds = Bounds::default();
        bounds.add(GeoPoint::new(50.0, 19.0));
        bounds.add(GeoPoint::new(50.5, 19.8));
        let fine = RouteIsochronePolygonOptions {
            resolution_m: Some(5.0),
            ..Default::default()
        };
        let grid = Grid::over(&bounds, &fine).unwrap();
        assert!(grid.nx * grid.ny <= MAX_ISOCHRONE_POLYGON_GRID_NODES);
        assert!(grid.cell > 25.0, "{}", grid.cell);
        assert_eq!(grid.spread, 1.5 * grid.cell);
        // By default, 256 cells across the larger side (56.9 km), rounded up:
        // 223 m.
        let grid = Grid::over(&bounds, &Default::default()).unwrap();
        assert_eq!(grid.cell, 223.0);
        // A small area keeps the least default cell, and nothing reached
        // has no grid.
        let mut small = Bounds::default();
        small.add(GeoPoint::new(50.0, 19.0));
        assert_eq!(Grid::over(&small, &Default::default()).unwrap().cell, 10.0);
        assert!(Grid::over(&Bounds::default(), &Default::default()).is_none());
    }

    #[test]
    fn options_are_validated() {
        let ok = |options: RouteIsochronePolygonOptions| validate(&options).is_ok();
        assert!(ok(RouteIsochronePolygonOptions::default()));
        assert!(ok(RouteIsochronePolygonOptions {
            resolution_m: Some(2.0),
            spread_m: Some(0.0),
            denoise: Some(1.0),
        }));
        for bad in [
            RouteIsochronePolygonOptions {
                resolution_m: Some(1.0),
                ..Default::default()
            },
            RouteIsochronePolygonOptions {
                resolution_m: Some(f64::NAN),
                ..Default::default()
            },
            RouteIsochronePolygonOptions {
                spread_m: Some(-1.0),
                ..Default::default()
            },
            RouteIsochronePolygonOptions {
                spread_m: Some(f64::INFINITY),
                ..Default::default()
            },
            RouteIsochronePolygonOptions {
                denoise: Some(1.5),
                ..Default::default()
            },
        ] {
            assert!(!ok(bad.clone()), "{bad:?}");
        }
    }
}
