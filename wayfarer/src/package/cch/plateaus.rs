//! Plateaus for alternative routes ([`via_plateaus`]), found without
//! sweeping the whole network for both shortest-path trees.
//!
//! The network is cut into parts: blocks, and in them cells. No arc or edge
//! joins two of either but through the nodes in none, so a path enters a part
//! only through the few outside it that arcs and edges lead up to. The
//! distances at those, which are swept first, bound the ones inside:
//!
//! - A part all of them are past the cost bound at has no route in it.
//! - Distances from the source grow by at least the shortest length wanted
//!   along each plateau, so one of its edges crosses a multiple of that
//!   length. Only the parts where the distances can reach across one are
//!   looked through for such edges. The others are swept only when a plateau
//!   followed from one of the edges leads into them.
//!
//! The parts are subtrees of an elimination forest. Of the search arcs that a
//! package stores it is not the CCH's, which has more arcs, but one found for
//! them and the edges ([`elimination_tree`]).
//!
//! What this reads of a metric besides its arcs, [`Tables`], takes several
//! sweeps of the network to make, and memory. So it is made for the second
//! query, and on the mobile memory profile never: without it, the whole
//! network is swept.

use std::borrow::Cow;
use std::ops::Range;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};
use wayfarer_package::turn_cost;

use super::{
    Bits, CchMetric, CchTopology, MetricArcs, MetricCosts, NO_NODE, SearchArcs, ViaCandidate,
};
use crate::package::Sections;
use crate::query_pool::{build_shared, pooled_search_states};

/// The most nodes in a cell. Tests cut their small networks up too.
const CELL_NODES: u32 = if cfg!(test) { 4 } else { 256 };

/// The most nodes in a block.
const BLOCK_NODES: u32 = if cfg!(test) { 9 } else { 8192 };

/// How much farther than the cost bound a node is swept, relative to it:
/// more than f32 sums along the sweeps differ by.
const BOUND_SLACK: f64 = 1e-4;

/// Ranks per task, at least, of the scan for plateau edges.
const SCAN_NODES: usize = 16_384;

/// Distance arrays kept for later queries outside a query pool.
const KEPT_DISTANCES: usize = 4;

/// The nodes tried for one that reaches most of the network.
const HUB_ATTEMPTS: usize = 16;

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
    metric: &CchMetric,
    costs: MetricCosts<'_>,
    source: u32,
    target: u32,
    max_ratio: f64,
    min_plateau: f64,
    excluded: &FxHashSet<u32>,
) -> Vec<ViaCandidate> {
    let query = Query {
        g,
        metric,
        costs: EdgeCosts::new(g, metric, costs),
        source,
        target,
        max_ratio,
        min_plateau,
        excluded,
    };
    query
        .with_tables()
        .unwrap_or_else(|| query.without_tables())
}

/// What [`via_plateaus`] is asked for.
struct Query<'a> {
    g: &'a Sections<'a>,
    metric: &'a CchMetric,
    costs: EdgeCosts<'a>,
    source: u32,
    target: u32,
    max_ratio: f64,
    min_plateau: f64,
    excluded: &'a FxHashSet<u32>,
}

impl Query<'_> {
    /// The candidates by the metric's [`Tables`]. The second query that finds
    /// none builds them, unless the metric keeps none: they take several
    /// sweeps' time, which one query alone would not get back. `None` for the
    /// first, and for those that come while they are built: waiting could be
    /// for ever, on a thread that has part of the build to do.
    fn with_tables(&self) -> Option<Vec<ViaCandidate>> {
        let Self {
            g, metric, costs, ..
        } = *self;
        let tables = metric.tables.get().or_else(|| {
            let builds =
                metric.keep_tables && metric.without_tables.fetch_add(1, Ordering::Relaxed) == 1;
            builds.then(|| {
                let tables = build_shared(|| Tables::new(g, metric, costs));
                metric.tables.get_or_init(|| tables)
            })
        })?;
        Some(match &metric.arcs {
            MetricArcs::Topology { topology, up, down } => {
                self.by_parts(TopologyArcs::new(topology, up, down), tables)
            }
            MetricArcs::Search(arcs) => self.by_parts(*arcs, tables),
        })
    }

    /// The candidates by a sweep of the whole network.
    fn without_tables(&self) -> Vec<ViaCandidate> {
        let Self {
            g, metric, costs, ..
        } = *self;
        let distance = metric.both_to_all(self.source, self.target);
        let at = |rank: u32| distance[rank as usize];
        let total = f64::from(at(metric.rank(self.target))[0]);
        if !total.is_finite() || total <= 0.0 {
            return Vec::new();
        }
        let bound = (self.max_ratio * total) as f32;
        let edge_out = |tail: u32| {
            let at_tail = at(tail);
            if at_tail[0] + at_tail[1] > bound {
                return None;
            }
            let node = metric.node(tail) as usize;
            (g.first_out[node]..g.first_out[node + 1]).find_map(|edge| {
                let head = metric.rank(g.edge_target[edge as usize]);
                let found = head != tail && costs.on_plateau(edge, at_tail, at(head), bound);
                found.then_some((tail, edge, head))
            })
        };
        let plateaus = (0..metric.node_count() as u32)
            .into_par_iter()
            .with_min_len(SCAN_NODES)
            .filter_map(edge_out)
            .collect::<Vec<_>>();
        plateau_chains(&plateaus, at, self.min_plateau * total, self.excluded)
    }

    /// The candidates by sweeping only the parts of the network that can
    /// have one.
    fn by_parts(&self, arcs: impl Arcs, tables: &Tables) -> Vec<ViaCandidate> {
        let Self { g, metric, .. } = *self;
        let Tables {
            parts,
            limits,
            turned,
        } = tables;
        // Forward: up the arcs low → high (`up`), then down along high → low
        // (`down`). Backward the other way round.
        let (mut from_source, mut to_target) = (Vec::new(), Vec::new());
        metric.search_up(self.source, false, &mut from_source);
        metric.search_up(self.target, true, &mut to_target);
        let Some(total) = shortest_through(&from_source, &to_target) else {
            return Vec::new();
        };
        let [source, target] = [self.source, self.target].map(|node| metric.rank(node));
        let mut trees = Trees {
            g,
            metric,
            costs: EdgeCosts {
                turned: turned.as_ref(),
                ..self.costs
            },
            arcs,
            parts,
            bound: (self.max_ratio.max(1.0) * total * (1.0 + BOUND_SLACK)) as f32,
            distance: parts
                .pooled()
                .unwrap_or_else(|| Pair::unreached(metric.node_count())),
            ends: [source, target].map(|rank| parts.place(rank)),
            blocks: vec![State::Open; parts.blocks.len()],
            cells_settled: vec![false; parts.cells.len()],
            swept: Vec::new(),
        };
        for (side, search) in [&from_source, &to_target].into_iter().enumerate() {
            for (x, d) in search {
                let distance = &trees.distance[*x as usize];
                let mut pair = distance.get();
                pair[side] = *d as f32;
                distance.set(pair);
            }
        }
        let grid = Grid::new((self.min_plateau * total * (1.0 - BOUND_SLACK)) as f32);
        let crossings = trees.sweep_crossings(limits, grid);
        // The sweep's own sum, which the nodes' are compared with.
        let total = f64::from(trees.at(target)[0]);
        let mut search = PlateauSearch {
            bound: (self.max_ratio * total) as f32,
            trees,
        };
        let plateaus = search.follow(&crossings, grid);
        let shortest = self.min_plateau * total;
        plateau_chains(
            &plateaus,
            |rank| search.trees.at(rank),
            shortest,
            self.excluded,
        )
    }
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

/// The costs a metric was customized from, by edge.
#[derive(Clone, Copy)]
struct EdgeCosts<'a> {
    g: &'a Sections<'a>,
    costs: MetricCosts<'a>,
    /// Whether the metric counts turn floors on top of `costs`.
    floors: bool,
    /// The edges with a turn floor above zero, where [`Tables`] list them.
    turned: Option<&'a Bits>,
}

impl<'a> EdgeCosts<'a> {
    fn new(g: &'a Sections<'a>, metric: &CchMetric, costs: MetricCosts<'a>) -> Self {
        Self {
            g,
            costs,
            floors: metric.floors,
            turned: None,
        }
    }

    #[inline]
    fn is_usable(self, edge: u32) -> bool {
        self.costs.cost(edge).is_finite()
    }

    /// Every edge's weight in the metric, and the edges whose turn floor is
    /// above zero, if it counts them.
    fn weights(self) -> (Cow<'a, [f32]>, Option<Bits>) {
        let costs = self.costs.all();
        if !self.floors {
            return (costs, None);
        }
        let floors = turn_cost::turn_floors(self.g);
        let mut turned = Bits::new(floors.len());
        for (edge, _) in floors.iter().enumerate().filter(|(_, floor)| **floor > 0.0) {
            turned.insert(edge);
        }
        let weights = turn_cost::with_floors(&costs, &floors);
        (weights.into(), Some(turned))
    }

    /// The turn floor of `edge`: a look at every turn around it, unless it is
    /// known to have none.
    #[inline]
    fn floor(self, edge: u32) -> f32 {
        match self.turned {
            Some(turned) if !turned.contains(edge as usize) => 0.0,
            _ => turn_cost::turn_floor(self.g, edge),
        }
    }

    /// Whether `edge`, between nodes at these distances, is on both trees.
    #[inline]
    fn on_both_trees(self, edge: u32, [from_u, to_u]: [f32; 2], [from_w, to_w]: [f32; 2]) -> bool {
        let cost = self.costs.cost(edge);
        let (ahead, behind) = (from_u + cost - from_w, to_w + cost - to_u);
        let (from_tolerance, to_tolerance) = (tree_tolerance(from_w), tree_tolerance(to_u));
        if !self.floors {
            return ahead.abs() <= from_tolerance && behind.abs() <= to_tolerance;
        }
        // The turn floor has to make up for both differences: they are
        // negative and equal, as few are off the trees. Both are looked at
        // against their own tolerance too: an unreached node's is infinite.
        let tolerance = from_tolerance + to_tolerance;
        ahead <= from_tolerance
            && behind <= to_tolerance
            && (ahead - behind).abs() <= tolerance
            && {
                let cost = turn_cost::add_floor(cost, self.floor(edge));
                (from_u + cost - from_w).abs() <= from_tolerance
                    && (to_w + cost - to_u).abs() <= to_tolerance
            }
    }

    /// Whether `edge`, between nodes at these distances, is on both trees and
    /// within the cost `bound`.
    #[inline]
    fn on_plateau(self, edge: u32, at_tail: [f32; 2], at_head: [f32; 2], bound: f32) -> bool {
        let inside = |[from, to]: [f32; 2]| from + to <= bound;
        inside(at_tail) && inside(at_head) && self.on_both_trees(edge, at_tail, at_head)
    }
}

/// The arcs of a metric, up the ranks.
trait Arcs: Copy + Sync {
    /// Calls `each` with every arc up from rank `x`, by the higher rank: that
    /// rank, and the weights up and down.
    fn each(self, x: u32, each: impl FnMut(u32, f32, f32));
}

/// A topology's arcs. Slices of their own, as the arrays look up where they
/// are held each time they are read.
#[derive(Clone, Copy)]
struct TopologyArcs<'a> {
    first_up: &'a [u64],
    up_head: &'a [u32],
    up: &'a [f32],
    down: &'a [f32],
}

impl<'a> TopologyArcs<'a> {
    fn new(topology: &'a CchTopology, up: &'a [f32], down: &'a [f32]) -> Self {
        Self {
            first_up: &topology.first_up,
            up_head: &topology.up_head,
            up,
            down,
        }
    }
}

impl Arcs for TopologyArcs<'_> {
    #[inline(always)]
    fn each(self, x: u32, mut each: impl FnMut(u32, f32, f32)) {
        let arcs = self.first_up[x as usize] as usize..self.first_up[x as usize + 1] as usize;
        for ((y, up), down) in self.up_head[arcs.clone()]
            .iter()
            .zip(&self.up[arcs.clone()])
            .zip(&self.down[arcs])
        {
            each(*y, *up, *down);
        }
    }
}

impl Arcs for SearchArcs<'_> {
    #[inline(always)]
    fn each(self, x: u32, each: impl FnMut(u32, f32, f32)) {
        self.for_each_both(x, each);
    }
}

/// The usable edges between ranks that `arcs` join only by a detour no
/// longer: (lower rank, higher rank), ascending.
fn edges_without_arc(
    g: &Sections<'_>,
    metric: &CchMetric,
    arcs: impl Arcs,
    costs: EdgeCosts<'_>,
) -> Vec<(u32, u32)> {
    let mut loose = (0..g.node_count as u32)
        .into_par_iter()
        .flat_map_iter(|rank| {
            let node = metric.node(rank) as usize;
            (g.first_out[node]..g.first_out[node + 1])
                .filter(|edge| costs.is_usable(*edge))
                .map(move |edge| {
                    let head = metric.rank(g.edge_target[edge as usize]);
                    (rank.min(head), rank.max(head))
                })
        })
        .filter(|(low, high)| {
            let mut joined = low == high;
            arcs.each(*low, |y, _, _| joined |= y == *high);
            !joined
        })
        .collect::<Vec<_>>();
    loose.par_sort_unstable();
    loose.dedup();
    loose
}

/// By rank, its parent ([`NO_NODE`]: none) in a forest where all `arcs` and
/// `loose` edges lead up to an ancestor, each as low as can be: the
/// elimination tree of them (Liu's algorithm).
fn elimination_tree(arcs: SearchArcs<'_>, loose: &[(u32, u32)]) -> Vec<u32> {
    let n = arcs.node_count();
    // The arcs again, by their higher rank.
    let mut starts = vec![0u32; n + 1];
    for x in 0..n as u32 {
        arcs.each(x, |y, _, _| starts[y as usize] += 1);
    }
    for (_, high) in loose {
        starts[*high as usize] += 1;
    }
    let mut count = 0;
    for start in &mut starts {
        count += *start;
        *start = count;
    }
    let mut lower = vec![0u32; count as usize];
    let mut put = |low: u32, high: u32| {
        let at = &mut starts[high as usize];
        *at -= 1;
        lower[*at as usize] = low;
    };
    for x in 0..n as u32 {
        arcs.each(x, |y, _, _| put(x, y));
    }
    for (low, high) in loose {
        put(*low, *high);
    }
    let mut parent = vec![NO_NODE; n];
    // Shortcuts up the tree so far.
    let mut above = vec![NO_NODE; n];
    for x in 0..n as u32 {
        for low in &lower[starts[x as usize] as usize..starts[x as usize + 1] as usize] {
            let mut at = *low;
            while above[at as usize] != x {
                let next = std::mem::replace(&mut above[at as usize], x);
                if next == NO_NODE {
                    parent[at as usize] = x;
                    break;
                }
                at = next;
            }
        }
    }
    parent
}

/// What the plateau search reads of a metric besides its arcs.
pub(super) struct Tables {
    parts: Parts,
    limits: Limits,
    /// The edges whose turn floor is above zero, if the metric counts them.
    turned: Option<Bits>,
}

impl Tables {
    fn new(g: &Sections<'_>, metric: &CchMetric, costs: EdgeCosts<'_>) -> Self {
        let (weights, turned) = costs.weights();
        let (parts, limits) = match &metric.arcs {
            MetricArcs::Topology { topology, up, down } => {
                let arcs = TopologyArcs::new(topology, up, down);
                let parent = (0..topology.node_count()).map(|x| topology.parent(x));
                let parts = Parts::new(arcs, &parent.collect::<Vec<_>>(), &[]);
                let limits = Limits::new(g, metric, arcs, &parts, &weights);
                (parts, limits)
            }
            MetricArcs::Search(arcs) => {
                let loose = edges_without_arc(g, metric, *arcs, costs);
                let parts = Parts::new(*arcs, &elimination_tree(*arcs, &loose), &loose);
                let limits = Limits::new(g, metric, *arcs, &parts, &weights);
                (parts, limits)
            }
        };
        Self {
            parts,
            limits,
            turned,
        }
    }

    pub(super) fn heap_bytes(&self) -> usize {
        let turned = self.turned.as_ref().map_or(0, Bits::heap_bytes);
        self.parts.heap_bytes() + self.limits.heap_bytes() + turned
    }
}

/// A network cut into blocks and cells.
struct Parts {
    /// The nodes in no block: ranks, ascending.
    top: Vec<u32>,
    blocks: Vec<Block>,
    /// The cells, block by block.
    cells: Vec<Part>,
    /// The blocks' nodes in no cell, then the cells' nodes, one part's after
    /// the other: ranks, ascending.
    nodes: Vec<u32>,
    /// The nodes outside of each part that an arc or an edge leads up to from
    /// inside, one part's after the other: ranks, ascending.
    entries: Vec<u32>,
    /// By rank, its cell, or the number of cells plus its block's index, or
    /// [`NO_NODE`] in none.
    part_of: Vec<u32>,
    /// The highest ranks of the largest elimination tree, most nodes'
    /// ancestors: the first to try for a node that reaches most others.
    hubs: Vec<u32>,
    /// Distances by rank, all [`UNREACHED`], for the next queries.
    distances: Mutex<Vec<Vec<Pair>>>,
}

/// An elimination subtree, or small whole trees together, or what of a block
/// is in no cell.
struct Part {
    /// Its nodes, in [`Parts::nodes`].
    nodes: Range<u32>,
    /// In [`Parts::entries`].
    entries: Range<u32>,
}

/// Its own nodes are those in no cell; its entries are the whole block's.
struct Block {
    own: Part,
    /// Its cells, in [`Parts::cells`].
    cells: Range<u32>,
}

/// The largest subtrees of at most `most` nodes: how many, and per rank the
/// index of its own ([`NO_NODE`]: in none). Whole trees share one while they
/// fit and are in the same of the `larger` subtrees: a stored metric's arcs
/// leave every node its profile can't use a tree of its own.
fn subtrees(parent: &[u32], size: &[u32], most: u32, larger: Option<&[u32]>) -> (u32, Vec<u32>) {
    let mut count = 0;
    let mut of = vec![NO_NODE; size.len()];
    // The one whole trees go into, which larger one it is in, and its size.
    let mut open = (NO_NODE, NO_NODE, most);
    for x in (0..size.len()).rev() {
        if size[x] > most {
            continue;
        }
        let parent = parent[x];
        if parent != NO_NODE && size[parent as usize] <= most {
            of[x] = of[parent as usize];
            continue;
        }
        if parent == NO_NODE {
            let within = larger.map_or(0, |of| of[x]);
            let (index, open_within, filled) = &mut open;
            if *open_within == within && *filled + size[x] <= most {
                *filled += size[x];
                of[x] = *index;
                continue;
            }
            open = (count, within, size[x]);
        }
        of[x] = count;
        count += 1;
    }
    (count, of)
}

impl Parts {
    /// The subtrees of the forest `parent` (by rank), in which all `arcs` and
    /// the `loose` edges, sorted by their lower rank, lead up to an ancestor.
    fn new(arcs: impl Arcs, parent: &[u32], loose: &[(u32, u32)]) -> Self {
        let n = parent.len();
        // Per rank, its subtree's size.
        let mut size = vec![1u32; n];
        for x in 0..n {
            if parent[x] != NO_NODE {
                size[parent[x] as usize] += size[x];
            }
        }
        let is_root = |x: &usize| parent[*x] == NO_NODE;
        let largest = (0..n).filter(is_root).max_by_key(|x| size[*x]);
        let in_largest = |x: &usize| {
            let mut x = *x;
            while !is_root(&x) {
                x = parent[x] as usize;
            }
            Some(x) == largest
        };
        let hubs = (0..n)
            .rev()
            .filter(in_largest)
            .take(HUB_ATTEMPTS)
            .map(|x| x as u32)
            .collect();

        let (block_count, block_of) = subtrees(parent, &size, BLOCK_NODES, None);
        let (cell_count, cell_of) = subtrees(parent, &size, CELL_NODES, Some(&block_of));
        let (block_count, cell_count) = (block_count as usize, cell_count as usize);
        // Number the cells block by block.
        let mut in_block = vec![NO_NODE; cell_count];
        for (cell, block) in cell_of.iter().zip(&block_of) {
            if let Some(of) = in_block.get_mut(*cell as usize) {
                *of = *block;
            }
        }
        let mut order = (0..cell_count as u32).collect::<Vec<_>>();
        order.sort_by_key(|cell| in_block[*cell as usize]);
        let mut number = vec![0u32; cell_count];
        let mut cells_in = vec![0u32; block_count];
        for (at, cell) in order.iter().enumerate() {
            number[*cell as usize] = at as u32;
            cells_in[in_block[*cell as usize] as usize] += 1;
        }
        let mut top = Vec::new();
        let mut part_of = cell_of;
        let mut nodes_in = vec![0u32; cell_count + block_count];
        for x in 0..n {
            let part = match (block_of[x], part_of[x]) {
                (NO_NODE, _) => {
                    top.push(x as u32);
                    continue;
                }
                (block, NO_NODE) => cell_count as u32 + block,
                (_, cell) => number[cell as usize],
            };
            part_of[x] = part;
            nodes_in[part as usize] += 1;
        }
        let mut nodes = vec![0u32; n - top.len()];
        let mut end = 0;
        let mut next = nodes_in
            .iter()
            .map(|nodes| {
                end += nodes;
                end - nodes
            })
            .collect::<Vec<_>>();
        let starts = next.clone();
        for (x, part) in part_of.iter().enumerate() {
            if let Some(next) = next.get_mut(*part as usize) {
                nodes[*next as usize] = x as u32;
                *next += 1;
            }
        }
        let nodes_of = |part: usize| starts[part]..next[part];

        // The entries of the cells, then the blocks' from their cells' and
        // their own nodes'.
        let entries_of = |part: usize, entries: &mut Vec<u32>, outside: &dyn Fn(&u32) -> bool| {
            let range = nodes_of(part);
            for x in &nodes[range.start as usize..range.end as usize] {
                arcs.each(*x, |y, _, _| entries.push(y));
                let first = loose.partition_point(|(low, _)| low < x);
                let own = loose[first..].iter().take_while(|(low, _)| low == x);
                entries.extend(own.map(|(_, high)| high));
            }
            entries.retain(outside);
            entries.sort_unstable();
            entries.dedup();
        };
        let cell_entries = (0..cell_count)
            .into_par_iter()
            .map(|cell| {
                let mut entries = Vec::new();
                entries_of(cell, &mut entries, &|y| part_of[*y as usize] != cell as u32);
                entries.into_boxed_slice()
            })
            .collect::<Vec<_>>();
        let mut end = 0;
        let cells_of = cells_in
            .iter()
            .map(|cells| {
                end += cells;
                end - cells..end
            })
            .collect::<Vec<_>>();
        let block_entries = (0..block_count)
            .into_par_iter()
            .map(|block| {
                let cells = cells_of[block].start as usize..cells_of[block].end as usize;
                let mut entries = cell_entries[cells].concat();
                entries_of(cell_count + block, &mut entries, &|y| {
                    block_of[*y as usize] != block as u32
                });
                entries.into_boxed_slice()
            })
            .collect::<Vec<_>>();
        let mut entries = Vec::new();
        let mut part = |part: usize, own: &[u32]| {
            let start = entries.len() as u32;
            entries.extend_from_slice(own);
            Part {
                nodes: nodes_of(part),
                entries: start..entries.len() as u32,
            }
        };
        let cells = (cell_entries.iter().enumerate())
            .map(|(cell, entries)| part(cell, entries))
            .collect::<Vec<_>>();
        let blocks = (block_entries.iter().zip(cells_of).enumerate())
            .map(|(block, (entries, cells))| Block {
                own: part(cell_count + block, entries),
                cells,
            })
            .collect();
        Self {
            top,
            blocks,
            cells,
            nodes,
            entries,
            part_of,
            hubs,
            distances: Mutex::default(),
        }
    }

    fn nodes_of(&self, part: &Part) -> &[u32] {
        &self.nodes[part.nodes.start as usize..part.nodes.end as usize]
    }

    fn entries_of(&self, part: &Part) -> &[u32] {
        &self.entries[part.entries.start as usize..part.entries.end as usize]
    }

    /// The block and the cell rank `rank` is in, if any.
    fn place(&self, rank: u32) -> Place {
        let part = self.part_of[rank as usize];
        if part == NO_NODE {
            return Place::default();
        }
        if let Some(block) = (part as usize).checked_sub(self.cells.len()) {
            return Place {
                block: Some(block),
                cell: None,
            };
        }
        let block = self.blocks.partition_point(|block| block.cells.end <= part);
        Place {
            block: Some(block),
            cell: Some(part as usize),
        }
    }

    fn pooled(&self) -> Option<Vec<Pair>> {
        self.distances
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop()
    }

    fn heap_bytes(&self) -> usize {
        let distances = self
            .distances
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|distance| distance.capacity() * size_of::<Pair>())
            .sum::<usize>();
        (self.top.capacity()
            + self.nodes.capacity()
            + self.entries.capacity()
            + self.part_of.capacity())
            * size_of::<u32>()
            + self.blocks.capacity() * size_of::<Block>()
            + self.cells.capacity() * size_of::<Part>()
            + distances
    }
}

/// Where a node is in [`Parts`].
#[derive(Clone, Copy, Default)]
struct Place {
    block: Option<usize>,
    cell: Option<usize>,
}

/// How far a metric's distances from a source can go on from a node, for
/// every source.
struct Limits {
    /// By rank, the weight of the costliest edge out of it to a higher one,
    /// rounded up: the upper half of an `f32`.
    costliest_out: Vec<u16>,
    /// The same of the edges into it from a higher one.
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
        metric: &CchMetric,
        arcs: impl Arcs,
        parts: &Parts,
        weights: &[f32],
    ) -> Self {
        // The costliest of the edges between `rank` and higher ones, by the
        // node at the other end.
        let costliest = |rank: u32, edges: &mut dyn Iterator<Item = (u32, u32)>| {
            let cost = edges
                .filter(|(_, other)| metric.rank(*other) > rank)
                .map(|(edge, _)| weights[edge as usize])
                .filter(|cost| cost.is_finite())
                .fold(0.0, f32::max);
            (cost.to_bits().saturating_add(0xffff) >> 16) as u16
        };
        let (costliest_out, costliest_in) = (0..metric.node_count() as u32)
            .into_par_iter()
            .map(|rank| {
                let node = metric.node(rank) as usize;
                let out = g.first_out[node]..g.first_out[node + 1];
                let mut out = out.map(|edge| (edge, g.edge_target[edge as usize]));
                (
                    costliest(rank, &mut out),
                    costliest(rank, &mut g.in_edges(node)),
                )
            })
            .unzip();
        let reachable = reachable(metric, arcs, &parts.hubs);
        // How far the farthest of the part's nodes is from the entries.
        // Leaves the nodes' distances in `distance`.
        let depth_of = |part: &Part, distance: &mut Vec<f32>| {
            let nodes = parts.nodes_of(part);
            distance.clear();
            distance.resize(nodes.len(), f32::INFINITY);
            let mut depth = 0.0_f32;
            for (i, x) in nodes.iter().enumerate().rev() {
                let mut least = f32::INFINITY;
                arcs.each(*x, |y, _, down| {
                    let above = match nodes.binary_search(&y) {
                        Ok(y) => distance[y],
                        Err(_) if reachable.contains(y as usize) => 0.0,
                        Err(_) => f32::INFINITY,
                    };
                    least = least.min(above + down);
                });
                distance[i] = least;
                if least.is_finite() {
                    depth = depth.max(least);
                }
            }
            depth
        };
        let depths = parts
            .cells
            .par_iter()
            .map_init(Vec::new, |distance, cell| depth_of(cell, distance))
            .collect::<Vec<_>>();
        let block_depth = |distance: &mut Vec<f32>, block: &Block| {
            let nodes = parts.nodes_of(&block.own);
            let mut depth = depth_of(&block.own, distance);
            for cell in block.cells.clone().map(|cell| cell as usize) {
                // As far as the farthest of its entries, and on from there.
                let farthest = parts
                    .entries_of(&parts.cells[cell])
                    .iter()
                    .filter(|y| reachable.contains(**y as usize))
                    .filter_map(|y| nodes.binary_search(y).ok())
                    .map(|y| distance[y])
                    .fold(0.0, f32::max);
                depth = depth.max(farthest + depths[cell]);
            }
            depth
        };
        let block_depths = parts
            .blocks
            .par_iter()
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

    /// At least the cost of any edge out of rank `rank` to a higher one.
    #[inline]
    fn costliest_out(&self, rank: u32) -> f32 {
        f32::from_bits(u32::from(self.costliest_out[rank as usize]) << 16)
    }

    /// At least the cost of any edge into rank `rank` from a higher one.
    #[inline]
    fn costliest_in(&self, rank: u32) -> f32 {
        f32::from_bits(u32::from(self.costliest_in[rank as usize]) << 16)
    }

    fn heap_bytes(&self) -> usize {
        (self.costliest_out.capacity() + self.costliest_in.capacity()) * size_of::<u16>()
            + self.reachable.heap_bytes()
            + (self.depths.capacity() + self.block_depths.capacity()) * size_of::<f32>()
    }
}

/// The ranks a node that reaches at least half of the network reaches: the
/// first such among the `hubs`, or the last one.
fn reachable(metric: &CchMetric, arcs: impl Arcs, hubs: &[u32]) -> Bits {
    let n = metric.node_count();
    let mut search = Vec::new();
    let mut reached = Bits::new(n);
    for hub in hubs {
        reached = Bits::new(n);
        metric.search_up(metric.node(*hub), false, &mut search);
        for (x, _) in search.iter().filter(|(_, d)| d.is_finite()) {
            reached.insert(*x as usize);
        }
        let mut count = 0;
        for x in (0..n).rev() {
            let mut reaches = reached.contains(x);
            arcs.each(x as u32, |y, _, down| {
                reaches |= down.is_finite() && reached.contains(y as usize);
            });
            if reaches {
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
    /// and higher ones, whose distances are known by then.
    #[inline]
    fn visit(&mut self, x: u32, at: [f32; 2], trees: &Trees<'_, impl Arcs>) {
        let [from, _] = at;
        if !(self.gap.start <= from && from < self.gap.end) {
            self.gap = self.grid.gap(from);
        }
        // Few nodes have an edge long enough.
        if from + self.limits.costliest_out(x) >= self.gap.reach {
            self.visit_out(x, at, trees);
        }
        if from - self.limits.costliest_in(x) <= self.gap.start + 4.0 * tree_tolerance(from) {
            self.visit_in(x, at, trees);
        }
    }

    fn visit_out(&mut self, x: u32, at: [f32; 2], trees: &Trees<'_, impl Arcs>) {
        let crosses = |(edge, head): (u32, u32)| {
            let at_head = trees.distance[head as usize].get();
            head > x && at_head[0] >= self.gap.reach && trees.costs.on_both_trees(edge, at, at_head)
        };
        if trees.edges_out(x).any(crosses) {
            self.tails.push(x);
        }
    }

    fn visit_in(&mut self, x: u32, at: [f32; 2], trees: &Trees<'_, impl Arcs>) {
        for (edge, tail) in trees.edges_in(x) {
            let at_tail = trees.distance[tail as usize].get();
            if tail > x
                && at[0] >= self.grid.gap(at_tail[0]).reach
                && trees.costs.on_both_trees(edge, at_tail, at)
            {
                self.tails.push(tail);
            }
        }
    }
}

/// What the sweep did with a part.
#[derive(Clone, Copy, PartialEq)]
enum State {
    /// It has no route within the bound.
    Past,
    /// No edge in it crosses the grid: it is swept if a plateau leads there.
    Open,
    /// Swept, but for the cells of a block, which are parts of their own.
    Swept,
}

/// The shortest-path trees from a source and to a target, within a cost
/// bound: PHAST for both at once, the search up from each end, then a sweep
/// down the ranks, the top nodes first and the blocks
/// and cells as they are needed.
struct Trees<'t, A> {
    g: &'t Sections<'t>,
    metric: &'t CchMetric,
    costs: EdgeCosts<'t>,
    arcs: A,
    parts: &'t Parts,
    bound: f32,
    /// By rank, the distances from the source and to the target:
    /// [`UNREACHED`] in the parts not swept, but for the two searches up.
    distance: Vec<Pair>,
    /// Where the source and the target are.
    ends: [Place; 2],
    blocks: Vec<State>,
    /// By cell, whether it was swept, or need not be. Means nothing in a
    /// block past the bound.
    cells_settled: Vec<bool>,
    /// The cells swept.
    swept: Vec<u32>,
}

impl<A: Arcs> Trees<'_, A> {
    /// Sweeps the top nodes, and the parts an edge can cross the `grid` in.
    /// The nodes a plateau edge across it can leave.
    fn sweep_crossings(&mut self, limits: &Limits, grid: Grid) -> Vec<u32> {
        let parts = self.parts;
        let mut crossings = Crossings::new(limits, grid);
        self.sweep(&parts.top, &mut crossings);
        // What to do with a part, `depth` deep, that an end is in or not.
        let state = |part: &Part, depth: f32, has_end: bool| {
            let entries = parts.entries_of(part);
            if has_end {
                State::Swept
            } else if self.is_past(entries) {
                State::Past
            } else if self.is_between(entries, limits, depth, grid) {
                State::Open
            } else {
                State::Swept
            }
        };
        // One task per thread, which take the blocks in turn: with a task for
        // each block, a thread that waits for the last ones would find others'
        // work far more often, and this query wait for all of that.
        let next = AtomicUsize::new(0);
        let sweep_blocks = |_: usize| {
            let mut crossings = Crossings::new(limits, grid);
            let (mut block_states, mut cell_states) = (Vec::new(), Vec::new());
            loop {
                let index = next.fetch_add(1, Ordering::Relaxed);
                let Some(block) = parts.blocks.get(index) else {
                    return (block_states, cell_states, crossings.tails);
                };
                let has_end = self.ends.iter().any(|end| end.block == Some(index));
                let block_state = state(&block.own, limits.block_depths[index], has_end);
                block_states.push((index, block_state));
                if block_state != State::Swept {
                    continue;
                }
                self.sweep(parts.nodes_of(&block.own), &mut crossings);
                for index in block.cells.clone().map(|cell| cell as usize) {
                    let cell = &parts.cells[index];
                    let has_end = self.ends.iter().any(|end| end.cell == Some(index));
                    let cell_state = state(cell, limits.depths[index], has_end);
                    cell_states.push((index, cell_state));
                    if cell_state == State::Swept {
                        self.sweep(parts.nodes_of(cell), &mut crossings);
                    }
                }
            }
        };
        let swept = (0..rayon::current_num_threads())
            .into_par_iter()
            .with_max_len(1)
            .map(sweep_blocks)
            .collect::<Vec<_>>();
        let mut tails = crossings.tails;
        for (block_states, cell_states, crossings) in swept {
            for (block, state) in block_states {
                self.blocks[block] = state;
            }
            for (cell, state) in cell_states {
                if state == State::Swept {
                    self.swept.push(cell as u32);
                }
                self.cells_settled[cell] = state != State::Open;
            }
            tails.extend(crossings);
        }
        tails
    }

    /// Settles the ranks `nodes`, the highest first, and lists the plateau
    /// edges across the grid between them and the ones above them.
    #[inline]
    fn sweep(&self, nodes: &[u32], crossings: &mut Crossings<'_>) {
        for x in nodes.iter().rev() {
            let at = self.settle(*x);
            if at[0] + at[1] <= self.bound {
                crossings.visit(*x, at, self);
            }
        }
    }

    /// Lowers the distances of rank `x` to those through its arcs up, and
    /// returns them.
    #[inline(always)]
    fn settle(&self, x: u32) -> [f32; 2] {
        let [mut from, mut to] = self.distance[x as usize].get();
        // Not `f32::min`, which also sees to NaN: that costs more than the
        // rest of it.
        self.arcs.each(x, |y, up, down| {
            let [from_y, to_y] = self.distance[y as usize].get();
            let (by_from, by_to) = (from_y + down, to_y + up);
            from = if by_from < from { by_from } else { from };
            to = if by_to < to { by_to } else { to };
        });
        self.distance[x as usize].set([from, to]);
        [from, to]
    }

    /// The usable edges out of rank `rank`: (edge, rank of its head).
    #[inline]
    fn edges_out(&self, rank: u32) -> impl Iterator<Item = (u32, u32)> + use<'_, A> {
        let node = self.metric.node(rank) as usize;
        (self.g.first_out[node]..self.g.first_out[node + 1])
            .map(|edge| (edge, self.metric.rank(self.g.edge_target[edge as usize])))
            .filter(move |(edge, head)| *head != rank && self.costs.is_usable(*edge))
    }

    /// The edges into rank `rank`: (edge, rank of its tail).
    #[inline]
    fn edges_in(&self, rank: u32) -> impl Iterator<Item = (u32, u32)> + use<'_, A> {
        let edges = self.g.in_edges(self.metric.node(rank) as usize);
        edges
            .into_iter()
            .map(|(edge, tail)| (edge, self.metric.rank(tail)))
    }

    /// Whether a part without an end is past the bound: all of its `entries`
    /// are.
    fn is_past(&self, entries: &[u32]) -> bool {
        entries.iter().all(|y| {
            let [from, to] = self.distance[*y as usize].get();
            from + to > self.bound
        })
    }

    /// Whether all distances from the source in a part without an end, with
    /// these `entries` and `depth` deep, are in one gap of the `grid`. False
    /// if they may not be.
    fn is_between(&self, entries: &[u32], limits: &Limits, depth: f32, grid: Grid) -> bool {
        let (mut nearest, mut farthest) = (f32::INFINITY, 0.0_f32);
        for y in entries {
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
        let parts = self.parts;
        let Place { block, cell } = parts.place(rank);
        let Some(block) = block else { return };
        match self.blocks[block] {
            State::Past => return,
            State::Open => {
                self.blocks[block] = State::Swept;
                for x in parts.nodes_of(&parts.blocks[block].own).iter().rev() {
                    self.settle(*x);
                }
            }
            State::Swept => {}
        }
        let Some(cell) = cell else { return };
        if std::mem::replace(&mut self.cells_settled[cell], true) {
            return;
        }
        for x in parts.nodes_of(&parts.cells[cell]).iter().rev() {
            self.settle(*x);
        }
        self.swept.push(cell as u32);
    }
}

impl<A> Drop for Trees<'_, A> {
    fn drop(&mut self) {
        let distance = std::mem::take(&mut self.distance);
        let parts = self.parts;
        let blocks = parts.blocks.iter().zip(&self.blocks);
        let blocks = blocks
            .filter(|(_, state)| **state == State::Swept)
            .flat_map(|(block, _)| parts.nodes_of(&block.own));
        let swept = self.swept.iter();
        let swept = swept.flat_map(|cell| parts.nodes_of(&parts.cells[*cell as usize]));
        for rank in parts.top.iter().chain(blocks).chain(swept) {
            distance[*rank as usize].set(UNREACHED);
        }
        let mut pool = parts
            .distances
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if pool.len() < pooled_search_states().max(KEPT_DISTANCES) {
            pool.push(distance);
        }
    }
}

/// The plateau edges between two nodes: edges on both of their `trees`, at
/// most one out of each node (its first), between nodes within the cost
/// `bound`.
struct PlateauSearch<'a, A> {
    trees: Trees<'a, A>,
    bound: f32,
}

/// (Rank of the tail, edge, rank of the head).
type PlateauEdge = (u32, u32, u32);

impl<A: Arcs> PlateauSearch<'_, A> {
    /// The plateau edge out of rank `tail`, and the rank of its head.
    fn edge_out(&mut self, tail: u32) -> Option<(u32, u32)> {
        let at_tail = self.trees.at(tail);
        let node = self.trees.metric.node(tail) as usize;
        let (g, metric, costs) = (self.trees.g, self.trees.metric, self.trees.costs);
        (g.first_out[node]..g.first_out[node + 1]).find_map(|edge| {
            let head = metric.rank(g.edge_target[edge as usize]);
            if head == tail || !costs.is_usable(edge) {
                return None;
            }
            let at_head = self.trees.at(head);
            costs
                .on_plateau(edge, at_tail, at_head, self.bound)
                .then_some((edge, head))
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
                let (g, metric, costs) = (self.trees.g, self.trees.metric, self.trees.costs);
                for (edge, tail) in g.in_edges(metric.node(rank) as usize) {
                    let tail = metric.rank(tail);
                    let at_tail = self.trees.at(tail);
                    if !followed.contains(&tail)
                        && costs.on_plateau(edge, at_tail, at_head, self.bound)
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
    mut at: impl FnMut(u32) -> [f32; 2],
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
        let [from_start, to_start] = at(*start);
        chain.clear();
        let (mut last, mut from_last) = (*start, from_start);
        while let Some((edge, head)) = next.get(&last) {
            let [from_head, _] = at(*head);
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
