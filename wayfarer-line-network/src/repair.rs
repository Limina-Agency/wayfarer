//! Road-crossing repair: unnoded crossings of road segments found on a grid and
//! split at their intersection.

use super::*;
use std::cmp::Ordering;
use std::ops::Range;

const TOPOLOGY_REPAIR_GRID_SIZE: i32 = 10_000;
const TOPOLOGY_REPAIR_INTERSECTION_EPSILON: f64 = 1e-9;

/// A road segment under test, its ends at E7 coordinates.
#[derive(Debug, Clone, Copy)]
struct RepairSegment {
    line: u32,
    /// Its first point, by its place among the layer's.
    point: u32,
    a: [i32; 2],
    b: [i32; 2],
}

impl RepairSegment {
    fn cell_rect(&self) -> CellRect {
        CellRect::new(self.a.map(grid_cell), self.b.map(grid_cell))
    }
}

/// The grid cells a segment's bounding box covers: rows are latitudes and
/// columns longitudes, E7 over [`TOPOLOGY_REPAIR_GRID_SIZE`].
#[derive(Debug, Clone, Copy)]
struct CellRect {
    low: [i32; 2],
    high: [i32; 2],
}

impl CellRect {
    /// The rectangle from the cells of the segment's ends.
    fn new(a: [i32; 2], b: [i32; 2]) -> Self {
        Self {
            low: [a[0].min(b[0]), a[1].min(b[1])],
            high: [a[0].max(b[0]), a[1].max(b[1])],
        }
    }

    /// Whether it covers more than [`LONG_SEGMENT_CELLS`] cells.
    fn is_long(&self) -> bool {
        let span = |axis: usize| i64::from(self.high[axis] - self.low[axis]) + 1;
        span(0) * span(1) > LONG_SEGMENT_CELLS
    }
}

/// Segments whose bounding box covers more cells than this are kept out of the
/// grid and tested on their own. A ferry across a sea spans some 10° by 12°,
/// 120 million cells: over a gigabyte of the grid for one segment.
const LONG_SEGMENT_CELLS: i64 = 4096;

/// An E7 coordinate's row or column.
fn grid_cell(value: i32) -> i32 {
    value.div_euclid(TOPOLOGY_REPAIR_GRID_SIZE)
}

/// A segment in one cell of a grid row.
#[derive(Debug, Clone, Copy, Default)]
struct Occupant {
    column: i32,
    line: u32,
    /// The segment's first point, by its place among the layer's.
    point: u32,
}

/// The cells each line's segments occupy, but for the long segments', bucketed
/// by row.
struct GridRows<'a> {
    points: &'a LayerPoints,
    first_row: i32,
}

impl BucketSource for GridRows<'_> {
    type Item = Occupant;

    fn items(&self, lines: Range<usize>, mut sink: impl FnMut(usize, Occupant)) {
        for line in lines {
            let mut cells = self
                .points
                .line(line)
                .iter()
                .map(|point| point.position.map(grid_cell));
            let Some(mut from) = cells.next() else {
                continue;
            };
            for (point, to) in self.points.range(line).zip(cells) {
                let rect = CellRect::new(from, to);
                from = to;
                if rect.is_long() {
                    continue;
                }
                for row in rect.low[0]..rect.high[0] + 1 {
                    for column in rect.low[1]..rect.high[1] + 1 {
                        let occupant = Occupant {
                            column,
                            line: line as u32,
                            point: point as u32,
                        };
                        sink((row - self.first_row) as usize, occupant);
                    }
                }
            }
        }
    }
}

/// A segment that covers more than [`LONG_SEGMENT_CELLS`] cells.
struct LongSegment {
    rect: CellRect,
    segment: RepairSegment,
}

/// The layer's lowest and highest latitudes, and its long segments.
#[derive(Default)]
struct LayerExtent {
    latitudes: Option<(i32, i32)>,
    long: Vec<LongSegment>,
}

impl LayerExtent {
    fn of(points: &LayerPoints) -> Self {
        line_groups(points.line_count())
            .fold(Self::default, |mut extent, lines| {
                for line in lines {
                    extent.add_line(line, points.range(line).start, points.line(line));
                }
                extent
            })
            .reduce(Self::default, |mut extent, mut more| {
                extent.latitudes = match (extent.latitudes, more.latitudes) {
                    (Some((low, high)), Some((more_low, more_high))) => {
                        Some((low.min(more_low), high.max(more_high)))
                    }
                    (one, other) => one.or(other),
                };
                extent.long.append(&mut more.long);
                extent
            })
    }

    fn add_line(&mut self, line: usize, first_point: usize, points: &[RawPoint]) {
        let Some(first) = points.first() else {
            return;
        };
        let (mut low, mut high) = self
            .latitudes
            .unwrap_or((first.position[0], first.position[0]));
        for point in points {
            low = low.min(point.position[0]);
            high = high.max(point.position[0]);
        }
        self.latitudes = Some((low, high));
        for (index, ends) in points.windows(2).enumerate() {
            let segment = RepairSegment {
                line: line as u32,
                point: (first_point + index) as u32,
                a: ends[0].position,
                b: ends[1].position,
            };
            // More than 4096 cells take over 64 on one axis.
            let far = |axis: usize| {
                segment.a[axis].abs_diff(segment.b[axis]) >= 32 * TOPOLOGY_REPAIR_GRID_SIZE as u32
            };
            if far(0) || far(1) {
                let rect = segment.cell_rect();
                if rect.is_long() {
                    self.long.push(LongSegment { rect, segment });
                }
            }
        }
    }
}

/// What a pair test reads of a line.
struct LineIdentity {
    feature_id: i64,
    plane: u32,
}

/// What the crossing tests read: the layer's points, and each line's feature
/// and plane.
struct RepairLayer<'a> {
    points: &'a LayerPoints,
    lines: Vec<LineIdentity>,
    planes: &'a LinePlanes,
}

impl RepairLayer<'_> {
    fn segment(&self, line: u32, point: u32) -> RepairSegment {
        let [a, b] = self.points.segment(line, point);
        RepairSegment { line, point, a, b }
    }
}

pub(crate) fn repair_road_crossings(
    lines: &[SharedLineInput],
    planes: &LinePlanes,
    points: &mut LayerPoints,
    stats: &mut SharedLineNetworkStats,
) {
    let road_lines = (0..lines.len())
        .filter(|&line| !points.range(line).is_empty())
        .count();
    stats.topology_repair_input_road_lines += road_lines;
    let segment_count = points.point_count() - road_lines;
    if segment_count < 2 {
        return;
    }
    u32::try_from(lines.len()).expect("road line count fits in u32");

    // The grid's rows, each with the segments in its cells, in segment order
    // (line, then segment within it). A segment is read back from its line
    // when its cell is tested, so no array of every segment is held next to
    // the rows, and a row's cells are only told apart when its turn comes.
    let LayerExtent {
        latitudes,
        mut long,
    } = LayerExtent::of(points);
    let (low_lat, high_lat) = latitudes.expect("the layer has segments");
    let first_row = grid_cell(low_lat);
    let rows = Buckets::fill(
        lines.len(),
        (grid_cell(high_lat) - first_row) as usize + 1,
        &GridRows { points, first_row },
    );
    // By their lowest row, which ends a search for those that reach a row.
    long.sort_unstable_by_key(|long| long.rect.low[0]);
    let layer = RepairLayer {
        points,
        lines: lines
            .par_iter()
            .zip(&planes.of_line)
            .map(|(line, &plane)| LineIdentity {
                feature_id: line.feature_id,
                plane,
            })
            .collect(),
        planes,
    };

    // Rows are tested in parallel. Each pair is tested in exactly one cell,
    // the counters only add up, and the insertions are sorted below, so
    // neither depends on the order cells are visited in.
    let mut tally = (0..rows.len())
        .into_par_iter()
        .fold(RepairTally::default, |mut tally, row| {
            tally.test_row(first_row + row as i32, rows.bucket(row), &long, &layer);
            tally
        })
        .reduce(RepairTally::default, RepairTally::merge);
    drop(rows);
    // Long segments against each other: those whose cell rectangles meet,
    // found by sweeping them by their lowest row.
    let long_tally = (0..long.len())
        .into_par_iter()
        .fold(RepairTally::default, |mut tally, at| {
            let LongSegment { rect, segment } = &long[at];
            for other in &long[at + 1..] {
                if other.rect.low[0] > rect.high[0] {
                    break;
                }
                if other.rect.low[1] <= rect.high[1] && rect.low[1] <= other.rect.high[1] {
                    tally.checked_segment_pairs += 1;
                    tally.test_pair(segment, &other.segment, &layer);
                }
            }
            tally
        })
        .reduce(RepairTally::default, RepairTally::merge);
    drop(long);
    drop(layer);
    tally = tally.merge(long_tally);
    stats.topology_repair_checked_segment_pairs += tally.checked_segment_pairs;
    stats.topology_repair_skipped_same_feature += tally.skipped_same_feature;
    stats.topology_repair_skipped_incompatible_plane += tally.skipped_incompatible_plane;
    stats.topology_repair_skipped_endpoint_touches += tally.skipped_endpoint_touches;
    stats.topology_repair_repaired_crossings += tally.repaired_crossings;

    let mut insertions = tally.insertions;
    if insertions.is_empty() {
        return;
    }
    // Several lines can cross a segment at one point.
    insertions.sort_unstable();
    insertions.dedup();
    // Along each segment, in the order its line meets them.
    for crossings in insertions.chunk_by_mut(|left, right| (left.0, left.1) == (right.0, right.1)) {
        let (line, point, _) = crossings[0];
        let [start, end] = points.segment(line, point).map(from_e7);
        let position =
            |crossing: [i32; 2]| point_position_along_segment(start, end, from_e7(crossing));
        crossings.sort_by(|left, right| position(left.2).total_cmp(&position(right.2)));
    }
    let inserted_nodes = insertions
        .iter()
        .map(|&(line, _, position)| (position, planes.of_line[line as usize]))
        .collect::<FxHashSet<_>>();
    stats.topology_repair_inserted_topology_nodes += inserted_nodes.len();
    stats.topology_repair_split_edges += insertions.len();
    points.insert(&insertions);
}

/// One row group's share of [`repair_road_crossings`]: its counters and the
/// crossing points it found, as (line, the
/// segment's first point, E7 position).
#[derive(Default)]
struct RepairTally {
    checked_segment_pairs: usize,
    skipped_same_feature: usize,
    skipped_incompatible_plane: usize,
    skipped_endpoint_touches: usize,
    repaired_crossings: usize,
    insertions: Vec<(u32, u32, [i32; 2])>,
    scratch: RowScratch,
}

/// Buffers reused from row to row.
#[derive(Default)]
struct RowScratch {
    /// The row's occupants, cell after cell.
    occupants: Vec<Occupant>,
    column_starts: Vec<u32>,
    /// The segments of the cell under test.
    cell: Vec<CellSegment>,
}

/// A segment of the cell under test.
struct CellSegment {
    /// Its bounding box, E7.
    low: [i32; 2],
    high: [i32; 2],
    /// Whether the cell is in the lowest row (bit 0) and the lowest column
    /// (bit 1) the segment's bounding box covers.
    starts: u8,
    segment: RepairSegment,
}

impl RepairTally {
    /// Tests the segments of a row's cells against each other, and against
    /// the long segments that reach the row.
    fn test_row(
        &mut self,
        row: i32,
        occupants: &[Occupant],
        long: &[LongSegment],
        layer: &RepairLayer<'_>,
    ) {
        let mut scratch = std::mem::take(&mut self.scratch);
        scratch.group_by_column(occupants);
        for cell in scratch
            .occupants
            .chunk_by(|left, right| left.column == right.column)
        {
            if cell.len() > 1 {
                self.test_cell(row, cell, &mut scratch.cell, layer);
            }
        }
        // A pair with a long segment is tested in the one cell it would have
        // been tested in had the long segment occupied its cells.
        for LongSegment { rect, segment } in long {
            if rect.low[0] > row {
                break;
            }
            if rect.high[0] < row {
                continue;
            }
            let occupants = &scratch.occupants;
            let start = occupants.partition_point(|occupant| occupant.column < rect.low[1]);
            let end = occupants.partition_point(|occupant| occupant.column <= rect.high[1]);
            for occupant in &occupants[start..end] {
                let other = layer.segment(occupant.line, occupant.point);
                let other_rect = other.cell_rect();
                let first_shared = [0, 1].map(|axis| rect.low[axis].max(other_rect.low[axis]));
                if first_shared == [row, occupant.column] {
                    self.checked_segment_pairs += 1;
                    self.test_pair(segment, &other, layer);
                }
            }
        }
        self.scratch = scratch;
    }

    fn test_cell(
        &mut self,
        row: i32,
        occupants: &[Occupant],
        cell: &mut Vec<CellSegment>,
        layer: &RepairLayer<'_>,
    ) {
        let cell_start = [row, occupants[0].column]
            .map(|cell| i64::from(cell) * i64::from(TOPOLOGY_REPAIR_GRID_SIZE));
        cell.clear();
        cell.extend(occupants.iter().map(|occupant| {
            let segment = layer.segment(occupant.line, occupant.point);
            let RepairSegment { a, b, .. } = segment;
            let low = [a[0].min(b[0]), a[1].min(b[1])];
            CellSegment {
                low,
                high: [a[0].max(b[0]), a[1].max(b[1])],
                starts: u8::from(i64::from(low[0]) >= cell_start[0])
                    | u8::from(i64::from(low[1]) >= cell_start[1]) << 1,
                segment,
            }
        }));
        for (at, left) in cell.iter().enumerate() {
            for right in &cell[at + 1..] {
                // A segment occupies every cell of its bounding box, so a pair
                // surfaces in each cell they share. Testing it only in the
                // lexicographically smallest shared cell keeps the work at one
                // test per pair without the set of every pair already seen —
                // which reached 52M entries, over a gigabyte, on a single
                // region. The shared cells are the intersection of two cell
                // rectangles, so that smallest cell is where one of the two
                // starts on each axis.
                if left.starts | right.starts != 0b11 {
                    continue;
                }
                self.checked_segment_pairs += 1;
                // Segments apart neither cross nor touch.
                let apart = |axis: usize| {
                    (left.low[axis] > right.high[axis]) | (right.low[axis] > left.high[axis])
                };
                if !(apart(0) | apart(1)) {
                    self.test_pair(&left.segment, &right.segment, layer);
                }
            }
        }
    }

    /// Tests a pair of segments, given in either order: the earlier one goes
    /// first.
    fn test_pair(&mut self, one: &RepairSegment, other: &RepairSegment, layer: &RepairLayer<'_>) {
        let (left, right) = match one.point.cmp(&other.point) {
            Ordering::Less => (one, other),
            _ => (other, one),
        };
        // Most pairs that meet are a line's consecutive segments.
        if left.line == right.line && left.b == right.a {
            return;
        }
        // At these shared ends the crossing's place along one of the segments
        // is an exact 0: no crossing. (At `b` of both it is a rounded 1.)
        let intersection = if left.a == right.a || left.a == right.b || left.b == right.a {
            None
        } else {
            proper_segment_intersection(
                from_e7(left.a),
                from_e7(left.b),
                from_e7(right.a),
                from_e7(right.b),
            )
        };
        let (left_line, right_line) = (
            &layer.lines[left.line as usize],
            &layer.lines[right.line as usize],
        );
        if left_line.feature_id == right_line.feature_id {
            if intersection.is_some() {
                self.skipped_same_feature += 1;
            }
            return;
        }
        if left_line.plane != right_line.plane || layer.planes.is_ferry[left_line.plane as usize] {
            if intersection.is_some() {
                self.skipped_incompatible_plane += 1;
            }
            return;
        }
        let Some(intersection) = intersection else {
            if left.a == right.a || left.a == right.b || left.b == right.a || left.b == right.b {
                self.skipped_endpoint_touches += 1;
            }
            return;
        };
        let intersection = e7(intersection);
        self.insertions.push((left.line, left.point, intersection));
        self.insertions
            .push((right.line, right.point, intersection));
        self.repaired_crossings += 1;
    }

    fn merge(mut self, mut other: Self) -> Self {
        self.checked_segment_pairs += other.checked_segment_pairs;
        self.skipped_same_feature += other.skipped_same_feature;
        self.skipped_incompatible_plane += other.skipped_incompatible_plane;
        self.skipped_endpoint_touches += other.skipped_endpoint_touches;
        self.repaired_crossings += other.repaired_crossings;
        self.insertions.append(&mut other.insertions);
        self
    }
}

impl RowScratch {
    /// Copies a row's occupants grouped by column, each column's in the order
    /// given (segment order).
    fn group_by_column(&mut self, occupants: &[Occupant]) {
        self.occupants.clear();
        let columns = occupants.iter().map(|occupant| occupant.column);
        let (Some(first), Some(last)) = (columns.clone().min(), columns.max()) else {
            return;
        };
        let width = (last - first) as usize + 1;
        if width > 4 * occupants.len() + 1024 {
            // A few segments far apart: counting would mostly walk empty
            // columns.
            self.occupants.extend_from_slice(occupants);
            self.occupants
                .sort_unstable_by_key(|occupant| (occupant.column, occupant.point));
            return;
        }
        let starts = &mut self.column_starts;
        starts.clear();
        starts.resize(width, 0);
        for occupant in occupants {
            starts[(occupant.column - first) as usize] += 1;
        }
        let mut before = 0;
        for start in starts.iter_mut() {
            before += std::mem::replace(start, before);
        }
        self.occupants.resize(occupants.len(), Occupant::default());
        for occupant in occupants {
            let at = &mut starts[(occupant.column - first) as usize];
            self.occupants[*at as usize] = *occupant;
            *at += 1;
        }
    }
}

fn from_e7([lat, lng]: [i32; 2]) -> PointKey {
    PointKey {
        lat: i64::from(lat),
        lng: i64::from(lng),
    }
}

fn segment_bboxes_overlap(a1: PointKey, a2: PointKey, b1: PointKey, b2: PointKey) -> bool {
    a1.lat.min(a2.lat) <= b1.lat.max(b2.lat)
        && b1.lat.min(b2.lat) <= a1.lat.max(a2.lat)
        && a1.lng.min(a2.lng) <= b1.lng.max(b2.lng)
        && b1.lng.min(b2.lng) <= a1.lng.max(a2.lng)
}

pub(crate) fn proper_segment_intersection(
    a1: PointKey,
    a2: PointKey,
    b1: PointKey,
    b2: PointKey,
) -> Option<PointKey> {
    if !segment_bboxes_overlap(a1, a2, b1, b2) {
        return None;
    }
    let ax = a1.lng as f64;
    let ay = a1.lat as f64;
    let bx = a2.lng as f64;
    let by = a2.lat as f64;
    let cx = b1.lng as f64;
    let cy = b1.lat as f64;
    let dx = b2.lng as f64;
    let dy = b2.lat as f64;
    let abx = bx - ax;
    let aby = by - ay;
    let cdx = dx - cx;
    let cdy = dy - cy;
    let denom = cross(abx, aby, cdx, cdy);
    if denom.abs() < f64::EPSILON {
        return None;
    }
    let acx = cx - ax;
    let acy = cy - ay;
    let t = cross(acx, acy, cdx, cdy) / denom;
    let u = cross(acx, acy, abx, aby) / denom;
    if t <= TOPOLOGY_REPAIR_INTERSECTION_EPSILON
        || t >= 1.0 - TOPOLOGY_REPAIR_INTERSECTION_EPSILON
        || u <= TOPOLOGY_REPAIR_INTERSECTION_EPSILON
        || u >= 1.0 - TOPOLOGY_REPAIR_INTERSECTION_EPSILON
    {
        return None;
    }
    let lat = (ay + t * aby).round() as i64;
    let lng = (ax + t * abx).round() as i64;
    let intersection = PointKey { lat, lng };
    if intersection == a1 || intersection == a2 || intersection == b1 || intersection == b2 {
        return None;
    }
    Some(intersection)
}

fn cross(ax: f64, ay: f64, bx: f64, by: f64) -> f64 {
    ax * by - ay * bx
}

fn point_position_along_segment(start: PointKey, end: PointKey, point: PointKey) -> f64 {
    let dx = (end.lng - start.lng) as f64;
    let dy = (end.lat - start.lat) as f64;
    if dx.abs() >= dy.abs() {
        if dx == 0.0 {
            0.0
        } else {
            (point.lng - start.lng) as f64 / dx
        }
    } else if dy == 0.0 {
        0.0
    } else {
        (point.lat - start.lat) as f64 / dy
    }
}
