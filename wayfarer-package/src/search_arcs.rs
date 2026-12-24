//! The arcs a CCH search needs ([`Section::CchSearchArcs`]): the customized
//! hierarchy without the arcs no shortest path takes, packed by node.
//!
//! 1. **Pruning** ([`prune`]). A CCH arc is there whatever the costs are; on
//!    one metric most have a detour through higher nodes that costs no more
//!    (Dibbelt, Strasser and Wagner's "perfect customization"). Dropping
//!    them leaves every distance as it was, and about 40 % of the arcs on a
//!    road network's drive costs.
//! 2. **Packing** ([`encode`]). Everything a search reads of a node lies
//!    together: its arcs' heads, as distances from the node in 16 bits when
//!    they fit, then their weights, stored once when both directions cost
//!    the same.
//!
//! A search follows the arcs up from a node to every node they reach
//! ([`SearchArcs::search_up`]). With arcs missing, that is not the path up
//! the elimination tree any more but a part of it, so the tree isn't stored.
//!
//! # Layout
//!
//! An array of u32 words. First, per stored column in column order, where
//! its part ends (u64, in words from the array's start, low word first); a
//! column's part starts where the one before it ends, the first after these
//! ends. A part is an index, then blocks of [`BLOCK_NODES`] nodes (the last
//! may hold fewer), back to back:
//!
//! - index: per block, where it starts (u32, in words from the part's start);
//! - block, [`BLOCK_HEAD`] words: a bit per node for one weight an arc, a
//!   bit per node for 16-bit heads, then per node where its arcs end (u16,
//!   in words after these; two to a word, low half first); a missing node
//!   ends where the last one does;
//! - the nodes' arcs, each node's: the heads in strictly ascending order,
//!   u32 ranks or u16 distances above the node (two to a word, low half
//!   first, the last word's high half 0 for an odd count); the weights lower
//!   → higher rank (f32); and, unless the node's bit says both are the same,
//!   the weights higher → lower. An arc usable one way only is infinite the
//!   other way.
//!
//! # Which costs
//!
//! A column's arcs weigh its stored costs, except a walking profile's in a
//! package with elevation: its stored costs are flat, what it costs a
//! request is not, and arcs on the flat costs would bound its searches
//! loosely in the hills. Those arcs weigh the costs with slopes, which the
//! section's `param` says ([`param`]); only the crate that knows the costing
//! can check them (`wayfarer_costing::slopes`).
//!
//! [`Section::CchSearchArcs`]: crate::format::Section::CchSearchArcs

use std::ops::Range;

use rayon::prelude::*;

use crate::cch::{CchArcs, CustomizationArrays, NO_NODE, customize};
use crate::format::turn_floor_param;
use crate::turn_cost::with_floors;

/// Nodes per block.
pub const BLOCK_NODES: usize = 32;
/// Words before a block's arcs: two bit sets and the nodes' ends.
pub const BLOCK_HEAD: usize = 2 + BLOCK_NODES / 2;
/// Where the slopes' revision starts in the section's `param`: above the
/// columns and the turn floors' revision ([`turn_floor_param`]).
const PARAM_SLOPES: u32 = 24;
/// Blocks per parallel task.
const TASK_BLOCKS: usize = 512;

/// The section's `param`: the columns it holds (a bitmask) and the turn
/// floors' revision ([`turn_floor_param`]), and above them which revision of
/// the walking profiles' slopes (`wayfarer_costing::slopes`) the arcs of
/// those profiles' columns weigh, 0 when they weigh the stored costs as every
/// other column's do. Both count the floors. `None` when a number doesn't
/// fit.
pub fn param(columns: u32, slopes: u32) -> Option<u32> {
    (columns >> 16 == 0 && slopes >> (32 - PARAM_SLOPES) == 0)
        .then(|| slopes << PARAM_SLOPES | turn_floor_param(columns))
}

/// The columns and the slopes' revision of a [`param`].
pub fn of_param(param: u32) -> (u32, u32) {
    (param & 0xffff, param >> PARAM_SLOPES)
}

// -------------------------------------------------------------------------
// Reading
// -------------------------------------------------------------------------

/// One column's search arcs, read in place. Nodes are ranks.
#[derive(Clone, Copy, Debug)]
pub struct SearchArcs<'a> {
    node_count: usize,
    /// The column's part: the index, then the blocks.
    words: &'a [u32],
}

/// A node's arcs: heads and weights as they are stored.
#[derive(Clone, Copy)]
struct NodeArcs<'a> {
    node: u32,
    /// Heads as u16 distances above the node, two to a word.
    narrow: bool,
    heads: &'a [u32],
    up: &'a [u32],
    down: &'a [u32],
}

impl NodeArcs<'_> {
    #[inline(always)]
    fn head(&self, index: usize) -> u32 {
        if self.narrow {
            let word = self.heads[index >> 1];
            self.node + (word >> (16 * (index & 1)) & 0xffff)
        } else {
            self.heads[index]
        }
    }
}

/// Arcs in `words` words, by whether the heads are narrow and the weights
/// stored once.
#[inline(always)]
fn arc_count(words: usize, narrow: bool, one: bool) -> usize {
    match (one, narrow) {
        (true, true) => 2 * words / 3,
        (true, false) => words / 2,
        (false, true) => 2 * words / 5,
        (false, false) => words / 3,
    }
}

/// Words `arcs` arcs take.
fn word_count(arcs: usize, narrow: bool, one: bool) -> usize {
    let heads = if narrow { arcs.div_ceil(2) } else { arcs };
    heads + if one { arcs } else { 2 * arcs }
}

impl<'a> SearchArcs<'a> {
    /// The arcs of column `column` in a section holding `columns` (a
    /// bitmask) of a package of `node_count` nodes; `None` when it is not
    /// among them.
    pub fn of_column(
        section: &'a [u32],
        columns: u32,
        node_count: usize,
        column: usize,
    ) -> Option<Self> {
        let bit = 1u32.checked_shl(column as u32)?;
        if columns & bit == 0 {
            return None;
        }
        let index = (columns & (bit - 1)).count_ones() as usize;
        let range = part(section, columns, index)?;
        Some(Self {
            node_count,
            words: &section[range],
        })
    }

    /// The words they are stored in, as [`encode`] gives them.
    pub fn words(&self) -> &'a [u32] {
        self.words
    }

    /// These arcs for as long as the caller says.
    ///
    /// # Safety
    /// The memory they are read from must stay valid and unchanged for as
    /// long as the result (or anything holding it) lives.
    pub unsafe fn extend_lifetime(self) -> SearchArcs<'static> {
        SearchArcs {
            node_count: self.node_count,
            // SAFETY: the caller keeps the memory alive (see above).
            words: unsafe { std::slice::from_raw_parts(self.words.as_ptr(), self.words.len()) },
        }
    }

    pub fn node_count(&self) -> usize {
        self.node_count
    }

    /// The index entries of the blocks `nodes` lie in (to read them ahead).
    pub fn index_of(&self, nodes: Range<u32>) -> &'a [u32] {
        let nodes = nodes.start as usize..(nodes.end as usize).min(self.node_count);
        self.words
            .get(nodes.start / BLOCK_NODES..nodes.end.div_ceil(BLOCK_NODES))
            .unwrap_or(&[])
    }

    /// Where the block `node` lies in starts and ends, in words from the
    /// part's start ([`Self::words_at`]).
    pub fn block_of(&self, node: u32) -> Range<usize> {
        let block = node as usize / BLOCK_NODES;
        let end = if block + 1 < self.node_count.div_ceil(BLOCK_NODES) {
            self.words[block + 1] as usize
        } else {
            self.words.len()
        };
        self.words[block] as usize..end
    }

    /// The words at `range` of the column's part (to read them ahead); none
    /// when they are out of bounds.
    pub fn words_at(&self, range: Range<usize>) -> &'a [u32] {
        self.words.get(range).unwrap_or(&[])
    }

    #[inline(always)]
    fn node(&self, node: u32) -> NodeArcs<'a> {
        let words = self.words;
        let slot = node as usize % BLOCK_NODES;
        let block = words[node as usize / BLOCK_NODES] as usize;
        let head: &[u32; BLOCK_HEAD] = words[block..]
            .first_chunk()
            .expect("a block's head is in bounds");
        let end = |slot: usize| (head[2 + slot / 2] >> (16 * (slot & 1)) & 0xffff) as usize;
        let start = if slot == 0 { 0 } else { end(slot - 1) };
        let arcs = &words[block + BLOCK_HEAD + start..block + BLOCK_HEAD + end(slot)];
        let one = head[0] >> slot & 1 != 0;
        let narrow = head[1] >> slot & 1 != 0;
        let count = arc_count(arcs.len(), narrow, one);
        let weights = arcs.len() - if one { count } else { 2 * count };
        let (heads, weights) = arcs.split_at(weights);
        NodeArcs {
            node,
            narrow,
            heads,
            up: &weights[..count],
            down: &weights[weights.len() - count..],
        }
    }

    /// Calls `each` with the head and weight of every upward arc of `node`,
    /// heads ascending: the weight lower → higher rank, or higher → lower
    /// (`down`); infinite for an arc usable the other way only.
    #[inline(always)]
    pub fn for_each(&self, node: u32, down: bool, mut each: impl FnMut(u32, f32)) {
        let arcs = self.node(node);
        let weights = if down { arcs.down } else { arcs.up };
        for (index, weight) in weights.iter().enumerate() {
            each(arcs.head(index), f32::from_bits(*weight));
        }
    }

    /// [`Self::for_each`] from the node's `from`-th arc on, for as long as
    /// `each` returns true. The index of the arc it returned false for;
    /// `None` once there are no more.
    #[inline(always)]
    pub fn walk_from(
        &self,
        node: u32,
        down: bool,
        from: u32,
        mut each: impl FnMut(u32, f32) -> bool,
    ) -> Option<u32> {
        let arcs = self.node(node);
        let weights = if down { arcs.down } else { arcs.up };
        let rest = weights.iter().enumerate().skip(from as usize);
        for (index, weight) in rest {
            if !each(arcs.head(index), f32::from_bits(*weight)) {
                return Some(index as u32);
            }
        }
        None
    }

    /// [`Self::for_each`] with both weights: (head, up, down).
    #[inline(always)]
    pub fn for_each_both(&self, node: u32, mut each: impl FnMut(u32, f32, f32)) {
        let arcs = self.node(node);
        for (index, (up, down)) in arcs.up.iter().zip(arcs.down).enumerate() {
            each(arcs.head(index), f32::from_bits(*up), f32::from_bits(*down));
        }
    }

    /// Arcs stored.
    pub fn arc_count(&self) -> usize {
        (0..self.node_count as u32)
            .into_par_iter()
            .with_min_len(TASK_BLOCKS * BLOCK_NODES)
            .map(|node| self.node(node).up.len())
            .sum()
    }

    /// The search up from `node`: every node its usable arcs lead up to,
    /// itself included, with the distance along them (`down`: along the
    /// weights higher → lower, so from that node down to `node`), into
    /// `out`, by rank. Two nodes' distance is the least sum over the nodes
    /// both searches reach.
    pub fn search_up(&self, node: u32, down: bool, out: &mut Vec<(u32, f64)>) {
        out.clear();
        out.push((node, 0.0));
        let mut next = 0;
        while let Some((from, distance)) = out.get(next).copied() {
            next += 1;
            // Both the arcs and the nodes found are in rank order.
            let mut at = next;
            self.for_each(from, down, |head, weight| {
                if weight == f32::INFINITY {
                    return;
                }
                let value = distance + f64::from(weight);
                while out.get(at).is_some_and(|(found, _)| *found < head) {
                    at += 1;
                }
                match out.get_mut(at) {
                    Some((found, least)) if *found == head => *least = least.min(value),
                    _ => out.insert(at, (head, value)),
                }
            });
        }
    }
}

/// The words of the `index`-th of the columns in `columns`; `None` when they
/// are out of bounds.
fn part(section: &[u32], columns: u32, index: usize) -> Option<Range<usize>> {
    let count = columns.count_ones() as usize;
    let end = |index: usize| {
        let words = section.get(2 * index..2 * index + 2)?;
        usize::try_from(u64::from(words[0]) | u64::from(words[1]) << 32).ok()
    };
    let start = match index.checked_sub(1) {
        Some(before) => end(before)?,
        None => 2 * count,
    };
    let range = start..end(index)?;
    (index < count && start >= 2 * count && start <= range.end && range.end <= section.len())
        .then_some(range)
}

/// The words of `section` that hold the blocks of `nodes`, per column of
/// `columns` (to read ahead of a search or a check); out of bounds ones are
/// left out.
pub fn words_of(
    section: &[u32],
    columns: u32,
    node_count: usize,
    nodes: Range<usize>,
) -> impl Iterator<Item = Range<usize>> {
    let blocks = nodes.start / BLOCK_NODES..nodes.end.div_ceil(BLOCK_NODES);
    (0..columns.count_ones() as usize).filter_map(move |index| {
        let part = part(section, columns, index)?;
        let words = &section[part.clone()];
        let start = *words.get(blocks.start)? as usize;
        let end = if blocks.end >= node_count.div_ceil(BLOCK_NODES) {
            words.len()
        } else {
            *words.get(blocks.end)? as usize
        };
        (start <= end && end <= words.len()).then(|| part.start + start..part.start + end)
    })
}

// -------------------------------------------------------------------------
// Checking
// -------------------------------------------------------------------------

/// Whether `section` holds the search arcs of `columns` (a bitmask) over
/// `node_count` nodes as [`encode`] lays them out: every read stays in
/// bounds, and every arc leads to a higher rank, so searches end; weights
/// are not negative or NaN. One parallel pass. That they are the arcs the
/// package's costs give is [`crate::format::PackageFile::verify`]'s check.
pub fn check(section: &[u32], columns: u32, node_count: usize) -> bool {
    let count = columns.count_ones() as usize;
    if columns == 0 || node_count >= NO_NODE as usize {
        return false;
    }
    let ends_last = part(section, columns, count - 1).is_some_and(|last| last.end == section.len());
    ends_last && check_range(section, columns, node_count, 0..node_count)
}

/// [`check`]'s checks of the blocks that hold `nodes` (a cell's).
pub fn check_range(section: &[u32], columns: u32, node_count: usize, nodes: Range<usize>) -> bool {
    if nodes.is_empty() {
        return true;
    }
    if nodes.end > node_count {
        return false;
    }
    (0..columns.count_ones() as usize).all(|index| {
        part(section, columns, index).is_some_and(|range| {
            let words = &section[range];
            (nodes.start / BLOCK_NODES..nodes.end.div_ceil(BLOCK_NODES))
                .into_par_iter()
                .with_min_len(TASK_BLOCKS)
                .all(|block| check_block(words, node_count, block).is_some())
        })
    })
}

/// `Some` when block `block` of a column's part follows the one before it,
/// or the index, and its nodes' arcs are valid.
fn check_block(words: &[u32], node_count: usize, block: usize) -> Option<()> {
    let blocks = node_count.div_ceil(BLOCK_NODES);
    let start = |block: usize| Some(*words.get(..blocks)?.get(block)? as usize);
    let at = start(block)?;
    if block == 0 && at != blocks {
        return None;
    }
    let head: &[u32; BLOCK_HEAD] = words.get(at..)?.first_chunk()?;
    let arcs = &words[at + BLOCK_HEAD..];
    let mut from = 0;
    for slot in 0..BLOCK_NODES {
        let node = block * BLOCK_NODES + slot;
        let end = (head[2 + slot / 2] >> (16 * (slot & 1)) & 0xffff) as usize;
        let arcs = arcs.get(from..end)?;
        from = end;
        if node >= node_count {
            if !arcs.is_empty() {
                return None;
            }
            continue;
        }
        let (one, narrow) = (head[0] >> slot & 1 != 0, head[1] >> slot & 1 != 0);
        let count = arc_count(arcs.len(), narrow, one);
        if word_count(count, narrow, one) != arcs.len() {
            return None;
        }
        let (heads, weights) = arcs.split_at(arcs.len() - if one { count } else { 2 * count });
        let node = NodeArcs {
            node: node as u32,
            narrow,
            heads,
            up: weights,
            down: weights,
        };
        let mut above = node.node;
        for index in 0..count {
            let head = node.head(index);
            if head <= above || head as usize >= node_count {
                return None;
            }
            above = head;
        }
        // Not negative or NaN.
        if !weights.iter().all(|bits| f32::from_bits(*bits) >= 0.0) {
            return None;
        }
    }
    let next = if block + 1 == blocks {
        words.len()
    } else {
        start(block + 1)?
    };
    (at + BLOCK_HEAD + from == next).then_some(())
}

// -------------------------------------------------------------------------
// Packing
// -------------------------------------------------------------------------

/// One column's part from its costs (`cost`, per edge) and the edges' turn
/// floors ([`crate::turn_cost`]): customized on `arcs`, pruned and packed.
/// `None` when it outgrows the layout ([`encode`]).
pub fn build(
    arcs: &CchArcs,
    arrays: &CustomizationArrays,
    cost: &[f32],
    floors: &[f32],
) -> Option<Vec<u32>> {
    let cost = with_floors(cost, floors);
    let (mut up, mut down) = customize(arcs, arrays, &cost);
    drop(cost);
    prune(arcs, &mut up, &mut down);
    encode(arcs, &up, &down)
}

/// The section of `columns` columns' parts ([`encode`]), in column order.
pub fn section(parts: &[Vec<u32>]) -> Vec<u32> {
    let mut end = 2 * parts.len() as u64;
    let mut section = Vec::with_capacity(end as usize + parts.iter().map(Vec::len).sum::<usize>());
    for part in parts {
        end += part.len() as u64;
        section.extend([end as u32, (end >> 32) as u32]);
    }
    for part in parts {
        section.extend_from_slice(part);
    }
    section
}

/// One column's part: the arcs of `arcs` (node ids as ranks) with a finite
/// weight `up` or `down`. `None` when it outgrows the layout: a block's arcs
/// past 2^16 words, or the part past 2^32.
pub fn encode(arcs: &CchArcs, up: &[f32], down: &[f32]) -> Option<Vec<u32>> {
    let blocks = arcs.node_count().div_ceil(BLOCK_NODES);
    let tasks = (0..blocks.div_ceil(TASK_BLOCKS))
        .into_par_iter()
        .map(|task| {
            let first = task * TASK_BLOCKS;
            let mut words = Vec::new();
            let mut starts = Vec::with_capacity(TASK_BLOCKS);
            for block in first..(first + TASK_BLOCKS).min(blocks) {
                starts.push(words.len());
                encode_block(arcs, up, down, block, &mut words)?;
            }
            Some((starts, words))
        })
        .collect::<Option<Vec<_>>>()?;
    let len = blocks + tasks.iter().map(|(_, words)| words.len()).sum::<usize>();
    u32::try_from(len).ok()?;
    let mut part = Vec::with_capacity(len);
    let mut base = blocks;
    for (starts, words) in &tasks {
        part.extend(starts.iter().map(|start| (base + start) as u32));
        base += words.len();
    }
    for (_, words) in tasks {
        part.extend_from_slice(&words);
    }
    Some(part)
}

/// Appends block `block` to `words`.
fn encode_block(
    arcs: &CchArcs,
    up: &[f32],
    down: &[f32],
    block: usize,
    words: &mut Vec<u32>,
) -> Option<()> {
    let start = words.len();
    let mut head = [0u32; BLOCK_HEAD];
    words.extend(head);
    for slot in 0..BLOCK_NODES {
        let node = block * BLOCK_NODES + slot;
        if node < arcs.node_count() {
            let range = arcs.up(node);
            let kept = || {
                range
                    .clone()
                    .filter(|arc| up[*arc] < f32::INFINITY || down[*arc] < f32::INFINITY)
            };
            let one = kept().all(|arc| up[arc].to_bits() == down[arc].to_bits());
            let above = |arc: usize| arcs.up_head[arc] - node as u32;
            let narrow = kept()
                .next_back()
                .is_none_or(|last| u16::try_from(above(last)).is_ok());
            head[0] |= u32::from(one) << slot;
            head[1] |= u32::from(narrow) << slot;
            if narrow {
                let first = words.len();
                for (index, arc) in kept().enumerate() {
                    if index % 2 == 0 {
                        words.push(above(arc));
                    } else {
                        words[first + index / 2] |= above(arc) << 16;
                    }
                }
            } else {
                words.extend(kept().map(|arc| arcs.up_head[arc]));
            }
            words.extend(kept().map(|arc| up[arc].to_bits()));
            if !one {
                words.extend(kept().map(|arc| down[arc].to_bits()));
            }
        }
        let end = u16::try_from(words.len() - start - BLOCK_HEAD).ok()?;
        head[2 + slot / 2] |= u32::from(end) << (16 * (slot % 2));
    }
    words[start..start + BLOCK_HEAD].copy_from_slice(&head);
    Some(())
}

// -------------------------------------------------------------------------
// Pruning
// -------------------------------------------------------------------------

/// Nodes with at least this many upward arcs share their detours out among
/// threads, when they are above the parallel subtrees (tests: few, so that
/// their small graphs have some).
const SPLIT_ARCS: usize = if cfg!(test) { 6 } else { 256 };

/// Makes infinite every weight of the metric `up`, `down`, customized on
/// `arcs` ([`crate::cch::customize`]), that has a detour through a higher
/// node costing no more: the distances the metric's searches find stay the
/// same without those arcs (but for f64 rounding), and most weights go.
///
/// From the top rank down, each arc's least cost over any path through
/// nodes above its lower end is known from its ends' triangles with the
/// lower end's other upward arcs, whose own least costs are known already. A
/// weight goes when such a path starts with a cheaper arc and costs no more
/// than it; the cheaper arc either stays or has a detour by one cheaper
/// still, so a path of arcs that stay is always left. Least costs are kept
/// in f32 rounded up, so rounding only ever keeps an arc too many. The
/// result is the same on any number of threads.
pub fn prune(arcs: &CchArcs, up: &mut [f32], down: &mut [f32]) {
    let n = arcs.node_count();
    assert!(up.len() == arcs.arc_count() && down.len() == arcs.arc_count());
    let (mut least_up, mut least_down) = (up.to_vec(), down.to_vec());
    let pruner = Pruner {
        arcs,
        up: SyncPtr(up.as_mut_ptr()),
        down: SyncPtr(down.as_mut_ptr()),
        least_up: SyncPtr(least_up.as_mut_ptr()),
        least_down: SyncPtr(least_down.as_mut_ptr()),
    };
    let (top, tasks) = subtrees(arcs, n / (16 * rayon::current_num_threads()));
    let mut scratch = Scratch::default();
    for node in top {
        // SAFETY: one node at a time, from the top rank down, and a node's
        // upward neighbours are its ancestors, all in `top`.
        unsafe { pruner.prune_node(node as usize, true, &mut scratch) };
    }
    tasks.into_par_iter().for_each(|nodes| {
        let mut scratch = Scratch::default();
        for node in nodes {
            // SAFETY: as above, and no node of another subtree is an
            // ancestor of one of this subtree's, or has its arcs.
            unsafe { pruner.prune_node(node as usize, false, &mut scratch) };
        }
    });
}

/// The elimination tree cut into subtrees of at most `limit` nodes (small
/// ones grouped) and the nodes above them, each list from the highest rank
/// down.
fn subtrees(arcs: &CchArcs, limit: usize) -> (Vec<u32>, Vec<Vec<u32>>) {
    const TOP: u32 = u32::MAX;
    let limit = limit.max(1) as u32;
    let n = arcs.node_count();
    let mut size = vec![1u32; n];
    for x in 0..n {
        let parent = arcs.parent(x);
        if parent != NO_NODE {
            size[parent as usize] += size[x];
        }
    }
    let mut top = Vec::new();
    let mut tasks: Vec<Vec<u32>> = Vec::new();
    // A node's task replaces its size once it is known: parents first.
    let mut task_of = size;
    let mut filled = limit;
    for x in (0..n).rev() {
        let parent = arcs.parent(x);
        let inherited = if parent == NO_NODE {
            TOP
        } else {
            task_of[parent as usize]
        };
        let task = if inherited != TOP {
            inherited
        } else if task_of[x] > limit {
            TOP
        } else {
            if filled.saturating_add(task_of[x]) > limit {
                tasks.push(Vec::new());
                filled = 0;
            }
            filled += task_of[x];
            tasks.len() as u32 - 1
        };
        task_of[x] = task;
        match task {
            TOP => top.push(x as u32),
            task => tasks[task as usize].push(x as u32),
        }
    }
    (top, tasks)
}

/// The least costs of a node's upward arcs by detours, each way.
#[derive(Default)]
struct Scratch {
    up: Vec<f64>,
    down: Vec<f64>,
}

impl Scratch {
    fn reset(&mut self, arcs: usize) {
        for costs in [&mut self.up, &mut self.down] {
            costs.clear();
            costs.resize(arcs, f64::INFINITY);
        }
    }
}

struct Pruner<'a> {
    arcs: &'a CchArcs,
    up: SyncPtr,
    down: SyncPtr,
    /// Per arc, its least cost over paths through nodes above its lower end.
    least_up: SyncPtr,
    least_down: SyncPtr,
}

impl Pruner<'_> {
    /// Sets the least costs of node `x`'s arcs and prunes its weights.
    ///
    /// # Safety
    /// `x`'s ancestors must be done, and nothing else may read or write
    /// `x`'s arcs meanwhile.
    unsafe fn prune_node(&self, x: usize, split: bool, scratch: &mut Scratch) {
        let own = self.arcs.up(x);
        let len = own.len();
        if len < 2 {
            return;
        }
        // SAFETY: only this call has x's arcs (the caller's).
        let (up, down) = unsafe {
            (
                std::slice::from_raw_parts_mut(self.up.0.add(own.start), len),
                std::slice::from_raw_parts_mut(self.down.0.add(own.start), len),
            )
        };
        scratch.reset(len);
        if split && len >= SPLIT_ARCS {
            // Row i has len - i triangles: rows from both ends side by side
            // make even tasks.
            let (up, down) = (&*up, &*down);
            let least = (0..len.div_ceil(2))
                .into_par_iter()
                .with_min_len(8)
                .fold(
                    || {
                        let mut scratch = Scratch::default();
                        scratch.reset(len);
                        scratch
                    },
                    |mut scratch, i| {
                        // SAFETY: the caller's.
                        unsafe {
                            self.detours(x, i, up, down, &mut scratch);
                            if len - 1 - i != i {
                                self.detours(x, len - 1 - i, up, down, &mut scratch);
                            }
                        }
                        scratch
                    },
                )
                .collect::<Vec<_>>();
            for other in &least {
                for (into, from) in [
                    (&mut scratch.up, &other.up),
                    (&mut scratch.down, &other.down),
                ] {
                    for (into, from) in into.iter_mut().zip(from) {
                        *into = into.min(*from);
                    }
                }
            }
        } else {
            for i in 0..len {
                // SAFETY: the caller's.
                unsafe { self.detours(x, i, up, down, scratch) };
            }
        }
        for (weights, least, detours) in [
            (up, self.least_up, &scratch.up),
            (down, self.least_down, &scratch.down),
        ] {
            for (index, (weight, detour)) in weights.iter_mut().zip(detours).enumerate() {
                if *detour <= f64::from(*weight) {
                    // SAFETY: x's arcs again.
                    unsafe { *least.0.add(own.start + index) = round_up(*detour) };
                    *weight = f32::INFINITY;
                }
            }
        }
    }

    /// Lowers the detour costs of `x`'s arcs by its triangles with its
    /// `i`-th upward neighbour and the higher ones.
    ///
    /// # Safety
    /// As [`Self::prune_node`]; `up` and `down` are `x`'s weights.
    #[inline(always)]
    unsafe fn detours(&self, x: usize, i: usize, up: &[f32], down: &[f32], scratch: &mut Scratch) {
        let heads = &self.arcs.up_head[self.arcs.up(x)];
        let between = self.arcs.up(heads[i] as usize);
        let above = &self.arcs.up_head[between.clone()];
        let (up_i, down_i) = (up[i], down[i]);
        let mut at = 0;
        let detour = |costs: &mut f64, first: f32, rest: f32, weight: f32| {
            // Only a cheaper arc starts a detour: see `prune`.
            if first < weight {
                *costs = costs.min(f64::from(first) + f64::from(rest));
            }
        };
        for j in i + 1..heads.len() {
            // Two upward neighbours of a node have an arc between them.
            while above[at] != heads[j] {
                at += 1;
            }
            // SAFETY: an arc of an ancestor of x: done.
            let (i_to_j, j_to_i) = unsafe {
                (
                    *self.least_up.0.add(between.start + at),
                    *self.least_down.0.add(between.start + at),
                )
            };
            detour(&mut scratch.up[j], up_i, i_to_j, up[j]);
            detour(&mut scratch.up[i], up[j], j_to_i, up_i);
            detour(&mut scratch.down[j], down_i, j_to_i, down[j]);
            detour(&mut scratch.down[i], down[j], i_to_j, down_i);
        }
    }
}

#[derive(Clone, Copy)]
struct SyncPtr(*mut f32);
// SAFETY: used only as `prune_node` requires.
unsafe impl Send for SyncPtr {}
unsafe impl Sync for SyncPtr {}

/// The least f32 at or above `value`.
#[inline]
fn round_up(value: f64) -> f32 {
    let rounded = value as f32;
    if f64::from(rounded) < value {
        rounded.next_up()
    } else {
        rounded
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cch::{CchGraph, CustomizationArrays, customize};
    use crate::format::Section;

    /// A road-like node graph with random one-way costs per edge.
    struct Graph {
        first_out: Vec<u32>,
        edge_target: Vec<u32>,
        lone_in_edge: Vec<u32>,
        lone_in_present: Vec<u64>,
        cost: Vec<f32>,
    }

    impl Graph {
        /// A `side` × `side` grid with a few long edges, numbered in random
        /// order (a bad hierarchy: many arcs), costs drawn from
        /// `costs` values; every edge has its twin, some of them unusable.
        fn grid(side: usize, seed: u64, costs: u64) -> Self {
            let mut state = seed;
            let mut below = move |bound: u64| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state % bound
            };
            let n = side * side;
            let mut number = (0..n).collect::<Vec<_>>();
            for i in (1..n).rev() {
                number.swap(i, below(i as u64 + 1) as usize);
            }
            let mut edges = Vec::new();
            let mut join = |a: usize, b: usize, below: &mut dyn FnMut(u64) -> u64| {
                let cost = |below: &mut dyn FnMut(u64) -> u64| match below(8) {
                    0 => f32::INFINITY,
                    _ => below(costs) as f32,
                };
                let there = cost(below);
                let back = match below(2) {
                    0 => there,
                    _ => cost(below),
                };
                edges.push((number[a] as u32, number[b] as u32, there));
                edges.push((number[b] as u32, number[a] as u32, back));
            };
            for x in 0..side {
                for y in 0..side {
                    let node = x * side + y;
                    if x + 1 < side {
                        join(node, node + side, &mut below);
                    }
                    if y + 1 < side {
                        join(node, node + 1, &mut below);
                    }
                }
            }
            for _ in 0..side / 2 {
                let (a, b) = (below(n as u64) as usize, below(n as u64) as usize);
                join(a, b, &mut below);
            }
            edges.sort_by_key(|(from, to, _)| (*from, *to));
            let mut first_out = vec![0u32; n + 1];
            for (from, ..) in &edges {
                first_out[*from as usize + 1] += 1;
            }
            for x in 0..n {
                first_out[x + 1] += first_out[x];
            }
            Self {
                first_out,
                edge_target: edges.iter().map(|(_, to, _)| *to).collect(),
                lone_in_edge: Vec::new(),
                lone_in_present: vec![0; n.div_ceil(64)],
                cost: edges.iter().map(|(.., cost)| *cost).collect(),
            }
        }

        fn graph(&self) -> CchGraph<'_> {
            CchGraph {
                first_out: &self.first_out,
                edge_target: (&self.edge_target).into(),
                lone_in_edge: &self.lone_in_edge,
                lone_in_present: &self.lone_in_present,
            }
        }

        fn metric(&self) -> (CchArcs, Vec<f32>, Vec<f32>) {
            let arcs = CchArcs::build(&self.graph(), None).unwrap();
            let arrays = CustomizationArrays::build(&self.graph(), &arcs).unwrap();
            let (up, down) = customize(&arcs, &arrays, &self.cost);
            (arcs, up, down)
        }

        /// Shortest distances from `source` (Bellman-Ford).
        fn distances(&self, source: usize) -> Vec<f64> {
            let n = self.first_out.len() - 1;
            let mut distance = vec![f64::INFINITY; n];
            distance[source] = 0.0;
            loop {
                let mut changed = false;
                for u in 0..n {
                    for e in self.first_out[u] as usize..self.first_out[u + 1] as usize {
                        let value = distance[u] + f64::from(self.cost[e]);
                        let v = self.edge_target[e] as usize;
                        if value < distance[v] {
                            distance[v] = value;
                            changed = true;
                        }
                    }
                }
                if !changed {
                    return distance;
                }
            }
        }
    }

    fn pruned(graph: &Graph) -> (CchArcs, Vec<u32>, [usize; 2]) {
        let (arcs, mut up, mut down) = graph.metric();
        let usable = |up: &[f32], down: &[f32]| {
            up.iter()
                .chain(down)
                .filter(|weight| weight.is_finite())
                .count()
        };
        let before = usable(&up, &down);
        prune(&arcs, &mut up, &mut down);
        let after = usable(&up, &down);
        let words = section(&[encode(&arcs, &up, &down).unwrap()]);
        (arcs, words, [before, after])
    }

    #[test]
    fn pruned_arcs_keep_every_distance() {
        // Costs of few values: many equal paths, and free edges.
        for (seed, costs) in [(3, 3), (5, 1000), (7, 2), (11, 40)] {
            let graph = Graph::grid(9, seed, costs);
            let n = graph.first_out.len() - 1;
            let (_, words, [before, after]) = pruned(&graph);
            assert!(after < before, "{after} of {before}");
            assert!(check(&words, 1, n));
            let arcs = SearchArcs::of_column(&words, 1, n, 0).unwrap();
            let (mut from, mut to) = (Vec::new(), Vec::new());
            for source in 0..n {
                let expected = graph.distances(source);
                arcs.search_up(source as u32, false, &mut from);
                assert!(from.windows(2).all(|pair| pair[0].0 < pair[1].0));
                for (target, expected) in expected.iter().enumerate() {
                    arcs.search_up(target as u32, true, &mut to);
                    let mut least = f64::INFINITY;
                    for (node, distance) in &from {
                        if let Ok(at) = to.binary_search_by_key(node, |(node, _)| *node) {
                            least = least.min(distance + to[at].1);
                        }
                    }
                    assert_eq!(least, *expected, "seed {seed}: {source} -> {target}");
                }
            }
        }
    }

    #[test]
    fn pruning_and_packing_do_not_depend_on_the_threads() {
        let graph = Graph::grid(24, 17, 500);
        let on = |threads: usize| {
            rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .build()
                .unwrap()
                .install(|| pruned(&graph).1)
        };
        let one = on(1);
        assert_eq!(on(2), one);
        assert_eq!(on(5), one);
    }

    #[test]
    fn packed_arcs_read_back() {
        // Node counts around a block's end; a wide node (its last head more
        // than 2^16 above it) and both kinds of weights.
        for n in [1, 31, 32, 33, 70_000] {
            let mut first_up = vec![0u64];
            let (mut up_head, mut up, mut down) = (Vec::new(), Vec::new(), Vec::new());
            for x in 0..n {
                let heads = [x + 1, x + 3, x + 65_535, x + 65_536];
                for head in heads.into_iter().filter(|head| *head < n).take(1 + x % 4) {
                    up_head.push(head as u32);
                    let weight = (head % 7) as f32;
                    up.push(if head % 5 == 0 { f32::INFINITY } else { weight });
                    down.push(if x % 3 == 0 {
                        weight + 1.0
                    } else {
                        *up.last().unwrap()
                    });
                }
                first_up.push(up_head.len() as u64);
            }
            // SAFETY: the arrays outlive the topology.
            let arcs = unsafe { CchArcs::stored(&first_up, &up_head) };
            let part = encode(&arcs, &up, &down).unwrap();
            let words = section(&[part.clone(), Vec::new(), part.clone()]);
            // An empty part is damaged; the others read.
            assert!(!check(&words, 0b10101, n));
            let words = section(&[part.clone(), part]);
            assert!(check(&words, 0b10100, n), "{n} nodes");
            assert!(SearchArcs::of_column(&words, 0b10100, n, 3).is_none());
            for column in [2, 4] {
                let read = SearchArcs::of_column(&words, 0b10100, n, column).unwrap();
                let mut count = 0;
                for x in 0..n {
                    let mut stored = Vec::new();
                    read.for_each_both(x as u32, |y, up, down| stored.push((y, up, down)));
                    let expected = arcs
                        .up(x)
                        .filter(|arc| up[*arc].is_finite() || down[*arc].is_finite())
                        .map(|arc| (up_head[arc], up[arc], down[arc]))
                        .collect::<Vec<_>>();
                    assert_eq!(stored, expected, "node {x} of {n}");
                    count += stored.len();
                }
                assert_eq!(read.arc_count(), count);
            }
            let all = words_of(&words, 0b10100, n, 0..n).collect::<Vec<_>>();
            assert_eq!(all.len(), 2);
            assert_eq!(all[1].end, words.len());
        }
    }

    #[test]
    fn damage_is_found_without_a_panic() {
        let graph = Graph::grid(8, 23, 100);
        let n = graph.first_out.len() - 1;
        let (_, words, _) = pruned(&graph);
        assert!(check(&words, 1, n));
        // Every word, with a few bits flipped: rejected, or still arcs that
        // lead up, whose searches end.
        let mut out = Vec::new();
        let mut rejected = 0;
        for at in 0..words.len() {
            for bits in [1, 1 << 7, 1 << 16, 1 << 31, u32::MAX] {
                let mut damaged = words.clone();
                damaged[at] ^= bits;
                if !check(&damaged, 1, n) {
                    rejected += 1;
                    continue;
                }
                let arcs = SearchArcs::of_column(&damaged, 1, n, 0).unwrap();
                for node in 0..n as u32 {
                    arcs.search_up(node, false, &mut out);
                    arcs.search_up(node, true, &mut out);
                }
            }
        }
        assert!(rejected > words.len());
        for len in 0..words.len() {
            assert!(!check(&words[..len], 1, n), "{len} words");
        }
        assert!(!check(&words, 0, n) && !check(&words, 0b11, n));
        assert!(!check(&words, 1, n + BLOCK_NODES));
        assert_eq!(Section::from_id(326), Some(Section::CchSearchArcs));
    }
}
