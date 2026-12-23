//! A layer's points, kept apart from its lines.

use super::*;
use std::ops::Range;

/// Lines per block of [`LayerPoints`].
pub(crate) const BLOCK_LINES: usize = 4096;

/// A line point: its E7 position and source node, 16 bytes (a layer has
/// tens of millions). Line points are the node store's `i32` E7 values, or
/// crossings inserted between them, so they fit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RawPoint {
    /// Latitude and longitude.
    pub(crate) position: [i32; 2],
    /// [`NO_SOURCE_NODE`] for none.
    source_node_id: i64,
}

const NO_SOURCE_NODE: i64 = i64::MIN;

impl RawPoint {
    pub(crate) fn new(position: [i32; 2], source_node_id: Option<i64>) -> Self {
        assert_ne!(
            source_node_id,
            Some(NO_SOURCE_NODE),
            "source node id out of range"
        );
        Self {
            position,
            source_node_id: source_node_id.unwrap_or(NO_SOURCE_NODE),
        }
    }

    pub(crate) fn key(&self) -> PointKey {
        let [lat, lng] = self.position.map(i64::from);
        PointKey { lat, lng }
    }

    pub(crate) fn source_node_id(&self) -> Option<i64> {
        (self.source_node_id != NO_SOURCE_NODE).then_some(self.source_node_id)
    }
}

/// Every line's points, line after line, no two in a row at the same
/// position. A line has at least two, or none: it had no length and gets no
/// edge.
///
/// The passes over a layer read the points in line order and look segments
/// up by line, so the points of [`BLOCK_LINES`] lines share one vector. The
/// blocks are freed one by one as the edges are written.
pub(crate) struct LayerPoints {
    /// Where each line's points start, counted over the layer, and the point
    /// count.
    offsets: Vec<u32>,
    blocks: Vec<Vec<RawPoint>>,
}

impl LayerPoints {
    /// Takes the geometry and node chains out of `lines`.
    pub(crate) fn take_from(lines: &mut [SharedLineInput]) -> Self {
        let taken = lines
            .par_chunks_mut(BLOCK_LINES)
            .map(|lines| {
                let count = lines.iter().map(|line| line.geometry.len()).sum::<usize>();
                // Some room for the crossings `insert` adds.
                let mut points = Vec::with_capacity(count + count / 128);
                let line_ends = lines
                    .iter_mut()
                    .map(|line| {
                        take_line_points(line, &mut points);
                        points.len()
                    })
                    .collect::<Vec<_>>();
                (points, line_ends)
            })
            .collect::<Vec<_>>();
        let mut offsets = Vec::with_capacity(lines.len() + 1);
        let mut blocks = Vec::with_capacity(taken.len());
        let mut before = 0;
        offsets.push(0);
        for (points, line_ends) in taken {
            offsets.extend(line_ends.iter().map(|end| point_offset(before + end)));
            before += points.len();
            blocks.push(points);
        }
        Self { offsets, blocks }
    }

    pub(crate) fn line_count(&self) -> usize {
        self.offsets.len() - 1
    }

    pub(crate) fn point_count(&self) -> usize {
        self.offsets[self.line_count()] as usize
    }

    /// The line's points, by their place among the layer's.
    pub(crate) fn range(&self, line: usize) -> Range<usize> {
        self.offsets[line] as usize..self.offsets[line + 1] as usize
    }

    pub(crate) fn line(&self, line: usize) -> &[RawPoint] {
        let block = line / BLOCK_LINES;
        let block_start = self.offsets[block * BLOCK_LINES] as usize;
        let range = self.range(line);
        &self.blocks[block][range.start - block_start..range.end - block_start]
    }

    /// The positions of a line's segment: its first point, given by its place
    /// among the layer's, and the next.
    pub(crate) fn segment(&self, line: u32, point: u32) -> [[i32; 2]; 2] {
        let block = line as usize / BLOCK_LINES;
        let at = (point - self.offsets[block * BLOCK_LINES]) as usize;
        let ends = &self.blocks[block][at..at + 2];
        [ends[0].position, ends[1].position]
    }

    /// Adds points on segments, each given as (line, the segment's first
    /// point, position), in the order they come along the lines.
    pub(crate) fn insert(&mut self, added: &[(u32, u32, [i32; 2])]) {
        let offsets = &self.offsets;
        self.blocks
            .par_iter_mut()
            .enumerate()
            .for_each(|(block, points)| {
                let first_line = block * BLOCK_LINES;
                let lines_before =
                    |lines: usize| added.partition_point(|&(line, ..)| (line as usize) < lines);
                let added =
                    &added[lines_before(first_line)..lines_before(first_line + BLOCK_LINES)];
                // From the back, so that each stretch between two added points
                // moves once.
                let mut unmoved = points.len();
                let mut filled = unmoved + added.len();
                points.resize(filled, RawPoint::new([0; 2], None));
                for &(_, point, position) in added.iter().rev() {
                    let after = (point - offsets[first_line]) as usize + 1;
                    filled -= unmoved - after;
                    points.copy_within(after..unmoved, filled);
                    unmoved = after;
                    filled -= 1;
                    points[filled] = RawPoint::new(position, None);
                }
            });
        let mut added = added.iter().peekable();
        let mut moved_by = 0;
        for (line, offset) in self.offsets.iter_mut().enumerate() {
            while added.next_if(|&&(at, ..)| (at as usize) < line).is_some() {
                moved_by += 1;
            }
            *offset = point_offset(*offset as usize + moved_by);
        }
    }

    /// The blocks across the pool, each with its index and its points' places
    /// among the layer's.
    pub(crate) fn into_blocks(
        self,
    ) -> impl IndexedParallelIterator<Item = (usize, Range<usize>, Vec<RawPoint>)> {
        let offsets = self.offsets;
        self.blocks
            .into_par_iter()
            .enumerate()
            .map(move |(block, points)| {
                let start = offsets[block * BLOCK_LINES] as usize;
                (block, start..start + points.len(), points)
            })
    }

    /// Frees the points of the lines from `line` on, the first of a block.
    pub(crate) fn free_from(&mut self, line: usize) {
        debug_assert_eq!(line % BLOCK_LINES, 0, "whole blocks are freed");
        self.blocks.truncate(line.div_ceil(BLOCK_LINES));
    }
}

fn point_offset(offset: usize) -> u32 {
    u32::try_from(offset).expect("a layer's points fit in u32")
}

/// Appends the line's points to `points`, or none when it has no length.
fn take_line_points(line: &mut SharedLineInput, points: &mut Vec<RawPoint>) {
    let geometry = std::mem::take(&mut line.geometry);
    let node_chain = std::mem::take(&mut line.node_chain);
    let start = points.len();
    let mut last = None;
    for (index, &(lat, lng)) in geometry.iter().enumerate() {
        let position = e7(PointKey {
            lat: to_fixed(lat),
            lng: to_fixed(lng),
        });
        if last != Some(position) {
            points.push(RawPoint::new(position, node_chain.get(index).copied()));
            last = Some(position);
        }
    }
    if points.len() < start + 2 {
        points.truncate(start);
    }
}
