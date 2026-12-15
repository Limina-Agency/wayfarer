//! Splitting an OSM extract into the inputs of a container map's
//! containers, in one streaming read of the ways and one of the nodes
//! (`docs/design/format-3.md`, section 6).
//!
//! Each container's input holds every road way (the compile's own filter)
//! with a node in the container's cells (the map's runs and exceptions,
//! [`ContainerMap::container_cells`]) buffered by the halo, whole, with its
//! nodes (the tagged ones the compile keeps with their tags) and every
//! restriction or route relation with one of those ways as a member, and
//! every way through a shared node of a way one of whose nodes the
//! container owns (so that the next junction past an owned node is one in
//! the container's compile, however long the edge to it). The
//! cells follow the container whatever its shape, unlike a bounding box. A
//! compile of the input by the map (`ContainerSpec::from_map`) then finds
//! the container whole.
//!
//! The ways' tags (deflated) and their refs' locations are kept in
//! temporary files in way order (`road_extract`), read only by sweeps over
//! the ways; the last sweep appends each way's located nodes and tags to
//! its containers' blocks of another temporary file, from which each
//! container's input is then written, so that no location is looked up by
//! node and no tag is held in memory.
//!
//! The tagged road nodes come from the same reads of the extract's nodes
//! as the locations when they fit beside them (`road_extract`).
//!
//! The partition of the same extract reads the same ways and locates the
//! same road nodes ([`crate::partition_pbf`]), which is most of either
//! stage's time on a continent. It can keep them
//! (`PbfPartitionOptions::keep_roads`), with the ways' tags, the relations
//! and the tagged road nodes, for [`split_by_map_from_roads`], which then
//! writes the same inputs without reading the extract.

use std::path::{Path, PathBuf};
use std::time::Instant;

use osm_pbf_ingest::{RelationBatch, RelationMemberType};
use rayon::prelude::*;
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use wayfarer_package::container_map::ContainerMap;

use crate::KEPT_NODES;
use crate::road_extract::{
    KeptRoads, NodeIds, PackedRelations, PackedWays, Relation, Spill, TaggedNodes, deflate,
    get_varint, inflate, is_kept_relation, locate_way_refs, open_kept_roads, put_varint,
    read_road_ways, read_tags, road_node_ids, slot_location, tags_end, unzigzag, zigzag,
};

/// Blocks of ways whose containers are found at once, their nodes then
/// appended to each container's node spill.
const SPILL_BLOCKS: usize = 256;

/// What [`split_by_map`] wrote.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SplitReport {
    /// Road ways, their distinct nodes and the relations with a way member
    /// in the input.
    pub way_count: usize,
    pub node_count: usize,
    pub relation_count: usize,
    pub containers: Vec<SplitContainer>,
    pub collect_ms: u128,
    pub locate_ms: u128,
    pub write_ms: u128,
}

/// One container's input ([`SplitReport`]).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SplitContainer {
    pub path: PathBuf,
    pub way_count: usize,
    pub node_count: usize,
    pub relation_count: usize,
    pub byte_len: u64,
}

/// [`CellIndex`]'s cell size at least, in 1e-7 degrees.
const INDEX_CELL_E7: i32 = 100_000;

/// The containers whose cells, buffered by the halo, reach each cell of a
/// grid.
struct CellIndex {
    cell_e7: i32,
    first_row: i32,
    first_column: i32,
    columns: usize,
    rows: usize,
    /// Per cell, an index into `sets`.
    cell_set: Vec<u32>,
    sets: Vec<Vec<u16>>,
}

impl CellIndex {
    fn new(map: &ContainerMap, halo_m: f64) -> Self {
        // A whole number of the map's cells, about 0.01°: a continent's
        // grid stays small.
        let factor = (INDEX_CELL_E7 / map.cell_e7.max(1)).max(1);
        let cell_e7 = map.cell_e7.max(1) * factor;
        let cell_deg = f64::from(cell_e7) * 1e-7;
        let cell_m = cell_deg * 111_320.0;
        let row_reach = (halo_m / cell_m).ceil() as i32;
        let column_reach = |row: i32| {
            // The widest latitude of the rows a run reaches, where a
            // column is narrowest.
            let lat = ((row.abs() + row_reach + 1) as f64 * cell_deg).min(89.0);
            (halo_m / (cell_m * wayfarer_package::math::cos(lat.to_radians()))).ceil() as i32
        };
        let mut buffered: Vec<Vec<(i32, i32, i32)>> = Vec::with_capacity(map.containers.len());
        let (mut min_row, mut max_row, mut min_column, mut max_column) =
            (i32::MAX, i32::MIN, i32::MAX, i32::MIN);
        for container in 0..map.containers.len() as u32 {
            let mut coarse: Vec<[i32; 3]> = map
                .container_cells(container)
                .into_iter()
                .map(|run| run.map(|at| at.div_euclid(factor)))
                .collect();
            // Fine rows interleave their columns once they share a row.
            coarse.sort_unstable();
            coarse.dedup_by(|next, kept| {
                let joins = next[0] == kept[0] && next[1] <= kept[2] + 1;
                if joins {
                    kept[2] = kept[2].max(next[2]);
                }
                joins
            });
            let mut runs = Vec::new();
            for [row, first, last] in &coarse {
                let reach = column_reach(*row);
                for at in row - row_reach..=row + row_reach {
                    runs.push((at, first - reach, last + reach));
                }
            }
            for (row, first, last) in &runs {
                min_row = min_row.min(*row);
                max_row = max_row.max(*row);
                min_column = min_column.min(*first);
                max_column = max_column.max(*last);
            }
            buffered.push(runs);
        }
        if min_row > max_row {
            return Self {
                cell_e7,
                first_row: 0,
                first_column: 0,
                columns: 0,
                rows: 0,
                cell_set: Vec::new(),
                sets: vec![Vec::new()],
            };
        }
        let rows = (max_row - min_row + 1) as usize;
        let columns = (max_column - min_column + 1) as usize;
        let mut cell_set = vec![0u32; rows * columns];
        let mut sets: Vec<Vec<u16>> = vec![Vec::new()];
        let mut interned: FxHashMap<Vec<u16>, u32> = FxHashMap::default();
        interned.insert(Vec::new(), 0);
        // Per set and container, the set with the container added.
        let mut with: FxHashMap<(u32, u16), u32> = FxHashMap::default();
        for (container, runs) in buffered.iter().enumerate() {
            let container = container as u16;
            for (row, first, last) in runs {
                let base = (row - min_row) as usize * columns;
                for column in *first..=*last {
                    let cell = base + (column - min_column) as usize;
                    let old = cell_set[cell];
                    if sets[old as usize].last() == Some(&container) {
                        continue;
                    }
                    cell_set[cell] = *with.entry((old, container)).or_insert_with(|| {
                        let mut set = sets[old as usize].clone();
                        set.push(container);
                        *interned.entry(set.clone()).or_insert_with(|| {
                            sets.push(set);
                            (sets.len() - 1) as u32
                        })
                    });
                }
            }
        }
        Self {
            cell_e7,
            first_row: min_row,
            first_column: min_column,
            columns,
            rows,
            cell_set,
            sets,
        }
    }

    /// The containers whose buffered cells reach a point (1e-7 degrees).
    fn at(&self, lat_e7: i32, lng_e7: i32) -> &[u16] {
        let row = lat_e7.div_euclid(self.cell_e7) - self.first_row;
        let column = lng_e7.div_euclid(self.cell_e7) - self.first_column;
        if row < 0 || column < 0 || row as usize >= self.rows || column as usize >= self.columns {
            return &[];
        }
        &self.sets[self.cell_set[row as usize * self.columns + column as usize] as usize]
    }
}

/// Splits `input` into one input per container of `map` in `out_dir`
/// (`c{index}.osm.pbf`), each holding the road ways with a node within
/// `halo_m` metres of the container's cells (see the module docs). The ways'
/// tags, their refs' locations (8 bytes a ref) and each container's nodes
/// and tags are kept in temporary files in `out_dir` meanwhile.
pub fn split_by_map(
    input: &Path,
    map: &ContainerMap,
    halo_m: u32,
    out_dir: &Path,
    threads: usize,
) -> Result<SplitReport, String> {
    split_by_map_with(input, map, halo_m, out_dir, threads, None, &|_| {})
}

/// [`split_by_map`], locating at most `nodes_per_pass` road nodes per read
/// of the extract (`None`: as many as the memory available holds), and
/// naming each step to `on_event` as it starts.
pub fn split_by_map_with(
    input: &Path,
    map: &ContainerMap,
    halo_m: u32,
    out_dir: &Path,
    threads: usize,
    nodes_per_pass: Option<usize>,
    on_event: &(dyn Fn(&str) + Sync),
) -> Result<SplitReport, String> {
    split_with_pool(
        input,
        map,
        halo_m,
        out_dir,
        threads,
        Ways::Read { nodes_per_pass },
        on_event,
    )
}

/// [`split_by_map`] from the road extract that a partition of `input`
/// kept in `roads` (`PbfPartitionOptions::keep_roads`): the ways, their
/// tags, the relations, the road node ids, the refs' locations and the
/// tagged road nodes are read from there instead of found again, so
/// `input` itself is not read. The inputs written are the same. Fails when `roads`
/// was kept from another extract than `map`'s (by its hash) or `input` (by
/// its length), or is incomplete. The files in `roads` stay.
pub fn split_by_map_from_roads(
    input: &Path,
    map: &ContainerMap,
    halo_m: u32,
    out_dir: &Path,
    threads: usize,
    roads: &Path,
    on_event: &(dyn Fn(&str) + Sync),
) -> Result<SplitReport, String> {
    split_with_pool(
        input,
        map,
        halo_m,
        out_dir,
        threads,
        Ways::Kept(roads),
        on_event,
    )
}

/// Where [`split_in_pool`] takes the road ways from.
#[derive(Clone, Copy)]
enum Ways<'a> {
    /// Read from the extract, locating at most `nodes_per_pass` road nodes
    /// per read of its nodes.
    Read { nodes_per_pass: Option<usize> },
    /// A partition's kept road extract.
    Kept(&'a Path),
}

fn split_with_pool(
    input: &Path,
    map: &ContainerMap,
    halo_m: u32,
    out_dir: &Path,
    threads: usize,
    from: Ways<'_>,
    on_event: &(dyn Fn(&str) + Sync),
) -> Result<SplitReport, String> {
    let threads = threads.max(1);
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .build()
        .map_err(|error| error.to_string())?;
    pool.install(|| split_in_pool(input, map, halo_m, out_dir, threads, from, on_event))
}

fn split_in_pool(
    input: &Path,
    map: &ContainerMap,
    halo_m: u32,
    out_dir: &Path,
    threads: usize,
    from: Ways<'_>,
    on_event: &(dyn Fn(&str) + Sync),
) -> Result<SplitReport, String> {
    let started = Instant::now();
    std::fs::create_dir_all(out_dir).map_err(|error| format!("{}: {error}", out_dir.display()))?;
    let nodes_per_pass = match from {
        Ways::Read { nodes_per_pass } => nodes_per_pass,
        Ways::Kept(_) => None,
    };
    let (ways, ids, shared, relations, kept) = match from {
        Ways::Read { .. } => {
            on_event("reading the road ways");
            let mut ways = PackedWays::with_tags(out_dir)?;
            let mut relations = PackedRelations::default();
            let mut on_relations = |batch: RelationBatch| {
                // The relations a compile reads: turn restrictions and routes.
                for relation in &batch.relations {
                    if is_kept_relation(relation) {
                        relations.push(relation);
                    }
                }
            };
            read_road_ways(input, threads, &mut ways, Some(&mut on_relations), &|| {
                false
            })?;
            relations.finish();
            let (ids, shared) = road_node_ids(&ways);
            (ways, ids, shared, relations, None)
        }
        Ways::Kept(roads) => {
            on_event("reading the road extract the partition kept");
            let KeptRoads {
                ways,
                ids,
                shared,
                relations,
                coords,
                tagged,
            } = open_kept_roads(roads, input, &map.dataset_hash)?;
            (ways, ids, shared, relations, Some((coords, tagged)))
        }
    };
    if !ways.ascending {
        return Err(format!(
            "{}: the ways are not sorted by id",
            input.display()
        ));
    }
    let collect_ms = started.elapsed().as_millis();

    let located_at = Instant::now();
    let (coords, tagged) = match kept {
        Some(kept) => kept,
        None => {
            on_event("locating the road nodes");
            let (coords, tagged) = locate_way_refs(
                input,
                &ids,
                &ways,
                threads,
                out_dir,
                nodes_per_pass,
                Some(KEPT_NODES),
                &|| false,
            )?;
            (coords, tagged.expect("the tagged road nodes kept"))
        }
    };
    let locate_ms = located_at.elapsed().as_millis();

    let written_at = Instant::now();
    on_event("writing the inputs");
    let index = CellIndex::new(map, f64::from(halo_m));
    let count = map.containers.len();
    // The ids of the ways relations name, to find their containers.
    let mut member_ways: Vec<i64> = (0..relations.len())
        .into_par_iter()
        .flat_map_iter(|at| {
            relations
                .get(at)
                .members
                .into_iter()
                .filter(|(kind, _, _)| *kind == RelationMemberType::Way)
                .map(|(_, id, _)| id)
        })
        .collect();
    member_ways.par_sort_unstable();
    member_ways.dedup();
    // A way whose nodes two containers own: each needs every way through
    // the way's shared nodes, so that their junctions are junctions in its
    // compile too, however far past its halo the way's next junction lies.
    // `(node, container)` where the node's owner is another container.
    let owner_of = |slot: &[u8]| slot_location(slot).map(|(lat, lng)| map.owner(lat, lng).0 as u16);
    let mut through: Vec<(u32, u16)> = coords
        .fold(
            &ways,
            || (Vec::new(), Vec::new()),
            |(found, nodes): &mut (NodeContainers, Vec<(usize, u16)>), way, slots| {
                nodes.clear();
                nodes.extend(
                    way.refs
                        .iter()
                        .zip(slots.as_chunks::<8>().0)
                        .filter_map(|(id, slot)| Some((ids.index_of(*id)?, owner_of(slot)?))),
                );
                let Some((_, first)) = nodes.first() else {
                    return;
                };
                if nodes.iter().all(|(_, own)| own == first) {
                    return;
                }
                let mut owners: Vec<u16> = nodes.iter().map(|(_, own)| *own).collect();
                owners.sort_unstable();
                owners.dedup();
                for (at, own) in nodes.iter() {
                    if shared[at / 64] >> (at % 64) & 1 == 0 {
                        continue;
                    }
                    found.extend(
                        owners
                            .iter()
                            .filter(|other| *other != own)
                            .map(|other| (*at as u32, *other)),
                    );
                }
            },
            |mut a, mut b| {
                a.0.append(&mut b.0);
                (a.0, Vec::new())
            },
        )
        .0;
    through.par_sort_unstable();
    through.dedup();
    let mut has_through = vec![0u64; ids.len().div_ceil(64)];
    for (at, _) in &through {
        has_through[*at as usize / 64] |= 1 << (at % 64);
    }
    drop(shared);
    // Each way goes to every container one of its nodes' cells reaches, and
    // to those `through` names for its nodes; and its located nodes and its
    // tags go to each of those containers' blocks of a temporary file (one
    // block per container per batch of ways), so that a container's nodes
    // are gathered without reading the locations by node.
    let mut per_container: Vec<Vec<u32>> = vec![Vec::new(); count];
    let mut member_containers: Vec<(u32, u16)> = Vec::new();
    let mut spill = Spill::new(out_dir, "containers")?;
    let blocks = ways.block_count();
    for first in (0..blocks).step_by(SPILL_BLOCKS) {
        let found: Vec<BlockFound> = (first..(first + SPILL_BLOCKS).min(blocks))
            .into_par_iter()
            .map(|block| {
                let mut found = BlockFound {
                    ways: vec![Vec::new(); count],
                    nodes: vec![Vec::new(); count],
                    tags: vec![Vec::new(); count],
                    members: Vec::new(),
                };
                let mut tags = Vec::new();
                ways.block_tags(block, &mut tags)?;
                let mut tags_at = 0;
                let mut set: Vec<u16> = Vec::new();
                let mut located: Vec<(u32, i32, i32)> = Vec::new();
                coords.each_in_block(&ways, block, &mut |way_index, way, slots| {
                    let tags_start = tags_at;
                    tags_at = tags_end(&tags, tags_at);
                    set.clear();
                    located.clear();
                    for (node, slot) in way.refs.iter().zip(slots.as_chunks::<8>().0) {
                        let Some(at) = ids.index_of(*node) else {
                            continue;
                        };
                        let Some((lat, lng)) = slot_location(slot) else {
                            continue;
                        };
                        located.push((at as u32, lat, lng));
                        for container in index.at(lat, lng) {
                            if !set.contains(container) {
                                set.push(*container);
                            }
                        }
                        if has_through[at / 64] >> (at % 64) & 1 != 0 {
                            let first = through.partition_point(|(node, _)| (*node as usize) < at);
                            for (_, container) in through[first..]
                                .iter()
                                .take_while(|(node, _)| *node as usize == at)
                            {
                                if !set.contains(container) {
                                    set.push(*container);
                                }
                            }
                        }
                    }
                    for container in &set {
                        let container = *container as usize;
                        found.ways[container].push(way_index as u32);
                        found.nodes[container].extend_from_slice(&located);
                        found.tags[container].extend_from_slice(&tags[tags_start..tags_at]);
                    }
                    if let Ok(member) = member_ways.binary_search(&way.id) {
                        found
                            .members
                            .extend(set.iter().map(|container| (member as u32, *container)));
                    }
                });
                Ok(found)
            })
            .collect::<Result<_, String>>()?;
        let mut nodes_by_container: Vec<Vec<Vec<(u32, i32, i32)>>> = vec![Vec::new(); count];
        let mut tags_by_container: Vec<Vec<Vec<u8>>> = vec![Vec::new(); count];
        for mut block in found {
            for (container, ((mut more, nodes), tags)) in block
                .ways
                .into_iter()
                .zip(block.nodes)
                .zip(block.tags)
                .enumerate()
            {
                per_container[container].append(&mut more);
                nodes_by_container[container].push(nodes);
                tags_by_container[container].push(tags);
            }
            member_containers.append(&mut block.members);
        }
        let encoded: Vec<Vec<u8>> = nodes_by_container
            .into_par_iter()
            .zip(tags_by_container)
            .map(|(nodes, tags)| encode_container_block(nodes, &tags.concat()))
            .collect();
        for bytes in &encoded {
            spill.push(bytes)?;
        }
    }
    drop(coords);
    // Each relation goes to every container one of its ways went to.
    member_containers.par_sort_unstable();
    member_containers.dedup();
    let relations_per_container: Vec<Vec<u32>> = {
        let mut lists = vec![Vec::new(); count];
        let found: Vec<(u16, u32)> = (0..relations.len())
            .into_par_iter()
            .flat_map_iter(|at| {
                let mut set: Vec<u16> = Vec::new();
                for (kind, id, _) in relations.get(at).members {
                    if kind != RelationMemberType::Way {
                        continue;
                    }
                    let Ok(member) = member_ways.binary_search(&id) else {
                        continue;
                    };
                    let member = member as u32;
                    let first = member_containers.partition_point(|(m, _)| *m < member);
                    for (_, container) in member_containers[first..]
                        .iter()
                        .take_while(|(m, _)| *m == member)
                    {
                        if !set.contains(container) {
                            set.push(*container);
                        }
                    }
                }
                set.into_iter().map(move |container| (container, at as u32))
            })
            .collect();
        for (container, at) in found {
            lists[container as usize].push(at);
        }
        for list in &mut lists {
            list.sort_unstable();
        }
        lists
    };
    drop(member_containers);
    let source = Source {
        ways: &ways,
        ids: &ids,
        tagged: &tagged,
        relations: &relations,
    };
    let containers = per_container
        .par_iter()
        .zip(&relations_per_container)
        .enumerate()
        .map(|(container, (way_indices, relation_indices))| {
            write_container(
                &out_dir.join(format!("c{container}.osm.pbf")),
                &source,
                &ContainerBlocks {
                    spill: &spill,
                    container,
                    count,
                },
                way_indices,
                relation_indices,
            )
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(SplitReport {
        way_count: ways.len(),
        node_count: ids.len(),
        relation_count: relations.len(),
        containers,
        collect_ms,
        locate_ms,
        write_ms: written_at.elapsed().as_millis(),
    })
}

/// `(road node, container)` pairs.
type NodeContainers = Vec<(u32, u16)>;

/// What a block of ways gives each container: its ways, their located
/// nodes `(position in the node ids, lat, lng)` and their tags; and the
/// `(member way, container)` pairs.
struct BlockFound {
    ways: Vec<Vec<u32>>,
    nodes: Vec<Vec<(u32, i32, i32)>>,
    tags: Vec<Vec<u8>>,
    members: Vec<(u32, u16)>,
}

/// A container's block of the containers' temporary file for one batch of
/// ways: the length of its nodes, its nodes (varint deltas), then its ways'
/// tags deflated.
fn encode_container_block(nodes: Vec<Vec<(u32, i32, i32)>>, tags: &[u8]) -> Vec<u8> {
    let mut encoded = Vec::new();
    let mut last = (0i64, 0i64, 0i64);
    for (at, lat, lng) in nodes.into_iter().flatten() {
        let next = (i64::from(at), i64::from(lat), i64::from(lng));
        put_varint(&mut encoded, zigzag(next.0 - last.0));
        put_varint(&mut encoded, zigzag(next.1 - last.1));
        put_varint(&mut encoded, zigzag(next.2 - last.2));
        last = next;
    }
    let mut bytes = Vec::with_capacity(encoded.len() + 10);
    put_varint(&mut bytes, encoded.len() as u64);
    bytes.extend_from_slice(&encoded);
    bytes.extend_from_slice(&deflate(tags));
    bytes
}

/// One container's blocks of the containers' temporary file: every
/// `count`th block from `container`.
struct ContainerBlocks<'a> {
    spill: &'a Spill,
    container: usize,
    count: usize,
}

impl ContainerBlocks<'_> {
    /// Each block's nodes and deflated tags, in order.
    fn each(&self, mut each: impl FnMut(&[u8], &[u8]) -> Result<(), String>) -> Result<(), String> {
        let mut bytes = Vec::new();
        for block in (self.container..self.spill.block_count()).step_by(self.count) {
            self.spill.read(block, &mut bytes)?;
            let mut at = 0;
            let len = get_varint(&bytes, &mut at) as usize;
            each(&bytes[at..at + len], &bytes[at + len..])?;
        }
        Ok(())
    }
}

/// What a container's input is written from.
struct Source<'a> {
    ways: &'a PackedWays,
    ids: &'a NodeIds,
    tagged: &'a TaggedNodes,
    relations: &'a PackedRelations,
}

/// Writes a container's input to `path` through a partial file of its own
/// beside it, removed again on an error.
fn write_container(
    path: &Path,
    source: &Source<'_>,
    blocks: &ContainerBlocks<'_>,
    way_indices: &[u32],
    relation_indices: &[u32],
) -> Result<SplitContainer, String> {
    let (partial, file) = wayfarer_package::temp_file::create_beside(path, "partial")
        .map_err(|error| format!("{}: {error}", path.display()))?;
    let result = write_container_through(
        path,
        &partial,
        file,
        source,
        blocks,
        way_indices,
        relation_indices,
    );
    if result.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    result
}

fn write_container_through(
    path: &Path,
    partial: &Path,
    file: std::fs::File,
    source: &Source<'_>,
    blocks: &ContainerBlocks<'_>,
    way_indices: &[u32],
    relation_indices: &[u32],
) -> Result<SplitContainer, String> {
    let Source {
        ways,
        ids,
        tagged,
        relations,
    } = *source;
    // The container's located nodes, by position in `ids`.
    let mut nodes_at: Vec<(u32, i32, i32)> = Vec::new();
    blocks.each(|bytes, _| {
        let (mut at, mut last) = (0, (0i64, 0i64, 0i64));
        while at < bytes.len() {
            let node = last.0 + unzigzag(get_varint(bytes, &mut at));
            let lat = last.1 + unzigzag(get_varint(bytes, &mut at));
            let lng = last.2 + unzigzag(get_varint(bytes, &mut at));
            last = (node, lat, lng);
            nodes_at.push((node as u32, lat as i32, lng as i32));
        }
        Ok(())
    })?;
    nodes_at.sort_unstable_by_key(|(at, _, _)| *at);
    nodes_at.dedup_by_key(|(at, _, _)| *at);
    let mut out = std::io::BufWriter::new(file);
    let io = |error: std::io::Error| format!("{}: {error}", path.display());
    pbf::write_header(&mut out).map_err(io)?;
    let mut node_count = 0;
    let mut tags: Vec<Vec<(&str, &str)>> = Vec::new();
    for chunk in nodes_at.chunks(pbf::OBJECTS_PER_BLOCK) {
        let located: Vec<(usize, (i32, i32))> = chunk
            .iter()
            .map(|(at, lat, lng)| (*at as usize, (*lat, *lng)))
            .collect();
        if located.is_empty() {
            continue;
        }
        tags.resize_with(located.len(), Vec::new);
        for ((at, _), node_tags) in located.iter().zip(tags.iter_mut()) {
            tagged.tags(*at, node_tags);
        }
        let first = located[0].0;
        let id_of: Vec<i64> = ids.ids(first..located[located.len() - 1].0 + 1);
        let nodes: Vec<pbf::Node<'_>> = located
            .iter()
            .zip(&tags)
            .map(|((at, (lat, lng)), tags)| pbf::Node {
                id: id_of[at - first],
                lat: *lat,
                lng: *lng,
                tags,
            })
            .collect();
        node_count += nodes.len();
        pbf::write_nodes(&mut out, &nodes).map_err(io)?;
    }
    // The ways in order, with their tags from the container's blocks, a
    // block of the output at a time.
    let mut pending: Vec<u32> = Vec::new();
    let mut tag_bytes: Vec<u8> = Vec::new();
    let mut next = 0;
    let mut write_ways = |pending: &mut Vec<u32>, tag_bytes: &mut Vec<u8>| -> Result<(), String> {
        let mut decoded: Vec<(i64, Vec<i64>)> = Vec::with_capacity(pending.len());
        ways.each_at(pending, &mut |_, way| {
            decoded.push((way.id, way.refs.to_vec()))
        });
        let (mut tags, mut ends) = (Vec::new(), Vec::new());
        read_tags(tag_bytes, &mut tags, &mut ends);
        let chunk: Vec<pbf::Way<'_>> = decoded
            .iter()
            .zip(&ends)
            .scan(0, |start, ((id, refs), end)| {
                let way = pbf::Way {
                    id: *id,
                    tags: &tags[*start..*end],
                    refs,
                };
                *start = *end;
                Some(way)
            })
            .collect();
        pbf::write_ways(&mut out, &chunk).map_err(io)?;
        pending.clear();
        tag_bytes.clear();
        Ok(())
    };
    let mut inflated = Vec::new();
    blocks.each(|_, deflated| {
        inflate(deflated, &mut inflated)?;
        let mut at = 0;
        while at < inflated.len() {
            let end = tags_end(&inflated, at);
            tag_bytes.extend_from_slice(&inflated[at..end]);
            pending.push(way_indices[next]);
            next += 1;
            at = end;
            if pending.len() == pbf::OBJECTS_PER_BLOCK {
                write_ways(&mut pending, &mut tag_bytes)?;
            }
        }
        Ok(())
    })?;
    if !pending.is_empty() {
        write_ways(&mut pending, &mut tag_bytes)?;
    }
    debug_assert_eq!(next, way_indices.len());
    for chunk in relation_indices.chunks(pbf::OBJECTS_PER_BLOCK) {
        let decoded: Vec<Relation<'_>> =
            chunk.iter().map(|at| relations.get(*at as usize)).collect();
        pbf::write_relations(&mut out, &decoded).map_err(io)?;
    }
    let file = out.into_inner().map_err(|error| io(error.into_error()))?;
    file.sync_all().map_err(io)?;
    let byte_len = file.metadata().map_err(io)?.len();
    drop(file);
    std::fs::rename(partial, path).map_err(io)?;
    Ok(SplitContainer {
        path: path.to_path_buf(),
        way_count: way_indices.len(),
        node_count,
        relation_count: relation_indices.len(),
        byte_len,
    })
}

/// A small OSM PBF writer: one primitive group per block, nodes as dense
/// nodes at the default granularity (100 nanodegrees), no metadata, the
/// file sorted by type then id.
mod pbf {
    use std::io::{self, Write};

    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use osm_pbf_ingest::RelationMemberType;
    use rustc_hash::FxHashMap;

    use crate::road_extract::Relation;

    pub(super) const OBJECTS_PER_BLOCK: usize = 8000;

    pub(super) struct Node<'a> {
        pub id: i64,
        pub lat: i32,
        pub lng: i32,
        pub tags: &'a [(&'a str, &'a str)],
    }

    pub(super) struct Way<'a> {
        pub id: i64,
        pub tags: &'a [(&'a str, &'a str)],
        pub refs: &'a [i64],
    }

    fn varint(buf: &mut Vec<u8>, mut value: u64) {
        while value >= 0x80 {
            buf.push(value as u8 | 0x80);
            value >>= 7;
        }
        buf.push(value as u8);
    }

    fn zigzag(value: i64) -> u64 {
        ((value << 1) ^ (value >> 63)) as u64
    }

    fn key(buf: &mut Vec<u8>, field: u32, wire: u8) {
        varint(buf, (u64::from(field) << 3) | u64::from(wire));
    }

    fn bytes(buf: &mut Vec<u8>, field: u32, data: &[u8]) {
        key(buf, field, 2);
        varint(buf, data.len() as u64);
        buf.extend_from_slice(data);
    }

    fn uint(buf: &mut Vec<u8>, field: u32, value: u64) {
        key(buf, field, 0);
        varint(buf, value);
    }

    fn packed(buf: &mut Vec<u8>, field: u32, values: impl Iterator<Item = u64>) {
        let mut data = Vec::new();
        for value in values {
            varint(&mut data, value);
        }
        if !data.is_empty() {
            bytes(buf, field, &data);
        }
    }

    fn packed_delta(buf: &mut Vec<u8>, field: u32, values: impl Iterator<Item = i64>) {
        let mut last = 0i64;
        packed(
            buf,
            field,
            values.map(|value| {
                let delta = value.wrapping_sub(last);
                last = value;
                zigzag(delta)
            }),
        );
    }

    #[derive(Default)]
    struct Strings<'a> {
        index: FxHashMap<&'a str, u32>,
        table: Vec<&'a str>,
    }

    impl<'a> Strings<'a> {
        fn new() -> Self {
            Self {
                index: FxHashMap::default(),
                table: vec![""],
            }
        }

        fn get(&mut self, text: &'a str) -> u32 {
            *self.index.entry(text).or_insert_with(|| {
                self.table.push(text);
                (self.table.len() - 1) as u32
            })
        }

        fn encode(&self) -> Vec<u8> {
            let mut buf = Vec::new();
            for text in &self.table {
                bytes(&mut buf, 1, text.as_bytes());
            }
            buf
        }
    }

    fn frame(out: &mut impl Write, kind: &str, block: &[u8]) -> io::Result<()> {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(block)?;
        let compressed = encoder.finish()?;
        let mut blob = Vec::with_capacity(compressed.len() + 16);
        uint(&mut blob, 2, block.len() as u64);
        bytes(&mut blob, 3, &compressed);
        let mut header = Vec::new();
        bytes(&mut header, 1, kind.as_bytes());
        uint(&mut header, 3, blob.len() as u64);
        out.write_all(&(header.len() as u32).to_be_bytes())?;
        out.write_all(&header)?;
        out.write_all(&blob)
    }

    pub(super) fn write_header(out: &mut impl Write) -> io::Result<()> {
        let mut block = Vec::new();
        bytes(&mut block, 4, b"OsmSchema-V0.6");
        bytes(&mut block, 4, b"DenseNodes");
        bytes(&mut block, 5, b"Sort.Type_then_ID");
        bytes(&mut block, 16, b"wayfarer split");
        frame(out, "OSMHeader", &block)
    }

    fn primitive_block(strings: &Strings<'_>, group: &[u8]) -> Vec<u8> {
        let mut block = Vec::new();
        bytes(&mut block, 1, &strings.encode());
        bytes(&mut block, 2, group);
        block
    }

    pub(super) fn write_nodes(out: &mut impl Write, nodes: &[Node<'_>]) -> io::Result<()> {
        let mut strings = Strings::new();
        let mut keys_vals = Vec::new();
        let tagged = nodes.iter().any(|node| !node.tags.is_empty());
        if tagged {
            for node in nodes {
                for (key, value) in node.tags {
                    keys_vals.push(u64::from(strings.get(key)));
                    keys_vals.push(u64::from(strings.get(value)));
                }
                keys_vals.push(0);
            }
        }
        let mut dense = Vec::new();
        packed_delta(&mut dense, 1, nodes.iter().map(|node| node.id));
        packed_delta(&mut dense, 8, nodes.iter().map(|node| i64::from(node.lat)));
        packed_delta(&mut dense, 9, nodes.iter().map(|node| i64::from(node.lng)));
        packed(&mut dense, 10, keys_vals.into_iter());
        let mut group = Vec::new();
        bytes(&mut group, 2, &dense);
        frame(out, "OSMData", &primitive_block(&strings, &group))
    }

    pub(super) fn write_ways(out: &mut impl Write, ways: &[Way<'_>]) -> io::Result<()> {
        let mut strings = Strings::new();
        let mut group = Vec::new();
        for way in ways {
            let mut message = Vec::new();
            uint(&mut message, 1, way.id as u64);
            let keys: Vec<u64> = way
                .tags
                .iter()
                .map(|(key, _)| u64::from(strings.get(key)))
                .collect();
            let values: Vec<u64> = way
                .tags
                .iter()
                .map(|(_, value)| u64::from(strings.get(value)))
                .collect();
            packed(&mut message, 2, keys.into_iter());
            packed(&mut message, 3, values.into_iter());
            packed_delta(&mut message, 8, way.refs.iter().copied());
            bytes(&mut group, 3, &message);
        }
        frame(out, "OSMData", &primitive_block(&strings, &group))
    }

    pub(super) fn write_relations(
        out: &mut impl Write,
        relations: &[Relation<'_>],
    ) -> io::Result<()> {
        let mut strings = Strings::new();
        let mut group = Vec::new();
        for relation in relations {
            let mut message = Vec::new();
            uint(&mut message, 1, relation.id as u64);
            let keys: Vec<u64> = relation
                .tags
                .iter()
                .map(|(key, _)| u64::from(strings.get(key)))
                .collect();
            let values: Vec<u64> = relation
                .tags
                .iter()
                .map(|(_, value)| u64::from(strings.get(value)))
                .collect();
            packed(&mut message, 2, keys.into_iter());
            packed(&mut message, 3, values.into_iter());
            let roles: Vec<u64> = relation
                .members
                .iter()
                .map(|(_, _, role)| u64::from(strings.get(role)))
                .collect();
            packed(&mut message, 8, roles.into_iter());
            packed_delta(
                &mut message,
                9,
                relation.members.iter().map(|(_, id, _)| *id),
            );
            packed(
                &mut message,
                10,
                relation.members.iter().map(|(kind, _, _)| match kind {
                    RelationMemberType::Node => 0,
                    RelationMemberType::Way => 1,
                    RelationMemberType::Relation => 2,
                }),
            );
            bytes(&mut group, 4, &message);
        }
        frame(out, "OSMData", &primitive_block(&strings, &group))
    }
}

/// The paths [`split_by_map`] writes in `out_dir`, by container.
pub fn split_paths(out_dir: &Path, count: usize) -> Vec<PathBuf> {
    (0..count)
        .map(|container| out_dir.join(format!("c{container}.osm.pbf")))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::partition_pbf::{PbfPartitionOptions, partition_pbf};
    use wayfarer_package::CancelToken;

    fn read_all(dir: &Path, count: usize) -> Vec<Vec<u8>> {
        split_paths(dir, count)
            .iter()
            .map(|path| std::fs::read(path).unwrap())
            .collect()
    }

    fn without_times(report: &SplitReport, dir: &Path, other: &Path) -> SplitReport {
        let mut report = report.clone();
        (report.collect_ms, report.locate_ms, report.write_ms) = (0, 0, 0);
        for container in &mut report.containers {
            container.path = other.join(container.path.strip_prefix(dir).unwrap());
        }
        report
    }

    /// The road extract a partition keeps gives the split the same inputs
    /// as reading the extract again (in one pass or several, the tagged
    /// nodes kept by the last or read on their own), the partition's map is
    /// the same, and a kept extract of another dataset or an incomplete one
    /// is refused.
    #[test]
    fn a_split_from_the_partitions_kept_roads_writes_the_same_inputs() {
        let input = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/monaco.osm.pbf");
        let dir = tempfile::tempdir().unwrap();
        let mut options = PbfPartitionOptions::new(u64::MAX);
        options.threads = 2;
        options.temp_dir = dir.path().to_path_buf();
        let (_, skeleton) = partition_pbf(&input, &options, &CancelToken::new(), &|_| {}).unwrap();
        options.container_edges = 2 * skeleton.skeleton_pair_count as u64 / 6;
        let (map, _) = partition_pbf(&input, &options, &CancelToken::new(), &|_| {}).unwrap();
        assert!(map.containers.len() >= 3, "{}", map.containers.len());

        let roads = dir.path().join("roads");
        options.keep_roads = Some(roads.clone());
        // Located in several passes, as a continent is.
        options.nodes_per_pass = Some(500);
        let (kept_map, _) = partition_pbf(&input, &options, &CancelToken::new(), &|_| {}).unwrap();
        assert_eq!(kept_map, map);
        let mut kept: Vec<String> = std::fs::read_dir(&roads)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        kept.sort();
        assert_eq!(
            kept,
            [
                "node-ids.bin",
                "refs.bin",
                "relations.bin",
                "roads.json",
                "tagged-nodes.bin",
                "way-tags.bin",
                "ways.bin"
            ]
        );
        // Nothing left behind in the temporary directory.
        assert!(std::fs::read_dir(dir.path()).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".tmp")
        }));

        let count = map.containers.len();
        let (read, from_roads) = (dir.path().join("read"), dir.path().join("kept"));
        let plain = split_by_map(&input, &map, 300, &read, 2).unwrap();
        let reused =
            split_by_map_from_roads(&input, &map, 300, &from_roads, 2, &roads, &|_| {}).unwrap();
        assert!(plain.relation_count > 0);
        assert_eq!(
            without_times(&reused, &from_roads, &read),
            without_times(&plain, &read, &read)
        );
        assert_eq!(read_all(&from_roads, count), read_all(&read, count));
        // The kept files stay, and serve again, without reading the
        // extract: a file of its length will do.
        let again = dir.path().join("again");
        let blank = dir.path().join("blank.osm.pbf");
        std::fs::write(
            &blank,
            vec![0u8; std::fs::metadata(&input).unwrap().len() as usize],
        )
        .unwrap();
        split_by_map_from_roads(&blank, &map, 300, &again, 2, &roads, &|_| {}).unwrap();
        assert_eq!(read_all(&again, count), read_all(&read, count));
        // Several passes, the last keeping the tagged nodes (two passes, the
        // last of two fifths of the nodes, beside the tags' fifth), give the
        // same inputs as one.
        let passes = dir.path().join("passes");
        let nodes_per_pass = Some(skeleton.node_count * 3 / 5 + 1);
        split_by_map_with(&input, &map, 300, &passes, 2, nodes_per_pass, &|_| {}).unwrap();
        assert_eq!(read_all(&passes, count), read_all(&read, count));

        let mut other = map.clone();
        other.dataset_hash = "0".repeat(64);
        let error = split_by_map_from_roads(&input, &other, 300, &again, 2, &roads, &|_| {})
            .err()
            .unwrap();
        assert!(error.contains("another extract"), "{error}");
        let krakow =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/krakow-centre.osm.pbf");
        let error = split_by_map_from_roads(&krakow, &map, 300, &again, 2, &roads, &|_| {})
            .err()
            .unwrap();
        assert!(error.contains("bytes"), "{error}");
        std::fs::remove_file(roads.join("roads.json")).unwrap();
        let error = split_by_map_from_roads(&input, &map, 300, &again, 2, &roads, &|_| {})
            .err()
            .unwrap();
        assert!(error.contains("roads.json"), "{error}");
    }
}
