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
//! (`road_extract`), the locations of the ways' refs in a temporary file in
//! way order, filled by sweeps over the ways and never read at random. One
//! more sweep leaves the skeleton (its nodes' locations and edges, and its
//! pairs) and every other road node (its location and the skeleton node
//! before it, in a second temporary file), and the ways, the node ids and
//! the locations are dropped before the dissection.
//!
//! With [`PbfPartitionOptions::keep_roads`], the ways (with their tags and
//! the restriction, route and lane connectivity relations, read in the same pass), the node
//! ids, the refs' locations and the tagged road nodes (with their tags,
//! found by the same read of the nodes as the locations) are kept in a
//! directory instead, for the split of the same extract
//! ([`crate::split::split_by_map_from_roads`]), which then reads none of
//! the extract.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Instant;

use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use wayfarer_package::CancelToken;
use wayfarer_package::container_map::{ContainerMap, MAP_CELL_E7, build_map};

use crate::KEPT_NODES;
use crate::road_extract::{
    KeepRoads, NodeFinder, PackedRelations, PackedWays, is_kept_relation, locate_way_refs,
    read_road_ways, road_node_ids,
};

mod parts;
mod skeleton;

use parts::{Containers, Parts, cut_into_parts};
use skeleton::{Nodes, Skeleton, SkeletonNodes};

/// The side of the coarse grid that groups skeleton nodes before a big
/// skeleton is cut into parts: 0.02°.
pub const COARSE_CELL_E7: i32 = 200_000;
/// The default [`PbfPartitionOptions::part_edges`]: a skeleton about one and
/// a half times Poland's.
pub const DEFAULT_PART_EDGES: u64 = 40_000_000;

/// How [`partition_pbf`] cuts an extract.
#[derive(Debug, Clone)]
pub struct PbfPartitionOptions {
    /// Containers of at most about this many edges.
    pub container_edges: u64,
    pub threads: usize,
    /// A skeleton of more edges (twice its node pairs) is first cut into
    /// parts of at most about this many (see the module docs).
    pub part_edges: u64,
    /// Road nodes located per pass over the ways; `None`: as many as six
    /// tenths of the memory available holds. All in one pass, they are read
    /// into memory (about 17 bytes each); in more, the extract's nodes are
    /// read once into a file of the road nodes' locations (8 bytes each),
    /// which each pass reads a range of (see `locate_way_refs`).
    pub nodes_per_pass: Option<usize>,
    /// Where the refs' locations (8 bytes a ref), the skeleton pairs and the
    /// other road nodes are kept while the extract is cut.
    pub temp_dir: PathBuf,
    /// The coarse grid's side for the cut into parts, in 1e-7 degrees.
    pub coarse_cell_e7: i32,
    /// Where to keep the extract's road ways (with their tags and the
    /// restriction, route and lane connectivity relations), road node ids, refs' locations and
    /// tagged road nodes for [`crate::split::split_by_map_from_roads`],
    /// which then reads none of the extract again. About 15 bytes per
    /// way ref in all (Poland: 0.75 GB); the refs' locations are written
    /// there instead of in `temp_dir`. `None`: nothing is kept.
    pub keep_roads: Option<PathBuf>,
}

impl PbfPartitionOptions {
    pub fn new(container_edges: u64) -> Self {
        Self {
            container_edges,
            threads: std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get),
            part_edges: DEFAULT_PART_EDGES,
            nodes_per_pass: None,
            temp_dir: std::env::temp_dir(),
            coarse_cell_e7: COARSE_CELL_E7,
            keep_roads: None,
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
    // Kept for the split: the ways' tags and the relations it reads too.
    let keep = options
        .keep_roads
        .as_deref()
        .map(KeepRoads::start)
        .transpose()?;
    let mut ways = match &keep {
        Some(keep) => PackedWays::with_tags(keep.dir())?,
        None => PackedWays::new(),
    };
    let mut relations = PackedRelations::default();
    let mut on_relations = |batch: osm_pbf_ingest::RelationBatch| {
        for relation in &batch.relations {
            if is_kept_relation(relation) {
                relations.push(relation);
            }
        }
    };
    let hash = std::thread::scope(|scope| {
        let hashing = scope.spawn(|| hash_file(input));
        let read = read_road_ways(
            input,
            threads,
            &mut ways,
            keep.is_some()
                .then_some(&mut on_relations as &mut dyn FnMut(osm_pbf_ingest::RelationBatch)),
            &is_cancelled,
        );
        let hash = hashing.join().expect("the hash thread");
        read.map(|()| hash)
    })?;
    let dataset_hash = hash.map_err(|error| format!("{}: {error}", input.display()))?;
    report.way_count = ways.len();
    if let Some(keep) = &keep {
        relations.finish();
        keep.save_relations(&relations)?;
    }
    drop(relations);
    let (ids, shared) = road_node_ids(&ways);
    if let Some(keep) = &keep {
        keep.save_node_ids(&ids, &shared)?;
    }
    report.read_ms = started.elapsed().as_millis();
    if cancel.is_cancelled() {
        return Err(cancelled());
    }

    let located_at = Instant::now();
    on_event("locating the road nodes");
    let (coords, tagged) = locate_way_refs(
        input,
        &ids,
        &ways,
        threads,
        keep.as_ref()
            .map_or(&options.temp_dir as &Path, KeepRoads::dir),
        options.nodes_per_pass,
        keep.is_some().then_some(KEPT_NODES),
        &is_cancelled,
    )?;
    if let (Some(keep), Some(tagged)) = (&keep, tagged) {
        keep.save_tagged_nodes(&tagged)?;
    }
    let node_count = ids.len();
    report.node_count = node_count;
    if cancel.is_cancelled() {
        return Err(cancelled());
    }
    let finder = NodeFinder::new(&ids);
    let nodes = SkeletonNodes::find(&finder, shared, &ways, &coords.missing);
    report.missing_node_count = coords.missing.len();
    // What the rest needs of the ways, so that they, the node ids and the
    // refs' locations can go.
    let skeleton = Skeleton::build(
        &nodes,
        &finder,
        &ways,
        &coords,
        &options.temp_dir,
        &is_cancelled,
    )?
    .ok_or_else(cancelled)?;
    report.skeleton_node_count = skeleton.positions.len();
    report.skeleton_pair_count = skeleton.pair_count;
    drop((nodes, finder));
    drop(ids);
    match keep {
        Some(keep) => {
            on_event("keeping the road extract for the split");
            keep.finish(ways, coords, node_count, input, &dataset_hash)?;
        }
        None => drop((coords, ways)),
    }

    // Each skeleton node's part.
    let total_edges: u64 = skeleton
        .edges
        .par_iter()
        .map(|edges| u64::from(*edges))
        .sum();
    let mut part_of = vec![0u32; skeleton.positions.len()];
    let part_count = if total_edges > options.part_edges.max(container_edges) {
        on_event("cutting the skeleton into parts");
        let (parts, cells) = cut_into_parts(
            &skeleton,
            options.part_edges,
            options.coarse_cell_e7.max(1),
            &mut part_of,
            &is_cancelled,
        )?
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
    let parts = Parts::new(&skeleton, part_of, part_count)?;
    let Containers {
        label,
        neighbours,
        cut_pairs,
        report: mut partition_report,
    } = parts
        .cut(&skeleton, container_edges, &is_cancelled, on_event)
        .ok_or_else(cancelled)?;
    let count = neighbours.len();
    report.dissect_ms = dissected_at.elapsed().as_millis();

    let mapped_at = Instant::now();
    on_event("writing the map");
    let map = build_map(
        &Nodes {
            skeleton: &skeleton,
            label: &label,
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
