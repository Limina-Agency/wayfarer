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

use std::io::Read;
use std::path::Path;
use std::time::Instant;

use osm_pbf_ingest::{
    IngestBuildProfile, LocateOptions, NodeBatch, Pass2Options, Pass2Sink, RelationBatch, WayBatch,
    locate_nodes, run_pass2_with_options,
};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use wayfarer_package::CancelToken;
use wayfarer_package::cch_order::{NodeGraph, cell_major_order_until};
use wayfarer_package::container_map::{
    ContainerMap, DissectedGraph, MAP_CELL_E7, MapNodes, PartitionReport, build_map,
    label_neighbours, partition_graph,
};
use wayfarer_package::format::{fixed_xyz, unit_xyz};

use crate::is_road_way;

const UNSET: u32 = u32::MAX;
const MISSING: (i32, i32) = (i32::MIN, i32::MIN);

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

/// The ways' node refs, packed: per way a varint count, then zigzag
/// varint deltas.
#[derive(Default)]
struct Ways {
    /// `(way id, byte offset)`.
    index: Vec<(i64, u64)>,
    bytes: Vec<u8>,
}

fn put_varint(bytes: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        bytes.push(value as u8 | 0x80);
        value >>= 7;
    }
    bytes.push(value as u8);
}

fn get_varint(bytes: &[u8], at: &mut usize) -> u64 {
    let mut value = 0u64;
    let mut shift = 0;
    loop {
        let byte = bytes[*at];
        *at += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte < 0x80 {
            return value;
        }
        shift += 7;
    }
}

impl Ways {
    fn push(&mut self, id: i64, refs: &[i64]) {
        self.index.push((id, self.bytes.len() as u64));
        put_varint(&mut self.bytes, refs.len() as u64);
        let mut last = 0i64;
        for node in refs {
            let delta = node.wrapping_sub(last);
            put_varint(&mut self.bytes, ((delta << 1) ^ (delta >> 63)) as u64);
            last = *node;
        }
    }

    /// Way `at`'s refs into `out`.
    fn refs(&self, at: usize, out: &mut Vec<i64>) {
        out.clear();
        let mut offset = self.index[at].1 as usize;
        let count = get_varint(&self.bytes, &mut offset);
        let mut last = 0i64;
        for _ in 0..count {
            let zigzag = get_varint(&self.bytes, &mut offset);
            let delta = (zigzag >> 1) as i64 ^ -((zigzag & 1) as i64);
            last = last.wrapping_add(delta);
            out.push(last);
        }
    }
}

impl Pass2Sink for Ways {
    fn on_relation_batch(&mut self, _batch: RelationBatch) -> Result<(), String> {
        Ok(())
    }

    fn on_way_batch(&mut self, batch: WayBatch) -> Result<(), String> {
        for way in &batch.ways {
            self.push(way.way_id, &way.node_ids);
        }
        Ok(())
    }

    fn on_node_batch(&mut self, _batch: NodeBatch) -> Result<(), String> {
        Ok(())
    }
}

fn bit(bits: &[u64], at: usize) -> bool {
    bits[at / 64] >> (at % 64) & 1 != 0
}

/// Cuts `input` into containers of at most about `container_edges` edges
/// (see the module docs).
pub fn partition_pbf(
    input: &Path,
    container_edges: u64,
    threads: usize,
    cancel: &CancelToken,
    on_event: &(dyn Fn(&str) + Sync),
) -> Result<(ContainerMap, PbfPartitionReport), String> {
    let threads = threads.max(1);
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .build()
        .map_err(|error| error.to_string())?;
    pool.install(|| partition_in_pool(input, container_edges, threads, cancel, on_event))
}

fn partition_in_pool(
    input: &Path,
    container_edges: u64,
    threads: usize,
    cancel: &CancelToken,
    on_event: &(dyn Fn(&str) + Sync),
) -> Result<(ContainerMap, PbfPartitionReport), String> {
    let cancelled = || "cancelled".to_string();
    let profile = IngestBuildProfile::DesktopFull;
    let mut report = PbfPartitionReport::default();
    let started = Instant::now();
    on_event("reading the road ways");
    let (hash, ways) = std::thread::scope(|scope| {
        let hashing = scope.spawn(|| hash_file(input));
        let mut ways = Ways::default();
        let read = run_pass2_with_options(
            input,
            profile,
            Pass2Options::new()
                .worker_threads(threads)
                .skip_nodes()
                .keep_ways(|tags| is_road_way(tags)),
            &mut ways,
            |_| {},
            || cancel.is_cancelled(),
        );
        let hash = hashing.join().expect("the hash thread");
        read.map(|_| (hash, ways))
    })?;
    let dataset_hash = hash.map_err(|error| format!("{}: {error}", input.display()))?;
    let mut ways = ways;
    ways.index.sort_unstable_by_key(|(id, _)| *id);
    ways.index.dedup_by_key(|(id, _)| *id);
    report.way_count = ways.index.len();
    let way_refs = |at: usize, out: &mut Vec<i64>| ways.refs(at, out);
    // Every road node, and whether it is shared (two refs or more).
    let mut refs: Vec<i64> = (0..ways.index.len())
        .into_par_iter()
        .fold(Vec::new, |mut all, at| {
            let mut buffer = Vec::new();
            way_refs(at, &mut buffer);
            all.extend_from_slice(&buffer);
            all
        })
        .reduce(Vec::new, |mut a, mut b| {
            a.append(&mut b);
            a
        });
    refs.par_sort_unstable();
    let mut ids: Vec<i64> = Vec::with_capacity(refs.len() / 2);
    let mut shared_ids: Vec<i64> = Vec::new();
    for run in refs.chunk_by(|a, b| a == b) {
        ids.push(run[0]);
        if run.len() > 1 {
            shared_ids.push(run[0]);
        }
    }
    drop(refs);
    report.read_ms = started.elapsed().as_millis();
    if cancel.is_cancelled() {
        return Err(cancelled());
    }

    let located_at = Instant::now();
    on_event("locating the road nodes");
    let located = locate_nodes(
        input,
        profile,
        ids,
        LocateOptions::new().worker_threads(threads),
        |_| {},
        || cancel.is_cancelled(),
    )?;
    let locations = located.locations;
    let ids: &[i64] = locations.node_ids();
    let node_count = ids.len();
    report.node_count = node_count;
    let index_of = |id: i64| ids.binary_search(&id).ok();
    let position: Vec<(i32, i32)> = {
        let mut cursor = locations.cursor();
        ids.iter()
            .map(|id| cursor.get_decimicro(*id).unwrap_or(MISSING))
            .collect()
    };
    report.missing_node_count = position.iter().filter(|at| **at == MISSING).count();
    let present = |at: usize| position[at] != MISSING;
    // Skeleton nodes: shared, or the first or last located node of a way.
    let words = node_count.div_ceil(64);
    let mut skeleton = vec![0u64; words];
    for id in &shared_ids {
        if let Some(at) = index_of(*id) {
            skeleton[at / 64] |= 1 << (at % 64);
        }
    }
    drop(shared_ids);
    let way_indices = |at: usize, buffer: &mut Vec<i64>, out: &mut Vec<u32>| {
        way_refs(at, buffer);
        out.clear();
        out.extend(
            buffer
                .iter()
                .filter_map(|id| index_of(*id))
                .filter(|index| present(*index))
                .map(|index| index as u32),
        );
    };
    let ends: Vec<u32> = (0..ways.index.len())
        .into_par_iter()
        .fold(Vec::new, |mut ends, at| {
            let (mut buffer, mut indices) = (Vec::new(), Vec::new());
            way_indices(at, &mut buffer, &mut indices);
            if let (Some(first), Some(last)) = (indices.first(), indices.last()) {
                ends.push(*first);
                ends.push(*last);
            }
            ends
        })
        .reduce(Vec::new, |mut a, mut b| {
            a.append(&mut b);
            a
        });
    for at in ends {
        skeleton[at as usize / 64] |= 1 << (at % 64);
    }
    for (word, bits) in skeleton.iter_mut().enumerate() {
        // Unlocated nodes are no skeleton nodes.
        for offset in 0..64 {
            let at = word * 64 + offset;
            if at < node_count && *bits >> offset & 1 != 0 && !present(at) {
                *bits &= !(1 << offset);
            }
        }
    }
    let mut rank_before = Vec::with_capacity(words);
    let mut skeleton_count = 0u32;
    for bits in &skeleton {
        rank_before.push(skeleton_count);
        skeleton_count += bits.count_ones();
    }
    let skeleton_index = |at: usize| -> Option<u32> {
        bit(&skeleton, at).then(|| {
            let below = skeleton[at / 64] & ((1u64 << (at % 64)) - 1);
            rank_before[at / 64] + below.count_ones()
        })
    };
    let skeleton_count = skeleton_count as usize;
    report.skeleton_node_count = skeleton_count;
    let mut skeleton_node = vec![0u32; skeleton_count];
    for at in 0..node_count {
        if let Some(index) = skeleton_index(at) {
            skeleton_node[index as usize] = at as u32;
        }
    }
    // Stretches between consecutive skeleton nodes of a way.
    let pairs: Vec<(u32, u32)> = (0..ways.index.len())
        .into_par_iter()
        .fold(Vec::new, |mut pairs, at| {
            let (mut buffer, mut indices) = (Vec::new(), Vec::new());
            way_indices(at, &mut buffer, &mut indices);
            let mut previous: Option<u32> = None;
            for index in &indices {
                let Some(node) = skeleton_index(*index as usize) else {
                    continue;
                };
                if let Some(before) = previous
                    && before != node
                {
                    pairs.push((before.min(node), before.max(node)));
                }
                previous = Some(node);
            }
            pairs
        })
        .reduce(Vec::new, |mut a, mut b| {
            a.append(&mut b);
            a
        });
    let mut edges = vec![0u32; skeleton_count];
    for (a, b) in &pairs {
        edges[*a as usize] += 1;
        edges[*b as usize] += 1;
    }
    report.skeleton_pair_count = pairs.len();
    let mut pairs = pairs;
    pairs.par_sort_unstable();
    // Two stretches joining one pair: the compiler splits them with nodes
    // of its own, which can't end a cut pair.
    let glue: Vec<(u32, u32)> = pairs
        .chunk_by(|a, b| a == b)
        .filter(|run| run.len() > 1)
        .map(|run| run[0])
        .collect();
    let graph = NodeGraph::from_pairs(skeleton_count, pairs);
    report.locate_ms = located_at.elapsed().as_millis();
    if cancel.is_cancelled() {
        return Err(cancelled());
    }

    let dissected_at = Instant::now();
    on_event("dissecting the road skeleton");
    let xyz: Vec<i32> = skeleton_node
        .par_iter()
        .flat_map_iter(|at| {
            let (lat, lng) = position[*at as usize];
            fixed_xyz(unit_xyz(f64::from(lat) * 1e-7, f64::from(lng) * 1e-7))
        })
        .collect();
    let (order, tree, _) =
        cell_major_order_until(&graph, &xyz, &|| cancel.is_cancelled()).ok_or_else(cancelled)?;
    drop(xyz);
    let mut partition_report = PartitionReport::default();
    let edges_of = |node: u32| u64::from(edges[node as usize]);
    let position_of = |node: u32| position[skeleton_node[node as usize] as usize];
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
        &mut partition_report,
    );
    drop((order, tree));
    let (neighbours, cut_pairs) = label_neighbours(&graph, &label, count);
    drop(graph);
    report.dissect_ms = dissected_at.elapsed().as_millis();
    if cancel.is_cancelled() {
        return Err(cancelled());
    }

    let mapped_at = Instant::now();
    on_event("writing the map");
    // Every other road node: the container of the skeleton node before it
    // on its way.
    let mut container = vec![UNSET; node_count];
    for (index, node) in skeleton_node.iter().enumerate() {
        container[*node as usize] = label[index];
    }
    let interior: Vec<(u32, u32)> = (0..ways.index.len())
        .into_par_iter()
        .fold(Vec::new, |mut found, at| {
            let (mut buffer, mut indices) = (Vec::new(), Vec::new());
            way_indices(at, &mut buffer, &mut indices);
            let mut current = UNSET;
            for index in &indices {
                match skeleton_index(*index as usize) {
                    Some(node) => current = label[node as usize],
                    None => found.push((*index, current)),
                }
            }
            found
        })
        .reduce(Vec::new, |mut a, mut b| {
            a.append(&mut b);
            a
        });
    for (index, own) in interior {
        container[index as usize] = own;
    }
    struct Nodes<'a> {
        position: &'a [(i32, i32)],
        container: &'a [u32],
        skeleton_index: &'a (dyn Fn(usize) -> Option<u32> + Sync),
        edges: &'a [u32],
    }
    impl MapNodes for Nodes<'_> {
        fn visit(&self, each: &mut dyn FnMut(i32, i32, u32, Option<u64>)) {
            for (at, own) in self.container.iter().enumerate() {
                if *own == UNSET {
                    continue;
                }
                let (lat, lng) = self.position[at];
                let edges =
                    (self.skeleton_index)(at).map(|node| u64::from(self.edges[node as usize]));
                each(lat, lng, *own, edges);
            }
        }
    }
    let map = build_map(
        &Nodes {
            position: &position,
            container: &container,
            skeleton_index: &skeleton_index,
            edges: &edges,
        },
        count,
        neighbours,
        &dataset_hash,
        container_edges.max(1),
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
    fn packed_refs_read_back() {
        let mut ways = Ways::default();
        ways.push(7, &[5, 3, 1_000_000_000_000, -2, 3]);
        ways.push(9, &[]);
        let mut out = Vec::new();
        ways.refs(0, &mut out);
        assert_eq!(out, vec![5, 3, 1_000_000_000_000, -2, 3]);
        ways.refs(1, &mut out);
        assert!(out.is_empty());
    }
}
