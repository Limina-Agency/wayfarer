//! Plateaus for alternative routes ([`via_plateaus`]), found without
//! sweeping the whole network for both shortest-path trees.
//!
//! The network is cut into cells, small elimination subtrees, and the few
//! percent of nodes between them, the upper ones. A path enters a cell only
//! through the nodes its root has arcs to, so the distances at those, which
//! a sweep over the upper nodes gives, bound the ones in the cell:
//!
//! - A cell all of them are past the cost bound at has no route in it.
//! - Distances from the source grow by at least the shortest length wanted
//!   along each plateau, so one of its edges crosses a multiple of that
//!   length. Only the cells where the distances can reach across one are
//!   looked through for such edges. The others are swept only when a plateau
//!   followed from one of the edges leads into them.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, PoisonError};

use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};

use super::{Bits, CchMetric, CchTopology, NO_NODE, ViaCandidate, elimination_search};
use crate::package::Sections;
use crate::query_pool::pooled_search_states;

/// The most nodes in a cell. Tests cut their small networks up too.
const CELL_NODES: u32 = if cfg!(test) { 4 } else { 256 };

/// How much farther than the cost bound a node is swept, relative to it:
/// more than f32 sums along the sweeps differ by.
const BOUND_SLACK: f64 = 1e-4;

/// Distance arrays kept for later queries outside a query pool.
const KEPT_DISTANCES: usize = 4;

/// The nodes tried for one that reaches most of the network.
const HUB_ATTEMPTS: usize = 16;

/// Cells per task of the sweep.
const SWEEP_CHUNK: usize = 512;

const UNREACHED: [f32; 2] = [f32::INFINITY; 2];

/// The distances from the source to a node and from it to the target. The
/// cells are swept on several threads, each writing its own cells' and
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
        settled: Vec::with_capacity(cells.count()),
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

/// The cells of a [`CchTopology`].
pub(super) struct Cells {
    /// The nodes in no cell: ranks, ascending.
    upper: Vec<u32>,
    /// By rank, whether it is in no cell.
    is_upper: Bits,
    /// The cells' nodes, one cell's after the other, by descending root:
    /// ranks, ascending, so that a cell's last is its root.
    nodes: Vec<u32>,
    /// By cell, where its nodes start in `nodes`, and a last entry.
    starts: Vec<u32>,
    /// The highest ranks of the largest elimination tree, most nodes'
    /// ancestors: the first to try for a node that reaches most others.
    hubs: Vec<u32>,
    /// Distances by rank, all [`UNREACHED`], for the next queries.
    distances: Mutex<Vec<Vec<Pair>>>,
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
        // Per rank, its cell, given from the root down.
        let mut cell_of = vec![NO_NODE; n];
        let mut is_upper = Bits::new(n);
        let (mut upper, mut starts) = (Vec::new(), vec![0u32]);
        for x in (0..n).rev() {
            if size[x] > CELL_NODES {
                upper.push(x as u32);
                is_upper.insert(x);
                continue;
            }
            let parent = topology.parent(x);
            cell_of[x] = if parent == NO_NODE || is_upper.contains(parent as usize) {
                starts.push(starts[starts.len() - 1] + size[x]);
                starts.len() as u32 - 2
            } else {
                cell_of[parent as usize]
            };
        }
        upper.reverse();
        let mut nodes = vec![0u32; n - upper.len()];
        let mut next = starts.clone();
        for (x, cell) in cell_of.iter().enumerate() {
            if *cell != NO_NODE {
                let next = &mut next[*cell as usize];
                nodes[*next as usize] = x as u32;
                *next += 1;
            }
        }
        Self {
            upper,
            is_upper,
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

    /// The cell whose root is rank `root`.
    fn with_root(&self, root: u32) -> usize {
        self.starts[1..].partition_point(|end| self.nodes[*end as usize - 1] > root)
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
        (self.upper.capacity() + self.nodes.capacity() + self.starts.capacity()) * size_of::<u32>()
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
    /// The ranks that nearly every node reaches. Some have no way in.
    reachable: Bits,
    /// By cell, the distance on paths inside it from the reachable nodes a
    /// path enters it through to the node farthest from all of them.
    depths: Vec<f32>,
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
        let costliest_out = (0..n)
            .into_par_iter()
            .map(|rank| {
                let node = topology.order.node(rank as u32) as usize;
                let edges = g.first_out[node] as usize..g.first_out[node + 1] as usize;
                let costliest = costs[edges]
                    .iter()
                    .copied()
                    .filter(|cost| cost.is_finite())
                    .fold(0.0, f32::max);
                (costliest.to_bits().saturating_add(0xffff) >> 16) as u16
            })
            .collect();
        let reachable = reachable(topology, metric, &cells.hubs);
        let depth_of = |distance: &mut Vec<f32>, cell: usize| {
            let nodes = cells.nodes_of(cell);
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
                    let above = if *y <= nodes[nodes.len() - 1] {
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
            .map_init(Vec::new, depth_of)
            .collect();
        Self {
            costliest_out,
            reachable,
            depths,
        }
    }

    /// At least the cost of any edge out of rank `rank`.
    #[inline]
    fn costliest_out(&self, rank: u32) -> f32 {
        f32::from_bits(u32::from(self.costliest_out[rank as usize]) << 16)
    }

    pub(super) fn heap_bytes(&self) -> usize {
        self.costliest_out.capacity() * size_of::<u16>()
            + self.reachable.heap_bytes()
            + self.depths.capacity() * size_of::<f32>()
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
        // With a step of 0, one that ends before it starts.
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

/// The nodes an edge out of which can cross a [`Grid`].
struct Crossings<'a> {
    limits: &'a Limits,
    grid: Grid,
    /// The gap the last node visited was in: mostly the next one's too.
    gap: Gap,
    nodes: Vec<u32>,
}

impl<'a> Crossings<'a> {
    fn new(limits: &'a Limits, grid: Grid) -> Self {
        Self {
            limits,
            grid,
            gap: grid.gap(0.0),
            nodes: Vec::new(),
        }
    }

    #[inline]
    fn visit(&mut self, x: u32, from: f32) {
        if !(self.gap.start <= from && from < self.gap.end) {
            self.gap = self.grid.gap(from);
        }
        if from + self.limits.costliest_out(x) >= self.gap.reach {
            self.nodes.push(x);
        }
    }
}

/// What the sweep did with a cell.
#[derive(Clone, Copy, PartialEq)]
enum Cell {
    /// It has no route within the bound.
    Past,
    /// No edge in it crosses the grid: it is swept if a plateau leads there.
    Open,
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
    /// The higher ranks `x` has arcs to, its parent first.
    fn above(&self, x: u32) -> &'a [u32] {
        let x = x as usize;
        &self.up_head[self.first_up[x] as usize..self.first_up[x + 1] as usize]
    }

    /// Lowers the distances of rank `x` to those through its upward
    /// neighbours, and returns them.
    #[inline]
    fn settle(&self, x: u32, distance: &[Pair]) -> [f32; 2] {
        let arcs = self.first_up[x as usize] as usize..self.first_up[x as usize + 1] as usize;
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
/// end, then a sweep down the ranks, the upper nodes first and the cells as
/// they are needed.
struct Trees<'t> {
    cells: &'t Cells,
    sweep: Sweep<'t>,
    bound: f32,
    /// By rank, the distances from the source and to the target:
    /// [`UNREACHED`] in the cells not swept, but for the two searches up.
    distance: Vec<Pair>,
    /// The ranks the two searches up reached: those with an end in their
    /// subtree.
    above_end: Bits,
    /// By cell, whether it was swept, or need not be.
    settled: Vec<bool>,
    swept: Vec<u32>,
    /// How many distance arrays to keep for later queries.
    kept: usize,
}

impl Trees<'_> {
    /// Sweeps the upper nodes, and the cells an edge can cross the `grid`
    /// in. The nodes within the bound such an edge can leave.
    fn sweep_crossings(&mut self, limits: &Limits, grid: Grid) -> Vec<u32> {
        let cells = self.cells;
        let mut crossings = Crossings::new(limits, grid);
        // The upper nodes whose subtrees are past the bound.
        let mut past = Bits::new(self.distance.len());
        let in_past = |x: u32, past: &Bits| {
            let parent = self.sweep.above(x).first();
            parent.is_some_and(|parent| past.contains(*parent as usize))
        };
        for x in cells.upper.iter().rev() {
            if in_past(*x, &past) || (!self.settle(*x, &mut crossings) && self.is_past(*x)) {
                past.insert(*x as usize);
            }
        }
        // What becomes of each cell, and the crossings in some of them.
        let sweep_cells = |chunk: usize| {
            let end = ((chunk + 1) * SWEEP_CHUNK).min(cells.count());
            let mut crossings = Crossings::new(limits, grid);
            let sweep_cell = |cell: usize| {
                let root = cells.root_of(cell);
                if in_past(root, &past) || self.is_past(root) {
                    return Cell::Past;
                }
                if self.is_between(root, limits, limits.depths[cell], grid) {
                    return Cell::Open;
                }
                for x in cells.nodes_of(cell).iter().rev() {
                    self.settle(*x, &mut crossings);
                }
                Cell::Swept
            };
            let cells = (chunk * SWEEP_CHUNK..end).map(sweep_cell);
            (cells.collect::<Vec<_>>(), crossings.nodes)
        };
        let chunks = (0..cells.count().div_ceil(SWEEP_CHUNK))
            .into_par_iter()
            .map(sweep_cells)
            .collect::<Vec<_>>();
        let mut nodes = crossings.nodes;
        for (cells, crossings) in chunks {
            for cell in cells {
                if cell == Cell::Swept {
                    self.swept.push(self.settled.len() as u32);
                }
                self.settled.push(cell != Cell::Open);
            }
            nodes.extend(crossings);
        }
        nodes
    }

    /// Settles rank `x`, and lists it if an edge out of it can cross the
    /// grid. Whether it is within the bound.
    #[inline]
    fn settle(&self, x: u32, crossings: &mut Crossings<'_>) -> bool {
        let [from, to] = self.sweep.settle(x, &self.distance);
        let inside = from + to <= self.bound;
        if inside {
            crossings.visit(x, from);
        }
        inside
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

    /// Whether all distances from the source in a cell `depth` deep are in
    /// one gap of the `grid`. False if they may not be.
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
        self.sweep_cell_of(rank);
        self.distance[rank as usize].get()
    }

    /// Sweeps the cell rank `rank` is in, if it is in one not settled yet.
    #[cold]
    fn sweep_cell_of(&mut self, rank: u32) {
        let is_upper = |rank: u32| self.cells.is_upper.contains(rank as usize);
        if is_upper(rank) {
            return;
        }
        let mut root = rank;
        while let Some(parent) = self.sweep.above(root).first()
            && !is_upper(*parent)
        {
            root = *parent;
        }
        let cell = self.cells.with_root(root);
        if std::mem::replace(&mut self.settled[cell], true) {
            return;
        }
        for x in self.cells.nodes_of(cell).iter().rev() {
            self.sweep.settle(*x, &self.distance);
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
        let swept = self.swept.iter();
        let swept = swept.flat_map(|cell| self.cells.nodes_of(*cell as usize));
        for rank in self.cells.upper.iter().chain(swept) {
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
