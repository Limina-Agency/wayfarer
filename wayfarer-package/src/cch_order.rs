//! The node order of CCH potentials (see the engine's `package::cch`): the
//! node-level graph loses its nodes of degree ≤ 2 first, iteratively (chains
//! and trees, each eliminated node adds at most one arc); the core left is
//! ordered by nested dissection with inertial flow (4 directions, 25 %
//! sources and sinks, unit-capacity max flow, node separator from
//! the smaller side of the cut edges' endpoints), down to cells of
//! 64 nodes ordered by minimum degree. Ties break on node ids and
//! coordinates are integers, so the order is the same on every platform: the
//! compiler stores it (`Section::CchRank`).
//!
//! The separator depends only on the cell and its sources and sinks, not on
//! how the max flow is found: the nodes the sources reach in the residual
//! graph of *any* maximum flow are the same set (the minimal min cut). So
//! the flow starts from disjoint paths a quick search finds and goes on in
//! rounds of depth-first searches guided by the distance from the sources,
//! each of which finds many augmenting paths where a phase of Dinic finds
//! about one on these graphs (`InertialFlow`). The disjoint paths also bound
//! the separator from below, which spares most cells the flow in one or two
//! of the directions (`separator`).

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use rayon::prelude::*;

use crate::edges::EdgeTargets;

const NO_NODE: u32 = u32::MAX;
/// Cells of at most this many nodes are ordered by minimum degree (bitsets).
const LEAF_CELL: usize = 64;
/// Cells of at least this many nodes are cut along all directions at once.
const PARALLEL_CELL: usize = 50_000;
/// Cells of fewer nodes than this are dissected on one thread.
const SERIAL_CELL: usize = 4_096;
/// Nodes one task handles where a pass over all of the core is split.
const CHUNK: usize = 1 << 16;
/// Cells of at least this many nodes ask whether to stop first.
const STOP_CHECK_CELL: usize = 4_096;

/// Undirected simple node graph in CSR form (both directions listed).
pub struct NodeGraph {
    first: Vec<u32>,
    head: Vec<u32>,
}

impl NodeGraph {
    /// The node graph of a directed CSR graph (`first_out`, `edge_target`):
    /// one undirected arc per node pair an edge joins, loops left out.
    pub fn new<'a>(first_out: &[u32], edge_target: impl Into<EdgeTargets<'a>>) -> Self {
        let edge_target = edge_target.into();
        let n = first_out.len().saturating_sub(1);
        let mut pairs = Vec::with_capacity(edge_target.len());
        for u in 0..n {
            for e in first_out[u]..first_out[u + 1] {
                let v = edge_target.get(e as usize);
                if v as usize != u {
                    let (a, b) = if (u as u32) < v {
                        (u as u32, v)
                    } else {
                        (v, u as u32)
                    };
                    pairs.push((a, b));
                }
            }
        }
        Self::from_pairs(n, pairs)
    }

    /// The graph of `n` nodes joined by `pairs` (`(a, b)` with `a < b`, in
    /// any order, repeats allowed).
    pub fn from_pairs(n: usize, mut pairs: Vec<(u32, u32)>) -> Self {
        pairs.par_sort_unstable();
        pairs.dedup();
        let mut degree = vec![0u32; n + 1];
        for (a, b) in &pairs {
            degree[*a as usize] += 1;
            degree[*b as usize] += 1;
        }
        let mut first = vec![0u32; n + 1];
        for i in 0..n {
            first[i + 1] = first[i] + degree[i];
        }
        let mut fill = first.clone();
        let mut head = vec![0u32; first[n] as usize];
        for (a, b) in &pairs {
            head[fill[*a as usize] as usize] = *b;
            fill[*a as usize] += 1;
            head[fill[*b as usize] as usize] = *a;
            fill[*b as usize] += 1;
        }
        // Sorted neighbour lists.
        for i in 0..n {
            head[first[i] as usize..first[i + 1] as usize].sort_unstable();
        }
        Self { first, head }
    }

    pub fn node_count(&self) -> usize {
        self.first.len().saturating_sub(1)
    }

    /// Undirected arcs (each counted once).
    pub fn arc_count(&self) -> usize {
        self.head.len() / 2
    }

    /// `node`'s neighbours, ascending.
    pub fn neighbours(&self, node: u32) -> &[u32] {
        &self.head[self.first[node as usize] as usize..self.first[node as usize + 1] as usize]
    }
}

/// Shared state of the nested dissection.
struct Dissection<'a> {
    top_separator: AtomicU32,
    /// Cells left whole ([`cell_major_order_down_to`]).
    whole: Option<WholeCells>,
    /// Asked before each cell of [`STOP_CHECK_CELL`] nodes or more; once it
    /// returns true the dissection gives up.
    stop: &'a (dyn Fn() -> bool + Sync),
    stopped: AtomicBool,
}

/// Which cells a dissection leaves whole: those weighing at most `up_to`.
struct WholeCells {
    /// Per core node, its weight and that of the nodes of degree ≤ 2 whose
    /// place in the tree it decides. The ones between two core nodes count
    /// at both, so a cell's sum is never below what the cell ends up with.
    weight: Vec<u64>,
    up_to: u64,
}

impl WholeCells {
    fn new(
        node_weight: &dyn Fn(u32) -> u64,
        up_to: u64,
        node_count: usize,
        chains: &[u32],
        chain_neighbours: &[[u32; 2]],
    ) -> Self {
        let mut weight: Vec<u64> = (0..node_count as u32).map(node_weight).collect();
        let mut chain = vec![false; node_count];
        for node in chains {
            chain[*node as usize] = true;
        }
        // In elimination order: a node's neighbours then are core nodes or
        // eliminated later. Nodes of degree ≤ 2 joined to each other all go
        // to one cell, so each hands its weight on to a later one, and the
        // last to the one or two core nodes they lie between.
        for (node, neighbours) in chains.iter().zip(chain_neighbours) {
            let carried = std::mem::take(&mut weight[*node as usize]);
            let later = |at: &&u32| **at != NO_NODE && chain[**at as usize];
            match neighbours.iter().find(later) {
                Some(next) => weight[*next as usize] += carried,
                None => {
                    for end in neighbours.iter().filter(|at| **at != NO_NODE) {
                        weight[*end as usize] += carried;
                    }
                }
            }
        }
        Self { weight, up_to }
    }

    fn holds(&self, nodes: &[u32]) -> bool {
        let mut left = self.up_to;
        nodes.iter().all(|node| {
            let rest = left.checked_sub(self.weight[*node as usize]);
            left = rest.unwrap_or(0);
            rest.is_some()
        })
    }
}

/// A cell of the nested dissection: its subcells (the parts its separator
/// leaves, or its connected components) and its separator, in order (a leaf
/// cell's nodes in minimum-degree order).
#[derive(Default)]
struct Cell {
    children: Vec<Cell>,
    separator: Vec<u32>,
}

impl Cell {
    /// The cell's order: its children's, then its separator.
    fn flatten(self, order: &mut Vec<u32>) {
        let mut stack = vec![(self, false)];
        while let Some((mut cell, expanded)) = stack.pop() {
            if expanded {
                order.extend(cell.separator);
                continue;
            }
            let children = std::mem::take(&mut cell.children);
            stack.push((cell, true));
            stack.extend(children.into_iter().rev().map(|child| (child, false)));
        }
    }
}

/// A cell of the dissection being cut: its nodes and its induced graph in
/// local indexes.
///
/// The core's nodes start along a space-filling curve and every cell keeps
/// their order, so that neighbours lie near each other in memory at every
/// level, whichever way a search goes. No result depends on it.
struct CellGraph {
    nodes: Vec<u32>,
    first: Vec<u32>,
    /// Ascending per node.
    head: Vec<u32>,
    /// Per direction, each node's place along it among the core's nodes
    /// (none in a cell of [`LEAF_CELL`] nodes or fewer).
    along: [Vec<u32>; DIRECTIONS.len()],
}

impl CellGraph {
    /// The graph of the core `nodes` (at least one) of the adjacency `heads`.
    fn core<'g>(
        mut nodes: Vec<u32>,
        heads: impl Fn(u32) -> &'g [u32] + Sync,
        node_count: usize,
        xyz_fixed: &[i32],
    ) -> Self {
        let mut at = coordinates(xyz_fixed, &nodes);
        sort_along_a_curve(&mut nodes, &mut at);
        let mut along = [const { Vec::new() }; DIRECTIONS.len()];
        let directions = along.par_iter_mut().zip(DIRECTIONS);
        directions.for_each(|(along, (dx, dy))| {
            *along = places(&nodes, |local| at[local].0 * dx + at[local].1 * dy);
        });
        drop(at);
        let mut index = vec![NO_NODE; node_count];
        let mut first = Vec::with_capacity(nodes.len() + 1);
        first.push(0u32);
        for (local, node) in nodes.iter().enumerate() {
            index[*node as usize] = local as u32;
            first.push(first[local] + heads(*node).len() as u32);
        }
        let mut head = vec![0u32; first[nodes.len()] as usize];
        // Its slices for the nodes of a chunk each.
        let mut chunks = Vec::new();
        let mut rest = &mut head[..];
        for (chunk, first) in nodes.chunks(CHUNK).zip(first.chunks(CHUNK)) {
            let len = chunk.iter().map(|node| heads(*node).len()).sum();
            let (own, others) = rest.split_at_mut(len);
            chunks.push((chunk, first, own));
            rest = others;
        }
        chunks.into_par_iter().for_each(|(chunk, first, own)| {
            for (node, start) in chunk.iter().zip(first) {
                let from = (start - first[0]) as usize;
                let heads = heads(*node);
                let list = &mut own[from..from + heads.len()];
                for (slot, w) in list.iter_mut().zip(heads) {
                    *slot = index[*w as usize];
                }
                list.sort_unstable();
            }
        });
        Self {
            nodes,
            first,
            head,
            along,
        }
    }

    fn len(&self) -> usize {
        self.nodes.len()
    }

    fn arcs(&self, node: usize) -> std::ops::Range<usize> {
        self.first[node] as usize..self.first[node + 1] as usize
    }

    fn neighbours(&self, node: usize) -> &[u32] {
        &self.head[self.arcs(node)]
    }

    /// The connected components of the cell less the nodes of `without`, by
    /// ascending smallest node, each in this cell's order.
    fn split(&self, without: &[u32], work: &mut Workspace) -> Vec<CellGraph> {
        const REMOVED: u32 = NO_NODE - 1;
        // Each node's component, then its index there.
        let index = &mut work.index;
        index.clear();
        index.resize(self.len(), NO_NODE);
        for local in without {
            index[*local as usize] = REMOVED;
        }
        // Per component, its smallest node, node count and arc count.
        let mut parts: Vec<(u32, u32, u32)> = Vec::new();
        let queue = &mut work.queue;
        for start in 0..self.len() {
            if index[start] != NO_NODE {
                continue;
            }
            let part = parts.len() as u32;
            index[start] = part;
            queue.clear();
            queue.push(start as u32);
            let (mut cursor, mut arcs, mut smallest) = (0, 0, NO_NODE);
            while let Some(u) = queue.get(cursor) {
                let u = *u as usize;
                cursor += 1;
                smallest = smallest.min(self.nodes[u]);
                for v in self.neighbours(u) {
                    let own = &mut index[*v as usize];
                    arcs += u32::from(*own != REMOVED);
                    if *own == NO_NODE {
                        *own = part;
                        queue.push(*v);
                    }
                }
            }
            parts.push((smallest, queue.len() as u32, arcs));
        }
        // The nodes of each component in turn, in this cell's order.
        let mut next = Vec::with_capacity(parts.len());
        let mut end = 0;
        for (_, nodes, _) in &parts {
            next.push((end, end));
            end += *nodes as usize;
        }
        let members = queue;
        members.clear();
        members.resize(end, 0);
        for (u, at) in index.iter_mut().enumerate() {
            if *at != REMOVED {
                let (start, next) = &mut next[*at as usize];
                members[*next] = u as u32;
                *at = (*next - *start) as u32;
                *next += 1;
            }
        }
        let mut turn = parts.iter().zip(next).collect::<Vec<_>>();
        turn.sort_unstable_by_key(|((smallest, ..), _)| *smallest);
        turn.into_iter()
            .map(|((_, _, arcs), (start, end))| {
                let members = &members[start..end];
                let gather = |from: &[u32]| members.iter().map(|u| from[*u as usize]).collect();
                let mut first = Vec::with_capacity(members.len() + 1);
                first.push(0);
                let mut head = Vec::with_capacity(*arcs as usize);
                for u in members {
                    let inside = self.neighbours(*u as usize).iter();
                    let inside = inside.map(|v| index[*v as usize]);
                    head.extend(inside.filter(|v| *v != REMOVED));
                    first.push(head.len() as u32);
                }
                CellGraph {
                    nodes: gather(&self.nodes),
                    first,
                    head,
                    along: std::array::from_fn(|direction| match members.len() {
                        ..=LEAF_CELL => Vec::new(),
                        _ => gather(&self.along[direction]),
                    }),
                }
            })
            .collect()
    }

    /// The arc from `node` to its neighbour `to`.
    fn arc_to(&self, node: u32, to: u32) -> usize {
        let at = self.neighbours(node as usize).binary_search(&to);
        self.first[node as usize] as usize + at.expect("a neighbour")
    }
}

/// Arrays the cuts of one cell after the other reuse.
#[derive(Default)]
struct Workspace {
    index: Vec<u32>,
    queue: Vec<u32>,
    used: Vec<bool>,
    arrays: FlowArrays,
}

/// The arrays of one flow ([`InertialFlow::cut`]).
#[derive(Default)]
struct FlowArrays {
    flow: Vec<i8>,
    distance: Vec<u32>,
    queue: Vec<u32>,
}

impl Dissection<'_> {
    /// The dissection of the whole core.
    fn order_core(&self, core: CellGraph) -> Cell {
        let mut work = Workspace::default();
        if core.len() <= LEAF_CELL || self.keeps_whole(&core) {
            return self.order(core, 0, &mut work);
        }
        let mut parts = core.split(&[], &mut work);
        drop((core, work));
        if parts.len() == 1 {
            return self.order(parts.remove(0), 0, &mut Workspace::default());
        }
        // Components are cells of their own within the core.
        Cell {
            children: parts
                .into_par_iter()
                .map(|part| self.order(part, 0, &mut Workspace::default()))
                .collect(),
            separator: Vec::new(),
        }
    }

    fn keeps_whole(&self, cell: &CellGraph) -> bool {
        let whole = self.whole.as_ref();
        whole.is_some_and(|whole| whole.holds(&cell.nodes))
    }

    /// The dissection of a connected cell: its subcells and its separator,
    /// whose post-order ([`Cell::flatten`]) is the cell's order, lowest rank
    /// first.
    fn order(&self, mut cell: CellGraph, depth: usize, work: &mut Workspace) -> Cell {
        let n = cell.len();
        if self.stopped.load(Ordering::Relaxed) || (n >= STOP_CHECK_CELL && (self.stop)()) {
            self.stopped.store(true, Ordering::Relaxed);
            return Cell::default();
        }
        if self.keeps_whole(&cell) {
            cell.nodes.sort_unstable();
            return Cell {
                children: Vec::new(),
                separator: cell.nodes,
            };
        }
        if n <= LEAF_CELL {
            return Cell {
                children: Vec::new(),
                separator: min_degree_order(&cell),
            };
        }
        let cut = separator(&cell, work);
        if depth == 0 {
            // One top-level cut per connected component of the core.
            self.top_separator
                .fetch_max(cut.len() as u32, Ordering::Relaxed);
        }
        let parts = cell.split(&cut, work);
        let mut separator = cut
            .iter()
            .map(|local| cell.nodes[*local as usize])
            .collect::<Vec<_>>();
        separator.sort_unstable();
        drop(cell);
        let children = if n < SERIAL_CELL {
            parts
                .into_iter()
                .map(|part| self.order(part, depth + 1, work))
                .collect()
        } else {
            *work = Workspace::default();
            parts
                .into_par_iter()
                .map(|part| self.order(part, depth + 1, &mut Workspace::default()))
                .collect()
        };
        Cell {
            children,
            separator,
        }
    }
}

/// A node separator of a connected cell (local indexes): the smallest of
/// the four directions' inertial-flow cuts, the first of equals.
///
/// Paths from the sources to the sinks that share no node each cross a cut at
/// nodes of their own, so a direction's separator has at least as many nodes
/// as there are such paths. A quick search finds some in each direction; the
/// directions then go from the fewest up, and one that can't be chosen any
/// more needs no flow.
fn separator(cell: &CellGraph, work: &mut Workspace) -> Vec<u32> {
    let parallel = cell.len() >= PARALLEL_CELL;
    let mut flows: Vec<InertialFlow> = if parallel {
        (0..DIRECTIONS.len())
            .into_par_iter()
            .map(|direction| InertialFlow::new(cell, direction, &mut Workspace::default()))
            .collect()
    } else {
        (0..DIRECTIONS.len())
            .map(|direction| InertialFlow::new(cell, direction, work))
            .collect()
    };
    flows.sort_unstable_by_key(|flow| (flow.disjoint, flow.direction));
    // Smaller separators first, then earlier directions.
    let packed = |size: usize, flow: &InertialFlow| (size as u64) << 8 | flow.direction as u64;
    let best = AtomicU64::new(u64::MAX);
    let cut = |flow: InertialFlow, arrays: &mut FlowArrays| {
        if packed(flow.disjoint, &flow) >= best.load(Ordering::Relaxed) {
            return None;
        }
        let found = flow.cut(arrays);
        let rank = packed(found.len(), &flow);
        best.fetch_min(rank, Ordering::Relaxed);
        Some((rank, found))
    };
    let found = if parallel {
        flows
            .into_par_iter()
            .filter_map(|flow| cut(flow, &mut FlowArrays::default()))
            .min_by_key(|(rank, _)| *rank)
    } else {
        flows
            .into_iter()
            .filter_map(|flow| cut(flow, &mut work.arrays))
            .min_by_key(|(rank, _)| *rank)
    };
    found.map(|(_, separator)| separator).unwrap_or_default()
}

/// One direction of a cell's cut: the sources are the quarter of the nodes
/// lowest along it, the sinks the highest quarter of the rest.
struct InertialFlow<'c> {
    cell: &'c CellGraph,
    direction: usize,
    /// The last source's and the first sink's place along the direction.
    low: u32,
    high: u32,
    /// The sources with a neighbour that is none.
    sources: Vec<u32>,
    /// The arcs of paths from the sources to the sinks that have no node in
    /// common, each with the node it leaves, and how many paths they are.
    arcs: Vec<(u32, u32)>,
    disjoint: usize,
}

impl<'c> InertialFlow<'c> {
    /// Splits the cell and looks for disjoint paths: from each source in
    /// turn, from one side of the cell to the other, always to the neighbour
    /// ahead that lies most to the side the sources start at, which leaves
    /// the next paths the most room, or with none ahead back to the
    /// furthest along. A search takes no node that an earlier one took.
    fn new(cell: &'c CellGraph, direction: usize, work: &mut Workspace) -> Self {
        /// Puts the ways back after all ways ahead.
        const BACK: i64 = 1 << 40;
        let n = cell.len();
        let along = &cell.along[direction][..];
        let k = (n / 4).max(1);
        let select = &mut work.index;
        select.clear();
        select.extend_from_slice(along);
        let low = *select.select_nth_unstable(k - 1).1;
        let high = *select[k..].select_nth_unstable(n - 2 * k).1;
        // Every source, then those on the edge.
        let mut sources = vec![0u32; k + 1];
        let mut count = 0;
        for (node, at) in along.iter().enumerate() {
            sources[count] = node as u32;
            count += usize::from(*at <= low);
        }
        sources.truncate(count);
        sources.retain(|s| {
            let mut neighbours = cell.neighbours(*s as usize).iter();
            neighbours.any(|v| along[*v as usize] > low)
        });
        // Directions come in perpendicular pairs.
        let across = &cell.along[direction ^ 1][..];
        sources.sort_unstable_by_key(|s| across[*s as usize]);
        let used = &mut work.used;
        used.clear();
        used.resize(n, false);
        let mut arcs = Vec::new();
        let mut disjoint = 0;
        for s in &sources {
            let start = arcs.len();
            let mut u = *s as usize;
            loop {
                let from = along[u];
                let mut place = low;
                let mut next = 0;
                let mut least = i64::MAX;
                for a in cell.arcs(u) {
                    let v = cell.head[a] as usize;
                    let at = along[v];
                    if at <= low || used[v] {
                        continue;
                    }
                    let turn = if at > from {
                        2 * i64::from(across[v]) - i64::from(at)
                    } else {
                        BACK - i64::from(at)
                    };
                    if turn < least {
                        least = turn;
                        place = at;
                        next = a;
                    }
                }
                if place > low {
                    arcs.push((u as u32, next as u32));
                    u = cell.head[next] as usize;
                    used[u] = true;
                    if place >= high {
                        disjoint += 1;
                        break;
                    }
                } else if arcs.len() > start {
                    u = arcs.pop().map_or(u, |(from, _)| from as usize);
                } else {
                    break;
                }
            }
        }
        Self {
            cell,
            direction,
            low,
            high,
            sources,
            arcs,
            disjoint,
        }
    }

    /// Unit-capacity max flow from the sources to the sinks, then the node
    /// separator: the smaller endpoint side of the cut edges, where the
    /// source side is what the sources reach in the residual graph (in no
    /// particular order).
    ///
    /// The flow starts as the disjoint paths and grows in rounds. Each
    /// measures every node's distance from the sources in the residual
    /// graph, then searches back from the sinks depth first, always to the
    /// unvisited node nearest the sources, and sends a unit along every path
    /// that arrives. A node the search backs out of is left alone for the
    /// rest of the round; the nodes of a path that arrived may serve
    /// another. Unlike a blocking flow's, the paths need not be shortest, so
    /// a round finds many where Dinic finds about one on these graphs. The
    /// round whose distances reach no sink has found what the sources reach.
    fn cut(&self, arrays: &mut FlowArrays) -> Vec<u32> {
        let cell = self.cell;
        let FlowArrays {
            flow,
            distance,
            queue,
        } = arrays;
        // Flow on each arc in its own direction: -1, 0 or 1, and the opposite
        // on the same edge's other arc.
        flow.clear();
        flow.resize(cell.head.len(), 0);
        for (u, arc) in &self.arcs {
            flow[*arc as usize] = 1;
            flow[cell.arc_to(cell.head[*arc as usize], *u)] = -1;
        }
        distance.clear();
        distance.extend(cell.along[self.direction].iter().map(|at| {
            if *at <= self.low {
                0
            } else if *at >= self.high {
                SINK
            } else {
                FAR
            }
        }));
        // What [`distances`] finds besides.
        let mut last: Vec<(u32, u32)> = Vec::new();
        let mut full: Vec<(u32, u32)> = Vec::new();
        // The arcs of a search's path and their ends' distances.
        let mut path: Vec<(u32, u32)> = Vec::new();
        loop {
            last.clear();
            full.clear();
            queue.clear();
            queue.extend_from_slice(&self.sources);
            distances(cell, flow, distance, queue, &mut last, &mut full);
            if last.is_empty() {
                break;
            }
            for (u, sink) in &last {
                if distance[*u as usize] >= FAR {
                    continue;
                }
                let mut next = Some(cell.arc_to(*sink, *u));
                // The path so far, and the arc to go on by: `None` steps back.
                loop {
                    let u = match next {
                        Some(arc) => {
                            let u = cell.head[arc] as usize;
                            path.push((arc as u32, distance[u]));
                            if distance[u] == 0 {
                                let mut from = *sink;
                                for (arc, at) in path.drain(..) {
                                    let to = cell.head[arc as usize];
                                    flow[arc as usize] -= 1;
                                    flow[cell.arc_to(to, from)] += 1;
                                    distance[to as usize] = at;
                                    from = to;
                                }
                                break;
                            }
                            distance[u] = FAR;
                            u
                        }
                        None => {
                            path.pop();
                            match path.last() {
                                Some((arc, _)) => cell.head[*arc as usize] as usize,
                                None => break,
                            }
                        }
                    };
                    let mut nearest = FAR;
                    next = None;
                    for a in cell.arcs(u) {
                        let at = distance[cell.head[a] as usize];
                        if at < nearest && flow[a] > -1 {
                            nearest = at;
                            next = Some(a);
                        }
                    }
                }
            }
            for u in &queue[self.sources.len()..] {
                distance[*u as usize] = FAR;
            }
        }
        // The full arcs that lead out of what was reached.
        let (mut inner, mut outer) = (Vec::new(), Vec::new());
        for (u, v) in full {
            let at = &mut distance[v as usize];
            if *at < COUNTED {
                continue;
            }
            if inner.last() != Some(&u) {
                inner.push(u);
            }
            if *at != COUNTED {
                *at = COUNTED;
                outer.push(v);
            }
        }
        if inner.len() <= outer.len() {
            inner
        } else {
            outer
        }
    }
}

/// Distances ([`distances`]) of the sinks, of nodes not reached or searched
/// already, and of ones counted in the separator.
const SINK: u32 = u32::MAX;
const FAR: u32 = u32::MAX - 1;
const COUNTED: u32 = u32::MAX - 2;

/// Measures the distance from the nodes in `queue`, the sources, to all that
/// they reach in the residual graph of `flow` short of the sinks, and adds
/// those to `queue`. `last` gets the arcs with room from them into the sinks,
/// `full` the full ones to nodes not reached before.
// On its own, which leaves it the registers its loop wants.
#[inline(never)]
fn distances(
    cell: &CellGraph,
    flow: &[i8],
    distance: &mut [u32],
    queue: &mut Vec<u32>,
    last: &mut Vec<(u32, u32)>,
    full: &mut Vec<(u32, u32)>,
) {
    let mut cursor = 0;
    while let Some(u) = queue.get(cursor).copied() {
        cursor += 1;
        let next = distance[u as usize] + 1;
        for a in cell.arcs(u as usize) {
            let v = cell.head[a];
            let at = &mut distance[v as usize];
            if *at < FAR {
                continue;
            }
            if flow[a] == 1 {
                full.push((u, v));
            } else if *at == SINK {
                last.push((u, v));
            } else {
                *at = next;
                queue.push(v);
            }
        }
    }
}

/// Minimum-degree order of a small cell (≤ 64 nodes) with fill, on bitsets.
fn min_degree_order(cell: &CellGraph) -> Vec<u32> {
    let n = cell.len();
    debug_assert!(n <= 64);
    // By ascending node, which breaks the ties between equal degrees.
    let mut sorted = [(0u32, 0u8); 64];
    for (local, node) in cell.nodes.iter().enumerate() {
        sorted[local] = (*node, local as u8);
    }
    let sorted = &mut sorted[..n];
    sorted.sort_unstable();
    let mut index = [0u8; 64];
    for (at, (_, local)) in sorted.iter().enumerate() {
        index[*local as usize] = at as u8;
    }
    let mut adjacency = [0u64; 64];
    for (local, at) in index[..n].iter().enumerate() {
        let neighbours = cell.neighbours(local).iter();
        adjacency[*at as usize] = neighbours.fold(0, |bits, v| bits | 1 << index[*v as usize]);
    }
    let mut remaining: u64 = if n == 64 { u64::MAX } else { (1u64 << n) - 1 };
    let mut order = Vec::with_capacity(n);
    while remaining != 0 {
        let mut best = usize::MAX;
        let mut best_degree = u32::MAX;
        let mut rest = remaining;
        while rest != 0 {
            let u = rest.trailing_zeros() as usize;
            rest &= rest - 1;
            let degree = (adjacency[u] & remaining).count_ones();
            if degree < best_degree {
                best_degree = degree;
                best = u;
            }
        }
        let neighbours = adjacency[best] & remaining & !(1u64 << best);
        let mut rest = neighbours;
        while rest != 0 {
            let w = rest.trailing_zeros() as usize;
            rest &= rest - 1;
            adjacency[w] |= neighbours & !(1u64 << w);
        }
        remaining &= !(1u64 << best);
        order.push(sorted[best].0);
    }
    order
}

/// The directions a cell is cut along, as multiples of (east, north): two
/// perpendicular pairs.
const DIRECTIONS: [(i64, i64); 4] = [(1, 0), (0, 1), (1, 1), (1, -1)];

/// The place of each of `nodes` among them by (`key` of its index, node).
fn places(nodes: &[u32], key: impl Fn(usize) -> i64 + Sync) -> Vec<u32> {
    let (low, high) = (0..nodes.len()).fold((i64::MAX, i64::MIN), |(low, high), local| {
        (low.min(key(local)), high.max(key(local)))
    });
    // Sorting by the key's upper 32 bits leaves short runs of equal ones.
    let shift = high
        .abs_diff(low)
        .checked_ilog2()
        .unwrap_or(0)
        .saturating_sub(31);
    let mut sorted = (0..nodes.len())
        .into_par_iter()
        .map(|local| (key(local).abs_diff(low) >> shift) << 32 | local as u64)
        .collect::<Vec<_>>();
    sorted.par_sort_unstable();
    for run in sorted.chunk_by_mut(|a, b| a >> 32 == b >> 32) {
        if run.len() > 1 {
            run.sort_unstable_by_key(|packed| {
                let local = *packed as u32 as usize;
                (key(local), nodes[local])
            });
        }
    }
    let mut place = vec![0u32; nodes.len()];
    for (at, packed) in sorted.iter().enumerate() {
        place[*packed as u32 as usize] = at as u32;
    }
    place
}

/// Sorts `nodes` and their positions `at` along a Hilbert curve.
fn sort_along_a_curve(nodes: &mut Vec<u32>, at: &mut Vec<(i64, i64)>) {
    let (mut low, mut high) = ((i64::MAX, i64::MAX), (i64::MIN, i64::MIN));
    for (x, y) in at.iter() {
        low = (low.0.min(*x), low.1.min(*y));
        high = (high.0.max(*x), high.1.max(*y));
    }
    let span = high.0.abs_diff(low.0).max(high.1.abs_diff(low.1));
    let shift = span.checked_ilog2().unwrap_or(0).saturating_sub(15);
    let mut sorted = at
        .par_iter()
        .enumerate()
        .map(|(local, (x, y))| {
            let (x, y) = (x.abs_diff(low.0) >> shift, y.abs_diff(low.1) >> shift);
            u64::from(hilbert_index(x as u32, y as u32)) << 32 | local as u64
        })
        .collect::<Vec<_>>();
    sorted.par_sort_unstable();
    let local = |packed: &u64| *packed as u32 as usize;
    *nodes = sorted.iter().map(|packed| nodes[local(packed)]).collect();
    *at = sorted.iter().map(|packed| at[local(packed)]).collect();
}

/// Where the Hilbert curve over the square of 16-bit coordinates passes
/// (`x`, `y`).
fn hilbert_index(mut x: u32, mut y: u32) -> u32 {
    let mut index = 0;
    for bit in (0..16).rev() {
        let (right, up) = (x >> bit & 1, y >> bit & 1);
        index = index << 2 | (3 * right) ^ up;
        if up == 0 {
            if right == 1 {
                (x, y) = (!x, !y);
            }
            std::mem::swap(&mut x, &mut y);
        }
    }
    index
}

/// Planar integer coordinates of `nodes` for inertial flow: each one's
/// fixed-point unit vector (`NodeXyzFixed`, three `i32` per node) projected on
/// east and north at the mean position of all. Integer arithmetic only, so every
/// platform orders alike (packages are the same bytes everywhere).
fn coordinates(xyz_fixed: &[i32], nodes: &[u32]) -> Vec<(i64, i64)> {
    let n = xyz_fixed.len() / 3;
    let mut sum = [0i128; 3];
    for node in 0..n {
        for (axis, total) in sum.iter_mut().enumerate() {
            *total += i128::from(xyz_fixed[node * 3 + axis]);
        }
    }
    let count = (n as i128).max(1);
    let c = sum.map(|total| total / count);
    // east = z × c, north = c × east, scaled back to |east| by |c|.
    let east = [-c[1], c[0], 0i128];
    let north = [
        c[1] * east[2] - c[2] * east[1],
        c[2] * east[0] - c[0] * east[2],
        c[0] * east[1] - c[1] * east[0],
    ];
    let length = isqrt(c[0] * c[0] + c[1] * c[1] + c[2] * c[2]).max(1);
    let north = north.map(|v| v / length);
    // A degenerate mean (the nodes straddle a pole or the origin): the raw
    // x and y axes.
    let (east, north) = if east == [0, 0, 0] || north == [0, 0, 0] {
        ([1, 0, 0], [0, 1, 0])
    } else {
        (east, north)
    };
    nodes
        .par_iter()
        .map(|node| {
            let node = *node as usize;
            let p = [
                i128::from(xyz_fixed[node * 3]),
                i128::from(xyz_fixed[node * 3 + 1]),
                i128::from(xyz_fixed[node * 3 + 2]),
            ];
            let dot = |axis: [i128; 3]| (p[0] * axis[0] + p[1] * axis[1] + p[2] * axis[2]) >> 8;
            (dot(east) as i64, dot(north) as i64)
        })
        .collect()
}

/// The integer square root of `value` (floor), by Newton's method.
fn isqrt(value: i128) -> i128 {
    if value < 2 {
        return value.max(0);
    }
    let mut x = value;
    let mut y = (x + 1) / 2;
    while y < x {
        x = y;
        y = (x + value / x) / 2;
    }
    x
}

/// What [`elimination_order`] found besides the order.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OrderStats {
    /// Nodes eliminated before the nested dissection (degree ≤ 2).
    pub degree2_eliminated: usize,
    /// The largest top-level separator's node count (over the core's
    /// connected components).
    pub top_separator: usize,
}

/// The CCH elimination order (rank → node) of `graph`, whose nodes have
/// fixed-point unit vectors `xyz_fixed` (three per node).
pub fn elimination_order(graph: &NodeGraph, xyz_fixed: &[i32]) -> (Vec<u32>, OrderStats) {
    elimination_order_until(graph, xyz_fixed, &|| false).expect("an order that never stops")
}

/// [`elimination_order`], given up (`None`) once `stop` returns true: it is
/// asked now and then (between big cells of the dissection), from the thread
/// pool's threads.
pub fn elimination_order_until(
    graph: &NodeGraph,
    xyz_fixed: &[i32],
    stop: &(dyn Fn() -> bool + Sync),
) -> Option<(Vec<u32>, OrderStats)> {
    let Dissected {
        mut chains,
        root,
        stats,
        ..
    } = dissect(graph, xyz_fixed, None, stop)?;
    root.flatten(&mut chains);
    debug_assert_eq!(chains.len(), graph.first.len().saturating_sub(1));
    Some((chains, stats))
}

/// One node of the dissection tree of a cell-major order
/// ([`cell_major_order_until`]), as format 3's `CchCellTree` stores it: the
/// cell's rank range `first_rank..end_rank` holds the chain nodes it owns
/// (`first_rank..chains_end`), its children's ranges, then its separator
/// (`separator_start..end_rank`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellTreeEntry {
    /// The parent's index in the tree (post-order), [`NO_PARENT`] for the
    /// root.
    pub parent: u32,
    pub first_rank: u32,
    pub chains_end: u32,
    pub separator_start: u32,
    pub end_rank: u32,
}

/// [`CellTreeEntry::parent`] of the root.
pub const NO_PARENT: u32 = u32::MAX;
/// The bytes of one [`CellTreeEntry`].
pub const CELL_TREE_ENTRY_BYTES: usize = 20;

impl CellTreeEntry {
    pub fn to_bytes(self) -> [u8; CELL_TREE_ENTRY_BYTES] {
        let mut bytes = [0u8; CELL_TREE_ENTRY_BYTES];
        let values = [
            self.parent,
            self.first_rank,
            self.chains_end,
            self.separator_start,
            self.end_rank,
        ];
        for (at, value) in values.iter().enumerate() {
            bytes[at * 4..at * 4 + 4].copy_from_slice(&value.to_le_bytes());
        }
        bytes
    }

    pub fn from_bytes(bytes: &[u8; CELL_TREE_ENTRY_BYTES]) -> Self {
        let at =
            |index: usize| u32::from_le_bytes(bytes[index * 4..index * 4 + 4].try_into().unwrap());
        Self {
            parent: at(0),
            first_rank: at(1),
            chains_end: at(2),
            separator_start: at(3),
            end_rank: at(4),
        }
    }
}

/// Whether `tree` is the dissection tree of a cell-major order of
/// `node_count` nodes: entries in post-order, each child's range inside its
/// parent's, between the parent's chain nodes and its separator, the
/// children in rank order and leaving no gap, and the root (the last entry)
/// ending at `node_count`. An empty tree is valid (no core to dissect).
pub fn is_cell_tree(tree: &[CellTreeEntry], node_count: usize) -> bool {
    let Some(root) = tree.last() else {
        return true;
    };
    if root.parent != NO_PARENT || root.end_rank as usize != node_count {
        return false;
    }
    // Where the next child of each entry must start.
    let mut next_child = tree
        .iter()
        .map(|entry| entry.chains_end)
        .collect::<Vec<_>>();
    for (index, entry) in tree.iter().enumerate() {
        if !(entry.first_rank <= entry.chains_end
            && entry.chains_end <= entry.separator_start
            && entry.separator_start <= entry.end_rank)
        {
            return false;
        }
        // Every child came before its parent and closed its gap.
        if next_child[index] != entry.separator_start {
            return false;
        }
        if index + 1 == tree.len() {
            break;
        }
        let parent = entry.parent as usize;
        if entry.parent == NO_PARENT
            || parent <= index
            || parent >= tree.len()
            || next_child[parent] != entry.first_rank
        {
            return false;
        }
        next_child[parent] = entry.end_rank;
    }
    // Post-order: each entry's children are the subtrees right before it,
    // so every subtree is one run of entries.
    let mut child_count = vec![0usize; tree.len()];
    for entry in &tree[..tree.len() - 1] {
        child_count[entry.parent as usize] += 1;
    }
    let mut open = Vec::new();
    for (index, count) in child_count.into_iter().enumerate() {
        let Some(first) = open.len().checked_sub(count) else {
            return false;
        };
        if open[first..]
            .iter()
            .any(|child: &usize| tree[*child].parent as usize != index)
        {
            return false;
        }
        open.truncate(first);
        open.push(index);
    }
    open.len() == 1
}

/// A cell-major CCH elimination order of `graph` (rank → node), its
/// dissection tree in post-order, and the order's stats; given up (`None`)
/// once `stop` returns true. It has the same fill and elimination tree as
/// [`elimination_order_until`]'s and differs only in where the nodes of
/// degree ≤ 2 go: each goes to the deepest dissection cell that owns one of
/// its neighbours when it is eliminated, at the start of that cell's range,
/// so every cell, at every level, is one range of ranks. Chain nodes of
/// components without a core come first. Within each group nodes keep their
/// relative order.
pub fn cell_major_order_until(
    graph: &NodeGraph,
    xyz_fixed: &[i32],
    stop: &(dyn Fn() -> bool + Sync),
) -> Option<(Vec<u32>, Vec<CellTreeEntry>, OrderStats)> {
    cell_major_order(graph, xyz_fixed, None, stop)
}

/// The top of [`cell_major_order_until`]'s dissection tree, for a caller
/// that only cuts the graph into cells weighing (the sum of their nodes'
/// `weight`) at most `up_to`: every heavier cell is dissected as it is
/// there, with the same children holding the same nodes, and a cell that
/// weighs no more may be left whole, a leaf of the tree with its nodes in
/// no particular order. Most of a dissection's work lies below that. Not an
/// elimination order.
pub fn cell_major_order_down_to(
    graph: &NodeGraph,
    xyz_fixed: &[i32],
    weight: &dyn Fn(u32) -> u64,
    up_to: u64,
    stop: &(dyn Fn() -> bool + Sync),
) -> Option<(Vec<u32>, Vec<CellTreeEntry>)> {
    cell_major_order(graph, xyz_fixed, Some((weight, up_to)), stop)
        .map(|(order, tree, _)| (order, tree))
}

/// The nodes' weights and the most a cell left whole weighs.
type Whole<'a> = (&'a dyn Fn(u32) -> u64, u64);

fn cell_major_order(
    graph: &NodeGraph,
    xyz_fixed: &[i32],
    whole: Option<Whole<'_>>,
    stop: &(dyn Fn() -> bool + Sync),
) -> Option<(Vec<u32>, Vec<CellTreeEntry>, OrderStats)> {
    let n = graph.first.len().saturating_sub(1);
    let Dissected {
        chains,
        chain_neighbours,
        root,
        stats,
    } = dissect(graph, xyz_fixed, whole, stop)?;
    // The tree in an arena, in pre-order: each cell's parent, depth,
    // children and separator.
    struct Node {
        parent: u32,
        depth: u32,
        children: Vec<u32>,
        separator: Vec<u32>,
    }
    let mut arena = Vec::<Node>::new();
    let mut owner = vec![NO_NODE; n];
    // No core (every node has degree ≤ 2 in the end): no tree.
    let mut stack = if root.children.is_empty() && root.separator.is_empty() {
        Vec::new()
    } else {
        vec![(root, NO_NODE, 0u32)]
    };
    while let Some((cell, parent, depth)) = stack.pop() {
        let index = arena.len() as u32;
        if parent != NO_NODE {
            arena[parent as usize].children.push(index);
        }
        for node in &cell.separator {
            owner[*node as usize] = index;
        }
        arena.push(Node {
            parent,
            depth,
            children: Vec::new(),
            separator: cell.separator,
        });
        // Children are pushed in reverse so that they are numbered, and
        // listed in their parent, in order.
        stack.extend(
            cell.children
                .into_iter()
                .rev()
                .map(|child| (child, index, depth + 1)),
        );
    }
    // A chain node's owner: the deeper of its neighbours' owners when it
    // was eliminated (its later chain neighbours are resolved first).
    for (at, node) in chains.iter().enumerate().rev() {
        let mut best = NO_NODE;
        for neighbour in chain_neighbours[at] {
            if neighbour == NO_NODE {
                continue;
            }
            let candidate = owner[neighbour as usize];
            if candidate != NO_NODE
                && (best == NO_NODE || arena[candidate as usize].depth > arena[best as usize].depth)
            {
                best = candidate;
            }
        }
        owner[*node as usize] = best;
    }
    // Each cell's chain nodes, in elimination order.
    let mut owned = vec![Vec::new(); arena.len()];
    let mut order = Vec::with_capacity(n);
    for node in &chains {
        match owner[*node as usize] {
            NO_NODE => order.push(*node),
            cell => owned[cell as usize].push(*node),
        }
    }
    drop(owner);
    // Ranks: each cell's chains, its children, its separator; the tree in
    // post-order.
    let mut post_index = vec![NO_NODE; arena.len()];
    let mut entries = Vec::with_capacity(arena.len());
    let mut first = vec![(0u32, 0u32); arena.len()];
    let mut stack = Vec::new();
    if !arena.is_empty() {
        stack.push((0u32, false));
    }
    while let Some((index, done)) = stack.pop() {
        let at = index as usize;
        if !done {
            let first_rank = order.len() as u32;
            order.extend(std::mem::take(&mut owned[at]));
            first[at] = (first_rank, order.len() as u32);
            stack.push((index, true));
            stack.extend(arena[at].children.iter().rev().map(|child| (*child, false)));
            continue;
        }
        let separator_start = order.len() as u32;
        order.extend(std::mem::take(&mut arena[at].separator));
        post_index[at] = entries.len() as u32;
        entries.push(CellTreeEntry {
            parent: arena[at].parent,
            first_rank: first[at].0,
            chains_end: first[at].1,
            separator_start,
            end_rank: order.len() as u32,
        });
    }
    for entry in &mut entries {
        if entry.parent != NO_NODE {
            entry.parent = post_index[entry.parent as usize];
        }
    }
    debug_assert_eq!(order.len(), n);
    debug_assert!(is_cell_tree(&entries, n));
    Some((order, entries, stats))
}

/// The nodes of degree ≤ 2 in elimination order, with their (up to two)
/// neighbours when eliminated, and the core's dissection.
struct Dissected {
    chains: Vec<u32>,
    chain_neighbours: Vec<[u32; 2]>,
    root: Cell,
    stats: OrderStats,
}

fn dissect(
    graph: &NodeGraph,
    xyz_fixed: &[i32],
    whole: Option<Whole<'_>>,
    stop: &(dyn Fn() -> bool + Sync),
) -> Option<Dissected> {
    if stop() {
        return None;
    }
    let mut stats = OrderStats::default();
    let n = graph.first.len().saturating_sub(1);
    // Degree ≤ 2 nodes first, iteratively, in place in a copy of the CSR:
    // eliminating v (neighbours a, b) takes v from a's list before it may
    // add b, so no list outgrows its slot. `len` is each list's length.
    let first = graph.first.clone();
    let mut head = graph.head.clone();
    let mut len = (0..n).map(|u| first[u + 1] - first[u]).collect::<Vec<_>>();
    let list = |len: &[u32], u: usize| -> std::ops::Range<usize> {
        first[u] as usize..(first[u] + len[u]) as usize
    };
    let mut eliminated = vec![false; n];
    let mut order = Vec::new();
    let mut chain_neighbours = Vec::new();
    let mut stack = (0..n as u32)
        .rev()
        .filter(|node| len[*node as usize] <= 2)
        .collect::<Vec<_>>();
    while let Some(v) = stack.pop() {
        let vi = v as usize;
        if eliminated[vi] || len[vi] > 2 {
            continue;
        }
        eliminated[vi] = true;
        order.push(v);
        let mut neighbours = [0u32; 2];
        let count = len[vi] as usize;
        neighbours[..count].copy_from_slice(&head[list(&len, vi)]);
        let mut recorded = [NO_NODE; 2];
        recorded[..count].copy_from_slice(&neighbours[..count]);
        chain_neighbours.push(recorded);
        len[vi] = 0;
        for a in &neighbours[..count] {
            let range = list(&len, *a as usize);
            if let Ok(at) = head[range.clone()].binary_search(&v) {
                head.copy_within(range.start + at + 1..range.end, range.start + at);
                len[*a as usize] -= 1;
            }
        }
        if let [a, b] = neighbours[..count] {
            let range = list(&len, a as usize);
            if let Err(at) = head[range.clone()].binary_search(&b) {
                head.copy_within(range.start + at..range.end, range.start + at + 1);
                head[range.start + at] = b;
                len[a as usize] += 1;
                let range = list(&len, b as usize);
                let at = head[range.clone()].binary_search(&a).unwrap_err();
                head.copy_within(range.start + at..range.end, range.start + at + 1);
                head[range.start + at] = a;
                len[b as usize] += 1;
            }
        }
        for a in &neighbours[..count] {
            if !eliminated[*a as usize] && len[*a as usize] <= 2 {
                stack.push(*a);
            }
        }
    }
    stats.degree2_eliminated = order.len();
    let core = (0..n as u32)
        .filter(|node| !eliminated[*node as usize])
        .collect::<Vec<_>>();
    drop(eliminated);
    let dissection = Dissection {
        top_separator: AtomicU32::new(0),
        whole: whole
            .map(|(weight, up_to)| WholeCells::new(weight, up_to, n, &order, &chain_neighbours)),
        stop,
        stopped: AtomicBool::new(false),
    };
    let root = if core.is_empty() {
        Cell::default()
    } else {
        // Nodes left in a list are all of the core.
        let core = CellGraph::core(core, |u| &head[list(&len, u as usize)], n, xyz_fixed);
        drop((first, head, len));
        dissection.order_core(core)
    };
    if dissection.stopped.load(Ordering::Relaxed) {
        return None;
    }
    stats.top_separator = dissection.top_separator.load(Ordering::Relaxed) as usize;
    Some(Dissected {
        chains: order,
        chain_neighbours,
        root,
        stats,
    })
}

/// Rank per node of an elimination `order` (rank → node).
pub fn ranks(order: &[u32]) -> Vec<u32> {
    let mut rank = vec![0u32; order.len()];
    for (r, node) in order.iter().enumerate() {
        rank[*node as usize] = r as u32;
    }
    rank
}

/// Whether `rank` (per node) is a permutation of `0..rank.len()`: a stored
/// order (`Section::CchRank`) comes from the package file.
pub fn is_permutation(rank: &[u32]) -> bool {
    let mut seen = vec![false; rank.len()];
    rank.iter().all(|r| {
        let r = *r as usize;
        r < seen.len() && !std::mem::replace(&mut seen[r], true)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `side` × `side` grid of nodes 0.001° apart, four-neighboured.
    fn grid(side: u32) -> (NodeGraph, Vec<i32>) {
        let mut first_out = vec![0u32];
        let mut target = Vec::new();
        let mut xyz = Vec::new();
        for row in 0..side {
            for column in 0..side {
                let node = row * side + column;
                if column > 0 {
                    target.push(node - 1);
                }
                if column + 1 < side {
                    target.push(node + 1);
                }
                if row > 0 {
                    target.push(node - side);
                }
                if row + 1 < side {
                    target.push(node + side);
                }
                first_out.push(target.len() as u32);
                let (lat, lng) = (
                    50.0 + f64::from(row) * 1e-3,
                    19.0 + f64::from(column) * 1e-3,
                );
                xyz.extend(crate::format::fixed_xyz(crate::format::unit_xyz(lat, lng)));
            }
        }
        (NodeGraph::new(&first_out, &target), xyz)
    }

    #[test]
    fn a_stopped_order_gives_up() {
        let (graph, xyz) = grid(100);
        let (order, _) = elimination_order(&graph, &xyz);
        assert!(is_permutation(&ranks(&order)));
        assert_eq!(
            elimination_order_until(&graph, &xyz, &|| false).map(|(order, _)| order),
            Some(order)
        );
        assert!(elimination_order_until(&graph, &xyz, &|| true).is_none());
        // Stopped once the dissection has started.
        let asked = AtomicU32::new(0);
        let stop = || asked.fetch_add(1, Ordering::Relaxed) >= 1;
        assert!(elimination_order_until(&graph, &xyz, &stop).is_none());
    }

    /// The filled graph of `order` as node pairs (lower node first) and
    /// each node's parent in the elimination tree (`NO_NODE` for a root).
    fn fill(
        graph: &NodeGraph,
        order: &[u32],
    ) -> (std::collections::BTreeSet<(u32, u32)>, Vec<u32>) {
        let n = order.len();
        let rank = ranks(order);
        let mut up = (0..n)
            .map(|_| std::collections::BTreeSet::new())
            .collect::<Vec<_>>();
        for node in 0..n as u32 {
            for w in graph.neighbours(node) {
                if rank[*w as usize] > rank[node as usize] {
                    up[rank[node as usize] as usize].insert(rank[*w as usize]);
                }
            }
        }
        let mut arcs = std::collections::BTreeSet::new();
        let mut parent = vec![NO_NODE; n];
        for r in 0..n {
            let set = std::mem::take(&mut up[r]);
            for w in &set {
                let (a, b) = (order[r], order[*w as usize]);
                arcs.insert((a.min(b), a.max(b)));
            }
            if let Some(p) = set.iter().next().copied() {
                parent[order[r] as usize] = order[p as usize];
                for w in set.iter().skip(1) {
                    up[p as usize].insert(*w);
                }
            }
        }
        (arcs, parent)
    }

    /// A grid with holes, dangling chains, a tree and isolated paths and
    /// cycles: every kind of node of degree ≤ 2.
    fn ragged(side: u32, seed: u64) -> (NodeGraph, Vec<i32>) {
        let mut state = seed;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let mut pairs = Vec::new();
        let mut positions = Vec::new();
        for row in 0..side {
            for column in 0..side {
                positions.push((
                    50.0 + f64::from(row) * 1e-3,
                    19.0 + f64::from(column) * 1e-3,
                ));
                let node = row * side + column;
                if column + 1 < side && next() % 5 != 0 {
                    pairs.push((node, node + 1));
                }
                if row + 1 < side && next() % 5 != 0 {
                    pairs.push((node, node + side));
                }
            }
        }
        let mut add =
            |positions: &mut Vec<(f64, f64)>, from: Option<u32>, length: u32, ring: bool| {
                let start = positions.len() as u32;
                for at in 0..length {
                    positions.push((
                        49.0 + f64::from(start + at) * 1e-4,
                        18.0 + f64::from(at) * 1e-4,
                    ));
                    if at > 0 {
                        pairs.push((start + at - 1, start + at));
                    }
                }
                if let Some(from) = from {
                    pairs.push((from, start));
                }
                if ring {
                    pairs.push((start, start + length - 1));
                }
            };
        for at in 0..side {
            add(
                &mut positions,
                Some(at * 7 % (side * side)),
                1 + at % 5,
                false,
            );
        }
        add(&mut positions, None, 9, false);
        add(&mut positions, None, 6, true);
        add(&mut positions, None, 1, false);
        let n = positions.len();
        let mut targets = vec![Vec::new(); n];
        for (a, b) in &pairs {
            targets[*a as usize].push(*b);
            targets[*b as usize].push(*a);
        }
        let mut first_out = vec![0u32];
        let mut target = Vec::new();
        for list in &targets {
            target.extend(list);
            first_out.push(target.len() as u32);
        }
        let xyz = positions
            .iter()
            .flat_map(|(lat, lng)| crate::format::fixed_xyz(crate::format::unit_xyz(*lat, *lng)))
            .collect();
        (NodeGraph::new(&first_out, &target), xyz)
    }

    /// The cell-major order fills the graph exactly as the plain one does,
    /// with the same elimination tree, and every cell is one rank range.
    #[test]
    fn a_cell_major_order_keeps_the_fill_and_the_elimination_tree() {
        for (side, seed) in [(12, 1), (30, 7), (45, 99)] {
            let (graph, xyz) = ragged(side, seed);
            let (plain, plain_stats) = elimination_order(&graph, &xyz);
            let (order, tree, stats) = cell_major_order_until(&graph, &xyz, &|| false).unwrap();
            assert_eq!(stats, plain_stats);
            assert!(is_permutation(&ranks(&order)));
            assert_eq!(fill(&graph, &order), fill(&graph, &plain), "side {side}");
            let n = order.len();
            assert!(is_cell_tree(&tree, n));
            assert!(!tree.is_empty());
            // The isolated paths and the ring have no core: they come first,
            // in the plain order's relative order.
            let front = tree.iter().map(|entry| entry.first_rank).min().unwrap() as usize;
            assert!(front >= 16, "{front}");
            let plain_rank = ranks(&plain);
            assert!(
                order[..front]
                    .windows(2)
                    .all(|pair| plain_rank[pair[0] as usize] < plain_rank[pair[1] as usize])
            );
            // A cell's chain nodes join only nodes of the cell or of its
            // ancestors' separators.
            let rank = ranks(&order);
            for entry in &tree {
                for r in entry.first_rank..entry.chains_end {
                    let node = order[r as usize];
                    for w in graph.neighbours(node) {
                        let rw = rank[*w as usize];
                        assert!(rw >= entry.first_rank, "rank {r} joins {rw}");
                    }
                }
            }
            // Bytes round-trip.
            for entry in &tree {
                assert_eq!(CellTreeEntry::from_bytes(&entry.to_bytes()), *entry);
            }
        }
        // No core at all: no tree.
        let graph = NodeGraph::new(&[0, 1, 2], &[1, 0]);
        let xyz = [0i32; 6];
        let (order, tree, _) = cell_major_order_until(&graph, &xyz, &|| false).unwrap();
        assert_eq!((order.len(), tree.len()), (2, 0));
        assert!(cell_major_order_until(&graph, &xyz, &|| true).is_none());
    }

    /// Dissecting only down to the cells a cut keeps whole cuts the graph
    /// into the same containers as the whole dissection, from fewer cells.
    #[test]
    fn a_dissection_down_to_a_weight_cuts_the_same_containers() {
        use crate::container_map::{DissectedGraph, PartitionReport, partition_graph};
        let mut left_whole = 0;
        for (side, seed) in [(12, 1), (30, 7), (45, 99)] {
            let (graph, xyz) = ragged(side, seed);
            let weight = |node: u32| u64::from(node * 7 % 5);
            let total: u64 = (0..graph.node_count() as u32).map(weight).sum();
            let (order, tree, _) = cell_major_order_until(&graph, &xyz, &|| false).unwrap();
            for up_to in [1, 40, 150, total / 9, total / 2, total] {
                let cut = |order: &[u32], tree: &[CellTreeEntry]| {
                    let mut report = PartitionReport::default();
                    let cut = partition_graph(
                        &DissectedGraph {
                            graph: &graph,
                            tree,
                            order: Some(order),
                            edges: &weight,
                            position: &|node| (node as i32 * 1000, 0),
                            synthetic: &|_| false,
                            glue: &[],
                        },
                        up_to,
                        &mut report,
                    );
                    (cut, report.cells, report.filled_nodes, report.merged)
                };
                let (top_order, top) =
                    cell_major_order_down_to(&graph, &xyz, &weight, up_to, &|| false).unwrap();
                assert!(is_permutation(&ranks(&top_order)));
                assert!(is_cell_tree(&top, graph.node_count()));
                assert_eq!(cut(&top_order, &top), cut(&order, &tree), "up to {up_to}");
                assert!(top.len() <= tree.len());
                left_whole += tree.len() - top.len();
                // Every cell too heavy to keep whole is dissected alike.
                let heavy = |order: &[u32], tree: &[CellTreeEntry]| -> Vec<Vec<u32>> {
                    tree.iter()
                        .map(|entry| {
                            let range = entry.first_rank as usize..entry.end_rank as usize;
                            let mut nodes = order[range].to_vec();
                            nodes.sort_unstable();
                            nodes
                        })
                        .filter(|nodes| nodes.iter().copied().map(weight).sum::<u64>() > up_to)
                        .collect()
                };
                assert_eq!(heavy(&top_order, &top), heavy(&order, &tree));
            }
            assert!(
                cell_major_order_down_to(&graph, &xyz, &weight, 40, &|| true).is_none(),
                "stopped"
            );
        }
        assert!(left_whole > 30, "{left_whole}");
    }

    /// The core cell of a whole graph.
    fn whole_cell(graph: &NodeGraph, xyz: &[i32]) -> CellGraph {
        let n = graph.node_count();
        CellGraph::core((0..n as u32).collect(), |u| graph.neighbours(u), n, xyz)
    }

    /// The separator of `cell` along a direction, its sources and sinks
    /// taken by a full sort of (projection, node), that plain breadth-first
    /// augmenting paths on the cell itself leave.
    fn plain_cut(cell: &CellGraph, xyz: &[i32], (dx, dy): (i64, i64)) -> Vec<u32> {
        let n = cell.len();
        let at = coordinates(xyz, &cell.nodes);
        let mut by_key = (0..n).collect::<Vec<_>>();
        by_key.sort_by_key(|u| (at[*u].0 * dx + at[*u].1 * dy, cell.nodes[*u]));
        let mut side = vec![0u8; n];
        for u in &by_key[..n / 4] {
            side[*u] = 1;
        }
        for u in &by_key[n - n / 4..] {
            side[*u] = 2;
        }
        let twin = |u: usize, a: usize| {
            let v = cell.head[a] as usize;
            let at = cell.neighbours(v).binary_search(&(u as u32));
            cell.arcs(v).start + at.unwrap()
        };
        let mut flow = vec![0i8; cell.head.len()];
        let reach = loop {
            let mut from = vec![usize::MAX; n];
            let mut queue: Vec<usize> = (0..n).filter(|u| side[*u] == 1).collect();
            for u in &queue {
                from[*u] = usize::MAX - 1;
            }
            let mut end = None;
            let mut cursor = 0;
            while cursor < queue.len() && end.is_none() {
                let u = queue[cursor];
                cursor += 1;
                for a in cell.arcs(u) {
                    let v = cell.head[a] as usize;
                    if from[v] == usize::MAX && flow[a] < 1 {
                        from[v] = twin(u, a);
                        queue.push(v);
                        if side[v] == 2 {
                            end = Some(v);
                            break;
                        }
                    }
                }
            }
            let Some(mut at) = end else {
                break from
                    .iter()
                    .map(|from| *from != usize::MAX)
                    .collect::<Vec<_>>();
            };
            while from[at] != usize::MAX - 1 {
                let back = from[at];
                flow[back] -= 1;
                flow[twin(at, back)] += 1;
                at = cell.head[back] as usize;
            }
        };
        let ends = |own: bool| -> Vec<u32> {
            (0..n as u32)
                .filter(|u| reach[*u as usize] == own)
                .filter(|u| {
                    let mut next = cell.neighbours(*u as usize).iter();
                    next.any(|v| reach[*v as usize] != own)
                })
                .collect()
        };
        let (inner, outer) = (ends(true), ends(false));
        if inner.len() <= outer.len() {
            inner
        } else {
            outer
        }
    }

    /// Each direction's cut is the plain maximum flow's, no larger than its
    /// disjoint paths are many, and the separator is the first smallest.
    #[test]
    fn a_separator_is_the_smallest_plain_cut() {
        let mut cut_nodes = 0;
        let mut later = 0;
        for (size, seed) in [(6, 3), (12, 1), (12, 5), (20, 11), (30, 7), (45, 99)] {
            let (graph, xyz) = ragged(size, seed);
            let cell = whole_cell(&graph, &xyz);
            let mut work = Workspace::default();
            let mut cuts = Vec::new();
            for (direction, by) in DIRECTIONS.into_iter().enumerate() {
                let flow = InertialFlow::new(&cell, direction, &mut work);
                let mut found = flow.cut(&mut work.arrays);
                found.sort_unstable();
                assert_eq!(found, plain_cut(&cell, &xyz, by), "{size} {direction}");
                assert!(flow.disjoint <= found.len());
                assert!(flow.disjoint > 0 || found.is_empty());
                cut_nodes += found.len();
                cuts.push(found);
            }
            let best = (0..cuts.len()).min_by_key(|at| cuts[*at].len()).unwrap();
            later += usize::from(best > 0);
            let mut found = separator(&cell, &mut work);
            found.sort_unstable();
            assert_eq!(found, cuts[best], "{size}");
        }
        assert!(cut_nodes > 50, "{cut_nodes}");
        assert!(later > 0);
    }

    /// A cell's components keep its order and all arcs but the separator's.
    #[test]
    fn a_split_cell_keeps_its_arcs() {
        let (graph, xyz) = ragged(30, 7);
        let cell = whole_cell(&graph, &xyz);
        let without = separator(&cell, &mut Workspace::default());
        let gone = without
            .iter()
            .map(|local| cell.nodes[*local as usize])
            .collect::<std::collections::BTreeSet<_>>();
        let parts = cell.split(&without, &mut Workspace::default());
        let smallest = |part: &CellGraph| *part.nodes.iter().min().unwrap();
        assert!(parts.is_sorted_by_key(smallest));
        let mut nodes = gone.len();
        for part in &parts {
            nodes += part.len();
            for (local, node) in part.nodes.iter().enumerate() {
                let list = part.neighbours(local);
                assert!(list.is_sorted());
                let mut found = list
                    .iter()
                    .map(|v| part.nodes[*v as usize])
                    .collect::<Vec<_>>();
                found.sort_unstable();
                let mut expected = graph.neighbours(*node).to_vec();
                expected.retain(|w| !gone.contains(w));
                assert_eq!(found, expected);
            }
            for along in part.along.iter().filter(|_| part.len() > LEAF_CELL) {
                assert_eq!(along.len(), part.len());
            }
        }
        assert_eq!(nodes, cell.len());
    }

    /// The orders themselves, as every version of the dissection has given
    /// them: packages of the same input are the same bytes.
    #[test]
    fn orders_stay_the_same() {
        let digest = |(graph, xyz): (NodeGraph, Vec<i32>)| {
            let (order, _) = elimination_order(&graph, &xyz);
            order.iter().fold(0xcbf2_9ce4_8422_2325u64, |hash, node| {
                (hash ^ u64::from(*node)).wrapping_mul(0x100_0000_01b3)
            })
        };
        assert_eq!(
            [ragged(30, 7), ragged(90, 5), grid(100)].map(digest),
            [
                14_768_474_170_535_958_670,
                10_035_154_708_215_644_550,
                6_329_836_646_799_197_691
            ]
        );
    }

    #[test]
    fn cell_trees_are_checked() {
        let leaf = |parent, first_rank, chains_end, separator_start, end_rank| CellTreeEntry {
            parent,
            first_rank,
            chains_end,
            separator_start,
            end_rank,
        };
        // Two leaves under a root: 0..2 front, root chains 2..3, leaves
        // 3..5 and 5..8, root separator 8..10.
        let good = vec![
            leaf(2, 3, 3, 3, 5),
            leaf(2, 5, 6, 6, 8),
            leaf(NO_PARENT, 2, 3, 8, 10),
        ];
        assert!(is_cell_tree(&good, 10));
        assert!(is_cell_tree(&[], 4));
        assert!(!is_cell_tree(&good, 11));
        let cases: [fn(&mut Vec<CellTreeEntry>); 6] = [
            |tree| tree[1].first_rank = 6,
            |tree| tree[0].parent = 0,
            |tree| tree[0].parent = 5,
            |tree| tree[2].parent = 1,
            |tree| tree[1].chains_end = 9,
            |tree| tree.swap(0, 1),
        ];
        for (at, edit) in cases.iter().enumerate() {
            let mut tree = good.clone();
            edit(&mut tree);
            assert!(!is_cell_tree(&tree, 10), "case {at}");
        }
    }

    #[test]
    fn places_match_a_full_sort() {
        let mut state = 0x2545_F491_4F6C_DD1Du64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for n in [1usize, 2, 65, 1_000] {
            let nodes = (0..n as u32).map(|at| at * 7 % 1_009).collect::<Vec<_>>();
            // Many ties, and spans within and past 32 bits.
            for span in [1u64, 8, 1 << 26, 1 << 32, 1 << 40, 1 << 57] {
                let keys = (0..n)
                    .map(|_| (next() % span) as i64 - (span / 2) as i64)
                    .chain([0])
                    .take(n)
                    .collect::<Vec<_>>();
                let mut sorted = (0..n).collect::<Vec<_>>();
                sorted.sort_by_key(|local| (keys[*local] >> 8 << 8, nodes[*local]));
                let mut expected = vec![0u32; n];
                for (at, local) in sorted.iter().enumerate() {
                    expected[*local] = at as u32;
                }
                let found = places(&nodes, |local| keys[local] >> 8 << 8);
                assert_eq!(found, expected, "n {n}, span {span}");
            }
        }
    }

    #[test]
    fn a_hilbert_curve_passes_neighbours_in_turn() {
        // Undo the curve over a 32 × 32 corner: every step is one long.
        let mut at = vec![None; 1 << 10];
        for x in 0..32u32 {
            for y in 0..32u32 {
                let index = hilbert_index(x, y) as usize;
                assert!(at[index].replace((x, y)).is_none());
            }
        }
        let at = at.into_iter().map(Option::unwrap).collect::<Vec<_>>();
        for pair in at.windows(2) {
            assert_eq!(
                pair[0].0.abs_diff(pair[1].0) + pair[0].1.abs_diff(pair[1].1),
                1
            );
        }
    }
}
