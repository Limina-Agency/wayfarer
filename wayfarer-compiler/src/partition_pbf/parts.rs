//! Cutting the skeleton: into parts first when it is big, then each part
//! into containers.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};
use wayfarer_package::cch_order::{NodeGraph, cell_major_order_down_to};
use wayfarer_package::container_map::{DissectedGraph, PartitionReport, partition_graph};
use wayfarer_package::format::{fixed_xyz, unit_xyz};

use super::skeleton::{PairWriter, Skeleton, each_pair, unpack};

type Pairs = Vec<(u32, u32)>;

fn cell_of((lat, lng): (i32, i32), side: i32) -> u64 {
    (u64::from(lat.div_euclid(side) as u32) << 32) | u64::from(lng.div_euclid(side) as u32)
}

fn xyz_of((lat, lng): (i32, i32)) -> [i32; 3] {
    fixed_xyz(unit_xyz(f64::from(lat) * 1e-7, f64::from(lng) * 1e-7))
}

/// Concatenates what the folds of a parallel iterator found.
fn append<T>(mut all: Vec<T>, mut more: Vec<T>) -> Vec<T> {
    all.append(&mut more);
    all
}

/// Cuts the skeleton into parts of at most about `part_edges` edges, by the
/// graph of its nodes' coarse grid cells (see the module docs), and gives
/// each node's part in `part_of`: the part count and the cells. `None` once
/// cancelled.
pub(super) fn cut_into_parts(
    skeleton: &Skeleton,
    part_edges: u64,
    side: i32,
    part_of: &mut [u32],
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<Option<(usize, usize)>, String> {
    // The cells, in key order, and each skeleton node's. The node before is
    // mostly in the same cell.
    const PIECE: usize = 1 << 14;
    let mut keys: Vec<u64> = skeleton
        .positions
        .par_chunks(PIECE)
        .fold(FxHashSet::default, |mut found, positions| {
            let mut last = None;
            for packed in positions {
                let cell = cell_of(unpack(*packed), side);
                if last != Some(cell) {
                    found.insert(cell);
                    last = Some(cell);
                }
            }
            found
        })
        .reduce(FxHashSet::default, |a, b| {
            let (mut most, rest) = if a.len() < b.len() { (b, a) } else { (a, b) };
            most.extend(rest);
            most
        })
        .into_iter()
        .collect();
    keys.par_sort_unstable();
    let cells = keys.len();
    let cell_at: FxHashMap<u64, u32> = keys.iter().copied().zip(0..).collect();
    let weight: Vec<AtomicU64> = (0..cells).map(|_| AtomicU64::new(0)).collect();
    let mut node_cell = vec![0u32; skeleton.positions.len()];
    node_cell
        .par_chunks_mut(PIECE)
        .zip(skeleton.positions.par_chunks(PIECE))
        .zip(skeleton.edges.par_chunks(PIECE))
        .for_each(|((node_cell, positions), edges)| {
            let mut last = None;
            for ((slot, packed), edges) in node_cell.iter_mut().zip(positions).zip(edges) {
                let key = cell_of(unpack(*packed), side);
                *slot = match last {
                    Some((held, cell)) if held == key => cell,
                    _ => cell_at[&key],
                };
                last = Some((key, *slot));
                weight[*slot as usize].fetch_add(u64::from(*edges), Ordering::Relaxed);
            }
        });
    drop(cell_at);
    let weight: Vec<u64> = weight.into_iter().map(AtomicU64::into_inner).collect();
    // The skeleton pairs that join two cells (their repeats are glued
    // below), and the pairs of cells they join.
    let mut crossing: Pairs = skeleton.fold_pairs(
        Vec::new,
        |found: &mut Pairs, a, b| {
            if node_cell[a as usize] != node_cell[b as usize] {
                found.push((a, b));
            }
        },
        append,
    )?;
    let cell_pairs: Pairs = crossing
        .par_iter()
        .map(|(a, b)| {
            let (from, to) = (node_cell[*a as usize], node_cell[*b as usize]);
            (from.min(to), from.max(to))
        })
        .collect();
    if is_cancelled() {
        return Ok(None);
    }
    let centre = |cell: usize| -> (i32, i32) {
        let key = keys[cell];
        let (row, column) = ((key >> 32) as u32 as i32, key as u32 as i32);
        (row * side + side / 2, column * side + side / 2)
    };
    let graph = NodeGraph::from_pairs(cells, cell_pairs);
    let xyz: Vec<i32> = (0..cells)
        .into_par_iter()
        .flat_map_iter(|cell| xyz_of(centre(cell)))
        .collect();
    let edges_of = |cell: u32| weight[cell as usize];
    let Some((order, tree)) =
        cell_major_order_down_to(&graph, &xyz, &edges_of, part_edges, is_cancelled)
    else {
        return Ok(None);
    };
    let position_of = |cell: u32| centre(cell as usize);
    let (part, part_count) = partition_graph(
        &DissectedGraph {
            graph: &graph,
            tree: &tree,
            order: Some(&order),
            edges: &edges_of,
            position: &position_of,
            synthetic: &|_| false,
            glue: &[],
        },
        part_edges,
        &mut PartitionReport::default(),
    );
    part_of
        .par_iter_mut()
        .zip(&node_cell)
        .for_each(|(own, cell)| *own = part[*cell as usize]);
    if is_cancelled() {
        return Ok(None);
    }
    refine_parts(skeleton, &node_cell, &graph, &part, part_of)?;
    // A pair two stretches join is split by nodes the compiler makes, so
    // its ends go to one part: each group of glued nodes to its smallest
    // node's.
    crossing.par_sort_unstable();
    let mut group: FxHashMap<u32, u32> = FxHashMap::default();
    fn find(group: &mut FxHashMap<u32, u32>, mut node: u32) -> u32 {
        while let Some(up) = group.get(&node).copied() {
            if up == node {
                break;
            }
            node = up;
        }
        node
    }
    for run in crossing.chunk_by(|a, b| a == b) {
        if run.len() < 2 {
            continue;
        }
        let (a, b) = run[0];
        let (ra, rb) = (find(&mut group, a), find(&mut group, b));
        group.entry(ra).or_insert(ra);
        group.entry(rb).or_insert(rb);
        if ra != rb {
            group.insert(ra.max(rb), ra.min(rb));
        }
    }
    let nodes: Vec<u32> = group.keys().copied().collect();
    for node in nodes {
        let root = find(&mut group, node);
        part_of[node as usize] = part_of[root as usize];
    }
    Ok(Some((part_count, cells)))
}

/// Coarse cells this many steps or fewer from a boundary between two parts
/// are refined.
const REFINE_DEPTH: usize = 2;

/// Moves each boundary between two parts to a minimum cut of the skeleton
/// pairs near it: the skeleton nodes in the coarse cells of either part
/// within [`REFINE_DEPTH`] of the boundary are given to one part or the
/// other by a maximum flow from the nodes next to the first part's other
/// nodes to those next to the second's, every pair one unit (a repeated
/// pair, glued, never cut). The boundaries are moved in order of their
/// parts, those that can't touch one another at once.
fn refine_parts(
    skeleton: &Skeleton,
    node_cell: &[u32],
    graph: &NodeGraph,
    cell_part: &[u32],
    part_of: &mut [u32],
) -> Result<(), String> {
    let cells = graph.node_count();
    // Pairs of parts that meet, and the cells to refine for each.
    let mut meeting: Vec<(u32, u32)> = (0..cells as u32)
        .into_par_iter()
        .fold(FxHashSet::default, |mut found, cell| {
            for next in graph.neighbours(cell) {
                let (own, other) = (cell_part[cell as usize], cell_part[*next as usize]);
                if own < other {
                    found.insert((own, other));
                }
            }
            found
        })
        .reduce(FxHashSet::default, |mut a, b| {
            a.extend(b);
            a
        })
        .into_iter()
        .collect();
    meeting.sort_unstable();
    let bands: Vec<Vec<u32>> = meeting
        .par_iter()
        .map(|pair| refined_cells(*pair, graph, cell_part))
        .collect();
    // The boundaries each cell is refined for.
    let mut cell_bands: FxHashMap<u32, Vec<u32>> = FxHashMap::default();
    for (at, band) in bands.iter().enumerate() {
        for cell in band {
            cell_bands.entry(*cell).or_default().push(at as u32);
        }
    }
    let mut in_band = vec![false; cells];
    for cell in cell_bands.keys() {
        in_band[*cell as usize] = true;
    }
    // Every skeleton pair with an end in a band, with its repeats counted.
    let mut pairs: Pairs = skeleton.fold_pairs(
        Vec::new,
        |found: &mut Pairs, a, b| {
            if in_band[node_cell[a as usize] as usize] || in_band[node_cell[b as usize] as usize] {
                found.push((a, b));
            }
        },
        append,
    )?;
    pairs.par_sort_unstable();
    let runs: Vec<(u32, u32, u32)> = pairs
        .chunk_by(|a, b| a == b)
        .map(|run| (run[0].0, run[0].1, run.len() as u32))
        .collect();
    drop(pairs);
    // The runs of each boundary.
    let mut band_runs: Vec<Vec<u32>> = vec![Vec::new(); bands.len()];
    for (at, (a, b, _)) in runs.iter().enumerate() {
        for node in [a, b] {
            if let Some(bands) = cell_bands.get(&node_cell[*node as usize]) {
                for band in bands {
                    let runs = &mut band_runs[*band as usize];
                    if runs.last() != Some(&(at as u32)) {
                        runs.push(at as u32);
                    }
                }
            }
        }
    }
    // A boundary waits for those before it that share a part and may give a
    // node another part that its own flow looks at: one in its cells or
    // next to them.
    let mut round = vec![0usize; bands.len()];
    for (at, band) in bands.iter().enumerate() {
        let mut near: FxHashSet<u32> = FxHashSet::default();
        for cell in band {
            for next in graph.neighbours(*cell).iter().chain([cell]) {
                near.extend(cell_bands.get(next).into_iter().flatten());
            }
        }
        let (first, second) = meeting[at];
        for other in near {
            let (a, b) = meeting[other as usize];
            let shares = [a, b].iter().any(|part| [first, second].contains(part));
            if (other as usize) < at && shares {
                round[at] = round[at].max(round[other as usize] + 1);
            }
        }
    }
    for now in 0..=round.iter().copied().max().unwrap_or(0) {
        let moved: Vec<Vec<(u32, u32)>> = (0..bands.len())
            .into_par_iter()
            .with_max_len(1)
            .filter(|at| round[*at] == now)
            .map(|at| {
                let runs = band_runs[at].iter().map(|run| runs[*run as usize]);
                refine_boundary(meeting[at], &bands[at], runs, node_cell, part_of)
            })
            .collect();
        for (node, part) in moved.into_iter().flatten() {
            part_of[node as usize] = part;
        }
    }
    Ok(())
}

/// The coarse cells of either part within [`REFINE_DEPTH`] of the boundary
/// between the two, ascending.
fn refined_cells((first, second): (u32, u32), graph: &NodeGraph, cell_part: &[u32]) -> Vec<u32> {
    let cells = graph.node_count();
    let in_pair = |cell: u32| {
        let part = cell_part[cell as usize];
        part == first || part == second
    };
    let mut depth = vec![u32::MAX; cells];
    let mut queue: Vec<u32> = (0..cells as u32)
        .filter(|cell| {
            let own = cell_part[*cell as usize];
            (own == first || own == second)
                && graph.neighbours(*cell).iter().any(|next| {
                    let other = cell_part[*next as usize];
                    other != own && (other == first || other == second)
                })
        })
        .collect();
    for cell in &queue {
        depth[*cell as usize] = 0;
    }
    let mut at = 0;
    while at < queue.len() {
        let cell = queue[at];
        at += 1;
        let next_depth = depth[cell as usize] + 1;
        if next_depth as usize > REFINE_DEPTH {
            continue;
        }
        for next in graph.neighbours(cell) {
            if depth[*next as usize] == u32::MAX && in_pair(*next) {
                depth[*next as usize] = next_depth;
                queue.push(*next);
            }
        }
    }
    queue.sort_unstable();
    queue
}

/// The part of each node in the cells `band` of the parts `first` and
/// `second` after the boundary between them moved; none when nothing holds
/// it on either side. `runs` are the skeleton pairs with an end in those
/// cells, with their repeats.
fn refine_boundary(
    (first, second): (u32, u32),
    band: &[u32],
    runs: impl Iterator<Item = (u32, u32, u32)>,
    node_cell: &[u32],
    part_of: &[u32],
) -> Vec<(u32, u32)> {
    let in_this_band = |node: u32| {
        (part_of[node as usize] == first || part_of[node as usize] == second)
            && band.binary_search(&node_cell[node as usize]).is_ok()
    };
    let mut local: FxHashMap<u32, u32> = FxHashMap::default();
    let mut nodes: Vec<u32> = Vec::new();
    let mut local_of = |node: u32, nodes: &mut Vec<u32>| -> u32 {
        *local.entry(node).or_insert_with(|| {
            nodes.push(node);
            nodes.len() as u32 - 1
        })
    };
    // Arcs as (from, to, capacity), the terminals named after.
    let mut arcs: Vec<(u32, u32, i32, bool)> = Vec::new();
    for (a, b, repeats) in runs {
        let (inside_a, inside_b) = (in_this_band(a), in_this_band(b));
        let capacity = if repeats > 1 { FLOW_INFINITE } else { 1 };
        match (inside_a, inside_b) {
            (true, true) => {
                let (a, b) = (local_of(a, &mut nodes), local_of(b, &mut nodes));
                arcs.push((a, b, capacity, false));
            }
            (true, false) | (false, true) => {
                let (inside, outside) = if inside_a { (a, b) } else { (b, a) };
                let side = part_of[outside as usize];
                if side == first || side == second {
                    let inside = local_of(inside, &mut nodes);
                    arcs.push((inside, u32::from(side == second), FLOW_INFINITE, true));
                }
            }
            (false, false) => {}
        }
    }
    if !arcs.iter().any(|arc| arc.3 && arc.1 == 0) || !arcs.iter().any(|arc| arc.3 && arc.1 == 1) {
        return Vec::new();
    }
    let n = nodes.len() as u32;
    let (source, sink) = (n, n + 1);
    let edges: Vec<(u32, u32, i32)> = arcs
        .into_iter()
        .map(|(a, b, capacity, terminal)| {
            if terminal {
                (a, if b == 0 { source } else { sink }, capacity)
            } else {
                (a, b, capacity)
            }
        })
        .collect();
    let source_side = min_cut_source_side(n as usize + 2, &edges, source, sink);
    nodes
        .into_iter()
        .zip(source_side)
        .map(|(node, source_side)| (node, if source_side { first } else { second }))
        .collect()
}

const FLOW_INFINITE: i32 = 1 << 28;

/// The nodes on the source side of a minimum cut of the undirected graph
/// `edges` (each with its capacity both ways): those the source reaches in
/// the residual graph of a maximum flow, whichever it is.
///
/// The flow is found in rounds of one depth-first search each, which goes on
/// from the source after each path it finds and comes to no node twice. A
/// band of road network along a boundary is thousands of nodes long, so
/// that a search by path length (Dinic's), one length a round, takes
/// hundreds of rounds where this takes tens.
fn min_cut_source_side(n: usize, edges: &[(u32, u32, i32)], source: u32, sink: u32) -> Vec<bool> {
    let mut first = vec![0u32; n + 1];
    for (a, b, _) in edges {
        first[*a as usize + 1] += 1;
        first[*b as usize + 1] += 1;
    }
    for at in 0..n {
        first[at + 1] += first[at];
    }
    let arcs = first[n] as usize;
    let mut head = vec![0u32; arcs];
    let mut twin = vec![0u32; arcs];
    let mut residual = vec![0i32; arcs];
    let mut fill = first.clone();
    for (a, b, capacity) in edges {
        let (p, q) = (fill[*a as usize], fill[*b as usize]);
        fill[*a as usize] += 1;
        fill[*b as usize] += 1;
        head[p as usize] = *b;
        head[q as usize] = *a;
        twin[p as usize] = q;
        twin[q as usize] = p;
        residual[p as usize] = *capacity;
        residual[q as usize] = *capacity;
    }
    // The round each node was last come to in, and the arc it goes on from.
    let mut seen = vec![0u32; n];
    let mut current = vec![0u32; n];
    let mut path: Vec<u32> = Vec::new();
    for round in 1.. {
        current.copy_from_slice(&first[..n]);
        seen[source as usize] = round;
        let mut node = source as usize;
        let mut found = false;
        loop {
            let ahead = (current[node]..first[node + 1]).find(|arc| {
                let next = head[*arc as usize];
                residual[*arc as usize] > 0 && seen[next as usize] != round
            });
            current[node] = ahead.unwrap_or(first[node + 1]);
            let Some(arc) = ahead else {
                // A dead end: retreat.
                let Some(arc) = path.pop() else {
                    break;
                };
                node = head[twin[arc as usize] as usize] as usize;
                continue;
            };
            path.push(arc);
            let next = head[arc as usize];
            if next != sink {
                seen[next as usize] = round;
                node = next as usize;
                continue;
            }
            found = true;
            let push = path
                .iter()
                .map(|arc| residual[*arc as usize])
                .min()
                .unwrap_or(0);
            for arc in path.drain(..) {
                residual[arc as usize] -= push;
                residual[twin[arc as usize] as usize] += push;
            }
            node = source as usize;
        }
        if !found {
            return seen.iter().map(|last| *last == round).collect();
        }
    }
    unreachable!("a flow is at most the capacities' sum")
}

/// The skeleton by part: each part's nodes, and its pairs in terms of them.
pub(super) struct Parts {
    /// Where each part's nodes start in `members`, and the end.
    starts: Vec<u32>,
    /// The nodes of each part, ascending.
    members: Vec<u32>,
    /// Each part's pairs, as positions among its nodes, in pieces
    /// ([`each_pair`]).
    pairs: Vec<Vec<Vec<u8>>>,
    /// The pairs between two parts.
    between: Pairs,
}

/// The containers of a skeleton: numbered by their smallest node.
pub(super) struct Containers {
    /// Each skeleton node's.
    pub label: Vec<u32>,
    /// The containers each shares a pair with.
    pub neighbours: Vec<Vec<u32>>,
    /// The pairs between two containers.
    pub cut_pairs: usize,
    pub report: PartitionReport,
}

/// Pairs of containers that share a skeleton pair, and the skeleton pairs
/// they share.
type Shared = (FxHashSet<(u32, u32)>, usize);

fn merge_shared((mut a, cut_a): Shared, (b, cut_b): Shared) -> Shared {
    a.extend(b);
    (a, cut_a + cut_b)
}

impl Parts {
    /// Every skeleton node is in part `part_of` of `count`.
    pub(super) fn new(
        skeleton: &Skeleton,
        part_of: Vec<u32>,
        count: usize,
    ) -> Result<Self, String> {
        // Where each piece of the nodes puts those of each part.
        const PIECE: usize = 1 << 16;
        let mut places: Vec<Vec<u32>> = part_of
            .par_chunks(PIECE)
            .map(|parts| {
                let mut counts = vec![0u32; count];
                for part in parts {
                    counts[*part as usize] += 1;
                }
                counts
            })
            .collect();
        let mut starts = Vec::with_capacity(count + 1);
        let mut next = 0u32;
        for part in 0..count {
            starts.push(next);
            for places in &mut places {
                next += std::mem::replace(&mut places[part], next);
            }
        }
        starts.push(next);
        let members: Vec<AtomicU32> = part_of.iter().map(|_| AtomicU32::new(0)).collect();
        // Each node's position in `members` takes its part's place.
        let mut position = part_of;
        position
            .par_chunks_mut(PIECE)
            .zip(&mut places)
            .enumerate()
            .for_each(|(piece, (nodes, places))| {
                for (node, slot) in (piece * PIECE..).zip(nodes) {
                    let place = &mut places[*slot as usize];
                    members[*place as usize].store(node as u32, Ordering::Relaxed);
                    *slot = *place;
                    *place += 1;
                }
            });
        let found: Vec<(Vec<PairWriter>, Pairs)> = skeleton.map_pairs(|blocks| {
            let mut pairs: Vec<PairWriter> = Vec::new();
            pairs.resize_with(count, PairWriter::default);
            let mut between = Vec::new();
            let mut own = 0;
            blocks.each(&mut |a, b| {
                let (at, to) = (position[a as usize], position[b as usize]);
                if !(starts[own]..starts[own + 1]).contains(&at) {
                    own = starts.partition_point(|start| *start <= at) - 1;
                }
                let start = starts[own];
                if (start..starts[own + 1]).contains(&to) {
                    pairs[own].push(at - start, to - start);
                } else {
                    between.push((a, b));
                }
            })?;
            Ok((pairs, between))
        })?;
        drop(position);
        let mut pairs = vec![Vec::with_capacity(found.len()); count];
        let mut between = Vec::new();
        for (own, more) in found {
            for (pairs, piece) in pairs.iter_mut().zip(own) {
                pairs.push(piece.finish());
            }
            between.extend(more);
        }
        Ok(Self {
            starts,
            members: members.into_iter().map(AtomicU32::into_inner).collect(),
            pairs,
            between,
        })
    }

    /// Cuts each part into containers of at most about `container_edges`
    /// edges; `None` once cancelled.
    pub(super) fn cut(
        self,
        skeleton: &Skeleton,
        container_edges: u64,
        is_cancelled: &(dyn Fn() -> bool + Sync),
        on_event: &(dyn Fn(&str) + Sync),
    ) -> Option<Containers> {
        let part_count = self.pairs.len();
        let label: Vec<AtomicU32> = self.members.iter().map(|_| AtomicU32::new(0)).collect();
        // The biggest part first, so that the last ones end together.
        let mut parts: Vec<(usize, Vec<Vec<u8>>)> = self.pairs.into_iter().enumerate().collect();
        let nodes_of = |part: usize| (self.starts[part + 1] - self.starts[part]) as usize;
        parts.sort_by_key(|(part, _)| nodes_of(*part));
        let at_once = parts_at_once(parts.last().map_or(0, |(part, _)| nodes_of(*part)));
        let cutting = Cutting {
            skeleton,
            starts: &self.starts,
            members: &self.members,
            container_edges,
            is_cancelled,
            on_event,
            label: &label,
            started: AtomicUsize::new(0),
            count: AtomicU32::new(0),
            parts: Mutex::new(parts),
            done: Mutex::new((
                Shared::default(),
                vec![PartitionReport::default(); part_count],
            )),
        };
        rayon::scope(|scope| {
            for _ in 0..at_once {
                scope.spawn(|scope| cutting.cut_next(scope));
            }
        });
        let count = cutting.count.into_inner();
        let (mut shared, reports) = cutting.done.into_inner().expect("no panic under the lock");
        if is_cancelled() {
            return None;
        }
        let mut report = PartitionReport::default();
        for own in reports {
            report.cells = own.cells;
            report.merged += own.merged;
            report.filled_nodes += own.filled_nodes;
            report.moved_nodes += own.moved_nodes;
        }
        let mut label: Vec<u32> = label.into_iter().map(AtomicU32::into_inner).collect();
        for (a, b) in &self.between {
            let (own, other) = (label[*a as usize], label[*b as usize]);
            shared.0.insert((own.min(other), own.max(other)));
            shared.1 += 1;
        }
        let number = number_by_first(&mut label, count as usize);
        let mut neighbours = vec![Vec::new(); count as usize];
        for (a, b) in shared.0 {
            let (a, b) = (number[a as usize], number[b as usize]);
            neighbours[a as usize].push(b);
            neighbours[b as usize].push(a);
        }
        Some(Containers {
            label,
            neighbours,
            cut_pairs: shared.1,
            report,
        })
    }
}

/// About what cutting a part takes per node of it while it goes on: its
/// graph and the dissection's copies of it, its nodes' places and order.
const CUT_BYTES_PER_NODE: u64 = 120;

/// How many parts of up to `nodes` nodes to cut at once: a dissection keeps
/// about two threads busy, so half as many as there are threads, if they
/// fit in half the memory available.
fn parts_at_once(nodes: usize) -> usize {
    let wanted = rayon::current_num_threads().div_ceil(2);
    let room = crate::memory::memory_available().map_or(wanted, |bytes| {
        (bytes / 2 / (nodes as u64 * CUT_BYTES_PER_NODE).max(1)) as usize
    });
    wanted.min(room).max(1)
}

/// The parts being cut, some at once ([`Parts::cut`]).
struct Cutting<'a> {
    skeleton: &'a Skeleton,
    starts: &'a [u32],
    members: &'a [u32],
    container_edges: u64,
    is_cancelled: &'a (dyn Fn() -> bool + Sync),
    on_event: &'a (dyn Fn(&str) + Sync),
    /// Each skeleton node's container, as numbered so far.
    label: &'a [AtomicU32],
    started: AtomicUsize,
    /// The containers so far.
    count: AtomicU32,
    /// The parts not begun, with their pairs; the last is next.
    parts: Mutex<Vec<(usize, Vec<Vec<u8>>)>>,
    /// The containers that share pairs, and what each part's cut did.
    done: Mutex<(Shared, Vec<PartitionReport>)>,
}

impl Cutting<'_> {
    /// Cuts the next part, then goes on with the one after it as another
    /// task: a thread that takes this one up while it waits within another
    /// part goes back to that part in between.
    fn cut_next<'s>(&'s self, scope: &rayon::Scope<'s>) {
        let next = self.parts.lock().expect("no panic under the lock").pop();
        let Some((part, pairs)) = next else {
            return;
        };
        match self.starts.len() - 1 {
            1 => (self.on_event)("dissecting the road skeleton"),
            of => {
                let at = self.started.fetch_add(1, Ordering::Relaxed) + 1;
                (self.on_event)(&format!("dissecting part {at} of {of}"));
            }
        }
        let members = &self.members[self.starts[part] as usize..self.starts[part + 1] as usize];
        let Some(cut) = cut_part(
            self.skeleton,
            members,
            pairs,
            self.container_edges,
            self.is_cancelled,
        ) else {
            return;
        };
        let first = self.count.fetch_add(cut.count as u32, Ordering::Relaxed);
        members.par_iter().zip(cut.label).for_each(|(node, own)| {
            self.label[*node as usize].store(first + own, Ordering::Relaxed);
        });
        {
            let mut done = self.done.lock().expect("no panic under the lock");
            let ((shared, cut_pairs), reports) = &mut *done;
            shared.extend(cut.shared.0.iter().map(|(a, b)| (first + a, first + b)));
            *cut_pairs += cut.shared.1;
            reports[part] = cut.report;
        }
        if !(self.is_cancelled)() {
            scope.spawn(|scope| self.cut_next(scope));
        }
    }
}

/// Numbers the labels `0..count` by the first node each is on, in `label`
/// and as returned.
fn number_by_first(label: &mut [u32], count: usize) -> Vec<u32> {
    let first: Vec<AtomicU32> = (0..count).map(|_| AtomicU32::new(u32::MAX)).collect();
    label.par_iter().enumerate().for_each(|(node, own)| {
        let first = &first[*own as usize];
        if first.load(Ordering::Relaxed) > node as u32 {
            first.fetch_min(node as u32, Ordering::Relaxed);
        }
    });
    let first: Vec<u32> = first.into_iter().map(AtomicU32::into_inner).collect();
    let mut order: Vec<u32> = (0..count as u32).collect();
    order.sort_unstable_by_key(|own| first[*own as usize]);
    let mut number = vec![0u32; count];
    for (at, own) in order.into_iter().enumerate() {
        number[own as usize] = at as u32;
    }
    label
        .par_iter_mut()
        .for_each(|own| *own = number[*own as usize]);
    number
}

/// A part cut into `count` containers.
struct CutPart {
    /// Each of its nodes' container.
    label: Vec<u32>,
    count: usize,
    shared: Shared,
    report: PartitionReport,
}

/// Cuts the part of the skeleton nodes `members` with `pairs` between them
/// ([`Parts::pairs`]); `None` once cancelled.
fn cut_part(
    skeleton: &Skeleton,
    members: &[u32],
    pairs: Vec<Vec<u8>>,
    container_edges: u64,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Option<CutPart> {
    let mut pairs: Pairs = pairs
        .into_par_iter()
        .flat_map_iter(|bytes| {
            let mut found = Vec::new();
            each_pair(&bytes, |a, b| found.push((a.min(b), a.max(b))));
            found
        })
        .collect();
    pairs.par_sort_unstable();
    // Two stretches joining one pair: the compiler splits them with nodes
    // of its own, which can't end a cut pair.
    let glue: Pairs = pairs
        .chunk_by(|a, b| a == b)
        .filter(|run| run.len() > 1)
        .map(|run| run[0])
        .collect();
    let graph = NodeGraph::from_pairs(members.len(), pairs);
    let position_of = |node: u32| skeleton.position(members[node as usize]);
    let xyz: Vec<i32> = (0..members.len() as u32)
        .into_par_iter()
        .flat_map_iter(|node| xyz_of(position_of(node)))
        .collect();
    let edges_of = |node: u32| u64::from(skeleton.edges[members[node as usize] as usize]);
    let (order, tree) =
        cell_major_order_down_to(&graph, &xyz, &edges_of, container_edges, is_cancelled)?;
    drop(xyz);
    let mut report = PartitionReport::default();
    let (label, count) = partition_graph(
        &DissectedGraph {
            graph: &graph,
            tree: &tree,
            order: Some(&order),
            edges: &edges_of,
            position: &position_of,
            synthetic: &|_| false,
            glue: &glue,
        },
        container_edges,
        &mut report,
    );
    drop((order, tree));
    // The pairs between two containers: none of them is a repeated one.
    debug_assert!(
        glue.iter()
            .all(|(a, b)| label[*a as usize] == label[*b as usize])
    );
    let shared = (0..members.len() as u32)
        .into_par_iter()
        .fold(Shared::default, |mut shared, node| {
            let own = label[node as usize];
            for next in graph.neighbours(node) {
                let other = label[*next as usize];
                if node < *next && own != other {
                    shared.0.insert((own.min(other), own.max(other)));
                    shared.1 += 1;
                }
            }
            shared
        })
        .reduce(Shared::default, merge_shared);
    Some(CutPart {
        label,
        count,
        shared,
        report,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_minimum_cut_keeps_the_side_the_source_reaches() {
        let (source, sink) = (4, 5);
        let inf = FLOW_INFINITE;
        let square = [
            (0, 2, 1),
            (2, 3, 1),
            (1, 3, 1),
            (source, 0, inf),
            (3, sink, inf),
        ];
        let mut edges = square.to_vec();
        edges.push((0, 1, 1));
        assert_eq!(
            min_cut_source_side(6, &edges, source, sink),
            vec![true, false, false, false, true, false]
        );
        // A glued pair is never cut.
        edges.pop();
        edges.push((0, 1, inf));
        assert_eq!(
            min_cut_source_side(6, &edges, source, sink),
            vec![true, true, false, false, true, false]
        );
    }

    #[test]
    fn labels_are_numbered_by_their_first_node() {
        let mut label = vec![2, 2, 0, 3, 0, 1, 2];
        assert_eq!(number_by_first(&mut label, 4), [1, 3, 0, 2]);
        assert_eq!(label, [0, 0, 1, 2, 1, 3, 0]);
    }
}
