//! Splitting an OSM extract into the inputs of a container map's
//! containers, in one streaming read of the ways and one of the nodes
//! (`docs/design/format-3.md`, section 6).
//!
//! Each container's input holds every road way (the compile's own filter)
//! with a node in the container's cells (the map's runs and exceptions,
//! [`ContainerMap::container_cells`]) buffered by the halo, whole, with its
//! nodes (the tagged ones the compile keeps with their tags) and every
//! restriction, route or lane connectivity relation with one of those ways as a member, and
//! every way through a shared node of a way one of whose nodes the
//! container owns (so that the next junction past an owned node is one in
//! the container's compile, however long the edge to it). The
//! cells follow the container whatever its shape, unlike a bounding box. A
//! compile of the input by the map (`ContainerSpec::from_map`) then finds
//! the container whole.
//!
//! The ways' tags (deflated) and their refs' locations are kept in
//! temporary files in way order (`road_extract`), read only by sweeps over
//! the ways; the last sweep appends each way, with its nodes' locations and
//! its tags, to its containers' blocks of another temporary file, from which
//! alone each container's input is then written: no location is looked up by
//! node, no tag is held in memory, and the ways are decoded once per sweep
//! however many containers there are (a continent's ways, in id order, are
//! spread over all of them).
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
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use wayfarer_package::container_map::ContainerMap;

use crate::KEPT_NODES;
use crate::road_extract::{
    KeptRoads, PackedRelations, PackedWays, Relation, Spill, TaggedNodes, Way, deflate, get_varint,
    inflate, is_kept_relation, locate_way_refs, open_kept_roads, put_varint, read_road_ways,
    read_tags, road_node_ids, slot_location, tags_end, unzigzag, zigzag,
};

/// Blocks of ways whose containers are found at once, the ways then
/// appended to each container's spill, and the blocks one task takes.
const SPILL_BLOCKS: usize = 256;
const TASK_BLOCKS: usize = 8;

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

/// The owners of road nodes that mostly lie close to the one before: the
/// rectangle around the last one known to have its owner throughout.
struct Owners<'a> {
    map: &'a ContainerMap,
    index: &'a CellIndex,
    /// The map's cells that hold an exception.
    exception_cells: &'a FxHashSet<(i32, i32)>,
    around: Rectangle,
    owner: u16,
}

/// A grid's cell, in 1e-7 degrees; none at first.
#[derive(Default)]
struct Rectangle {
    rows: std::ops::Range<i64>,
    columns: std::ops::Range<i64>,
}

impl Rectangle {
    /// The cell of a grid of `cell_e7` that holds a point.
    fn around(cell_e7: i32, lat_e7: i32, lng_e7: i32) -> Self {
        let range = |at: i32| {
            let start = i64::from(at.div_euclid(cell_e7)) * i64::from(cell_e7);
            start..start + i64::from(cell_e7)
        };
        Self {
            rows: range(lat_e7),
            columns: range(lng_e7),
        }
    }

    fn holds(&self, lat_e7: i32, lng_e7: i32) -> bool {
        self.rows.contains(&i64::from(lat_e7)) && self.columns.contains(&i64::from(lng_e7))
    }
}

/// The cells of `map` that hold an exception.
fn exception_cells(map: &ContainerMap) -> FxHashSet<(i32, i32)> {
    map.exceptions
        .iter()
        .map(|[lat, lng, _]| (lat.div_euclid(map.cell_e7), lng.div_euclid(map.cell_e7)))
        .collect()
}

impl<'a> Owners<'a> {
    fn new(
        map: &'a ContainerMap,
        index: &'a CellIndex,
        exception_cells: &'a FxHashSet<(i32, i32)>,
    ) -> Self {
        Self {
            map,
            index,
            exception_cells,
            around: Rectangle::default(),
            owner: 0,
        }
    }

    /// [`ContainerMap::owner`] of a road node (1e-7 degrees).
    fn of(&mut self, lat_e7: i32, lng_e7: i32) -> u16 {
        if self.around.holds(lat_e7, lng_e7) {
            return self.owner;
        }
        // Where one container alone reaches, it owns every road node: the
        // map covers them all, and a container reaches its own cells.
        // Elsewhere a cell has one owner but for its exceptions.
        let (cell_e7, owner) = match self.index.at(lat_e7, lng_e7) {
            [only] => (self.index.cell_e7, *only),
            _ => (self.map.cell_e7, self.map.owner(lat_e7, lng_e7).0 as u16),
        };
        let cell = (lat_e7.div_euclid(cell_e7), lng_e7.div_euclid(cell_e7));
        self.owner = owner;
        self.around = if cell_e7 == self.map.cell_e7 && self.exception_cells.contains(&cell) {
            Rectangle::default()
        } else {
            Rectangle::around(cell_e7, lat_e7, lng_e7)
        };
        owner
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
    let member_ways = MemberWays::new(member_ways);
    // A way whose nodes two containers own: each needs every way through
    // the way's shared nodes, so that their junctions are junctions in its
    // compile too, however far past its halo the way's next junction lies.
    // `(node, container)` where the node's owner is another container.
    let exception_cells = exception_cells(map);
    let mut through: Vec<(u32, u16)> = coords
        .fold(
            &ways,
            || {
                (
                    Vec::new(),
                    Vec::new(),
                    Owners::new(map, &index, &exception_cells),
                )
            },
            |(found, nodes, owners): &mut (NodeContainers, Vec<(usize, u16)>, Owners<'_>),
             way,
             slots| {
                let mut owner_of = |slot: &[u8]| {
                    let (lat, lng) = slot_location(slot)?;
                    Some(owners.of(lat, lng))
                };
                // Nearly every way has one owner, and needs no lookup.
                let mut own = slots.as_chunks::<8>().0.iter().filter_map(|s| owner_of(s));
                let first = own.next();
                if own.all(|own| Some(own) == first) {
                    return;
                }
                nodes.clear();
                nodes.extend(
                    way.refs
                        .iter()
                        .zip(slots.as_chunks::<8>().0)
                        .filter_map(|(id, slot)| Some((ids.index_of(*id)?, owner_of(slot)?))),
                );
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
                a
            },
        )
        .0;
    through.par_sort_unstable();
    through.dedup();
    let through = Through::new(
        through
            .into_iter()
            .map(|(at, container)| (ids.id_at(at as usize), container))
            .collect(),
    );
    drop(shared);
    let node_count = ids.len();
    let tagged_ids = tagged.node_ids(&ids);
    drop(ids);
    // Each way goes to every container one of its nodes' cells reaches, and
    // to those `through` names for its nodes: with its nodes, their
    // locations and its tags, to each of those containers' blocks of a
    // temporary file (one block per container per batch of ways), so that a
    // container's input is made from its blocks alone.
    let mut member_containers: Vec<(u32, u16)> = Vec::new();
    let mut spill = Spill::new(out_dir, "containers")?;
    let blocks = ways.block_count();
    let mut sizes = vec![ContainerSize::default(); count];
    let mut find = |batch: std::ops::Range<usize>| -> Result<_, String> {
        let batch: Vec<usize> = batch.collect();
        let found: Vec<TaskFound> = batch
            .par_chunks(TASK_BLOCKS)
            .with_max_len(1)
            .map(|blocks| {
                let mut found = TaskFound {
                    ways: Vec::new(),
                    members: Vec::new(),
                };
                found.ways.resize_with(count, WayWriter::default);
                let mut tags = Vec::new();
                let mut set: Vec<u16> = Vec::new();
                // The index's cell around the last node, and who reaches it.
                let mut around = Rectangle::default();
                let mut reached: &[u16] = &[];
                for block in blocks {
                    ways.block_tags(*block, &mut tags)?;
                    let mut tags_at = 0;
                    coords.each_in_block(&ways, *block, &mut |_, way, slots| {
                        let tags_start = tags_at;
                        tags_at = tags_end(&tags, tags_at);
                        set.clear();
                        let mut any = false;
                        for (node, slot) in way.refs.iter().zip(slots.as_chunks::<8>().0) {
                            let Some((lat, lng)) = slot_location(slot) else {
                                continue;
                            };
                            let same_cell = around.holds(lat, lng);
                            if !same_cell {
                                around = Rectangle::around(index.cell_e7, lat, lng);
                                reached = index.at(lat, lng);
                            }
                            if !std::mem::replace(&mut any, true) || !same_cell {
                                for container in reached {
                                    if !set.contains(container) {
                                        set.push(*container);
                                    }
                                }
                            }
                            for (_, container) in through.of(*node) {
                                if !set.contains(container) {
                                    set.push(*container);
                                }
                            }
                        }
                        for container in &set {
                            found.ways[*container as usize].push(
                                &way,
                                slots,
                                &tags[tags_start..tags_at],
                            );
                        }
                        if let Some(member) = member_ways.position(way.id) {
                            found
                                .members
                                .extend(set.iter().map(|container| (member as u32, *container)));
                        }
                    });
                }
                Ok(found)
            })
            .collect::<Result<_, String>>()?;
        let encoded: Vec<Vec<u8>> = (0..count)
            .into_par_iter()
            .map(|container| encode_container_block(found.iter().map(|task| &task.ways[container])))
            .collect();
        for task in &found {
            for (size, ways) in sizes.iter_mut().zip(&task.ways) {
                size.ways += ways.count;
                size.refs += ways.ref_count;
                size.tags += ways.tags.len();
            }
        }
        let members: Vec<Vec<(u32, u16)>> = found.into_iter().map(|task| task.members).collect();
        Ok((encoded, members))
    };
    // One batch is written while the next one's containers are found.
    let mut waiting: Vec<Vec<u8>> = Vec::new();
    for first in (0..blocks).step_by(SPILL_BLOCKS) {
        let (written, found) = rayon::join(
            || waiting.iter().try_for_each(|bytes| spill.push(bytes)),
            || find(first..(first + SPILL_BLOCKS).min(blocks)),
        );
        written?;
        let members;
        (waiting, members) = found?;
        member_containers.extend(members.into_iter().flatten());
    }
    waiting.iter().try_for_each(|bytes| spill.push(bytes))?;
    drop(waiting);
    let way_count = ways.len();
    drop(ways);
    drop(coords);
    // Each relation goes to every container one of its ways went to.
    member_containers.par_sort_unstable();
    member_containers.dedup();
    let mut containers_of = vec![0u32; member_ways.ids.len() + 1];
    for (member, _) in &member_containers {
        containers_of[*member as usize + 1] += 1;
    }
    for at in 1..containers_of.len() {
        containers_of[at] += containers_of[at - 1];
    }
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
                    let Some(member) = member_ways.position(id) else {
                        continue;
                    };
                    let containers =
                        containers_of[member] as usize..containers_of[member + 1] as usize;
                    for (_, container) in &member_containers[containers] {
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
        tagged: &tagged,
        tagged_ids: &tagged_ids,
        relations: &relations,
    };
    let containers = relations_per_container
        .par_iter()
        .enumerate()
        .map(|(container, relation_indices)| {
            write_container(
                &out_dir.join(format!("c{container}.osm.pbf")),
                &source,
                &ContainerBlocks {
                    spill: &spill,
                    container,
                    count,
                    size: sizes[container],
                },
                relation_indices,
            )
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(SplitReport {
        way_count,
        node_count,
        relation_count: relations.len(),
        containers,
        collect_ms,
        locate_ms,
        write_ms: written_at.elapsed().as_millis(),
    })
}

/// Where ids are in an ascending list that is searched some hundred million
/// times: it leaves each search a few ids.
struct Directory {
    first: i64,
    /// The ids from the first on, in cells of `1 << shift` ids: where each
    /// cell's start in the list, and the end.
    starts: Vec<u32>,
    shift: u32,
}

impl Directory {
    /// Of the `len` ids that `id_at` gives.
    fn new(len: usize, id_at: impl Fn(usize) -> i64) -> Self {
        let mut directory = Self {
            first: 0,
            starts: Vec::new(),
            shift: 0,
        };
        if len == 0 {
            return directory;
        }
        directory.first = id_at(0);
        // About one cell per four ids at most.
        let reach = id_at(len - 1).wrapping_sub(directory.first) as u64;
        while directory.shift < 63 && reach >> directory.shift > len as u64 / 4 {
            directory.shift += 1;
        }
        directory
            .starts
            .reserve_exact((reach >> directory.shift) as usize + 2);
        for at in 0..len {
            let cell = (id_at(at).wrapping_sub(directory.first) as u64 >> directory.shift) as usize;
            while directory.starts.len() <= cell {
                directory.starts.push(at as u32);
            }
        }
        directory.starts.push(len as u32);
        directory
    }

    /// The part of the list that holds `id` wherever it is in it.
    fn near(&self, id: i64) -> std::ops::Range<usize> {
        if id < self.first {
            return 0..0;
        }
        let cell = (id.wrapping_sub(self.first) as u64 >> self.shift) as usize;
        match (self.starts.get(cell), self.starts.get(cell.wrapping_add(1))) {
            (Some(from), Some(to)) => *from as usize..*to as usize,
            _ => 0..0,
        }
    }
}

/// The ways that relations name, by id.
struct MemberWays {
    /// Ascending.
    ids: Vec<i64>,
    directory: Directory,
}

impl MemberWays {
    fn new(ids: Vec<i64>) -> Self {
        let directory = Directory::new(ids.len(), |at| ids[at]);
        Self { ids, directory }
    }

    /// Where way `id` is in `ids`.
    fn position(&self, id: i64) -> Option<usize> {
        let near = self.directory.near(id);
        let found = self.ids[near.clone()].binary_search(&id).ok()?;
        Some(near.start + found)
    }
}

/// `(road node, container)` pairs.
type NodeContainers = Vec<(u32, u16)>;

/// The containers that need every way through a node besides those it
/// reaches, for the few nodes that have any.
struct Through {
    /// `(node id, container)`, ascending.
    pairs: Vec<(i64, u16)>,
    directory: Directory,
    /// A bit per [`Through::slot`] some node here falls in.
    may_hold: Vec<u64>,
}

impl Through {
    fn new(pairs: Vec<(i64, u16)>) -> Self {
        debug_assert!(pairs.is_sorted());
        // At least 16 bits a pair: one lookup in 16 or fewer goes further.
        let words = (pairs.len() / 4 + 1).next_power_of_two();
        let mut through = Self {
            directory: Directory::new(pairs.len(), |at| pairs[at].0),
            pairs,
            may_hold: vec![0; words],
        };
        for at in 0..through.pairs.len() {
            let slot = through.slot(through.pairs[at].0);
            through.may_hold[slot / 64] |= 1 << (slot % 64);
        }
        through
    }

    /// Nodes with ids close by, as a way's mostly are, share a word.
    fn slot(&self, node: i64) -> usize {
        let hash = (node as u64 / 64).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 24;
        (hash as usize & (self.may_hold.len() - 1)) * 64 + node as usize % 64
    }

    /// `node`'s pairs.
    fn of(&self, node: i64) -> &[(i64, u16)] {
        let slot = self.slot(node);
        if self.may_hold[slot / 64] >> (slot % 64) & 1 == 0 {
            return &[];
        }
        let near = &self.pairs[self.directory.near(node)];
        let rest = &near[near.partition_point(|(other, _)| *other < node)..];
        &rest[..rest.partition_point(|(other, _)| *other == node)]
    }
}

/// What one task's blocks of ways give each container, and the `(member
/// way, container)` pairs.
struct TaskFound {
    ways: Vec<WayWriter>,
    members: Vec<(u32, u16)>,
}

/// A container's ways of one task, packed: per way its id, the count of its
/// refs with whether any has no location, and per ref its node id and its
/// location (or, in a way with refs without one, 0 for such a ref and 1
/// before a location), all as deltas from the one before; and the ways'
/// tags, one after another.
#[derive(Default)]
struct WayWriter {
    count: usize,
    ref_count: usize,
    bytes: Vec<u8>,
    tags: Vec<u8>,
    last: WayDeltas,
}

/// What a container's blocks hold in all: ways, their refs, and bytes of
/// their tags inflated.
#[derive(Default, Clone, Copy)]
struct ContainerSize {
    ways: usize,
    refs: usize,
    tags: usize,
}

/// The last way id, node id and location of a [`WayWriter`]'s ways.
#[derive(Default, Clone, Copy)]
struct WayDeltas {
    way: i64,
    node: i64,
    lat: i64,
    lng: i64,
}

impl WayWriter {
    /// `slots` holds the refs' locations ([`slot_location`]).
    fn push(&mut self, way: &Way<'_>, slots: &[u8], tags: &[u8]) {
        let slots = slots.as_chunks::<8>().0;
        let (bytes, last) = (&mut self.bytes, &mut self.last);
        self.count += 1;
        self.ref_count += way.refs.len();
        put_varint(bytes, zigzag(way.id.wrapping_sub(last.way)));
        last.way = way.id;
        let partial = slots.iter().any(|slot| slot_location(slot).is_none());
        put_varint(bytes, (way.refs.len() as u64) << 1 | u64::from(partial));
        for (node, slot) in way.refs.iter().zip(slots) {
            put_varint(bytes, zigzag(node.wrapping_sub(last.node)));
            last.node = *node;
            let location = slot_location(slot);
            if partial {
                bytes.push(u8::from(location.is_some()));
            }
            if let Some((lat, lng)) = location {
                put_varint(bytes, zigzag(i64::from(lat) - last.lat));
                put_varint(bytes, zigzag(i64::from(lng) - last.lng));
                (last.lat, last.lng) = (i64::from(lat), i64::from(lng));
            }
        }
        self.tags.extend_from_slice(tags);
    }
}

/// A container's block of the containers' temporary file for one batch of
/// ways: the length of its ways, each task's after their count, then the
/// ways' tags deflated.
fn encode_container_block<'t>(tasks: impl Iterator<Item = &'t WayWriter>) -> Vec<u8> {
    let (mut ways, mut tags) = (Vec::new(), Vec::new());
    for task in tasks.filter(|task| task.count > 0) {
        put_varint(&mut ways, task.count as u64);
        ways.extend_from_slice(&task.bytes);
        tags.extend_from_slice(&task.tags);
    }
    let mut bytes = Vec::with_capacity(ways.len() + 10);
    put_varint(&mut bytes, ways.len() as u64);
    bytes.extend_from_slice(&ways);
    bytes.extend_from_slice(&deflate(&tags));
    bytes
}

/// A container's ways, from its blocks.
#[derive(Default)]
struct ContainerWays {
    ids: Vec<i64>,
    /// Every way's refs, and where each way's end.
    refs: Vec<i64>,
    ends: Vec<usize>,
    /// The ways' tags, one after another.
    tags: Vec<u8>,
    /// The located nodes `(id, lat, lng)`, one per ref.
    nodes: Vec<(i64, i32, i32)>,
}

impl ContainerWays {
    /// Appends the ways of a block ([`encode_container_block`]).
    fn read(&mut self, bytes: &[u8]) {
        let mut at = 0;
        while at < bytes.len() {
            let mut last = WayDeltas::default();
            for _ in 0..get_varint(bytes, &mut at) {
                last.way = last.way.wrapping_add(unzigzag(get_varint(bytes, &mut at)));
                self.ids.push(last.way);
                let head = get_varint(bytes, &mut at);
                let partial = head & 1 != 0;
                for _ in 0..head >> 1 {
                    last.node = last.node.wrapping_add(unzigzag(get_varint(bytes, &mut at)));
                    self.refs.push(last.node);
                    if partial {
                        at += 1;
                        if bytes[at - 1] == 0 {
                            continue;
                        }
                    }
                    last.lat += unzigzag(get_varint(bytes, &mut at));
                    last.lng += unzigzag(get_varint(bytes, &mut at));
                    self.nodes
                        .push((last.node, last.lat as i32, last.lng as i32));
                }
                self.ends.push(self.refs.len());
            }
        }
    }
}

/// One container's blocks of the containers' temporary file: every
/// `count`th block from `container`.
struct ContainerBlocks<'a> {
    spill: &'a Spill,
    container: usize,
    count: usize,
    size: ContainerSize,
}

impl ContainerBlocks<'_> {
    /// Each block's ways and deflated tags, in order.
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
    tagged: &'a TaggedNodes,
    /// The tagged nodes' ids.
    tagged_ids: &'a [i64],
    relations: &'a PackedRelations,
}

/// Writes a container's input to `path` through a partial file of its own
/// beside it, removed again on an error.
fn write_container(
    path: &Path,
    source: &Source<'_>,
    blocks: &ContainerBlocks<'_>,
    relation_indices: &[u32],
) -> Result<SplitContainer, String> {
    let (partial, file) = wayfarer_package::temp_file::create_beside(path, "partial")
        .map_err(|error| format!("{}: {error}", path.display()))?;
    let result = write_container_through(path, &partial, file, source, blocks, relation_indices);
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
    relation_indices: &[u32],
) -> Result<SplitContainer, String> {
    let Source {
        tagged,
        tagged_ids,
        relations,
    } = *source;
    let ContainerSize {
        ways: way_count,
        refs: ref_count,
        tags: tag_bytes,
    } = blocks.size;
    let mut ways = ContainerWays {
        ids: Vec::with_capacity(way_count),
        refs: Vec::with_capacity(ref_count),
        ends: Vec::with_capacity(way_count),
        tags: Vec::with_capacity(tag_bytes),
        nodes: Vec::with_capacity(ref_count),
    };
    let mut inflated = Vec::new();
    blocks.each(|bytes, deflated| {
        ways.read(bytes);
        inflate(deflated, &mut inflated)?;
        ways.tags.extend_from_slice(&inflated);
        Ok(())
    })?;
    drop(inflated);
    let io = |error: std::io::Error| format!("{}: {error}", path.display());
    let mut out = pbf::Writer::new(std::io::BufWriter::new(file)).map_err(io)?;
    let mut located = std::mem::take(&mut ways.nodes);
    located.sort_unstable_by_key(|(id, _, _)| *id);
    located.dedup_by_key(|(id, _, _)| *id);
    let node_count = located.len();
    // The tagged node a search last came to: the nodes ascend.
    let mut next_tagged = 0;
    let mut tags: Vec<(&str, &str)> = Vec::new();
    for chunk in located.chunks(pbf::OBJECTS_PER_BLOCK) {
        tags.clear();
        let mut ends = Vec::with_capacity(chunk.len());
        for (id, _, _) in chunk {
            if tagged_ids.get(next_tagged).is_some_and(|next| next < id) {
                next_tagged += gallop(&tagged_ids[next_tagged..], *id);
            }
            if tagged_ids.get(next_tagged) == Some(id) {
                tagged.tags(next_tagged, &mut tags);
            }
            ends.push(tags.len());
        }
        let mut start = 0;
        let nodes: Vec<pbf::Node<'_>> = chunk
            .iter()
            .zip(&ends)
            .map(|((id, lat, lng), end)| pbf::Node {
                id: *id,
                lat: *lat,
                lng: *lng,
                tags: &tags[std::mem::replace(&mut start, *end)..*end],
            })
            .collect();
        out.nodes(&nodes).map_err(io)?;
    }
    drop(located);
    // The ways in order, a block of the output at a time.
    let (mut refs_at, mut tags_at) = (0, 0);
    let (mut tags, mut ends) = (Vec::new(), Vec::new());
    for (ids, ref_ends) in ways
        .ids
        .chunks(pbf::OBJECTS_PER_BLOCK)
        .zip(ways.ends.chunks(pbf::OBJECTS_PER_BLOCK))
    {
        let tags_start = tags_at;
        for _ in ids {
            tags_at = tags_end(&ways.tags, tags_at);
        }
        read_tags(&ways.tags[tags_start..tags_at], &mut tags, &mut ends);
        let mut tag_start = 0;
        let chunk: Vec<pbf::Way<'_>> = ids
            .iter()
            .zip(ref_ends)
            .zip(&ends)
            .map(|((id, ref_end), tag_end)| pbf::Way {
                id: *id,
                tags: &tags[std::mem::replace(&mut tag_start, *tag_end)..*tag_end],
                refs: &ways.refs[std::mem::replace(&mut refs_at, *ref_end)..*ref_end],
            })
            .collect();
        out.ways(&chunk).map_err(io)?;
    }
    let way_count = ways.ids.len();
    drop(ways);
    for chunk in relation_indices.chunks(pbf::OBJECTS_PER_BLOCK) {
        let decoded: Vec<Relation<'_>> =
            chunk.iter().map(|at| relations.get(*at as usize)).collect();
        out.relations(&decoded).map_err(io)?;
    }
    let file = out
        .into_inner()
        .into_inner()
        .map_err(|error| io(error.into_error()))?;
    file.sync_all().map_err(io)?;
    let byte_len = file.metadata().map_err(io)?.len();
    drop(file);
    std::fs::rename(partial, path).map_err(io)?;
    Ok(SplitContainer {
        path: path.to_path_buf(),
        way_count,
        node_count,
        relation_count: relation_indices.len(),
        byte_len,
    })
}

/// How many of the ascending `values` are below `value`: quick when few
/// are.
fn gallop(values: &[i64], value: i64) -> usize {
    let mut reach = 1;
    while reach < values.len() && values[reach - 1] < value {
        reach *= 2;
    }
    let from = reach / 2;
    let to = reach.min(values.len());
    from + values[from..to].partition_point(|other| *other < value)
}

/// A small OSM PBF writer: one primitive group per block, nodes as dense
/// nodes at the default granularity (100 nanodegrees), no metadata, the
/// file sorted by type then id.
mod pbf {
    use std::io::{self, Write};

    use flate2::{Compress, Compression, FlushCompress, Status};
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

    fn delta(last: &mut i64, value: i64) -> u64 {
        zigzag(value.wrapping_sub(std::mem::replace(last, value)))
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

        fn encode(&self, buf: &mut Vec<u8>) {
            for text in &self.table {
                bytes(buf, 1, text.as_bytes());
            }
        }
    }

    /// Writes an extract to `out`. The buffers and the deflater, some
    /// hundreds of kilobytes, serve every block of it.
    pub(super) struct Writer<W> {
        out: W,
        deflater: Compress,
        /// One packed field's values, one object, the block's group, the
        /// strings' table, the block, the block compressed and the piece of
        /// it the deflater has room for at a time.
        values: Vec<u8>,
        message: Vec<u8>,
        group: Vec<u8>,
        table: Vec<u8>,
        block: Vec<u8>,
        compressed: Vec<u8>,
        piece: Vec<u8>,
    }

    impl<W: Write> Writer<W> {
        /// Writes the header to `out` first.
        pub(super) fn new(out: W) -> io::Result<Self> {
            let mut writer = Self {
                out,
                deflater: Compress::new(Compression::default(), true),
                values: Vec::new(),
                message: Vec::new(),
                group: Vec::new(),
                table: Vec::new(),
                block: Vec::new(),
                compressed: Vec::new(),
                piece: Vec::with_capacity(32 * 1024),
            };
            bytes(&mut writer.block, 4, b"OsmSchema-V0.6");
            bytes(&mut writer.block, 4, b"DenseNodes");
            bytes(&mut writer.block, 5, b"Sort.Type_then_ID");
            bytes(&mut writer.block, 16, b"wayfarer split");
            writer.frame("OSMHeader")?;
            Ok(writer)
        }

        pub(super) fn into_inner(self) -> W {
            self.out
        }

        #[cfg(test)]
        pub(super) fn written(&self) -> &W {
            &self.out
        }

        #[cfg(test)]
        pub(super) fn block(&self) -> &[u8] {
            &self.block
        }

        /// Appends a packed field to the object.
        fn packed(&mut self, field: u32, values: impl Iterator<Item = u64>) {
            self.values.clear();
            for value in values {
                varint(&mut self.values, value);
            }
            if !self.values.is_empty() {
                bytes(&mut self.message, field, &self.values);
            }
        }

        fn packed_delta(&mut self, field: u32, values: impl Iterator<Item = i64>) {
            let mut last = 0i64;
            self.packed(field, values.map(|value| delta(&mut last, value)));
        }

        /// Appends the object to the group and begins another.
        fn object(&mut self, field: u32) {
            bytes(&mut self.group, field, &self.message);
            self.message.clear();
        }

        /// Writes the group as a block and begins another.
        fn primitive_block(&mut self, strings: &Strings<'_>) -> io::Result<()> {
            self.table.clear();
            strings.encode(&mut self.table);
            self.block.clear();
            bytes(&mut self.block, 1, &self.table);
            bytes(&mut self.block, 2, &self.group);
            self.group.clear();
            self.frame("OSMData")
        }

        fn frame(&mut self, kind: &str) -> io::Result<()> {
            self.deflate_block()?;
            let mut blob = Vec::with_capacity(16);
            uint(&mut blob, 2, self.block.len() as u64);
            key(&mut blob, 3, 2);
            varint(&mut blob, self.compressed.len() as u64);
            let mut header = Vec::new();
            bytes(&mut header, 1, kind.as_bytes());
            uint(&mut header, 3, (blob.len() + self.compressed.len()) as u64);
            self.out.write_all(&(header.len() as u32).to_be_bytes())?;
            self.out.write_all(&header)?;
            self.out.write_all(&blob)?;
            self.out.write_all(&self.compressed)
        }

        /// As [`flate2::write::ZlibEncoder`] does it, byte for byte: which
        /// bytes come out can depend on when the deflater learns of the end
        /// and on where it runs out of room.
        fn deflate_block(&mut self) -> io::Result<()> {
            self.deflater.reset();
            self.compressed.clear();
            let mut status = Status::Ok;
            while status != Status::StreamEnd {
                let rest = &self.block[self.deflater.total_in() as usize..];
                let flush = if rest.is_empty() {
                    FlushCompress::Finish
                } else {
                    FlushCompress::None
                };
                self.piece.clear();
                status = self.deflater.compress_vec(rest, &mut self.piece, flush)?;
                self.compressed.extend_from_slice(&self.piece);
            }
            Ok(())
        }

        pub(super) fn nodes(&mut self, nodes: &[Node<'_>]) -> io::Result<()> {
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
            self.packed_delta(1, nodes.iter().map(|node| node.id));
            self.packed_delta(8, nodes.iter().map(|node| i64::from(node.lat)));
            self.packed_delta(9, nodes.iter().map(|node| i64::from(node.lng)));
            self.packed(10, keys_vals.into_iter());
            self.object(2);
            self.primitive_block(&strings)
        }

        /// Begins an object with its id and tags.
        fn tagged_object<'t>(
            &mut self,
            id: i64,
            tags: &[(&'t str, &'t str)],
            strings: &mut Strings<'t>,
        ) {
            uint(&mut self.message, 1, id as u64);
            self.packed(2, tags.iter().map(|(key, _)| u64::from(strings.get(key))));
            self.packed(
                3,
                tags.iter().map(|(_, value)| u64::from(strings.get(value))),
            );
        }

        pub(super) fn ways(&mut self, ways: &[Way<'_>]) -> io::Result<()> {
            let mut strings = Strings::new();
            for way in ways {
                self.tagged_object(way.id, way.tags, &mut strings);
                self.packed_delta(8, way.refs.iter().copied());
                self.object(3);
            }
            self.primitive_block(&strings)
        }

        pub(super) fn relations(&mut self, relations: &[Relation<'_>]) -> io::Result<()> {
            let mut strings = Strings::new();
            for relation in relations {
                self.tagged_object(relation.id, &relation.tags, &mut strings);
                let members = &relation.members;
                self.packed(
                    8,
                    members
                        .iter()
                        .map(|(_, _, role)| u64::from(strings.get(role))),
                );
                self.packed_delta(9, members.iter().map(|(_, id, _)| *id));
                self.packed(
                    10,
                    members.iter().map(|(kind, _, _)| match kind {
                        RelationMemberType::Node => 0,
                        RelationMemberType::Way => 1,
                        RelationMemberType::Relation => 2,
                    }),
                );
                self.object(4);
            }
            self.primitive_block(&strings)
        }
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

    fn slots_of(locations: &[Option<(i32, i32)>]) -> Vec<u8> {
        let missing = (i32::MIN, i32::MIN);
        locations
            .iter()
            .flat_map(|at| {
                let (lat, lng) = at.unwrap_or(missing);
                [lat.to_le_bytes(), lng.to_le_bytes()].concat()
            })
            .collect()
    }

    /// Whatever the deflater wrote before, a block of any size comes out as
    /// a [`flate2::write::ZlibEncoder`] writes it, and nothing of the one
    /// before is left in it.
    #[test]
    fn blocks_are_deflated_as_by_an_encoder_of_their_own() {
        use std::io::Write;
        let mut writer = pbf::Writer::new(Vec::new()).unwrap();
        let mut random = 1u32;
        let mut expected = writer.written().to_vec();
        for count in [1, 700, 0, 8000, 3] {
            let refs: Vec<i64> = (0..count * 9)
                .map(|_| {
                    random = random.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                    i64::from(random >> 12)
                })
                .collect();
            let values: Vec<String> = (0..count).map(|at| format!("name {}", at % 90)).collect();
            let tags: Vec<_> = values
                .iter()
                .map(|value| [("name", value.as_str())])
                .collect();
            let ways: Vec<pbf::Way<'_>> = (0..count as usize)
                .map(|at| pbf::Way {
                    id: at as i64 * 3,
                    tags: &tags[at],
                    refs: &refs[at * 9..at * 9 + 9],
                })
                .collect();
            writer.ways(&ways).unwrap();
            let mut encoder =
                flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            encoder.write_all(writer.block()).unwrap();
            let compressed = encoder.finish().unwrap();
            assert!(writer.written().ends_with(&compressed));
            // Another writer's block after its header.
            let mut alone = pbf::Writer::new(Vec::new()).unwrap();
            let header = alone.written().len();
            alone.ways(&ways).unwrap();
            expected.extend_from_slice(&alone.written()[header..]);
        }
        assert_eq!(*writer.written(), expected);
    }

    /// A container's ways come back from its blocks as they went in, over
    /// several tasks and blocks, refs without a location included.
    #[test]
    fn a_containers_ways_read_back_from_its_blocks() {
        type Located = Vec<(i64, Option<(i32, i32)>)>;
        let ways: Vec<(i64, Located)> = vec![
            (7, vec![(12_000_000_000, Some((500_000_000, -1)))]),
            (9, vec![(3, None), (5, Some((-900_000_000, 1_800_000_000)))]),
            (10, vec![]),
            (4_000_000_000, vec![(5, None), (4, None)]),
            (-3, vec![(5, Some((1, 2))), (6, Some((3, 4))), (5, None)]),
        ];
        let mut read = ContainerWays::default();
        for block in [&ways[..3], &ways[3..]] {
            // A task per two ways, and one that gave the container none.
            let mut tasks = vec![WayWriter::default()];
            for some in block.chunks(2) {
                let mut task = WayWriter::default();
                for (id, nodes) in some {
                    let refs: Vec<i64> = nodes.iter().map(|(node, _)| *node).collect();
                    let locations: Vec<_> = nodes.iter().map(|(_, at)| *at).collect();
                    let way = Way {
                        id: *id,
                        refs: &refs,
                    };
                    task.push(&way, &slots_of(&locations), &[0]);
                }
                tasks.push(task);
            }
            let bytes = encode_container_block(tasks.iter());
            let mut at = 0;
            let len = get_varint(&bytes, &mut at) as usize;
            read.read(&bytes[at..at + len]);
            let mut tags = Vec::new();
            inflate(&bytes[at + len..], &mut tags).unwrap();
            assert_eq!(tags, vec![0; block.len()]);
        }
        let ids: Vec<i64> = ways.iter().map(|(id, _)| *id).collect();
        assert_eq!(read.ids, ids);
        let all: Located = ways.iter().flat_map(|(_, nodes)| nodes.clone()).collect();
        let refs: Vec<i64> = all.iter().map(|(node, _)| *node).collect();
        assert_eq!(read.refs, refs);
        assert_eq!(read.ends, [1, 3, 3, 5, 8]);
        let located: Vec<(i64, i32, i32)> = all
            .iter()
            .filter_map(|(node, at)| at.map(|(lat, lng)| (*node, lat, lng)))
            .collect();
        assert_eq!(read.nodes, located);
    }

    #[test]
    fn owners_near_the_last_one_are_the_maps() {
        let (cell_e7, side) = (25_000, 24);
        let mut next = 7u32;
        let mut random = |below: i32| {
            next = next.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (next >> 8) as i32 % below
        };
        // Runs of up to nine cells of three containers, some cells left out,
        // around (0, 0).
        let mut cells = Vec::new();
        for row in -side..side {
            let mut column = -side;
            while column < side {
                let last = (column + random(9)).min(side - 1);
                if random(12) != 0 {
                    cells.push([row, column, last, random(3)]);
                }
                column = last + 1;
            }
        }
        let reach = side * cell_e7;
        let mut points = Vec::new();
        for _ in 0..20_000 {
            let (lat, lng) = (random(2 * reach) - reach, random(2 * reach) - reach);
            // A few points close by, as on a way.
            points.extend((0..4).map(|_| (lat + random(9000), lng + random(9000))));
        }
        let mut exceptions: Vec<[i32; 3]> = points
            .iter()
            .step_by(997)
            .map(|(lat, lng)| [*lat, *lng, 2])
            .collect();
        exceptions.sort_unstable();
        let map = ContainerMap {
            map_version: 1,
            bundle_id: String::new(),
            dataset_hash: String::new(),
            container_edges: 1,
            cell_e7,
            containers: vec![
                wayfarer_package::container_map::MapContainer {
                    region_id: String::new(),
                    node_count: 0,
                    edge_count: 0,
                    extent_e7: [0; 4],
                    neighbours: Vec::new(),
                };
                3
            ],
            cells,
            exceptions,
        };
        let index = CellIndex::new(&map, 100.0);
        let exception_cells = exception_cells(&map);
        let mut owners = Owners::new(&map, &index, &exception_cells);
        for (lat, lng) in points {
            let expected = match index.at(lat, lng) {
                [only] => u32::from(*only),
                _ => map.owner(lat, lng).0,
            };
            assert_eq!(u32::from(owners.of(lat, lng)), expected, "{lat} {lng}");
        }
    }

    #[test]
    fn member_ways_are_found_by_id() {
        let spread: Vec<i64> = (0..1000).map(|at| -50 + at * at * 13).collect();
        let lone = vec![i64::MIN, -1, 0, i64::MAX];
        for ids in [
            Vec::new(),
            vec![7],
            vec![i64::MIN, i64::MAX],
            (3..90).collect(),
            spread,
            lone,
        ] {
            let ways = MemberWays::new(ids.clone());
            assert!(ways.directory.starts.len() <= ids.len() / 4 + 3);
            for (at, id) in ids.iter().enumerate() {
                assert_eq!(ways.position(*id), Some(at));
                for other in [id.wrapping_sub(1), id.wrapping_add(1)] {
                    assert_eq!(ways.position(other), ids.binary_search(&other).ok());
                }
            }
        }
    }

    #[test]
    fn through_nodes_and_tagged_nodes_are_found_by_id() {
        let pairs: Vec<(i64, u16)> = (0..500)
            .flat_map(|at| (0..at % 3).map(move |container| (at * 977, container as u16)))
            .collect();
        for some in [&pairs[..], &pairs[..1], &[]] {
            let through = Through::new(some.to_vec());
            for node in (0..500 * 977).step_by(7).chain(some.iter().map(|at| at.0)) {
                let expected: Vec<_> = some.iter().filter(|at| at.0 == node).copied().collect();
                assert_eq!(through.of(node), expected, "node {node}");
            }
        }
        let values: Vec<i64> = (0..100).map(|at| at * at).collect();
        for len in [0, 1, 2, 3, 63, 64, 65, 100] {
            for value in -1..10_001 {
                let expected = values[..len].iter().filter(|at| **at < value).count();
                assert_eq!(gallop(&values[..len], value), expected, "{value} of {len}");
            }
        }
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
