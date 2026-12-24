//! A container map: how a dataset is cut into the containers of a bundle,
//! frozen once computed (`docs/design/format-3.md`, section 6).
//!
//! The map gives every point an owner, so that any compile that holds a
//! container whole finds the same nodes for it, whatever else its input
//! holds: a node at a point named in the map's exceptions belongs to the
//! container named there, and any other node to the container that owns the
//! grid cell it lies in ([`ContainerMap::owner`]). Each row of the grid is
//! covered by runs of cells, one container each, gaps between the cells that
//! hold nodes included, so that a node the map was not cut from still has an
//! owner; a point beyond every run goes to the nearest run. A cut made from
//! a graph keeps its node pairs exactly: the nodes a cell's majority doesn't
//! own are exceptions. The map names nothing by package or OSM ids, only by
//! coordinates (in 1e-7 degrees, as OSM stores them), so the compiler's own
//! nodes have owners too.
//!
//! [`partition`] cuts a compiled package along its own nested dissection
//! ([`Section::CchCellTree`]), and [`partition_graph`] any node graph along a
//! dissection computed for it (the compiler cuts an extract's road skeleton
//! this way, without compiling it): a cell with at most the target number of
//! edges is a container, a bigger one gives way to its children, and the
//! separators and chains of the cells that were split go to the container
//! they first reach. Containers far below the target are merged into the
//! neighbour they share the most node pairs with, and a piece that shares
//! none (a road not joined to the network) into the container holding the
//! most nodes nearest it.
//!
//! [`map_seam`] cuts a container's package by the map: the nodes the map
//! gives the container are its own, every other node is a stub, and a portal
//! edge's stub names the neighbour that owns it, so a container may have
//! several.

use std::cmp::Reverse;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, RwLock};

use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};

use crate::cch_order::{CellTreeEntry, NO_PARENT, NodeGraph};
use crate::format::{
    PackageFile, RegionInfo, RegionNeighbour, RoutingPackageError, Section, cut_rule,
};
use crate::region::{Seam, seam_with_positions};

/// [`ContainerMap::map_version`] written today.
pub const MAP_VERSION: u32 = 2;

const UNSET: u32 = u32::MAX;

/// [`ContainerMap::cell_e7`]: 0.0025°, about 280 m by 180 m at 50° N.
pub const MAP_CELL_E7: i32 = 25_000;

/// A container map (`*.map.json`): the containers of one dataset and who
/// owns each point (see the module docs).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContainerMap {
    /// The layout ([`MAP_VERSION`]).
    pub map_version: u32,
    /// The bundle id every container takes, 32 hex digits.
    pub bundle_id: String,
    /// The hash of the dataset the map was cut from (a package's dataset
    /// hash, or an extract's blake3).
    pub dataset_hash: String,
    /// The target number of edges per container.
    pub container_edges: u64,
    /// The grid's cell size in 1e-7 degrees: a point's row is
    /// `floor(lat_e7 / cell_e7)`, its column `floor(lng_e7 / cell_e7)`.
    pub cell_e7: i32,
    pub containers: Vec<MapContainer>,
    /// Runs of cells `[row, first column, last column, container]`, by row
    /// then column, not overlapping.
    pub cells: Vec<[i32; 4]>,
    /// Points owned by another container than their cell's,
    /// `[lat_e7, lng_e7, container]`, by latitude then longitude, one per
    /// point.
    pub exceptions: Vec<[i32; 3]>,
}

/// One container of a [`ContainerMap`], as the dataset it was cut from has
/// it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MapContainer {
    /// Its region id, 32 hex digits.
    pub region_id: String,
    /// Its graph nodes.
    pub node_count: u64,
    /// Edges leaving its nodes.
    pub edge_count: u64,
    /// Its nodes' bounding box in E7: min lat, min lng, max lat, max lng.
    pub extent_e7: [i32; 4],
    /// The containers it shares node pairs with (indices).
    pub neighbours: Vec<u32>,
}

/// Where [`ContainerMap::owner`] found a point's owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnerSource {
    Exception,
    Cell,
    /// Beyond every run: the nearest one.
    Nearest,
}

/// What [`partition`] and [`partition_graph`] found besides the map.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PartitionReport {
    /// Cells of the dissection that became containers, before merging.
    pub cells: usize,
    /// Containers merged into a neighbour for being small.
    pub merged: usize,
    /// Separator and chain nodes of split cells, given to a container.
    pub filled_nodes: usize,
    /// Nodes moved to another container so that no node the compiler made
    /// (without an OSM node) is an end of a cut pair.
    pub moved_nodes: usize,
    /// Node pairs of the graph between two containers.
    pub cut_pairs: usize,
    /// Cut pairs whose edge has an end without an OSM node (none, after the
    /// moves).
    pub cut_without_osm_node: usize,
    /// Grid cells holding nodes, and the cells with nodes of more than one
    /// container.
    pub occupied_cells: usize,
    pub mixed_cells: usize,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex<const N: usize>(text: &str) -> Option<[u8; N]> {
    if text.len() != 2 * N {
        return None;
    }
    let mut out = [0u8; N];
    for (at, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(text.get(2 * at..2 * at + 2)?, 16).ok()?;
    }
    Some(out)
}

fn id(dataset_hash: &str, container_edges: u64, what: &[u8]) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"wayfarer container map\0");
    hasher.update(dataset_hash.as_bytes());
    hasher.update(&container_edges.to_le_bytes());
    hasher.update(what);
    hex(&hasher.finalize().as_bytes()[..16])
}

fn cell_key(row: i32, column: i32) -> u64 {
    (u64::from(row as u32) << 32) | u64::from(column as u32)
}

impl ContainerMap {
    /// The map's hash: blake3 of its JSON, as [`Self::to_json`] writes it.
    /// Containers cut by the map store it as their boundary hash.
    pub fn hash(&self) -> [u8; 32] {
        let mut hasher = blake3::Hasher::new();
        self.write_json(&mut |bytes| {
            hasher.update(bytes);
        });
        *hasher.finalize().as_bytes()
    }

    /// The map as JSON, one container, run or exception per line.
    pub fn to_json(&self) -> String {
        let mut text = Vec::new();
        self.write_json(&mut |bytes| text.extend_from_slice(bytes));
        String::from_utf8(text).expect("JSON is UTF-8")
    }

    /// Hands the map's JSON to `out` piece by piece (a continent's map is
    /// tens of megabytes).
    fn write_json(&self, out: &mut dyn FnMut(&[u8])) {
        let outline = serde_json::to_string_pretty(&ContainerMap {
            map_version: self.map_version,
            bundle_id: self.bundle_id.clone(),
            dataset_hash: self.dataset_hash.clone(),
            container_edges: self.container_edges,
            cell_e7: self.cell_e7,
            containers: Vec::new(),
            cells: Vec::new(),
            exceptions: Vec::new(),
        })
        .expect("a map serializes");
        // The long lists, the outline's last fields, one entry per line
        // rather than one number per line.
        fn list<T: Serialize>(
            outline: &mut &str,
            name: &str,
            entries: &[T],
            out: &mut dyn FnMut(&[u8]),
        ) {
            let empty = format!("\"{name}\": []");
            let at = outline.find(&empty).expect("an empty list") + empty.len();
            let (before, after) = outline.split_at(at);
            *outline = after;
            if entries.is_empty() {
                out(before.as_bytes());
                return;
            }
            out(&before.as_bytes()[..at - 1]);
            const PIECE: usize = 1 << 16;
            let mut piece = Vec::with_capacity(PIECE + 4096);
            for (index, entry) in entries.iter().enumerate() {
                piece.extend_from_slice(if index == 0 { b"\n    " } else { b",\n    " });
                serde_json::to_writer(&mut piece, entry).expect("an entry serializes");
                if piece.len() >= PIECE {
                    out(&piece);
                    piece.clear();
                }
            }
            piece.extend_from_slice(b"\n  ]");
            out(&piece);
        }
        let mut rest = outline.as_str();
        list(&mut rest, "containers", &self.containers, out);
        list(&mut rest, "cells", &self.cells, out);
        list(&mut rest, "exceptions", &self.exceptions, out);
        out(rest.as_bytes());
        out(b"\n");
    }

    pub fn from_json(text: &str) -> Result<Self, RoutingPackageError> {
        let map: Self = serde_json::from_str(text)
            .map_err(|error| RoutingPackageError::Invalid(format!("container map: {error}")))?;
        if map.map_version != MAP_VERSION {
            return Err(RoutingPackageError::Unsupported(format!(
                "container map version {} (this build reads {MAP_VERSION})",
                map.map_version
            )));
        }
        let invalid = |what: &str| {
            Err(RoutingPackageError::Invalid(format!(
                "container map: {what}"
            )))
        };
        let count = map.containers.len() as i64;
        let names_none = |owner: i32| owner < 0 || i64::from(owner) >= count;
        if map.cell_e7 <= 0 {
            return invalid("a cell size of zero");
        }
        if map
            .cells
            .iter()
            .any(|[_, first, last, owner]| first > last || names_none(*owner))
            || map
                .exceptions
                .iter()
                .any(|[_, _, owner]| names_none(*owner))
        {
            return invalid("a run or an exception names no container of the map");
        }
        if !map
            .cells
            .windows(2)
            .all(|pair| (pair[0][0], pair[0][2]) < (pair[1][0], pair[1][1]))
        {
            return invalid("runs out of order or overlapping");
        }
        if !map
            .exceptions
            .windows(2)
            .all(|pair| (pair[0][0], pair[0][1]) < (pair[1][0], pair[1][1]))
        {
            return invalid("exceptions out of order or repeated");
        }
        Ok(map)
    }

    /// The container that owns the point `(lat_e7, lng_e7)` (see the module
    /// docs), and how it was found.
    pub fn owner(&self, lat_e7: i32, lng_e7: i32) -> (u32, OwnerSource) {
        if let Ok(at) = self
            .exceptions
            .binary_search_by(|[lat, lng, _]| (*lat, *lng).cmp(&(lat_e7, lng_e7)))
        {
            return (self.exceptions[at][2] as u32, OwnerSource::Exception);
        }
        let (row, column) = self.cell_of(lat_e7, lng_e7);
        if let Some(run) = self.run_at(row, column) {
            return (run[3] as u32, OwnerSource::Cell);
        }
        (self.nearest(row, column), OwnerSource::Nearest)
    }

    fn cell_of(&self, lat_e7: i32, lng_e7: i32) -> (i32, i32) {
        (
            lat_e7.div_euclid(self.cell_e7),
            lng_e7.div_euclid(self.cell_e7),
        )
    }

    /// The run a cell lies in.
    fn run_at(&self, row: i32, column: i32) -> Option<[i32; 4]> {
        // The last run starting at or before the cell.
        let at = self
            .cells
            .partition_point(|[r, first, _, _]| (*r, *first) <= (row, column));
        let run = *self.cells.get(at.checked_sub(1)?)?;
        (run[0] == row && column <= run[2]).then_some(run)
    }

    /// The owner of the run nearest to a cell no run covers: by Chebyshev
    /// distance in cells, then the lower row, then the lower column.
    fn nearest(&self, row: i32, column: i32) -> u32 {
        let (Some(top), Some(bottom)) = (self.cells.first(), self.cells.last()) else {
            return 0;
        };
        let reach = (i64::from(row) - i64::from(top[0]))
            .abs()
            .max((i64::from(row) - i64::from(bottom[0])).abs());
        // (distance, row, column of the nearest cell, owner)
        let mut best: Option<(i64, i32, i32, u32)> = None;
        for k in 0..=reach {
            if best.is_some_and(|(distance, ..)| distance <= k) {
                break;
            }
            let rows = [i64::from(row) - k, i64::from(row) + k];
            for candidate in rows.into_iter().take(if k == 0 { 1 } else { 2 }) {
                let Ok(candidate) = i32::try_from(candidate) else {
                    continue;
                };
                let from = self.cells.partition_point(|run| run[0] < candidate);
                let to = self.cells.partition_point(|run| run[0] <= candidate);
                for [_, first, last, owner] in &self.cells[from..to] {
                    let nearest_column = column.clamp(*first, *last);
                    let distance = k.max((i64::from(column) - i64::from(nearest_column)).abs());
                    let entry = (distance, candidate, nearest_column, *owner as u32);
                    if best
                        .is_none_or(|best| (entry.0, entry.1, entry.2) < (best.0, best.1, best.2))
                    {
                        best = Some(entry);
                    }
                }
            }
        }
        best.map_or(0, |(.., owner)| owner)
    }

    /// The cells holding container `container`'s points: its runs and the
    /// cells of its exceptions, as runs `[row, first column, last column]`
    /// by row then column. What a splitter buffers by the halo to cut the
    /// container's input.
    pub fn container_cells(&self, container: u32) -> Vec<[i32; 3]> {
        let mut runs: Vec<[i32; 3]> = self
            .cells
            .iter()
            .filter(|run| run[3] as u32 == container)
            .map(|run| [run[0], run[1], run[2]])
            .collect();
        runs.extend(
            self.exceptions
                .iter()
                .filter(|exception| exception[2] as u32 == container)
                .map(|[lat, lng, _]| {
                    let (row, column) =
                        (lat.div_euclid(self.cell_e7), lng.div_euclid(self.cell_e7));
                    [row, column, column]
                }),
        );
        runs.sort_unstable();
        let mut merged: Vec<[i32; 3]> = Vec::with_capacity(runs.len());
        for run in runs {
            match merged.last_mut() {
                Some(last) if last[0] == run[0] && run[1] <= last[2].saturating_add(1) => {
                    last[2] = last[2].max(run[2]);
                }
                _ => merged.push(run),
            }
        }
        merged
    }
}

/// The nodes of a dataset a map is cut from, for [`build_map`]: per node
/// its position, its container, and the edges leaving it (`None` for a
/// point that is no graph node, such as a shape point of a way). They come
/// in pieces, visited in parallel and more than once.
pub trait MapNodes: Sync {
    fn pieces(&self) -> usize;
    /// One pass over the nodes of piece `piece`, calling `each` with
    /// `(lat_e7, lng_e7, container, edges)`.
    fn visit(&self, piece: usize, each: &mut impl FnMut(i32, i32, u32, Option<u64>));
}

/// Cells a side of an [`OwnerGrid`]'s tiles, and the same as a shift.
const TILE_SIDE: i32 = 1 << TILE_SHIFT;
const TILE_SHIFT: u32 = 4;
/// An [`OwnerGrid`] cell without nodes, and one with nodes of more than one
/// container; any other holds its container plus one.
const EMPTY_CELL: u32 = 0;
const MIXED_CELL: u32 = u32::MAX;

/// The number of an [`OwnerGrid`]'s shards, as a shift.
const SHARD_BITS: u32 = 6;

/// Each occupied cell's container, filled by all threads at once. The cells
/// are held in square tiles, those with nodes only: four bytes a cell, where
/// a hash map of them takes 17 or more (a continent has tens of millions).
struct OwnerGrid {
    cell_e7: i32,
    /// The tiles by [`cell_key`] of their row and column, under a lock per
    /// shard.
    shards: Vec<RwLock<FxHashMap<u64, Arc<OwnerTile>>>>,
}

/// A tile's cells, row by row.
type OwnerTile = [AtomicU32; (TILE_SIDE * TILE_SIDE) as usize];

/// The tiles a pass over nodes came to lately, by [`hash_bits`] of their
/// key: the next node is mostly in one of them, and needs no lock.
struct RecentTiles(Vec<Option<(u64, Arc<OwnerTile>)>>);

const RECENT_TILES_BITS: u32 = 8;

impl RecentTiles {
    fn new() -> Self {
        Self(vec![None; 1 << RECENT_TILES_BITS])
    }
}

/// `bits` bits of a hash of `key`.
fn hash_bits(key: u64, bits: u32) -> usize {
    (key.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> (64 - bits)) as usize
}

impl OwnerGrid {
    fn new(cell_e7: i32) -> Self {
        Self {
            cell_e7,
            shards: (0..1 << SHARD_BITS).map(|_| RwLock::default()).collect(),
        }
    }

    /// The row and column of the cell a point lies in.
    fn cell_of(&self, lat: i32, lng: i32) -> (i32, i32) {
        (lat.div_euclid(self.cell_e7), lng.div_euclid(self.cell_e7))
    }

    /// Records a node of container `own` in a cell.
    fn add(&self, recent: &mut RecentTiles, (row, column): (i32, i32), own: u32) {
        let place = ((row & (TILE_SIDE - 1)) << TILE_SHIFT) | (column & (TILE_SIDE - 1));
        let key = cell_key(row >> TILE_SHIFT, column >> TILE_SHIFT);
        let slot = &mut recent.0[hash_bits(key, RECENT_TILES_BITS)];
        let tile = match slot {
            Some((held, tile)) if *held == key => tile,
            _ => &slot.insert((key, self.tile(key))).1,
        };
        let cell = &tile[place as usize];
        // Its own already, for nearly every node: only read.
        if cell.load(Ordering::Relaxed) == own + 1 {
            return;
        }
        match cell.compare_exchange(EMPTY_CELL, own + 1, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => {}
            Err(held) if held == own + 1 => {}
            Err(_) => cell.store(MIXED_CELL, Ordering::Relaxed),
        }
    }

    fn tile(&self, key: u64) -> Arc<OwnerTile> {
        let shard = &self.shards[hash_bits(key, SHARD_BITS)];
        if let Some(tile) = shard.read().expect("no panic under the lock").get(&key) {
            return Arc::clone(tile);
        }
        let mut tiles = shard.write().expect("no panic under the lock");
        let new = || Arc::new([const { AtomicU32::new(EMPTY_CELL) }; _]);
        Arc::clone(tiles.entry(key).or_insert_with(new))
    }

    /// The tiles by row, then column.
    fn into_tiles(self) -> Vec<(i32, i32, Arc<OwnerTile>)> {
        let mut tiles: Vec<_> = self
            .shards
            .into_iter()
            .flat_map(|shard| shard.into_inner().expect("no panic under the lock"))
            .map(|(key, tile)| ((key >> 32) as u32 as i32, key as u32 as i32, tile))
            .collect();
        tiles.par_sort_unstable_by_key(|(row, column, _)| (*row, *column));
        tiles
    }
}

/// The cells with nodes of more than one container, few of all of them,
/// behind a bit per hash that most other cells fail.
struct MixedCells {
    may_hold: Vec<u64>,
    bits: u32,
    /// Each one's [`cell_key`], and once voted its owner.
    owner: FxHashMap<u64, u32>,
}

impl MixedCells {
    fn new(tiles: &[(i32, i32, Arc<OwnerTile>)]) -> Self {
        let keys: Vec<u64> = tiles
            .par_iter()
            .flat_map_iter(|(row, column, tile)| {
                (0..TILE_SIDE * TILE_SIDE)
                    .filter(|place| tile[*place as usize].load(Ordering::Relaxed) == MIXED_CELL)
                    .map(move |place| {
                        let (r, c) = (place >> TILE_SHIFT, place & (TILE_SIDE - 1));
                        cell_key((row << TILE_SHIFT) | r, (column << TILE_SHIFT) | c)
                    })
            })
            .collect();
        // 32 to 64 bits a cell.
        let bits = (keys.len() * 32 + 64).next_power_of_two().ilog2();
        let mut may_hold = vec![0u64; 1 << (bits - 6)];
        for key in &keys {
            let at = hash_bits(*key, bits);
            may_hold[at / 64] |= 1 << (at % 64);
        }
        Self {
            may_hold,
            bits,
            owner: keys.into_iter().map(|key| (key, UNSET)).collect(),
        }
    }

    fn holds(&self, key: u64) -> bool {
        let at = hash_bits(key, self.bits);
        self.may_hold[at / 64] >> (at % 64) & 1 != 0 && self.owner.contains_key(&key)
    }
}

/// The map of a labelled dataset: containers `0..count` with their
/// `neighbours`, nodes from `nodes`; each cell's owner by majority (ties to
/// the lower container), and every node its cell's owner doesn't own an
/// exception. Fills the report's cell counts.
pub fn build_map(
    nodes: &impl MapNodes,
    count: usize,
    neighbours: Vec<Vec<u32>>,
    dataset_hash: &str,
    container_edges: u64,
    cell_e7: i32,
    report: &mut PartitionReport,
) -> ContainerMap {
    // Each container's nodes, edges and extent, and each cell's container.
    #[derive(Clone, Copy)]
    struct Totals {
        nodes: u64,
        edges: u64,
        extent: [i32; 4],
    }
    let none = Totals {
        nodes: 0,
        edges: 0,
        extent: [i32::MAX, i32::MAX, i32::MIN, i32::MIN],
    };
    let grid = OwnerGrid::new(cell_e7);
    let totals: Vec<Totals> = (0..nodes.pieces())
        .into_par_iter()
        .fold(
            || (vec![none; count], RecentTiles::new()),
            |(mut totals, mut recent), piece| {
                nodes.visit(piece, &mut |lat, lng, own, edges| {
                    let container = &mut totals[own as usize];
                    if let Some(edges) = edges {
                        container.nodes += 1;
                        container.edges += edges;
                    }
                    let box_ = &mut container.extent;
                    *box_ = [
                        box_[0].min(lat),
                        box_[1].min(lng),
                        box_[2].max(lat),
                        box_[3].max(lng),
                    ];
                    grid.add(&mut recent, grid.cell_of(lat, lng), own);
                });
                (totals, recent)
            },
        )
        .map(|(totals, _)| totals)
        .reduce(
            || vec![none; count],
            |mut all, more| {
                for (into, from) in all.iter_mut().zip(more) {
                    into.nodes += from.nodes;
                    into.edges += from.edges;
                    let (a, b) = (into.extent, from.extent);
                    into.extent = [
                        a[0].min(b[0]),
                        a[1].min(b[1]),
                        a[2].max(b[2]),
                        a[3].max(b[3]),
                    ];
                }
                all
            },
        );
    let containers = totals
        .into_iter()
        .zip(neighbours)
        .enumerate()
        .map(|(at, (totals, mut neighbours))| {
            neighbours.sort_unstable();
            neighbours.dedup();
            MapContainer {
                region_id: id(
                    dataset_hash,
                    container_edges,
                    format!("container {at}").as_bytes(),
                ),
                node_count: totals.nodes,
                edge_count: totals.edges,
                extent_e7: if totals.extent[0] > totals.extent[2] {
                    [0; 4]
                } else {
                    totals.extent
                },
                neighbours,
            }
        })
        .collect();
    // The nodes in cells of more than one container, a few in a thousand:
    // they decide those cells' owners, and the exceptions are among them.
    let key_of = |lat: i32, lng: i32| {
        let (row, column) = (lat.div_euclid(cell_e7), lng.div_euclid(cell_e7));
        cell_key(row, column)
    };
    let tiles = grid.into_tiles();
    let mut mixed = MixedCells::new(&tiles);
    report.mixed_cells = mixed.owner.len();
    let mut contested: Vec<[i32; 3]> = (0..nodes.pieces())
        .into_par_iter()
        .fold(Vec::new, |mut found, piece| {
            nodes.visit(piece, &mut |lat, lng, own, _| {
                if mixed.holds(key_of(lat, lng)) {
                    found.push([lat, lng, own as i32]);
                }
            });
            found
        })
        .reduce(Vec::new, |mut all, mut more| {
            all.append(&mut more);
            all
        });
    // Each such cell's owner: the most nodes, then the lower container.
    let mut votes: FxHashMap<(u64, u32), u32> = FxHashMap::default();
    for [lat, lng, own] in &contested {
        *votes.entry((key_of(*lat, *lng), *own as u32)).or_default() += 1;
    }
    let mut most: FxHashMap<u64, (u32, Reverse<u32>)> = FxHashMap::default();
    for ((key, own), votes) in votes {
        let best = most.entry(key).or_insert((0, Reverse(own)));
        *best = (*best).max((votes, Reverse(own)));
    }
    for (key, (_, Reverse(own))) in most {
        mixed.owner.insert(key, own);
    }
    let owner_of = |row: i32, column: i32| mixed.owner[&cell_key(row, column)];
    contested.retain(|[lat, lng, own]| mixed.owner[&key_of(*lat, *lng)] != *own as u32);
    let mut exceptions = contested;
    exceptions.par_sort_unstable();
    exceptions.dedup_by(|next, kept| next[0] == kept[0] && next[1] == kept[1]);
    exceptions.shrink_to_fit();
    // Runs per row: a gap between two cells of one container is theirs; a
    // gap between two containers is split in the middle, the left one
    // taking the odd cell.
    let rows: Vec<(Vec<[i32; 4]>, usize)> = tiles
        .par_chunk_by(|a, b| a.0 == b.0)
        .map(|tiles| {
            let (mut runs, mut occupied): (Vec<[i32; 4]>, _) = (Vec::new(), 0);
            for tile_row in 0..TILE_SIDE {
                let row = (tiles[0].0 << TILE_SHIFT) | tile_row;
                let first = runs.len();
                for (_, tile_column, tile) in tiles {
                    for place in 0..TILE_SIDE {
                        let column = (tile_column << TILE_SHIFT) | place;
                        let cell = &tile[((tile_row << TILE_SHIFT) | place) as usize];
                        let own = match cell.load(Ordering::Relaxed) {
                            EMPTY_CELL => continue,
                            MIXED_CELL => owner_of(row, column),
                            held => held - 1,
                        } as i32;
                        occupied += 1;
                        match runs[first..].last_mut() {
                            Some(last) if last[3] == own => last[2] = column,
                            Some(last) => {
                                let left_end = last[2] + (column - last[2]) / 2;
                                last[2] = left_end;
                                runs.push([row, left_end + 1, column, own]);
                            }
                            None => runs.push([row, column, column, own]),
                        }
                    }
                }
            }
            (runs, occupied)
        })
        .collect();
    report.occupied_cells = rows.iter().map(|(_, occupied)| occupied).sum();
    let cells = rows.into_iter().flat_map(|(runs, _)| runs).collect();
    ContainerMap {
        map_version: MAP_VERSION,
        bundle_id: id(dataset_hash, container_edges, b"bundle"),
        dataset_hash: dataset_hash.to_string(),
        container_edges,
        cell_e7,
        containers,
        cells,
        exceptions,
    }
}

/// A dissected graph to cut into containers ([`partition_graph`]).
#[derive(Clone, Copy)]
pub struct DissectedGraph<'a> {
    pub graph: &'a NodeGraph,
    /// The dissection tree of a cell-major order
    /// ([`crate::cch_order::cell_major_order_until`]), post-order.
    pub tree: &'a [CellTreeEntry],
    /// The order (rank → node); `None` when nodes are numbered by rank.
    pub order: Option<&'a [u32]>,
    /// Edges leaving each node: the size of containers.
    pub edges: &'a (dyn Fn(u32) -> u64 + Sync),
    /// Each node's position in E7.
    pub position: &'a (dyn Fn(u32) -> (i32, i32) + Sync),
    /// Nodes the compiler made (no OSM node): glued to their neighbours so
    /// that none ends a cut pair.
    pub synthetic: &'a dyn Fn(u32) -> bool,
    /// Node pairs kept in one container: the ends of stretches the compiler
    /// splits with nodes of its own (two stretches joining one pair).
    pub glue: &'a [(u32, u32)],
}

/// The nodes of `dissected` labelled with containers of at most about
/// `container_edges` edges (see the module docs), numbered by their
/// smallest node: the labels and the container count.
pub fn partition_graph(
    dissected: &DissectedGraph<'_>,
    container_edges: u64,
    report: &mut PartitionReport,
) -> (Vec<u32>, usize) {
    let DissectedGraph {
        graph,
        tree,
        order,
        edges,
        position,
        synthetic,
        glue,
    } = *dissected;
    let container_edges = container_edges.max(1);
    let node_count = graph.node_count();
    let node_at = |rank: u32| order.map_or(rank, |order| order[rank as usize]);
    let mut label = vec![UNSET; node_count];
    let mut count = 0u32;
    if let Some(root) = tree.len().checked_sub(1) {
        debug_assert_eq!(tree[root].parent, NO_PARENT);
        let mut prefix = Vec::with_capacity(node_count + 1);
        prefix.push(0u64);
        let mut sum = 0u64;
        for rank in 0..node_count as u32 {
            sum += edges(node_at(rank));
            prefix.push(sum);
        }
        let edges_in = |from: u32, to: u32| prefix[to as usize] - prefix[from as usize];
        let mut children = vec![Vec::new(); tree.len()];
        for (index, entry) in tree.iter().enumerate().take(root) {
            children[entry.parent as usize].push(index);
        }
        // Cells top down: small enough or a leaf, a container; otherwise its
        // children, its chains and separator filled in below.
        let mut stack = vec![root];
        while let Some(at) = stack.pop() {
            let entry = tree[at];
            if edges_in(entry.first_rank, entry.end_rank) <= container_edges
                || children[at].is_empty()
            {
                for rank in entry.first_rank..entry.end_rank {
                    label[node_at(rank) as usize] = count;
                }
                count += 1;
                continue;
            }
            // Reversed, so cells come off the stack in rank order.
            stack.extend(children[at].iter().rev());
        }
    }
    report.cells = count as usize;
    // Separators and chains: the container that reaches them first, in
    // breadth-first order from every labelled node.
    let starts: Vec<u32> = (0..node_count as u32)
        .into_par_iter()
        .filter(|node| {
            label[*node as usize] != UNSET
                && graph
                    .neighbours(*node)
                    .iter()
                    .any(|next| label[*next as usize] == UNSET)
        })
        .collect();
    let mut queue = std::collections::VecDeque::from(starts);
    while let Some(node) = queue.pop_front() {
        for next in graph.neighbours(node) {
            if label[*next as usize] == UNSET {
                label[*next as usize] = label[node as usize];
                report.filled_nodes += 1;
                queue.push_back(*next);
            }
        }
    }
    // Pieces no container reaches (components left to the root's chains):
    // a container each, merged below.
    for start in 0..node_count as u32 {
        if label[start as usize] != UNSET {
            continue;
        }
        label[start as usize] = count;
        let mut piece = vec![start];
        while let Some(node) = piece.pop() {
            for next in graph.neighbours(node) {
                if label[*next as usize] == UNSET {
                    label[*next as usize] = count;
                    piece.push(*next);
                }
            }
        }
        count += 1;
    }
    // A node the compiler made (no OSM node) can't name a cut pair that
    // another input finds again, so it never sits on the cut: it and every
    // node it joins go to one container, the one most of them are in.
    let mut group: Vec<u32> = (0..node_count as u32).collect();
    fn find(group: &mut [u32], mut node: u32) -> u32 {
        while group[node as usize] != node {
            group[node as usize] = group[group[node as usize] as usize];
            node = group[node as usize];
        }
        node
    }
    let mut glued = false;
    let mut join = |group: &mut [u32], node: u32, next: u32| {
        let (a, b) = (find(group, node), find(group, next));
        if a != b {
            group[a.max(b) as usize] = a.min(b);
            glued = true;
        }
    };
    for node in 0..node_count as u32 {
        if !synthetic(node) {
            continue;
        }
        for next in graph.neighbours(node) {
            join(&mut group, node, *next);
        }
    }
    for (a, b) in glue {
        join(&mut group, *a, *b);
    }
    if glued {
        let mut members = Vec::new();
        for node in 0..node_count as u32 {
            let root = find(&mut group, node);
            if root != node {
                members.push((root, node));
                members.push((root, root));
            }
        }
        members.sort_unstable();
        members.dedup();
        for chunk in members.chunk_by(|a, b| a.0 == b.0) {
            let mut counts: FxHashMap<u32, u32> = FxHashMap::default();
            for (_, node) in chunk {
                *counts.entry(label[*node as usize]).or_default() += 1;
            }
            if counts.len() < 2 {
                continue;
            }
            let winner = counts
                .iter()
                .max_by_key(|(label, count)| (**count, std::cmp::Reverse(**label)))
                .map(|(label, _)| *label)
                .expect("a vote");
            for (_, node) in chunk {
                if label[*node as usize] != winner {
                    label[*node as usize] = winner;
                    report.moved_nodes += 1;
                }
            }
        }
    }
    drop(group);
    // Sizes, extents and shared pairs per container.
    let count = count as usize;
    let Totals {
        mut size,
        mut extent,
        mut shared,
    } = Totals::of(dissected, &label, count);
    // Merge containers below a quarter of the target, smallest first, into
    // the neighbour they share the most pairs with (an isolated one into the
    // container holding the most nodes nearest it, or with no container big
    // from the start, the nearest by extent).
    let mut merged_into: Vec<u32> = (0..count as u32).collect();
    let size_at_start = size.clone();
    let mut alive = count;
    let is_small = |size: u64| size * 4 < container_edges;
    let mut big: Vec<usize> = (0..count).filter(|at| !is_small(size[*at])).collect();
    // Where the containers big from the start hold their nodes, built when
    // the first piece with no pairs to another container is merged.
    let mut near: Option<NearestCells> = None;
    let mut heap: std::collections::BinaryHeap<std::cmp::Reverse<(u64, usize)>> = (0..count)
        .filter(|at| is_small(size[*at]))
        .map(|at| std::cmp::Reverse((size[at], at)))
        .collect();
    while let Some(std::cmp::Reverse((popped, small))) = heap.pop() {
        if merged_into[small] != small as u32 || popped != size[small] {
            continue;
        }
        if alive == 1 {
            break;
        }
        let target = shared[small]
            .iter()
            .max_by_key(|(other, pairs)| (**pairs, std::cmp::Reverse(**other)))
            .map(|(other, _)| *other as usize)
            .unwrap_or_else(|| {
                let [a, b, c, d] = extent[small].unwrap_or_default();
                let (lat, lng) = ((a as i64 + c as i64) / 2, (b as i64 + d as i64) / 2);
                // The container holding the most nodes in the cell nearest
                // the piece, of those big from the start: a container's
                // extent can span a sea (a ferry's), and pieces far from
                // its nodes would join it.
                let near = near.get_or_insert_with(|| {
                    NearestCells::new(node_count, &|node| {
                        let own = label[node as usize] as usize;
                        (!is_small(size_at_start[own])).then(|| (position(node), own as u32))
                    })
                });
                if let Some(target) = near.nearest((lat as i32, lng as i32)) {
                    return target as usize;
                }
                let gap = |box_: [i32; 4]| {
                    let dy = (box_[0] as i64 - lat).max(lat - box_[2] as i64).max(0);
                    let dx = (box_[1] as i64 - lng).max(lng - box_[3] as i64).max(0);
                    dy.max(dx)
                };
                // The big containers when there are any: thousands of
                // small pieces merge this way.
                let nearest = |candidates: &mut dyn Iterator<Item = usize>| {
                    candidates
                        .filter(|at| *at != small && merged_into[*at] == *at as u32)
                        .min_by_key(|at| (gap(extent[*at].unwrap_or_default()), *at))
                };
                nearest(&mut big.iter().copied())
                    .or_else(|| nearest(&mut (0..count)))
                    .expect("another container")
            });
        merged_into[small] = target as u32;
        alive -= 1;
        report.merged += 1;
        size[target] += size[small];
        extent[target] = match (extent[target], extent[small]) {
            (Some([a, b, c, d]), Some([e, f, g, h])) => {
                Some([a.min(e), b.min(f), c.max(g), d.max(h)])
            }
            (box_, None) | (None, box_) => box_,
        };
        let moved = std::mem::take(&mut shared[small]);
        for (other, pairs) in moved {
            let other = other as usize;
            shared[other].remove(&(small as u32));
            if other == target {
                continue;
            }
            *shared[target].entry(other as u32).or_default() += pairs;
            *shared[other].entry(target as u32).or_default() += pairs;
        }
        shared[target].remove(&(small as u32));
        if is_small(size[target]) {
            heap.push(std::cmp::Reverse((size[target], target)));
        } else if is_small(size[target] - size[small]) {
            big.push(target);
        }
    }
    // Final labels, numbered by each container's smallest node.
    let resolve = |mut at: u32| {
        while merged_into[at as usize] != at {
            at = merged_into[at as usize];
        }
        at
    };
    let mut number = vec![UNSET; count];
    let mut next = 0u32;
    for own in &mut label {
        let at = resolve(*own);
        if number[at as usize] == UNSET {
            number[at as usize] = next;
            next += 1;
        }
        *own = number[at as usize];
    }
    (label, next as usize)
}

/// What each container of a label holds.
struct Totals {
    /// Its nodes' edges.
    size: Vec<u64>,
    extent: Vec<Option<[i32; 4]>>,
    /// The containers it shares node pairs with, and how many pairs.
    shared: Vec<FxHashMap<u32, u64>>,
}

impl Totals {
    fn of(dissected: &DissectedGraph<'_>, label: &[u32], count: usize) -> Self {
        const PIECE: usize = 1 << 16;
        // One piece's containers, few, by label: the runs of nodes of one.
        type Runs = Vec<(u32, u64, [i32; 4])>;
        type PairCounts = FxHashMap<(u32, u32), u64>;
        let found: Vec<(Runs, PairCounts)> = label
            .par_chunks(PIECE)
            .enumerate()
            .map(|(piece, labels)| {
                let mut slot_of: FxHashMap<u32, usize> = FxHashMap::default();
                let mut runs: Runs = Vec::new();
                let mut shared = PairCounts::default();
                let mut slot = usize::MAX;
                for (node, own) in ((piece * PIECE) as u32..).zip(labels) {
                    let (lat, lng) = (dissected.position)(node);
                    if runs.get(slot).is_none_or(|run| run.0 != *own) {
                        slot = *slot_of.entry(*own).or_insert_with(|| {
                            runs.push((*own, 0, [lat, lng, lat, lng]));
                            runs.len() - 1
                        });
                    }
                    let (_, size, box_) = &mut runs[slot];
                    *size += (dissected.edges)(node);
                    *box_ = [
                        box_[0].min(lat),
                        box_[1].min(lng),
                        box_[2].max(lat),
                        box_[3].max(lng),
                    ];
                    for next in dissected.graph.neighbours(node) {
                        let other = label[*next as usize];
                        if other != *own {
                            *shared.entry((*own, other)).or_default() += 1;
                        }
                    }
                }
                (runs, shared)
            })
            .collect();
        let mut totals = Self {
            size: vec![0; count],
            extent: vec![None; count],
            shared: vec![FxHashMap::default(); count],
        };
        for (runs, shared) in found {
            for (own, size, box_) in runs {
                totals.size[own as usize] += size;
                let extent = &mut totals.extent[own as usize];
                *extent = Some(extent.map_or(box_, |[a, b, c, d]| {
                    [
                        a.min(box_[0]),
                        b.min(box_[1]),
                        c.max(box_[2]),
                        d.max(box_[3]),
                    ]
                }));
            }
            for ((own, other), pairs) in shared {
                *totals.shared[own as usize].entry(other).or_default() += pairs;
            }
        }
        totals
    }
}

/// [`NearestCells`]' cell side, in 1e-7 degrees: 0.02°.
const NEAREST_CELL_E7: i32 = 200_000;

/// The container holding the most nodes in each occupied cell of a grid
/// ([`NEAREST_CELL_E7`]), for the merge of pieces no container shares a
/// pair with.
struct NearestCells {
    /// The occupied cells' columns and containers (ties to the smallest),
    /// by row then column.
    cells: Vec<(i32, u32)>,
    /// The first occupied row, and where each row from it on starts in
    /// `cells`, and the end.
    first_row: i32,
    row_starts: Vec<usize>,
}

impl NearestCells {
    /// The cells of the nodes `of` gives a position and container
    /// (`None`: left out).
    fn new(node_count: usize, of: &dyn Fn(u32) -> Option<((i32, i32), u32)>) -> Self {
        let mut counts: FxHashMap<(i32, i32, u32), u32> = FxHashMap::default();
        for node in 0..node_count as u32 {
            if let Some(((lat, lng), own)) = of(node) {
                let (row, column) = (
                    lat.div_euclid(NEAREST_CELL_E7),
                    lng.div_euclid(NEAREST_CELL_E7),
                );
                *counts.entry((row, column, own)).or_default() += 1;
            }
        }
        let mut best: FxHashMap<(i32, i32), (u32, u32)> = FxHashMap::default();
        for ((row, column, own), nodes) in counts {
            let slot = best.entry((row, column)).or_insert((own, nodes));
            if (nodes, std::cmp::Reverse(own)) > (slot.1, std::cmp::Reverse(slot.0)) {
                *slot = (own, nodes);
            }
        }
        let mut cells: Vec<(i32, i32, u32)> = best
            .into_iter()
            .map(|((row, column), (own, _))| (row, column, own))
            .collect();
        cells.sort_unstable();
        let first_row = cells.first().map_or(0, |cell| cell.0);
        let mut row_starts = Vec::new();
        for (at, (row, _, _)) in cells.iter().enumerate() {
            while row_starts.len() as i64 <= i64::from(*row) - i64::from(first_row) {
                row_starts.push(at);
            }
        }
        row_starts.push(cells.len());
        Self {
            cells: cells
                .into_iter()
                .map(|(_, column, own)| (column, own))
                .collect(),
            first_row,
            row_starts,
        }
    }

    /// The container of the occupied cell whose centre is nearest `point`
    /// (1e-7 degrees; longitude scaled by the point's latitude), ties to the
    /// smallest container; `None` when no cell is occupied.
    fn nearest(&self, (lat, lng): (i32, i32)) -> Option<u32> {
        if self.cells.is_empty() {
            return None;
        }
        let scale = crate::math::cos((f64::from(lat) * 1e-7).to_radians()).max(0.01);
        let side = f64::from(NEAREST_CELL_E7);
        let (row, column) = (
            lat.div_euclid(NEAREST_CELL_E7),
            lng.div_euclid(NEAREST_CELL_E7),
        );
        let distance = |(r, c): (i32, i32)| {
            let dy = (f64::from(r) + 0.5) * side - f64::from(lat);
            let dx = ((f64::from(c) + 0.5) * side - f64::from(lng)) * scale;
            dy * dy + dx * dx
        };
        // Rows from the point's outwards, until no farther row can hold a
        // nearer centre than the best found; in a row, the occupied cells on
        // either side of the point's column are the nearest.
        let rows = self.row_starts.len() as i32 - 1;
        let at = row - self.first_row;
        let mut best: Option<(f64, u32)> = None;
        for step in 0..=at.abs().max((rows - 1 - at).abs()) {
            let nearest_possible = (f64::from(step) - 1.0).max(0.0) * side;
            if best.is_some_and(|(found, _)| nearest_possible * nearest_possible > found) {
                break;
            }
            for at in [at - step, at + step] {
                if !(0..rows).contains(&at) {
                    continue;
                }
                let cells =
                    &self.cells[self.row_starts[at as usize]..self.row_starts[at as usize + 1]];
                let right = cells.partition_point(|(other, _)| *other < column);
                for side in [right.checked_sub(1), Some(right)] {
                    let Some((column, own)) = side.and_then(|at| cells.get(at)) else {
                        continue;
                    };
                    let candidate = (distance((at + self.first_row, *column)), *own);
                    if best.is_none_or(|found| candidate < found) {
                        best = Some(candidate);
                    }
                }
            }
        }
        best.map(|(_, own)| own)
    }
}

/// The containers each container shares a node pair of `graph` with, and
/// the number of such pairs.
pub fn label_neighbours(graph: &NodeGraph, label: &[u32], count: usize) -> (Vec<Vec<u32>>, usize) {
    let mut neighbours = vec![FxHashSet::default(); count];
    let mut pairs = 0;
    for node in 0..graph.node_count() as u32 {
        let own = label[node as usize];
        for next in graph.neighbours(node) {
            let other = label[*next as usize];
            if other != own {
                neighbours[own as usize].insert(other);
                if node < *next {
                    pairs += 1;
                }
            }
        }
    }
    let neighbours = neighbours
        .into_iter()
        .map(|set| set.into_iter().collect())
        .collect();
    (neighbours, pairs)
}

/// `file` (format 3 with a dissection tree, nodes numbered by rank) cut into
/// containers of at most about `container_edges` edges (see the module
/// docs).
pub fn partition(
    file: &PackageFile,
    container_edges: u64,
) -> Result<(ContainerMap, PartitionReport), RoutingPackageError> {
    if !file.has_section(Section::CchCellTree) {
        return Err(RoutingPackageError::Unsupported(
            "partitioning needs a package with a dissection tree".into(),
        ));
    }
    if file.has_section(Section::NodeOwner) {
        return Err(RoutingPackageError::Unsupported(
            "the package is already a region with stubs".into(),
        ));
    }
    let view = file.view();
    let first_out = view.first_out;
    let graph = NodeGraph::new(first_out, view.edge_target);
    let tree = file.cell_tree();
    let edges = |node: u32| u64::from(first_out[node as usize + 1] - first_out[node as usize]);
    let position = |node: u32| view.node_e7(node);
    let synthetic = |node: u32| view.osm_node_id(node).is_none();
    let mut report = PartitionReport::default();
    let (label, count) = partition_graph(
        &DissectedGraph {
            graph: &graph,
            tree: &tree,
            order: None,
            edges: &edges,
            position: &position,
            synthetic: &synthetic,
            glue: &[],
        },
        container_edges,
        &mut report,
    );
    let (neighbours, cut_pairs) = label_neighbours(&graph, &label, count);
    report.cut_pairs = cut_pairs;
    let mut seen = FxHashSet::default();
    for edge in 0..view.edge_count {
        let (source, target) = (view.edge_source(edge), view.edge_target[edge]);
        if label[source as usize] == label[target as usize]
            || !seen.insert((source.min(target), source.max(target)))
        {
            continue;
        }
        if view.osm_node_id(source).is_none() || view.osm_node_id(target).is_none() {
            report.cut_without_osm_node += 1;
        }
    }
    struct Nodes<'a, 'g> {
        view: &'a crate::format::Sections<'g>,
        label: &'a [u32],
    }
    const PIECE: usize = 1 << 16;
    impl MapNodes for Nodes<'_, '_> {
        fn pieces(&self) -> usize {
            self.view.node_count.div_ceil(PIECE)
        }

        fn visit(&self, piece: usize, each: &mut impl FnMut(i32, i32, u32, Option<u64>)) {
            let first_out = self.view.first_out;
            let end = ((piece + 1) * PIECE).min(self.view.node_count);
            for node in (piece * PIECE) as u32..end as u32 {
                let (lat, lng) = self.view.node_e7(node);
                let edges = first_out[node as usize + 1] - first_out[node as usize];
                each(lat, lng, self.label[node as usize], Some(u64::from(edges)));
            }
        }
    }
    let map = build_map(
        &Nodes {
            view: &view,
            label: &label,
        },
        count,
        neighbours,
        file.dataset_hash(),
        container_edges.max(1),
        MAP_CELL_E7,
        &mut report,
    );
    Ok((map, report))
}

/// What [`map_seam`] found besides the sections.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MapCutReport {
    pub owned_count: usize,
    pub stub_count: usize,
    /// Nodes the map's exceptions name, and nodes beyond every run.
    pub exception_nodes: usize,
    pub nearest_nodes: usize,
    pub neighbour_count: usize,
}

/// The region sections of `file` (a compile of an input that holds
/// container `container` of `map` whole) as that container: see the module
/// docs. `halo_m` is recorded only. Fails when the package holds none of
/// the container's nodes, or no neighbour.
pub fn map_seam(
    file: &PackageFile,
    map: &ContainerMap,
    container: usize,
    halo_m: u32,
) -> Result<(Seam, MapCutReport), RoutingPackageError> {
    let unsupported = |message: String| RoutingPackageError::Unsupported(message);
    let base = *file
        .region_info()
        .ok_or_else(|| unsupported("a container cut needs a format-3 package".into()))?;
    if file.has_section(Section::NodeOwner) {
        return Err(unsupported(
            "the package is already a region with stubs".into(),
        ));
    }
    let entry = map.containers.get(container).ok_or_else(|| {
        unsupported(format!(
            "the map has {} containers, not {}",
            map.containers.len(),
            container + 1
        ))
    })?;
    let invalid_id = || RoutingPackageError::Invalid("container map: a malformed id".into());
    let region_id = unhex::<16>(&entry.region_id).ok_or_else(invalid_id)?;
    let bundle_id = unhex::<16>(&map.bundle_id).ok_or_else(invalid_id)?;
    let view = file.view();
    let mut report = MapCutReport::default();
    let position: Vec<(i32, i32)> = (0..view.node_count as u32)
        .map(|node| view.node_e7(node))
        .collect();
    let mut owners = OwnerLookup::new(map, &position);
    let label: Vec<u32> = position
        .iter()
        .map(|(lat, lng)| {
            let (owner, source) = owners.owner(*lat, *lng);
            match source {
                OwnerSource::Exception => report.exception_nodes += 1,
                OwnerSource::Nearest => report.nearest_nodes += 1,
                OwnerSource::Cell => {}
            }
            owner
        })
        .collect();
    drop(owners);
    let label = synthetic_owners(&view, label);
    let container = container as u32;
    // Neighbours: the owners of the stubs portal edges reach, in map order.
    let mut neighbour_labels = Vec::new();
    for edge in 0..view.edge_count {
        let ends = [
            label[view.edge_source(edge) as usize],
            label[view.edge_target[edge] as usize],
        ];
        if (ends[0] == container) != (ends[1] == container) {
            neighbour_labels.push(if ends[0] == container {
                ends[1]
            } else {
                ends[0]
            });
        }
    }
    neighbour_labels.sort_unstable();
    neighbour_labels.dedup();
    let neighbour_index: FxHashMap<u32, u16> = neighbour_labels
        .iter()
        .enumerate()
        .map(|(index, label)| (*label, index as u16))
        .collect();
    let owner: Vec<Option<u16>> = label
        .iter()
        .map(|label| {
            if *label == container {
                report.owned_count += 1;
                None
            } else {
                report.stub_count += 1;
                // Stubs no portal edge reaches join no neighbour; any index
                // will do.
                Some(neighbour_index.get(label).copied().unwrap_or(0))
            }
        })
        .collect();
    if report.owned_count == 0 {
        return Err(unsupported(format!(
            "the input holds no node of container {container}"
        )));
    }
    let neighbours = neighbour_labels
        .iter()
        .map(|label| {
            unhex::<16>(&map.containers[*label as usize].region_id)
                .map(|region_id| RegionNeighbour {
                    region_id,
                    ..RegionNeighbour::default()
                })
                .ok_or_else(invalid_id)
        })
        .collect::<Result<Vec<_>, _>>()?;
    if neighbours.is_empty() {
        return Err(unsupported(
            "the container has no neighbour in this input: a map of one container cuts nothing"
                .into(),
        ));
    }
    report.neighbour_count = neighbours.len();
    let region = RegionInfo {
        region_id,
        bundle_id,
        boundary_hash: map.hash(),
        halo_m,
        cut_rule: cut_rule::CONTAINER_MAP,
        cut_param: container,
        ..base
    };
    Ok((
        seam_with_positions(&view, region, &owner, neighbours, &|node| {
            position[node as usize]
        }),
        report,
    ))
}

/// [`ContainerMap::owner`] for the nodes of one package, a small part of the
/// map's extent, asked for in an order that keeps neighbours together.
struct OwnerLookup<'m> {
    map: &'m ContainerMap,
    /// The map's exceptions within the nodes' extent, by point.
    exceptions: FxHashMap<(i32, i32), u32>,
    /// The run the last point lay in.
    run: [i32; 4],
}

impl<'m> OwnerLookup<'m> {
    fn new(map: &'m ContainerMap, points: &[(i32, i32)]) -> Self {
        let bounds = |axis: fn(&(i32, i32)) -> i32| {
            let values = points.iter().map(axis);
            (values.clone().min().unwrap_or(0), values.max().unwrap_or(0))
        };
        let ((south, north), (west, east)) = (bounds(|point| point.0), bounds(|point| point.1));
        let from = map.exceptions.partition_point(|point| point[0] < south);
        let to = map.exceptions.partition_point(|point| point[0] <= north);
        Self {
            map,
            exceptions: map.exceptions[from..to]
                .iter()
                .filter(|[_, lng, _]| (west..=east).contains(lng))
                .map(|[lat, lng, owner]| ((*lat, *lng), *owner as u32))
                .collect(),
            // No cell lies in it.
            run: [0, 1, 0, 0],
        }
    }

    fn owner(&mut self, lat_e7: i32, lng_e7: i32) -> (u32, OwnerSource) {
        if let Some(owner) = self.exceptions.get(&(lat_e7, lng_e7)) {
            return (*owner, OwnerSource::Exception);
        }
        let (row, column) = self.map.cell_of(lat_e7, lng_e7);
        let within = |run: &[i32; 4]| run[0] == row && (run[1]..=run[2]).contains(&column);
        if !within(&self.run) {
            match self.map.run_at(row, column) {
                Some(run) => self.run = run,
                None => return (self.map.nearest(row, column), OwnerSource::Nearest),
            }
        }
        (self.run[3] as u32, OwnerSource::Cell)
    }
}

/// `label` with each node the compiler made (no OSM node) given to the
/// owner of the OSM node next to it with the smallest id: the map can't name
/// it, and every compile that holds it and its edges finds the same OSM
/// nodes next to it. Next to it means along each of its edges, past any
/// such node that only continues the way (two neighbours): a crossing with
/// a way that one compile holds and another doesn't, or that the compile
/// dropped, can leave one, and a stretch between two OSM nodes must have
/// one owner however many of them it holds. A node with no OSM node next to
/// it keeps the owner of its position. A chain of crossings (such nodes
/// with more neighbours) is not followed: two compiles may hold different
/// stretches of one (a proposed motorway crossing thirty roads without
/// junctions) and would name different owners for it.
fn synthetic_owners(view: &crate::format::Sections<'_>, label: Vec<u32>) -> Vec<u32> {
    // A node's neighbours in ascending order, each once, into `out`: found
    // for the few nodes without an OSM node, not for the whole package.
    let neighbours = |node: u32, out: &mut Vec<u32>| {
        out.clear();
        let edges = view.first_out[node as usize]..view.first_out[node as usize + 1];
        out.extend(edges.map(|edge| view.edge_target[edge as usize]));
        out.extend(view.in_edges(node as usize).map(|(_, source)| source));
        out.retain(|next| *next != node);
        out.sort_unstable();
        out.dedup();
    };
    // The OSM node and its owner that the walk from `node` towards `next`
    // reaches past nodes the compiler made with two neighbours.
    let reach = |node: u32, next: u32, space: &mut Vec<u32>| {
        let (mut from, mut at) = (node, next);
        loop {
            if let Some(osm) = view.osm_node_id(at) {
                return Some((osm, label[at as usize]));
            }
            if at == node {
                return None;
            }
            neighbours(at, space);
            let [a, b] = space[..] else {
                return None;
            };
            (from, at) = (at, if a == from { b } else { a });
        }
    };
    let (mut around, mut space) = (Vec::new(), Vec::new());
    (0..view.node_count as u32)
        .map(|node| {
            if view.osm_node_id(node).is_some() {
                return label[node as usize];
            }
            neighbours(node, &mut around);
            around
                .iter()
                .filter_map(|next| reach(node, *next, &mut space))
                .min()
                .map_or(label[node as usize], |(_, owner)| owner)
        })
        .collect()
}

/// `file` cut as container `container` of `map`: the bytes of the package
/// with the container's region sections ([`map_seam`],
/// [`crate::region::with_seam`]).
pub fn map_package(
    file: &PackageFile,
    map: &ContainerMap,
    container: usize,
    halo_m: u32,
) -> Result<(Vec<u8>, Seam, MapCutReport), RoutingPackageError> {
    let (seam, report) = map_seam(file, map, container, halo_m)?;
    let bytes = crate::region::with_seam(file.storage.bytes(), &seam)?;
    Ok((bytes, seam, report))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(cells: Vec<[i32; 4]>, exceptions: Vec<[i32; 3]>) -> ContainerMap {
        ContainerMap {
            map_version: MAP_VERSION,
            bundle_id: String::new(),
            dataset_hash: String::new(),
            container_edges: 1,
            cell_e7: 10,
            containers: Vec::new(),
            cells,
            exceptions,
        }
    }

    #[test]
    fn a_point_is_owned_by_its_exception_its_run_or_the_nearest_run() {
        let map = map(
            vec![[0, 0, 4, 0], [0, 5, 9, 1], [3, 2, 2, 2]],
            vec![[5, 5, 1]],
        );
        assert_eq!(map.owner(5, 5), (1, OwnerSource::Exception));
        assert_eq!(map.owner(5, 6), (0, OwnerSource::Cell));
        assert_eq!(map.owner(9, 95), (1, OwnerSource::Cell));
        assert_eq!(map.owner(31, 25), (2, OwnerSource::Cell));
        // Row 1, column 5: row 0's cells 4 (run 0) and 5 (run 1) are both
        // one cell away; the lower column wins.
        assert_eq!(map.owner(15, 50), (0, OwnerSource::Nearest));
        // Row 2, column 2: row 3's run is one row away, row 0's two.
        assert_eq!(map.owner(25, 25), (2, OwnerSource::Nearest));
        // Left of every run in row 0.
        assert_eq!(map.owner(0, -30), (0, OwnerSource::Nearest));
        // A package's lookup, whatever the order of its nodes and wherever
        // they lie, finds the same owners.
        let points: Vec<(i32, i32)> = (-10..45)
            .flat_map(|lat| (-35..110).map(move |lng| (lat, lng)))
            .collect();
        for points in [&points[..], &points[..800], &[(5, 5)], &[(9, 95), (5, 5)]] {
            let mut lookup = OwnerLookup::new(&map, points);
            for (lat, lng) in points.iter().chain(points.iter().rev()) {
                assert_eq!(lookup.owner(*lat, *lng), map.owner(*lat, *lng));
            }
        }
        assert_eq!(map.container_cells(1), vec![[0, 0, 0], [0, 5, 9]]);
    }

    #[test]
    fn an_isolated_piece_joins_the_container_nearest_its_nodes() {
        // West: ten nodes on the equator and a ferry from the last to
        // 0.5° N 20° E, so that West's extent spans 20°. East: ten nodes at
        // 1° N 10° E. A road joined to neither at 0.45° N 10° E lies in
        // West's extent but 0.55° from East's nodes.
        let e7 = |degrees: f64| (degrees * 1e7).round() as i32;
        let mut positions: Vec<(i32, i32)> = (0..10).map(|at| (0, at * 10_000)).collect();
        positions.push((e7(0.5), e7(20.0)));
        positions.extend((0..10).map(|at| (e7(1.0), e7(10.0) + at * 10_000)));
        positions.extend([(e7(0.45), e7(10.0)), (e7(0.45), e7(10.001))]);
        let mut pairs: Vec<(u32, u32)> = (0..10).map(|at| (at, at + 1)).collect();
        pairs.extend((11..20).map(|at| (at, at + 1)));
        pairs.push((21, 22));
        let graph = NodeGraph::from_pairs(positions.len(), pairs);
        let entry = |parent, first_rank, end_rank| CellTreeEntry {
            parent,
            first_rank,
            chains_end: first_rank,
            separator_start: end_rank,
            end_rank,
        };
        // Post-order: the two cells, then the root, whose chains hold the
        // piece.
        let tree = [entry(2, 0, 11), entry(2, 11, 21), entry(NO_PARENT, 0, 23)];
        let edges = |node: u32| graph.neighbours(node).len() as u64;
        let position = |node: u32| positions[node as usize];
        let mut report = PartitionReport::default();
        let (label, count) = partition_graph(
            &DissectedGraph {
                graph: &graph,
                tree: &tree,
                order: None,
                edges: &edges,
                position: &position,
                synthetic: &|_| false,
                glue: &[],
            },
            20,
            &mut report,
        );
        assert_eq!((count, report.merged), (2, 1));
        assert_ne!(label[0], label[11]);
        assert_eq!(label[21], label[11]);
        assert_eq!(label[22], label[11]);
    }

    #[test]
    fn the_nearest_cell_is_the_nearest_of_all_of_them() {
        let mut state = 7u64;
        let mut next = |below: i64| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            ((state >> 33) as i64 % below) as i32
        };
        let side = NEAREST_CELL_E7;
        // Sparse cells about (0, 0), one node each.
        let nodes: Vec<((i32, i32), u32)> = (0..60)
            .map(|node| {
                let (row, column) = (next(40) - 20, next(90) - 45);
                ((row * side + side / 2, column * side + side / 2), node / 3)
            })
            .collect();
        let cells = NearestCells::new(nodes.len(), &|node| Some(nodes[node as usize]));
        for _ in 0..2000 {
            // Some of them on the cells' edges, or far outside.
            let point = match next(3) {
                0 => ((next(60) - 30) * side, (next(120) - 60) * side),
                1 => (next(80_000_000) - 40_000_000, next(90_000_000) - 45_000_000),
                _ => (next(8_000_000) - 4_000_000, next(18_000_000) - 9_000_000),
            };
            let scale = crate::math::cos((f64::from(point.0) * 1e-7).to_radians()).max(0.01);
            let distance = |(lat, lng): (i32, i32)| {
                let dy = f64::from(lat) - f64::from(point.0);
                let dx = (f64::from(lng) - f64::from(point.1)) * scale;
                dy * dy + dx * dx
            };
            let expected = nodes
                .iter()
                .map(|(centre, _)| {
                    let owners = nodes.iter().filter(|(other, _)| other == centre);
                    let own = owners.map(|(_, own)| *own).min().unwrap();
                    (distance(*centre), own)
                })
                .min_by(|a, b| a.partial_cmp(b).unwrap());
            assert_eq!(
                cells.nearest(point),
                expected.map(|(_, own)| own),
                "{point:?}"
            );
        }
        assert_eq!(NearestCells::new(1, &|_| None).nearest((0, 0)), None);
    }

    struct Points(Vec<(i32, i32, u32, u64)>);

    impl MapNodes for Points {
        fn pieces(&self) -> usize {
            self.0.len().div_ceil(3)
        }

        fn visit(&self, piece: usize, each: &mut impl FnMut(i32, i32, u32, Option<u64>)) {
            for (lat, lng, own, edges) in self.0.chunks(3).nth(piece).unwrap() {
                each(*lat, *lng, *own, (*edges > 0).then_some(*edges));
            }
        }
    }

    #[test]
    fn a_built_map_gives_every_node_its_label() {
        let points = Points(vec![
            (1, 1, 0, 2),
            (2, 2, 0, 2),
            (3, 3, 1, 2),
            (1, 45, 1, 2),
            (1, 46, 1, 0),
            (1, 99, 0, 2),
            (21, 5, 1, 1),
        ]);
        let mut report = PartitionReport::default();
        let map = build_map(
            &points,
            2,
            vec![vec![1], vec![0]],
            "hash",
            10,
            10,
            &mut report,
        );
        for (lat, lng, own, _) in &points.0 {
            assert_eq!(map.owner(*lat, *lng).0, *own, "{lat} {lng}");
        }
        assert_eq!(map.exceptions, vec![[3, 3, 1]]);
        // Row 0: column 0 (0), column 4 (1), column 9 (0): gaps split.
        assert_eq!(
            map.cells,
            vec![[0, 0, 2, 0], [0, 3, 6, 1], [0, 7, 9, 0], [2, 0, 0, 1]]
        );
        assert_eq!(map.containers[0].node_count, 3);
        assert_eq!(map.containers[1].edge_count, 5);
        assert_eq!((report.occupied_cells, report.mixed_cells), (4, 1));
        let text = map.to_json();
        assert_eq!(map.hash(), *blake3::hash(text.as_bytes()).as_bytes());
        assert_eq!(ContainerMap::from_json(&text).unwrap(), map);
    }

    #[test]
    fn a_built_map_splits_crowded_cells_by_majority_on_every_side_of_zero() {
        // Points around (0, 0) in a few containers, several a cell.
        let mut state = 1u64;
        let mut next = |below: u64| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            ((state >> 33) % below) as i32
        };
        let points: Vec<(i32, i32, u32, u64)> = (0..6000)
            .map(|_| {
                let (lat, lng) = (next(400) - 200, next(900) - 450);
                let own = (next(8) / 7 + (lng + 450) / 150) as u32;
                (lat, lng, own, u64::from(own))
            })
            .collect();
        let mut counts: std::collections::BTreeMap<(i32, i32), FxHashMap<u32, u32>> =
            Default::default();
        for (lat, lng, own, _) in &points {
            let cell = (lat.div_euclid(10), lng.div_euclid(10));
            *counts.entry(cell).or_default().entry(*own).or_default() += 1;
        }
        let owners: Vec<((i32, i32), u32)> = counts
            .iter()
            .map(|(cell, votes)| {
                let (own, _) = votes
                    .iter()
                    .max_by_key(|(own, votes)| (**votes, Reverse(**own)))
                    .unwrap();
                (*cell, *own)
            })
            .collect();
        let mut report = PartitionReport::default();
        let map = build_map(
            &Points(points.clone()),
            7,
            vec![Vec::new(); 7],
            "hash",
            10,
            10,
            &mut report,
        );
        assert_eq!(report.occupied_cells, counts.len());
        let mixed = counts.values().filter(|votes| votes.len() > 1).count();
        assert_eq!(report.mixed_cells, mixed);
        assert!(mixed > 100);
        for ((row, column), own) in &owners {
            assert_eq!(map.run_at(*row, *column).unwrap()[3] as u32, *own);
        }
        let mut exceptions: Vec<[i32; 3]> = points
            .iter()
            .filter(|(lat, lng, own, _)| {
                let cell = (lat.div_euclid(10), lng.div_euclid(10));
                let at = owners.binary_search_by_key(&cell, |(cell, _)| *cell);
                owners[at.unwrap()].1 != *own
            })
            .map(|(lat, lng, own, _)| [*lat, *lng, *own as i32])
            .collect();
        exceptions.sort_unstable();
        exceptions.dedup_by(|next, kept| next[..2] == kept[..2]);
        assert_eq!(map.exceptions, exceptions);
        for (own, container) in map.containers.iter().enumerate() {
            let own: Vec<_> = points
                .iter()
                .filter(|point| point.2 == own as u32)
                .collect();
            assert_eq!(
                container.node_count as usize,
                own.iter().filter(|p| p.3 > 0).count()
            );
            assert_eq!(
                container.edge_count,
                own.iter().map(|point| point.3).sum::<u64>()
            );
            assert_eq!(
                container.extent_e7[0],
                own.iter().map(|p| p.0).min().unwrap()
            );
            assert_eq!(
                container.extent_e7[3],
                own.iter().map(|p| p.1).max().unwrap()
            );
        }
    }
}
