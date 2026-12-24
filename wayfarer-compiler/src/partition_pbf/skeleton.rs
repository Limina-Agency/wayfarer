//! The road skeleton of an extract, found by two sweeps over its ways: the
//! first finds which road nodes are in it, the second, with the refs'
//! locations, leaves its nodes, its pairs and the other road nodes, so that the
//! ways, the node ids and the locations can go.

use std::path::Path;
use std::sync::atomic::{AtomicU16, AtomicU64, Ordering};

use rayon::prelude::*;
use rustc_hash::FxHashSet;
use wayfarer_package::container_map::MapNodes;

use crate::road_extract::{
    NodeFinder, PackedWays, Spill, WayCoords, get_varint, put_varint, slot_location, unzigzag,
    zigzag,
};

/// Blocks of ways decoded at once.
const VISIT_BLOCKS: usize = 256;

/// A location packed in a `u64` (latitude high), and back.
fn pack((lat, lng): (i32, i32)) -> u64 {
    (u64::from(lat as u32) << 32) | u64::from(lng as u32)
}

pub(super) fn unpack(packed: u64) -> (i32, i32) {
    ((packed >> 32) as u32 as i32, packed as u32 as i32)
}

const NO_INDEX: u32 = u32::MAX;

/// Which road nodes are in the skeleton: the located ones that ways share
/// or that are the first or last located node of a way.
pub(super) struct SkeletonNodes {
    bits: Vec<u64>,
    /// The skeleton nodes before each word of `bits`.
    rank_before: Vec<u32>,
    count: usize,
}

impl SkeletonNodes {
    /// `shared` holds a bit per road node that ways refer to more than once,
    /// `missing` the ids of the road nodes without a location.
    pub(super) fn find(
        ids: &NodeFinder<'_>,
        shared: Vec<u64>,
        ways: &PackedWays,
        missing: &[i64],
    ) -> Self {
        let bits: Vec<AtomicU64> = shared.into_iter().map(AtomicU64::new).collect();
        let lost: FxHashSet<i64> = missing.iter().copied().collect();
        let is_located = |id: &&i64| lost.is_empty() || !lost.contains(*id);
        (0..ways.block_count()).into_par_iter().for_each_init(
            || (Vec::new(), Vec::new()),
            |(ends, found), block| {
                // Only the ends of a way need looking up.
                ends.clear();
                ways.each_in_block(block, &mut |_, way| {
                    ends.extend(way.refs.iter().find(is_located));
                    ends.extend(way.refs.iter().rfind(is_located));
                });
                ids.indices_of(ends, found);
                for end in found.iter() {
                    bits[*end as usize / 64].fetch_or(1 << (end % 64), Ordering::Relaxed);
                }
            },
        );
        let mut bits: Vec<u64> = bits.into_iter().map(AtomicU64::into_inner).collect();
        let mut found = Vec::new();
        ids.indices_of(missing, &mut found);
        for at in &found {
            bits[*at as usize / 64] &= !(1 << (at % 64));
        }
        let mut count = 0u32;
        let rank_before = bits
            .iter()
            .map(|word| {
                let before = count;
                count += word.count_ones();
                before
            })
            .collect();
        Self {
            bits,
            rank_before,
            count: count as usize,
        }
    }

    /// The rank of the road node at `at` among the skeleton's (its skeleton
    /// index), or [`NO_INDEX`] when it is none.
    fn index(&self, at: u32) -> u32 {
        let word = self.bits[at as usize / 64];
        let rank = self.rank_before[at as usize / 64];
        let bit = 1u64 << (at % 64);
        let index = rank + (word & (bit - 1)).count_ones();
        if word & bit != 0 { index } else { NO_INDEX }
    }
}

/// The skeleton, its nodes by index, and the road nodes between them.
pub(super) struct Skeleton {
    /// Each node's location ([`unpack`]).
    pub positions: Vec<u64>,
    /// The pairs each node is in, repeats counted: the size of containers.
    pub edges: Vec<u16>,
    /// The pairs in way order, packed ([`PairWriter`]).
    pairs: Spill,
    pub pair_count: usize,
    /// Every other located node, in runs between two skeleton nodes: per
    /// run the one before it on its way and its length, then each node's
    /// location, all as deltas.
    interiors: Spill,
}

/// What one block of ways leaves: its pairs, their count and its interiors.
type BlockFound = (PairWriter, usize, Vec<u8>);

impl Skeleton {
    /// `None` once `cancelled`. The pairs and the other nodes go to
    /// temporary files in `temp_dir`.
    pub(super) fn build(
        nodes: &SkeletonNodes,
        ids: &NodeFinder<'_>,
        ways: &PackedWays,
        coords: &WayCoords,
        temp_dir: &Path,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Result<Option<Self>, String> {
        let positions: Vec<AtomicU64> = (0..nodes.count).map(|_| AtomicU64::new(0)).collect();
        let edges: Vec<AtomicU16> = (0..nodes.count).map(|_| AtomicU16::new(0)).collect();
        type Lookups = (Vec<i64>, Vec<u32>);
        let sweep = |(refs, found): &mut Lookups, block: usize| -> BlockFound {
            let (mut pairs, mut pair_count) = (PairWriter::default(), 0usize);
            let mut inner = InteriorWriter::default();
            // Every ref's position, then its skeleton index, a block at a
            // time ([`NodeFinder`]).
            refs.clear();
            ways.each_in_block(block, &mut |_, way| refs.extend_from_slice(way.refs));
            ids.indices_of(refs, found);
            for at in found.iter_mut() {
                *at = nodes.index(*at);
            }
            let mut rest = found.as_slice();
            coords.each_in_block(ways, block, &mut |_, way, slots| {
                let indices = rest
                    .split_off(..way.refs.len())
                    .expect("a ref's index each");
                let mut previous: Option<u32> = None;
                for (index, slot) in indices.iter().zip(slots.as_chunks::<8>().0) {
                    let (index, Some(position)) = (*index, slot_location(slot)) else {
                        continue;
                    };
                    if index == NO_INDEX {
                        inner.run.push(position);
                        continue;
                    }
                    positions[index as usize].store(pack(position), Ordering::Relaxed);
                    if let Some(before) = previous {
                        inner.end_run(before);
                        if before != index {
                            pairs.push(before, index);
                            pair_count += 1;
                            for node in [before, index] {
                                let _ = edges[node as usize].try_update(
                                    Ordering::Relaxed,
                                    Ordering::Relaxed,
                                    |edges| edges.checked_add(1),
                                );
                            }
                        }
                    }
                    previous = Some(index);
                }
                // A way's last located node is a skeleton node.
                debug_assert!(inner.run.is_empty());
            });
            (pairs, pair_count, inner.bytes)
        };
        let mut pairs = Spill::new(temp_dir, "pairs")?;
        let mut interiors = Spill::new(temp_dir, "interiors")?;
        let mut pair_count = 0;
        let blocks = ways.block_count();
        let mut found: Vec<BlockFound> = Vec::new();
        for first in (0..blocks).step_by(VISIT_BLOCKS) {
            let batch = first..(first + VISIT_BLOCKS).min(blocks);
            // The batch before is written while this one is swept.
            let (written, next) = rayon::join(
                || push_blocks(&found, &mut pairs, &mut interiors),
                || {
                    batch
                        .into_par_iter()
                        .map_init(Lookups::default, sweep)
                        .collect()
                },
            );
            pair_count += written?;
            found = next;
            if cancelled() {
                return Ok(None);
            }
        }
        pair_count += push_blocks(&found, &mut pairs, &mut interiors)?;
        Ok(Some(Self {
            positions: positions.into_iter().map(AtomicU64::into_inner).collect(),
            edges: edges.into_iter().map(AtomicU16::into_inner).collect(),
            pairs,
            pair_count,
            interiors,
        }))
    }

    pub(super) fn position(&self, index: u32) -> (i32, i32) {
        unpack(self.positions[index as usize])
    }

    /// What `each` makes of every [`VISIT_BLOCKS`] blocks of pairs, in
    /// parallel, in order.
    pub(super) fn map_pairs<T: Send>(
        &self,
        each: impl Fn(PairBlocks<'_>) -> Result<T, String> + Sync + Send,
    ) -> Result<Vec<T>, String> {
        let blocks = self.pairs.block_count();
        (0..blocks.div_ceil(VISIT_BLOCKS))
            .into_par_iter()
            .map(|piece| {
                let first = piece * VISIT_BLOCKS;
                each(PairBlocks {
                    spill: &self.pairs,
                    blocks: first..(first + VISIT_BLOCKS).min(blocks),
                })
            })
            .collect()
    }

    /// Every pair `(a, b)`, `a < b`, folded in parallel.
    pub(super) fn fold_pairs<T: Send>(
        &self,
        init: impl Fn() -> T + Sync + Send,
        each: impl Fn(&mut T, u32, u32) + Sync + Send,
        merge: impl Fn(T, T) -> T,
    ) -> Result<T, String> {
        let found = self.map_pairs(|blocks| {
            let mut found = init();
            blocks.each(&mut |a, b| each(&mut found, a.min(b), a.max(b)))?;
            Ok(found)
        })?;
        Ok(found.into_iter().reduce(merge).unwrap_or_else(init))
    }
}

/// Some consecutive blocks of [`Skeleton::pairs`].
pub(super) struct PairBlocks<'a> {
    spill: &'a Spill,
    blocks: std::ops::Range<usize>,
}

impl PairBlocks<'_> {
    pub(super) fn each(self, each: &mut impl FnMut(u32, u32)) -> Result<(), String> {
        let mut bytes = Vec::new();
        for block in self.blocks {
            self.spill.read(block, &mut bytes)?;
            each_pair(&bytes, &mut *each);
        }
        Ok(())
    }
}

/// Packs pairs of nodes as deltas: on a way, a pair starts where the one
/// before it ends, and most nodes are near by number (a pair of Europe's
/// takes 3 to 4 bytes).
#[derive(Default)]
pub(super) struct PairWriter {
    bytes: Vec<u8>,
    last: i64,
}

impl PairWriter {
    pub(super) fn push(&mut self, a: u32, b: u32) {
        let (a, b) = (i64::from(a), i64::from(b));
        put_varint(&mut self.bytes, zigzag(a - self.last));
        put_varint(&mut self.bytes, zigzag(b - a));
        self.last = b;
    }

    /// The pairs for [`each_pair`].
    pub(super) fn finish(mut self) -> Vec<u8> {
        self.bytes.shrink_to_fit();
        self.bytes
    }
}

/// Calls `each` with the pairs a [`PairWriter`] packed, as they were pushed.
pub(super) fn each_pair(bytes: &[u8], mut each: impl FnMut(u32, u32)) {
    let (mut at, mut last) = (0, 0i64);
    while at < bytes.len() {
        let a = last + unzigzag(get_varint(bytes, &mut at));
        last = a + unzigzag(get_varint(bytes, &mut at));
        each(a as u32, last as u32);
    }
}

/// Appends blocks to the spills of the pairs and the interiors: the pairs
/// written.
fn push_blocks(
    found: &[BlockFound],
    pairs: &mut Spill,
    interiors: &mut Spill,
) -> Result<usize, String> {
    let mut count = 0;
    for (block_pairs, block_count, inner) in found {
        pairs.push(&block_pairs.bytes)?;
        interiors.push(inner)?;
        count += block_count;
    }
    Ok(count)
}

/// Packs one block's [`Skeleton::interiors`].
#[derive(Default)]
struct InteriorWriter {
    bytes: Vec<u8>,
    /// The run so far.
    run: Vec<(i32, i32)>,
    last: InteriorDeltas,
}

/// The last run's skeleton node and the last location, of a block's runs.
#[derive(Default)]
struct InteriorDeltas {
    before: i64,
    lat: i64,
    lng: i64,
}

impl InteriorWriter {
    /// The run is complete, and `before` the skeleton node before it.
    fn end_run(&mut self, before: u32) {
        if self.run.is_empty() {
            return;
        }
        let (bytes, last) = (&mut self.bytes, &mut self.last);
        put_varint(bytes, zigzag(i64::from(before) - last.before));
        last.before = i64::from(before);
        put_varint(bytes, self.run.len() as u64);
        for (lat, lng) in self.run.drain(..) {
            let (lat, lng) = (i64::from(lat), i64::from(lng));
            put_varint(bytes, zigzag(lat - last.lat));
            put_varint(bytes, zigzag(lng - last.lng));
            (last.lat, last.lng) = (lat, lng);
        }
    }
}

/// Calls `each` with the nodes of a block of [`Skeleton::interiors`]: the
/// skeleton node before each and its location.
fn each_interior(bytes: &[u8], mut each: impl FnMut(u32, i32, i32)) {
    let mut last = InteriorDeltas::default();
    let mut at = 0;
    while at < bytes.len() {
        last.before += unzigzag(get_varint(bytes, &mut at));
        for _ in 0..get_varint(bytes, &mut at) {
            last.lat += unzigzag(get_varint(bytes, &mut at));
            last.lng += unzigzag(get_varint(bytes, &mut at));
            each(last.before as u32, last.lat as i32, last.lng as i32);
        }
    }
}

/// Every road node for [`wayfarer_package::container_map::build_map`]: the
/// skeleton nodes with their edges, and every other located road node with
/// the container of the skeleton node before it on its way.
pub(super) struct Nodes<'a> {
    pub skeleton: &'a Skeleton,
    pub label: &'a [u32],
}

/// Skeleton nodes per piece of [`Nodes`]; the interiors' blocks are the
/// other pieces.
const MAP_PIECE: usize = 1 << 16;

impl MapNodes for Nodes<'_> {
    fn pieces(&self) -> usize {
        self.label.len().div_ceil(MAP_PIECE) + self.skeleton.interiors.block_count()
    }

    fn visit(&self, piece: usize, each: &mut impl FnMut(i32, i32, u32, Option<u64>)) {
        let skeleton_pieces = self.label.len().div_ceil(MAP_PIECE);
        let Some(block) = piece.checked_sub(skeleton_pieces) else {
            let start = piece * MAP_PIECE;
            let end = (start + MAP_PIECE).min(self.label.len());
            for index in start..end {
                let (lat, lng) = unpack(self.skeleton.positions[index]);
                let edges = u64::from(self.skeleton.edges[index]);
                each(lat, lng, self.label[index], Some(edges));
            }
            return;
        };
        let mut bytes = Vec::new();
        self.skeleton
            .interiors
            .read(block, &mut bytes)
            .expect("the interiors' temporary file");
        each_interior(&bytes, |before, lat, lng| {
            each(lat, lng, self.label[before as usize], None);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interiors_read_back_with_the_node_before_them() {
        let runs: [(u32, &[(i32, i32)]); 4] = [
            (7, &[(520_000_000, -10), (520_000_100, -20)]),
            (3, &[]),
            (4_000_000_000, &[(-899_999_999, 1_799_999_999)]),
            (7, &[(i32::MAX, i32::MIN), (0, 0)]),
        ];
        let mut writer = InteriorWriter::default();
        for (before, run) in runs {
            writer.run.extend_from_slice(run);
            writer.end_run(before);
        }
        let mut found = Vec::new();
        each_interior(&writer.bytes, |before, lat, lng| {
            found.push((before, (lat, lng)))
        });
        let expected: Vec<_> = runs
            .iter()
            .flat_map(|(before, run)| run.iter().map(|at| (*before, *at)))
            .collect();
        assert_eq!(found, expected);
    }

    #[test]
    fn pairs_read_back_as_they_were_pushed() {
        let pairs = [(7, 9), (9, 4), (u32::MAX - 1, 0), (0, 1), (5, 5)];
        let mut writer = PairWriter::default();
        for (a, b) in pairs {
            writer.push(a, b);
        }
        let mut found = Vec::new();
        each_pair(&writer.finish(), |a, b| found.push((a, b)));
        assert_eq!(found, pairs);
    }
}
