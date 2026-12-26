//! The cell directory (format-3 id 321, [`crate::format::Section::CellDirectory`],
//! `docs/design/paged-package.md` section 4.2): the package's cells as
//! ranges of node, edge, shared-info and shape-byte ids, at two levels, each
//! with a hash of the cell's bytes.
//!
//! With nodes numbered by CCH rank every dissection subtree is one range of
//! ids in every per-node, per-edge and per-shared-info section
//! (`docs/design/format-3.md`, section 8). A level of the directory tiles
//! the ranks `0..node_count` in order: *cells*, each a maximal subtree of at
//! most the level's node count (consecutive siblings merged while they fit),
//! and *top runs*, the ranks between them (chains no cell owns, the chains
//! and separators of bigger subtrees, nodes no edge uses). An entry's ranges
//! start where it says and end where the next entry of its level starts, or
//! at the package's totals for the level's last entry.
//!
//! The directory is derived data (neither REQUIRED nor IDENTITY): `open`
//! checks its structure against the cell tree and the adjacency; `verify`
//! rebuilds it and compares the bytes.

use std::borrow::Cow;
use std::ops::Range;

use crate::cch_order::{CellTreeEntry, NO_PARENT};
use crate::edges::{EdgeBlock, PackedEdges};
use crate::format::Section;

/// The bytes of one [`CellEntry`].
pub const CELL_ENTRY_BYTES: usize = 64;
/// The node bound of each level a compile writes (D3 in the design): level
/// 0 cells hold at most 2^15 nodes, level 1 cells at most 2^18.
pub const CELL_LEVEL_NODES: [u32; 2] = [1 << 15, 1 << 18];
/// [`CellEntry::flags`]: the entry is a cell (a dissection subtree, or a
/// run of sibling subtrees); without it, a top run.
pub const CELL_FLAG_SUBTREE: u16 = 1;
/// [`CellEntry::flags`]: the cell is more than one sibling subtree, from
/// [`CellEntry::tree_node`] to the sibling that ends where the cell ends.
pub const CELL_FLAG_MERGED: u16 = 2;
/// [`CellEntry::tree_node`] of a top run.
pub const NO_TREE_NODE: u32 = u32::MAX;
/// The bytes of [`CellEntry::hash`]: BLAKE3, truncated.
pub const CELL_HASH_BYTES: usize = 16;

/// One entry of the directory: a cell or a top run of one level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellEntry {
    /// The cell's first subtree, by its index in `CchCellTree` (post-order);
    /// [`NO_TREE_NODE`] for a top run.
    pub tree_node: u32,
    pub level: u16,
    /// [`CELL_FLAG_SUBTREE`], [`CELL_FLAG_MERGED`].
    pub flags: u16,
    /// Where the entry's ranges start: nodes (ranks), edges, shared infos
    /// and bytes of `ShapeBytes`.
    pub node_start: u64,
    pub edge_start: u64,
    pub shared_start: u64,
    pub shape_start: u64,
    /// BLAKE3 of the entry's bytes ([`HASHED_SECTIONS`]), truncated.
    pub hash: [u8; CELL_HASH_BYTES],
}

impl CellEntry {
    pub fn is_cell(&self) -> bool {
        self.flags & CELL_FLAG_SUBTREE != 0
    }

    pub fn to_bytes(self) -> [u8; CELL_ENTRY_BYTES] {
        let mut bytes = [0u8; CELL_ENTRY_BYTES];
        bytes[0..4].copy_from_slice(&self.tree_node.to_le_bytes());
        bytes[4..6].copy_from_slice(&self.level.to_le_bytes());
        bytes[6..8].copy_from_slice(&self.flags.to_le_bytes());
        let starts = [
            self.node_start,
            self.edge_start,
            self.shared_start,
            self.shape_start,
        ];
        for (index, start) in starts.iter().enumerate() {
            let at = 8 + index * 8;
            bytes[at..at + 8].copy_from_slice(&start.to_le_bytes());
        }
        bytes[40..56].copy_from_slice(&self.hash);
        bytes
    }

    /// The entry of 64 bytes; `None` when its last eight (reserved) bytes
    /// are not zero.
    pub fn from_bytes(bytes: &[u8; CELL_ENTRY_BYTES]) -> Option<Self> {
        if bytes[56..].iter().any(|byte| *byte != 0) {
            return None;
        }
        let u64_at = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().expect("8 bytes"));
        Some(Self {
            tree_node: u32::from_le_bytes(bytes[0..4].try_into().expect("4 bytes")),
            level: u16::from_le_bytes([bytes[4], bytes[5]]),
            flags: u16::from_le_bytes([bytes[6], bytes[7]]),
            node_start: u64_at(8),
            edge_start: u64_at(16),
            shared_start: u64_at(24),
            shape_start: u64_at(32),
            hash: bytes[40..56].try_into().expect("16 bytes"),
        })
    }
}

/// The package's totals: where a level's last entry ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CellTotals {
    pub node_count: u64,
    pub edge_count: u64,
    pub shared_count: u64,
    pub shape_len: u64,
}

/// A parsed directory: the entries, level after level.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CellDirectory {
    entries: Vec<CellEntry>,
    /// Each level's entries in `entries`.
    levels: Vec<Range<usize>>,
    totals: CellTotals,
}

/// One entry's ranges: its start and the next entry's (or the totals).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CellRanges {
    pub nodes: Range<u64>,
    pub edges: Range<u64>,
    pub shared: Range<u64>,
    pub shape: Range<u64>,
}

impl CellDirectory {
    /// The directory of `entries` (levels in order, each level's entries in
    /// rank order); `None` when they are not one, or don't tile `totals`:
    /// see [`check_entries`].
    pub fn new(entries: Vec<CellEntry>, totals: CellTotals) -> Option<Self> {
        let levels = level_runs(&entries)?;
        let directory = Self {
            entries,
            levels,
            totals,
        };
        directory.tiles().then_some(directory)
    }

    /// The directory section's bytes.
    pub fn to_bytes(&self) -> Vec<u8> {
        self.entries
            .iter()
            .flat_map(|entry| entry.to_bytes())
            .collect()
    }

    pub fn entries(&self) -> &[CellEntry] {
        &self.entries
    }

    pub fn level_count(&self) -> usize {
        self.levels.len()
    }

    /// The entries of `level` (empty past the last level).
    pub fn level(&self, level: usize) -> &[CellEntry] {
        self.levels
            .get(level)
            .map_or(&[][..], |range| &self.entries[range.clone()])
    }

    /// The ranges of entry `index` of `level`.
    pub fn ranges(&self, level: usize, index: usize) -> CellRanges {
        let entries = self.level(level);
        let entry = entries[index];
        let next = entries.get(index + 1);
        let end = |start: fn(&CellEntry) -> u64, total: u64| next.map_or(total, start);
        CellRanges {
            nodes: entry.node_start..end(|e| e.node_start, self.totals.node_count),
            edges: entry.edge_start..end(|e| e.edge_start, self.totals.edge_count),
            shared: entry.shared_start..end(|e| e.shared_start, self.totals.shared_count),
            shape: entry.shape_start..end(|e| e.shape_start, self.totals.shape_len),
        }
    }

    /// The index in `level` of the entry that holds node `node`, or `None`
    /// past the node count.
    pub fn entry_of_node(&self, level: usize, node: u32) -> Option<usize> {
        if u64::from(node) >= self.totals.node_count {
            return None;
        }
        let entries = self.level(level);
        let index = entries.partition_point(|entry| entry.node_start <= u64::from(node));
        index.checked_sub(1)
    }

    /// Whether every level starts at zero, its starts ascend (nodes strictly)
    /// and stay within the totals.
    fn tiles(&self) -> bool {
        let t = self.totals;
        self.levels.iter().all(|range| {
            let entries = &self.entries[range.clone()];
            let first = entries[0];
            (
                first.node_start,
                first.edge_start,
                first.shared_start,
                first.shape_start,
            ) == (0, 0, 0, 0)
                && entries.windows(2).all(|pair| {
                    pair[0].node_start < pair[1].node_start
                        && pair[0].edge_start <= pair[1].edge_start
                        && pair[0].shared_start <= pair[1].shared_start
                        && pair[0].shape_start <= pair[1].shape_start
                })
                && entries.last().is_some_and(|last| {
                    last.node_start < t.node_count
                        && last.edge_start <= t.edge_count
                        && last.shared_start <= t.shared_count
                        && last.shape_start <= t.shape_len
                })
        })
    }
}

/// Each level's run of entries: levels 0, 1, … in order, none empty.
fn level_runs(entries: &[CellEntry]) -> Option<Vec<Range<usize>>> {
    let mut levels: Vec<Range<usize>> = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let level = usize::from(entry.level);
        let count = levels.len();
        if count > 0 && level == count - 1 {
            levels[count - 1].end = index + 1;
        } else if level == count {
            levels.push(index..index + 1);
        } else {
            return None;
        }
    }
    (!levels.is_empty()).then_some(levels)
}

/// What `open` checks of a directory read from a package: the entries tile
/// the totals level by level ([`CellDirectory::new`]); flags are known; a
/// cell names a subtree of `tree` that starts where the cell starts, and
/// ends where it ends, or (merged) a sibling of it does; a top run names no
/// subtree; a top run is never next to another top run; and each entry's
/// edges start where its first node's do (`first_out`). The shared-info,
/// shape and hash fields are [`build`]'s to check (`verify`).
pub fn check_entries(
    entries: Vec<CellEntry>,
    totals: CellTotals,
    tree: &[CellTreeEntry],
    first_out: &[u32],
) -> Option<CellDirectory> {
    let directory = CellDirectory::new(entries, totals)?;
    // The subtree of each (parent, end rank), to find a merged cell's last
    // sibling.
    let ends = tree
        .iter()
        .map(|entry| ((entry.parent, entry.end_rank), ()))
        .collect::<std::collections::HashMap<_, _>>();
    for level in 0..directory.level_count() {
        let entries = directory.level(level);
        for (index, entry) in entries.iter().enumerate() {
            let ranges = directory.ranges(level, index);
            let first_edge = first_out.get(usize::try_from(entry.node_start).ok()?)?;
            if u64::from(*first_edge) != entry.edge_start {
                return None;
            }
            match entry.flags {
                0 => {
                    let after_top = index > 0 && !entries[index - 1].is_cell();
                    if entry.tree_node != NO_TREE_NODE || after_top {
                        return None;
                    }
                }
                CELL_FLAG_SUBTREE | 3 => {
                    let subtree = tree.get(entry.tree_node as usize)?;
                    if u64::from(subtree.first_rank) != ranges.nodes.start {
                        return None;
                    }
                    let end = u32::try_from(ranges.nodes.end).ok()?;
                    let merged = entry.flags & CELL_FLAG_MERGED != 0;
                    let fits = if merged {
                        subtree.end_rank < end
                            && subtree.parent != NO_PARENT
                            && ends.contains_key(&(subtree.parent, end))
                    } else {
                        subtree.end_rank == end
                    };
                    if !fits {
                        return None;
                    }
                }
                _ => return None,
            }
        }
    }
    Some(directory)
}

/// One level's entries as (tree node, flags, first rank): cells (maximal
/// subtrees of at most `max_nodes` nodes, consecutive siblings merged while
/// they fit) and the top runs between them, tiling `0..node_count`.
pub fn level_cells(
    tree: &[CellTreeEntry],
    node_count: u32,
    max_nodes: u32,
) -> Vec<(u32, u16, u32)> {
    let size = |entry: &CellTreeEntry| entry.end_rank - entry.first_rank;
    let fits = |index: u32| index != NO_PARENT && size(&tree[index as usize]) <= max_nodes;
    // (first rank, end rank, parent, tree node, merged) of each cell.
    let mut roots = tree
        .iter()
        .enumerate()
        .filter(|(_, entry)| size(entry) <= max_nodes && !fits(entry.parent))
        .map(|(index, entry)| (entry.first_rank, entry.end_rank, entry.parent, index as u32))
        .filter(|(first, end, _, _)| first < end)
        .collect::<Vec<_>>();
    roots.sort_unstable();
    let mut cells: Vec<(u32, u32, u32, u32, bool)> = Vec::new();
    for (first, end, parent, index) in roots {
        if let Some(last) = cells.last_mut()
            && last.1 == first
            && last.2 == parent
            && parent != NO_PARENT
            && end - last.0 <= max_nodes
        {
            last.1 = end;
            last.4 = true;
            continue;
        }
        cells.push((first, end, parent, index, false));
    }
    let mut out = Vec::with_capacity(2 * cells.len() + 1);
    let mut at = 0;
    for (first, end, _, index, merged) in cells {
        if at < first {
            out.push((NO_TREE_NODE, 0, at));
        }
        let flags = CELL_FLAG_SUBTREE | if merged { CELL_FLAG_MERGED } else { 0 };
        out.push((index, flags, first));
        at = end;
    }
    if at < node_count {
        out.push((NO_TREE_NODE, 0, at));
    }
    out
}

/// What [`build`] reads of a package.
pub struct DirectoryInputs<'a> {
    pub tree: &'a [CellTreeEntry],
    pub totals: CellTotals,
    /// `NodeFirstOut`.
    pub first_out: &'a [u32],
    /// `EdgeSharedInfo`.
    pub edge_shared_info: &'a [u32],
    /// `CchFirstUp`, empty without a stored topology.
    pub first_up: &'a [u64],
}

/// The bytes a section is cut into per entry by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CellExtent {
    /// `unit` bytes per node (a section of `node_count + 1` offsets loses
    /// its last).
    Node(usize),
    /// `unit` bytes per edge.
    Edge(usize),
    /// The [`crate::edges::EdgeBlock`]s that hold the entry's edges, those
    /// at its ends with other entries' edges in them.
    EdgeBlocks,
    /// A column-major f32 column per cost column: each column's edges.
    EdgeColumns,
    /// `unit` bytes per shared info.
    Shared(usize),
    /// The shape bytes.
    Shape,
    /// 4 bytes per stored CCH arc (the arcs of the entry's nodes).
    Arc,
    /// Per stored metric column, the up then the down f32 of every arc.
    ArcColumns,
}

/// The sections an entry's hash covers, in file (id) order: every dense
/// per-node, per-edge and per-shared-info section, the shape bytes and the
/// stored CCH arcs. A section the package leaves empty adds nothing.
/// Sparse lists, bitmaps and pools are covered by their section hashes only.
pub const HASHED_SECTIONS: [(Section, CellExtent); 27] = [
    (Section::NodeFirstOut, CellExtent::Node(4)),
    (Section::NodeLatE7, CellExtent::Node(4)),
    (Section::NodeLngE7, CellExtent::Node(4)),
    (Section::EdgeTarget, CellExtent::Edge(4)),
    (Section::EdgeLength, CellExtent::Edge(4)),
    (Section::EdgeSharedInfo, CellExtent::Edge(4)),
    (Section::EdgeHeadingStart, CellExtent::Edge(2)),
    (Section::EdgeFlags, CellExtent::Edge(1)),
    (Section::EdgeRoadRank, CellExtent::Edge(1)),
    (Section::EdgeCost, CellExtent::EdgeColumns),
    (Section::EdgeDuration, CellExtent::EdgeColumns),
    (Section::SharedInfoWay, CellExtent::Shared(4)),
    (Section::ShapeBytes, CellExtent::Shape),
    (Section::EdgeInferredSpeed, CellExtent::Edge(2)),
    (Section::SharedAttrClass, CellExtent::Shared(4)),
    (Section::EdgeJunction, CellExtent::Edge(1)),
    (Section::SharedInfoLegalReason, CellExtent::Shared(1)),
    (Section::NodeXyzFixed, CellExtent::Node(12)),
    (Section::EdgeTwin, CellExtent::Edge(4)),
    (Section::EdgeAccess, CellExtent::Edge(2)),
    (Section::NodeReachSaturated16, CellExtent::Node(2)),
    (Section::NodeSourceIdLow, CellExtent::Node(4)),
    (Section::NodeSourceIdHigh, CellExtent::Node(2)),
    (Section::SharedInfoCostTuple32, CellExtent::Shared(4)),
    (Section::EdgeBlocks, CellExtent::EdgeBlocks),
    (Section::CchFirstUp, CellExtent::Node(8)),
    (Section::CchUpHead, CellExtent::Arc),
];

/// The stored metric is hashed after the up heads, like the file orders
/// them; it is kept out of [`HASHED_SECTIONS`] only because its extent
/// needs the arc count.
const HASHED_METRIC: (Section, CellExtent) = (Section::CchMetric, CellExtent::ArcColumns);

/// The directory of a package: [`CELL_LEVEL_NODES`]'s levels cut from the
/// cell tree, their ranges, and each entry's hash over [`HASHED_SECTIONS`]
/// read through `read` (`read(section, bytes)`, with `section_len` its
/// length; a section of length 0 is skipped).
///
/// `shape_start(shared)` is where shared info `shared`'s shape starts in
/// `ShapeBytes`. `None` when the package has no nodes, or its shared infos
/// don't follow their first edge (every shared info first used by a later
/// edge than any before it): then no range of shared infos is a cell's.
pub fn build<'r, E>(
    inputs: &DirectoryInputs<'_>,
    levels: &[u32],
    mut shape_start: impl FnMut(u64) -> Result<u64, E>,
    section_len: impl Fn(Section) -> usize,
    mut read: impl FnMut(Section, Range<usize>) -> Result<Cow<'r, [u8]>, E>,
) -> Result<Option<CellDirectory>, E> {
    let totals = inputs.totals;
    let Ok(node_count) = u32::try_from(totals.node_count) else {
        return Ok(None);
    };
    if node_count == 0
        || inputs.first_out.len() != node_count as usize + 1
        || inputs.edge_shared_info.len() as u64 != totals.edge_count
    {
        return Ok(None);
    }
    let mut entries = Vec::new();
    for (level, max_nodes) in levels.iter().enumerate() {
        for (tree_node, flags, first) in level_cells(inputs.tree, node_count, *max_nodes) {
            entries.push(CellEntry {
                tree_node,
                level: level as u16,
                flags,
                node_start: u64::from(first),
                edge_start: u64::from(inputs.first_out[first as usize]),
                shared_start: 0,
                shape_start: 0,
                hash: [0; CELL_HASH_BYTES],
            });
        }
    }
    // Shared infos are numbered by their first edge: the first edge of
    // each is after the first edge of every lower one. Then the shared
    // infos an entry starts at are those not yet used before its first edge.
    let mut edge_starts = entries
        .iter()
        .map(|entry| entry.edge_start)
        .collect::<Vec<_>>();
    edge_starts.sort_unstable();
    edge_starts.dedup();
    let mut shared_at = Vec::with_capacity(edge_starts.len());
    let mut next_shared = 0u64;
    let mut starts = edge_starts.iter().peekable();
    for (edge, shared) in inputs.edge_shared_info.iter().enumerate() {
        while starts.next_if(|start| **start == edge as u64).is_some() {
            shared_at.push(next_shared);
        }
        let shared = u64::from(*shared);
        if shared == next_shared {
            next_shared += 1;
        } else if shared > next_shared {
            return Ok(None);
        }
    }
    for _ in starts {
        shared_at.push(next_shared);
    }
    for entry in &mut entries {
        let at = edge_starts.partition_point(|start| *start < entry.edge_start);
        entry.shared_start = shared_at[at];
        entry.shape_start = if entry.shared_start >= totals.shared_count {
            totals.shape_len
        } else {
            shape_start(entry.shared_start)?
        };
    }
    let Some(mut directory) = CellDirectory::new(entries, totals) else {
        return Ok(None);
    };
    // Hash each entry: its slice of every hashed section in file order.
    let mut hashers = vec![blake3::Hasher::new(); directory.entries.len()];
    let arc_count = inputs.first_up.last().copied().unwrap_or(0);
    let arc_of = |node: u64| inputs.first_up.get(node as usize).copied().unwrap_or(0);
    for (section, extent) in HASHED_SECTIONS.into_iter().chain([HASHED_METRIC]) {
        let len = section_len(section);
        if len == 0 {
            continue;
        }
        // Each column's (or the single block's) offset and unit.
        let blocks: Vec<(u64, u64)> = match extent {
            CellExtent::Node(unit) | CellExtent::Edge(unit) | CellExtent::Shared(unit) => {
                vec![(0, unit as u64)]
            }
            CellExtent::EdgeBlocks => vec![(0, size_of::<EdgeBlock>() as u64)],
            CellExtent::Shape => vec![(0, 1)],
            CellExtent::Arc => vec![(0, 4)],
            CellExtent::EdgeColumns => {
                let column = 4 * totals.edge_count;
                if column == 0 {
                    continue;
                }
                (0..len as u64 / column).map(|c| (c * column, 4)).collect()
            }
            CellExtent::ArcColumns => {
                let block = 4 * arc_count;
                if block == 0 {
                    continue;
                }
                (0..len as u64 / block).map(|b| (b * block, 4)).collect()
            }
        };
        for level in 0..directory.level_count() {
            let offset = directory.levels[level].start;
            for index in 0..directory.level(level).len() {
                let ranges = directory.ranges(level, index);
                let ids = match extent {
                    CellExtent::Node(_) => ranges.nodes.clone(),
                    CellExtent::Edge(_) | CellExtent::EdgeColumns => ranges.edges.clone(),
                    CellExtent::EdgeBlocks => {
                        let edges = ranges.edges.start as usize..ranges.edges.end as usize;
                        let blocks = PackedEdges::blocks_of(edges);
                        blocks.start as u64..blocks.end as u64
                    }
                    CellExtent::Shared(_) => ranges.shared.clone(),
                    CellExtent::Shape => ranges.shape.clone(),
                    CellExtent::Arc | CellExtent::ArcColumns => {
                        arc_of(ranges.nodes.start)..arc_of(ranges.nodes.end)
                    }
                };
                for (base, unit) in &blocks {
                    let start = base + ids.start * unit;
                    let end = base + ids.end * unit;
                    if end > len as u64 || start > end {
                        return Ok(None);
                    }
                    let bytes = read(section, start as usize..end as usize)?;
                    hashers[offset + index].update(&bytes);
                }
            }
        }
    }
    for (entry, hasher) in directory.entries.iter_mut().zip(hashers) {
        entry
            .hash
            .copy_from_slice(&hasher.finalize().as_bytes()[..CELL_HASH_BYTES]);
    }
    Ok(Some(directory))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(parent: u32, first: u32, chains: u32, sep: u32, end: u32) -> CellTreeEntry {
        CellTreeEntry {
            parent,
            first_rank: first,
            chains_end: chains,
            separator_start: sep,
            end_rank: end,
        }
    }

    /// Ranks 0..2 unowned chains; root 2..20 with children a (2..8) and b
    /// (8..14), its separator 14..20; a has children a0 (2..5), a1 (5..7)
    /// and separator 7..8.
    fn tree() -> Vec<CellTreeEntry> {
        vec![
            entry(2, 2, 2, 2, 5),           // 0: a0
            entry(2, 5, 5, 5, 7),           // 1: a1
            entry(4, 2, 2, 7, 8),           // 2: a
            entry(4, 8, 8, 8, 14),          // 3: b
            entry(NO_PARENT, 2, 2, 14, 20), // 4: root
        ]
    }

    #[test]
    fn levels_tile_the_ranks_with_cells_and_top_runs() {
        let tree = tree();
        assert!(crate::cch_order::is_cell_tree(&tree, 20));
        // At most 6 nodes: a (6) and b (6) are cells; the root's separator
        // and the unowned chains are top runs.
        assert_eq!(
            level_cells(&tree, 20, 6),
            vec![
                (NO_TREE_NODE, 0, 0),
                (2, CELL_FLAG_SUBTREE, 2),
                (3, CELL_FLAG_SUBTREE, 8),
                (NO_TREE_NODE, 0, 14),
            ]
        );
        // At most 3 nodes: a0 and a1 merge? 3 + 2 = 5 > 3, so they don't.
        assert_eq!(
            level_cells(&tree, 20, 3),
            vec![
                (NO_TREE_NODE, 0, 0),
                (0, CELL_FLAG_SUBTREE, 2),
                (1, CELL_FLAG_SUBTREE, 5),
                (NO_TREE_NODE, 0, 7),
            ]
        );
        // At most 5: a0 and a1 merge into one cell 2..7; b (6) doesn't fit.
        assert_eq!(
            level_cells(&tree, 20, 5),
            vec![
                (NO_TREE_NODE, 0, 0),
                (0, CELL_FLAG_SUBTREE | CELL_FLAG_MERGED, 2),
                (NO_TREE_NODE, 0, 7),
            ]
        );
        // Everything fits: the root is one cell after the unowned chains.
        assert_eq!(
            level_cells(&tree, 20, 100),
            vec![(NO_TREE_NODE, 0, 0), (4, CELL_FLAG_SUBTREE, 2)]
        );
        // No tree: one top run.
        assert_eq!(level_cells(&[], 7, 100), vec![(NO_TREE_NODE, 0, 0)]);
    }

    #[test]
    fn hashed_sections_are_in_file_order() {
        let ids = HASHED_SECTIONS
            .iter()
            .chain([&HASHED_METRIC])
            .map(|(section, _)| section.id())
            .collect::<Vec<_>>();
        assert!(ids.windows(2).all(|pair| pair[0] < pair[1]), "{ids:?}");
    }

    #[test]
    fn entries_round_trip_and_reserved_bytes_must_be_zero() {
        let entry = CellEntry {
            tree_node: 7,
            level: 1,
            flags: 3,
            node_start: 1 << 40,
            edge_start: 2,
            shared_start: 3,
            shape_start: 4,
            hash: [9; CELL_HASH_BYTES],
        };
        let mut bytes = entry.to_bytes();
        assert_eq!(CellEntry::from_bytes(&bytes), Some(entry));
        bytes[63] = 1;
        assert_eq!(CellEntry::from_bytes(&bytes), None);
    }

    fn le(values: &[u32]) -> Vec<u8> {
        values
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect()
    }

    /// A 20-node package: node v has one edge to v + 1 (the last none),
    /// edge e on shared info e / 2, shapes of 3 bytes each.
    fn build_small(levels: &[u32]) -> Option<CellDirectory> {
        let tree = tree();
        let first_out = (0..=20u32).map(|v| v.min(19)).collect::<Vec<_>>();
        let edge_shared_info = (0..19u32).map(|e| e / 2).collect::<Vec<_>>();
        let target = (1..20u32).collect::<Vec<_>>();
        let inputs = DirectoryInputs {
            tree: &tree,
            totals: CellTotals {
                node_count: 20,
                edge_count: 19,
                shared_count: 10,
                shape_len: 30,
            },
            first_out: &first_out,
            edge_shared_info: &edge_shared_info,
            first_up: &[],
        };
        let sections = |section: Section| -> Vec<u8> {
            match section {
                Section::NodeFirstOut => le(&first_out),
                Section::EdgeTarget => le(&target),
                Section::EdgeSharedInfo => le(&edge_shared_info),
                Section::ShapeBytes => (0..30u8).collect(),
                _ => Vec::new(),
            }
        };
        build::<()>(
            &inputs,
            levels,
            |shared| Ok(3 * shared),
            |section| sections(section).len(),
            |section, range| Ok(Cow::Owned(sections(section)[range].to_vec())),
        )
        .unwrap()
    }

    #[test]
    fn build_finds_each_entrys_ranges_and_hashes_its_bytes() {
        let directory = build_small(&[6, 100]).expect("a directory");
        assert_eq!(directory.level_count(), 2);
        let level_0 = directory.level(0);
        assert_eq!(level_0.len(), 4);
        // Cell a: nodes 2..8, edges 2..8, shared infos 1..4 (edge 2 is the
        // first of shared 1), shape bytes 3..12.
        assert_eq!(
            directory.ranges(0, 1),
            CellRanges {
                nodes: 2..8,
                edges: 2..8,
                shared: 1..4,
                shape: 3..12,
            }
        );
        // The last top run ends at the totals.
        assert_eq!(directory.ranges(0, 3).nodes, 14..20);
        assert_eq!(directory.ranges(0, 3).shared, 7..10);
        assert_eq!(directory.entry_of_node(0, 13), Some(2));
        assert_eq!(directory.entry_of_node(0, 20), None);
        assert_eq!(directory.entry_of_node(1, 3), Some(1));
        // Distinct bytes, distinct hashes; the same build, the same hashes.
        assert_ne!(level_0[1].hash, level_0[2].hash);
        assert_eq!(build_small(&[6, 100]), Some(directory.clone()));
        // The structure checks accept it.
        let tree = tree();
        let first_out = (0..=20u32).map(|v| v.min(19)).collect::<Vec<_>>();
        let totals = directory.totals;
        let checked = check_entries(directory.entries.clone(), totals, &tree, &first_out);
        assert_eq!(checked.as_ref(), Some(&directory));
    }

    #[test]
    fn checks_refuse_entries_that_do_not_fit_the_tree() {
        let directory = build_small(&[6]).expect("a directory");
        let tree = tree();
        let first_out = (0..=20u32).map(|v| v.min(19)).collect::<Vec<_>>();
        let totals = directory.totals;
        let check = |entries: Vec<CellEntry>| check_entries(entries, totals, &tree, &first_out);
        let mut wrong_edges = directory.entries.clone();
        wrong_edges[1].edge_start += 1;
        assert_eq!(check(wrong_edges), None);
        let mut wrong_node = directory.entries.clone();
        wrong_node[1].tree_node = 3;
        assert_eq!(check(wrong_node), None);
        let mut unknown_flag = directory.entries.clone();
        unknown_flag[1].flags |= 4;
        assert_eq!(check(unknown_flag), None);
        let mut level_gap = directory.entries.clone();
        level_gap[3].level = 2;
        assert_eq!(check(level_gap), None);
        let mut unsorted = directory.entries.clone();
        unsorted.swap(1, 2);
        assert_eq!(check(unsorted), None);
        assert_eq!(check(Vec::new()), None);
    }

    #[test]
    fn build_gives_up_when_shared_infos_do_not_follow_their_first_edge() {
        let tree = tree();
        let first_out = (0..=20u32).map(|v| v.min(19)).collect::<Vec<_>>();
        let mut edge_shared_info = (0..19u32).map(|e| e / 2).collect::<Vec<_>>();
        edge_shared_info.swap(0, 4);
        let inputs = DirectoryInputs {
            tree: &tree,
            totals: CellTotals {
                node_count: 20,
                edge_count: 19,
                shared_count: 10,
                shape_len: 30,
            },
            first_out: &first_out,
            edge_shared_info: &edge_shared_info,
            first_up: &[],
        };
        let built = build::<()>(
            &inputs,
            &[6],
            |shared| Ok(3 * shared),
            |_| 0,
            |_, _| Ok(Cow::Borrowed(&[][..])),
        );
        assert_eq!(built, Ok(None));
    }
}
