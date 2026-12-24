//! Builds the request sections (see `wayfarer_package::request`)
//! from the road graph.

use rayon::prelude::*;
use rustc_hash::FxHashMap;
use wayfarer_package::request::*;
use wayfarer_package::{AttributeGroups, GeoPoint, codec};
use wayfarer_road_graph::{RoadNetwork, SharedEdgeInfos};

use wayfarer_package::format::{
    GRID_BLOCK_CELLS, GRID_BLOCK_STARTS, PackageWriter, REQUEST_GRID_SPACING_TICKS,
    RoutingPackageError, Section, format_2_profile_bit as profile_bit, grid_block_key,
    lattice_cell,
};

/// Inputs from the package build, in compact order.
pub(crate) struct RequestBuildInput<'a> {
    /// The road graph's nodes and edges in compact order, with the columns
    /// read here: node ids, components and roundabout exits; edge ids,
    /// mobility masks and opposing edge ids.
    pub network: &'a RoadNetwork,
    pub shared_infos: &'a SharedEdgeInfos,
    /// Each component's node count over the whole road graph.
    pub component_sizes: &'a FxHashMap<u32, usize>,
    pub first_out: &'a [u32],
    pub edge_source: &'a [u32],
    pub edge_target: &'a [u32],
    /// Compact edge per edge id less `edge_id_base` (`u32::MAX` for none).
    pub edge_id_base: u64,
    pub edge_id_lookup: &'a [u32],
    /// The compact edge correlation pairs each edge with (`u32::MAX` for
    /// none): see [`wayfarer_road_graph::opposing_edge_indices`].
    pub correlation_opposing: &'a [u32],
    /// The compact edge the adjacency rule ([`derived_opposing`]) pairs each
    /// edge with (`u32::MAX` for none).
    pub derived_opposing: &'a [u32],
    pub edge_shared_info: &'a [u32],
    /// Edge access words (`wayfarer_package::format::edge_access_word`).
    pub edge_profile_access: &'a [u16],
    /// The build bits of the profiles the package has a slot for.
    pub profile_bits: u8,
    /// Road graph shared-info index per compact shared info (in id order).
    pub shared_raw: &'a [u32],
    /// Format 3: node and shared-info ids are implied (node `i` has id `i`,
    /// shared info `i` id `i + 1`); the build checks that they are and
    /// stores none.
    pub implied_ids: bool,
    /// The package's time zone (a POSIX TZ rule), interned after every
    /// other string so it numbers none of theirs.
    pub time_zone: Option<&'a str>,
    /// The optional attribute groups the classes store. With none, the
    /// records are [`wayfarer_package::request::LegAttrs`] revision 1 (as
    /// format 2's are), the bytes of a build without the groups.
    pub attribute_groups: AttributeGroups,
}

/// An attribute class of the graph that no shared info of the package has.
pub(crate) const NO_PACKAGE_CLASS: u32 = u32::MAX;

/// Built request sections, ready for the writer.
#[derive(Default)]
pub(crate) struct RequestSections {
    default_component: u32,
    /// Format 3: offsets are written as u64.
    format_3: bool,
    meta: Vec<u64>,
    /// Format 2's dense grid.
    grid: Vec<f64>,
    cell_start: Vec<u32>,
    /// Format 3's lattice grid.
    grid_blocks: Vec<u64>,
    block_cell_start: Vec<u32>,
    entries: Vec<u32>,
    class_start: Vec<u64>,
    string_start: Vec<u64>,
    node_id_delta: Vec<u32>,
    node_id_wide: Vec<i64>,
    component_exceptions: Vec<u32>,
    component_sizes: Vec<u32>,
    shared_id_gaps: Vec<u64>,
    shared_attr_class: Vec<u32>,
    /// Per attribute class of the graph, the package's ([`NO_PACKAGE_CLASS`]
    /// for one it doesn't use); not written.
    package_class_of: Vec<u32>,
    class_bytes: Vec<u8>,
    string_bytes: Vec<u8>,
    opposing_edge: Vec<u32>,
    opposing_value: Vec<u32>,
    leg_opposing_edge: Vec<u32>,
    leg_opposing_value: Vec<u32>,
    roundabout_exits: Vec<u32>,
    reach_saturated: Vec<u8>,
    mode_mask_exceptions: Vec<u32>,
    tier_exceptions: Vec<u32>,
    conditional_shared: Vec<u32>,
    conditional_start: Vec<u32>,
    conditional_pool: Vec<u32>,
    time_zone: Option<u32>,
}

impl RequestSections {
    /// The string id of the package's time zone, if it has one.
    pub(crate) fn time_zone(&self) -> Option<u32> {
        self.time_zone
    }

    pub(crate) fn byte_len(&self) -> usize {
        let offset_bytes = if self.format_3 { 8 } else { 4 };
        (self.meta.len()
            + self.grid.len()
            + self.grid_blocks.len()
            + self.node_id_wide.len()
            + self.shared_id_gaps.len())
            * 8
            + (self.class_start.len() + self.string_start.len()) * offset_bytes
            + self.reach_saturated.len()
            + (self.cell_start.len()
                + self.block_cell_start.len()
                + self.entries.len()
                + self.node_id_delta.len()
                + self.component_exceptions.len()
                + self.component_sizes.len()
                + self.shared_attr_class.len()
                + self.opposing_edge.len()
                + self.opposing_value.len()
                + self.leg_opposing_edge.len()
                + self.leg_opposing_value.len()
                + self.roundabout_exits.len()
                + self.mode_mask_exceptions.len()
                + self.tier_exceptions.len()
                + self.conditional_shared.len()
                + self.conditional_start.len()
                + self.conditional_pool.len())
                * 4
            + self.class_bytes.len()
            + self.string_bytes.len()
    }

    /// The component most nodes belong to (`NONE_U32`: none).
    pub(crate) fn default_component(&self) -> u32 {
        self.default_component
    }

    /// The package's attribute class of each class of the graph
    /// ([`NO_PACKAGE_CLASS`] for one no shared info of the package has).
    pub(crate) fn package_class_of(&self) -> &[u32] {
        &self.package_class_of
    }

    pub(crate) fn class_count(&self) -> usize {
        self.class_start.len().saturating_sub(1)
    }

    pub(crate) fn opposing_exception_count(&self) -> usize {
        self.opposing_edge.len()
    }

    pub(crate) fn mode_mask_exception_count(&self) -> usize {
        self.mode_mask_exceptions.len() / 2
    }

    pub(crate) fn tier_exception_count(&self) -> usize {
        self.tier_exceptions.len() / 2
    }

    pub(crate) fn put(self, writer: &mut PackageWriter) -> Result<(), RoutingPackageError> {
        writer.put(Section::RequestMeta, self.meta);
        writer.put(Section::RequestGrid, self.grid);
        writer.put(Section::GridCellStart, self.cell_start);
        writer.put(Section::GridBlocks, self.grid_blocks);
        writer.put(Section::GridBlockCellStart, self.block_cell_start);
        writer.put(Section::GridEntries, self.entries);
        writer.put(Section::NodeIdDelta, self.node_id_delta);
        writer.put(Section::NodeIdWide, self.node_id_wide);
        writer.put(Section::ComponentExceptions, self.component_exceptions);
        writer.put(Section::ComponentSizes, self.component_sizes);
        writer.put_profile_masks(
            Section::NodeReachSaturated,
            Section::NodeReachSaturated16,
            self.reach_saturated,
        );
        writer.put(Section::SharedInfoIdGaps, self.shared_id_gaps);
        writer.put(Section::SharedAttrClass, self.shared_attr_class);
        writer.put_byte_offsets(
            Section::AttrClassStart,
            Section::AttrClassStart64,
            self.class_start,
        )?;
        writer.put(Section::AttrClassBytes, self.class_bytes);
        writer.put_byte_offsets(
            Section::StringStart,
            Section::StringStart64,
            self.string_start,
        )?;
        writer.put(Section::StringBytes, self.string_bytes);
        writer.put(Section::OpposingExceptionEdge, self.opposing_edge);
        writer.put(Section::OpposingExceptionValue, self.opposing_value);
        writer.put(Section::LegOpposingExceptionEdge, self.leg_opposing_edge);
        writer.put(Section::LegOpposingExceptionValue, self.leg_opposing_value);
        writer.put(Section::NodeRoundaboutExits, self.roundabout_exits);
        writer.put(Section::ModeMaskExceptions, self.mode_mask_exceptions);
        writer.put(Section::TierExceptions, self.tier_exceptions);
        writer.put(Section::ConditionalShared, self.conditional_shared);
        writer.put(Section::ConditionalStart, self.conditional_start);
        writer.put(Section::ConditionalPool, self.conditional_pool);
        Ok(())
    }
}

/// The request grid of a build: format 2's dense grid (geometry and cell
/// starts) or format 3's lattice blocks and block-relative starts, with
/// the entries.
struct BuiltGrid {
    dense: Option<(Grid, Vec<u32>)>,
    blocks: Vec<u64>,
    block_cell_start: Vec<u32>,
    entries: Vec<u32>,
}

/// The cells of the box `a`–`b` on a grid, as (row range, col range).
type CellsOf<'a> = dyn Fn((f64, f64), (f64, f64)) -> (std::ops::RangeInclusive<i64>, std::ops::RangeInclusive<i64>)
    + Sync
    + 'a;

/// How far past a detail cell's edges [`segment_boxes`] reaches, in
/// degrees: well above the rounding of the cell's bounds (about 1e-13°), so
/// a box that meets the cell meets its part of the segment's box.
const DETAIL_CELL_SLACK_DEG: f64 = 1e-9;

/// Calls `visit` with the boxes, as (low, high), whose grid cells must list a
/// shape segment `a`–`b` for the correlation lookup to find it: its bounding
/// box cut to each detail cell (`DETAIL_TILE_DEG`) it crosses, in either
/// direction.
///
/// The lookup (`RequestView::correlation_edges`) keeps a segment whose box
/// meets the query envelope and which crosses one of the envelope's detail
/// cells. The envelope, the segment's box and that cell then pairwise meet,
/// so, being boxes, all three meet: some point of the envelope lies in the
/// segment's box within a crossed cell, and its grid cell lists the segment.
/// The whole box (as before) also holds that, but a sea ferry's spans
/// millions of cells it never comes near.
fn segment_boxes(a: (f64, f64), b: (f64, f64), mut visit: impl FnMut((f64, f64), (f64, f64))) {
    let low = (a.0.min(b.0), a.1.min(b.1));
    let high = (a.0.max(b.0), a.1.max(b.1));
    // (x, y) is (longitude, latitude), as `detail_tile_xy` gives them.
    let (x0, y0) = detail_tile_xy(low.0, low.1);
    let (x1, y1) = detail_tile_xy(high.0, high.1);
    if (x0, y0) == (x1, y1) {
        visit(low, high);
        return;
    }
    let (start, end) = (GeoPoint::new(a.0, a.1), GeoPoint::new(b.0, b.1));
    let crosses = |x: i32, y: i32| {
        segment_intersects_detail_tile(start, end, x, y)
            || segment_intersects_detail_tile(end, start, x, y)
    };
    // The rows each column may hold, from the segment's latitudes at the
    // column's edges, one row of margin each way; `crosses` decides.
    let (dlat, dlng) = (b.0 - a.0, b.1 - a.1);
    for x in x0..=x1 {
        let (rows_from, rows_to) = if x0 == x1 || dlng == 0.0 {
            (y0, y1)
        } else {
            let west = f64::from(x) * DETAIL_TILE_DEG - 180.0;
            let lat_at = |lng: f64| a.0 + dlat * ((lng - a.1) / dlng).clamp(0.0, 1.0);
            let (p, q) = (lat_at(west), lat_at(west + DETAIL_TILE_DEG));
            (
                (detail_tile_xy(p.min(q), 0.0).1 - 1).max(y0),
                (detail_tile_xy(p.max(q), 0.0).1 + 1).min(y1),
            )
        };
        for y in rows_from..=rows_to {
            if !crosses(x, y) {
                continue;
            }
            let south = f64::from(y) * DETAIL_TILE_DEG - 90.0;
            let west = f64::from(x) * DETAIL_TILE_DEG - 180.0;
            let cut_low = (
                (south - DETAIL_CELL_SLACK_DEG).max(low.0),
                (west - DETAIL_CELL_SLACK_DEG).max(low.1),
            );
            let cut_high = (
                (south + DETAIL_TILE_DEG + DETAIL_CELL_SLACK_DEG).min(high.0),
                (west + DETAIL_TILE_DEG + DETAIL_CELL_SLACK_DEG).min(high.1),
            );
            if cut_low.0 <= cut_high.0 && cut_low.1 <= cut_high.1 {
                visit(cut_low, cut_high);
            }
        }
    }
}

/// (cell, edge) for every cell each entry edge's shape segments must list
/// ([`segment_boxes`]), sorted, with cells numbered by `cell_key` from
/// `cells_of`'s (row, col).
fn grid_pairs<'s, K: Ord + Send + Copy>(
    entry_edges: &[(u32, u32)],
    shared_info: &(dyn Fn(usize) -> wayfarer_road_graph::SharedInfoRef<'s> + Sync),
    cells_of: &CellsOf<'_>,
    cell_key: &(dyn Fn(i64, i64) -> K + Sync),
) -> Vec<(K, u32)> {
    let mut pairs = entry_edges
        .par_iter()
        .flat_map_iter(|(edge, shared)| {
            let mut cells = Vec::new();
            let points = shared_info(*shared as usize).geometry;
            for index in 1..points.len() {
                segment_boxes(points.get(index - 1), points.get(index), |low, high| {
                    let (rows, cols) = cells_of(low, high);
                    for row in rows {
                        for col in cols.clone() {
                            cells.push(cell_key(row, col));
                        }
                    }
                });
            }
            cells.sort_unstable();
            cells.dedup();
            cells.into_iter().map(move |cell| (cell, *edge))
        })
        .collect::<Vec<_>>();
    pairs.par_sort_unstable();
    pairs
}

/// The lattice cells (row, column) that must list a shape of `points`: those
/// of its segments' [`segment_boxes`], each once, into `cells`.
fn lattice_cells(
    points: impl Iterator<Item = (f64, f64)>,
    spacing: u32,
    cells: &mut Vec<(i32, i32)>,
) {
    cells.clear();
    let cell_of = |(lat, lng)| (lattice_cell(lat, spacing), lattice_cell(lng, spacing));
    let mut list = |(i0, j0): (i32, i32), (i1, j1): (i32, i32)| {
        for i in i0..=i1 {
            for j in j0..=j1 {
                if cells.last() != Some(&(i, j)) {
                    cells.push((i, j));
                }
            }
        }
    };
    let mut previous = None;
    for point in points {
        let (tile, cell) = (detail_tile_xy(point.0, point.1), cell_of(point));
        if let Some((from, from_tile, from_cell)) = previous.replace((point, tile, cell)) {
            let (a, b): ((i32, i32), (i32, i32)) = (from_cell, cell);
            if from_tile == tile {
                // Within one detail cell: the whole box, whose corners' cells
                // are the ends' (`lattice_cell` never decreases).
                list((a.0.min(b.0), a.1.min(b.1)), (a.0.max(b.0), a.1.max(b.1)));
            } else {
                segment_boxes(from, point, |low, high| list(cell_of(low), cell_of(high)));
            }
        }
    }
    if cells.len() > 1 {
        cells.sort_unstable();
        cells.dedup();
    }
}

/// Format 2's grid: 0.003° cells over the shapes' extent.
fn dense_grid<'s>(
    entry_edges: &[(u32, u32)],
    shared_info: &(dyn Fn(usize) -> wayfarer_road_graph::SharedInfoRef<'s> + Sync),
    shared_count: usize,
) -> BuiltGrid {
    let (mut min_lat, mut min_lng, mut max_lat, mut max_lng) = (
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    );
    for shared in 0..shared_count {
        for (lat, lng) in shared_info(shared).geometry.iter() {
            min_lat = min_lat.min(lat);
            max_lat = max_lat.max(lat);
            min_lng = min_lng.min(lng);
            max_lng = max_lng.max(lng);
        }
    }
    if min_lat > max_lat {
        (min_lat, min_lng, max_lat, max_lng) = (0.0, 0.0, 0.0, 0.0);
    }
    let grid = Grid {
        min_lat,
        min_lng,
        cell: GRID_CELL_DEG,
        rows: (((max_lat - min_lat) / GRID_CELL_DEG).floor() as usize + 1).max(1),
        cols: (((max_lng - min_lng) / GRID_CELL_DEG).floor() as usize + 1).max(1),
    };
    let pairs = grid_pairs(
        entry_edges,
        shared_info,
        &|low, high| {
            let (rows, cols) = grid.cells(low.0, low.1, high.0, high.1);
            (
                *rows.start() as i64..=*rows.end() as i64,
                *cols.start() as i64..=*cols.end() as i64,
            )
        },
        &|row, col| (row as usize * grid.cols + col as usize) as u32,
    );
    let cell_count = grid.rows * grid.cols;
    let mut cell_start = vec![0u32; cell_count + 1];
    for (cell, _) in &pairs {
        cell_start[*cell as usize + 1] += 1;
    }
    for cell in 0..cell_count {
        cell_start[cell + 1] += cell_start[cell];
    }
    BuiltGrid {
        dense: Some((grid, cell_start)),
        blocks: Vec::new(),
        block_cell_start: Vec::new(),
        entries: pairs.into_iter().map(|(_, edge)| edge).collect(),
    }
}

/// Format 3's grid: 12″ cells of the global lattice in blocks of
/// `GRID_BLOCK_CELLS`², only the blocks some shape meets.
fn lattice_grid<'s>(
    entry_edges: &[(u32, u32)],
    shared_info: &(dyn Fn(usize) -> wayfarer_road_graph::SharedInfoRef<'s> + Sync),
) -> BuiltGrid {
    let spacing = REQUEST_GRID_SPACING_TICKS;
    // Each cell with an edge it lists, in the entry edges' order.
    let lists = entry_edges
        .par_chunks(GRID_TASK_EDGES)
        .map(|entry_edges| {
            let (mut listed, mut cells) = (Vec::with_capacity(2 * entry_edges.len()), Vec::new());
            for (edge, shared) in entry_edges {
                let shape = shared_info(*shared as usize).geometry;
                lattice_cells(shape.iter(), spacing, &mut cells);
                listed.extend(cells.iter().map(|cell| (*cell, *edge)));
            }
            listed
        })
        .collect::<Vec<_>>();
    count_into_blocks(&lists)
}

/// Entry edges whose cells a task of [`lattice_grid`] lists.
const GRID_TASK_EDGES: usize = 1 << 12;

/// The grid of `lists`' (lattice cell, edge) pairs, ascending by edge: blocks
/// by key, and a cell's edges in order. The cells are counted and the edges
/// put in place: there are few blocks, so this reads the pairs twice where
/// sorting them compared each some twenty times.
fn count_into_blocks(lists: &[Vec<((i32, i32), u32)>]) -> BuiltGrid {
    let side = GRID_BLOCK_CELLS as i32;
    let block_of = |(i, j): (i32, i32)| (i.div_euclid(side), j.div_euclid(side));
    let cell_of = |(i, j): (i32, i32)| (i.rem_euclid(side) * side + j.rem_euclid(side)) as usize;
    let pairs = || lists.iter().flatten();
    let mut keys = Vec::new();
    let mut last = None;
    for (cell, _) in pairs() {
        let block = block_of(*cell);
        if last.replace(block) != Some(block) {
            keys.push(grid_block_key(block.0, block.1));
        }
    }
    keys.sort_unstable();
    keys.dedup();
    let place_of_block = || {
        let mut last = ((0, 0), None);
        let keys = &keys;
        move |cell: (i32, i32)| {
            let block = block_of(cell);
            match last {
                (known, Some(place)) if known == block => place,
                _ => {
                    let place = keys
                        .binary_search(&grid_block_key(block.0, block.1))
                        .expect("every cell's block has a key");
                    last = (block, Some(place));
                    place
                }
            }
        }
    };

    // Each cell's start in its block, and each block's among the entries.
    let mut block_cell_start = vec![0u32; keys.len() * GRID_BLOCK_STARTS];
    let mut place = place_of_block();
    for (cell, _) in pairs() {
        block_cell_start[place(*cell) * GRID_BLOCK_STARTS + cell_of(*cell) + 1] += 1;
    }
    let mut blocks = Vec::with_capacity(2 * keys.len());
    let mut base = 0u64;
    for (key, starts) in keys
        .iter()
        .zip(block_cell_start.as_chunks_mut::<GRID_BLOCK_STARTS>().0)
    {
        for cell in 0..GRID_BLOCK_STARTS - 1 {
            starts[cell + 1] += starts[cell];
        }
        blocks.extend([*key, base]);
        base += u64::from(starts[GRID_BLOCK_STARTS - 1]);
    }
    let mut next = block_cell_start.clone();
    let mut entries = vec![0u32; base as usize];
    let mut place = place_of_block();
    for (cell, edge) in pairs() {
        let block = place(*cell);
        let slot = &mut next[block * GRID_BLOCK_STARTS + cell_of(*cell)];
        entries[blocks[2 * block + 1] as usize + *slot as usize] = *edge;
        *slot += 1;
    }
    BuiltGrid {
        dense: None,
        blocks,
        block_cell_start,
        entries,
    }
}

/// Fits ids into u32 deltas from their minimum.
fn deltas<T: Copy + Into<i128>>(ids: &[T]) -> Option<(i128, Vec<u32>)> {
    let base = ids.iter().map(|id| (*id).into()).min().unwrap_or(0);
    let deltas = ids
        .iter()
        .map(|id| {
            u32::try_from((*id).into() - base)
                .ok()
                .filter(|v| *v != NONE_U32)
        })
        .collect::<Option<Vec<_>>>()?;
    Some((base, deltas))
}

pub(crate) fn build_request_sections(
    input: &RequestBuildInput<'_>,
) -> Result<RequestSections, RoutingPackageError> {
    let network = input.network;
    let edge_count = network.edge_count();
    let shared_count = input.shared_raw.len();
    let node_count = network.node_count();
    let shared_info = |shared: usize| input.shared_infos.at(input.shared_raw[shared] as usize);

    // Node ids (u32 deltas when they fit) and roundabout exits.
    let node_ids = (0..node_count)
        .map(|at| network.node_id(at))
        .collect::<Vec<_>>();
    let (node_base, node_id_delta, node_id_wide) = if input.implied_ids {
        if node_ids.iter().enumerate().any(|(at, id)| *id != at as i64) {
            return Err(RoutingPackageError::Unsupported(
                "format 3 needs node ids in package order (node i has id i); renumber the graph first (`renumber_in_package_order`), as a compile does".into(),
            ));
        }
        (0, Vec::new(), Vec::new())
    } else {
        match deltas(&node_ids) {
            Some((base, deltas)) => {
                drop(node_ids);
                (base as i64, deltas, Vec::new())
            }
            None => (0, Vec::new(), node_ids),
        }
    };
    let roundabout_exits = (0..node_count)
        .filter(|at| network.node_roundabout_exit_count(*at) != 0)
        .flat_map(|at| [at as u32, u32::from(network.node_roundabout_exit_count(at))])
        .collect::<Vec<_>>();

    // Components: the road graph's component ids, and each component's node
    // count over the whole graph.
    let components = (0..node_count)
        .map(|at| network.node_component_id(at).unwrap_or(NONE_U32))
        .collect::<Vec<_>>();
    let mut id_counts = FxHashMap::<u32, usize>::default();
    for run in components.chunk_by(|a, b| a == b) {
        *id_counts.entry(run[0]).or_default() += run.len();
    }
    let component_sizes = id_counts
        .keys()
        .map(|component| {
            let size = (*component != NONE_U32)
                .then(|| input.component_sizes.get(component).copied())
                .flatten()
                .and_then(|size| u32::try_from(size).ok())
                .unwrap_or(NONE_U32);
            (*component, size)
        })
        .collect::<Vec<_>>();
    // Most nodes share one component (the main network): store its id once
    // and the other nodes as exceptions.
    let default_component = id_counts
        .into_iter()
        .max_by_key(|(component, count)| (*count, *component))
        .map_or(NONE_U32, |(component, _)| component);
    let component_exceptions = components
        .iter()
        .enumerate()
        .filter(|(_, component)| **component != default_component)
        .flat_map(|(node, component)| [node as u32, *component])
        .collect::<Vec<_>>();
    drop(components);
    let mut component_sizes = component_sizes;
    component_sizes.sort_unstable();
    let component_sizes = component_sizes
        .into_iter()
        .flat_map(|(component, size)| [component, size])
        .collect::<Vec<_>>();

    // Shared-info ids: shared infos are numbered in id order, so shared info
    // `i` has id base + i + the ids skipped up to it (the gaps list).
    let shared_ids = (0..shared_count)
        .map(|shared| shared_info(shared).shared_edge_info_id)
        .collect::<Vec<_>>();
    if shared_ids.windows(2).any(|pair| pair[0] >= pair[1]) {
        return Err(RoutingPackageError::Invalid(
            "shared infos are not in increasing id order".into(),
        ));
    }
    let shared_base = shared_ids.first().copied().unwrap_or(0);
    if input.implied_ids && shared_count > 0 && shared_base != 1 {
        return Err(RoutingPackageError::Unsupported(
            "format 3 needs shared-info ids from 1 (shared info i has id i + 1); renumber the graph first (`renumber_in_package_order`), as a compile does".into(),
        ));
    }
    let mut shared_id_gaps = Vec::new();
    let mut skipped = 0u64;
    for shared in 1..shared_count {
        let step = shared_ids[shared] - shared_ids[shared - 1];
        if step > 1 {
            skipped += step - 1;
            shared_id_gaps.extend([shared as u64, skipped]);
        }
    }
    drop(shared_ids);

    // Attribute classes per shared info, in compact shared-info order, and
    // the conditional tags (sharing the string table). A package class is a
    // function of the graph's attribute class alone, so each graph class is
    // encoded once, at its first use: `table.class` of a key it has seen adds
    // nothing, so classes and strings keep their first-use numbering.
    let mut table = StringsAndClasses {
        leg_revision: input.attribute_groups.leg_groups().is_empty().then_some(1),
        ..StringsAndClasses::default()
    };
    let mut shared_attr_class = Vec::with_capacity(shared_count);
    let mut package_class_of = vec![NO_PACKAGE_CLASS; input.shared_infos.class_count()];
    let mut conditional_shared = Vec::new();
    let mut conditional_start = vec![0u32];
    let mut conditional_pool = Vec::new();
    for shared in 0..shared_count {
        let info = shared_info(shared);
        let mut class = package_class_of[info.class as usize];
        if class == NO_PACKAGE_CLASS {
            // `attrs` has no id, way id or geometry. Routing reads no road
            // hierarchy (since 2026-10-08), so none is stored.
            let mut stripped = info.attrs.clone();
            stripped.hierarchy_tier = None;
            // Classes that differ only in groups the package leaves out
            // are one class.
            stripped.keep_attribute_groups(input.attribute_groups);
            let leg = codec::to_vec(&stripped).map_err(|error| {
                RoutingPackageError::Unsupported(format!("shared info encoding: {error}"))
            })?;
            let key = ClassKey {
                attrs: SharedAttrs::from_info(info.attrs),
                leg,
            };
            class = table.class(key, stripped)?;
            package_class_of[info.class as usize] = class;
        }
        shared_attr_class.push(class);
        let info = info.attrs;
        if !info.conditional_restrictions.is_empty() {
            conditional_shared.push(shared as u32);
            for tag in &info.conditional_restrictions {
                let id = table.string(tag);
                conditional_pool.push(id);
            }
            conditional_start.push(conditional_pool.len() as u32);
        }
    }

    // Representative edge per shared info (its lowest compact edge).
    let mut representative = vec![NONE_U32; shared_count];
    for edge in 0..edge_count {
        let shared = input.edge_shared_info[edge] as usize;
        if representative[shared] == NONE_U32 {
            representative[shared] = edge as u32;
        }
    }
    // Grid entries: each shared info's representative, plus any edge the
    // representative's endpoints do not reach (it is then its own entry).
    let mut entry_edges = Vec::<(u32, u32)>::new(); // (edge, shared)
    for edge in 0..edge_count {
        let shared = input.edge_shared_info[edge];
        let rep = representative[shared as usize] as usize;
        let (a, b) = (input.edge_source[rep], input.edge_target[rep]);
        let source = input.edge_source[edge];
        if edge == rep || (source != a && source != b) {
            entry_edges.push((edge as u32, shared));
        }
    }
    drop(representative);

    // Format 2: a dense grid over the shapes' extent. Format 3: the covered
    // blocks of the global lattice (`docs/design/format-3.md`, section 9.3).
    let grid = if input.implied_ids {
        lattice_grid(&entry_edges, &shared_info)
    } else {
        dense_grid(&entry_edges, &shared_info, shared_count)
    };
    drop(entry_edges);
    let BuiltGrid {
        dense,
        blocks: grid_blocks,
        block_cell_start,
        entries,
    } = grid;
    let (grid, cell_start) = match dense {
        Some((grid, cell_start)) => (
            vec![
                grid.min_lat,
                grid.min_lng,
                grid.cell,
                grid.rows as f64,
                grid.cols as f64,
            ],
            cell_start,
        ),
        None => (Vec::new(), Vec::new()),
    };

    // Opposing edges. Correlation pairs edges as the road graph does, by
    // (shared info, segment, direction) (the last edge of a key wins); legs
    // report the edge's own `opposing_edge_id`. Both are stored as
    // exceptions to the adjacency rule.
    let derived = input.derived_opposing;
    // (edges, values) where `actual` differs from the rule; an opposing edge
    // the graph does not hold reads as none.
    let exceptions = |actual: &(dyn Fn(usize) -> u32 + Sync)| -> (Vec<u32>, Vec<u32>) {
        (0..edge_count as u32)
            .into_par_iter()
            .filter_map(|edge| {
                let actual = actual(edge as usize);
                (derived[edge as usize] != actual).then_some((edge, actual))
            })
            .collect::<Vec<_>>()
            .into_iter()
            .unzip()
    };
    let (opposing_edge, opposing_value) = exceptions(&|edge| input.correlation_opposing[edge]);
    let (leg_opposing_edge, leg_opposing_value) = exceptions(&|edge| {
        network
            .edge_opposing_edge_id(edge)
            .and_then(|id| id.checked_sub(input.edge_id_base))
            .and_then(|slot| input.edge_id_lookup.get(slot as usize))
            .copied()
            .unwrap_or(NONE_U32)
    });

    // Leg record exceptions: masks the profile bits do not rebuild. Tier
    // exceptions stay empty: no hierarchy tier is stored.
    let mut mode_mask_exceptions = Vec::new();
    let tier_exceptions = Vec::new();
    // The bicycle and truck modes only where the package has their slots.
    let mut written_modes = wayfarer_package::MobilityMode::BASE;
    for profile in [
        wayfarer_package::MobilityProfile::Bicycle,
        wayfarer_package::MobilityProfile::Truck,
    ] {
        if input.profile_bits & profile_bit(profile) != 0 {
            written_modes |= profile.mobility_mode_mask();
        }
    }
    // A few masks make up a graph.
    let mut exact_masks = FxHashMap::<u32, bool>::default();
    for edge in 0..edge_count {
        let mobility_mode_mask = network.edge_mobility_mode_mask(edge) & written_modes;
        let exact = *exact_masks
            .entry(mobility_mode_mask)
            .or_insert_with(|| exact_mode_mask(mobility_mode_mask));
        if !exact {
            mode_mask_exceptions.extend([edge as u32, mobility_mode_mask]);
        }
    }

    // Last, once the other temporaries are gone: its searches hold a few
    // words per node.
    let reach_saturated = reach_saturated(input, SATURATION_CAP);

    // Format 3 only: format 2 has no package parameters to name it.
    let time_zone = input
        .time_zone
        .filter(|_| input.implied_ids)
        .map(|rule| table.string(rule));
    let string_start = if table.string_start.is_empty() {
        vec![0u64]
    } else {
        table.string_start
    };
    let class_start = if table.class_start.is_empty() {
        vec![0u64]
    } else {
        table.class_start
    };
    if super::trace() {
        eprintln!(
            "request sections: grid {}, {} entries; {} classes ({} B); {} strings ({} B); \
             {} component exceptions; {} shared-id gaps; {} leg opposing exceptions, \
             {} roundabout nodes, {} mode-mask and {} tier exceptions",
            if grid.is_empty() {
                format!("{} lattice blocks", grid_blocks.len() / 2)
            } else {
                format!("{}x{} cells", grid[3], grid[4])
            },
            entries.len(),
            class_start.len() - 1,
            table.class_bytes.len(),
            string_start.len() - 1,
            table.string_bytes.len(),
            component_exceptions.len() / 2,
            shared_id_gaps.len() / 2,
            leg_opposing_edge.len(),
            roundabout_exits.len() / 2,
            mode_mask_exceptions.len() / 2,
            tier_exceptions.len() / 2,
        );
    }
    Ok(RequestSections {
        default_component,
        // Format 3 keeps the default component and the reach cap in
        // `PackageParams` and implies the id bases.
        meta: if input.implied_ids {
            Vec::new()
        } else {
            vec![
                REQUEST_LAYOUT,
                node_base as u64,
                shared_base,
                u64::from(default_component),
                0,
                SATURATION_CAP as u64,
            ]
        },
        format_3: input.implied_ids,
        time_zone,
        grid,
        cell_start,
        grid_blocks,
        block_cell_start,
        entries,
        node_id_delta,
        node_id_wide,
        component_exceptions,
        component_sizes,
        shared_id_gaps,
        shared_attr_class,
        package_class_of,
        class_start,
        class_bytes: table.class_bytes,
        string_start,
        string_bytes: table.string_bytes,
        opposing_edge,
        opposing_value,
        leg_opposing_edge,
        leg_opposing_value,
        roundabout_exits,
        reach_saturated,
        mode_mask_exceptions,
        tier_exceptions,
        conditional_shared,
        conditional_start,
        conditional_pool,
    })
}

/// Per node, a bit per profile slot: the node lies in a strongly connected
/// component (over edges the profile may use) with at least `cap` edges, so
/// the correlator's reach count from it is `cap` in both directions (the
/// breadth-first search reaches every edge of the component).
fn reach_saturated(input: &RequestBuildInput<'_>, cap: usize) -> Vec<u8> {
    let node_count = input.first_out.len() - 1;
    let slots = wayfarer_package::format::KNOWN_PROFILES
        .iter()
        .map(|profile| profile_bit(*profile))
        .filter(|bit| bit & input.profile_bits != 0)
        .collect::<Vec<_>>();
    // Profiles whose access bits agree on every edge have the same answer,
    // so each distinct bit column is searched once (its first profile's).
    let access = input.edge_profile_access;
    let same_column = |a: u8, b: u8| {
        access
            .par_iter()
            .all(|bits| (*bits as u8 & a == 0) == (*bits as u8 & b == 0))
    };
    let first_alike = slots
        .iter()
        .enumerate()
        .map(|(at, bit)| {
            slots[..at]
                .iter()
                .position(|earlier| same_column(*earlier, *bit))
                .unwrap_or(at)
        })
        .collect::<Vec<_>>();
    let per_slot = slots
        .par_iter()
        .enumerate()
        .map(|(at, bit)| (first_alike[at] == at).then(|| large_component_nodes(input, *bit, cap)))
        .collect::<Vec<_>>();
    (0..node_count)
        .map(|node| {
            slots
                .iter()
                .zip(&first_alike)
                .filter(|(_, first)| per_slot[**first].as_ref().is_some_and(|large| large[node]))
                .fold(0u8, |bits, (bit, _)| bits | bit)
        })
        .collect()
}

/// Nodes of strongly connected components with at least `min_edges` edges,
/// over edges whose access bits include `bit`.
fn large_component_nodes(input: &RequestBuildInput<'_>, bit: u8, min_edges: usize) -> Vec<bool> {
    let (first_out, targets, access) = (
        input.first_out,
        input.edge_target,
        input.edge_profile_access,
    );
    let node_count = first_out.len() - 1;
    let usable = |edge: usize| access[edge] as u8 & bit != 0;
    let (component, component_count) =
        wayfarer_package::components::strongly_connected_components(first_out, targets, usable);
    let mut internal_edges = vec![0u32; component_count as usize];
    for node in 0..node_count {
        for edge in first_out[node] as usize..first_out[node + 1] as usize {
            if usable(edge) && component[targets[edge] as usize] == component[node] {
                internal_edges[component[node] as usize] += 1;
            }
        }
    }
    component
        .iter()
        .map(|component| internal_edges[*component as usize] as usize >= min_edges)
        .collect()
}

// ---------------------------------------------------------------------------
// Query
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::{DETAIL_TILE_DEG, Envelope, GeoPoint, count_into_blocks, segment_boxes};
    use wayfarer_package::format::{
        GRID_BLOCK_CELLS, GRID_BLOCK_STARTS, REQUEST_GRID_SPACING_TICKS, grid_block_key,
        lattice_cell,
    };

    type CellBox = ((i32, i32), (i32, i32));

    /// The lattice cells of each box `segment_boxes` gives for `a`–`b`.
    fn cell_boxes(a: (f64, f64), b: (f64, f64)) -> Vec<CellBox> {
        let cell = |deg| lattice_cell(deg, REQUEST_GRID_SPACING_TICKS);
        let mut boxes = Vec::new();
        segment_boxes(a, b, |low, high| {
            boxes.push(((cell(low.0), cell(low.1)), (cell(high.0), cell(high.1))));
        });
        boxes
    }

    fn cell_count(boxes: &[CellBox]) -> i64 {
        let mut cells = Vec::new();
        for ((i0, j0), (i1, j1)) in boxes {
            for i in *i0..=*i1 {
                for j in *j0..=*j1 {
                    cells.push((i, j));
                }
            }
        }
        cells.sort_unstable();
        cells.dedup();
        cells.len() as i64
    }

    /// xorshift64*.
    fn next(state: &mut u64) -> f64 {
        *state ^= *state >> 12;
        *state ^= *state << 25;
        *state ^= *state >> 27;
        (state.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 11) as f64 / (1u64 << 53) as f64
    }

    #[test]
    fn counted_blocks_hold_the_sorted_pairs() {
        let side = GRID_BLOCK_CELLS as i32;
        let mut state = 7;
        let mut lists = vec![Vec::new(); 5];
        for edge in 0..4000u32 {
            // Around (0, 0), so some blocks are negative.
            let (i, j) = (next(&mut state) * 300.0, next(&mut state) * 200.0);
            let (i, j) = (i as i32 - 150, j as i32 - 100);
            let cells = [(i, j), (i, j + 1), (i + 1, j)];
            lists[edge as usize / 1000].extend(cells.map(|cell| (cell, edge)));
        }
        let grid = count_into_blocks(&lists);

        let mut sorted = lists.concat();
        sorted.sort_by_key(|&((i, j), edge)| {
            let key = grid_block_key(i.div_euclid(side), j.div_euclid(side));
            (key, i.rem_euclid(side), j.rem_euclid(side), edge)
        });
        let edges = sorted.iter().map(|(_, edge)| *edge).collect::<Vec<_>>();
        assert_eq!(grid.entries, edges);
        let mut at = 0;
        for (block, starts) in grid
            .blocks
            .as_chunks::<2>()
            .0
            .iter()
            .zip(grid.block_cell_start.as_chunks::<GRID_BLOCK_STARTS>().0)
        {
            assert_eq!(block[1], at as u64);
            for (cell, range) in starts.windows(2).enumerate() {
                for _ in range[0]..range[1] {
                    let (i, j) = sorted[at].0;
                    let key = grid_block_key(i.div_euclid(side), j.div_euclid(side));
                    let in_block = i.rem_euclid(side) * side + j.rem_euclid(side);
                    assert_eq!((block[0], cell as i32), (key, in_block));
                    at += 1;
                }
            }
        }
        assert_eq!(at, sorted.len());
        assert!(count_into_blocks(&[]).entries.is_empty());
    }

    #[test]
    fn a_segment_within_one_detail_cell_keeps_its_whole_box() {
        let (a, b) = ((50.0012, 19.9411), (50.0187, 19.9425));
        let boxes = cell_boxes(a, b);
        let cell = |deg| lattice_cell(deg, REQUEST_GRID_SPACING_TICKS);
        assert_eq!(boxes, [((cell(a.0), cell(a.1)), (cell(b.0), cell(b.1)))]);
    }

    #[test]
    fn a_sea_ferry_lists_the_cells_along_it_not_its_box() {
        // Monaco to 35° N 5° W: 8.7° by 12.4°, 9.8 million cells in its box.
        let (a, b) = ((43.735, 7.426), (35.0, -5.0));
        let cells = cell_count(&cell_boxes(a, b));
        let whole = (lattice_cell(a.0, REQUEST_GRID_SPACING_TICKS)
            - lattice_cell(b.0, REQUEST_GRID_SPACING_TICKS)
            + 1) as i64
            * (lattice_cell(a.1, REQUEST_GRID_SPACING_TICKS)
                - lattice_cell(b.1, REQUEST_GRID_SPACING_TICKS)
                + 1) as i64;
        assert!(whole > 9_700_000, "{whole}");
        // About 1,060 detail cells crossed, 36 to 64 lattice cells each.
        assert!(cells < 60_000, "{cells}");
    }

    /// Whenever the correlation lookup keeps a segment for an envelope
    /// (`Envelope::selects`), a box of the segment shares a lattice cell
    /// with the envelope, so the grid finds it.
    #[test]
    fn every_envelope_that_selects_a_segment_meets_one_of_its_boxes() {
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let cell = |deg| lattice_cell(deg, REQUEST_GRID_SPACING_TICKS);
        let mut selected = 0;
        for round in 0..20_000 {
            let scale = [0.001, 0.03, 0.2, 3.0][round % 4];
            // Some ends on detail cell corners and edges.
            let snap = |deg: f64, state: &mut u64| {
                if next(state) < 0.3 {
                    (deg / DETAIL_TILE_DEG).round() * DETAIL_TILE_DEG
                } else {
                    deg
                }
            };
            let a = (
                snap(50.0 + next(&mut state) * 0.1, &mut state),
                snap(20.0 + next(&mut state) * 0.1, &mut state),
            );
            let b = if round % 7 == 0 {
                (
                    a.0,
                    snap(a.1 + (next(&mut state) - 0.5) * scale, &mut state),
                )
            } else {
                (
                    snap(a.0 + (next(&mut state) - 0.5) * scale, &mut state),
                    snap(a.1 + (next(&mut state) - 0.5) * scale, &mut state),
                )
            };
            let boxes = cell_boxes(a, b);
            let (low, high) = ((a.0.min(b.0), a.1.min(b.1)), (a.0.max(b.0), a.1.max(b.1)));
            for _ in 0..8 {
                let at = next(&mut state);
                let reach = [0.0, 0.005, 0.03][(next(&mut state) * 3.0) as usize];
                let half = [0.00001, 0.0005, 0.004, 0.03][(next(&mut state) * 4.0) as usize];
                let lat = low.0 + (high.0 - low.0) * at + (next(&mut state) - 0.5) * reach;
                let lng = low.1 + (high.1 - low.1) * at + (next(&mut state) - 0.5) * reach;
                let envelope = Envelope::new(lat - half, lng - half, lat + half, lng + half);
                let selects = envelope.selects(GeoPoint::new(a.0, a.1), GeoPoint::new(b.0, b.1))
                    || envelope.selects(GeoPoint::new(b.0, b.1), GeoPoint::new(a.0, a.1));
                if !selects {
                    continue;
                }
                selected += 1;
                let (e0, e1) = (
                    (cell(envelope.min_lat), cell(envelope.min_lng)),
                    (cell(envelope.max_lat), cell(envelope.max_lng)),
                );
                assert!(
                    boxes.iter().any(|((i0, j0), (i1, j1))| {
                        *i0 <= e1.0 && e0.0 <= *i1 && *j0 <= e1.1 && e0.1 <= *j1
                    }),
                    "{a:?}-{b:?} {:?}",
                    (lat - half, lng - half, lat + half, lng + half)
                );
            }
        }
        assert!(selected > 40_000, "{selected}");
    }
}
