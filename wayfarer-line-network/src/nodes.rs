//! Which of a layer's points are one node: those that share a source node or
//! a snapped position.

use super::*;
use std::ops::Range;
use std::sync::atomic::{AtomicU32, Ordering};

/// The first of its node's points, for each point of a layer that shares its
/// node (itself, if it is the first), or [`ALONE`].
///
/// A position that recurs on lines of one plane is a node, whatever source
/// nodes are there. Of the points left, those of one source node are a node;
/// that source node may recur only at such a position, and the node then has
/// one point.
pub(crate) type FirstOfNode = Vec<u32>;

pub(crate) const ALONE: u32 = u32::MAX;

/// At most this many of a layer's points are grouped at a time, as each takes
/// 16 bytes meanwhile.
const SHARE_POINTS: usize = 1 << 24;

/// About how many points share a bucket: few enough that the hash table that
/// tells them apart stays in a core's cache.
const BUCKET_POINTS: usize = 4096;

/// At most this many buckets, as every one is a place in memory being
/// written.
const MAX_BUCKET_BITS: u32 = 11;

pub(crate) fn first_of_nodes(points: &LayerPoints, planes: &LinePlanes) -> FirstOfNode {
    let first = (0..points.point_count())
        .into_par_iter()
        .map(|_| AtomicU32::new(ALONE))
        .collect::<Vec<_>>();
    let shares = points.point_count().div_ceil(SHARE_POINTS);
    let split = |share: usize| HashSplit {
        share: share as u64,
        shares: shares as u64,
        bucket_bits: (points.point_count() / shares / BUCKET_POINTS)
            .max(1)
            .ilog2()
            .min(MAX_BUCKET_BITS),
    };
    for share in 0..shares {
        let split = split(share);
        let keyed = Buckets::fill(
            points.line_count(),
            1 << split.bucket_bits,
            &SnappedPoints {
                points,
                planes,
                split,
            },
        );
        (0..keyed.len())
            .into_par_iter()
            .for_each_init(EntryTable::default, |entries, bucket| {
                group_snapped(keyed.bucket(bucket), entries, &first);
            });
    }
    // The positions are all grouped before the first source node is.
    for share in 0..shares {
        let split = split(share);
        let keyed = Buckets::fill(
            points.line_count(),
            1 << split.bucket_bits,
            &SourcePoints { points, split },
        );
        (0..keyed.len())
            .into_par_iter()
            .for_each_init(EntryTable::default, |entries, bucket| {
                group_sources(keyed.bucket(bucket), entries, &first);
            });
    }
    first.into_iter().map(AtomicU32::into_inner).collect()
}

/// Groups points at one position in one plane.
fn group_snapped(keyed: &[SnappedPoint], entries: &mut EntryTable, first: &[AtomicU32]) {
    entries.reset(keyed.len());
    for (at, entry) in keyed.iter().enumerate() {
        let slot = entries.slot(entry.hash(), |other| {
            (keyed[other].position, keyed[other].plane) == (entry.position, entry.plane)
        });
        if *slot == EMPTY {
            *slot = at as u32;
            continue;
        }
        let of_node = keyed[*slot as usize].point;
        first[of_node as usize].store(of_node, Ordering::Relaxed);
        first[entry.point as usize].store(of_node, Ordering::Relaxed);
    }
}

/// Groups the points of one source node, but for those grouped by position.
fn group_sources(keyed: &[SourcePoint], entries: &mut EntryTable, first: &[AtomicU32]) {
    // A point has one source node, so no other thread changes these.
    let is_alone = |point: u32| first[point as usize].load(Ordering::Relaxed) == ALONE;
    let set = |point: u32, to: u32| first[point as usize].store(to, Ordering::Relaxed);
    entries.reset(keyed.len());
    for (at, entry) in keyed.iter().enumerate() {
        let slot = entries.slot(entry.hash(), |other| {
            keyed[other].source_node_id == entry.source_node_id
        });
        if *slot == EMPTY {
            *slot = at as u32;
            continue;
        }
        // The source node recurs. Its slot holds the first entry until an
        // entry not grouped by position is found: that one is flagged.
        if *slot & FIRST_OF_NODE == 0 {
            let earliest = keyed[*slot as usize].point;
            if is_alone(earliest) {
                set(earliest, earliest);
                *slot |= FIRST_OF_NODE;
            } else if is_alone(entry.point) {
                set(entry.point, entry.point);
                *slot = at as u32 | FIRST_OF_NODE;
                continue;
            }
        }
        if *slot & FIRST_OF_NODE != 0 && is_alone(entry.point) {
            set(entry.point, keyed[(*slot & !FIRST_OF_NODE) as usize].point);
        }
    }
}

/// The entries of a bucket by key: each key's entry, found by its hash. A
/// power of two of slots, at least twice as many as entries, probed in a row.
#[derive(Default)]
struct EntryTable {
    slots: Vec<u32>,
}

const EMPTY: u32 = u32::MAX;
/// The flag [`group_sources`] sets on an entry's index.
const FIRST_OF_NODE: u32 = 1 << 31;

impl EntryTable {
    fn reset(&mut self, entry_count: usize) {
        assert!(
            entry_count < FIRST_OF_NODE as usize,
            "a bucket's entries fit in 31 bits"
        );
        self.slots.clear();
        self.slots
            .resize((2 * entry_count).next_power_of_two(), EMPTY);
    }

    /// The slot of the key with this hash whose entry `is_key` accepts, or an
    /// empty one for it.
    fn slot(&mut self, hash: u64, is_key: impl Fn(usize) -> bool) -> &mut u32 {
        let mask = self.slots.len() - 1;
        let mut at = (hash as usize) & mask;
        while self.slots[at] != EMPTY && !is_key((self.slots[at] & !FIRST_OF_NODE) as usize) {
            at = (at + 1) & mask;
        }
        &mut self.slots[at]
    }
}

/// Which hashes a share of the points takes, and the bucket of each: from the
/// upper half of the hash, as [`EntryTable`] reads the lower.
#[derive(Clone, Copy)]
struct HashSplit {
    share: u64,
    shares: u64,
    bucket_bits: u32,
}

impl HashSplit {
    fn bucket(self, hash: u64) -> Option<usize> {
        let share = (((hash >> 32) & 0xffff) * self.shares) >> 16;
        (share == self.share).then_some((hash >> (u64::BITS - self.bucket_bits - 1) >> 1) as usize)
    }
}

/// A multiplication whose halves are folded, so every bit counts in every
/// other.
fn hash_of(key: u64) -> u64 {
    let product = u128::from(key ^ 0x2D35_8DCC_AA6C_78A5) * 0x9E37_79B9_7F4A_7C15;
    (product as u64) ^ (product >> 64) as u64
}

/// A point by its position and its line's plane.
#[derive(Clone, Copy)]
struct SnappedPoint {
    position: [i32; 2],
    plane: u32,
    point: u32,
}

impl SnappedPoint {
    fn hash(&self) -> u64 {
        let [lat, lng] = self.position.map(|value| u64::from(value as u32));
        hash_of(((lat << 32) | lng) ^ u64::from(self.plane).rotate_right(8))
    }
}

struct SnappedPoints<'a> {
    points: &'a LayerPoints,
    planes: &'a LinePlanes,
    split: HashSplit,
}

impl BucketSource for SnappedPoints<'_> {
    type Item = SnappedPoint;

    fn items(&self, lines: Range<usize>, mut sink: impl FnMut(usize, SnappedPoint)) {
        for line in lines {
            let plane = self.planes.of_line[line];
            for (index, point) in self.points.range(line).zip(self.points.line(line)) {
                let entry = SnappedPoint {
                    position: point.position,
                    plane,
                    point: index as u32,
                };
                if let Some(bucket) = self.split.bucket(entry.hash()) {
                    sink(bucket, entry);
                }
            }
        }
    }
}

/// A point by its source node.
#[derive(Clone, Copy)]
struct SourcePoint {
    source_node_id: i64,
    point: u32,
}

impl SourcePoint {
    fn hash(&self) -> u64 {
        hash_of(self.source_node_id as u64)
    }
}

struct SourcePoints<'a> {
    points: &'a LayerPoints,
    split: HashSplit,
}

impl BucketSource for SourcePoints<'_> {
    type Item = SourcePoint;

    fn items(&self, lines: Range<usize>, mut sink: impl FnMut(usize, SourcePoint)) {
        for line in lines {
            for (index, point) in self.points.range(line).zip(self.points.line(line)) {
                let Some(source_node_id) = point.source_node_id() else {
                    continue;
                };
                let entry = SourcePoint {
                    source_node_id,
                    point: index as u32,
                };
                if let Some(bucket) = self.split.bucket(entry.hash()) {
                    sink(bucket, entry);
                }
            }
        }
    }
}

/// A layer's anchors: the points its lines are split at, their ends and the
/// points of [`FirstOfNode`] with company, line after line.
pub(crate) struct LayerAnchors {
    /// Where each line's anchors start in `points`, and the anchor count.
    offsets: Vec<u32>,
    /// Where each line's edges start among the layer's, and the edge count: a
    /// line has an edge between each two consecutive anchors.
    edge_offsets: Vec<u32>,
    /// Each anchor's place among the layer's points.
    pub(crate) points: Vec<u32>,
}

impl LayerAnchors {
    pub(crate) fn new(points: &LayerPoints, first: &FirstOfNode) -> Self {
        let line_anchors = |line: usize| {
            let range = points.range(line);
            let (start, end) = (range.start, range.end);
            range
                .filter(move |&point| first[point] != ALONE || point == start || point + 1 == end)
                .map(|point| point as u32)
        };
        let (mut offsets, mut edge_offsets) = (
            Vec::with_capacity(points.line_count() + 1),
            Vec::with_capacity(points.line_count() + 1),
        );
        let counts = (0..points.line_count())
            .into_par_iter()
            .map(|line| line_anchors(line).count() as u32)
            .collect::<Vec<_>>();
        let group_lens = counts
            .chunks(LINE_GROUP)
            .map(|counts| counts.iter().map(|&count| count as usize).sum())
            .collect::<Vec<usize>>();
        // No more than the layer's points, whose places fit in u32.
        let (mut anchors, mut edges) = (0, 0);
        offsets.push(0);
        edge_offsets.push(0);
        for count in counts {
            anchors += count;
            edges += count.saturating_sub(1);
            offsets.push(anchors);
            edge_offsets.push(edges);
        }
        let points = collect_by_line_groups(points.line_count(), &group_lens, |lines| {
            lines.flat_map(line_anchors)
        });
        Self {
            offsets,
            edge_offsets,
            points,
        }
    }

    pub(crate) fn edge_count(&self) -> usize {
        self.edge_offset(self.edge_offsets.len() - 1)
    }

    /// Where the line's edges start among the layer's.
    pub(crate) fn edge_offset(&self, line: usize) -> usize {
        self.edge_offsets[line] as usize
    }

    /// The line's anchors, by their place in `points`.
    pub(crate) fn range(&self, line: usize) -> Range<usize> {
        self.offsets[line] as usize..self.offsets[line + 1] as usize
    }
}

/// Numbers the layer's topology nodes in the order the edges meet them
/// (start, then end, edge by edge), which is the order of their first anchors,
/// as consecutive edges share their anchor.
///
/// Returns each anchor's node id, and each node's point by id (its first
/// anchor's).
pub(crate) fn number_anchor_nodes(
    points: &LayerPoints,
    mut first: FirstOfNode,
    anchors: &LayerAnchors,
) -> (Vec<u32>, Vec<RawPoint>) {
    let mut node_of_anchor = Vec::with_capacity(anchors.points.len());
    let mut node_points = Vec::with_capacity(anchors.points.len());
    for line in 0..points.line_count() {
        let (start, line_points) = (points.range(line).start, points.line(line));
        for &anchor in &anchors.points[anchors.range(line)] {
            let first_point = first[anchor as usize];
            node_of_anchor.push(if first_point == ALONE || first_point == anchor {
                let node = node_points.len() as u32;
                node_points.push(line_points[anchor as usize - start]);
                // The node's other points come later and read its id here.
                first[anchor as usize] = node;
                node
            } else {
                first[first_point as usize]
            });
        }
    }
    (node_of_anchor, node_points)
}
