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
//! distances never exceed true ones) and indexed by an R-tree over (east,
//! north, time). A cell finds its fastest piece by a best-first walk of the
//! tree: a node's key is a lower bound (the walking time to its box plus its
//! least network time), a piece's key its exact cost, so the first piece
//! taken is the best. Row by row, east distances are rescaled by the
//! cosine of the row's own latitude.

use std::cmp::Ordering;
use std::collections::BinaryHeap;

use rstar::{AABB, RTree, RTreeNode, RTreeObject};

use super::{GridSpec, OffRoad, TICKS_PER_DEG};
use crate::graph_view::PackageGraphView;
use crate::package::search::analysis::IsochroneOutcome;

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

impl RTreeObject for Piece {
    type Envelope = AABB<[f32; 3]>;

    fn envelope(&self) -> Self::Envelope {
        AABB::from_corners(
            [self.x[0], self.y[0], self.t[0]],
            [self.x[1], self.y[1], self.t[1]],
        )
    }
}

impl Piece {
    /// The least time to walk from `at` to some point of the piece within
    /// `max_m` and travel the network from there (or the reverse), with
    /// the walk's length: `None` when no point is that close.
    fn cost(&self, local: &Local, at: [f64; 2], off_road: OffRoad) -> Option<(f64, f64)> {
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
            return (d <= off_road.max_m).then_some((ta.min(tb) + w * d, d));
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
        Some((ta + k * s + w * d, d))
    }

    /// The true distance from `at` to the piece.
    fn distance(&self, local: &Local, at: [f64; 2]) -> f64 {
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

/// The true distance from `at` to a node's box in the plane: a lower bound
/// on the distance to anything inside.
fn box_distance(envelope: &AABB<[f32; 3]>, local: &Local, at: [f64; 2]) -> f64 {
    let (lower, upper) = (envelope.lower(), envelope.upper());
    let gap = |least: f32, most: f32, value: f64| {
        (f64::from(least) - value)
            .max(value - f64::from(most))
            .max(0.0)
    };
    let dx = gap(lower[0], upper[0], at[0]) * local.sx;
    let dy = gap(lower[1], upper[1], at[1]);
    (dx * dx + dy * dy).sqrt()
}

/// Every piece near a raster, indexed.
pub(crate) struct PieceIndex {
    tree: RTree<Piece>,
}

/// A node or piece waiting in a best-first walk.
struct Entry<'a> {
    key: f64,
    seq: u64,
    node: &'a RTreeNode<Piece>,
}

impl PartialEq for Entry<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Entry<'_> {}

impl PartialOrd for Entry<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Entry<'_> {
    // The least key first, then the first queued: a max-heap reversed.
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .key
            .total_cmp(&self.key)
            .then_with(|| other.seq.cmp(&self.seq))
    }
}

/// A best-first walk's queue, reused across the cells of a row.
#[derive(Default)]
pub(crate) struct Search<'a> {
    heap: BinaryHeap<Entry<'a>>,
    seq: u64,
}

impl<'a> Search<'a> {
    fn reset(&mut self) {
        self.heap.clear();
        self.seq = 0;
    }

    fn push(&mut self, key: f64, node: &'a RTreeNode<Piece>) {
        self.seq += 1;
        self.heap.push(Entry {
            key,
            seq: self.seq,
            node,
        });
    }
}

impl PieceIndex {
    pub(crate) fn new(pieces: Vec<Piece>) -> Self {
        Self {
            tree: RTree::bulk_load(pieces),
        }
    }

    #[cfg(feature = "terrain")]
    /// Every piece, in the tree's order.
    pub(crate) fn pieces(&self) -> impl Iterator<Item = &Piece> {
        self.tree.iter()
    }

    /// The least time from the cell at `at` over every piece, with the
    /// piece's facility: on a tie, the lowest facility. `None` when no
    /// piece is within the off-road reach or `limit_s`.
    pub(crate) fn fastest<'a>(
        &'a self,
        search: &mut Search<'a>,
        local: &Local,
        at: [f64; 2],
        off_road: OffRoad,
        limit_s: f64,
    ) -> Option<(f64, u32)> {
        search.reset();
        let key = |node: &RTreeNode<Piece>| -> Option<f64> {
            match node {
                RTreeNode::Leaf(piece) => piece
                    .cost(local, at, off_road)
                    .map(|(cost, _)| cost)
                    .filter(|cost| *cost <= limit_s),
                RTreeNode::Parent(parent) => {
                    let envelope = parent.envelope();
                    let planar = box_distance(&envelope, local, at);
                    let bound = off_road.s_per_m * planar + f64::from(envelope.lower()[2]);
                    (planar <= off_road.max_m && bound <= limit_s).then_some(bound)
                }
            }
        };
        for child in self.tree.root().children() {
            if let Some(k) = key(child) {
                search.push(k, child);
            }
        }
        let mut best: Option<(f64, u32)> = None;
        while let Some(entry) = search.heap.pop() {
            if best.is_some_and(|(cost, _)| entry.key > cost) {
                break;
            }
            match entry.node {
                RTreeNode::Leaf(piece) => {
                    let better = match best {
                        None => true,
                        Some((cost, facility)) => {
                            entry.key < cost || (entry.key == cost && piece.facility < facility)
                        }
                    };
                    if better {
                        best = Some((entry.key, piece.facility));
                    }
                }
                RTreeNode::Parent(parent) => {
                    for child in parent.children() {
                        if let Some(k) = key(child)
                            && best.is_none_or(|(cost, _)| k <= cost)
                        {
                            search.push(k, child);
                        }
                    }
                }
            }
        }
        best
    }

    /// The true distance from `at` to the nearest piece, if one is within
    /// `max_m`.
    pub(crate) fn nearest<'a>(
        &'a self,
        search: &mut Search<'a>,
        local: &Local,
        at: [f64; 2],
        max_m: f64,
    ) -> Option<f64> {
        search.reset();
        let key = |node: &RTreeNode<Piece>| -> Option<f64> {
            let distance = match node {
                RTreeNode::Leaf(piece) => piece.distance(local, at),
                RTreeNode::Parent(parent) => box_distance(&parent.envelope(), local, at),
            };
            (distance <= max_m).then_some(distance)
        };
        for child in self.tree.root().children() {
            if let Some(k) = key(child) {
                search.push(k, child);
            }
        }
        while let Some(entry) = search.heap.pop() {
            match entry.node {
                RTreeNode::Leaf(_) => return Some(entry.key),
                RTreeNode::Parent(parent) => {
                    for child in parent.children() {
                        if let Some(k) = key(child) {
                            search.push(k, child);
                        }
                    }
                }
            }
        }
        None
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

/// The timed stretches of every edge the outcomes reach, by edge.
fn timings(outcomes: &[IsochroneOutcome], reverse: bool, max_time_s: f64) -> Vec<(u32, Timing)> {
    let mut timings = Vec::new();
    for outcome in outcomes {
        for (index, edge) in outcome.reached.iter().enumerate() {
            let d = outcome
                .edge_durations_s
                .get(index)
                .map_or(0.0, |d| f64::from(*d).max(0.0));
            let t = edge.duration_s;
            let facility = u32::from(edge.origins[1]);
            let timing = if !reverse {
                // `t` at the edge's end; an origin's own edge starts where
                // its time is zero.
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
            };
            timings.push((edge.edge, timing));
        }
        for crossing in &outcome.crossings {
            let (start, end) = (crossing.start_fraction, crossing.end_fraction);
            let span = (end - start).abs();
            let rate = if span > 0.0 {
                (max_time_s - crossing.start_metric) / span
            } else {
                0.0
            };
            let facility = u32::from(crossing.origin);
            let timing = if !reverse {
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
            };
            timings.push((crossing.edge, timing));
        }
    }
    timings.retain(|(_, timing)| timing.lo <= timing.hi && timing.lo.is_finite());
    timings.sort_by(|(left_edge, left), (right_edge, right)| {
        left_edge.cmp(right_edge).then_with(|| {
            [left.lo, left.hi, left.a, left.b]
                .iter()
                .zip([right.lo, right.hi, right.a, right.b].iter())
                .map(|(l, r)| l.total_cmp(r))
                .find(|order| order.is_ne())
                .unwrap_or(Ordering::Equal)
                .then(left.facility.cmp(&right.facility))
        })
    });
    timings.dedup();
    timings
}

/// Cuts every reached stretch a walker may join into pieces near the raster
/// (see the module docs), appended to `out` in edge order. Edges are cut in
/// parallel chunks and joined in order, so the pieces never depend on the
/// thread count.
pub(crate) fn cut_pieces(
    view: &PackageGraphView,
    outcomes: &[IsochroneOutcome],
    reverse: bool,
    max_time_s: f64,
    frame: &Frame,
    out: &mut Vec<Piece>,
) {
    use rayon::prelude::*;
    let timings = timings(outcomes, reverse, max_time_s);
    // Each edge's run of timings.
    let mut groups = Vec::new();
    let mut at = 0;
    while at < timings.len() {
        let edge = timings[at].0;
        let end = timings[at..]
            .iter()
            .position(|(other, _)| *other != edge)
            .map_or(timings.len(), |offset| at + offset);
        groups.push(&timings[at..end]);
        at = end;
    }
    let chunks: Vec<Vec<Piece>> = groups
        .par_chunks(4_096)
        .map(|chunk| {
            let mut cutter = Cutter::default();
            let mut pieces = Vec::new();
            for group in chunk {
                cutter.cut(view, group, frame, &mut pieces);
            }
            pieces
        })
        .collect();
    out.reserve(chunks.iter().map(Vec::len).sum());
    for chunk in chunks {
        out.extend(chunk);
    }
}

/// Scratch buffers for cutting one edge after another.
#[derive(Default)]
struct Cutter {
    shape: Vec<wayfarer_package::GeoPoint>,
    fractions: Vec<f64>,
    plane: Vec<[f64; 2]>,
}

impl Cutter {
    /// The pieces of one edge's timings (all for the same edge).
    fn cut(
        &mut self,
        view: &PackageGraphView,
        group: &[(u32, Timing)],
        frame: &Frame,
        out: &mut Vec<Piece>,
    ) {
        let edge = group[0].0;
        let Some(record) = view.request().leg_record(edge) else {
            return;
        };
        if !crate::access::exit_allowed_on(&record, true) {
            return;
        }
        let Self {
            shape,
            fractions,
            plane,
        } = self;
        view.routing_package().view().edge_shape(edge, shape);
        if shape.is_empty() {
            return;
        }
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
        if !frame.overlaps_region([bx0, bx1], [by0, by1]) {
            return;
        }
        // Fractions of the shape's length at each point.
        fractions.clear();
        fractions.push(0.0);
        let mut total = 0.0;
        for pair in shape.windows(2) {
            total += wayfarer_package::math::haversine_m(
                (pair[0].lat, pair[0].lng),
                (pair[1].lat, pair[1].lng),
                EARTH_RADIUS_M,
            );
            fractions.push(total);
        }
        if total > 0.0 {
            fractions.iter_mut().for_each(|length| *length /= total);
        }
        for (_, timing) in group {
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
        let (cost, walked) = road.cost(&FLAT, [500.0, 100.0], OFF_ROAD).unwrap();
        let k: f64 = 0.1;
        let w: f64 = 2.0;
        let s = 500.0 - k * 100.0 / (w * w - k * k).sqrt();
        let expected = k * s + w * (100.0f64.powi(2) + (s - 500.0).powi(2)).sqrt();
        assert!((cost - expected).abs() < 1e-6, "{cost} {expected}");
        assert!(walked > 100.0 && walked < 100.2);
        // Better than walking straight down to x = 500.
        assert!(cost < 50.0 + 200.0);
        // On the road, the cost is the road's time.
        let (on_road, _) = road.cost(&FLAT, [300.0, 0.0], OFF_ROAD).unwrap();
        assert!((on_road - 30.0).abs() < 1e-9);
        // Beyond the reach, nothing.
        assert!(road.cost(&FLAT, [500.0, 1_500.0], OFF_ROAD).is_none());
    }

    #[test]
    fn the_walk_is_never_shorter_than_its_plane_bound() {
        let road = piece([10.0, 20.0], [-5.0, 30.0], [3.0, 9.0]);
        for (x, y) in [(0.0, 0.0), (50.0, 50.0), (15.0, 12.0), (-40.0, 60.0)] {
            let local = Local { sx: 1.3 };
            let (cost, walked) = road.cost(&local, [x, y], OFF_ROAD).unwrap();
            let bound = box_distance(&road.envelope(), &local, [x, y]);
            assert!(walked + 1e-9 >= bound);
            assert!(cost + 1e-9 >= OFF_ROAD.s_per_m * bound + 3.0);
            assert!(road.distance(&local, [x, y]) <= walked + 1e-9);
        }
    }

    #[test]
    fn the_index_finds_the_brute_force_minimum() {
        let mut pieces = Vec::new();
        let mut state = 12_345u64;
        let mut next = || {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((state >> 33) as f64 / (1u64 << 31) as f64) as f32
        };
        for facility in 0..500 {
            let (x, y) = (next() * 5_000.0, next() * 5_000.0);
            let t = next() * 600.0;
            pieces.push(Piece {
                x: [x, x + next() * 200.0 - 100.0],
                y: [y, y + next() * 200.0 - 100.0],
                t: [t, t + next() * 60.0],
                facility,
            });
        }
        let index = PieceIndex::new(pieces.clone());
        let local = Local { sx: 1.1 };
        let mut search = Search::default();
        for _ in 0..200 {
            let at = [f64::from(next()) * 5_000.0, f64::from(next()) * 5_000.0];
            let brute = pieces
                .iter()
                .filter_map(|piece| {
                    piece
                        .cost(&local, at, OFF_ROAD)
                        .map(|(cost, _)| (cost, piece.facility))
                })
                .filter(|(cost, _)| *cost <= 3_000.0)
                .min_by(|l, r| l.0.total_cmp(&r.0).then(l.1.cmp(&r.1)));
            let found = index.fastest(&mut search, &local, at, OFF_ROAD, 3_000.0);
            assert_eq!(found, brute);
            let nearest = pieces
                .iter()
                .map(|piece| piece.distance(&local, at))
                .filter(|d| *d <= OFF_ROAD.max_m)
                .min_by(f64::total_cmp);
            assert_eq!(
                index.nearest(&mut search, &local, at, OFF_ROAD.max_m),
                nearest
            );
        }
    }
}
