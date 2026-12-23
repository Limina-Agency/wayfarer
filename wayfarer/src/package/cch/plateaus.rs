//! Plateaus for alternative routes ([`via_plateaus`]), found without
//! sweeping the whole network for both shortest-path trees.
//!
//! The network is cut into blocks, which are elimination subtrees, and those
//! into cells, smaller subtrees. The few nodes in no block are the top ones. A
//! path enters a block or a cell only through the nodes its root has arcs to,
//! so the distances at those, which are swept first, bound the ones inside:
//!
//! - A part all of them are past the cost bound at has no route in it.
//! - Distances from the source grow by at least the shortest length wanted
//!   along each plateau, so one of its edges crosses a multiple of that
//!   length. Only the parts where the distances can reach across one are
//!   looked through for such edges. The others are swept only when a plateau
//!   followed from one of the edges leads into them.

use std::ops::Range;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, PoisonError};

use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};

use super::{Bits, CchMetric, CchTopology, NO_NODE, ViaCandidate, elimination_search};
use crate::package::Sections;
use crate::query_pool::pooled_search_states;

/// The most nodes in a cell. Tests cut their small networks up too.
const CELL_NODES: u32 = if cfg!(test) { 4 } else { 256 };

/// The most nodes in a block.
const BLOCK_NODES: u32 = if cfg!(test) { 9 } else { 8192 };

/// How much farther than the cost bound a node is swept, relative to it:
/// more than f32 sums along the sweeps differ by.
const BOUND_SLACK: f64 = 1e-4;

/// Distance arrays kept for later queries outside a query pool.
const KEPT_DISTANCES: usize = 4;

/// The nodes tried for one that reaches most of the network.
const HUB_ATTEMPTS: usize = 16;

/// How many times [`tree_tolerance`] an arc's ends may be off its weight and
/// the arc still be looked at as on a tree.
const ARC_TOLERANCES: f32 = 4.0;

const UNREACHED: [f32; 2] = [f32::INFINITY; 2];

/// The distances from the source to a node and from it to the target. The
/// blocks are swept on several threads, each writing its own blocks' and
/// reading those above, which are written before.
struct Pair([AtomicU32; 2]);

impl Pair {
    #[inline]
    fn get(&self) -> [f32; 2] {
        let [from, to] = &self.0;
        [from, to].map(|side| f32::from_bits(side.load(Ordering::Relaxed)))
    }

    #[inline]
    fn set(&self, pair: [f32; 2]) {
        for (side, value) in self.0.iter().zip(pair) {
            side.store(value.to_bits(), Ordering::Relaxed);
        }
    }

    fn unreached(len: usize) -> Vec<Self> {
        let pair = || Self(UNREACHED.map(|side| AtomicU32::new(side.to_bits())));
        std::iter::repeat_with(pair).take(len).collect()
    }
}

/// Via candidates between nodes `source` and `target` on `metric` (customized
/// from per-edge `costs`), using none of the `excluded` edges, whose route
/// costs at most `max_ratio * D` (`D` the shortest distance): the plateaus
/// at least `min_plateau * D` long, longest first. For short detours a
/// plateau cannot catch (both trees may leave a short branch at its ends),
/// [`super::via_singles`] lists single edges.
pub(crate) fn via_plateaus(
    g: &Sections<'_>,
    topology: &CchTopology,
    metric: &CchMetric,
    costs: &[f32],
    source: u32,
    target: u32,
    max_ratio: f64,
    min_plateau: f64,
    excluded: &FxHashSet<u32>,
) -> Vec<ViaCandidate> {
    let cells = topology.cells.get_or_init(|| Cells::new(topology));
    let limits = metric
        .limits
        .get_or_init(|| Limits::new(g, topology, cells, metric, costs));
    let sweep = Sweep {
        first_up: &topology.first_up,
        up_head: &topology.up_head,
        up: &metric.up,
        down: &metric.down,
    };
    // Forward: up the tree along arcs low → high (`up`), then down along
    // high → low (`down`). Backward the other way round.
    let (mut from_source, mut to_target) = (Vec::new(), Vec::new());
    elimination_search(topology, source, &metric.up, &mut from_source);
    elimination_search(topology, target, &metric.down, &mut to_target);
    let Some(total) = shortest_through(&from_source, &to_target) else {
        return Vec::new();
    };
    let mut trees = Trees {
        cells,
        sweep,
        bound: (max_ratio.max(1.0) * total * (1.0 + BOUND_SLACK)) as f32,
        distance: cells
            .pooled()
            .unwrap_or_else(|| Pair::unreached(topology.arcs.node_count())),
        above_end: Bits::new(topology.arcs.node_count()),
        blocks: Vec::with_capacity(cells.blocks.len()),
        cells_settled: vec![false; cells.count()],
        swept: Vec::new(),
        // A topology that gives up its customization arrays is short of
        // memory for these too.
        kept: if topology.keep_customization {
            pooled_search_states().max(KEPT_DISTANCES)
        } else {
            0
        },
    };
    for (side, search) in [&from_source, &to_target].into_iter().enumerate() {
        for (x, d) in search {
            let distance = &trees.distance[*x as usize];
            let mut pair = distance.get();
            pair[side] = *d as f32;
            distance.set(pair);
            trees.above_end.insert(*x as usize);
        }
    }
    let grid = Grid::new((min_plateau * total * (1.0 - BOUND_SLACK)) as f32);
    let crossings = trees.sweep_crossings(limits, grid);
    // The sweep's own sum, which the nodes' are compared with.
    let total = f64::from(trees.at(topology.order.rank(target))[0]);
    let mut search = PlateauSearch {
        g,
        topology,
        costs,
        bound: (max_ratio * total) as f32,
        trees,
    };
    let plateaus = search.follow(&crossings, grid);
    plateau_chains(&plateaus, &mut search.trees, min_plateau * total, excluded)
}

/// The length of the shortest path between two nodes, from their searches up
/// the elimination tree: its top is an ancestor of both. `None` without a
/// path, or from a node to itself.
fn shortest_through(from_source: &[(u32, f64)], to_target: &[(u32, f64)]) -> Option<f64> {
    let mut total = f64::INFINITY;
    let mut at = 0;
    for (x, from) in from_source {
        while to_target.get(at).is_some_and(|(y, _)| y < x) {
            at += 1;
        }
        if let Some((_, to)) = to_target.get(at).filter(|(y, _)| y == x) {
            total = total.min(from + to);
        }
    }
    (total.is_finite() && total > 0.0).then_some(total)
}

/// How far apart two f32 sums of about `value` along the trees may be and
/// still be the same distance: a few ulps.
#[inline]
fn tree_tolerance(value: f32) -> f32 {
    1e-5 * value.max(1.0) + 1e-5
}

/// The blocks and cells of a [`CchTopology`].
pub(super) struct Cells {
    /// The nodes in no block: ranks, ascending.
    top: Vec<u32>,
    /// By rank, whether it is in no block.
    is_top: Bits,
    /// By rank, whether it is in no cell.
    is_upper: Bits,
    /// The blocks, by descending root.
    blocks: Vec<Block>,
    /// The blocks' nodes in no cell, one block's after the other: ranks,
    /// ascending.
    block_nodes: Vec<u32>,
    /// The cells' nodes, one cell's after the other, block by block: ranks,
    /// ascending, so that a cell's last is its root.
    nodes: Vec<u32>,
    /// By cell, where its nodes start in `nodes`, and a last entry.
    starts: Vec<u32>,
    /// The highest ranks of the largest elimination tree, most nodes'
    /// ancestors: the first to try for a node that reaches most others.
    hubs: Vec<u32>,
    /// Distances by rank, all [`UNREACHED`], for the next queries.
    distances: Mutex<Vec<Vec<Pair>>>,
}

/// The elimination subtree of `root`.
struct Block {
    root: u32,
    /// Its nodes in no cell, in [`Cells::block_nodes`].
    nodes: Range<u32>,
    /// Its cells, by descending root.
    cells: Range<u32>,
}

/// The largest subtrees of at most `most` nodes: their roots, descending,
/// and per rank the index of its own ([`NO_NODE`]: in none).
fn subtrees(topology: &CchTopology, size: &[u32], most: u32) -> (Vec<u32>, Vec<u32>) {
    let mut roots = Vec::new();
    let mut of = vec![NO_NODE; size.len()];
    for x in (0..size.len()).rev() {
        if size[x] > most {
            continue;
        }
        let parent = topology.parent(x);
        of[x] = if parent == NO_NODE || size[parent as usize] > most {
            roots.push(x as u32);
            roots.len() as u32 - 1
        } else {
            of[parent as usize]
        };
    }
    (roots, of)
}

impl Cells {
    fn new(topology: &CchTopology) -> Self {
        let n = topology.arcs.node_count();
        // Per rank, its subtree's size.
        let mut size = vec![1u32; n];
        for x in 0..n {
            let parent = topology.parent(x);
            if parent != NO_NODE {
                size[parent as usize] += size[x];
            }
        }
        let is_root = |x: &usize| topology.parent(*x) == NO_NODE;
        let largest = (0..n).filter(is_root).max_by_key(|x| size[*x]);
        let in_largest = |x: &usize| {
            let mut x = *x;
            while !is_root(&x) {
                x = topology.parent(x) as usize;
            }
            Some(x) == largest
        };
        let hubs = (0..n)
            .rev()
            .filter(in_largest)
            .take(HUB_ATTEMPTS)
            .map(|x| x as u32)
            .collect();

        let (block_roots, block_of) = subtrees(topology, &size, BLOCK_NODES);
        let (cell_roots, cell_of) = subtrees(topology, &size, CELL_NODES);
        // Number the cells block by block, by descending root in each.
        let mut order = (0..cell_roots.len() as u32).collect::<Vec<_>>();
        order.sort_by_key(|cell| block_of[cell_roots[*cell as usize] as usize]);
        let mut number = vec![0u32; order.len()];
        let mut starts = vec![0u32];
        let mut cells_in = vec![0u32; block_roots.len()];
        for (at, cell) in order.iter().enumerate() {
            let root = cell_roots[*cell as usize] as usize;
            number[*cell as usize] = at as u32;
            starts.push(starts[at] + size[root]);
            cells_in[block_of[root] as usize] += 1;
        }
        let (mut top, mut is_top, mut is_upper) = (Vec::new(), Bits::new(n), Bits::new(n));
        let mut nodes_in = vec![0u32; block_roots.len()];
        for x in 0..n {
            if block_of[x] == NO_NODE {
                top.push(x as u32);
                is_top.insert(x);
                is_upper.insert(x);
            } else if cell_of[x] == NO_NODE {
                nodes_in[block_of[x] as usize] += 1;
                is_upper.insert(x);
            }
        }
        let (mut node, mut cell) = (0, 0);
        let blocks = (block_roots.iter().zip(nodes_in.iter().zip(&cells_in)))
            .map(|(root, (nodes, cells))| {
                let block = Block {
                    root: *root,
                    nodes: node..node + nodes,
                    cells: cell..cell + cells,
                };
                (node, cell) = (block.nodes.end, block.cells.end);
                block
            })
            .collect::<Vec<_>>();
        let mut block_nodes = vec![0u32; node as usize];
        let mut nodes = vec![0u32; n - top.len() - block_nodes.len()];
        let mut next_in_block = blocks.iter().map(|b| b.nodes.start).collect::<Vec<_>>();
        let mut next_in_cell = starts.clone();
        for x in (0..n).filter(|x| block_of[*x] != NO_NODE) {
            let (next, nodes) = if cell_of[x] == NO_NODE {
                (&mut next_in_block[block_of[x] as usize], &mut block_nodes)
            } else {
                let cell = number[cell_of[x] as usize];
                (&mut next_in_cell[cell as usize], &mut nodes)
            };
            nodes[*next as usize] = x as u32;
            *next += 1;
        }
        Self {
            top,
            is_top,
            is_upper,
            blocks,
            block_nodes,
            nodes,
            starts,
            hubs,
            distances: Mutex::default(),
        }
    }

    fn count(&self) -> usize {
        self.starts.len() - 1
    }

    fn nodes_of(&self, cell: usize) -> &[u32] {
        &self.nodes[self.starts[cell] as usize..self.starts[cell + 1] as usize]
    }

    fn root_of(&self, cell: usize) -> u32 {
        self.nodes[self.starts[cell + 1] as usize - 1]
    }

    fn block_nodes_of(&self, block: usize) -> &[u32] {
        let nodes = &self.blocks[block].nodes;
        &self.block_nodes[nodes.start as usize..nodes.end as usize]
    }

    /// The block whose root is rank `root`.
    fn block_with_root(&self, root: u32) -> usize {
        self.blocks.partition_point(|block| block.root > root)
    }

    /// The cell of `block` whose root is rank `root`.
    fn cell_with_root(&self, block: usize, root: u32) -> usize {
        let cells = &self.blocks[block].cells;
        let ends = &self.starts[cells.start as usize + 1..=cells.end as usize];
        cells.start as usize + ends.partition_point(|end| self.nodes[*end as usize - 1] > root)
    }

    fn pooled(&self) -> Option<Vec<Pair>> {
        self.distances
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop()
    }

    pub(super) fn heap_bytes(&self) -> usize {
        let distances = self
            .distances
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|distance| distance.capacity() * size_of::<Pair>())
            .sum::<usize>();
        (self.top.capacity()
            + self.block_nodes.capacity()
            + self.nodes.capacity()
            + self.starts.capacity())
            * size_of::<u32>()
            + self.blocks.capacity() * size_of::<Block>()
            + self.is_top.heap_bytes()
            + self.is_upper.heap_bytes()
            + distances
    }
}

/// How far a metric's distances from a source can go on from a node, for
/// every source.
pub(super) struct Limits {
    /// By rank, the cost of the costliest edge out of it, rounded up: the
    /// upper half of an `f32`.
    costliest_out: Vec<u16>,
    /// The same of the edges into it.
    costliest_in: Vec<u16>,
    /// The ranks that nearly every node reaches. Some have no way in.
    reachable: Bits,
    /// By cell, the distance on paths inside it from the reachable nodes a
    /// path enters it through to the node farthest from all of them.
    depths: Vec<f32>,
    /// The same by block, or somewhat more.
    block_depths: Vec<f32>,
}

impl Limits {
    fn new(
        g: &Sections<'_>,
        topology: &CchTopology,
        cells: &Cells,
        metric: &CchMetric,
        costs: &[f32],
    ) -> Self {
        let n = topology.arcs.node_count();
        let costliest = |costs: &mut dyn Iterator<Item = f32>| {
            let cost = costs.filter(|cost| cost.is_finite()).fold(0.0, f32::max);
            (cost.to_bits().saturating_add(0xffff) >> 16) as u16
        };
        let (costliest_out, costliest_in) = (0..n)
            .into_par_iter()
            .map(|rank| {
                let node = topology.order.node(rank as u32) as usize;
                let out = g.first_out[node] as usize..g.first_out[node + 1] as usize;
                let into = g.in_edges(node);
                let mut into = into.into_iter().map(|(edge, _)| costs[edge as usize]);
                (
                    costliest(&mut costs[out].iter().copied()),
                    costliest(&mut into),
                )
            })
            .unzip();
        let reachable = reachable(topology, metric, &cells.hubs);
        // How far the farthest of `nodes` is, those of the subtree of `root`
        // or of its part above the cells. Leaves their distances in
        // `distance`.
        let depth_of = |nodes: &[u32], root: u32, distance: &mut Vec<f32>| {
            distance.clear();
            distance.resize(nodes.len(), f32::INFINITY);
            let mut depth = 0.0_f32;
            for (i, x) in nodes.iter().enumerate().rev() {
                let arcs = topology.first_up[*x as usize] as usize
                    ..topology.first_up[*x as usize + 1] as usize;
                for (y, down) in topology.up_head[arcs.clone()]
                    .iter()
                    .zip(&metric.down[arcs])
                {
                    let above = if *y <= root {
                        nodes
                            .binary_search(y)
                            .map_or(f32::INFINITY, |y| distance[y])
                    } else if reachable.contains(*y as usize) {
                        0.0
                    } else {
                        f32::INFINITY
                    };
                    distance[i] = distance[i].min(above + down);
                }
                if distance[i].is_finite() {
                    depth = depth.max(distance[i]);
                }
            }
            depth
        };
        let depths = (0..cells.count())
            .into_par_iter()
            .map_init(Vec::new, |distance, cell| {
                depth_of(cells.nodes_of(cell), cells.root_of(cell), distance)
            })
            .collect::<Vec<_>>();
        let block_depth = |distance: &mut Vec<f32>, block: usize| {
            let (nodes, root) = (cells.block_nodes_of(block), cells.blocks[block].root);
            let mut depth = depth_of(nodes, root, distance);
            for cell in cells.blocks[block].cells.clone() {
                // As far as the farthest node above it, and on from there.
                let cell_root = cells.root_of(cell as usize) as usize;
                let above = topology.first_up[cell_root] as usize
                    ..topology.first_up[cell_root + 1] as usize;
                let farthest = topology.up_head[above]
                    .iter()
                    .filter(|y| **y <= root && reachable.contains(**y as usize))
                    .map(|y| {
                        nodes
                            .binary_search(y)
                            .map_or(f32::INFINITY, |y| distance[y])
                    })
                    .fold(0.0, f32::max);
                depth = depth.max(farthest + depths[cell as usize]);
            }
            depth
        };
        let block_depths = (0..cells.blocks.len())
            .into_par_iter()
            .map_init(Vec::new, block_depth)
            .collect();
        Self {
            costliest_out,
            costliest_in,
            reachable,
            depths,
            block_depths,
        }
    }

    /// At least the cost of any edge out of rank `rank`.
    #[inline]
    fn costliest_out(&self, rank: u32) -> f32 {
        f32::from_bits(u32::from(self.costliest_out[rank as usize]) << 16)
    }

    /// At least the cost of any edge into rank `rank`.
    #[inline]
    fn costliest_in(&self, rank: u32) -> f32 {
        f32::from_bits(u32::from(self.costliest_in[rank as usize]) << 16)
    }

    pub(super) fn heap_bytes(&self) -> usize {
        (self.costliest_out.capacity() + self.costliest_in.capacity()) * size_of::<u16>()
            + self.reachable.heap_bytes()
            + (self.depths.capacity() + self.block_depths.capacity()) * size_of::<f32>()
    }
}

/// The ranks a node that reaches at least half of the network reaches: the
/// first such among the `hubs`, or the last one.
fn reachable(topology: &CchTopology, metric: &CchMetric, hubs: &[u32]) -> Bits {
    let n = topology.arcs.node_count();
    let mut search = Vec::new();
    let mut reached = Bits::new(n);
    for hub in hubs {
        reached = Bits::new(n);
        let node = topology.order.node(*hub);
        elimination_search(topology, node, &metric.up, &mut search);
        for (x, _) in search.iter().filter(|(_, d)| d.is_finite()) {
            reached.insert(*x as usize);
        }
        let mut count = 0;
        for x in (0..n).rev() {
            let arcs = topology.first_up[x] as usize..topology.first_up[x + 1] as usize;
            let mut above = topology.up_head[arcs.clone()]
                .iter()
                .zip(&metric.down[arcs]);
            if reached.contains(x)
                || above.any(|(y, down)| down.is_finite() && reached.contains(*y as usize))
            {
                reached.insert(x);
                count += 1;
            }
        }
        if count * 2 >= n {
            break;
        }
    }
    reached
}

/// The multiples of a distance.
#[derive(Clone, Copy)]
struct Grid {
    step: f32,
    per_step: f32,
}

impl Grid {
    fn new(step: f32) -> Self {
        Self {
            step,
            per_step: step.recip(),
        }
    }

    /// The gap between two multiples that `distance` is in.
    #[inline]
    fn gap(&self, distance: f32) -> Gap {
        if self.step <= 0.0 {
            // No distance is in it, and every edge crosses out of it.
            return Gap {
                start: f32::INFINITY,
                end: 0.0,
                reach: 0.0,
            };
        }
        let below = (distance * self.per_step) as u32 as f32;
        let end = (below + 1.0) * self.step;
        Gap {
            start: below * self.step,
            end,
            reach: end - 4.0 * tree_tolerance(end),
        }
    }
}

/// The distances `start..end` between two multiples of a [`Grid`].
struct Gap {
    start: f32,
    end: f32,
    /// From where on a distance may be past the end, but for rounding.
    reach: f32,
}

/// The nodes found that a plateau edge across a [`Grid`] can leave.
struct Crossings<'a> {
    limits: &'a Limits,
    grid: Grid,
    /// The gap the last node visited was in: mostly the next one's too.
    gap: Gap,
    tails: Vec<u32>,
}

impl<'a> Crossings<'a> {
    fn new(limits: &'a Limits, grid: Grid) -> Self {
        Self {
            limits,
            grid,
            gap: grid.gap(0.0),
            tails: Vec::new(),
        }
    }

    /// Lists the tails of the plateau edges across the grid between rank `x`
    /// and the ones above it. Every edge joins a node to one above it, with
    /// an arc as long as the edge if that is on a shortest path.
    #[inline]
    fn visit(&mut self, x: u32, at: [f32; 2], sweep: &Sweep<'_>, distance: &[Pair]) {
        let [from, _] = at;
        if !(self.gap.start <= from && from < self.gap.end) {
            self.gap = self.grid.gap(from);
        }
        // Few nodes have an edge long enough.
        let slack = ARC_TOLERANCES * tree_tolerance(from);
        if from + self.limits.costliest_out(x) >= self.gap.reach
            || from - self.limits.costliest_in(x) <= self.gap.start + slack
        {
            self.search_arcs(x, at, sweep, distance);
        }
    }

    fn search_arcs(&mut self, x: u32, [from, to]: [f32; 2], sweep: &Sweep<'_>, distance: &[Pair]) {
        let slack = ARC_TOLERANCES * tree_tolerance(from.max(to));
        let near = |a: f32, b: f32| (a - b).abs() <= slack;
        let arcs = sweep.arcs(x);
        for ((y, down), up) in sweep.up_head[arcs.clone()]
            .iter()
            .zip(&sweep.down[arcs.clone()])
            .zip(&sweep.up[arcs])
        {
            let [from_y, to_y] = distance[*y as usize].get();
            if near(from + *up, from_y) && near(to_y + *up, to) && from_y >= self.gap.reach {
                self.tails.push(x);
            }
            if near(from_y + *down, from)
                && near(to + *down, to_y)
                && from >= self.grid.gap(from_y).reach
            {
                self.tails.push(*y);
            }
        }
    }
}

/// What the sweep did with a block or a cell.
#[derive(Clone, Copy, PartialEq)]
enum Part {
    /// It has no route within the bound.
    Past,
    /// No edge in it crosses the grid: it is swept if a plateau leads there.
    Open,
    /// Swept, but for the cells of a block, which are parts of their own.
    Swept,
}

/// The arcs up the ranks, and a metric's weights. Slices of their own, as the
/// arrays look up where they are held each time they are read.
#[derive(Clone, Copy)]
struct Sweep<'a> {
    first_up: &'a [u64],
    up_head: &'a [u32],
    up: &'a [f32],
    down: &'a [f32],
}

impl<'a> Sweep<'a> {
    #[inline]
    fn arcs(&self, x: u32) -> Range<usize> {
        self.first_up[x as usize] as usize..self.first_up[x as usize + 1] as usize
    }

    /// The higher ranks `x` has arcs to, its parent first.
    fn above(&self, x: u32) -> &'a [u32] {
        &self.up_head[self.arcs(x)]
    }

    /// Lowers the distances of rank `x` to those through its upward
    /// neighbours, and returns them.
    #[inline]
    fn settle(&self, x: u32, distance: &[Pair]) -> [f32; 2] {
        let arcs = self.arcs(x);
        let heads = &self.up_head[arcs.clone()];
        let (down, up) = (&self.down[arcs.clone()], &self.up[arcs]);
        let [mut from, mut to] = distance[x as usize].get();
        // Not `f32::min`, which also sees to NaN: that costs more than the
        // rest of it.
        let mut through = |y: u32, down: f32, up: f32| {
            let [from_y, to_y] = distance[y as usize].get();
            let (by_from, by_to) = (from_y + down, to_y + up);
            from = if by_from < from { by_from } else { from };
            to = if by_to < to { by_to } else { to };
        };
        // Most nodes have one or two arcs: always taking two spares the
        // processor guessing which.
        if let Some(last) = heads.len().checked_sub(1) {
            for a in [0, last.min(1)] {
                through(heads[a], down[a], up[a]);
            }
            if last > 1 {
                for ((y, down), up) in heads[2..].iter().zip(&down[2..]).zip(&up[2..]) {
                    through(*y, *down, *up);
                }
            }
        }
        distance[x as usize].set([from, to]);
        [from, to]
    }
}

/// The shortest-path trees from a source and to a target, within a cost
/// bound: PHAST for both at once, the elimination-tree search up from each
/// end, then a sweep down the ranks, the top nodes first and the blocks
/// and cells as they are needed.
struct Trees<'t> {
    cells: &'t Cells,
    sweep: Sweep<'t>,
    bound: f32,
    /// By rank, the distances from the source and to the target:
    /// [`UNREACHED`] in the parts not swept, but for the two searches up.
    distance: Vec<Pair>,
    /// The ranks the two searches up reached: those with an end in their
    /// subtree.
    above_end: Bits,
    blocks: Vec<Part>,
    /// By cell, whether it was swept, or need not be. Means nothing in a
    /// block past the bound.
    cells_settled: Vec<bool>,
    /// The cells swept.
    swept: Vec<u32>,
    /// How many distance arrays to keep for later queries.
    kept: usize,
}

impl Trees<'_> {
    /// Sweeps the top nodes, and the parts an edge can cross the `grid` in.
    /// The nodes a plateau edge across it can leave.
    fn sweep_crossings(&mut self, limits: &Limits, grid: Grid) -> Vec<u32> {
        let cells = self.cells;
        let mut crossings = Crossings::new(limits, grid);
        for x in cells.top.iter().rev() {
            self.settle(*x, &mut crossings);
        }
        // What to do with the subtree of `root`.
        let part = |root: u32, depth: f32| {
            if self.is_past(root) {
                Part::Past
            } else if self.is_between(root, limits, depth, grid) {
                Part::Open
            } else {
                Part::Swept
            }
        };
        let sweep_block = |index: usize| {
            let block = &cells.blocks[index];
            let block_part = part(block.root, limits.block_depths[index]);
            if block_part != Part::Swept {
                return (block_part, Vec::new(), Vec::new());
            }
            let mut crossings = Crossings::new(limits, grid);
            for x in cells.block_nodes_of(index).iter().rev() {
                self.settle(*x, &mut crossings);
            }
            let mut cell_parts = Vec::with_capacity(block.cells.len());
            for cell in block.cells.clone().map(|cell| cell as usize) {
                let cell_part = part(cells.root_of(cell), limits.depths[cell]);
                cell_parts.push(cell_part);
                if cell_part == Part::Swept {
                    for x in cells.nodes_of(cell).iter().rev() {
                        self.settle(*x, &mut crossings);
                    }
                }
            }
            (block_part, cell_parts, crossings.tails)
        };
        // A task each: most have little to do, and some a lot.
        let blocks = (0..cells.blocks.len())
            .into_par_iter()
            .with_max_len(1)
            .map(sweep_block)
            .collect::<Vec<_>>();
        let mut tails = crossings.tails;
        for (block, (block_part, cell_parts, crossings)) in cells.blocks.iter().zip(blocks) {
            self.blocks.push(block_part);
            for (cell, cell_part) in block.cells.clone().zip(cell_parts) {
                if cell_part == Part::Swept {
                    self.swept.push(cell);
                }
                self.cells_settled[cell as usize] = cell_part != Part::Open;
            }
            tails.extend(crossings);
        }
        tails
    }

    /// Settles rank `x`, and lists the plateau edges across the grid between
    /// it and the ones above it.
    #[inline]
    fn settle(&self, x: u32, crossings: &mut Crossings<'_>) {
        let [from, to] = self.sweep.settle(x, &self.distance);
        if from + to <= self.bound {
            crossings.visit(x, [from, to], &self.sweep, &self.distance);
        }
    }

    /// Whether the subtree of `root` is past the bound: neither end is in it,
    /// and all of the nodes a path enters it through are past the bound.
    fn is_past(&self, root: u32) -> bool {
        let inside = |y: &u32| {
            let [from, to] = self.distance[*y as usize].get();
            from + to <= self.bound
        };
        !self.above_end.contains(root as usize) && !self.sweep.above(root).iter().any(inside)
    }

    /// Whether all distances from the source in the subtree of `root`, `depth`
    /// deep, are in one gap of the `grid`. False if they may not be.
    fn is_between(&self, root: u32, limits: &Limits, depth: f32, grid: Grid) -> bool {
        if self.above_end.contains(root as usize) {
            return false;
        }
        let (mut nearest, mut farthest) = (f32::INFINITY, 0.0_f32);
        for y in self.sweep.above(root) {
            let [from, _] = self.distance[*y as usize].get();
            // The depth is for a source that reaches what most nodes do.
            if from.is_finite() != limits.reachable.contains(*y as usize) {
                return false;
            }
            if from.is_finite() {
                nearest = nearest.min(from);
                farthest = farthest.max(from);
            }
        }
        farthest + depth < grid.gap(nearest).reach
    }

    /// The distances from the source to rank `rank` and from it to the
    /// target, [`UNREACHED`] or past the bound if either is past it.
    #[inline]
    fn at(&mut self, rank: u32) -> [f32; 2] {
        let distance = self.distance[rank as usize].get();
        if distance != UNREACHED {
            return distance;
        }
        self.sweep_part_of(rank);
        self.distance[rank as usize].get()
    }

    /// Sweeps the block and the cell rank `rank` is in, if they are not yet.
    #[cold]
    fn sweep_part_of(&mut self, rank: u32) {
        let (cells, sweep) = (self.cells, self.sweep);
        // The highest rank up the tree from `rank` that is not in `above`.
        let root_below = |mut rank: u32, above: &Bits| {
            while let Some(parent) = sweep.above(rank).first()
                && !above.contains(*parent as usize)
            {
                rank = *parent;
            }
            rank
        };
        if cells.is_top.contains(rank as usize) {
            return;
        }
        let block = cells.block_with_root(root_below(rank, &cells.is_top));
        if self.blocks[block] == Part::Open {
            self.blocks[block] = Part::Swept;
            for x in cells.block_nodes_of(block).iter().rev() {
                sweep.settle(*x, &self.distance);
            }
        }
        if self.blocks[block] == Part::Past || cells.is_upper.contains(rank as usize) {
            return;
        }
        let cell = cells.cell_with_root(block, root_below(rank, &cells.is_upper));
        if std::mem::replace(&mut self.cells_settled[cell], true) {
            return;
        }
        for x in cells.nodes_of(cell).iter().rev() {
            sweep.settle(*x, &self.distance);
        }
        self.swept.push(cell as u32);
    }
}

impl Drop for Trees<'_> {
    fn drop(&mut self) {
        if self.kept == 0 {
            return;
        }
        let distance = std::mem::take(&mut self.distance);
        let blocks = self.blocks.iter().enumerate();
        let blocks = blocks
            .filter(|(_, part)| **part == Part::Swept)
            .flat_map(|(block, _)| self.cells.block_nodes_of(block));
        let swept = self.swept.iter();
        let swept = swept.flat_map(|cell| self.cells.nodes_of(*cell as usize));
        for rank in self.cells.top.iter().chain(blocks).chain(swept) {
            distance[*rank as usize].set(UNREACHED);
        }
        let mut pool = self
            .cells
            .distances
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if pool.len() < self.kept {
            pool.push(distance);
        }
    }
}

/// The plateau edges between two nodes: edges on both of their `trees`, at
/// most one out of each node (its first), between nodes within the cost
/// `bound`.
struct PlateauSearch<'a> {
    g: &'a Sections<'a>,
    topology: &'a CchTopology,
    costs: &'a [f32],
    trees: Trees<'a>,
    bound: f32,
}

/// (Rank of the tail, edge, rank of the head).
type PlateauEdge = (u32, u32, u32);

impl PlateauSearch<'_> {
    /// Whether an edge that costs `cost` between nodes at these distances is
    /// on both trees.
    #[inline]
    fn on_both(&self, [from_u, to_u]: [f32; 2], cost: f32, [from_w, to_w]: [f32; 2]) -> bool {
        from_u + to_u <= self.bound
            && from_w + to_w <= self.bound
            && (from_u + cost - from_w).abs() <= tree_tolerance(from_w)
            && (to_w + cost - to_u).abs() <= tree_tolerance(to_u)
    }

    /// The plateau edge out of rank `tail`, and the rank of its head.
    fn edge_out(&mut self, tail: u32) -> Option<(u32, u32)> {
        let at_tail = self.trees.at(tail);
        let node = self.topology.order.node(tail) as usize;
        (self.g.first_out[node]..self.g.first_out[node + 1]).find_map(|edge| {
            let head = self.topology.order.rank(self.g.edge_target[edge as usize]);
            let cost = self.costs[edge as usize];
            if head == tail || !cost.is_finite() {
                return None;
            }
            let at_head = self.trees.at(head);
            self.on_both(at_tail, cost, at_head).then_some((edge, head))
        })
    }

    /// Every edge of the plateaus with an edge across the `grid` out of one
    /// of the `crossings`, by the tail's rank.
    fn follow(&mut self, crossings: &[u32], grid: Grid) -> Vec<PlateauEdge> {
        let mut followed = FxHashSet::default();
        let mut edges = Vec::new();
        let mut open = Vec::new();
        for crossing in crossings {
            if followed.contains(crossing) {
                continue;
            }
            let Some((_, head)) = self.edge_out(*crossing) else {
                continue;
            };
            let [[from, _], [from_head, _]] = [*crossing, head].map(|rank| self.trees.at(rank));
            if from_head < grid.gap(from).reach {
                continue;
            }
            // Everything joined to it by plateau edges, either way.
            followed.insert(*crossing);
            open.push(*crossing);
            while let Some(rank) = open.pop() {
                if let Some((edge, head)) = self.edge_out(rank) {
                    edges.push((rank, edge, head));
                    if followed.insert(head) {
                        open.push(head);
                    }
                }
                let at_head = self.trees.at(rank);
                for (edge, tail) in self.g.in_edges(self.topology.order.node(rank) as usize) {
                    let tail = self.topology.order.rank(tail);
                    let at_tail = self.trees.at(tail);
                    if self.on_both(at_tail, self.costs[edge as usize], at_head)
                        && !followed.contains(&tail)
                        && self.edge_out(tail).is_some_and(|(out, _)| out == edge)
                    {
                        followed.insert(tail);
                        open.push(tail);
                    }
                }
            }
        }
        edges.sort_unstable();
        edges
    }
}

/// The plateaus among `plateau`'s edges (chains of them, each started at a
/// tail no plateau edge enters, in `plateau`'s order) at least `shortest`
/// long and on none of the `excluded` edges, longest first.
fn plateau_chains(
    plateau: &[PlateauEdge],
    trees: &mut Trees<'_>,
    shortest: f64,
    excluded: &FxHashSet<u32>,
) -> Vec<ViaCandidate> {
    // By the tail's rank: its plateau edge and the rank of the edge's head.
    let next = plateau
        .iter()
        .map(|(tail, edge, head)| (*tail, (*edge, *head)))
        .collect::<FxHashMap<_, _>>();
    let heads = plateau
        .iter()
        .map(|(_, _, head)| *head)
        .collect::<FxHashSet<_>>();
    let mut seen = FxHashSet::default();
    let mut candidates = Vec::new();
    // (edge, distance from the source at its head) along the chain.
    let mut chain = Vec::new();
    for (start, _, _) in plateau {
        if heads.contains(start) || !seen.insert(*start) {
            continue;
        }
        let [from_start, to_start] = trees.at(*start);
        chain.clear();
        let (mut last, mut from_last) = (*start, from_start);
        while let Some((edge, head)) = next.get(&last) {
            let [from_head, _] = trees.at(*head);
            chain.push((*edge, from_head));
            if !seen.insert(*head) {
                break;
            }
            (last, from_last) = (*head, from_head);
        }
        let length = f64::from(from_last - from_start);
        if length < shortest || chain.iter().any(|(edge, _)| excluded.contains(edge)) {
            continue;
        }
        let middle = f64::from(from_start) + length / 2.0;
        let edge = chain
            .iter()
            .find(|(_, from_head)| f64::from(*from_head) >= middle)
            .map_or(chain[0].0, |(edge, _)| *edge);
        candidates.push(ViaCandidate {
            edge,
            cost: f64::from(from_start + to_start),
            plateau: length,
        });
    }
    candidates.sort_by(|a, b| {
        b.plateau
            .total_cmp(&a.plateau)
            .then(a.cost.total_cmp(&b.cost))
            .then(a.edge.cmp(&b.edge))
    });
    candidates
}
