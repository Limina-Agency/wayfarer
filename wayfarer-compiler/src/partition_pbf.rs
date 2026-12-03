//! Cutting an OSM extract into a container map without compiling it
//! (`docs/design/format-3.md`, section 6), for datasets too big to compile
//! whole, such as a continent.
//!
//! The extract's road ways (the compile's own filter) give a skeleton: its
//! nodes are the road nodes that end a way or are shared by two ways (or
//! twice by one), its node pairs the stretches of way between two of them,
//! which are about the edges a compile makes. The skeleton is ordered by the
//! compiler's own nested dissection and cut by
//! [`wayfarer_package::container_map::partition_graph`], as a package is.
//! Every other road node takes the container of the skeleton node before it
//! on its way, so a cut stretch is cut at its last segment, and the map
//! records every road node's position and container
//! ([`wayfarer_package::container_map::build_map`]). The dataset hash is
//! the extract's blake3.
//!
//! A skeleton bigger than [`PbfPartitionOptions::part_edges`] is first cut
//! into parts: the skeleton's nodes are grouped by a coarse grid
//! ([`COARSE_CELL_E7`]), the graph of the groups is dissected and cut as the
//! skeleton would be, and each part is then dissected and cut on its own, so
//! that no dissection holds more than about one part. Containers never span
//! two parts. The extract's ways and road nodes are held compactly
//! (`road_extract`), the nodes' locations in a temporary file.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::Instant;

use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use wayfarer_package::CancelToken;
use wayfarer_package::cch_order::{NodeGraph, cell_major_order_until};
use wayfarer_package::container_map::{
    ContainerMap, DissectedGraph, MAP_CELL_E7, MapNodes, PartitionReport, build_map,
    partition_graph,
};
use wayfarer_package::format::{fixed_xyz, unit_xyz};

use crate::road_extract::{
    NodeCoords, NodeIds, PackedWays, fold_ways, locate_road_nodes, read_road_ways, road_node_ids,
};

/// The side of the coarse grid that groups skeleton nodes before a big
/// skeleton is cut into parts: 0.02°.
pub const COARSE_CELL_E7: i32 = 200_000;
/// The default [`PbfPartitionOptions::part_edges`]: a skeleton about one and
/// a half times Poland's.
pub const DEFAULT_PART_EDGES: u64 = 40_000_000;
/// The default [`PbfPartitionOptions::nodes_per_pass`].
pub const DEFAULT_NODES_PER_PASS: usize = 128 << 20;

/// Marks a skeleton node's part in the label array until its part is cut.
const PART_BIT: u32 = 1 << 31;

/// How [`partition_pbf`] cuts an extract.
#[derive(Debug, Clone)]
pub struct PbfPartitionOptions {
    /// Containers of at most about this many edges.
    pub container_edges: u64,
    pub threads: usize,
    /// A skeleton of more edges (twice its node pairs) is first cut into
    /// parts of at most about this many (see the module docs).
    pub part_edges: u64,
    /// Road nodes located per read of the extract's nodes: each takes
    /// about 17 bytes while it is read.
    pub nodes_per_pass: usize,
    /// Where the road nodes' locations are kept while the extract is cut.
    pub temp_dir: PathBuf,
    /// The coarse grid's side for the cut into parts, in 1e-7 degrees.
    pub coarse_cell_e7: i32,
}

impl PbfPartitionOptions {
    pub fn new(container_edges: u64) -> Self {
        Self {
            container_edges,
            threads: std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get),
            part_edges: DEFAULT_PART_EDGES,
            nodes_per_pass: DEFAULT_NODES_PER_PASS,
            temp_dir: std::env::temp_dir(),
            coarse_cell_e7: COARSE_CELL_E7,
        }
    }
}

/// What [`partition_pbf`] did.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PbfPartitionReport {
    pub way_count: usize,
    /// Road nodes, and the ones the extract holds no location for.
    pub node_count: usize,
    pub missing_node_count: usize,
    pub skeleton_node_count: usize,
    pub skeleton_pair_count: usize,
    /// Parts the skeleton was cut into first (1: none), and the coarse grid
    /// cells that cut grouped its nodes in.
    pub part_count: usize,
    pub coarse_cell_count: usize,
    pub container_count: usize,
    pub dissection_cells: usize,
    pub merged: usize,
    pub filled_node_count: usize,
    /// Skeleton node pairs between two containers.
    pub cut_pair_count: usize,
    pub cell_run_count: usize,
    pub exception_count: usize,
    pub occupied_cell_count: usize,
    pub mixed_cell_count: usize,
    pub read_ms: u128,
    pub locate_ms: u128,
    pub dissect_ms: u128,
    pub map_ms: u128,
}

fn bit(bits: &[u64], at: usize) -> bool {
    bits[at / 64] >> (at % 64) & 1 != 0
}

/// Cuts `input` into containers (see the module docs).
pub fn partition_pbf(
    input: &Path,
    options: &PbfPartitionOptions,
    cancel: &CancelToken,
    on_event: &(dyn Fn(&str) + Sync),
) -> Result<(ContainerMap, PbfPartitionReport), String> {
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(options.threads.max(1))
        .build()
        .map_err(|error| error.to_string())?;
    pool.install(|| partition_in_pool(input, options, cancel, on_event))
}

/// The road skeleton: which road nodes are in it, and each one's rank
/// among them (its skeleton index).
struct Skeleton {
    bits: Vec<u64>,
    rank_before: Vec<u32>,
    count: usize,
}

impl Skeleton {
    fn index(&self, at: usize) -> Option<u32> {
        bit(&self.bits, at).then(|| {
            let below = self.bits[at / 64] & ((1u64 << (at % 64)) - 1);
            self.rank_before[at / 64] + below.count_ones()
        })
    }

    /// `each` of every skeleton node's road node, in skeleton order.
    fn map_nodes<T: Send>(&self, each: impl Fn(usize) -> T + Sync) -> Vec<T> {
        self.bits
            .par_iter()
            .enumerate()
            .fold(Vec::new, |mut found, (word, bits)| {
                let mut rest = *bits;
                while rest != 0 {
                    found.push(each(word * 64 + rest.trailing_zeros() as usize));
                    rest &= rest - 1;
                }
                found
            })
            .reduce(Vec::new, append)
    }

    /// Each skeleton node's road node, in skeleton order, for those `keep`
    /// accepts (by skeleton index).
    fn road_nodes(&self, keep: impl Fn(u32) -> bool + Sync) -> Vec<(u32, u32)> {
        self.bits
            .par_iter()
            .enumerate()
            .fold(Vec::new, |mut found, (word, bits)| {
                let mut rest = *bits;
                let mut index = self.rank_before[word];
                while rest != 0 {
                    let offset = rest.trailing_zeros() as usize;
                    if keep(index) {
                        found.push((index, (word * 64 + offset) as u32));
                    }
                    index += 1;
                    rest &= rest - 1;
                }
                found
            })
            .reduce(Vec::new, append)
    }
}

/// The road nodes of a way's refs that the extract locates, as positions in
/// `ids`.
fn located(ids: &NodeIds, coords: &NodeCoords, refs: &[i64], out: &mut Vec<u32>) {
    out.clear();
    out.extend(
        refs.iter()
            .filter_map(|id| ids.index_of(*id))
            .filter(|at| coords.get(*at).is_some())
            .map(|at| at as u32),
    );
}

/// Calls `each` with every skeleton pair of a way (skeleton indexes,
/// smaller first): consecutive skeleton nodes, unless the same.
fn way_pairs(skeleton: &Skeleton, nodes: &[u32], mut each: impl FnMut(u32, u32)) {
    let mut previous: Option<u32> = None;
    for at in nodes {
        let Some(node) = skeleton.index(*at as usize) else {
            continue;
        };
        if let Some(before) = previous
            && before != node
        {
            each(before.min(node), before.max(node));
        }
        previous = Some(node);
    }
}

type Pairs = Vec<(u32, u32)>;

fn append<T>(mut a: Vec<T>, mut b: Vec<T>) -> Vec<T> {
    a.append(&mut b);
    a
}

fn cell_of((lat, lng): (i32, i32), side: i32) -> u64 {
    (u64::from(lat.div_euclid(side) as u32) << 32) | u64::from(lng.div_euclid(side) as u32)
}

fn xyz_of((lat, lng): (i32, i32)) -> [i32; 3] {
    fixed_xyz(unit_xyz(f64::from(lat) * 1e-7, f64::from(lng) * 1e-7))
}

fn partition_in_pool(
    input: &Path,
    options: &PbfPartitionOptions,
    cancel: &CancelToken,
    on_event: &(dyn Fn(&str) + Sync),
) -> Result<(ContainerMap, PbfPartitionReport), String> {
    let cancelled = || "cancelled".to_string();
    let is_cancelled = || cancel.is_cancelled();
    let threads = options.threads.max(1);
    let container_edges = options.container_edges.max(1);
    let mut report = PbfPartitionReport::default();
    let started = Instant::now();
    on_event("reading the road ways");
    let mut ways = PackedWays::new(false);
    let hash = std::thread::scope(|scope| {
        let hashing = scope.spawn(|| hash_file(input));
        let read = read_road_ways(input, threads, &mut ways, None, &is_cancelled);
        let hash = hashing.join().expect("the hash thread");
        read.map(|()| hash)
    })?;
    let dataset_hash = hash.map_err(|error| format!("{}: {error}", input.display()))?;
    report.way_count = ways.len();
    let (ids, shared) = road_node_ids(&ways);
    report.read_ms = started.elapsed().as_millis();
    if cancel.is_cancelled() {
        return Err(cancelled());
    }

    let located_at = Instant::now();
    on_event("locating the road nodes");
    let (coords, _) = locate_road_nodes(
        input,
        &ids,
        threads,
        &options.temp_dir,
        options.nodes_per_pass,
        None,
        &is_cancelled,
    )?;
    let node_count = ids.len();
    report.node_count = node_count;
    report.missing_node_count = (0..node_count)
        .into_par_iter()
        .filter(|at| coords.get(*at).is_none())
        .count();
    let position = |at: u32| coords.get(at as usize).expect("a located node");
    // Skeleton nodes: shared, or the first or last located node of a way;
    // located either way.
    let mut bits = shared;
    let ends = fold_ways(
        &ways,
        || (Vec::new(), Vec::new()),
        |(ends, buffer): &mut (Vec<u32>, Vec<u32>), way| {
            located(&ids, &coords, way.refs, buffer);
            if let (Some(first), Some(last)) = (buffer.first(), buffer.last()) {
                ends.push(*first);
                ends.push(*last);
            }
        },
        |a, b| (append(a.0, b.0), Vec::new()),
    )
    .0;
    for at in ends {
        bits[at as usize / 64] |= 1 << (at % 64);
    }
    bits.par_iter_mut().enumerate().for_each(|(word, bits)| {
        let mut rest = *bits;
        while rest != 0 {
            let offset = rest.trailing_zeros() as usize;
            if coords.get(word * 64 + offset).is_none() {
                *bits &= !(1 << offset);
            }
            rest &= rest - 1;
        }
    });
    let mut rank_before = Vec::with_capacity(bits.len());
    let mut skeleton_count = 0u32;
    for word in &bits {
        rank_before.push(skeleton_count);
        skeleton_count += word.count_ones();
    }
    let skeleton = Skeleton {
        bits,
        rank_before,
        count: skeleton_count as usize,
    };
    report.skeleton_node_count = skeleton.count;
    // Pairs per skeleton node (repeats counted), the size of containers.
    let edges: Vec<AtomicU16> = (0..skeleton.count).map(|_| AtomicU16::new(0)).collect();
    let pair_count = fold_ways(
        &ways,
        || (0usize, Vec::new()),
        |(count, buffer): &mut (usize, Vec<u32>), way| {
            located(&ids, &coords, way.refs, buffer);
            way_pairs(&skeleton, buffer, |a, b| {
                *count += 1;
                for node in [a, b] {
                    let _ = edges[node as usize].try_update(
                        Ordering::Relaxed,
                        Ordering::Relaxed,
                        |edges| edges.checked_add(1),
                    );
                }
            });
        },
        |a, b| (a.0 + b.0, Vec::new()),
    )
    .0;
    let edges: Vec<u16> = edges.into_iter().map(AtomicU16::into_inner).collect();
    report.skeleton_pair_count = pair_count;
    if cancel.is_cancelled() {
        return Err(cancelled());
    }

    // Each skeleton node's part, marked, until its part is cut.
    let total_edges: u64 = edges.par_iter().map(|edges| u64::from(*edges)).sum();
    let mut label = vec![PART_BIT; skeleton.count];
    let part_count = if total_edges > options.part_edges.max(container_edges) {
        on_event("cutting the skeleton into parts");
        let (parts, cells) = cut_into_parts(
            &ways,
            &ids,
            &coords,
            &skeleton,
            &edges,
            options.part_edges,
            options.coarse_cell_e7.max(1),
            &mut label,
            &is_cancelled,
        )
        .ok_or_else(cancelled)?;
        report.coarse_cell_count = cells;
        parts
    } else {
        1
    };
    report.part_count = part_count;
    report.locate_ms = located_at.elapsed().as_millis();
    if cancel.is_cancelled() {
        return Err(cancelled());
    }

    let dissected_at = Instant::now();
    let mut count = 0u32;
    let mut partition_report = PartitionReport::default();
    for part in 0..part_count as u32 {
        if part_count > 1 {
            on_event(&format!("dissecting part {} of {part_count}", part + 1));
        } else {
            on_event("dissecting the road skeleton");
        }
        let mark = PART_BIT | part;
        let members = skeleton.road_nodes(|index| label[index as usize] == mark);
        let local = |index: u32| -> Option<u32> {
            members
                .binary_search_by_key(&index, |(index, _)| *index)
                .ok()
                .map(|at| at as u32)
        };
        let label_ref = &label;
        let mut pairs = fold_ways(
            &ways,
            || (Vec::new(), Vec::new()),
            |(pairs, buffer): &mut (Vec<(u32, u32)>, Vec<u32>), way| {
                located(&ids, &coords, way.refs, buffer);
                way_pairs(&skeleton, buffer, |a, b| {
                    if label_ref[a as usize] == mark && label_ref[b as usize] == mark {
                        let (a, b) = (local(a).expect("a member"), local(b).expect("a member"));
                        pairs.push((a.min(b), a.max(b)));
                    }
                });
            },
            |a, b| (append(a.0, b.0), Vec::new()),
        )
        .0;
        pairs.par_sort_unstable();
        // Two stretches joining one pair: the compiler splits them with
        // nodes of its own, which can't end a cut pair.
        let glue: Vec<(u32, u32)> = pairs
            .chunk_by(|a, b| a == b)
            .filter(|run| run.len() > 1)
            .map(|run| run[0])
            .collect();
        let graph = NodeGraph::from_pairs(members.len(), pairs);
        let xyz: Vec<i32> = members
            .par_iter()
            .flat_map_iter(|(_, at)| xyz_of(position(*at)))
            .collect();
        let (order, tree, _) =
            cell_major_order_until(&graph, &xyz, &is_cancelled).ok_or_else(cancelled)?;
        drop(xyz);
        let edges_of = |node: u32| u64::from(edges[members[node as usize].0 as usize]);
        let position_of = |node: u32| position(members[node as usize].1);
        let (part_label, part_containers) = partition_graph(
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
            &mut partition_report,
        );
        drop((order, tree, graph));
        for ((index, _), own) in members.iter().zip(part_label) {
            label[*index as usize] = count + own;
        }
        count += part_containers as u32;
        if cancel.is_cancelled() {
            return Err(cancelled());
        }
    }
    // Containers numbered by their smallest skeleton node.
    let mut number = vec![u32::MAX; count as usize];
    let mut next = 0u32;
    for own in &mut label {
        let slot = &mut number[*own as usize];
        if *slot == u32::MAX {
            *slot = next;
            next += 1;
        }
        *own = *slot;
    }
    drop(number);
    let count = count as usize;
    // Neighbours: containers that share a pair.
    let (neighbour_pairs, cut_pairs) = fold_ways(
        &ways,
        || (FxHashSet::default(), 0usize, Vec::new()),
        |(found, cut, buffer): &mut (FxHashSet<(u32, u32)>, usize, Vec<u32>), way| {
            located(&ids, &coords, way.refs, buffer);
            way_pairs(&skeleton, buffer, |a, b| {
                let (own, other) = (label[a as usize], label[b as usize]);
                if own != other {
                    *cut += 1;
                    found.insert((own, other));
                    found.insert((other, own));
                }
            });
        },
        |mut a, b| {
            a.0.extend(b.0);
            (a.0, a.1 + b.1, Vec::new())
        },
    )
    .into_split();
    let mut neighbours = vec![Vec::new(); count];
    for (own, other) in neighbour_pairs {
        neighbours[own as usize].push(other);
    }
    report.dissect_ms = dissected_at.elapsed().as_millis();
    if cancel.is_cancelled() {
        return Err(cancelled());
    }

    let mapped_at = Instant::now();
    on_event("writing the map");
    let map = build_map(
        &Nodes {
            ways: &ways,
            ids: &ids,
            coords: &coords,
            skeleton: &skeleton,
            label: &label,
            edges: &edges,
        },
        count,
        neighbours,
        &dataset_hash,
        container_edges,
        MAP_CELL_E7,
        &mut partition_report,
    );
    report.map_ms = mapped_at.elapsed().as_millis();
    report.container_count = count;
    report.dissection_cells = partition_report.cells;
    report.merged = partition_report.merged;
    report.filled_node_count = partition_report.filled_nodes;
    report.cut_pair_count = cut_pairs;
    report.cell_run_count = map.cells.len();
    report.exception_count = map.exceptions.len();
    report.occupied_cell_count = partition_report.occupied_cells;
    report.mixed_cell_count = partition_report.mixed_cells;
    Ok((map, report))
}

trait IntoSplit<A, B> {
    fn into_split(self) -> (A, B);
}

impl<A, B, C> IntoSplit<A, B> for (A, B, C) {
    fn into_split(self) -> (A, B) {
        (self.0, self.1)
    }
}

/// Every road node for [`build_map`]: the skeleton nodes with their edges,
/// then every other located road node with the container of the skeleton
/// node before it on its way.
struct Nodes<'a> {
    ways: &'a PackedWays,
    ids: &'a NodeIds,
    coords: &'a NodeCoords,
    skeleton: &'a Skeleton,
    label: &'a [u32],
    edges: &'a [u16],
}

/// Blocks of ways decoded at once while the map's nodes are visited.
const VISIT_BLOCKS: usize = 256;

impl MapNodes for Nodes<'_> {
    fn visit(&self, each: &mut dyn FnMut(i32, i32, u32, Option<u64>)) {
        for (word, bits) in self.skeleton.bits.iter().enumerate() {
            let mut rest = *bits;
            let mut index = self.skeleton.rank_before[word];
            while rest != 0 {
                let at = word * 64 + rest.trailing_zeros() as usize;
                let (lat, lng) = self.coords.get(at).expect("a located node");
                let edges = u64::from(self.edges[index as usize]);
                each(lat, lng, self.label[index as usize], Some(edges));
                index += 1;
                rest &= rest - 1;
            }
        }
        let blocks = self.ways.block_count();
        for first in (0..blocks).step_by(VISIT_BLOCKS) {
            let found: Vec<Vec<(i32, i32, u32)>> = (first..(first + VISIT_BLOCKS).min(blocks))
                .into_par_iter()
                .map(|block| {
                    let (mut found, mut buffer) = (Vec::new(), Vec::new());
                    self.ways.each_in_block(block, &mut |_, way| {
                        located(self.ids, self.coords, way.refs, &mut buffer);
                        let mut current = u32::MAX;
                        for at in &buffer {
                            match self.skeleton.index(*at as usize) {
                                Some(node) => current = self.label[node as usize],
                                None => {
                                    let (lat, lng) =
                                        self.coords.get(*at as usize).expect("a located node");
                                    found.push((lat, lng, current));
                                }
                            }
                        }
                    });
                    found
                })
                .collect();
            for (lat, lng, own) in found.into_iter().flatten() {
                each(lat, lng, own, None);
            }
        }
    }
}

/// Cuts the skeleton into parts of at most about `part_edges` edges, by the
/// graph of its nodes' coarse grid cells (see the module docs), and marks
/// each node's part in `label`: the part count and the cells.
#[allow(clippy::too_many_arguments)]
fn cut_into_parts(
    ways: &PackedWays,
    ids: &NodeIds,
    coords: &NodeCoords,
    skeleton: &Skeleton,
    edges: &[u16],
    part_edges: u64,
    side: i32,
    label: &mut [u32],
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Option<(usize, usize)> {
    let position = |at: usize| coords.get(at).expect("a located node");
    // The cells, in key order, and each skeleton node's.
    let mut keys: Vec<u64> = skeleton
        .bits
        .par_iter()
        .enumerate()
        .fold(FxHashSet::default, |mut found, (word, bits)| {
            let mut rest = *bits;
            while rest != 0 {
                let at = word * 64 + rest.trailing_zeros() as usize;
                found.insert(cell_of(position(at), side));
                rest &= rest - 1;
            }
            found
        })
        .reduce(FxHashSet::default, |mut a, b| {
            a.extend(b);
            a
        })
        .into_iter()
        .collect();
    keys.par_sort_unstable();
    let node_cell: Vec<u32> = skeleton.map_nodes(|at| {
        keys.binary_search(&cell_of(position(at), side))
            .expect("a cell") as u32
    });
    let mut weight = vec![0u64; keys.len()];
    for (index, cell) in node_cell.iter().enumerate() {
        weight[*cell as usize] += u64::from(edges[index]);
    }
    // Pairs between cells, and the skeleton pairs that join two cells
    // (their repeats are glued below).
    let (cell_pairs, crossing) = fold_ways(
        ways,
        || (Vec::new(), Vec::new(), Vec::new()),
        |(cell_pairs, crossing, buffer): &mut (Pairs, Pairs, Vec<u32>), way| {
            located(ids, coords, way.refs, buffer);
            way_pairs(skeleton, buffer, |a, b| {
                let (from, to) = (node_cell[a as usize], node_cell[b as usize]);
                if from != to {
                    cell_pairs.push((from.min(to), from.max(to)));
                    crossing.push((a, b));
                }
            });
        },
        |a, b| (append(a.0, b.0), append(a.1, b.1), Vec::new()),
    )
    .into_split();
    if is_cancelled() {
        return None;
    }
    let cells = keys.len();
    let centre = |cell: usize| -> (i32, i32) {
        let key = keys[cell];
        let (row, column) = ((key >> 32) as u32 as i32, key as u32 as i32);
        (row * side + side / 2, column * side + side / 2)
    };
    let graph = NodeGraph::from_pairs(cells, cell_pairs);
    let xyz: Vec<i32> = (0..cells).flat_map(|cell| xyz_of(centre(cell))).collect();
    let (order, tree, _) = cell_major_order_until(&graph, &xyz, is_cancelled)?;
    let edges_of = |cell: u32| weight[cell as usize];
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
    for (index, cell) in node_cell.iter().enumerate() {
        label[index] = PART_BIT | part[*cell as usize];
    }
    if is_cancelled() {
        return None;
    }
    refine_parts(
        ways, ids, coords, skeleton, &node_cell, &graph, &part, label,
    );
    // A pair two stretches join is split by nodes the compiler makes, so
    // its ends go to one part: each group of glued nodes to its smallest
    // node's.
    let mut crossing = crossing;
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
        label[node as usize] = label[root as usize];
    }
    Some((part_count, cells))
}

/// Coarse cells this many steps or fewer from a boundary between two parts
/// are refined.
const REFINE_DEPTH: usize = 2;

/// Moves each boundary between two parts to a minimum cut of the skeleton
/// pairs near it: the skeleton nodes in the coarse cells of either part
/// within [`REFINE_DEPTH`] of the boundary are given to one part or the
/// other by a maximum flow from the nodes next to the first part's other
/// nodes to those next to the second's, every pair one unit (a repeated
/// pair, glued, never cut).
#[allow(clippy::too_many_arguments)]
fn refine_parts(
    ways: &PackedWays,
    ids: &NodeIds,
    coords: &NodeCoords,
    skeleton: &Skeleton,
    node_cell: &[u32],
    graph: &NodeGraph,
    cell_part: &[u32],
    label: &mut [u32],
) {
    let cells = graph.node_count();
    // Pairs of parts that meet, and the cells to refine for each.
    let mut meeting: Vec<(u32, u32)> = Vec::new();
    for cell in 0..cells as u32 {
        for next in graph.neighbours(cell) {
            let (own, other) = (cell_part[cell as usize], cell_part[*next as usize]);
            if own < other {
                meeting.push((own, other));
            }
        }
    }
    meeting.sort_unstable();
    meeting.dedup();
    let band_of = |(first, second): (u32, u32)| -> Vec<u32> {
        let in_pair = |cell: u32| {
            let part = cell_part[cell as usize];
            part == first || part == second
        };
        let mut depth = vec![u32::MAX; 0];
        depth.resize(cells, u32::MAX);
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
    };
    let bands: Vec<Vec<u32>> = meeting.par_iter().map(|pair| band_of(*pair)).collect();
    let mut in_band = vec![false; cells];
    for band in &bands {
        for cell in band {
            in_band[*cell as usize] = true;
        }
    }
    // Every skeleton pair with an end in a band, repeats kept.
    let mut pairs = fold_ways(
        ways,
        || (Vec::new(), Vec::new()),
        |(pairs, buffer): &mut (Vec<(u32, u32)>, Vec<u32>), way| {
            located(ids, coords, way.refs, buffer);
            way_pairs(skeleton, buffer, |a, b| {
                if in_band[node_cell[a as usize] as usize]
                    || in_band[node_cell[b as usize] as usize]
                {
                    pairs.push((a, b));
                }
            });
        },
        |a, b| (append(a.0, b.0), Vec::new()),
    )
    .0;
    pairs.par_sort_unstable();
    let runs: Vec<((u32, u32), u32)> = pairs
        .chunk_by(|a, b| a == b)
        .map(|run| (run[0], run.len() as u32))
        .collect();
    drop(pairs);
    for ((first, second), band) in meeting.into_iter().zip(bands) {
        let (first, second) = (PART_BIT | first, PART_BIT | second);
        let in_this_band = |node: u32| {
            band.binary_search(&node_cell[node as usize]).is_ok()
                && (label[node as usize] == first || label[node as usize] == second)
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
        for ((a, b), repeats) in &runs {
            let (inside_a, inside_b) = (in_this_band(*a), in_this_band(*b));
            let capacity = if *repeats > 1 { FLOW_INFINITE } else { 1 };
            match (inside_a, inside_b) {
                (true, true) => {
                    let (a, b) = (local_of(*a, &mut nodes), local_of(*b, &mut nodes));
                    arcs.push((a, b, capacity, false));
                }
                (true, false) | (false, true) => {
                    let (inside, outside) = if inside_a { (*a, *b) } else { (*b, *a) };
                    let side = label[outside as usize];
                    if side == first || side == second {
                        let inside = local_of(inside, &mut nodes);
                        arcs.push((inside, u32::from(side == second), FLOW_INFINITE, true));
                    }
                }
                (false, false) => {}
            }
        }
        if !arcs.iter().any(|arc| arc.3 && arc.1 == 0)
            || !arcs.iter().any(|arc| arc.3 && arc.1 == 1)
        {
            continue;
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
        for (at, node) in nodes.iter().enumerate() {
            label[*node as usize] = if source_side[at] { first } else { second };
        }
    }
}

const FLOW_INFINITE: i32 = 1 << 28;

/// The nodes on the source side of a minimum cut of the undirected graph
/// `edges` (each with its capacity both ways): those the source reaches in
/// the residual graph of a maximum flow (Dinic).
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
    let mut level = vec![u32::MAX; n];
    let mut current = vec![0u32; n];
    let levels = |level: &mut Vec<u32>, residual: &[i32]| -> bool {
        level.fill(u32::MAX);
        level[source as usize] = 0;
        let mut queue = vec![source];
        let mut at = 0;
        while at < queue.len() {
            let node = queue[at] as usize;
            at += 1;
            for arc in first[node]..first[node + 1] {
                let next = head[arc as usize] as usize;
                if residual[arc as usize] > 0 && level[next] == u32::MAX {
                    level[next] = level[node] + 1;
                    queue.push(next as u32);
                }
            }
        }
        level[sink as usize] != u32::MAX
    };
    while levels(&mut level, &residual) {
        current.copy_from_slice(&first[..n]);
        // Blocking flow by depth-first search with an explicit stack.
        loop {
            let mut path: Vec<u32> = Vec::new();
            let mut node = source as usize;
            let found = loop {
                if node == sink as usize {
                    break true;
                }
                let mut advanced = false;
                while current[node] < first[node + 1] {
                    let arc = current[node] as usize;
                    let next = head[arc] as usize;
                    if residual[arc] > 0 && level[next] == level[node] + 1 {
                        path.push(arc as u32);
                        node = next;
                        advanced = true;
                        break;
                    }
                    current[node] += 1;
                }
                if advanced {
                    continue;
                }
                // A dead end: retreat.
                level[node] = u32::MAX;
                match path.pop() {
                    Some(arc) => {
                        node = head[twin[arc as usize] as usize] as usize;
                        current[node] += 1;
                    }
                    None => break false,
                }
            };
            if !found {
                break;
            }
            let push = path
                .iter()
                .map(|arc| residual[*arc as usize])
                .min()
                .unwrap_or(0);
            for arc in &path {
                residual[*arc as usize] -= push;
                residual[twin[*arc as usize] as usize] += push;
            }
        }
    }
    levels(&mut level, &residual);
    level.iter().map(|level| *level != u32::MAX).collect()
}

/// The blake3 of a file, as 64 hex digits.
fn hash_file(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = blake3::Hasher::new();
    let mut buffer = vec![0u8; 1 << 20];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher.finalize().to_hex().to_string())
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
}
