//! The CCH (customizable contraction hierarchy) of a package's node graph in
//! its stored order, and its customization: the arrays CCH lower-bound
//! potentials are built from, shared by the engine, which builds them from
//! an open package, and the compiler.
//!
//! 1. **Topology** ([`CchArcs::build`]). For each node by rank, its lowest
//!    upward neighbour `u` inherits its other upward neighbours; `u` is its
//!    elimination-tree parent. Arcs are stored once (lower → higher rank)
//!    with a weight per direction. A node's upward list is final once its
//!    children (lower ranks) have been eliminated, so it is appended to the
//!    arc array directly.
//! 2. **Customization** ([`customize`]) of one cost column: arcs start at the
//!    least cost of the edges they stand for, then every lower triangle is
//!    relaxed, node by node in elimination-tree level order, in parallel
//!    within a level ("pull": a node writes only its own arcs); above the
//!    last wide level, each node as soon as its children are done. Weights
//!    are f32 rounded *down* from f64 sums, so every weight respects its
//!    lower triangles exactly, whatever the order: the metric is the same
//!    bits on any number of threads and on every platform.
//!
//! The arrays only customization reads ([`CustomizationArrays`]) are apart
//! from the topology, so that a caller can drop them between
//! customizations.

use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicBool, AtomicU32};
use std::sync::{Mutex, PoisonError};

use rayon::prelude::*;
use rustc_hash::FxHashMap;

use crate::edges::EdgeTargets;

/// No node (a root's parent, an edge without an arc).
pub const NO_NODE: u32 = u32::MAX;
/// Marks an edge's arc as lower → higher rank in
/// [`CustomizationArrays::edge_arc`].
pub const UP_BIT: u32 = 1 << 31;

/// The node graph a CCH is built on: a package's adjacency.
#[derive(Clone, Copy)]
pub struct CchGraph<'a> {
    /// CSR offsets of each node's out-edges (`node_count + 1`).
    pub first_out: &'a [u32],
    pub edge_target: EdgeTargets<'a>,
    /// The edges without a twin, by (target, edge) (see
    /// `Section::LoneInEdge`), and `[node / 64]` bits at their targets: with
    /// the out-edges' twins, every node's in-edges.
    pub lone_in_edge: &'a [u32],
    pub lone_in_present: &'a [u64],
}

impl CchGraph<'_> {
    pub fn node_count(&self) -> usize {
        self.first_out.len().saturating_sub(1)
    }

    pub fn edge_count(&self) -> usize {
        self.edge_target.len()
    }

    /// The source of `edge`.
    fn edge_source(&self, edge: usize) -> u32 {
        (self
            .first_out
            .partition_point(|first| *first as usize <= edge)
            - 1) as u32
    }
}

/// An array of a topology or a metric: built, or stored in a package and
/// read where the package is mapped.
pub enum CchArray<T: 'static> {
    Built(Vec<T>),
    Stored(&'static [T]),
}

impl<T> CchArray<T> {
    /// An array read from `slice`, a stored section.
    ///
    /// # Safety
    /// `slice` must stay valid and unchanged for as long as the array (or
    /// anything holding it) lives: the package it was read from is kept open
    /// and its mapping in place.
    pub unsafe fn stored(slice: &[T]) -> Self {
        // SAFETY: the caller keeps the memory alive (see above).
        Self::Stored(unsafe { std::slice::from_raw_parts(slice.as_ptr(), slice.len()) })
    }

    /// Bytes of heap the array holds (none when stored).
    pub fn heap_bytes(&self) -> usize {
        match self {
            Self::Built(values) => values.len() * size_of::<T>(),
            Self::Stored(_) => 0,
        }
    }

    pub fn is_stored(&self) -> bool {
        matches!(self, Self::Stored(_))
    }

    /// The values as a vector (copied when stored).
    pub fn into_vec(self) -> Vec<T>
    where
        T: Clone,
    {
        match self {
            Self::Built(values) => values,
            Self::Stored(values) => values.to_vec(),
        }
    }
}

impl<'a, T> IntoIterator for &'a CchArray<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<T> std::ops::Deref for CchArray<T> {
    type Target = [T];

    #[inline]
    fn deref(&self) -> &[T] {
        match self {
            Self::Built(values) => values,
            Self::Stored(values) => values,
        }
    }
}

/// The node order: node → rank and back.
pub enum CchOrder {
    /// Node ids are ranks (format 3, [`crate::format::PackageLayout::nodes_by_rank`]).
    Identity(usize),
    Permutation {
        /// Node → rank.
        rank: Vec<u32>,
        /// Rank → node.
        node: Vec<u32>,
    },
}

impl CchOrder {
    /// The rank of `node`.
    #[inline]
    pub fn rank(&self, node: u32) -> u32 {
        match self {
            Self::Identity(_) => node,
            Self::Permutation { rank, .. } => rank[node as usize],
        }
    }

    /// The node of rank `rank`.
    #[inline]
    pub fn node(&self, rank: u32) -> u32 {
        match self {
            Self::Identity(_) => rank,
            Self::Permutation { node, .. } => node[rank as usize],
        }
    }

    pub fn len(&self) -> usize {
        match self {
            Self::Identity(n) => *n,
            Self::Permutation { rank, .. } => rank.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn heap_bytes(&self) -> usize {
        match self {
            Self::Identity(_) => 0,
            Self::Permutation { rank, node } => 4 * (rank.len() + node.len()),
        }
    }
}

/// The topology: the order, the upward arcs and the elimination tree.
pub struct CchArcs {
    pub order: CchOrder,
    /// By rank: upward arcs `first_up[x]..first_up[x + 1]`, heads by rank in
    /// strictly ascending order, each above `x`. The first head is `x`'s
    /// elimination-tree parent ([`Self::parent`]).
    pub first_up: CchArray<u64>,
    pub up_head: CchArray<u32>,
}

impl CchArcs {
    /// The topology of `g` in the order `ranks` (node → rank); `None` unless
    /// `ranks` is a permutation of the nodes, or when the arcs outgrow the
    /// 31-bit arc ids (far beyond a regional package).
    ///
    /// The node graph by rank, its elimination tree (Liu's algorithm on the
    /// lower neighbours), then the elimination itself: a node's upward
    /// neighbours are its own and its children's but the child itself (each
    /// child's list starts with this node, its parent). Subtrees of the tree
    /// are independent, so each task eliminates one in post-order; the nodes
    /// above them follow in rank order. Every list is a sorted set, whichever
    /// thread builds it, so the arrays are the same on any number of
    /// threads. On one or two threads the tasks cost more than they save, so
    /// the elimination runs in rank order on one thread instead; the arrays
    /// are the same.
    /// `None` for `ranks`: node ids are ranks.
    pub fn build(g: &CchGraph<'_>, ranks: Option<&[u32]>) -> Option<Self> {
        let n = g.node_count();
        let identity;
        let ranks = match ranks {
            Some(ranks) => ranks,
            None => {
                identity = (0..n as u32).collect::<Vec<_>>();
                &identity
            }
        };
        if ranks.len() != n {
            return None;
        }
        let (rank, node) = rank_and_node(ranks)?;
        let (first_up, up_head) = if rayon::current_num_threads() < PARALLEL_THREADS {
            let (first_up, up_head, _) = eliminate_in_rank_order(g, &rank)?;
            (first_up, up_head)
        } else {
            let adjacency = RankAdjacency::build(g, &rank, &node)?;
            let lists = eliminate(&adjacency)?;
            drop(adjacency);
            lists.assemble()?
        };
        let order = if rank.iter().enumerate().all(|(v, r)| v as u32 == *r) {
            CchOrder::Identity(n)
        } else {
            CchOrder::Permutation { rank, node }
        };
        Some(Self {
            order,
            first_up: CchArray::Built(first_up.into_iter().map(u64::from).collect()),
            up_head: CchArray::Built(up_head),
        })
    }

    pub fn node_count(&self) -> usize {
        self.order.len()
    }

    pub fn arc_count(&self) -> usize {
        self.up_head.len()
    }

    /// Rank `x`'s upward arcs.
    #[inline]
    pub fn up(&self, x: usize) -> std::ops::Range<usize> {
        self.first_up[x] as usize..self.first_up[x + 1] as usize
    }

    /// Rank `x`'s elimination-tree parent (its lowest upward neighbour), or
    /// [`NO_NODE`] for a root.
    #[inline]
    pub fn parent(&self, x: usize) -> u32 {
        let arcs = self.up(x);
        if arcs.is_empty() {
            NO_NODE
        } else {
            self.up_head[arcs.start]
        }
    }

    /// The arrays in memory, in bytes.
    pub fn heap_bytes(&self) -> usize {
        self.order.heap_bytes() + self.first_up.heap_bytes() + self.up_head.heap_bytes()
    }
}

impl CchArcs {
    /// The topology a package stores (`Section::CchFirstUp`,
    /// `Section::CchUpHead`), read in place; node ids are ranks.
    ///
    /// # Safety
    /// As [`CchArray::stored`], for both slices. They must also pass
    /// [`check_stored_arcs`] (the package checks them at open): the searches
    /// and the customization index by them unchecked.
    pub unsafe fn stored(first_up: &[u64], up_head: &[u32]) -> Self {
        // SAFETY: the caller's.
        unsafe {
            Self {
                order: CchOrder::Identity(first_up.len().saturating_sub(1)),
                first_up: CchArray::stored(first_up),
                up_head: CchArray::stored(up_head),
            }
        }
    }
}

/// Nodes per parallel task of the stored-topology checks.
const CHECK_NODES: usize = 1 << 14;

/// Whether `first_up` and `up_head` are a CCH topology, as
/// [`CchArcs::build`] makes them with node ids as ranks: `first_up` starts at
/// 0, never decreases and ends at `up_head`'s length, below 2^31 arcs; each
/// node's heads strictly ascend, above the node and below the node count;
/// and each node's heads but the first (its parent) are heads of its
/// parent. The last property makes every upward neighbour an ancestor and
/// every lower triangle's third arc exist, which the potentials and the
/// customization rely on. One parallel pass over the arrays.
pub fn check_stored_arcs(first_up: &[u64], up_head: &[u32]) -> bool {
    let Some(n) = first_up.len().checked_sub(1) else {
        return false;
    };
    if first_up[0] != 0
        || first_up[n] != up_head.len() as u64
        || up_head.len() >= UP_BIT as usize
        || n >= NO_NODE as usize
    {
        return false;
    }
    let ascending = first_up
        .par_windows(2)
        .with_min_len(CHECK_NODES)
        .all(|pair| pair[0] <= pair[1]);
    ascending
        && (0..n.div_ceil(CHECK_NODES)).into_par_iter().all(|chunk| {
            let start = chunk * CHECK_NODES;
            check_arcs_range(first_up, up_head, start..(start + CHECK_NODES).min(n))
        })
}

/// [`check_stored_arcs`]'s per-node checks over `nodes`. A list whose
/// bounds in `first_up` don't ascend within `up_head` fails the check, so
/// it never panics; a node's check reads its parent's list, which another
/// range may hold (a per-cell check needs the cell's ancestors checked).
pub fn check_arcs_range(first_up: &[u64], up_head: &[u32], nodes: std::ops::Range<usize>) -> bool {
    let Some(n) = first_up.len().checked_sub(1) else {
        return nodes.is_empty();
    };
    let up = |x: usize| {
        let (start, end) = (*first_up.get(x)?, *first_up.get(x + 1)?);
        up_head.get(usize::try_from(start).ok()?..usize::try_from(end).ok()?)
    };
    nodes.into_iter().all(|x| {
        let Some(heads) = up(x) else {
            return false;
        };
        let Some((&parent, rest)) = heads.split_first() else {
            return true;
        };
        if parent as usize <= x || heads[heads.len() - 1] as usize >= n {
            return false;
        }
        if heads.windows(2).any(|pair| pair[0] >= pair[1]) {
            return false;
        }
        let Some(inherited) = up(parent as usize) else {
            return false;
        };
        rest.iter()
            .all(|head| inherited.binary_search(head).is_ok())
    })
}

/// Whether every edge of `g` but a loop has an arc between its ends in the
/// topology `first_up`, `up_head` (node ids as ranks, checked by
/// [`check_stored_arcs`]): the customization starts each arc from the
/// edges it stands for.
pub fn arcs_cover_edges(g: &CchGraph<'_>, first_up: &[u64], up_head: &[u32]) -> bool {
    let n = g.node_count();
    if first_up.len() != n + 1 {
        return false;
    }
    (0..n.div_ceil(CHECK_NODES)).into_par_iter().all(|chunk| {
        let start = chunk * CHECK_NODES;
        (start..(start + CHECK_NODES).min(n)).all(|u| {
            let mut edges = g.first_out[u] as usize..g.first_out[u + 1] as usize;
            edges.all(|edge| {
                let v = g.edge_target.get(edge) as usize;
                if v == u {
                    return true;
                }
                let (lo, hi) = (u.min(v), u.max(v) as u32);
                up_head[first_up[lo] as usize..first_up[lo + 1] as usize]
                    .binary_search(&hi)
                    .is_ok()
            })
        })
    })
}

/// The arrays only customization reads.
pub struct CustomizationArrays {
    /// By rank: downward arcs as (lower node, its arc to this one).
    #[doc(hidden)]
    pub first_down: Vec<u32>,
    #[doc(hidden)]
    pub down_tail: Vec<u32>,
    #[doc(hidden)]
    pub down_arc: Vec<u32>,
    /// Ranks in elimination-tree level order (leaves first), and where each
    /// level starts.
    #[doc(hidden)]
    pub level_order: Vec<u32>,
    #[doc(hidden)]
    pub level_start: Vec<u32>,
    /// Per package edge: its arc, with [`UP_BIT`] when it runs lower → higher
    /// rank; [`NO_NODE`] for a loop.
    #[doc(hidden)]
    pub edge_arc: Vec<u32>,
    /// The edges by blocks of [`SOURCE_BLOCK`] source nodes: where each
    /// block starts, then the edge count. All the edges of one arc and
    /// direction leave the same node (the lower one up, the higher one
    /// down), so they fall in one block.
    #[doc(hidden)]
    pub edge_blocks: Vec<u32>,
}

impl CustomizationArrays {
    /// Elimination-tree levels, counted from the leaves: as many as the
    /// longest path down the tree has nodes.
    pub fn level_count(&self) -> usize {
        self.level_start.len() - 1
    }
}

/// Customizes `cost` (one cost per edge of the graph `arrays` were built
/// for, infinite = unusable) on `arcs`: per arc, the weight lower → higher
/// rank and higher → lower.
pub fn customize(
    arcs: &CchArcs,
    arrays: &CustomizationArrays,
    cost: &[f32],
) -> (Vec<f32>, Vec<f32>) {
    Customizer::new(arcs, arrays).customize(cost)
}

/// [`customize`] the way it was first written: input weights and nodes in
/// sequence. Kept to check that `customize` gives the same bits.
#[doc(hidden)]
pub fn customize_sequential(
    arcs: &CchArcs,
    arrays: &CustomizationArrays,
    cost: &[f32],
) -> (Vec<f32>, Vec<f32>) {
    Customizer::new(arcs, arrays).customize_sequential(cost)
}

/// Whether the builds use the tests' tiny batch sizes (see
/// [`use_small_batches`]).
static SMALL_BATCHES: AtomicBool = AtomicBool::new(false);

/// Makes every later build and customization in this process cut its work
/// into tiny batches, so that the small packages of tests run the parallel
/// paths too (tasks, splits, narrow levels). The arrays and weights are the
/// same either way. Tests only.
#[doc(hidden)]
pub fn use_small_batches() {
    SMALL_BATCHES.store(true, Relaxed);
}

#[inline]
pub(crate) fn small_batches() -> bool {
    SMALL_BATCHES.load(Relaxed)
}

/// A customization's view of a topology and its customization arrays.
struct Customizer<'a> {
    t: &'a CchArcs,
    c: &'a CustomizationArrays,
    /// By rank: its elimination-tree ancestors. A node's upward neighbours
    /// are ancestors of it, so no two of them have as many.
    depth: Vec<u32>,
}

/// By a node's depth, its place among the upward neighbours of the node
/// being relaxed: one slot per level of the elimination tree, and only the
/// slots of those neighbours hold anything of use.
type Slots = Vec<u32>;

impl<'a> Customizer<'a> {
    fn new(t: &'a CchArcs, c: &'a CustomizationArrays) -> Self {
        let mut depth = vec![0u32; t.node_count()];
        for x in (0..depth.len()).rev() {
            let parent = t.parent(x);
            if parent != NO_NODE {
                depth[x] = depth[parent as usize] + 1;
            }
        }
        Self { t, c, depth }
    }

    fn slots(&self) -> Slots {
        vec![0; self.c.level_count()]
    }

    /// Input weights: per arc the least cost of its edges each way.
    ///
    /// In parallel by blocks of source nodes ([`CustomizationArrays::edge_blocks`]): the
    /// edges of one arc and direction are all in one block, so each weight is
    /// written by one task, from its edges in edge order, as a single pass
    /// would.
    fn input_weights(&self, cost: &[f32]) -> (Vec<f32>, Vec<f32>) {
        let arcs = self.t.arc_count();
        let mut up = vec![f32::INFINITY; arcs];
        let mut down = vec![f32::INFINITY; arcs];
        let up_ptr = SyncPtr(up.as_mut_ptr());
        let down_ptr = SyncPtr(down.as_mut_ptr());
        self.c.edge_blocks.par_windows(2).for_each(|block| {
            let edges = block[0] as usize..block[1] as usize;
            for (code, c) in self.c.edge_arc[edges.clone()].iter().zip(&cost[edges]) {
                if *code == NO_NODE || !c.is_finite() {
                    continue;
                }
                let a = (*code & !UP_BIT) as usize;
                let weights = if *code & UP_BIT != 0 {
                    up_ptr
                } else {
                    down_ptr
                };
                // SAFETY: only this block has edges of arc `a` this way.
                unsafe {
                    let weight = weights.0.add(a);
                    *weight = (*weight).min(*c);
                }
            }
        });
        (up, down)
    }

    /// Customizes `cost` (a column: one cost per package edge, infinite =
    /// unusable).
    ///
    /// Wide elimination-tree levels go bottom up, each relaxing its nodes in
    /// parallel. Above the last wide level (the top separators: few nodes,
    /// each with long arc lists), a node starts as soon as its children are
    /// done rather than with its level, and a node with much work splits its
    /// downward arcs among tasks ([`Self::relax_node_split`]). Every weight
    /// is the least of its input and its triangles' sums rounded down,
    /// whatever the order, so the metric is the same bits on any number of
    /// threads.
    fn customize(&self, cost: &[f32]) -> (Vec<f32>, Vec<f32>) {
        let (mut up, mut down) = self.input_weights(cost);
        let up_ptr = SyncPtr(up.as_mut_ptr());
        let down_ptr = SyncPtr(down.as_mut_ptr());
        if rayon::current_num_threads() < PARALLEL_THREADS && !small_batches() {
            // In rank order, a node's descendants (what it reads) are the
            // nodes just relaxed: less memory traffic than level by level.
            let mut slots = self.slots();
            for y in 0..self.t.node_count() {
                // SAFETY: one node at a time, after all lower ones.
                unsafe { self.relax_node(y, up_ptr, down_ptr, &mut slots) };
            }
            return (up, down);
        }
        let levels = self.c.level_start.len() - 1;
        // The levels from `top` up are all narrow.
        let top = (0..levels)
            .rev()
            .find(|level| {
                self.c.level_start[level + 1] - self.c.level_start[*level]
                    > narrow_level_nodes() as u32
            })
            .map_or(0, |level| level + 1);
        for level in 0..top {
            let ranks = &self.c.level_order
                [self.c.level_start[level] as usize..self.c.level_start[level + 1] as usize];
            // SAFETY: a node writes only its own arcs, and reads arcs of
            // lower levels (finished) or its own; nodes of one level are
            // distinct.
            ranks.par_iter().for_each_init(
                || self.slots(),
                |slots, y| unsafe { self.relax_node(*y as usize, up_ptr, down_ptr, slots) },
            );
        }
        let narrow = &self.c.level_order[self.c.level_start[top] as usize..];
        if !narrow.is_empty() {
            // SAFETY: as `relax_top` requires: the levels below are done.
            unsafe { self.relax_top(narrow, up_ptr, down_ptr) };
        }
        (up, down)
    }

    /// Relaxes the nodes `ranks`, the top levels of the elimination tree
    /// (every ancestor of one of them is one of them), each once its
    /// children among them are done.
    ///
    /// # Safety
    /// Every other node must be relaxed, and nothing else may write the
    /// arcs of `ranks` meanwhile.
    unsafe fn relax_top(&self, ranks: &[u32], up_ptr: SyncPtr, down_ptr: SyncPtr) {
        use std::sync::atomic::AtomicU32;
        let index = ranks
            .iter()
            .enumerate()
            .map(|(index, y)| (*y, index))
            .collect::<FxHashMap<_, _>>();
        let parent_index = ranks
            .iter()
            .map(|y| index.get(&self.t.parent(*y as usize)).copied())
            .collect::<Vec<_>>();
        let mut children = vec![0u32; ranks.len()];
        for parent in parent_index.iter().flatten() {
            children[*parent] += 1;
        }
        let ready = (0..ranks.len())
            .filter(|at| children[*at] == 0)
            .collect::<Vec<_>>();
        let pending = children.into_iter().map(AtomicU32::new).collect::<Vec<_>>();
        let top = Top {
            customizer: self,
            ranks,
            parent_index,
            pending,
            up_ptr,
            down_ptr,
        };
        let top = &top;
        rayon::scope(|scope| {
            for at in ready {
                scope.spawn(move |scope| top.run(scope, at));
            }
        });
    }

    /// The triangles node `y` relaxes, plus its downward arcs: about its
    /// share of a customization's work.
    fn triangle_work(&self, y: usize) -> usize {
        (self.c.first_down[y] as usize..self.c.first_down[y + 1] as usize)
            .map(|k| {
                let x = self.c.down_tail[k] as usize;
                self.t.first_up[x + 1] as usize - self.c.down_arc[k] as usize
            })
            .sum()
    }

    /// Relaxes every lower triangle of node `y`'s arcs (pull).
    ///
    /// # Safety
    /// Only `y` may write `y`'s arcs while this runs, and the arcs of `y`'s
    /// downward neighbours must be final.
    unsafe fn relax_node(&self, y: usize, up_ptr: SyncPtr, down_ptr: SyncPtr, slots: &mut Slots) {
        let ys = self.t.first_up[y] as usize;
        let degree = self.t.first_up[y + 1] as usize - ys;
        let downs = self.c.first_down[y] as usize..self.c.first_down[y + 1] as usize;
        // SAFETY: y's own arcs, which only this call writes.
        unsafe {
            self.relax_triangles(
                y,
                downs,
                up_ptr,
                down_ptr,
                std::slice::from_raw_parts_mut(up_ptr.0.add(ys), degree),
                std::slice::from_raw_parts_mut(down_ptr.0.add(ys), degree),
                slots,
            );
        }
    }

    /// [`Self::relax_node`] with `y`'s downward arcs split into chunks of
    /// about [`split_chunk_work`], relaxed in parallel, each into weights of
    /// its own, which then lower `y`'s by their least: the same bits, since
    /// each weight is the least of the same values.
    ///
    /// # Safety
    /// As [`Self::relax_node`].
    unsafe fn relax_node_split(&self, y: usize, up_ptr: SyncPtr, down_ptr: SyncPtr) {
        let (ys, ye) = (self.t.first_up[y] as usize, self.t.first_up[y + 1] as usize);
        let degree = ye - ys;
        if degree == 0 {
            return;
        }
        // Chunks of downward arcs with about `SPLIT_CHUNK_WORK` each.
        let mut chunks = Vec::new();
        let downs = self.c.first_down[y] as usize..self.c.first_down[y + 1] as usize;
        let (mut start, mut work) = (downs.start, 0);
        for k in downs {
            let x = self.c.down_tail[k] as usize;
            work += self.t.first_up[x + 1] as usize - self.c.down_arc[k] as usize;
            if work >= split_chunk_work() {
                chunks.push(start..k + 1);
                (start, work) = (k + 1, 0);
            }
        }
        if start < self.c.first_down[y + 1] as usize {
            chunks.push(start..self.c.first_down[y + 1] as usize);
        }
        let infinite = || (vec![f32::INFINITY; degree], vec![f32::INFINITY; degree]);
        let (least_up, least_down) = chunks
            .into_par_iter()
            .map(|downs| {
                let (mut up, mut down) = infinite();
                // SAFETY: reads arcs of x (final) and writes the chunk's own
                // weights.
                unsafe {
                    self.relax_triangles(
                        y,
                        downs,
                        up_ptr,
                        down_ptr,
                        &mut up,
                        &mut down,
                        &mut self.slots(),
                    );
                }
                (up, down)
            })
            .reduce(infinite, |(mut up, mut down), (other_up, other_down)| {
                for (weight, other) in up.iter_mut().zip(other_up) {
                    *weight = weight.min(other);
                }
                for (weight, other) in down.iter_mut().zip(other_down) {
                    *weight = weight.min(other);
                }
                (up, down)
            });
        // SAFETY: y's own arcs, which only this call writes.
        unsafe {
            for (j, (least_up, least_down)) in least_up.into_iter().zip(least_down).enumerate() {
                let (up, down) = (up_ptr.0.add(ys + j), down_ptr.0.add(ys + j));
                *up = (*up).min(least_up);
                *down = (*down).min(least_down);
            }
        }
    }

    /// Lowers `out_up[j]` and `out_down[j]`, the weights of `y`'s `j`-th
    /// upward arc (to `z`) each way, by the triangles `y`-`x`-`z` of `y`'s
    /// downward arcs `downs` (indices into `down_tail`).
    ///
    /// # Safety
    /// The arcs of every `x` must be final, and nothing may write them
    /// meanwhile.
    unsafe fn relax_triangles(
        &self,
        y: usize,
        downs: std::ops::Range<usize>,
        up_ptr: SyncPtr,
        down_ptr: SyncPtr,
        out_up: &mut [f32],
        out_down: &mut [f32],
        slots: &mut Slots,
    ) {
        if out_up.is_empty() || downs.is_empty() {
            return;
        }
        let depth = self.depth.as_slice();
        for (j, z) in self.t.up_head[self.t.up(y)].iter().enumerate() {
            slots[depth[*z as usize] as usize] = j as u32;
        }
        for k in downs {
            let x = self.c.down_tail[k] as usize;
            let a_xy = self.c.down_arc[k] as usize;
            let rest = a_xy + 1..self.t.first_up[x + 1] as usize;
            // SAFETY: arcs of x are final (lower level).
            let (w_xy, w_yx, ups, downs) = unsafe {
                (
                    *up_ptr.0.add(a_xy),
                    *down_ptr.0.add(a_xy),
                    std::slice::from_raw_parts(up_ptr.0.add(rest.start), rest.len()),
                    std::slice::from_raw_parts(down_ptr.0.add(rest.start), rest.len()),
                )
            };
            if !w_xy.is_finite() && !w_yx.is_finite() {
                continue;
            }
            let (w_xy, w_yx) = (f64::from(w_xy), f64::from(w_yx));
            // Every z is an upward neighbour of y too.
            for ((z, w_xz), w_zx) in self.t.up_head[rest].iter().zip(ups).zip(downs) {
                let j = slots[depth[*z as usize] as usize] as usize;
                // y -> x -> z
                lower(&mut out_up[j], w_yx + f64::from(*w_xz));
                // z -> x -> y
                lower(&mut out_down[j], f64::from(*w_zx) + w_xy);
            }
        }
    }

    /// [`Self::customize`] the way it was first written: input weights and
    /// nodes in sequence. Kept to check that `customize` gives the same bits.
    fn customize_sequential(&self, cost: &[f32]) -> (Vec<f32>, Vec<f32>) {
        let arcs = self.t.arc_count();
        let mut up = vec![f32::INFINITY; arcs];
        let mut down = vec![f32::INFINITY; arcs];
        for (edge, code) in self.c.edge_arc.iter().enumerate() {
            let c = cost[edge];
            if *code == NO_NODE || !c.is_finite() {
                continue;
            }
            let a = (*code & !UP_BIT) as usize;
            if *code & UP_BIT != 0 {
                up[a] = up[a].min(c);
            } else {
                down[a] = down[a].min(c);
            }
        }
        let up_head = &self.t.up_head;
        for y in self.c.level_order.iter().map(|y| *y as usize) {
            let arcs = self.t.up(y);
            for k in self.c.first_down[y] as usize..self.c.first_down[y + 1] as usize {
                let (x, a_xy) = (self.c.down_tail[k] as usize, self.c.down_arc[k] as usize);
                // Both lists of upward neighbours ascend: one merge.
                let mut a_yz = arcs.start;
                for a_xz in a_xy + 1..self.t.up(x).end {
                    while up_head[a_yz] < up_head[a_xz] {
                        a_yz += 1;
                    }
                    debug_assert_eq!(up_head[a_yz], up_head[a_xz]);
                    let via_up = f64::from(down[a_xy]) + f64::from(up[a_xz]);
                    if via_up < f64::from(up[a_yz]) {
                        up[a_yz] = round_down(via_up);
                    }
                    let via_down = f64::from(down[a_xz]) + f64::from(up[a_xy]);
                    if via_down < f64::from(down[a_yz]) {
                        down[a_yz] = round_down(via_down);
                    }
                }
            }
        }
        (up, down)
    }
}

// -------------------------------------------------------------------------
// Topology build, in parallel
// -------------------------------------------------------------------------

/// Ranks per chunk of the topology build's parallel passes (tests: few, so
/// that the small test packages have several chunks).
fn rank_chunk() -> usize {
    if small_batches() { 8 } else { 16_384 }
}
/// Subtrees of the elimination tree of at most this many nodes are
/// eliminated by one task each (tests: tiny, so that the small test packages
/// have tasks and nodes above them too).
fn task_nodes() -> u32 {
    if small_batches() { 4 } else { 4096 }
}
/// [`Lists::owner`] of a rank above the tasks' subtrees (and of one not
/// placed yet).
const TOP: u32 = NO_NODE;

/// `values` without their atomics.
fn plain(values: Vec<AtomicU32>) -> Vec<u32> {
    values.into_iter().map(AtomicU32::into_inner).collect()
}

/// `len` zeros to fill from many threads.
fn atomic_zeros(len: usize) -> Vec<AtomicU32> {
    (0..len)
        .into_par_iter()
        .with_min_len(rank_chunk())
        .map(|_| AtomicU32::new(0))
        .collect()
}

/// Exclusive prefix sums of `counts` (one per rank) as `first`, `n + 1`
/// long; `None` when the total reaches `limit`.
fn prefix_sums(counts: &[u32], limit: u64) -> Option<Vec<u32>> {
    let mut first = Vec::with_capacity(counts.len() + 1);
    let mut total = 0u64;
    first.push(0);
    for count in counts {
        total += u64::from(*count);
        if total >= limit {
            return None;
        }
        first.push(total as u32);
    }
    Some(first)
}

/// `data`, a CSR array with ranges `first[x]..first[x + 1]` by rank, cut
/// into the ranges of chunks of [`rank_chunk`] ranks: (the chunk's first
/// rank, its part of `data`).
fn rank_chunks<'a, T>(mut data: &'a mut [T], first: &[u32]) -> Vec<(usize, &'a mut [T])> {
    let n = first.len() - 1;
    let mut chunks = Vec::with_capacity(n.div_ceil(rank_chunk()));
    for start in (0..n).step_by(rank_chunk()) {
        let end = (start + rank_chunk()).min(n);
        let (chunk, rest) = data.split_at_mut((first[end] - first[start]) as usize);
        chunks.push((start, chunk));
        data = rest;
    }
    chunks
}

/// Threads from which the topology build runs in parallel (on Małopolskie
/// the parallel build is slower on two threads and faster on three).
const PARALLEL_THREADS: usize = 3;

/// The upward lists (`first_up`, `up_head`) and the elimination tree, on one
/// thread: the node graph's upward neighbours by rank (lower → higher),
/// grouped by a counting sort on the lower rank, then the elimination in
/// rank order. A node's upward neighbours are its own and its children's
/// but the child itself (each child's list starts with this node, its
/// parent). Children have lower ranks, so their lists are final, and so is
/// this node's once built: it goes to the arc array as it is. Repeats (an
/// edge and its twin) are dropped by the elimination. `None` when the arcs
/// outgrow the 31-bit arc ids.
fn eliminate_in_rank_order(
    g: &CchGraph<'_>,
    rank: &[u32],
) -> Option<(Vec<u32>, Vec<u32>, Vec<u32>)> {
    let n = g.node_count();
    let ends = |u: usize, e: u32| {
        let v = g.edge_target.get(e as usize) as usize;
        (v != u).then(|| {
            let (ru, rv) = (rank[u], rank[v]);
            if ru < rv { (ru, rv) } else { (rv, ru) }
        })
    };
    let mut first_orig = vec![0u32; n + 1];
    for u in 0..n {
        for e in g.first_out[u]..g.first_out[u + 1] {
            if let Some((lo, _)) = ends(u, e) {
                first_orig[lo as usize + 1] += 1;
            }
        }
    }
    for x in 0..n {
        first_orig[x + 1] += first_orig[x];
    }
    let mut fill = first_orig.clone();
    let mut orig_head = vec![0u32; first_orig[n] as usize];
    for u in 0..n {
        for e in g.first_out[u]..g.first_out[u + 1] {
            if let Some((lo, hi)) = ends(u, e) {
                orig_head[fill[lo as usize] as usize] = hi;
                fill[lo as usize] += 1;
            }
        }
    }
    drop(fill);
    let mut first_up = Vec::with_capacity(n + 1);
    first_up.push(0u32);
    let mut up_head: Vec<u32> = Vec::with_capacity(orig_head.len());
    let mut parent = vec![NO_NODE; n];
    let mut first_child = vec![NO_NODE; n];
    let mut next_sibling = vec![NO_NODE; n];
    let mut list: Vec<u32> = Vec::new();
    for x in 0..n {
        list.clear();
        list.extend_from_slice(&orig_head[first_orig[x] as usize..first_orig[x + 1] as usize]);
        let mut child = first_child[x];
        while child != NO_NODE {
            let c = child as usize;
            list.extend_from_slice(&up_head[first_up[c] as usize + 1..first_up[c + 1] as usize]);
            child = next_sibling[c];
        }
        list.sort_unstable();
        list.dedup();
        if let Some(&p) = list.first() {
            parent[x] = p;
            next_sibling[x] = first_child[p as usize];
            first_child[p as usize] = x as u32;
        }
        up_head.extend_from_slice(&list);
        if up_head.len() as u64 >= u64::from(UP_BIT) {
            return None;
        }
        first_up.push(up_head.len() as u32);
    }
    drop((orig_head, first_orig, first_child, next_sibling, list));
    up_head.shrink_to_fit();
    Some((first_up, up_head, parent))
}

/// The stored order (node → rank) and its inverse; `None` unless it is a
/// permutation.
fn rank_and_node(cch_rank: &[u32]) -> Option<(Vec<u32>, Vec<u32>)> {
    let n = cch_rank.len();
    if n >= NO_NODE as usize {
        return None;
    }
    let node: Vec<AtomicU32> = (0..n)
        .into_par_iter()
        .with_min_len(rank_chunk())
        .map(|_| AtomicU32::new(NO_NODE))
        .collect();
    // n ranks below n, each claimed once: a permutation.
    let claimed = cch_rank
        .par_iter()
        .with_min_len(rank_chunk())
        .enumerate()
        .all(|(v, r)| {
            node.get(*r as usize).is_some_and(|slot| {
                slot.compare_exchange(NO_NODE, v as u32, Relaxed, Relaxed)
                    .is_ok()
            })
        });
    claimed.then(|| (cch_rank.to_vec(), plain(node)))
}

/// The node graph by rank: per rank, the ranks of its neighbours along every
/// edge but loops, out-edges and in-edges alike (an edge and its twin give
/// the same neighbour twice): those below it, then those above.
struct RankAdjacency {
    first: Vec<u32>,
    /// Where each rank's neighbours above it start.
    mid: Vec<u32>,
    heads: Vec<u32>,
}

impl RankAdjacency {
    fn build(g: &CchGraph<'_>, rank: &[u32], node: &[u32]) -> Option<Self> {
        let n = g.node_count();
        // A node's in-edges are the twins of its out-edges, whose sources
        // are those out-edges' targets, and its lone in-edges.
        let lone_in = |u: usize| {
            let present = g
                .lone_in_present
                .get(u / 64)
                .is_some_and(|bits| bits & (1 << (u % 64)) != 0);
            let target = |edge: &u32| g.edge_target.get(*edge as usize) as usize;
            let (start, end) = if present {
                (
                    g.lone_in_edge.partition_point(|edge| target(edge) < u),
                    g.lone_in_edge.partition_point(|edge| target(edge) <= u),
                )
            } else {
                (0, 0)
            };
            g.lone_in_edge[start..end].iter().copied()
        };
        let neighbours = |x: usize| {
            let u = node[x] as usize;
            let out = (g.first_out[u]..g.first_out[u + 1]).map(|e| g.edge_target.get(e as usize));
            let into = lone_in(u).map(|edge| g.edge_source(edge as usize));
            out.chain(into)
                .filter(move |v| *v as usize != u)
                .map(|v| rank[v as usize])
        };
        // Per rank: its neighbours, and those below it.
        let (counts, lower): (Vec<u32>, Vec<u32>) = (0..n)
            .into_par_iter()
            .with_min_len(rank_chunk())
            .map(|x| {
                neighbours(x).fold((0, 0), |(all, below), r| {
                    (all + 1, below + u32::from((r as usize) < x))
                })
            })
            .unzip();
        let first = prefix_sums(&counts, u64::from(u32::MAX))?;
        drop(counts);
        let mid = (0..n)
            .into_par_iter()
            .with_min_len(rank_chunk())
            .map(|x| first[x] + lower[x])
            .collect();
        drop(lower);
        let mut heads = vec![0u32; first[n] as usize];
        rank_chunks(&mut heads, &first)
            .into_par_iter()
            .for_each(|(start, chunk)| {
                let mut at = 0;
                for x in start..(start + rank_chunk()).min(n) {
                    let slot = &mut chunk[at..at + (first[x + 1] - first[x]) as usize];
                    let (mut below, mut above) = (0, slot.len());
                    for r in neighbours(x) {
                        if (r as usize) < x {
                            slot[below] = r;
                            below += 1;
                        } else {
                            above -= 1;
                            slot[above] = r;
                        }
                    }
                    at += slot.len();
                }
            });
        Some(Self { first, mid, heads })
    }

    /// Rank `x`'s neighbours below it.
    fn lower(&self, x: usize) -> &[u32] {
        &self.heads[self.first[x] as usize..self.mid[x] as usize]
    }

    /// Rank `x`'s neighbours above it.
    fn upper(&self, x: usize) -> &[u32] {
        &self.heads[self.mid[x] as usize..self.first[x + 1] as usize]
    }
}

/// Every rank's upward list (see [`eliminate`]), in the buffers of the
/// task, or the top, that built it.
struct Lists {
    /// By rank: the task that built its list, or [`TOP`].
    owner: Vec<u32>,
    tasks: Vec<Vec<u32>>,
    top: Vec<u32>,
    start: Vec<u32>,
    len: Vec<u32>,
}

/// The elimination tree's child links while it is built: children by
/// sibling lists, each node's list complete once the tree reaches past it.
struct ChildLinks {
    first_child: Vec<AtomicU32>,
    next_sibling: Vec<AtomicU32>,
    /// Each rank's parent (`NO_NODE` for a root), set as the parent's list
    /// is built.
    parent: Vec<AtomicU32>,
}

impl ChildLinks {
    fn children(&self, x: usize) -> impl Iterator<Item = usize> + '_ {
        let mut child = self.first_child[x].load(Relaxed);
        std::iter::from_fn(move || {
            (child != NO_NODE).then(|| {
                let c = child as usize;
                child = self.next_sibling[c].load(Relaxed);
                c
            })
        })
    }
}

/// Where each rank's list is while the tasks run.
struct Placement {
    start: Vec<AtomicU32>,
    len: Vec<AtomicU32>,
    owner: Vec<AtomicU32>,
}

impl Placement {
    fn range(&self, x: usize) -> std::ops::Range<usize> {
        let start = self.start[x].load(Relaxed) as usize;
        start..start + self.len[x].load(Relaxed) as usize
    }

    fn set(&self, x: usize, start: usize, len: usize, owner: u32) {
        self.start[x].store(start as u32, Relaxed);
        self.len[x].store(len as u32, Relaxed);
        self.owner[x].store(owner, Relaxed);
    }
}

/// Builds rank `x`'s upward list into `list`: its upward neighbours and its
/// children's lists but the child itself (each child's list starts with
/// its parent, this rank), as a sorted set. `list_of` finds a child's.
fn eliminate_one<'b>(
    adjacency: &RankAdjacency,
    links: &ChildLinks,
    x: usize,
    list: &mut Vec<u32>,
    list_of: impl Fn(usize) -> &'b [u32],
) {
    list.clear();
    list.extend_from_slice(adjacency.upper(x));
    for child in links.children(x) {
        links.parent[child].store(x as u32, Relaxed);
        let child_list = list_of(child);
        debug_assert_eq!(child_list.first(), Some(&(x as u32)));
        list.extend_from_slice(&child_list[1..]);
    }
    list.sort_unstable();
    list.dedup();
}

/// The lists of the subtrees of `roots` (complete), each in post-order:
/// every child before its parent. `None` when they outgrow the 31-bit arc
/// ids.
fn eliminate_subtrees(
    adjacency: &RankAdjacency,
    links: &ChildLinks,
    placement: &Placement,
    roots: &[u32],
    task: u32,
) -> Option<Vec<u32>> {
    let mut heads = Vec::new();
    let mut list = Vec::new();
    let mut stack = Vec::new();
    for root in roots {
        let root = *root as usize;
        stack.push((root, links.first_child[root].load(Relaxed)));
        while let Some((x, next)) = stack.last_mut() {
            let x = *x;
            if *next != NO_NODE {
                let child = *next as usize;
                *next = links.next_sibling[child].load(Relaxed);
                stack.push((child, links.first_child[child].load(Relaxed)));
                continue;
            }
            stack.pop();
            eliminate_one(adjacency, links, x, &mut list, |c| {
                &heads[placement.range(c)]
            });
            placement.set(x, heads.len(), list.len(), task);
            heads.extend_from_slice(&list);
            if heads.len() as u64 >= u64::from(UP_BIT) {
                return None;
            }
        }
    }
    Some(heads)
}

/// Marks a subtree size in [`eliminate`] whose subtree holds a task's.
const HOLDS_TASK: u32 = 1 << 31;

/// Small trees waiting for a task, and their nodes.
#[derive(Default)]
struct Batch {
    roots: Vec<u32>,
    nodes: u32,
}

impl Batch {
    /// Adds the tree of `root`, with `size` nodes; the batch to spawn once
    /// it holds [`task_nodes`].
    fn add(&mut self, root: usize, size: u32) -> Option<Vec<u32>> {
        self.roots.push(root as u32);
        self.nodes += size;
        (self.nodes >= task_nodes()).then(|| {
            self.nodes = 0;
            std::mem::take(&mut self.roots)
        })
    }
}

/// Every rank's upward list. The elimination tree comes first, by Liu's
/// algorithm: each lower neighbour's tree so far, found through ancestors
/// with path compression, hangs from the rank that reaches it first. A tree
/// is complete once hung (its nodes all rank below its root), so tasks
/// eliminate trees while the rest of the tree is still being built: each
/// tree of at least [`task_nodes`] nodes with no task's inside, and the
/// smaller trees hanging from a rank whose subtree holds a task's, in
/// batches of about as many nodes. The ranks whose subtrees hold a task's
/// follow in rank order. `None` when the arcs outgrow the 31-bit arc ids.
fn eliminate(adjacency: &RankAdjacency) -> Option<Lists> {
    let n = adjacency.first.len() - 1;
    let no_nodes = || -> Vec<AtomicU32> {
        (0..n)
            .into_par_iter()
            .with_min_len(rank_chunk())
            .map(|_| AtomicU32::new(NO_NODE))
            .collect()
    };
    let links = ChildLinks {
        first_child: no_nodes(),
        next_sibling: no_nodes(),
        parent: no_nodes(),
    };
    let placement = Placement {
        start: atomic_zeros(n),
        len: atomic_zeros(n),
        owner: no_nodes(),
    };
    let results: Mutex<Vec<(u32, Option<Vec<u32>>)>> = Mutex::new(Vec::new());
    let run = |roots: &[u32], task: u32| {
        let heads = eliminate_subtrees(adjacency, &links, &placement, roots, task);
        results
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((task, heads));
    };
    let mut holds_task = Vec::new();
    let mut tasks = 0u32;
    let mut batch = Batch::default();
    rayon::scope(|scope| {
        let (links, run) = (&links, &run);
        let mut spawn = |roots: Vec<u32>| {
            let task = tasks;
            tasks += 1;
            scope.spawn(move |_| run(&roots, task));
        };
        // Per rank, side by side (one cache line): its ancestor so far, and
        // its subtree's size with [`HOLDS_TASK`] when the subtree holds a
        // task's.
        let mut nodes = vec![[NO_NODE, 1u32]; n];
        for x in 0..n {
            for low in adjacency.lower(x) {
                let mut r = *low as usize;
                loop {
                    let next = nodes[r][0];
                    if next == x as u32 {
                        break;
                    }
                    nodes[r][0] = x as u32;
                    if next != NO_NODE {
                        r = next as usize;
                        continue;
                    }
                    // r's tree hangs from x.
                    let [_, r_size] = nodes[r];
                    nodes[x][1] += r_size & !HOLDS_TASK;
                    let sibling = links.first_child[x].load(Relaxed);
                    links.next_sibling[r].store(sibling, Relaxed);
                    links.first_child[x].store(r as u32, Relaxed);
                    let r_holds = r_size & HOLDS_TASK != 0;
                    let large = r_size >= task_nodes();
                    if nodes[x][1] & HOLDS_TASK != 0 {
                        if r_holds {
                        } else if large {
                            spawn(vec![r as u32]);
                        } else if let Some(roots) = batch.add(r, r_size) {
                            spawn(roots);
                        }
                    } else if r_holds || large {
                        // x's subtree now holds a task's: its other
                        // children so far wait no longer.
                        nodes[x][1] |= HOLDS_TASK;
                        for child in links.children(x).skip(1) {
                            if let Some(roots) = batch.add(child, nodes[child][1]) {
                                spawn(roots);
                            }
                        }
                        if !r_holds {
                            spawn(vec![r as u32]);
                        }
                    }
                    break;
                }
            }
        }
        // Whole trees (never hung), and which ranks hold a task.
        for (root, [ancestor, size]) in nodes.iter().enumerate() {
            if *ancestor == NO_NODE
                && size & HOLDS_TASK == 0
                && let Some(roots) = batch.add(root, *size)
            {
                spawn(roots);
            }
        }
        if !batch.roots.is_empty() {
            spawn(std::mem::take(&mut batch.roots));
        }
        holds_task = nodes
            .par_iter()
            .with_min_len(rank_chunk())
            .map(|[_, size]| size & HOLDS_TASK != 0)
            .collect();
    });
    let mut buffers = std::mem::take(&mut *results.lock().unwrap_or_else(PoisonError::into_inner));
    buffers.sort_unstable_by_key(|(task, _)| *task);
    let tasks = buffers
        .into_iter()
        .map(|(_, heads)| heads)
        .collect::<Option<Vec<_>>>()?;
    // The ranks whose subtrees hold a task's, in rank order.
    let mut top = Vec::new();
    let mut list = Vec::new();
    for x in (0..n).filter(|x| holds_task[*x]) {
        eliminate_one(adjacency, &links, x, &mut list, |c| {
            match placement.owner[c].load(Relaxed) {
                TOP => &top[placement.range(c)],
                task => &tasks[task as usize][placement.range(c)],
            }
        });
        placement.set(x, top.len(), list.len(), TOP);
        top.extend_from_slice(&list);
        if top.len() as u64 >= u64::from(UP_BIT) {
            return None;
        }
    }
    Some(Lists {
        owner: plain(placement.owner),
        tasks,
        top,
        start: plain(placement.start),
        len: plain(placement.len),
    })
}

impl Lists {
    /// The lists as one array by rank (`first_up`, `up_head`).
    fn assemble(&self) -> Option<(Vec<u32>, Vec<u32>)> {
        let n = self.len.len();
        let first_up = prefix_sums(&self.len, u64::from(UP_BIT))?;
        let mut up_head = vec![0u32; first_up[n] as usize];
        rank_chunks(&mut up_head, &first_up)
            .into_par_iter()
            .for_each(|(start, chunk)| {
                let mut at = 0;
                for x in start..(start + rank_chunk()).min(n) {
                    let buffer = match self.owner[x] {
                        TOP => &self.top,
                        task => &self.tasks[task as usize],
                    };
                    let (s, len) = (self.start[x] as usize, self.len[x] as usize);
                    chunk[at..at + len].copy_from_slice(&buffer[s..s + len]);
                    at += len;
                }
            });
        Some((first_up, up_head))
    }
}

impl CustomizationArrays {
    /// The arrays of `topology`, the topology of `g`.
    /// `None` when the topology lacks the arc of one of `g`'s edges (a
    /// stored topology of another graph, or damaged).
    pub fn build(g: &CchGraph<'_>, topology: &CchArcs) -> Option<Self> {
        let ((first_down, down_tail, down_arc), ((level_order, level_start), edge_arcs)) =
            rayon::join(
                || Self::down_lists(topology),
                || rayon::join(|| Self::levels(topology), || Self::edge_arcs(g, topology)),
            );
        let (edge_arc, edge_blocks) = edge_arcs?;
        Some(Self {
            first_down,
            down_tail,
            down_arc,
            level_order,
            level_start,
            edge_arc,
            edge_blocks,
        })
    }

    /// By rank: downward arcs as (lower node, its arc to this one), in rank
    /// order (`first_down`, `down_tail`, `down_arc`).
    fn down_lists(topology: &CchArcs) -> (Vec<u32>, Vec<u32>, Vec<u32>) {
        let (first_up, up_head) = (&*topology.first_up, &*topology.up_head);
        let n = first_up.len() - 1;
        let arcs = up_head.len();
        // Downward lists: each of a few ranges of upper ends goes over every
        // arc in rank order and keeps its own, so the lists come out in rank
        // order, as one pass would fill them.
        let parts = rayon::current_num_threads().clamp(1, n.max(1));
        let bounds = (0..=parts).map(|p| p * n / parts).collect::<Vec<_>>();
        let mut counts = vec![0u32; n];
        let mut rest = counts.as_mut_slice();
        let mut slices = Vec::with_capacity(parts);
        for p in 0..parts {
            let (slice, tail) = rest.split_at_mut(bounds[p + 1] - bounds[p]);
            slices.push((bounds[p], slice));
            rest = tail;
        }
        slices.into_par_iter().for_each(|(low, counts)| {
            let high = low + counts.len();
            for y in up_head {
                let y = *y as usize;
                if (low..high).contains(&y) {
                    counts[y - low] += 1;
                }
            }
        });
        let first_down =
            prefix_sums(&counts, u64::from(u32::MAX) + 1).expect("as many downward arcs as arcs");
        drop(counts);
        // Most arcs lead to high ranks: the fill splits the arcs evenly.
        let bounds = (0..=parts)
            .map(|p| match p {
                0 => 0,
                p if p == parts => n,
                p => first_down.partition_point(|first| (*first as usize) < p * arcs / parts),
            })
            .collect::<Vec<_>>();
        let (mut down_tail, mut down_arc) = (vec![0u32; arcs], vec![0u32; arcs]);
        let (mut tails, mut arcs_of) = (down_tail.as_mut_slice(), down_arc.as_mut_slice());
        let mut slices = Vec::with_capacity(parts);
        for p in 0..parts {
            let len = (first_down[bounds[p + 1]] - first_down[bounds[p]]) as usize;
            let (tail_slice, tail_rest) = tails.split_at_mut(len);
            let (arc_slice, arc_rest) = arcs_of.split_at_mut(len);
            slices.push((bounds[p], bounds[p + 1], tail_slice, arc_slice));
            (tails, arcs_of) = (tail_rest, arc_rest);
        }
        slices
            .into_par_iter()
            .for_each(|(low, high, tails, arcs_of)| {
                let base = first_down[low];
                let mut fill = first_down[low..high]
                    .iter()
                    .map(|first| first - base)
                    .collect::<Vec<_>>();
                for x in 0..n {
                    let start = first_up[x] as usize;
                    let heads = &up_head[start..first_up[x + 1] as usize];
                    for (a, y) in (start..).zip(heads) {
                        let y = *y as usize;
                        if (low..high).contains(&y) {
                            let at = &mut fill[y - low];
                            tails[*at as usize] = x as u32;
                            arcs_of[*at as usize] = a as u32;
                            *at += 1;
                        }
                    }
                }
            });
        (first_down, down_tail, down_arc)
    }

    /// Ranks in elimination-tree level order, leaves first, and where each
    /// level starts (`level_order`, `level_start`).
    pub(crate) fn levels(topology: &CchArcs) -> (Vec<u32>, Vec<u32>) {
        let n = topology.node_count();
        // Elimination-tree levels, then the ranks by level (in rank order
        // within a level), by chunks of ranks in parallel.
        let mut level = vec![0u32; n];
        for x in 0..n {
            let p = topology.parent(x);
            if p != NO_NODE {
                level[p as usize] = level[p as usize].max(level[x] + 1);
            }
        }
        let level_count = level.iter().copied().max().map_or(0, |l| l as usize + 1);
        let mut at: Vec<Vec<u32>> = level
            .par_chunks(rank_chunk())
            .map(|levels| {
                let mut count = vec![0u32; level_count];
                for l in levels {
                    count[*l as usize] += 1;
                }
                count
            })
            .collect();
        let mut level_start = Vec::with_capacity(level_count + 1);
        let mut total = 0u32;
        for l in 0..level_count {
            level_start.push(total);
            for chunk in &mut at {
                let count = chunk[l];
                chunk[l] = total;
                total += count;
            }
        }
        level_start.push(total);
        let level_order = atomic_zeros(n);
        level
            .par_chunks(rank_chunk())
            .zip(at)
            .enumerate()
            .for_each(|(chunk, (levels, mut at))| {
                for (i, l) in levels.iter().enumerate() {
                    let slot = &mut at[*l as usize];
                    level_order[*slot as usize].store((chunk * rank_chunk() + i) as u32, Relaxed);
                    *slot += 1;
                }
            });
        let level_order = plain(level_order);
        (level_order, level_start)
    }

    /// Per package edge its arc, and the edge blocks (`edge_arc`,
    /// `edge_blocks`).
    fn edge_arcs(g: &CchGraph<'_>, topology: &CchArcs) -> Option<(Vec<u32>, Vec<u32>)> {
        let n = g.node_count();
        if topology.node_count() != n {
            return None;
        }
        let (order, up_head) = (&topology.order, &*topology.up_head);
        let ends = |u: usize, e: u32| {
            let v = g.edge_target.get(e as usize) as usize;
            (v != u).then(|| {
                let (ru, rv) = (order.rank(u as u32), order.rank(v as u32));
                if ru < rv { (ru, rv) } else { (rv, ru) }
            })
        };
        // Package edges → arcs, by blocks of source nodes.
        let mut edge_arc = vec![NO_NODE; g.edge_count()];
        const BLOCK: usize = SOURCE_BLOCK;
        let edge_blocks = source_blocks(g);
        let mut rest = edge_arc.as_mut_slice();
        let mut chunks = Vec::with_capacity(edge_blocks.len());
        for pair in edge_blocks.windows(2) {
            let (chunk, tail) = rest.split_at_mut((pair[1] - pair[0]) as usize);
            chunks.push(chunk);
            rest = tail;
        }
        // A stored topology may lack an edge's arc (a damaged package): then
        // there is no customization.
        let complete = chunks.into_par_iter().enumerate().all(|(block, arcs_of)| {
            let first_edge = g.first_out[block * BLOCK] as usize;
            for u in block * BLOCK..((block + 1) * BLOCK).min(n) {
                for e in g.first_out[u]..g.first_out[u + 1] {
                    let Some((lo, hi)) = ends(u, e) else {
                        continue;
                    };
                    let arcs = topology.up(lo as usize);
                    let Ok(at) = up_head[arcs.clone()].binary_search(&hi) else {
                        return false;
                    };
                    let arc = (arcs.start + at) as u32;
                    arcs_of[e as usize - first_edge] = if lo == order.rank(u as u32) {
                        arc | UP_BIT
                    } else {
                        arc
                    };
                }
            }
            true
        });
        complete.then_some((edge_arc, edge_blocks))
    }

    pub fn heap_bytes(&self) -> usize {
        4 * (self.first_down.len()
            + self.down_tail.len()
            + self.down_arc.len()
            + self.level_order.len()
            + self.level_start.len()
            + self.edge_arc.len()
            + self.edge_blocks.len())
    }
}

/// Source nodes per block of [`CustomizationArrays::edge_blocks`].
pub const SOURCE_BLOCK: usize = 4096;

/// [`CustomizationArrays::edge_blocks`] of `g`.
pub fn source_blocks(g: &CchGraph<'_>) -> Vec<u32> {
    (0..g.node_count().div_ceil(SOURCE_BLOCK))
        .map(|block| g.first_out[block * SOURCE_BLOCK])
        .chain(std::iter::once(g.edge_count() as u32))
        .collect()
}

/// Levels of up to this many nodes are narrow (see
/// [`Customizer::customize`]; tests: few, so that the small test packages
/// have wide levels too).
fn narrow_level_nodes() -> usize {
    if small_batches() { 2 } else { 64 }
}
/// Above the wide levels, a node with more [`Customizer::triangle_work`]
/// than this splits its downward arcs among tasks of about
/// [`split_chunk_work`] each (tests: tiny, so that the small test packages
/// split too). On Malopolskie a unit is about 8 ns on one thread.
fn split_work() -> usize {
    if small_batches() { 4 } else { 40_000 }
}
fn split_chunk_work() -> usize {
    if small_batches() { 2 } else { 10_000 }
}

/// The narrow top of a customization ([`Customizer::relax_top`]).
struct Top<'t> {
    customizer: &'t Customizer<'t>,
    /// The nodes, and by node the index of its parent among them.
    ranks: &'t [u32],
    parent_index: Vec<Option<usize>>,
    /// By node: its children not yet relaxed.
    pending: Vec<std::sync::atomic::AtomicU32>,
    up_ptr: SyncPtr,
    down_ptr: SyncPtr,
}

impl<'t> Top<'t> {
    /// Relaxes node `at` (an index into `ranks`), then its parent once it was
    /// the last child left.
    fn run<'s>(&'s self, scope: &rayon::Scope<'s>, at: usize)
    where
        't: 's,
    {
        let y = self.ranks[at] as usize;
        let customizer = self.customizer;
        // SAFETY: every descendant of y (each of its downward neighbours is
        // one) is done: those among `ranks` released it, and the others were
        // relaxed before the top.
        unsafe {
            if customizer.triangle_work(y) > split_work() {
                customizer.relax_node_split(y, self.up_ptr, self.down_ptr);
            } else {
                customizer.relax_node(y, self.up_ptr, self.down_ptr, &mut customizer.slots());
            }
        }
        if let Some(parent) = self.parent_index[at]
            && self.pending[parent].fetch_sub(1, std::sync::atomic::Ordering::AcqRel) == 1
        {
            scope.spawn(move |scope| self.run(scope, parent));
        }
    }
}

#[derive(Clone, Copy)]
struct SyncPtr(*mut f32);
// SAFETY: used only under the disjoint-write discipline of `customize`.
unsafe impl Send for SyncPtr {}
unsafe impl Sync for SyncPtr {}

/// Lowers `weight` to [`round_down`]`(sum)` if that is less, without a
/// branch (which sums do is hard to predict); `sum` is not negative.
#[inline(always)]
fn lower(weight: &mut f32, sum: f64) {
    let rounded = sum as f32;
    let down = f32::from_bits(rounded.to_bits() - u32::from(f64::from(rounded) > sum));
    *weight = if down < *weight { down } else { *weight };
}

/// The largest f32 at or below `value`.
#[inline]
pub fn round_down(value: f64) -> f32 {
    let rounded = value as f32;
    if f64::from(rounded) > value {
        rounded.next_down()
    } else {
        rounded
    }
}
