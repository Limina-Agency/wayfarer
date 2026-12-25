//! Timed road pieces and the spatial index cells query them through.
//!
//! The search reports each reached edge with its least time at one end
//! (forward: the end; reverse: the start) and each edge the cut-off crosses
//! with the time where its reached stretch begins. Along an edge time grows
//! linearly with the fraction of its length, as the search prices it, so a
//! reached stretch of a shape segment is a *piece*: a straight line whose
//! time runs linearly from one end to the other.
//!
//! The pieces are kept in a local plane (metres from the grid's centre, east
//! scaled by the cosine of the area's most poleward latitude, so that plane
//! distances never exceed true ones) and indexed by a packed tree over
//! (east, north, time) (see [`super::tree`]). Row by row, east distances are
//! rescaled by the cosine of the row's own latitude.

use std::cmp::Ordering;

use rayon::prelude::*;
use wayfarer_package::format::{EDGE_FLAG_SHAPE_REVERSED, Sections, ShapeReader};
use wayfarer_package::math::{asin, cos, sin};

use super::keys::sort_keys;
use super::{GridSpec, OffRoad, TICKS_PER_DEG};
use crate::graph_view::{GraphViewEdge, PackageGraphView};
use crate::package::search::analysis::{BoundaryCrossing, IsochroneOutcome, ReachedEdge};

/// Mean Earth radius of `wayfarer_package::haversine_m`, metres.
const EARTH_RADIUS_M: f64 = 6_371_000.0;

/// The local plane of one raster.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Frame {
    lat0: f64,
    lng0: f64,
    /// Metres per degree of latitude.
    ky: f64,
    /// Metres per degree of longitude in the plane.
    kx: f64,
    /// The cosine the plane's east axis is scaled by.
    cos_frame: f64,
    /// The plane box pieces may lie in: the grid widened by the reach.
    region: [f64; 4],
}

impl Frame {
    pub(crate) fn new(grid: &GridSpec, reach_m: f64) -> Self {
        let deg = |ticks: i64| ticks as f64 / TICKS_PER_DEG as f64;
        let north = deg(grid.north_ticks);
        let south = deg(grid.north_ticks - i64::from(grid.height) * grid.cell_ticks);
        let west = deg(grid.west_ticks);
        let east = deg(grid.west_ticks + i64::from(grid.width) * grid.cell_ticks);
        let ky = EARTH_RADIUS_M * core::f64::consts::PI / 180.0;
        let margin_deg = reach_m / ky;
        let poleward = (north.abs().max(south.abs()) + margin_deg).min(89.0);
        let cos_frame = wayfarer_package::math::cos(poleward.to_radians());
        let mut frame = Frame {
            lat0: (north + south) / 2.0,
            lng0: (west + east) / 2.0,
            ky,
            kx: ky * cos_frame,
            cos_frame,
            region: [0.0; 4],
        };
        let [x0, y0] = frame.point(south, west);
        let [x1, y1] = frame.point(north, east);
        frame.region = [x0 - reach_m, y0 - reach_m, x1 + reach_m, y1 + reach_m];
        frame
    }

    /// A position in the plane, metres east and north of the grid's centre.
    pub(crate) fn point(&self, lat: f64, lng: f64) -> [f64; 2] {
        [(lng - self.lng0) * self.kx, (lat - self.lat0) * self.ky]
    }

    #[cfg(feature = "terrain")]
    /// A plane position back in degrees, `(lat, lng)`.
    pub(crate) fn degrees(&self, [x, y]: [f64; 2]) -> (f64, f64) {
        (self.lat0 + y / self.ky, self.lng0 + x / self.kx)
    }

    /// The rescaling of east distances at latitude `lat`.
    pub(crate) fn row(&self, lat: f64) -> Local {
        Local {
            sx: (wayfarer_package::math::cos(lat.to_radians()) / self.cos_frame).max(1.0),
        }
    }

    fn overlaps_region(&self, x: [f64; 2], y: [f64; 2]) -> bool {
        let [x0, y0, x1, y1] = self.region;
        x[0].max(x[1]) >= x0 && x[0].min(x[1]) <= x1 && y[0].max(y[1]) >= y0 && y[0].min(y[1]) <= y1
    }
}

/// East distances in the plane times `sx` are true distances on one row.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Local {
    pub(crate) sx: f64,
}

/// A straight stretch of reached road with its network time at both ends,
/// linear in between. Plane coordinates in metres.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Piece {
    pub(crate) x: [f32; 2],
    pub(crate) y: [f32; 2],
    pub(crate) t: [f32; 2],
    pub(crate) facility: u32,
}

impl Piece {
    /// The least time to walk from `at` to some point of the piece within
    /// `max_m` and travel the network from there (or the reverse): `None`
    /// when no point is that close.
    pub(super) fn cost(&self, local: &Local, at: [f64; 2], off_road: OffRoad) -> Option<f64> {
        let ax = (f64::from(self.x[0]) - at[0]) * local.sx;
        let ay = f64::from(self.y[0]) - at[1];
        let bx = (f64::from(self.x[1]) - at[0]) * local.sx;
        let by = f64::from(self.y[1]) - at[1];
        let (ta, tb) = (f64::from(self.t[0]), f64::from(self.t[1]));
        let w = off_road.s_per_m;
        let (ux, uy) = (bx - ax, by - ay);
        let length = (ux * ux + uy * uy).sqrt();
        if length <= 0.0 {
            let d = (ax * ax + ay * ay).sqrt();
            return (d <= off_road.max_m).then_some(ta.min(tb) + w * d);
        }
        let (ex, ey) = (ux / length, uy / length);
        // The cell is at the origin: its projection on the line and its
        // distance from it.
        let s0 = -(ax * ex + ay * ey);
        let h = (ax * ey - ay * ex).abs();
        if h > off_road.max_m {
            return None;
        }
        let reach = (off_road.max_m * off_road.max_m - h * h).max(0.0).sqrt();
        let (lo, hi) = ((s0 - reach).max(0.0), (s0 + reach).min(length));
        if lo > hi {
            return None;
        }
        // f(s) = ta + k s + w sqrt(h² + (s - s0)²) is convex: its minimum
        // on [lo, hi] is the stationary point clamped, or an end.
        let k = (tb - ta) / length;
        let s = if w > k.abs() {
            s0 - k * h / (w * w - k * k).sqrt()
        } else if k > 0.0 {
            lo
        } else {
            hi
        };
        let s = s.clamp(lo, hi);
        let d = (h * h + (s - s0) * (s - s0)).sqrt();
        Some(ta + k * s + w * d)
    }

    /// The true distance from `at` to the piece.
    pub(super) fn distance(&self, local: &Local, at: [f64; 2]) -> f64 {
        let ax = (f64::from(self.x[0]) - at[0]) * local.sx;
        let ay = f64::from(self.y[0]) - at[1];
        let bx = (f64::from(self.x[1]) - at[0]) * local.sx;
        let by = f64::from(self.y[1]) - at[1];
        let (ux, uy) = (bx - ax, by - ay);
        let length2 = ux * ux + uy * uy;
        let s = if length2 > 0.0 {
            (-(ax * ux + ay * uy) / length2).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let (px, py) = (ax + s * ux, ay + s * uy);
        (px * px + py * py).sqrt()
    }
}

/// How time runs along one reached stretch of an edge: `a + b · f` at
/// fraction `f` of its length, for `f` in `lo..=hi`.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Timing {
    lo: f64,
    hi: f64,
    a: f64,
    b: f64,
    facility: u32,
}

impl Timing {
    /// A total order, equal only for the same bits.
    fn order(&self, other: &Self) -> Ordering {
        [self.lo, self.hi, self.a, self.b]
            .iter()
            .zip([other.lo, other.hi, other.a, other.b].iter())
            .map(|(l, r)| l.total_cmp(r))
            .find(|order| order.is_ne())
            .unwrap_or(Ordering::Equal)
            .then(self.facility.cmp(&other.facility))
    }
}

/// The reached edges and crossed edges of a raster's outcomes, numbered
/// through: the first outcome's reached edges, its crossings, then the next
/// outcome's.
struct Stretches<'a> {
    outcomes: &'a [IsochroneOutcome],
    /// The number of each outcome's first item.
    first: Vec<usize>,
    count: usize,
    reverse: bool,
    max_time_s: f64,
}

/// One edge's timed stretch.
#[derive(Debug, Clone, Copy)]
struct Stretch {
    edge: u32,
    /// From a reached edge, not a crossing.
    reached: bool,
    timing: Timing,
}

impl<'a> Stretches<'a> {
    fn new(outcomes: &'a [IsochroneOutcome], reverse: bool, max_time_s: f64) -> Self {
        let mut count = 0;
        let first = outcomes
            .iter()
            .map(|outcome| {
                let first = count;
                count += outcome.reached.len() + outcome.crossings.len();
                first
            })
            .collect();
        Self {
            outcomes,
            first,
            count,
            reverse,
            max_time_s,
        }
    }

    /// Every item's edge with the item's number, in the items' order.
    fn edges(&self) -> impl ParallelIterator<Item = (u32, usize)> + '_ {
        self.outcomes
            .par_iter()
            .zip(&self.first)
            .flat_map(|(outcome, first)| {
                let reached = outcome.reached.par_iter().map(|edge| edge.edge);
                let crossed = outcome.crossings.par_iter().map(|crossing| crossing.edge);
                reached
                    .chain(crossed)
                    .with_min_len(CHUNK)
                    .enumerate()
                    .map(move |(index, edge)| (edge, first + index))
            })
    }

    /// Item `item`'s stretch.
    fn get(&self, item: usize) -> Stretch {
        let at = self.first.partition_point(|first| *first <= item) - 1;
        let outcome = &self.outcomes[at];
        let index = item - self.first[at];
        match outcome.reached.get(index) {
            Some(edge) => {
                let d = outcome
                    .edge_durations_s
                    .get(index)
                    .map_or(0.0, |d| f64::from(*d).max(0.0));
                Stretch {
                    edge: edge.edge,
                    reached: true,
                    timing: self.reached(edge, d),
                }
            }
            None => {
                let crossing = &outcome.crossings[index - outcome.reached.len()];
                Stretch {
                    edge: crossing.edge,
                    reached: false,
                    timing: self.crossed(crossing),
                }
            }
        }
    }

    /// A reached edge that takes `d` seconds.
    fn reached(&self, edge: &ReachedEdge, d: f64) -> Timing {
        let t = edge.duration_s;
        let facility = u32::from(edge.origins[1]);
        if !self.reverse {
            // `t` at the edge's end; an origin's own edge starts where its
            // time is zero.
            let lo = if d > 0.0 { (1.0 - t / d).max(0.0) } else { 0.0 };
            Timing {
                lo,
                hi: 1.0,
                a: t - d,
                b: d,
                facility,
            }
        } else {
            // `t` at the edge's start, with the whole edge to travel; an
            // origin's own edge ends where its time is zero.
            let hi = if d > 0.0 { (t / d).min(1.0) } else { 1.0 };
            Timing {
                lo: 0.0,
                hi,
                a: t,
                b: -d,
                facility,
            }
        }
    }

    /// An edge the cut-off crosses.
    fn crossed(&self, crossing: &BoundaryCrossing) -> Timing {
        let (start, end) = (crossing.start_fraction, crossing.end_fraction);
        let span = (end - start).abs();
        let rate = if span > 0.0 {
            (self.max_time_s - crossing.start_metric) / span
        } else {
            0.0
        };
        let facility = u32::from(crossing.origin);
        if !self.reverse {
            Timing {
                lo: start,
                hi: end,
                a: crossing.start_metric - rate * start,
                b: rate,
                facility,
            }
        } else {
            Timing {
                lo: end,
                hi: start,
                a: crossing.start_metric + rate * start,
                b: -rate,
                facility,
            }
        }
    }
}

/// Items one parallel task takes at a time, at least.
const CHUNK: usize = 4_096;

/// What [`cut_pieces`] cut.
pub(crate) struct Cut {
    pub(crate) pieces: Vec<Piece>,
    /// The distinct edges some outcome reached.
    pub(crate) reached_edge_count: usize,
}

/// Cuts every reached stretch a walker may join into pieces near the raster
/// (see the module docs), road by road: a road's two directions share a
/// shape, and roads in shared info order have theirs stored one after
/// another. Roads are cut in parallel chunks and joined in order, so the
/// pieces never depend on the thread count.
pub(crate) fn cut_pieces(
    view: &PackageGraphView,
    outcomes: &[IsochroneOutcome],
    reverse: bool,
    max_time_s: f64,
    frame: &Frame,
) -> Cut {
    let g = view.routing_package().view();
    let stretches = Stretches::new(outcomes, reverse, max_time_s);
    // The items by road: the shared info in the high half of a key, the
    // item's number in the low half.
    assert!(
        u32::try_from(stretches.count).is_ok(),
        "a raster's searches reach fewer than 2^32 edges"
    );
    let mut items = Vec::with_capacity(stretches.count);
    items.par_extend(
        stretches
            .edges()
            .map(|(edge, item)| u64::from(g.edge_shared_info[edge as usize]) << 32 | item as u64),
    );
    let items = sort_keys(items);
    let road_of = |item: u64| (item >> 32) as u32;
    // Chunks that do not split a road.
    let mut chunks = Vec::new();
    let mut rest = items.as_slice();
    while !rest.is_empty() {
        let mut end = rest.len().min(CHUNK);
        while end < rest.len() && road_of(rest[end]) == road_of(rest[end - 1]) {
            end += 1;
        }
        let (chunk, after) = rest.split_at(end);
        chunks.push(chunk);
        rest = after;
    }
    let exits = Exits::new(view);
    let cut: Vec<(Vec<Piece>, usize)> = chunks
        .into_par_iter()
        .map(|chunk| {
            let mut cutter = Cutter::new(&g);
            let mut pieces = Vec::with_capacity(2 * chunk.len());
            let mut reached_edge_count = 0;
            // All stretches of the chunk first: the outcomes list edges in
            // the order the search reached them, so each is a read from
            // memory, and a short loop has many of them under way at once.
            let mut stretches: Vec<Stretch> = chunk
                .iter()
                // The low half of a key is the item.
                .map(|item| stretches.get(*item as u32 as usize))
                .collect();
            let mut rest = stretches.as_mut_slice();
            for items in chunk.chunk_by(|a, b| road_of(*a) == road_of(*b)) {
                let (road, after) = rest.split_at_mut(items.len());
                rest = after;
                road.sort_unstable_by(|a, b| {
                    a.edge.cmp(&b.edge).then_with(|| a.timing.order(&b.timing))
                });
                reached_edge_count += road
                    .chunk_by(|a, b| a.edge == b.edge)
                    .filter(|edge| edge.iter().any(|stretch| stretch.reached))
                    .count();
                let shared = road_of(items[0]);
                if !exits.allowed(shared) {
                    continue;
                }
                for stretches in road.chunk_by(|a, b| a.edge == b.edge) {
                    cutter.cut(shared, stretches, frame, &mut pieces);
                }
            }
            (pieces, reached_edge_count)
        })
        .collect();
    let mut pieces = Vec::with_capacity(cut.iter().map(|(pieces, _)| pieces.len()).sum());
    let mut reached_edge_count = 0;
    for (cut, reached) in cut {
        pieces.extend_from_slice(&cut);
        reached_edge_count += reached;
    }
    Cut {
        pieces,
        reached_edge_count,
    }
}

/// Whether a walker may leave or join a road, which only its attribute class
/// decides: read once per class.
struct Exits<'g> {
    request: wayfarer_package::request::RequestView<'g>,
    class_of: &'g [u32],
    /// 0 for a class not looked at yet, else 1 plus the answer.
    classes: Vec<std::sync::atomic::AtomicU8>,
}

impl<'g> Exits<'g> {
    fn new(view: &'g PackageGraphView) -> Self {
        let request = view.request();
        let mut classes = Vec::new();
        classes.resize_with(request.attr_class_count(), Default::default);
        Self {
            request,
            class_of: view.routing_package().view().si_attr_class,
            classes,
        }
    }

    fn allowed(&self, shared: u32) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        let Some(class) = self.class_of.get(shared as usize) else {
            return false;
        };
        let class = *class as usize;
        let Some(known) = self.classes.get(class) else {
            return false;
        };
        match known.load(Relaxed) {
            0 => {
                let allowed = self.request.class_leg_info(class).is_some_and(|info| {
                    // An edge of the class, with nothing of its own.
                    let edge = GraphViewEdge {
                        edge: Default::default(),
                        source: Default::default(),
                        target: Default::default(),
                        source_index: 0,
                        target_index: 0,
                        raw_edge_index: 0,
                        shared_info: std::sync::Arc::new(info),
                        osm_way_id: 0,
                        geometry: Vec::new(),
                        elevation: None,
                    };
                    crate::access::exit_allowed_on(&edge, true)
                });
                known.store(1 + u8::from(allowed), Relaxed);
                allowed
            }
            answer => answer == 2,
        }
    }
}

/// Cuts one edge after another, keeping the last shape: a road's two
/// directions come one after the other, and the second reads the first's
/// shape backwards.
struct Cutter<'v, 'g> {
    g: &'v Sections<'g>,
    shapes: ShapeReader<'v, 'g>,
    /// The kept shape's shared info and its first and last node, in shape
    /// order.
    kept: Option<(u32, u32, u32)>,
    /// Whether `plane` and `lengths` run against the shape.
    reversed: bool,
    shape: Vec<wayfarer_package::GeoPoint>,
    plane: Vec<[f64; 2]>,
    /// Whether the kept shape comes near the raster.
    near: bool,
    /// The length of each segment, metres.
    lengths: Vec<f64>,
    fractions: Vec<f64>,
}

impl<'v, 'g> Cutter<'v, 'g> {
    fn new(g: &'v Sections<'g>) -> Self {
        Self {
            g,
            shapes: ShapeReader::new(g),
            kept: None,
            reversed: false,
            shape: Vec::new(),
            plane: Vec::new(),
            near: false,
            lengths: Vec::new(),
            fractions: Vec::new(),
        }
    }

    /// Reads the shape between two nodes into the plane, with the length of
    /// each segment.
    fn read(&mut self, (shared, from, to): (u32, u32, u32), frame: &Frame) {
        let Self {
            shapes,
            shape,
            plane,
            lengths,
            ..
        } = self;
        shapes.shared_shape(shared, from, to, shape);
        plane.clear();
        plane.extend(shape.iter().map(|point| frame.point(point.lat, point.lng)));
        let [bx0, by0, bx1, by1] = plane.iter().fold(
            [
                f64::INFINITY,
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
            ],
            |[x0, y0, x1, y1], [x, y]| [x0.min(*x), y0.min(*y), x1.max(*x), y1.max(*y)],
        );
        self.near = !shape.is_empty() && frame.overlaps_region([bx0, bx1], [by0, by1]);
        self.reversed = false;
        lengths.clear();
        if !self.near {
            return;
        }
        // Each length is `haversine_m` of its ends, which is the same both
        // ways; a point's cosine serves the segments on both its sides.
        let mut last: Option<(&wayfarer_package::GeoPoint, f64)> = None;
        for point in shape.iter() {
            let cos_lat = cos(point.lat.to_radians());
            if let Some((before, cos_before)) = last {
                let half_dlat = sin((point.lat - before.lat).to_radians() / 2.0);
                let half_dlng = sin((point.lng - before.lng).to_radians() / 2.0);
                let a = half_dlat * half_dlat + cos_before * cos_lat * half_dlng * half_dlng;
                lengths.push(EARTH_RADIUS_M * (2.0 * asin(a.sqrt())));
            }
            last = Some((point, cos_lat));
        }
    }

    /// The pieces of one edge's stretches, on the road `shared`.
    fn cut(&mut self, shared: u32, stretches: &[Stretch], frame: &Frame, out: &mut Vec<Piece>) {
        let edge = stretches[0].edge as usize;
        let reversed = self.g.edge_flags[edge] & EDGE_FLAG_SHAPE_REVERSED != 0;
        let (source, target) = (self.g.edge_source(edge), self.g.edge_target[edge]);
        let (from, to) = if reversed {
            (target, source)
        } else {
            (source, target)
        };
        let shape = (shared, from, to);
        if self.kept != Some(shape) {
            self.read(shape, frame);
            self.kept = Some(shape);
        }
        if !self.near {
            return;
        }
        if self.reversed != reversed {
            self.plane.reverse();
            self.lengths.reverse();
            self.reversed = reversed;
        }
        let Self {
            plane,
            lengths,
            fractions,
            ..
        } = self;
        // Fractions of the shape's length at each point.
        fractions.clear();
        fractions.push(0.0);
        let mut total = 0.0;
        for length in lengths.iter() {
            total += length;
            fractions.push(total);
        }
        if total > 0.0 {
            fractions.iter_mut().for_each(|length| *length /= total);
        }
        let mut last = None;
        for Stretch { timing, .. } in stretches {
            // Not a stretch, or the one before again.
            if !(timing.lo <= timing.hi && timing.lo.is_finite()) || last == Some(timing) {
                continue;
            }
            last = Some(timing);
            let time = |f: f64| (timing.a + timing.b * f).max(0.0);
            if total <= 0.0 || plane.len() < 2 {
                let t = time(timing.lo) as f32;
                push(out, frame, [plane[0], plane[0]], [t, t], timing.facility);
                continue;
            }
            for (index, pair) in plane.windows(2).enumerate() {
                let (g0, g1) = (fractions[index], fractions[index + 1]);
                let (u0, u1) = (g0.max(timing.lo), g1.min(timing.hi));
                if u0 > u1 || g1 <= g0 && !(g0 >= timing.lo && g0 <= timing.hi) {
                    continue;
                }
                let along = |u: f64| {
                    if g1 > g0 {
                        let r = (u - g0) / (g1 - g0);
                        [
                            pair[0][0] + (pair[1][0] - pair[0][0]) * r,
                            pair[0][1] + (pair[1][1] - pair[0][1]) * r,
                        ]
                    } else {
                        pair[0]
                    }
                };
                push(
                    out,
                    frame,
                    [along(u0), along(u1)],
                    [time(u0) as f32, time(u1) as f32],
                    timing.facility,
                );
            }
        }
    }
}

fn push(out: &mut Vec<Piece>, frame: &Frame, ends: [[f64; 2]; 2], t: [f32; 2], facility: u32) {
    let (x, y) = ([ends[0][0], ends[1][0]], [ends[0][1], ends[1][1]]);
    if !frame.overlaps_region(x, y) {
        return;
    }
    out.push(Piece {
        x: [x[0] as f32, x[1] as f32],
        y: [y[0] as f32, y[1] as f32],
        t,
        facility,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn piece(x: [f32; 2], y: [f32; 2], t: [f32; 2]) -> Piece {
        Piece {
            x,
            y,
            t,
            facility: 0,
        }
    }

    const OFF_ROAD: OffRoad = OffRoad {
        s_per_m: 2.0,
        max_m: 1_000.0,
    };
    const FLAT: Local = Local { sx: 1.0 };

    #[test]
    fn a_cell_joins_a_road_at_its_best_point_not_its_nearest() {
        // A road along the x axis, time 0 at x = 0 rising 0.1 s/m; the cell
        // 100 m north of x = 500. Walking costs 2 s/m, so the best join is
        // where the walk's slope equals the road's: tan = 0.1 / 2, a little
        // back towards the origin.
        let road = piece([0.0, 1_000.0], [0.0, 0.0], [0.0, 100.0]);
        let cost = road.cost(&FLAT, [500.0, 100.0], OFF_ROAD).unwrap();
        let k: f64 = 0.1;
        let w: f64 = 2.0;
        let s = 500.0 - k * 100.0 / (w * w - k * k).sqrt();
        let expected = k * s + w * (100.0f64.powi(2) + (s - 500.0).powi(2)).sqrt();
        assert!((cost - expected).abs() < 1e-6, "{cost} {expected}");
        // Better than walking straight down to x = 500.
        assert!(cost < 50.0 + 200.0);
        // On the road, the cost is the road's time.
        let on_road = road.cost(&FLAT, [300.0, 0.0], OFF_ROAD).unwrap();
        assert!((on_road - 30.0).abs() < 1e-9);
        // Beyond the reach, nothing.
        assert!(road.cost(&FLAT, [500.0, 1_500.0], OFF_ROAD).is_none());
    }
}
