//! Request-path sections: what endpoint correlation and route legs read, so
//! a route request needs nothing beyond the package's flat sections.
//!
//! - a uniform grid over shared-info shapes (`GridCellStart`/`GridEntries`),
//!   from which the correlation window test selects candidate edges: a shape
//!   segment is a candidate when its bounding box meets the query envelope
//!   and it crosses a 0.02° detail cell inside the envelope's cells (the rule
//!   of the former tile archive, kept so responses stay identical);
//! - per shared info, the attributes correlation scores and reports (road
//!   class, access flags, layer, level, name, ref, route refs) and the full
//!   shared info route legs report, as deduplicated attribute classes over a
//!   string table (shared infos are numbered in id order, so their ids
//!   follow from the index and a short list of skipped ids);
//! - per node, the node id, component and roundabout exit count;
//! - opposing edges, derived from the adjacency with stored exceptions;
//! - per edge, the exceptions a leg record needs beyond the shared sections
//!   (a mode mask the profile bits do not rebuild, a tier other than its
//!   shared info's), so every edge's record is rebuilt exactly.

use std::collections::hash_map::Entry;
use std::sync::Arc;

use crate::{RoadEdge, RoadHierarchyTier, RoadNode, RoadType, SharedEdgeInfo, TraversalDirection};
use rustc_hash::FxHashMap;

use crate::format::{
    ByteOffsets, EDGE_FLAG_SHAPE_REVERSED, GRID_BLOCK_CELLS, GRID_BLOCK_STARTS, LEG_ATTRS_REVISION,
    NO_HEADING, PackageFile, ProfileMasks, RoutingPackageError, Section, Sections, all_of,
    ascending, get_varint, grid_block_key, lattice_cell, put_varint, unzigzag, zigzag,
};
use crate::{GeoPoint, GraphViewEdge, MobilityMode, MobilityProfile, lat_lng_envelope_for_radius};

/// Layout revision of the request sections, stored in `RequestMeta[0]`.
pub const REQUEST_LAYOUT: u64 = 2;
/// `RequestMeta` = [layout, node id base, shared-info id base, default
/// component id (`NONE_U32`: none), reserved (0), reach cap
/// `NodeReachSaturated` answers for].
pub const META_LEN: usize = 6;
/// The correlator's reach cap (`DEFAULT_REACH_EDGE_LIMIT`).
pub const SATURATION_CAP: usize = 64;
pub const NONE_U32: u32 = u32::MAX;
pub const NONE_U64: u64 = u64::MAX;
/// Grid cell edge in degrees (about 330 m by 215 m at 50° N).
pub const GRID_CELL_DEG: f64 = 0.003;
/// Correlation windows are filed under 0.02° detail cells.
pub const DETAIL_TILE_DEG: f64 = 0.02;

pub const ATTR_SERVICE_LIKE: u8 = 1 << 0;
pub const ATTR_DESTINATION_ONLY: u8 = 1 << 1;
pub const ATTR_GATE: u8 = 1 << 2;
pub const ATTR_ACCESS_RESTRICTED: u8 = 1 << 3;
pub const ATTR_FERRY: u8 = 1 << 4;

pub fn road_type_code(road_type: RoadType) -> u8 {
    match road_type {
        RoadType::Motorway => 0,
        RoadType::Primary => 1,
        RoadType::Secondary => 2,
        RoadType::Tertiary => 3,
        RoadType::Residential => 4,
        RoadType::Track => 5,
        RoadType::Path => 6,
        RoadType::Other => 7,
    }
}

pub fn road_type_from_code(code: u8) -> RoadType {
    match code {
        0 => RoadType::Motorway,
        1 => RoadType::Primary,
        2 => RoadType::Secondary,
        3 => RoadType::Tertiary,
        4 => RoadType::Residential,
        5 => RoadType::Track,
        6 => RoadType::Path,
        _ => RoadType::Other,
    }
}

pub fn tier_code(tier: Option<RoadHierarchyTier>) -> u32 {
    match tier {
        None => 0,
        Some(RoadHierarchyTier::Local) => 1,
        Some(RoadHierarchyTier::Collector) => 2,
        Some(RoadHierarchyTier::Arterial) => 3,
        Some(RoadHierarchyTier::Highway) => 4,
    }
}

pub fn tier_from_code(code: u32) -> Option<RoadHierarchyTier> {
    match code {
        1 => Some(RoadHierarchyTier::Local),
        2 => Some(RoadHierarchyTier::Collector),
        3 => Some(RoadHierarchyTier::Arterial),
        4 => Some(RoadHierarchyTier::Highway),
        _ => None,
    }
}

/// The detail cell of a point (0.02° cells, as the former archive's tiles).
pub fn detail_tile_xy(lat: f64, lng: f64) -> (i32, i32) {
    (
        ((lng + 180.0) / DETAIL_TILE_DEG).floor() as i32,
        ((lat + 90.0) / DETAIL_TILE_DEG).floor() as i32,
    )
}

/// Whether a segment crosses detail cell (x, y) (Liang–Barsky clipping).
pub fn segment_intersects_detail_tile(start: GeoPoint, end: GeoPoint, x: i32, y: i32) -> bool {
    let size = DETAIL_TILE_DEG;
    let min_lng = f64::from(x) * size - 180.0;
    let min_lat = f64::from(y) * size - 90.0;
    let max_lng = min_lng + size;
    let max_lat = min_lat + size;
    let dx = end.lng - start.lng;
    let dy = end.lat - start.lat;
    let mut lower = 0.0f64;
    let mut upper = 1.0f64;
    for (p, q) in [
        (-dx, start.lng - min_lng),
        (dx, max_lng - start.lng),
        (-dy, start.lat - min_lat),
        (dy, max_lat - start.lat),
    ] {
        if p.abs() <= f64::EPSILON {
            if q < 0.0 {
                return false;
            }
            continue;
        }
        let ratio = q / p;
        if p < 0.0 {
            lower = lower.max(ratio);
        } else {
            upper = upper.min(ratio);
        }
        if lower > upper {
            return false;
        }
    }
    true
}

/// Whether the straight segment `a`–`b` (in degrees, as drawn on a
/// longitude/latitude plane) meets the box `(min_lat, min_lng, max_lat,
/// max_lng)`, boundary included (Liang–Barsky clipping).
pub fn segment_meets_box(a: GeoPoint, b: GeoPoint, bounds: (f64, f64, f64, f64)) -> bool {
    let (min_lat, min_lng, max_lat, max_lng) = bounds;
    let (dx, dy) = (b.lng - a.lng, b.lat - a.lat);
    let (mut t0, mut t1) = (0.0f64, 1.0f64);
    for (p, q) in [
        (-dx, a.lng - min_lng),
        (dx, max_lng - a.lng),
        (-dy, a.lat - min_lat),
        (dy, max_lat - a.lat),
    ] {
        if p == 0.0 {
            if q < 0.0 {
                return false;
            }
        } else {
            let t = q / p;
            if p < 0.0 {
                t0 = t0.max(t);
            } else {
                t1 = t1.min(t);
            }
            if t0 > t1 {
                return false;
            }
        }
    }
    true
}

/// A correlation query envelope and the detail cells it touches.
#[derive(Clone, Copy)]
pub struct Envelope {
    pub min_lat: f64,
    pub min_lng: f64,
    pub max_lat: f64,
    pub max_lng: f64,
    pub tile_min: (i32, i32),
    pub tile_max: (i32, i32),
}

impl Envelope {
    pub fn new(min_lat: f64, min_lng: f64, max_lat: f64, max_lng: f64) -> Self {
        Self {
            min_lat,
            min_lng,
            max_lat,
            max_lng,
            tile_min: detail_tile_xy(min_lat, min_lng),
            tile_max: detail_tile_xy(max_lat, max_lng),
        }
    }

    /// Whether the correlation window `start -> end` is a candidate for the
    /// envelope: its bounding box meets the envelope and it crosses one of
    /// the envelope's detail cells.
    pub fn selects(&self, start: GeoPoint, end: GeoPoint) -> bool {
        let (seg_min_lat, seg_max_lat) = (start.lat.min(end.lat), start.lat.max(end.lat));
        let (seg_min_lng, seg_max_lng) = (start.lng.min(end.lng), start.lng.max(end.lng));
        if seg_max_lat < self.min_lat
            || seg_min_lat > self.max_lat
            || seg_max_lng < self.min_lng
            || seg_min_lng > self.max_lng
        {
            return false;
        }
        let seg_tile_min = detail_tile_xy(seg_min_lat, seg_min_lng);
        let seg_tile_max = detail_tile_xy(seg_max_lat, seg_max_lng);
        let (x0, x1) = (
            seg_tile_min.0.max(self.tile_min.0),
            seg_tile_max.0.min(self.tile_max.0),
        );
        let (y0, y1) = (
            seg_tile_min.1.max(self.tile_min.1),
            seg_tile_max.1.min(self.tile_max.1),
        );
        (y0..=y1).any(|y| (x0..=x1).any(|x| segment_intersects_detail_tile(start, end, x, y)))
    }
}

/// Grid geometry, stored as `RequestGrid = [min_lat, min_lng, cell, rows, cols]`.
#[derive(Clone, Copy)]
pub struct Grid {
    pub min_lat: f64,
    pub min_lng: f64,
    pub cell: f64,
    pub rows: usize,
    pub cols: usize,
}

impl Grid {
    pub fn from_section(values: &[f64]) -> Option<Self> {
        let [min_lat, min_lng, cell, rows, cols] = values.try_into().ok()?;
        (cell > 0.0 && rows >= 1.0 && cols >= 1.0).then_some(Self {
            min_lat,
            min_lng,
            cell,
            rows: rows as usize,
            cols: cols as usize,
        })
    }

    pub fn row(&self, lat: f64) -> usize {
        (((lat - self.min_lat) / self.cell).floor().max(0.0) as usize).min(self.rows - 1)
    }

    pub fn col(&self, lng: f64) -> usize {
        (((lng - self.min_lng) / self.cell).floor().max(0.0) as usize).min(self.cols - 1)
    }

    /// Cells whose span meets the box, as (row range, col range). Monotone in
    /// the box, so any box that meets another shares at least one cell.
    pub fn cells(
        &self,
        min_lat: f64,
        min_lng: f64,
        max_lat: f64,
        max_lng: f64,
    ) -> (
        std::ops::RangeInclusive<usize>,
        std::ops::RangeInclusive<usize>,
    ) {
        (
            self.row(min_lat)..=self.row(max_lat),
            self.col(min_lng)..=self.col(max_lng),
        )
    }
}

/// The request grid: format 2's dense grid over the package's box
/// (`RequestGrid`, `GridCellStart`), or format 3's covered blocks of the
/// global lattice (`GridBlocks`, `GridBlockCellStart`). Either way each cell
/// lists the `GridEntries` of the edges whose shapes meet it.
#[derive(Clone, Copy)]
pub enum RequestGrid<'g> {
    Dense {
        grid: Grid,
        cell_start: &'g [u32],
    },
    Lattice {
        /// Cell spacing in lattice ticks, (latitude, longitude).
        spacing: [u32; 2],
        /// `key, base` per covered block, sorted by key.
        blocks: &'g [u64],
        /// [`GRID_BLOCK_STARTS`] block-relative starts per covered block.
        cell_start: &'g [u32],
    },
}

impl RequestGrid<'_> {
    /// Appends the entries of every cell that meets the box to `out`
    /// (with repeats; callers sort and dedup).
    pub fn entries_in(
        &self,
        min_lat: f64,
        min_lng: f64,
        max_lat: f64,
        max_lng: f64,
        entries: &[u32],
        out: &mut Vec<u32>,
    ) {
        match self {
            Self::Dense { grid, cell_start } => {
                let (rows, cols) = grid.cells(min_lat, min_lng, max_lat, max_lng);
                for row in rows {
                    let first = row * grid.cols;
                    let (start, end) = (
                        cell_start[first + cols.start()] as usize,
                        cell_start[first + cols.end() + 1] as usize,
                    );
                    out.extend_from_slice(&entries[start..end]);
                }
            }
            Self::Lattice {
                spacing,
                blocks,
                cell_start,
            } => {
                let side = GRID_BLOCK_CELLS as i32;
                let (i0, i1) = (
                    lattice_cell(min_lat, spacing[0]),
                    lattice_cell(max_lat, spacing[0]),
                );
                let (j0, j1) = (
                    lattice_cell(min_lng, spacing[1]),
                    lattice_cell(max_lng, spacing[1]),
                );
                let block_count = blocks.len() / 2;
                let find = |key: u64| {
                    let (mut low, mut high) = (0, block_count);
                    while low < high {
                        let mid = (low + high) / 2;
                        match blocks[mid * 2].cmp(&key) {
                            std::cmp::Ordering::Less => low = mid + 1,
                            std::cmp::Ordering::Greater => high = mid,
                            std::cmp::Ordering::Equal => return Some(mid),
                        }
                    }
                    None
                };
                for i in i0..=i1 {
                    let (block_lat, row) = (i.div_euclid(side), i.rem_euclid(side) as usize);
                    for block_lng in j0.div_euclid(side)..=j1.div_euclid(side) {
                        let Some(block) = find(grid_block_key(block_lat, block_lng)) else {
                            continue;
                        };
                        let first = if block_lng == j0.div_euclid(side) {
                            j0.rem_euclid(side) as usize
                        } else {
                            0
                        };
                        let last = if block_lng == j1.div_euclid(side) {
                            j1.rem_euclid(side) as usize
                        } else {
                            GRID_BLOCK_CELLS - 1
                        };
                        let starts = &cell_start[block * GRID_BLOCK_STARTS..];
                        let base = blocks[block * 2 + 1] as usize;
                        let at = row * GRID_BLOCK_CELLS;
                        out.extend_from_slice(
                            &entries[base + starts[at + first] as usize
                                ..base + starts[at + last + 1] as usize],
                        );
                    }
                }
            }
        }
    }
}

/// Whether format 3's lattice grid sections are consistent with
/// `entry_count` entries: blocks sorted by key without repeats, bases from 0
/// that each block's starts fill exactly, the last ending at the entry
/// count.
pub fn lattice_grid_ok(blocks: &[u64], cell_start: &[u32], entry_count: usize) -> bool {
    if !blocks.len().is_multiple_of(2)
        || Some(cell_start.len()) != (blocks.len() / 2).checked_mul(GRID_BLOCK_STARTS)
    {
        return false;
    }
    let mut next_base = 0u64;
    for (block, starts) in blocks
        .as_chunks::<2>()
        .0
        .iter()
        .zip(cell_start.as_chunks::<GRID_BLOCK_STARTS>().0)
    {
        if block[1] != next_base || starts[0] != 0 || !ascending(starts) {
            return false;
        }
        next_base = block[1] + u64::from(starts[GRID_BLOCK_STARTS - 1]);
    }
    next_base == entry_count as u64
        && blocks
            .as_chunks::<2>()
            .0
            .windows(2)
            .all(|pair| pair[0][0] < pair[1][0])
}

/// The adjacency rule for opposing edges: the first edge out of `edge`'s
/// target that returns to its source over the same shared info, against it.
/// The road graph pairs edges by (shared info, segment, direction); where
/// the rule disagrees the build stores an exception.
pub fn derived_opposing(
    first_out: &[u32],
    edge_source: &[u32],
    edge_target: &[u32],
    edge_shared_info: &[u32],
    edge_flags: &[u8],
    edge: u32,
) -> Option<u32> {
    opposing_by_rule(
        first_out,
        |edge| edge_target[edge],
        edge_shared_info,
        |edge| edge_flags[edge],
        edge,
        edge_source[edge as usize],
    )
}

/// [`derived_opposing`] of a package's edge.
fn package_opposing(g: &Sections<'_>, edge: u32) -> Option<u32> {
    opposing_by_rule(
        g.first_out,
        |edge| g.edge_target(edge),
        g.edge_shared_info,
        |edge| g.edge_flags(edge),
        edge,
        g.edge_source(edge as usize),
    )
}

/// [`derived_opposing`] of `edge`, which leaves `source`.
fn opposing_by_rule(
    first_out: &[u32],
    edge_target: impl Fn(usize) -> u32,
    edge_shared_info: &[u32],
    edge_flags: impl Fn(usize) -> u8,
    edge: u32,
    source: u32,
) -> Option<u32> {
    let index = edge as usize;
    let target = edge_target(index);
    let reversed = edge_flags(index) & EDGE_FLAG_SHAPE_REVERSED;
    (first_out[target as usize]..first_out[target as usize + 1]).find(|candidate| {
        let at = *candidate as usize;
        *candidate != edge
            && edge_target(at) == source
            && edge_shared_info[at] == edge_shared_info[index]
            && edge_flags(at) & EDGE_FLAG_SHAPE_REVERSED != reversed
    })
}

// ---------------------------------------------------------------------------
// Build
// ---------------------------------------------------------------------------

/// Rich shared-info attributes correlation reads, as an interning key.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct SharedAttrs {
    pub road_type: u8,
    pub flags: u8,
    pub layer: Option<i16>,
    pub level: Option<Arc<str>>,
    pub name: Option<Arc<str>>,
    pub ref_name: Option<Arc<str>>,
    pub route_refs: Vec<String>,
}

impl SharedAttrs {
    pub fn from_info(info: &SharedEdgeInfo) -> Self {
        let mut flags = 0;
        for (set, bit) in [
            (info.is_service_like, ATTR_SERVICE_LIKE),
            (info.is_destination_only, ATTR_DESTINATION_ONLY),
            (info.has_gate, ATTR_GATE),
            (info.is_access_restricted, ATTR_ACCESS_RESTRICTED),
            (info.is_ferry, ATTR_FERRY),
        ] {
            if set {
                flags |= bit;
            }
        }
        Self {
            road_type: road_type_code(info.road_type),
            flags,
            layer: info.layer,
            level: info.level.clone(),
            name: info.name.clone(),
            ref_name: info.ref_name.clone(),
            route_refs: info.route_refs.clone(),
        }
    }
}

/// An attribute class: what correlation reads, plus the full shared info a
/// route leg reports (without id, way id and geometry, which are stored per
/// shared info).
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct ClassKey {
    pub attrs: SharedAttrs,
    /// `SharedEdgeInfo` in [`crate::codec`] encoding.
    pub leg: Vec<u8>,
}

/// A shared info as a class stores it: without its id, way id and geometry
/// (stored per shared info), and with every string replaced by its id in the
/// request string table. Both conversions destructure and rebuild every field
/// by name, so a field added to `SharedEdgeInfo` fails to compile here
/// instead of being dropped.
///
/// The fields are a versioned record (format-3 design section 5.3): revision
/// 1 is the field list below, and a revision only appends fields, each with
/// a default. [`LEG_ATTRS_FIELDS`] counts each revision's fields, and
/// [`decode_leg_attrs`] reads any revision.
#[derive(serde::Serialize, serde::Deserialize, Default)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct LegAttrs {
    #[serde(deserialize_with = "road_type_or_other")]
    pub road_type: RoadType,
    #[serde(deserialize_with = "directional_access_or_both")]
    pub directional_access: crate::DirectionalAccess,
    pub highway: Option<u32>,
    pub name: Option<u32>,
    pub ref_name: Option<u32>,
    pub route_refs: Vec<u32>,
    pub access: Option<u32>,
    pub service: Option<u32>,
    pub surface: Option<u32>,
    pub tracktype: Option<u32>,
    pub smoothness: Option<u32>,
    pub maxspeed_kph: Option<f32>,
    pub maxspeed_forward_kph: Option<f32>,
    pub maxspeed_backward_kph: Option<f32>,
    pub hgv_maxspeed_kph: Option<f32>,
    pub max_height_cm: Option<u16>,
    pub max_width_cm: Option<u16>,
    pub physical_width_cm: Option<u16>,
    pub max_weight_kg: Option<u32>,
    pub max_axle_load_kg: Option<u32>,
    pub incline_percent: Option<i8>,
    pub is_4wd_only: bool,
    pub is_motorroad: bool,
    pub is_lit: bool,
    pub sac_scale: Option<u32>,
    pub mtb_scale: Option<u32>,
    pub trail_visibility: Option<u32>,
    pub sidewalk: Option<u32>,
    pub crossing: Option<u32>,
    pub lane_count: Option<u8>,
    pub lanes: Option<u32>,
    pub turn_lanes: Option<u32>,
    pub turn_lanes_forward: Option<u32>,
    pub turn_lanes_backward: Option<u32>,
    pub lane_connectivity_available: bool,
    pub speed_source: Option<u32>,
    pub free_flow_speed_kph: Option<f32>,
    pub constrained_speed_kph: Option<f32>,
    pub admin_country_id: Option<u32>,
    pub admin_region_id: Option<u32>,
    pub timezone_id: Option<u32>,
    pub conditional_restrictions: Vec<u32>,
    pub is_link: bool,
    pub is_roundabout: bool,
    pub is_bridge: bool,
    pub is_tunnel: bool,
    pub has_ford: bool,
    pub is_service_like: bool,
    pub is_destination_only: bool,
    pub osm_forward_mode_mask: u32,
    pub osm_reverse_mode_mask: u32,
    #[serde(deserialize_with = "tier_or_none")]
    pub hierarchy_tier: Option<crate::RoadHierarchyTier>,
    pub layer: Option<i16>,
    pub level: Option<u32>,
    pub destination: Option<u32>,
    pub destination_ref: Option<u32>,
    pub destination_street: Option<u32>,
    pub junction_ref: Option<u32>,
    pub is_toll: bool,
    pub is_ferry: bool,
    pub has_gate: bool,
    pub is_access_restricted: bool,
    // Revision 2.
    /// The optional attribute groups' fields ([`crate::AttributeGroups`]):
    /// `None` (one byte) for a class with none of them, which most classes
    /// are, so a package pays seven bytes only where a group has a value.
    pub groups: Option<LegGroupAttrs>,
}

/// The fields of the optional attribute groups, as revision 2's
/// [`LegAttrs::groups`] stores them. Frozen with revision 2: a later
/// revision adds a new [`LegAttrs`] field instead of a field here.
#[derive(serde::Serialize, serde::Deserialize, Default, Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct LegGroupAttrs {
    pub bicycle_network: u8,
    /// The cycle lanes and the groups' booleans as [`LegFlags`] bits.
    pub flags: u32,
    pub max_length_cm: Option<u16>,
    pub hgv: Option<u32>,
    pub hazmat_denied: u16,
    pub hov: Option<u32>,
    pub lane_connectivity: Vec<LegLaneConnectivity>,
}

/// Bits of [`LegGroupAttrs::flags`]. A reader ignores bits it doesn't know,
/// and reads an unknown cycle lane code as none.
pub struct LegFlags;

impl LegFlags {
    /// [`crate::CycleLane`] code along the way, in bits 0 to 2.
    pub const CYCLE_LANE_FORWARD_SHIFT: u32 = 0;
    /// [`crate::CycleLane`] code against the way, in bits 3 to 5.
    pub const CYCLE_LANE_BACKWARD_SHIFT: u32 = 3;
    pub const CYCLE_LANE_MASK: u32 = 0b111;
    pub const SHOULDER_FORWARD: u32 = 1 << 6;
    pub const SHOULDER_BACKWARD: u32 = 1 << 7;
    pub const BICYCLE_USE_SIDEPATH: u32 = 1 << 8;
    pub const BICYCLE_DISMOUNT: u32 = 1 << 9;
    pub const INDOOR: u32 = 1 << 10;
    pub const TOLL_CASH_ONLY: u32 = 1 << 11;

    fn cycle_lane(flags: u32, shift: u32) -> crate::CycleLane {
        crate::CycleLane::from_code(((flags >> shift) & Self::CYCLE_LANE_MASK) as u8)
    }
}

/// A [`crate::LaneConnectivity`] as a class stores it, its value a string
/// id. Its fields are frozen with revision 2: a later revision adds a new
/// [`LegAttrs`] field instead of a field here.
#[derive(serde::Serialize, serde::Deserialize, Default, Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct LegLaneConnectivity {
    pub to_way_id: i64,
    pub via_node_id: Option<i64>,
    pub via_way_ids: Vec<i64>,
    pub connectivity: u32,
}

/// How many fields each [`LegAttrs`] revision has, indexed by revision
/// (revision 0 doesn't exist). The last entry is [`LEG_ATTRS_REVISION`]'s.
pub const LEG_ATTRS_FIELDS: [usize; LEG_ATTRS_REVISION as usize + 1] = [0, 62, 63];

/// Decodes an attribute class's leg part written at `revision`
/// ([`crate::format::Section::AttrClassBytes`]'s table `param`; 0 for a
/// format-2 package, whose records are exactly revision 1).
///
/// A record of this build's revision or older must end after its own
/// fields, and an older one's missing fields take their defaults. A newer
/// record is read up to this revision's fields and the bytes after them are
/// skipped. A record shorter than its revision's fields is invalid.
pub fn decode_leg_attrs(bytes: &[u8], revision: u32) -> Option<LegAttrs> {
    let fields = match revision {
        0 => LEG_ATTRS_FIELDS[1],
        revision => *LEG_ATTRS_FIELDS
            .get(revision as usize)
            .unwrap_or(&LEG_ATTRS_FIELDS[LEG_ATTRS_REVISION as usize]),
    };
    let (attrs, rest) = crate::codec::take_struct_prefix::<LegAttrs>(bytes, fields).ok()?;
    (rest.is_empty() || revision > LEG_ATTRS_REVISION).then_some(attrs)
}

/// The enum fields of [`LegAttrs`] read an unknown code (a variant a newer
/// compiler added) as a fallback instead of failing; the codes are the
/// variants' declaration order, as serde writes them.
fn road_type_or_other<'de, D: serde::Deserializer<'de>>(d: D) -> Result<RoadType, D::Error> {
    use serde::Deserialize;
    Ok(match u32::deserialize(d)? {
        0 => RoadType::Motorway,
        1 => RoadType::Primary,
        2 => RoadType::Secondary,
        3 => RoadType::Tertiary,
        4 => RoadType::Residential,
        5 => RoadType::Track,
        6 => RoadType::Path,
        _ => RoadType::Other,
    })
}

fn directional_access_or_both<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<crate::DirectionalAccess, D::Error> {
    use crate::DirectionalAccess;
    use serde::Deserialize;
    Ok(match u32::deserialize(d)? {
        1 => DirectionalAccess::Forward,
        2 => DirectionalAccess::Backward,
        3 => DirectionalAccess::Closed,
        _ => DirectionalAccess::Both,
    })
}

fn tier_or_none<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<RoadHierarchyTier>, D::Error> {
    use serde::Deserialize;
    Ok(Option::<u32>::deserialize(d)?.and_then(|code| match code {
        0 => Some(RoadHierarchyTier::Local),
        1 => Some(RoadHierarchyTier::Collector),
        2 => Some(RoadHierarchyTier::Arterial),
        3 => Some(RoadHierarchyTier::Highway),
        _ => None,
    }))
}

impl LegAttrs {
    pub fn from_info(info: SharedEdgeInfo, intern: &mut dyn FnMut(&str) -> u32) -> Self {
        let SharedEdgeInfo {
            shared_edge_info_id: _,
            osm_way_id: _,
            geometry: _,
            road_type,
            directional_access,
            highway,
            name,
            ref_name,
            route_refs,
            access,
            service,
            surface,
            tracktype,
            smoothness,
            maxspeed_kph,
            maxspeed_forward_kph,
            maxspeed_backward_kph,
            hgv_maxspeed_kph,
            max_height_cm,
            max_width_cm,
            physical_width_cm,
            max_weight_kg,
            max_axle_load_kg,
            incline_percent,
            is_4wd_only,
            is_motorroad,
            is_lit,
            sac_scale,
            mtb_scale,
            trail_visibility,
            sidewalk,
            crossing,
            lane_count,
            lanes,
            turn_lanes,
            turn_lanes_forward,
            turn_lanes_backward,
            lane_connectivity_available,
            speed_source,
            free_flow_speed_kph,
            constrained_speed_kph,
            admin_country_id,
            admin_region_id,
            timezone_id,
            conditional_restrictions,
            is_link,
            is_roundabout,
            is_bridge,
            is_tunnel,
            has_ford,
            is_service_like,
            is_destination_only,
            osm_forward_mode_mask,
            osm_reverse_mode_mask,
            hierarchy_tier,
            layer,
            level,
            destination,
            destination_ref,
            destination_street,
            junction_ref,
            is_toll,
            is_ferry,
            has_gate,
            is_access_restricted,
            // Stored per shared info in its own section.
            legal_reason: _,
            bicycle_network,
            cycle_lane_forward,
            cycle_lane_backward,
            has_shoulder_forward,
            has_shoulder_backward,
            bicycle_use_sidepath,
            bicycle_dismount,
            max_length_cm,
            hgv,
            hazmat_denied,
            hov,
            is_indoor,
            is_toll_cash_only,
            lane_connectivity,
        } = info;
        let mut text = |value: Option<Arc<str>>| value.map(|value| intern(&value));
        let highway = text(highway);
        let name = text(name);
        let ref_name = text(ref_name);
        let access = text(access);
        let service = text(service);
        let surface = text(surface);
        let tracktype = text(tracktype);
        let smoothness = text(smoothness);
        let sac_scale = text(sac_scale);
        let mtb_scale = text(mtb_scale);
        let trail_visibility = text(trail_visibility);
        let sidewalk = text(sidewalk);
        let crossing = text(crossing);
        let lanes = text(lanes);
        let turn_lanes = text(turn_lanes);
        let turn_lanes_forward = text(turn_lanes_forward);
        let turn_lanes_backward = text(turn_lanes_backward);
        let speed_source = text(speed_source);
        let admin_country_id = text(admin_country_id);
        let admin_region_id = text(admin_region_id);
        let timezone_id = text(timezone_id);
        let level = text(level);
        let destination = text(destination);
        let destination_ref = text(destination_ref);
        let destination_street = text(destination_street);
        let junction_ref = text(junction_ref);
        let hgv = text(hgv);
        let hov = text(hov);
        let mut flags = (u32::from(cycle_lane_forward as u8) << LegFlags::CYCLE_LANE_FORWARD_SHIFT)
            | (u32::from(cycle_lane_backward as u8) << LegFlags::CYCLE_LANE_BACKWARD_SHIFT);
        for (set, bit) in [
            (has_shoulder_forward, LegFlags::SHOULDER_FORWARD),
            (has_shoulder_backward, LegFlags::SHOULDER_BACKWARD),
            (bicycle_use_sidepath, LegFlags::BICYCLE_USE_SIDEPATH),
            (bicycle_dismount, LegFlags::BICYCLE_DISMOUNT),
            (is_indoor, LegFlags::INDOOR),
            (is_toll_cash_only, LegFlags::TOLL_CASH_ONLY),
        ] {
            if set {
                flags |= bit;
            }
        }
        let groups = LegGroupAttrs {
            bicycle_network,
            flags,
            max_length_cm,
            hgv,
            hazmat_denied,
            hov,
            lane_connectivity: lane_connectivity
                .into_iter()
                .map(|entry| LegLaneConnectivity {
                    to_way_id: entry.to_way_id,
                    via_node_id: entry.via_node_id,
                    via_way_ids: entry.via_way_ids,
                    connectivity: intern(&entry.connectivity),
                })
                .collect(),
        };
        let groups = (groups != LegGroupAttrs::default()).then_some(groups);
        Self {
            road_type,
            directional_access,
            highway,
            name,
            ref_name,
            route_refs: route_refs.iter().map(|value| intern(value)).collect(),
            access,
            service,
            surface,
            tracktype,
            smoothness,
            maxspeed_kph,
            maxspeed_forward_kph,
            maxspeed_backward_kph,
            hgv_maxspeed_kph,
            max_height_cm,
            max_width_cm,
            physical_width_cm,
            max_weight_kg,
            max_axle_load_kg,
            incline_percent,
            is_4wd_only,
            is_motorroad,
            is_lit,
            sac_scale,
            mtb_scale,
            trail_visibility,
            sidewalk,
            crossing,
            lane_count,
            lanes,
            turn_lanes,
            turn_lanes_forward,
            turn_lanes_backward,
            lane_connectivity_available,
            speed_source,
            free_flow_speed_kph,
            constrained_speed_kph,
            admin_country_id,
            admin_region_id,
            timezone_id,
            conditional_restrictions: conditional_restrictions
                .iter()
                .map(|value| intern(value))
                .collect(),
            is_link,
            is_roundabout,
            is_bridge,
            is_tunnel,
            has_ford,
            is_service_like,
            is_destination_only,
            osm_forward_mode_mask,
            osm_reverse_mode_mask,
            hierarchy_tier,
            layer,
            level,
            destination,
            destination_ref,
            destination_street,
            junction_ref,
            is_toll,
            is_ferry,
            has_gate,
            is_access_restricted,
            groups,
        }
    }

    /// The shared info with id 0, way id 0 and no geometry; `None` when a
    /// string id does not resolve.
    pub fn into_info(self, string: &dyn Fn(u32) -> Option<Arc<str>>) -> Option<SharedEdgeInfo> {
        let text = |id: Option<u32>| -> Option<Option<Arc<str>>> {
            match id {
                Some(id) => Some(Some(string(id)?)),
                None => Some(None),
            }
        };
        let list = |ids: Vec<u32>| -> Option<Vec<String>> {
            ids.into_iter()
                .map(|id| string(id).map(|value| value.to_string()))
                .collect()
        };
        let groups = self.groups.unwrap_or_default();
        Some(SharedEdgeInfo {
            shared_edge_info_id: 0,
            osm_way_id: 0,
            geometry: Vec::new(),
            road_type: self.road_type,
            directional_access: self.directional_access,
            highway: text(self.highway)?,
            name: text(self.name)?,
            ref_name: text(self.ref_name)?,
            route_refs: list(self.route_refs)?,
            access: text(self.access)?,
            service: text(self.service)?,
            surface: text(self.surface)?,
            tracktype: text(self.tracktype)?,
            smoothness: text(self.smoothness)?,
            maxspeed_kph: self.maxspeed_kph,
            maxspeed_forward_kph: self.maxspeed_forward_kph,
            maxspeed_backward_kph: self.maxspeed_backward_kph,
            hgv_maxspeed_kph: self.hgv_maxspeed_kph,
            max_height_cm: self.max_height_cm,
            max_width_cm: self.max_width_cm,
            physical_width_cm: self.physical_width_cm,
            max_weight_kg: self.max_weight_kg,
            max_axle_load_kg: self.max_axle_load_kg,
            incline_percent: self.incline_percent,
            is_4wd_only: self.is_4wd_only,
            is_motorroad: self.is_motorroad,
            is_lit: self.is_lit,
            sac_scale: text(self.sac_scale)?,
            mtb_scale: text(self.mtb_scale)?,
            trail_visibility: text(self.trail_visibility)?,
            sidewalk: text(self.sidewalk)?,
            crossing: text(self.crossing)?,
            lane_count: self.lane_count,
            lanes: text(self.lanes)?,
            turn_lanes: text(self.turn_lanes)?,
            turn_lanes_forward: text(self.turn_lanes_forward)?,
            turn_lanes_backward: text(self.turn_lanes_backward)?,
            lane_connectivity_available: self.lane_connectivity_available,
            speed_source: text(self.speed_source)?,
            free_flow_speed_kph: self.free_flow_speed_kph,
            constrained_speed_kph: self.constrained_speed_kph,
            admin_country_id: text(self.admin_country_id)?,
            admin_region_id: text(self.admin_region_id)?,
            timezone_id: text(self.timezone_id)?,
            conditional_restrictions: list(self.conditional_restrictions)?,
            is_link: self.is_link,
            is_roundabout: self.is_roundabout,
            is_bridge: self.is_bridge,
            is_tunnel: self.is_tunnel,
            has_ford: self.has_ford,
            is_service_like: self.is_service_like,
            is_destination_only: self.is_destination_only,
            osm_forward_mode_mask: self.osm_forward_mode_mask,
            osm_reverse_mode_mask: self.osm_reverse_mode_mask,
            hierarchy_tier: self.hierarchy_tier,
            layer: self.layer,
            level: text(self.level)?,
            destination: text(self.destination)?,
            destination_ref: text(self.destination_ref)?,
            destination_street: text(self.destination_street)?,
            junction_ref: text(self.junction_ref)?,
            is_toll: self.is_toll,
            is_ferry: self.is_ferry,
            has_gate: self.has_gate,
            is_access_restricted: self.is_access_restricted,
            legal_reason: 0,
            bicycle_network: groups.bicycle_network,
            cycle_lane_forward: LegFlags::cycle_lane(
                groups.flags,
                LegFlags::CYCLE_LANE_FORWARD_SHIFT,
            ),
            cycle_lane_backward: LegFlags::cycle_lane(
                groups.flags,
                LegFlags::CYCLE_LANE_BACKWARD_SHIFT,
            ),
            has_shoulder_forward: groups.flags & LegFlags::SHOULDER_FORWARD != 0,
            has_shoulder_backward: groups.flags & LegFlags::SHOULDER_BACKWARD != 0,
            bicycle_use_sidepath: groups.flags & LegFlags::BICYCLE_USE_SIDEPATH != 0,
            bicycle_dismount: groups.flags & LegFlags::BICYCLE_DISMOUNT != 0,
            max_length_cm: groups.max_length_cm,
            hgv: text(groups.hgv)?,
            hazmat_denied: groups.hazmat_denied,
            hov: text(groups.hov)?,
            is_indoor: groups.flags & LegFlags::INDOOR != 0,
            is_toll_cash_only: groups.flags & LegFlags::TOLL_CASH_ONLY != 0,
            lane_connectivity: groups
                .lane_connectivity
                .into_iter()
                .map(|entry| {
                    Some(crate::LaneConnectivity {
                        to_way_id: entry.to_way_id,
                        via_node_id: entry.via_node_id,
                        via_way_ids: entry.via_way_ids,
                        connectivity: string(entry.connectivity)?,
                    })
                })
                .collect::<Option<_>>()?,
        })
    }
}

/// The mode mask legs rebuild from the profile access bits: each atomic mode
/// whose profile admits the edge. Every profile's access test (`mask &
/// profile mask != 0`) gives the same answer on it as on the true mask when
/// `exact_mode_mask` holds; other edges store their mask as an exception.
/// `profile_access` holds the slot bits of `profiles`.
pub fn rebuilt_mode_mask(profiles: &crate::format::ProfileMap, profile_access: u16) -> u32 {
    [
        (MobilityProfile::Wheeled, MobilityMode::WHEELED),
        (MobilityProfile::Tracked, MobilityMode::TRACKED),
        (MobilityProfile::Emergency, MobilityMode::EMERGENCY),
        (MobilityProfile::OnFoot, MobilityMode::ON_FOOT),
        (MobilityProfile::Legged, MobilityMode::LEGGED),
        (MobilityProfile::Bicycle, MobilityMode::BICYCLE),
        (MobilityProfile::Truck, MobilityMode::TRUCK),
    ]
    .into_iter()
    .filter(|(profile, _)| profile_access & profiles.bit(*profile) != 0)
    .fold(0, |mask, (_, mode)| mask | mode)
}

pub fn exact_mode_mask(mask: u32) -> bool {
    // Format 3's slots number fewer profiles than format 2's, but rebuild
    // the same mask: `Default`'s bit is always `Wheeled`'s.
    let profiles = crate::format::ProfileMap::format_2(
        [crate::format::NO_COLUMN; crate::format::PROFILE_SLOTS],
        [0.0; crate::format::PROFILE_SLOTS],
    );
    let access = PROFILES
        .iter()
        .filter(|profile| mask & profile.mobility_mode_mask() != 0)
        .fold(0u16, |bits, profile| bits | profiles.bit(*profile));
    let rebuilt = rebuilt_mode_mask(&profiles, access);
    PROFILES.iter().all(|profile| {
        (mask & profile.mobility_mode_mask() != 0) == (rebuilt & profile.mobility_mode_mask() != 0)
    })
}

#[allow(deprecated)]
pub const PROFILES: [MobilityProfile; 6] = [
    MobilityProfile::Default,
    MobilityProfile::Wheeled,
    MobilityProfile::Tracked,
    MobilityProfile::Emergency,
    MobilityProfile::OnFoot,
    MobilityProfile::Legged,
];

/// Interns attribute classes and strings.
#[derive(Default)]
pub struct StringsAndClasses {
    pub classes: FxHashMap<ClassKey, u32>,
    /// Byte offsets into `class_bytes` (u64: format 3 stores them so; a
    /// format-2 build refuses pools past 4 GiB when it writes them).
    pub class_start: Vec<u64>,
    pub class_bytes: Vec<u8>,
    pub strings: FxHashMap<Arc<str>, u32>,
    /// Byte offsets into `string_bytes`, likewise.
    pub string_start: Vec<u64>,
    pub string_bytes: Vec<u8>,
    /// The [`LegAttrs`] revision the class records are written at; `None`
    /// for [`LEG_ATTRS_REVISION`]. Format 2 holds revision 1 records.
    pub leg_revision: Option<u32>,
}

impl StringsAndClasses {
    pub fn string(&mut self, value: &str) -> u32 {
        if let Some(id) = self.strings.get(value) {
            return *id;
        }
        if self.string_start.is_empty() {
            self.string_start.push(0);
        }
        let id = (self.string_start.len() - 1) as u32;
        self.string_bytes.extend_from_slice(value.as_bytes());
        self.string_start.push(self.string_bytes.len() as u64);
        self.strings.insert(Arc::from(value), id);
        id
    }

    pub fn optional_string(&mut self, value: Option<&str>) -> u64 {
        value.map_or(0, |value| u64::from(self.string(value)) + 1)
    }

    /// Encodes a class as `[varint correlation length][correlation part]
    /// [leg part]`; `info` is what `key.leg` encodes.
    pub fn class(
        &mut self,
        key: ClassKey,
        info: SharedEdgeInfo,
    ) -> Result<u32, RoutingPackageError> {
        if let Some(id) = self.classes.get(&key) {
            return Ok(*id);
        }
        if self.class_start.is_empty() {
            self.class_start.push(0);
        }
        let attrs = &key.attrs;
        let mut bytes = vec![attrs.road_type, attrs.flags];
        put_varint(
            &mut bytes,
            attrs.layer.map_or(0, |layer| zigzag(i64::from(layer)) + 1),
        );
        for value in [&attrs.level, &attrs.name, &attrs.ref_name] {
            let id = self.optional_string(value.as_deref());
            put_varint(&mut bytes, id);
        }
        put_varint(&mut bytes, attrs.route_refs.len() as u64);
        for route_ref in &attrs.route_refs.clone() {
            let id = self.string(route_ref);
            put_varint(&mut bytes, u64::from(id));
        }
        let id = (self.class_start.len() - 1) as u32;
        put_varint(&mut self.class_bytes, bytes.len() as u64);
        self.class_bytes.extend_from_slice(&bytes);
        // The leg part with its strings interned.
        let attrs = LegAttrs::from_info(info, &mut |value| self.string(value));
        let encode = || {
            let mut bytes = crate::codec::to_vec(&attrs).ok()?;
            if let Some(revision) = self.leg_revision {
                // An older revision's record is a prefix of this one's.
                let fields = *LEG_ATTRS_FIELDS.get(revision as usize)?;
                let (_, rest) =
                    crate::codec::take_struct_prefix::<LegAttrs>(&bytes, fields).ok()?;
                bytes.truncate(bytes.len() - rest.len());
            }
            Some(bytes)
        };
        let leg = encode().ok_or_else(|| {
            RoutingPackageError::Unsupported("a shared info could not be encoded for legs".into())
        })?;
        self.class_bytes.extend_from_slice(&leg);
        self.class_start.push(self.class_bytes.len() as u64);
        self.classes.insert(key, id);
        Ok(id)
    }
}

/// What leg records share across calls: the attribute classes decoded so far,
/// and the last record's target.
#[derive(Default)]
pub struct LegClassCache {
    /// By class and legal reason, which edges of a class can differ in.
    classes: FxHashMap<(u32, u8), Arc<SharedEdgeInfo>>,
    /// Scratch for a record's shape.
    shape: Vec<GeoPoint>,
    /// The last record's target: the next edge of a path starts there.
    target: Option<(u32, RoadNode)>,
}

impl LegClassCache {
    /// The number of classes decoded so far.
    pub fn len(&self) -> usize {
        self.classes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.classes.is_empty()
    }

    /// Forgets every decoded class (a long scan bounds its memory so).
    pub fn clear(&mut self) {
        self.classes.clear();
    }
}

/// Whether each attribute class is an access barrier
/// ([`RequestView::is_access_barrier`]), by class id.
#[derive(Default)]
pub struct AccessBarrierClasses(FxHashMap<u32, bool>);

/// One correlation candidate: what the correlator's first checks read
/// (access, component, layer, level, polyline in travel direction).
/// `RequestView::correlation_record` builds the full record for candidates
/// that pass them.
pub struct CorrelationEdge {
    edge: u32,
    pub edge_id: u64,
    pub accessible: bool,
    pub component_size: Option<usize>,
    pub layer: Option<i16>,
    pub level: Option<Arc<str>>,
    pub geometry: Vec<GeoPoint>,
}

impl CorrelationEdge {
    /// The candidate's compact edge.
    pub fn edge(&self) -> u32 {
        self.edge
    }
}

/// Borrowed request sections.
pub struct RequestView<'g> {
    graph: Sections<'g>,
    grid: RequestGrid<'g>,
    node_base: i64,
    shared_base: u64,
    /// Node `i` has id `i` (format 3): no node id sections.
    node_ids_implied: bool,
    default_component: u32,
    component_sizes: &'g [u32],
    entries: &'g [u32],
    node_id_delta: &'g [u32],
    node_id_wide: &'g [i64],
    component_exceptions: &'g [u32],
    shared_id_gaps: &'g [u64],
    shared_attr_class: &'g [u32],
    class_start: ByteOffsets<'g>,
    class_bytes: &'g [u8],
    opposing_edge: &'g [u32],
    opposing_value: &'g [u32],
    leg_opposing_edge: &'g [u32],
    leg_opposing_value: &'g [u32],
    roundabout_exits: &'g [u32],
    mode_mask_exceptions: &'g [u32],
    tier_exceptions: &'g [u32],
    /// [`LEG_ATTRS_REVISION`] of the package's class records; 0 for format 2.
    leg_attrs_revision: u32,
}

impl PackageFile {
    /// Faults the whole package into memory, so the first requests do not
    /// pay a page fault per touched page (adjacency, costs, shapes).
    /// Returns the bytes touched. Call it from a background thread after
    /// opening; it is safe to route concurrently.
    pub fn prefetch_pages(&self) -> usize {
        let bytes = self.storage.bytes();
        // A read-ahead hint where the platform has one (`madvise`); the loop
        // below touches every page either way.
        #[cfg(unix)]
        if let crate::format::Storage::Mapped(map) = &self.storage {
            let _ = map.advise(memmap2::Advice::WillNeed);
        }
        let mut checksum = 0u8;
        for at in (0..bytes.len()).step_by(4096) {
            // SAFETY: `at` is in bounds; a volatile read keeps the touch.
            checksum ^= unsafe { std::ptr::read_volatile(bytes.as_ptr().add(at)) };
        }
        std::hint::black_box(checksum);
        bytes.len()
    }

    /// The node and shared-info id bases: format 2's `RequestMeta`, or
    /// format 3's implied ids (node `i` has id `i`, shared info `i` id `i +
    /// 1`). `None` for a format-2 package without request metadata.
    fn id_bases(&self) -> Option<(i64, u64)> {
        if self.format_version >= 3 {
            return Some((0, 1));
        }
        let meta = self.slice::<u64>(Section::RequestMeta);
        if meta.first() != Some(&REQUEST_LAYOUT) || meta.len() < META_LEN {
            return None;
        }
        Some((meta[1] as i64, meta[2]))
    }

    /// The request grid: format 2's dense grid, format 3's lattice blocks.
    /// `None` when format 2's grid geometry is invalid or format 3 has no
    /// grid spacing.
    pub fn request_grid(&self) -> Option<RequestGrid<'_>> {
        if self.format_version >= 3 {
            return Some(RequestGrid::Lattice {
                spacing: self.params.request_grid_spacing?,
                blocks: self.slice::<[u64; 2]>(Section::GridBlocks).as_flattened(),
                cell_start: self.slice(Section::GridBlockCellStart),
            });
        }
        Some(RequestGrid::Dense {
            grid: Grid::from_section(self.slice::<f64>(Section::RequestGrid))?,
            cell_start: self.slice(Section::GridCellStart),
        })
    }

    /// The request sections.
    pub fn request_view(&self) -> Option<RequestView<'_>> {
        let (node_base, shared_base) = self.id_bases()?;
        Some(RequestView {
            graph: self.view(),
            grid: self.request_grid()?,
            node_base,
            shared_base,
            node_ids_implied: self.format_version >= 3,
            default_component: self.params.default_component,
            component_sizes: self.slice(Section::ComponentSizes),
            entries: self.slice(Section::GridEntries),
            node_id_delta: self.slice(Section::NodeIdDelta),
            node_id_wide: self.slice(Section::NodeIdWide),
            component_exceptions: self.slice(Section::ComponentExceptions),
            shared_id_gaps: self.slice(Section::SharedInfoIdGaps),
            shared_attr_class: self.slice(Section::SharedAttrClass),
            class_start: self.byte_offsets(Section::AttrClassStart, Section::AttrClassStart64),
            class_bytes: self.slice(Section::AttrClassBytes),
            opposing_edge: self.slice(Section::OpposingExceptionEdge),
            opposing_value: self.slice(Section::OpposingExceptionValue),
            leg_opposing_edge: self.slice(Section::LegOpposingExceptionEdge),
            leg_opposing_value: self.slice(Section::LegOpposingExceptionValue),
            roundabout_exits: self.slice(Section::NodeRoundaboutExits),
            mode_mask_exceptions: self.slice(Section::ModeMaskExceptions),
            tier_exceptions: self.slice(Section::TierExceptions),
            leg_attrs_revision: self.leg_attrs_revision,
        })
    }

    /// Validates the request sections against the header counts.
    pub fn validate_request_sections(&self) -> Result<(), RoutingPackageError> {
        let invalid = |message: &str| Err(RoutingPackageError::Invalid(message.to_string()));
        if self.id_bases().is_none() {
            return invalid("request metadata is missing or of another layout");
        }
        let c = self.counts;
        let Some(grid) = self.request_grid() else {
            return invalid("request grid is invalid");
        };
        let entries = self.slice::<u32>(Section::GridEntries);
        let grid_ok = match grid {
            RequestGrid::Dense { grid, cell_start } => {
                grid.rows
                    .checked_mul(grid.cols)
                    .and_then(|cells| cells.checked_add(1))
                    == Some(cell_start.len())
                    && cell_start.first() == Some(&0)
                    && ascending(cell_start)
                    && cell_start
                        .last()
                        .is_some_and(|last| *last as usize == entries.len())
            }
            RequestGrid::Lattice {
                blocks, cell_start, ..
            } => lattice_grid_ok(blocks, cell_start, entries.len()),
        };
        let class_start = self.byte_offsets(Section::AttrClassStart, Section::AttrClassStart64);
        let string_start = self.byte_offsets(Section::StringStart, Section::StringStart64);
        let class_count = class_start.len().saturating_sub(1) as u32;
        let string_count = string_start.len().saturating_sub(1) as u32;
        let opposing_edge = self.slice::<u32>(Section::OpposingExceptionEdge);
        let e = c.edge_count as u32;
        let exceptions = self.slice::<u32>(Section::ComponentExceptions);
        let gaps = self.slice::<u64>(Section::SharedInfoIdGaps);
        let shared_ids_ok = gaps.len().is_multiple_of(2)
            && gaps
                .as_chunks::<2>()
                .0
                .iter()
                .all(|pair| (pair[0] as usize) < c.shared_info_count)
            && gaps
                .as_chunks::<2>()
                .0
                .iter()
                .zip(gaps.as_chunks::<2>().0.iter().skip(1))
                .all(|(left, right)| left[0] < right[0] && left[1] < right[1]);
        // Format 3 implies the node ids.
        let stored_node_ids = if self.format_version >= 3 {
            0
        } else {
            c.node_count
        };
        let node_ids_ok = self.slice::<u32>(Section::NodeIdDelta).len()
            + self.slice::<i64>(Section::NodeIdWide).len()
            == stored_node_ids;
        if !shared_ids_ok
            || !node_ids_ok
            || !grid_ok
            || !all_of(entries, |edge| *edge < e)
            || !exceptions.len().is_multiple_of(2)
            || exceptions
                .as_chunks::<2>()
                .0
                .iter()
                .any(|pair| pair[0] as usize >= c.node_count)
            || exceptions
                .as_chunks::<2>()
                .0
                .iter()
                .zip(exceptions.as_chunks::<2>().0.iter().skip(1))
                .any(|(left, right)| left[0] >= right[0])
            || self.slice::<u32>(Section::SharedAttrClass).len() != c.shared_info_count
            || !all_of(self.slice::<u32>(Section::SharedAttrClass), |class| {
                *class < class_count
            })
            || !class_start.bound(self.slice::<u8>(Section::AttrClassBytes).len(), false)
            || !string_start.bound(self.slice::<u8>(Section::StringBytes).len(), false)
            || !all_of(self.slice::<u32>(Section::ConditionalPool), |id| {
                *id < string_count
            })
            || !sorted_exceptions_ok(
                opposing_edge,
                self.slice(Section::OpposingExceptionValue),
                c.edge_count,
            )
            || !sorted_exceptions_ok(
                self.slice(Section::LegOpposingExceptionEdge),
                self.slice(Section::LegOpposingExceptionValue),
                c.edge_count,
            )
            || !sorted_pairs_ok(self.slice(Section::NodeRoundaboutExits), c.node_count)
            || !sorted_pairs_ok(self.slice(Section::ComponentSizes), usize::MAX)
            || !sorted_pairs_ok(self.slice(Section::ModeMaskExceptions), c.edge_count)
            || !sorted_pairs_ok(self.slice(Section::TierExceptions), c.edge_count)
            || self
                .profile_masks(Section::NodeReachSaturated, Section::NodeReachSaturated16)
                .len()
                != c.node_count
        {
            return invalid("request sections are inconsistent");
        }
        Ok(())
    }
}

/// Exception lists: sorted, in-range edges with in-range (or none) values.
pub fn sorted_exceptions_ok(edges: &[u32], values: &[u32], edge_count: usize) -> bool {
    edges.len() == values.len()
        && edges.windows(2).all(|pair| pair[0] < pair[1])
        && edges.iter().all(|edge| (*edge as usize) < edge_count)
        && values
            .iter()
            .all(|value| *value == NONE_U32 || (*value as usize) < edge_count)
}

/// (key, value) pairs sorted by an in-range key. A `key_count` of
/// `usize::MAX` accepts every key: on 32-bit targets `u32::MAX as usize`
/// equals it, so `<` alone would reject a `u32::MAX` key there.
pub fn sorted_pairs_ok(pairs: &[u32], key_count: usize) -> bool {
    pairs.len().is_multiple_of(2)
        && pairs
            .as_chunks::<2>()
            .0
            .iter()
            .all(|pair| key_count == usize::MAX || (pair[0] as usize) < key_count)
        && pairs
            .as_chunks::<2>()
            .0
            .iter()
            .zip(pairs.as_chunks::<2>().0.iter().skip(1))
            .all(|(left, right)| left[0] < right[0])
}

/// The value of `key` in sorted (key, value) pairs.
pub fn pair_value(pairs: &[u32], key: u32) -> Option<u32> {
    let count = pairs.len() / 2;
    let (mut low, mut high) = (0, count);
    while low < high {
        let mid = (low + high) / 2;
        match pairs[mid * 2].cmp(&key) {
            std::cmp::Ordering::Less => low = mid + 1,
            std::cmp::Ordering::Greater => high = mid,
            std::cmp::Ordering::Equal => return Some(pairs[mid * 2 + 1]),
        }
    }
    None
}

impl RequestView<'_> {
    pub fn string(&self, id: u64) -> Option<Arc<str>> {
        let id = u32::try_from(id.checked_sub(1)?).ok()?;
        self.graph.string(id).map(Arc::from)
    }

    /// Shared info `shared`'s class, split into its correlation part and its
    /// leg part.
    pub fn class_parts(&self, shared: usize) -> Option<(&[u8], &[u8])> {
        let class = *self.shared_attr_class.get(shared)? as usize;
        let bytes = self.class_bytes.get(self.class_start.range(class)?)?;
        let mut at = 0;
        let correlation_len = usize::try_from(get_varint(bytes, &mut at)?).ok()?;
        let split = at.checked_add(correlation_len)?;
        Some((bytes.get(at..split)?, bytes.get(split..)?))
    }

    /// The number of attribute classes.
    pub fn attr_class_count(&self) -> usize {
        self.class_start.len().saturating_sub(1)
    }

    /// Attribute class `class`'s leg shared info, as
    /// [`Self::leg_shared_info`] reads it for a shared info of the class.
    pub fn class_leg_info(&self, class: usize) -> Option<SharedEdgeInfo> {
        let bytes = self.class_bytes.get(self.class_start.range(class)?)?;
        let mut at = 0;
        let correlation_len = usize::try_from(get_varint(bytes, &mut at)?).ok()?;
        let leg = bytes.get(at.checked_add(correlation_len)?..)?;
        decode_leg_attrs(leg, self.leg_attrs_revision)?
            .into_info(&|id| self.string(u64::from(id) + 1))
    }

    /// The full shared info legs report (without id, way id and geometry).
    pub fn leg_shared_info(&self, shared: usize) -> Option<SharedEdgeInfo> {
        let (_, leg) = self.class_parts(shared)?;
        decode_leg_attrs(leg, self.leg_attrs_revision)?
            .into_info(&|id| self.string(u64::from(id) + 1))
    }

    /// Fills `info` with shared info `shared`'s correlation attributes.
    ///
    /// The correlation part is append-only like the leg part (design section
    /// 5.3): its fields are read in order and any bytes after them, which a
    /// newer revision appends, are ignored. An unknown road type code reads
    /// as [`RoadType::Other`] and unknown flag bits are ignored.
    pub fn fill_attributes(&self, shared: usize, info: &mut SharedEdgeInfo) -> Option<()> {
        let (bytes, _) = self.class_parts(shared)?;
        let (&road_type, &flags) = (bytes.first()?, bytes.get(1)?);
        info.road_type = road_type_from_code(road_type);
        info.is_service_like = flags & ATTR_SERVICE_LIKE != 0;
        info.is_destination_only = flags & ATTR_DESTINATION_ONLY != 0;
        info.has_gate = flags & ATTR_GATE != 0;
        info.is_access_restricted = flags & ATTR_ACCESS_RESTRICTED != 0;
        info.is_ferry = flags & ATTR_FERRY != 0;
        let mut at = 2;
        let layer = get_varint(bytes, &mut at)?;
        info.layer = match layer {
            0 => None,
            value => Some(i16::try_from(unzigzag(value - 1)).ok()?),
        };
        info.level = self.string(get_varint(bytes, &mut at)?);
        info.name = self.string(get_varint(bytes, &mut at)?);
        info.ref_name = self.string(get_varint(bytes, &mut at)?);
        let count = get_varint(bytes, &mut at)?;
        info.route_refs = (0..count)
            .map(|_| {
                let id = get_varint(bytes, &mut at)?;
                self.string(id + 1).map(|value| value.to_string())
            })
            .collect::<Option<Vec<_>>>()?;
        Some(())
    }

    pub fn node_id(&self, node: u32) -> i64 {
        if self.node_ids_implied {
            return self.node_base + i64::from(node);
        }
        match self.node_id_delta.get(node as usize) {
            Some(delta) => self.node_base + i64::from(*delta),
            None => self.node_id_wide[node as usize],
        }
    }

    /// The road graph's component id for the node.
    pub fn component_id(&self, node: u32) -> Option<u32> {
        Some(pair_value(self.component_exceptions, node).unwrap_or(self.default_component))
            .filter(|component| *component != NONE_U32)
    }

    /// The node count of the node's component.
    pub fn component_size(&self, node: u32) -> Option<usize> {
        let component =
            pair_value(self.component_exceptions, node).unwrap_or(self.default_component);
        pair_value(self.component_sizes, component)
            .filter(|size| *size != NONE_U32)
            .map(|size| size as usize)
    }

    /// The compact edge with `edge_id`.
    pub fn edge_for_id(&self, edge_id: u64) -> Option<u32> {
        self.graph.edge_for_id(edge_id)
    }

    pub fn edge_target(&self, edge: u32) -> u32 {
        self.graph.edge_target(edge as usize)
    }

    pub fn edge_source(&self, edge: u32) -> u32 {
        self.graph.edge_source(edge as usize)
    }

    /// The `shared_edge_info_id` of shared info `shared`: shared infos are
    /// numbered in id order, so it is the base plus the index plus the ids
    /// skipped up to it.
    pub fn shared_info_id(&self, shared: usize) -> u64 {
        // The last gap entry at or before `shared`.
        let gaps = self.shared_id_gaps.len() / 2;
        let (mut low, mut high) = (0, gaps);
        while low < high {
            let mid = (low + high) / 2;
            if self.shared_id_gaps[mid * 2] as usize <= shared {
                low = mid + 1;
            } else {
                high = mid;
            }
        }
        let skipped = if low == 0 {
            0
        } else {
            self.shared_id_gaps[(low - 1) * 2 + 1]
        };
        self.shared_base + shared as u64 + skipped
    }

    /// The graph sections the view reads.
    pub fn sections(&self) -> &Sections<'_> {
        &self.graph
    }

    /// The opposing edge correlation reports (the road graph's pairing).
    pub fn opposing_edge(&self, edge: u32) -> Option<u32> {
        match self.opposing_edge.binary_search(&edge) {
            Ok(at) => Some(self.opposing_value[at]).filter(|value| *value != NONE_U32),
            Err(_) => package_opposing(&self.graph, edge),
        }
    }

    /// The edges whose correlation windows the envelope around `point`
    /// selects, in edge id order. `profile` only sets the records' mode
    /// mask, which the correlator reads for its access check.
    pub fn correlation_edges(
        &self,
        point: GeoPoint,
        max_distance_m: u32,
        profile: MobilityProfile,
    ) -> Vec<CorrelationEdge> {
        self.correlation_edges_sar(point, max_distance_m, profile, None)
    }

    /// [`Self::correlation_edges`] for a SAR request: an edge its relaxations
    /// open (`sar`) is accessible too. Without SAR an edge the profile may not
    /// legally use is not, so normal endpoints never snap onto the physical
    /// graph's SAR-only roads.
    pub fn correlation_edges_sar(
        &self,
        point: GeoPoint,
        max_distance_m: u32,
        profile: MobilityProfile,
        sar: Option<crate::sar::SarEdgeRelaxations>,
    ) -> Vec<CorrelationEdge> {
        let (min_lat, min_lng, max_lat, max_lng) =
            lat_lng_envelope_for_radius(point, max_distance_m);
        self.correlation_edges_within(min_lat, min_lng, max_lat, max_lng, profile, sar)
    }

    pub fn correlation_edges_in_envelope(
        &self,
        min_lat: f64,
        min_lng: f64,
        max_lat: f64,
        max_lng: f64,
        profile: MobilityProfile,
    ) -> Vec<CorrelationEdge> {
        self.correlation_edges_within(min_lat, min_lng, max_lat, max_lng, profile, None)
    }

    /// The grid entries of every cell that meets the box (degrees), sorted,
    /// without repeats: one edge per shared info whose shape meets one of
    /// those cells, before any shape is read. Every edge
    /// [`Self::edges_in_envelope`] or the correlation window selects for the
    /// box runs over an entry's shared info and starts at one of the entry's
    /// two end nodes.
    pub fn grid_entries_in(
        &self,
        min_lat: f64,
        min_lng: f64,
        max_lat: f64,
        max_lng: f64,
    ) -> Vec<u32> {
        let mut entries = Vec::new();
        self.grid.entries_in(
            min_lat,
            min_lng,
            max_lat,
            max_lng,
            self.entries,
            &mut entries,
        );
        entries.sort_unstable();
        entries.dedup();
        entries
    }

    /// The compact edges, in edge order, whose shape has a segment that
    /// meets the box (degrees, edges included): every directed edge over a
    /// shared info that does, found through the request grid without
    /// reading the rest of the package.
    pub fn edges_in_envelope(
        &self,
        min_lat: f64,
        min_lng: f64,
        max_lat: f64,
        max_lng: f64,
    ) -> Vec<u32> {
        let g = &self.graph;
        let entries = self.grid_entries_in(min_lat, min_lng, max_lat, max_lng);
        let meets = |a: GeoPoint, b: GeoPoint| {
            segment_meets_box(a, b, (min_lat, min_lng, max_lat, max_lng))
        };
        let mut shape = Vec::new();
        let mut selected = Vec::new();
        for entry in entries {
            let shared = g.edge_shared_info[entry as usize];
            g.edge_shape(entry, &mut shape);
            if !shape.windows(2).any(|window| meets(window[0], window[1]))
                && !(shape.len() == 1 && meets(shape[0], shape[0]))
            {
                continue;
            }
            // The shared info's every directed edge: those over it at its
            // end nodes.
            let (a, b) = g.edge_ends(entry as usize);
            let ends = if a == b { &[a][..] } else { &[a, b][..] };
            for node in ends {
                let node = *node as usize;
                selected.extend(
                    (g.first_out[node]..g.first_out[node + 1])
                        .filter(|edge| g.edge_shared_info[*edge as usize] == shared),
                );
            }
        }
        selected.sort_unstable();
        selected.dedup();
        selected
    }

    fn correlation_edges_within(
        &self,
        min_lat: f64,
        min_lng: f64,
        max_lat: f64,
        max_lng: f64,
        profile: MobilityProfile,
        sar: Option<crate::sar::SarEdgeRelaxations>,
    ) -> Vec<CorrelationEdge> {
        let g = &self.graph;
        let envelope = Envelope::new(min_lat, min_lng, max_lat, max_lng);
        let entries = self.grid_entries_in(min_lat, min_lng, max_lat, max_lng);
        // Every directed edge over each entry's shared info, tested on the
        // shared shape decoded once (in its stored direction). A directed
        // edge's windows are the shape's, swapped when it runs against it.
        let mut group = Vec::new();
        let mut shape = Vec::new();
        let mut shapes = Vec::<Vec<GeoPoint>>::new();
        let mut selected = Vec::new(); // (edge id, edge, shape slot)
        for entry in entries {
            let shared = g.edge_shared_info[entry as usize];
            let (a, b) = g.edge_ends(entry as usize);
            let ends = if a == b { &[a][..] } else { &[a, b][..] };
            group.clear();
            for node in ends {
                let node = *node as usize;
                group.extend(
                    (g.first_out[node]..g.first_out[node + 1])
                        .filter(|edge| g.edge_shared_info[*edge as usize] == shared),
                );
            }
            g.edge_shape(entry, &mut shape);
            if g.edge_flags(entry as usize) & EDGE_FLAG_SHAPE_REVERSED != 0 {
                shape.reverse();
            }
            let mut slot = None;
            for edge in &group {
                let reversed = g.edge_flags(*edge as usize) & EDGE_FLAG_SHAPE_REVERSED != 0;
                let hit = shape.windows(2).any(|window| {
                    if reversed {
                        envelope.selects(window[1], window[0])
                    } else {
                        envelope.selects(window[0], window[1])
                    }
                });
                if !hit {
                    continue;
                }
                let slot = *slot.get_or_insert_with(|| {
                    shapes.push(shape.clone());
                    shapes.len() - 1
                });
                selected.push((g.edge_id(*edge as usize), *edge, slot));
            }
        }
        // An edge reached from two entries (a representative and an extra
        // entry of the same shared info) is listed once.
        selected.sort_unstable_by_key(|(edge_id, _, _)| *edge_id);
        selected.dedup_by_key(|(edge_id, _, _)| *edge_id);
        let bit = g.profile_bit(profile);
        let mut candidates = Vec::with_capacity(selected.len());
        for (edge_id, edge, slot) in selected {
            let mut geometry = shapes[slot].clone();
            if g.edge_flags(edge as usize) & EDGE_FLAG_SHAPE_REVERSED != 0 {
                geometry.reverse();
            }
            let shared = g.edge_shared_info[edge as usize] as usize;
            let (layer, level) = self.layer_and_level(shared).unwrap_or_default();
            candidates.push(CorrelationEdge {
                edge,
                edge_id,
                accessible: edge_accessible(g, edge, bit, sar.as_ref()),
                component_size: self.component_size(g.edge_source(edge as usize)),
                layer,
                level,
                geometry,
            });
        }
        candidates
    }

    /// The full record of a correlation candidate (for those that pass the
    /// access and distance checks) and its opposing edge id. `profile` only
    /// sets the record's mode mask, which the correlator's access check reads.
    pub fn correlation_record(
        &self,
        candidate: CorrelationEdge,
        profile: MobilityProfile,
    ) -> Option<(GraphViewEdge, Option<u64>)> {
        let g = &self.graph;
        let edge = candidate.edge;
        let index = edge as usize;
        let shared = g.edge_shared_info[index] as usize;
        let (source, target) = g.edge_ends(index);
        let shared_edge_info_id = self.shared_info_id(shared);
        let mut info = SharedEdgeInfo {
            legal_reason: g.legal_reason(shared).0,
            ..Default::default()
        };
        self.fill_attributes(shared, &mut info)?;
        // Correlation reads node ids only (positions come from the shape).
        let node = |node: u32| RoadNode {
            id: self.node_id(node),
            ..Default::default()
        };
        let heading = g.heading_start[index];
        let record = GraphViewEdge {
            edge: RoadEdge {
                edge_id: candidate.edge_id,
                shared_edge_info_id,
                distance_m: g.edge_length[index],
                mobility_mode_mask: if candidate.accessible {
                    profile.mobility_mode_mask()
                } else {
                    0
                },
                // The shape above is already in travel direction.
                traversal_direction: TraversalDirection::Forward,
                start_heading_deg: (heading != NO_HEADING).then_some(heading),
                ..Default::default()
            },
            source: node(source),
            target: node(target),
            source_index: source,
            target_index: target,
            raw_edge_index: index,
            shared_info: Arc::new(info),
            osm_way_id: g.si_way.get(shared),
            geometry: candidate.geometry,
            elevation: g.edge_elevation(index),
        };
        let opposing = self
            .opposing_edge(edge)
            .map(|opposing| g.edge_id(opposing as usize));
        Some((record, opposing))
    }

    /// Shared info `shared`'s layer and level (the start of its class).
    pub fn layer_and_level(&self, shared: usize) -> Option<(Option<i16>, Option<Arc<str>>)> {
        let (bytes, _) = self.class_parts(shared)?;
        let mut at = 2;
        let layer = match get_varint(bytes, &mut at)? {
            0 => None,
            value => Some(i16::try_from(unzigzag(value - 1)).ok()?),
        };
        let level = self.string(get_varint(bytes, &mut at)?);
        Some((layer, level))
    }

    /// Whether a straight line across open ground may not cross `edge`
    /// (FEAT-X2a): a motorway or motorway link, or a trunk road tagged
    /// `motorroad=yes`, at ground level (neither a bridge nor a tunnel). Read
    /// from the attribute class, each class decoded once across calls sharing
    /// `classes`; only motorway-class roads (motorways and trunks) are decoded.
    pub fn is_access_barrier(&self, edge: u32, classes: &mut AccessBarrierClasses) -> bool {
        let Some(&shared) = self.graph.edge_shared_info.get(edge as usize) else {
            return false;
        };
        let shared = shared as usize;
        let Some(&class) = self.shared_attr_class.get(shared) else {
            return false;
        };
        if let Some(&barrier) = classes.0.get(&class) {
            return barrier;
        }
        let motorway_class = self
            .class_parts(shared)
            .and_then(|(correlation, _)| correlation.first().copied())
            .is_some_and(|code| road_type_from_code(code) == RoadType::Motorway);
        let barrier = motorway_class
            && self.leg_shared_info(shared).is_some_and(|info| {
                let motorway = info
                    .highway
                    .as_deref()
                    .is_some_and(|highway| highway.starts_with("motorway"));
                (motorway || info.is_motorroad) && !info.is_bridge && !info.is_tunnel
            });
        classes.0.insert(class, barrier);
        barrier
    }

    /// The road graph's edge record of `edge` as a route leg reads it: the
    /// edge's own fields, its nodes, and the full shared info and its
    /// polyline. Fields no leg, costing or guidance code reads keep their
    /// defaults.
    pub fn leg_record(&self, edge: u32) -> Option<GraphViewEdge> {
        self.leg_record_cached(edge, &mut LegClassCache::default())
    }

    /// `leg_record`, decoding each attribute class once across calls sharing
    /// `classes`.
    pub fn leg_record_cached(
        &self,
        edge: u32,
        classes: &mut LegClassCache,
    ) -> Option<GraphViewEdge> {
        let g = &self.graph;
        let index = edge as usize;
        if index >= g.edge_count {
            return None;
        }
        let shared = g.edge_shared_info[index] as usize;
        let (source, target) = g.edge_ends(index);
        let reversed = g.edge_flags(index) & EDGE_FLAG_SHAPE_REVERSED != 0;
        let class = *self.shared_attr_class.get(shared)?;
        let legal_reason = g.legal_reason(shared).0;
        let info = match classes.classes.entry((class, legal_reason)) {
            Entry::Occupied(decoded) => Arc::clone(decoded.get()),
            Entry::Vacant(place) => {
                let mut info = self.leg_shared_info(shared)?;
                info.legal_reason = legal_reason;
                Arc::clone(place.insert(Arc::new(info)))
            }
        };
        // The shared shape in its stored direction.
        let (shape_from, shape_to) = if reversed {
            (target, source)
        } else {
            (source, target)
        };
        g.shared_shape(shared as u32, shape_from, shape_to, &mut classes.shape);
        let node = |node: u32| {
            if let Some((last, record)) = &classes.target
                && *last == node
            {
                return record.clone();
            }
            let (lat, lng) = g.node_lat_lng(node);
            RoadNode {
                id: self.node_id(node),
                lat,
                lng,
                roundabout_exit_count: pair_value(self.roundabout_exits, node)
                    .and_then(|count| u16::try_from(count).ok())
                    .unwrap_or(0),
                ..Default::default()
            }
        };
        let (source_node, target_node) = (node(source), node(target));
        classes.target = Some((target, target_node.clone()));
        let heading = |value: u16| (value != NO_HEADING).then_some(value);
        let opposing = match self.leg_opposing_edge.binary_search(&edge) {
            Ok(at) => Some(self.leg_opposing_value[at]).filter(|value| *value != NONE_U32),
            Err(_) => package_opposing(g, edge),
        };
        let inferred = g.edge_inferred_speed(index);
        let mobility_mode_mask = pair_value(self.mode_mask_exceptions, edge)
            .unwrap_or_else(|| rebuilt_mode_mask(g.profiles, g.edge_access(index).profiles()));
        let hierarchy_tier = match pair_value(self.tier_exceptions, edge) {
            Some(code) => tier_from_code(code),
            None => info.hierarchy_tier,
        };
        Some(GraphViewEdge {
            edge: RoadEdge {
                edge_id: g.edge_id(index),
                shared_edge_info_id: self.shared_info_id(shared),
                distance_m: g.edge_length[index],
                mobility_mode_mask,
                traversal_direction: if reversed {
                    TraversalDirection::Backward
                } else {
                    TraversalDirection::Forward
                },
                start_heading_deg: heading(g.heading_start[index]),
                end_heading_deg: heading(g.heading_end(index)),
                inferred_speed_kph: (inferred != 0).then(|| inferred - 1),
                opposing_edge_id: opposing.map(|opposing| g.edge_id(opposing as usize)),
                hierarchy_tier,
                end_control: crate::format::junction::control(g.junction(index)),
                end_minor_approach: crate::format::junction::minor_approach(g.junction(index)),
                ..Default::default()
            },
            source: source_node,
            target: target_node,
            source_index: source,
            target_index: target,
            raw_edge_index: index,
            shared_info: info,
            osm_way_id: g.si_way.get(shared),
            geometry: classes.shape.clone(),
            elevation: g.edge_elevation(index),
        })
    }

    /// The road node of `node`: id, position and roundabout exits (as legs
    /// read it) plus its component.
    pub fn road_node(&self, node: u32) -> RoadNode {
        let (lat, lng) = self.graph.node_lat_lng(node);
        RoadNode {
            id: self.node_id(node),
            lat,
            lng,
            component_id: self.component_id(node),
            roundabout_exit_count: pair_value(self.roundabout_exits, node)
                .and_then(|count| u16::try_from(count).ok())
                .unwrap_or(0),
            ..Default::default()
        }
    }

    /// Edges leaving (or entering) the source node of `edge` whose shared
    /// info is not excluded: the junction counts of route legs.
    pub fn junction_edge_count(
        &self,
        edge: u32,
        excluded_shared_info_ids: &[u64],
        outgoing: bool,
    ) -> usize {
        let node = self.graph.edge_source(edge as usize);
        self.node_edge_count(node, excluded_shared_info_ids, outgoing)
    }

    /// Edges leaving (or entering) `node` whose shared info is not excluded.
    pub fn node_edge_count(
        &self,
        node: u32,
        excluded_shared_info_ids: &[u64],
        outgoing: bool,
    ) -> usize {
        let g = &self.graph;
        let node = node as usize;
        let count = |candidate: u32| {
            let shared = g.edge_shared_info[candidate as usize] as usize;
            !excluded_shared_info_ids.contains(&self.shared_info_id(shared))
        };
        if outgoing {
            (g.first_out[node]..g.first_out[node + 1])
                .filter(|candidate| count(*candidate))
                .count()
        } else {
            g.in_edges(node)
                .filter(|(candidate, _)| count(*candidate))
                .count()
        }
    }
}

/// Open-addressing set of u32 keys for the small, bounded sets of a reach
/// count (at most a few dozen keys), cleared in time proportional to its use.
pub struct SmallSet {
    slots: Vec<u32>,
    used: Vec<u32>,
}

impl SmallSet {
    pub fn new(capacity: usize) -> Self {
        Self {
            slots: vec![NONE_U32; (capacity * 2).next_power_of_two().max(16)],
            used: Vec::with_capacity(capacity),
        }
    }

    /// Inserts `key`; false when it was present.
    pub fn insert(&mut self, key: u32) -> bool {
        if (self.used.len() + 1) * 2 > self.slots.len() {
            let keys = self
                .used
                .drain(..)
                .map(|at| self.slots[at as usize])
                .collect::<Vec<_>>();
            self.slots = vec![NONE_U32; self.slots.len() * 2];
            for old in keys {
                self.insert(old);
            }
        }
        let mask = self.slots.len() - 1;
        let mut at = (key.wrapping_mul(0x9E37_79B1) as usize) & mask;
        loop {
            match self.slots[at] {
                NONE_U32 => {
                    self.slots[at] = key;
                    self.used.push(at as u32);
                    return true;
                }
                existing if existing == key => return false,
                _ => at = (at + 1) & mask,
            }
        }
    }

    // An `is_empty` would be new public API with no caller; not worth adding
    // just for the lint.
    #[allow(clippy::len_without_is_empty)]
    pub fn len(&self) -> usize {
        self.used.len()
    }

    pub fn clear(&mut self) {
        for at in self.used.drain(..) {
            self.slots[at as usize] = NONE_U32;
        }
    }
}

/// The correlator's reach metric (`PackageFile::reach_edge_count`) for
/// the many candidates of one request: the same breadth-first count, with
/// hashed visited sets and a memo per start node, since candidates share
/// nodes. The count is min(reachable, cap), so it depends only on the start.
pub struct ReachCounter<'g> {
    graph: Sections<'g>,
    bit: u16,
    /// A SAR request's R1 and R2: the edges they open count too.
    sar: Option<crate::sar::SarEdgeRelaxations>,
    cap: usize,
    memo: FxHashMap<(u32, bool), usize>,
    /// `NodeReachSaturated` when it answers for `cap`, else empty.
    saturated: ProfileMasks<'g>,
    edges: SmallSet,
    nodes: SmallSet,
    queue: Vec<u32>,
}

impl<'g> ReachCounter<'g> {
    pub fn new(graph: &'g PackageFile, profile: MobilityProfile, cap: usize) -> Self {
        let saturated = if graph.params().reach_cap == cap as u64 {
            graph.profile_masks(Section::NodeReachSaturated, Section::NodeReachSaturated16)
        } else {
            ProfileMasks::Narrow(&[])
        };
        Self {
            graph: graph.view(),
            bit: graph.profile_bit(profile),
            sar: None,
            cap,
            memo: FxHashMap::default(),
            saturated,
            edges: SmallSet::new(cap),
            nodes: SmallSet::new(cap + 1),
            queue: Vec::with_capacity(cap + 1),
        }
    }

    /// This counter for a SAR request: the edges `sar` opens count too.
    pub fn with_sar(mut self, sar: Option<crate::sar::SarEdgeRelaxations>) -> Self {
        self.sar = sar;
        self
    }

    /// Distinct edges admitting the profile reachable forward from the end of
    /// compact edge `edge` (or backward from its start), capped at `cap`.
    pub fn count(&mut self, edge: usize, outgoing: bool) -> Option<usize> {
        let g = self.graph;
        if edge >= g.edge_count {
            return None;
        }
        let start = if outgoing {
            g.edge_target(edge)
        } else {
            g.edge_source(edge)
        };
        self.count_from_node(start, outgoing)
    }

    /// Distinct edges admitting the profile reachable forward (or backward)
    /// from compact node `start`, capped at `cap`.
    pub fn count_from_node(&mut self, start: u32, outgoing: bool) -> Option<usize> {
        if self.cap == 0 {
            return Some(0);
        }
        let g = self.graph;
        if start as usize >= g.node_count {
            return None;
        }
        if (start as usize) < self.saturated.len()
            && self.saturated.get(start as usize) & self.bit != 0
        {
            return Some(self.cap);
        }
        if let Some(count) = self.memo.get(&(start, outgoing)) {
            return Some(*count);
        }
        self.edges.clear();
        self.nodes.clear();
        self.queue.clear();
        self.queue.push(start);
        self.nodes.insert(start);
        let mut cursor = 0;
        let count = 'search: loop {
            let Some(node) = self.queue.get(cursor).copied() else {
                break self.edges.len();
            };
            cursor += 1;
            let node = node as usize;
            let (incoming, out) = if outgoing {
                (None, g.first_out[node]..g.first_out[node + 1])
            } else {
                (Some(g.in_edges(node)), 0..0)
            };
            for candidate in incoming
                .into_iter()
                .flatten()
                .map(|(edge, _)| edge)
                .chain(out)
            {
                if !edge_accessible(&g, candidate, self.bit, self.sar.as_ref())
                    || !self.edges.insert(candidate)
                {
                    continue;
                }
                if self.edges.len() >= self.cap {
                    break 'search self.edges.len();
                }
                let next = if outgoing {
                    g.edge_target(candidate as usize)
                } else {
                    g.edge_source(candidate as usize)
                };
                if self.nodes.insert(next) {
                    self.queue.push(next);
                }
            }
        };
        self.memo.insert((start, outgoing), count);
        Some(count)
    }
}

/// Whether compact `edge` admits the profile with `bit`, or a SAR request's
/// relaxations open it.
#[inline]
fn edge_accessible(
    g: &Sections<'_>,
    edge: u32,
    bit: u16,
    sar: Option<&crate::sar::SarEdgeRelaxations>,
) -> bool {
    g.edge_access(edge as usize).profiles() & bit != 0
        || sar.is_some_and(|sar| {
            let shared = g.edge_shared_info[edge as usize] as usize;
            sar.factor(crate::sar::SarEdgeFacts::from_cost_classes(
                g.edge_access(edge as usize).sar(),
                g.legal_reason(shared),
                g.si_cost_classes[g.cost_tuple(shared)],
            ))
            .is_some()
        })
}

#[cfg(test)]
mod tests {
    use super::{RequestGrid, lattice_grid_ok, sorted_pairs_ok};
    use crate::format::{GRID_BLOCK_CELLS, GRID_BLOCK_STARTS, grid_block_key, lattice_cell};

    /// A lattice grid with entry `n` in the `n`th of `cells` (lattice
    /// (row, col)), built as the compiler builds it.
    fn lattice(cells: &[(i32, i32)]) -> (Vec<u64>, Vec<u32>, Vec<u32>) {
        let side = GRID_BLOCK_CELLS as i32;
        let mut pairs = cells
            .iter()
            .enumerate()
            .map(|(entry, (i, j))| {
                (
                    grid_block_key(i.div_euclid(side), j.div_euclid(side)),
                    (i.rem_euclid(side) * side + j.rem_euclid(side)) as usize,
                    entry as u32,
                )
            })
            .collect::<Vec<_>>();
        pairs.sort_unstable();
        let (mut blocks, mut starts) = (Vec::new(), Vec::new());
        let mut at = 0;
        while at < pairs.len() {
            let (key, base) = (pairs[at].0, at);
            let mut counts = [0u32; GRID_BLOCK_STARTS];
            while at < pairs.len() && pairs[at].0 == key {
                counts[pairs[at].1 + 1] += 1;
                at += 1;
            }
            for cell in 0..GRID_BLOCK_STARTS - 1 {
                counts[cell + 1] += counts[cell];
            }
            blocks.extend([key, base as u64]);
            starts.extend_from_slice(&counts);
        }
        let entries = pairs.into_iter().map(|pair| pair.2).collect();
        (blocks, starts, entries)
    }

    #[test]
    fn the_lattice_grid_finds_the_cells_of_a_box_across_blocks_and_signs() {
        let spacing = 1_440; // 300 cells a degree
        // Cells around the corner of four blocks at (-1°, -1°) and around
        // the equator and the antimeridian's neighbour, two entries in one.
        let cells = [
            (-301, -301),
            (-300, -300),
            (-300, -301),
            (-301, -300),
            (-1, 0),
            (0, -1),
            (0, 0),
            (0, 0),
            (63, 63),
            (64, 64),
            (-54_000, 53_999),
        ];
        let (blocks, starts, entries) = lattice(&cells);
        assert!(lattice_grid_ok(&blocks, &starts, entries.len()));
        let grid = RequestGrid::Lattice {
            spacing: [spacing; 2],
            blocks: &blocks,
            cell_start: &starts,
        };
        let found = |lat: (f64, f64), lng: (f64, f64)| {
            let mut out = Vec::new();
            grid.entries_in(lat.0, lng.0, lat.1, lng.1, &entries, &mut out);
            out.sort_unstable();
            let mut expected = cells
                .iter()
                .enumerate()
                .filter(|(_, (i, j))| {
                    (lattice_cell(lat.0, spacing)..=lattice_cell(lat.1, spacing)).contains(i)
                        && (lattice_cell(lng.0, spacing)..=lattice_cell(lng.1, spacing)).contains(j)
                })
                .map(|(entry, _)| entry as u32)
                .collect::<Vec<_>>();
            expected.sort_unstable();
            assert_eq!(out, expected, "{lat:?} {lng:?}");
            out.len()
        };
        assert_eq!(found((-1.001, -0.999), (-1.001, -0.999)), 4);
        assert_eq!(found((-1.001, -1.0005), (-1.001, -0.999)), 2);
        assert_eq!(found((-0.001, 0.001), (-0.001, 0.001)), 4);
        assert_eq!(found((0.0, 0.0), (0.0, 0.0)), 2);
        assert_eq!(found((0.2, 0.22), (0.2, 0.22)), 2);
        assert_eq!(found((-180.0, 180.0), (-180.0, 180.0)), cells.len());
        assert_eq!(found((10.0, 11.0), (10.0, 11.0)), 0);
        assert_eq!(found((-180.0, -179.99), (179.99, 180.0)), 1);
    }

    #[test]
    fn the_lattice_grid_check_refuses_broken_blocks() {
        let (blocks, starts, entries) = lattice(&[(0, 0), (64, 0), (0, 64)]);
        assert_eq!(blocks.len(), 6);
        assert!(lattice_grid_ok(&blocks, &starts, entries.len()));
        assert!(lattice_grid_ok(&[], &[], 0));
        assert!(!lattice_grid_ok(&[], &[], 1));
        let mut swapped = blocks.clone();
        swapped.swap(0, 2);
        assert!(!lattice_grid_ok(&swapped, &starts, entries.len()));
        let mut repeated = blocks.clone();
        repeated[2] = repeated[0];
        assert!(!lattice_grid_ok(&repeated, &starts, entries.len()));
        let mut gap = blocks.clone();
        gap[3] += 1;
        assert!(!lattice_grid_ok(&gap, &starts, entries.len()));
        assert!(!lattice_grid_ok(&blocks[..5], &starts, entries.len()));
        assert!(!lattice_grid_ok(&blocks, &starts[1..], entries.len()));
        assert!(!lattice_grid_ok(&blocks, &starts, entries.len() + 1));
        let mut falling = starts.clone();
        falling[5] = 9;
        assert!(!lattice_grid_ok(&blocks, &falling, entries.len()));
    }

    #[test]
    fn sorted_pairs_ok_accepts_every_key_without_a_bound() {
        // `ComponentSizes` is checked with `usize::MAX`; a `u32::MAX` key must
        // pass on 32-bit targets too, where it equals `usize::MAX`.
        assert!(sorted_pairs_ok(&[0, 7, u32::MAX, 3], usize::MAX));
    }

    #[test]
    fn sorted_pairs_ok_checks_bounds_order_and_pairing() {
        assert!(sorted_pairs_ok(&[1, 0, 4, 0], 5));
        assert!(!sorted_pairs_ok(&[1, 0, 5, 0], 5));
        assert!(!sorted_pairs_ok(&[4, 0, 1, 0], 5));
        assert!(!sorted_pairs_ok(&[1, 0, 1, 0], 5));
        assert!(!sorted_pairs_ok(&[1, 0, 2], 5));
    }

    mod leg_attrs {
        use super::super::{LEG_ATTRS_FIELDS, LEG_ATTRS_REVISION, LegAttrs, decode_leg_attrs};
        use crate::{DirectionalAccess, RoadHierarchyTier, RoadType, SharedEdgeInfo};

        fn sample() -> LegAttrs {
            let info = SharedEdgeInfo {
                road_type: RoadType::Secondary,
                directional_access: DirectionalAccess::Forward,
                name: Some("Boulevard".into()),
                maxspeed_kph: Some(50.0),
                hierarchy_tier: Some(RoadHierarchyTier::Arterial),
                is_toll: true,
                is_access_restricted: true,
                ..SharedEdgeInfo::default()
            };
            LegAttrs::from_info(info, &mut |_| 7)
        }

        fn encode(attrs: &LegAttrs) -> Vec<u8> {
            crate::codec::to_vec(attrs).unwrap()
        }

        #[test]
        fn the_field_table_counts_every_field() {
            let fields = serde_json::to_value(LegAttrs::default()).unwrap();
            assert_eq!(
                fields.as_object().unwrap().len(),
                LEG_ATTRS_FIELDS[LEG_ATTRS_REVISION as usize],
                "a field was added to LegAttrs: append it, raise LEG_ATTRS_REVISION and \
                 add the revision's field count (and the design's field table)"
            );
            assert!(LEG_ATTRS_FIELDS.windows(2).all(|pair| pair[0] < pair[1]));
        }

        /// Revision 2's field at its default (no group values) is one byte.
        const REVISION_2_DEFAULT_BYTES: usize = 1;

        /// `attrs` as revision 1 wrote it: without revision 2's fields,
        /// which must be at their defaults.
        fn revision_1_record(attrs: &LegAttrs) -> Vec<u8> {
            let mut bytes = encode(attrs);
            let cut = bytes.len() - REVISION_2_DEFAULT_BYTES;
            assert!(bytes[cut..].iter().all(|byte| *byte == 0));
            bytes.truncate(cut);
            bytes
        }

        #[test]
        fn every_revision_reads_its_own_records_and_a_format_2_record() {
            let bytes = encode(&sample());
            let back = decode_leg_attrs(&bytes, LEG_ATTRS_REVISION).unwrap();
            assert_eq!(encode(&back), bytes);
            // A revision-1 or format-2 record reads with revision 2's fields
            // at their defaults.
            let old = revision_1_record(&sample());
            for revision in [0, 1] {
                let back = decode_leg_attrs(&old, revision).unwrap();
                assert_eq!(encode(&back), bytes);
                // A revision-2 record isn't a revision-1 one.
                assert!(decode_leg_attrs(&bytes, revision).is_none());
            }
        }

        /// Revision 2's fields survive the trip through a class record and
        /// back to a shared info.
        #[test]
        fn revision_2_fields_read_back() {
            use crate::{CycleLane, LaneConnectivity};
            let info = SharedEdgeInfo {
                bicycle_network: crate::BicycleNetwork::REGIONAL | crate::BicycleNetwork::MOUNTAIN,
                cycle_lane_forward: CycleLane::Track,
                cycle_lane_backward: CycleLane::Separate,
                has_shoulder_forward: true,
                has_shoulder_backward: false,
                bicycle_use_sidepath: true,
                bicycle_dismount: true,
                max_length_cm: Some(1200),
                hgv: Some("designated".into()),
                hazmat_denied: crate::Hazmat::WATER | crate::Hazmat::ADR_E,
                hov: Some("designated".into()),
                is_indoor: true,
                is_toll_cash_only: true,
                lane_connectivity: vec![LaneConnectivity {
                    to_way_id: 42,
                    via_node_id: Some(7),
                    via_way_ids: Vec::new(),
                    connectivity: "1:1|2:2,3".into(),
                }],
                ..SharedEdgeInfo::default()
            };
            let mut strings = Vec::<std::sync::Arc<str>>::new();
            let attrs = LegAttrs::from_info(info.clone(), &mut |value| {
                strings.push(value.into());
                strings.len() as u32 - 1
            });
            let back = decode_leg_attrs(&encode(&attrs), LEG_ATTRS_REVISION).unwrap();
            let back = back
                .into_info(&|id| strings.get(id as usize).cloned())
                .unwrap();
            assert_eq!(back, info);
        }

        /// A cycle lane code a newer compiler added reads as none, and flag
        /// bits this build doesn't know are ignored.
        #[test]
        fn unknown_flags_read_as_none() {
            let attrs = LegAttrs {
                groups: Some(super::super::LegGroupAttrs {
                    flags: 0b111 | (5 << 3) | (1 << 31),
                    ..Default::default()
                }),
                ..sample()
            };
            let back = decode_leg_attrs(&encode(&attrs), LEG_ATTRS_REVISION)
                .unwrap()
                .into_info(&|_| Some("x".into()))
                .unwrap();
            assert_eq!(back.cycle_lane_forward, crate::CycleLane::None);
            assert_eq!(back.cycle_lane_backward, crate::CycleLane::None);
            assert!(!back.has_shoulder_forward && !back.is_toll_cash_only);
        }

        /// Every variant of the enum fields reads back as itself: the
        /// fallback decoders number them as serde does.
        #[test]
        fn enum_fields_read_back_every_variant() {
            let roads = [
                RoadType::Motorway,
                RoadType::Primary,
                RoadType::Secondary,
                RoadType::Tertiary,
                RoadType::Residential,
                RoadType::Track,
                RoadType::Path,
                RoadType::Other,
            ];
            let access = [
                DirectionalAccess::Both,
                DirectionalAccess::Forward,
                DirectionalAccess::Backward,
                DirectionalAccess::Closed,
            ];
            let tiers = [
                None,
                Some(RoadHierarchyTier::Local),
                Some(RoadHierarchyTier::Collector),
                Some(RoadHierarchyTier::Arterial),
                Some(RoadHierarchyTier::Highway),
            ];
            for road_type in roads {
                let attrs = LegAttrs {
                    road_type,
                    ..sample()
                };
                let back = decode_leg_attrs(&encode(&attrs), LEG_ATTRS_REVISION).unwrap();
                assert_eq!(back.road_type, road_type);
            }
            for directional_access in access {
                let attrs = LegAttrs {
                    directional_access,
                    ..sample()
                };
                let back = decode_leg_attrs(&encode(&attrs), LEG_ATTRS_REVISION).unwrap();
                assert_eq!(back.directional_access, directional_access);
            }
            for hierarchy_tier in tiers {
                let attrs = LegAttrs {
                    hierarchy_tier,
                    ..sample()
                };
                let back = decode_leg_attrs(&encode(&attrs), LEG_ATTRS_REVISION).unwrap();
                assert_eq!(back.hierarchy_tier, hierarchy_tier);
            }
        }

        /// A code a newer compiler added reads as the fallback: `Other`, `Both`
        /// and no tier.
        #[test]
        fn unknown_enum_codes_read_as_their_fallback() {
            let mut bytes = encode(&sample());
            // road_type and directional_access are the first two fields, one
            // byte each.
            bytes[0] = 200;
            bytes[1] = 9;
            // The tier is where Arterial and Highway differ.
            let highway = encode(&LegAttrs {
                hierarchy_tier: Some(RoadHierarchyTier::Highway),
                ..sample()
            });
            let tier_at = (0..bytes.len())
                .find(|at| bytes[*at] != highway[*at] && *at > 1)
                .unwrap();
            bytes[tier_at] = 77;
            let back = decode_leg_attrs(&bytes, LEG_ATTRS_REVISION).unwrap();
            assert_eq!(back.road_type, RoadType::Other);
            assert_eq!(back.directional_access, DirectionalAccess::Both);
            assert_eq!(back.hierarchy_tier, None);
            assert_eq!(back.name, sample().name);
            assert!(back.is_access_restricted);
        }

        /// A newer revision's record has fields after ours: this build reads
        /// its own and skips the rest. Its own revision (and format 2) must
        /// end after the last field.
        #[test]
        fn a_newer_record_is_read_up_to_this_revision() {
            let bytes = encode(&sample());
            let mut newer = bytes.clone();
            newer.extend_from_slice(&[1, 42, 0, 3, b'a', b'b', b'c']);
            let back = decode_leg_attrs(&newer, LEG_ATTRS_REVISION + 1).unwrap();
            assert_eq!(encode(&back), bytes);
            let back = decode_leg_attrs(&newer, u32::MAX).unwrap();
            assert_eq!(encode(&back), bytes);
            assert!(decode_leg_attrs(&newer, LEG_ATTRS_REVISION).is_none());
            assert!(decode_leg_attrs(&newer, 0).is_none());
        }

        /// A record shorter than its revision's fields is corrupt, whatever
        /// the revision.
        #[test]
        fn a_short_record_is_invalid() {
            // With group values, so that no cut is a whole revision-1 record.
            let bytes = encode(&LegAttrs {
                groups: Some(super::super::LegGroupAttrs {
                    bicycle_network: 1,
                    hazmat_denied: 300,
                    ..Default::default()
                }),
                ..sample()
            });
            for cut in [1, 2, bytes.len() / 2, bytes.len() - 1] {
                for revision in [0, 1, 2] {
                    assert!(
                        decode_leg_attrs(&bytes[..cut], revision).is_none(),
                        "cut {cut} revision {revision}"
                    );
                }
            }
        }
    }
}
