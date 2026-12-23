//! The roads buckets are drawn from: which edges each bucket adds, and their
//! shapes.
//!
//! A contour's bucket lists every edge a smaller contour's does and more, so
//! the buckets are taken by size and each that holds the one before it adds
//! only its other edges ([`Step`]). Edges are read in shared info order, a
//! road's two directions from one shape, in parallel chunks. The first read
//! finds the reached area's bounds; its shapes are kept for drawing while
//! they fit [`KEPT_POINTS`], and read again where they do not.

use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};

use rayon::prelude::*;
use wayfarer_package::format::{EDGE_FLAG_SHAPE_REVERSED, Sections, ShapeReader};

use super::field::{Field, Line, Lines};
use super::{Bounds, distance};
use crate::package::SearchGraph;
use crate::raster::keys::sort_keys;
use crate::types::{GeoPoint, RouteIsochroneBucket};

/// The shape points kept from the bounds to the drawing: 32 MB, what the
/// largest field takes.
const KEPT_POINTS: usize = 2_000_000;
/// Edges read by one parallel task.
const CHUNK: usize = 4_096;
/// Fragments read by one parallel task.
const FRAGMENT_CHUNK: usize = 256;

/// One bucket's part of the drawing.
pub(super) struct Step {
    /// The bucket's place in the list.
    pub(super) bucket: usize,
    /// It holds every edge of the bucket the step before drew, so it is
    /// drawn over that one's edges.
    pub(super) continues: bool,
    /// The edges to draw, as `shared info << 32 | edge`, ascending.
    edges: Vec<u64>,
    chunks: Vec<EdgeChunk>,
    fragments: Vec<FragmentShapes>,
}

/// Consecutive edges of a step.
struct EdgeChunk {
    edges: Range<usize>,
    /// Their shapes, a longitude and a latitude per point, where they were
    /// kept.
    kept: Option<Lines>,
}

/// The shapes of up to [`FRAGMENT_CHUNK`] fragments' edges.
struct FragmentShapes {
    points: Vec<GeoPoint>,
    /// Where each fragment's points end.
    ends: Vec<usize>,
}

/// The steps that draw `buckets`, and the bounds of every edge they hold.
/// With `apart`, each bucket is drawn by itself, in the order given.
pub(super) fn plan(
    view: &SearchGraph<'_>,
    buckets: &[&RouteIsochroneBucket],
    apart: bool,
) -> (Vec<Step>, Bounds) {
    let mut order: Vec<usize> = (0..buckets.len()).collect();
    if !apart {
        order.sort_by_key(|bucket| buckets[*bucket].edge_ids.len());
    }
    let words = view.edge_count.div_ceil(64);
    let mut drawn = EdgeSet::new(words);
    let kept = AtomicUsize::new(0);
    let mut bounds = Bounds::default();
    let steps = order
        .into_iter()
        .map(|index| {
            let bucket = buckets[index];
            let mut held = EdgeSet::new(words);
            let mut others = Vec::new();
            let mut again = Vec::new();
            for edge_id in &bucket.edge_ids {
                let Some(edge) = view.edge_for_id(*edge_id) else {
                    continue;
                };
                if !held.insert(edge) {
                    continue;
                }
                if drawn.contains(edge) {
                    again.push(edge);
                } else {
                    others.push(edge);
                }
            }
            let continues = !apart && drawn.count > 0 && again.len() == drawn.count;
            if !continues {
                others.append(&mut again);
            }
            drawn = held;
            let edges = sort_keys(
                others
                    .into_par_iter()
                    .with_min_len(CHUNK)
                    .map(|edge| {
                        u64::from(view.edge_shared_info[edge as usize]) << 32 | u64::from(edge)
                    })
                    .collect(),
            );
            let (chunks, road_bounds) = read_chunks(view, &edges, &kept);
            let (fragments, fragment_bounds) = read_fragments(view, bucket);
            bounds.join(&road_bounds);
            bounds.join(&fragment_bounds);
            Step {
                bucket: index,
                continues,
                edges,
                chunks,
                fragments,
            }
        })
        .collect();
    (steps, bounds)
}

/// A set of edges.
struct EdgeSet {
    bits: Vec<u64>,
    count: usize,
}

impl EdgeSet {
    fn new(words: usize) -> Self {
        Self {
            bits: vec![0; words],
            count: 0,
        }
    }

    fn contains(&self, edge: u32) -> bool {
        self.bits[edge as usize / 64] >> (edge % 64) & 1 != 0
    }

    /// Adds `edge`; false when it was in the set.
    fn insert(&mut self, edge: u32) -> bool {
        let word = &mut self.bits[edge as usize / 64];
        let bit = 1 << (edge % 64);
        let new = *word & bit == 0;
        *word |= bit;
        self.count += usize::from(new);
        new
    }
}

/// Reads the shapes of `edges` once, chunk by chunk, for their bounds.
fn read_chunks(
    view: &SearchGraph<'_>,
    edges: &[u64],
    kept: &AtomicUsize,
) -> (Vec<EdgeChunk>, Bounds) {
    // Chunks that do not split a road, whose directions share a shape.
    let mut chunks = Vec::new();
    let mut start = 0;
    while start < edges.len() {
        let mut end = (start + CHUNK).min(edges.len());
        while end < edges.len() && edges[end] >> 32 == edges[end - 1] >> 32 {
            end += 1;
        }
        chunks.push(start..end);
        start = end;
    }
    let read: Vec<(EdgeChunk, Bounds)> = chunks
        .into_par_iter()
        .map(|range| {
            let lines = read(view, &edges[range.clone()]);
            let mut bounds = Bounds::default();
            for (lng, lat) in &lines.points {
                bounds.add(GeoPoint::new(*lat, *lng));
            }
            let count = lines.points.len();
            let fits = kept.fetch_add(count, Ordering::Relaxed) + count <= KEPT_POINTS;
            let chunk = EdgeChunk {
                edges: range,
                kept: fits.then_some(lines),
            };
            (chunk, bounds)
        })
        .collect();
    let mut bounds = Bounds::default();
    let chunks = read
        .into_iter()
        .map(|(chunk, chunk_bounds)| {
            bounds.join(&chunk_bounds);
            chunk
        })
        .collect();
    (chunks, bounds)
}

/// The shapes of `edges`, a longitude and a latitude per point.
fn read(sections: &Sections<'_>, edges: &[u64]) -> Lines {
    let mut reader = ShapeReader::new(sections);
    let mut shape = Vec::new();
    let mut read = Lines::default();
    read.lines.reserve(edges.len());
    read.points.reserve(2 * edges.len());
    let mut last = None;
    for key in edges {
        let (shared, edge) = ((key >> 32) as u32, *key as u32 as usize);
        let reversed = sections.edge_flags[edge] & EDGE_FLAG_SHAPE_REVERSED != 0;
        let (source, target) = (sections.edge_source(edge), sections.edge_target[edge]);
        let ends = if reversed {
            (target, source)
        } else {
            (source, target)
        };
        if last != Some((shared, ends)) {
            last = Some((shared, ends));
            reader.shared_shape(shared, ends.0, ends.1, &mut shape);
            read.points
                .extend(shape.iter().map(|point| (point.lng, point.lat)));
        }
        if shape.is_empty() {
            continue;
        }
        read.lines.push(Line {
            start: (read.points.len() - shape.len()) as u32,
            end: read.points.len() as u32,
            reversed,
        });
    }
    read
}

/// The shapes of the edges `bucket`'s fragments lie on, with their bounds.
fn read_fragments(
    view: &SearchGraph<'_>,
    bucket: &RouteIsochroneBucket,
) -> (Vec<FragmentShapes>, Bounds) {
    let shapes: Vec<FragmentShapes> = bucket
        .boundary_fragments
        .par_chunks(FRAGMENT_CHUNK)
        .map(|fragments| {
            let mut shapes = FragmentShapes {
                points: Vec::new(),
                ends: Vec::with_capacity(fragments.len()),
            };
            let mut shape = Vec::new();
            for fragment in fragments {
                if let Some(edge) = view.edge_for_id(fragment.edge_id) {
                    view.edge_shape(edge, &mut shape);
                    shapes.points.extend_from_slice(&shape);
                }
                shapes.ends.push(shapes.points.len());
            }
            shapes
        })
        .collect();
    let mut bounds = Bounds::default();
    for point in shapes.iter().flat_map(|shapes| &shapes.points) {
        bounds.add(*point);
    }
    (shapes, bounds)
}

impl Step {
    /// Lowers `field` to the step's edges. Once: the kept shapes are given
    /// away.
    pub(super) fn draw_edges(&mut self, view: &SearchGraph<'_>, field: &mut Field<'_>) {
        let grid = field.grid;
        let edges = &self.edges;
        field.draw(self.chunks.par_iter_mut().map(|chunk| {
            let mut lines = chunk
                .kept
                .take()
                .unwrap_or_else(|| read(view, &edges[chunk.edges.clone()]));
            for point in &mut lines.points {
                *point = grid.to_xy(GeoPoint::new(point.1, point.0));
            }
            lines.place(grid);
            lines
        }));
    }

    /// Lowers `field`, measured, to the fragments of `bucket`, this step's,
    /// each point with the walk-in reach left there at `walk_rate` metres
    /// per unit of the metric.
    pub(super) fn draw_fragments(
        &self,
        field: &mut Field<'_>,
        bucket: &RouteIsochroneBucket,
        walk_rate: f64,
    ) {
        let grid = field.grid;
        field.draw(
            self.fragments
                .par_iter()
                .zip(bucket.boundary_fragments.par_chunks(FRAGMENT_CHUNK))
                .map(|(shapes, fragments)| {
                    let mut lines = Lines::default();
                    let mut points = Vec::new();
                    let mut along = Vec::new();
                    let mut start = 0;
                    for (fragment, end) in fragments.iter().zip(&shapes.ends) {
                        points.clear();
                        points.extend(
                            shapes.points[start..*end]
                                .iter()
                                .map(|point| grid.to_xy(*point)),
                        );
                        start = *end;
                        let first = lines.points.len() as u32;
                        let (from, to) = (fragment.start_fraction, fragment.end_fraction);
                        // Each vertex's fraction along the edge, by planar length.
                        along.clear();
                        let mut total = 0.0;
                        for (index, point) in points.iter().enumerate() {
                            if index > 0 {
                                total += distance(points[index - 1], *point);
                            }
                            along.push(total);
                        }
                        // The walk-in reach left at fraction `at` of the edge. A
                        // reverse isochrone's fragment runs against the edge
                        // (`to < from`).
                        let reach = |at: f64| {
                            let metric = if (to - from).abs() > f64::EPSILON {
                                fragment.start_metric
                                    + (fragment.end_metric - fragment.start_metric) * (at - from)
                                        / (to - from)
                            } else {
                                fragment.end_metric
                            };
                            ((bucket.contour - metric) * walk_rate).clamp(0.0, grid.spread)
                        };
                        let mut push = |point: (f64, f64), at: f64| {
                            lines.points.push(point);
                            lines.reach.push(reach(at));
                        };
                        push(grid.to_xy(fragment.start), from);
                        if total > 0.0 {
                            let (low, high) = (from.min(to), from.max(to));
                            let inner = points
                                .iter()
                                .zip(&along)
                                .map(|(point, length)| (*point, length / total))
                                .filter(|(_, at)| low < *at && *at < high);
                            if from <= to {
                                inner.for_each(|(point, at)| push(point, at));
                            } else {
                                inner.rev().for_each(|(point, at)| push(point, at));
                            }
                        }
                        push(grid.to_xy(fragment.end), to);
                        lines.lines.push(Line {
                            start: first,
                            end: lines.points.len() as u32,
                            reversed: false,
                        });
                    }
                    lines.place(grid);
                    lines
                }),
        );
    }
}
