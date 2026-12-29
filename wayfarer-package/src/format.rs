//! The routing package format: header, section table, sections, the
//! section view queries read, the shape codec and the writer.

use std::borrow::Cow;
use std::fs::File;
use std::io::{Read, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use memmap2::Mmap;
use serde::{Deserialize, Serialize};

use crate::edges::{EdgeBlock, EdgeDurations, EdgeFields, EdgeTargets, PackedEdges, WideEdges};
use crate::{GeoPoint, MobilityProfile, RoadType, TrafficControl, math};

#[cfg(not(target_endian = "little"))]
compile_error!("the routing package format assumes a little-endian target");

pub const MAGIC: &[u8; 8] = b"MRRPKG\0\x01";
/// The format the compiler writes by default. Bump whenever the layout or
/// the meaning of any section changes.
///
/// Format 2 added [`Section::CchRank`], the node order of CCH potentials, at
/// the end of the section table, and stores no landmarks: format 1's
/// landmark sections are [`Section::Reserved1`] to [`Section::Reserved12`],
/// as a package without landmarks wrote them.
///
/// Format 3 (`docs/design/format-3.md`, 0.5) has a tagged section table
/// after the sections, an identity hash apart from the content hash,
/// implied ids numbered by CCH rank, [`Section::PackageParams`] and
/// [`Section::ProfileSlots`]. A compile writes it by default; format 2 is
/// still written when asked ([`PackageFormat::V2`]), for engines older than
/// 0.5. The drafts of format 3 that development builds wrote (with
/// [`param_key::DRAFT_REVISION`]) are refused.
pub const ROUTING_PACKAGE_FORMAT_VERSION: u32 = 3;
/// The oldest format this build still opens. A layout change bumps
/// [`ROUTING_PACKAGE_FORMAT_VERSION`] and keeps reading the previous format
/// for at least one release once packages are in use; raising this drops a
/// format, which the release notes must say. Format 1 (landmark distances,
/// no CCH order) is no longer read.
pub const MIN_READ_FORMAT_VERSION: u32 = 2;
/// The newest format this build opens ([`ROUTING_PACKAGE_FORMAT_VERSION`]).
pub const MAX_READ_FORMAT_VERSION: u32 = ROUTING_PACKAGE_FORMAT_VERSION;
/// The revision of the attribute-class records ([`Section::AttrClassBytes`])
/// this build writes, as that section's table `param` in format 3. Each
/// revision only appends fields to the one before (design section 5.3), so a
/// reader decodes the fields of its own revision from a newer record and
/// fills those an older record lacks with their defaults.
///
/// A compile without optional attribute groups writes revision 1, the bytes
/// of a build from before revision 2.
pub const LEG_ATTRS_REVISION: u32 = 2;
pub const HEADER_FIXED_BYTES: usize = 256;
/// A format-2 section table entry: offset u64, length u64, blake3.
pub const TABLE_ENTRY_BYTES: usize = 48;
/// A format-3 section table entry: id u32, param u32, flags u32, element
/// size u32, offset u64, length u64, blake3.
pub const TABLE_ENTRY_BYTES_V3: usize = 64;
/// The most entries a format-3 section table may have, so a hostile table
/// can't make open allocate much.
pub const MAX_TABLE_ENTRIES: usize = 4096;
/// Format-3 entry flag: an engine that doesn't know the section must refuse
/// the package (`TooNew`).
pub const SECTION_REQUIRED: u32 = 1 << 0;
/// Format-3 entry flag: the section is covered by the identity hash.
pub const SECTION_IDENTITY: u32 = 1 << 1;
/// Section ids from here up are experimental: never REQUIRED.
pub const EXPERIMENTAL_SECTION_ID: u32 = 0x8000_0000;
/// The domain tag the identity hash starts with.
pub const IDENTITY_HASH_TAG: &[u8] = b"wayfarer.package.identity.3";

/// The package format a writer produces.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum PackageFormat {
    /// Format 2: a positional section table after the header, for engines
    /// older than 0.6.
    V2,
    /// Format 3 (the default): a tagged section table after the sections,
    /// implied ids, [`Section::PackageParams`].
    #[default]
    V3,
}

impl PackageFormat {
    /// The version number in the header.
    pub fn version(self) -> u32 {
        match self {
            Self::V2 => 2,
            Self::V3 => 3,
        }
    }

    /// The format of a version number, if this build writes it.
    pub fn from_version(version: u32) -> Option<Self> {
        match version {
            2 => Some(Self::V2),
            3 => Some(Self::V3),
            _ => None,
        }
    }
}
pub const SECTION_ALIGN: usize = 64;
/// The profiles this build knows, one per [`MobilityProfile`]
/// ([`profile_slot`]). The first [`FORMAT_2_PROFILE_SLOTS`] are format 2's
/// fixed profile slots.
pub const PROFILE_SLOTS: usize = 8;
/// Format 2's fixed profile slots: `Default` to `Legged`
/// ([`profile_slot`]). Format 2 has no bicycle or truck slot.
pub const FORMAT_2_PROFILE_SLOTS: usize = 6;
/// Format 2's header column of a profile whose costs the engine derives.
pub const NO_COLUMN: u8 = u8::MAX;
/// [`ProfileSlot::column`] of a profile whose costs the engine derives.
pub const NO_SLOT_COLUMN: u32 = u32::MAX;
/// Format 3's limit on profile slots: [`Section::EdgeAccess`] keeps its top
/// two bits for the SAR bits.
pub const MAX_PROFILE_SLOTS: usize = 14;
/// The bytes of one [`ProfileSlot`].
pub const PROFILE_SLOT_BYTES: usize = 32;

/// [`Section::EdgeTwin`] of an edge without a twin.
pub const NO_TWIN: u32 = u32::MAX;

/// The heading of the reverse direction of travel: `heading` plus 180
/// degrees, modulo 360 ([`NO_HEADING`] stays). A twin's end heading is its
/// edge's start heading reversed, and the reverse.
#[inline]
pub fn reverse_heading(heading: u16) -> u16 {
    if heading == NO_HEADING {
        NO_HEADING
    } else {
        ((u32::from(heading) + 180) % 360) as u16
    }
}
/// The [`Section::SharedInfoWay`] value of a way id stored in
/// [`Section::SharedInfoWayWide`]: negative (synthetic) ids and ids from
/// `u32::MAX` up.
pub const WAY_ID_WIDE: u32 = u32::MAX;
/// Distinct costing tuples a package can index ([`Section::SharedInfoCostTuple`]).
pub const MAX_COST_TUPLES: usize = u16::MAX as usize + 1;
/// Distinct costing tuples a format-3 package can index
/// ([`Section::SharedInfoCostTuple32`]).
pub const MAX_COST_TUPLES_3: usize = u32::MAX as usize;
/// [`Section::ShapeStart`] stores the byte offset of shapes `0, k, 2k, …`
/// (k = this) and the end of `ShapeBytes`: the shapes between are found by
/// skipping their encodings ([`skip_shape`]).
pub const SHAPE_START_STRIDE: usize = 16;
pub const NO_HEADING: u16 = u16::MAX;
pub const NO_TOKEN: u32 = u32::MAX;

pub const EDGE_FLAG_LINK: u8 = 1 << 0;
pub const EDGE_FLAG_SIMPLE_RESTRICTION_FROM: u8 = 1 << 1;
pub const EDGE_FLAG_COMPLEX_RESTRICTION_TO: u8 = 1 << 2;
/// The edge is the first edge of some complex restriction's forbidden sequence.
pub const EDGE_FLAG_COMPLEX_RESTRICTION_FIRST: u8 = 1 << 3;
/// The edge runs against its shared-info shape (the road graph's `Backward`
/// traversal direction), so its polyline is the shape reversed.
pub const EDGE_FLAG_SHAPE_REVERSED: u8 = 1 << 4;
/// The edge's target is a barrier node ([`Section::BarrierNode`]), so a
/// transition through it may pay or be closed by the barrier.
pub const EDGE_FLAG_BARRIER_AT_TARGET: u8 = 1 << 5;

/// Section identifiers; the numeric value is the slot in the section table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub enum Section {
    /// JSON [`RoutingPackageMetadata`].
    Metadata,
    NodeFirstOut,
    /// Empty when E7 positions derive from `NodeXyzFixed` (see
    /// [`PackageLayout`]).
    NodeLatE7,
    NodeLngE7,
    NodeLatLng,
    EdgeTarget,
    EdgeId,
    EdgeLength,
    EdgeSharedInfo,
    EdgeHeadingStart,
    EdgeFlags,
    EdgeRoadRank,
    EdgeCost,
    EdgeDuration,
    SharedInfoWay,
    /// One name token per attribute class ([`Section::SharedAttrClass`]): a
    /// shared info's name and ref are part of its class's key, so the class
    /// determines them. Likewise `SharedInfoRef`, and the route refs
    /// (`SharedInfoRouteRefStart` offsets per class into
    /// `SharedInfoRouteRefPool`).
    SharedInfoName,
    SharedInfoRef,
    SharedInfoRouteRefStart,
    SharedInfoRouteRefPool,
    SimpleFrom,
    SimpleTo,
    SimpleVia,
    SimpleMask,
    ComplexTo,
    ComplexMask,
    ComplexPrefixStart,
    ComplexPrefixPool,
    EdgeProfileAccess,
    /// Reserved: held format 1's landmark distances. In format 2,
    /// [`RESERVED_ZERO_SECTIONS`] hold `column_count * ceil(node_count / 64)`
    /// zeros (the row bits and ranks of a package without landmarks) and the
    /// other reserved sections are empty. A later format drops the slots.
    Reserved1,
    /// Reserved, empty (see [`Section::Reserved1`]).
    Reserved2,
    /// Reserved, empty (see [`Section::Reserved1`]).
    Reserved3,
    /// Reserved, empty (see [`Section::Reserved1`]).
    Reserved4,
    ComplexFirst,
    ComplexByFirst,
    ShapeStart,
    ShapeBytes,
    ExactShapeShared,
    ExactShapeStart,
    ExactShapePoints,
    SharedInfoCostFlags,
    SharedInfoCostClasses,
    SharedInfoSpeeds,
    EdgeInferredSpeed,
    ConditionalEdges,
    ConditionalShared,
    ConditionalStart,
    ConditionalPool,
    // Request-path sections (see `request.rs`).
    RequestMeta,
    RequestGrid,
    GridCellStart,
    GridEntries,
    NodeIdDelta,
    NodeIdWide,
    ComponentExceptions,
    SharedInfoIdGaps,
    SharedAttrClass,
    AttrClassStart,
    AttrClassBytes,
    StringStart,
    StringBytes,
    OpposingExceptionEdge,
    OpposingExceptionValue,
    LegOpposingExceptionEdge,
    LegOpposingExceptionValue,
    NodeRoundaboutExits,
    ComponentSizes,
    NodeReachSaturated,
    ModeMaskExceptions,
    TierExceptions,
    /// Per edge, [`junction::encode`] of what a vehicle meets at the edge's
    /// end (traffic controls and priority).
    EdgeJunction,
    /// Reserved, zeros (see [`Section::Reserved1`]).
    Reserved5,
    /// Reserved, zeros (see [`Section::Reserved1`]).
    Reserved6,
    /// The sorted nodes whose exact position `NodeLatLng` holds (the nodes
    /// that are not their E7 value).
    NodeLatLngNodes,
    /// Per shared info, its row of the costing tuple table
    /// (`SharedInfoCostFlags`, `SharedInfoCostClasses`, `SharedInfoSpeeds`).
    SharedInfoCostTuple,
    /// The sorted shared infos whose way id is [`WAY_ID_WIDE`] in
    /// `SharedInfoWay`.
    SharedInfoWayWideShared,
    /// Their way ids.
    SharedInfoWayWide,
    /// Per shared info, its [`crate::sar::LegalReason`] byte.
    SharedInfoLegalReason,
    /// The sorted nodes with a barrier that affects some profile or vehicles
    /// under SAR (or of unknown type).
    BarrierNode,
    /// Their [`crate::sar::SarBarrierClass`] codes, 0 for a barrier with no
    /// effect on vehicles.
    BarrierClass,
    /// Their [`crate::barrier::BarrierAccess`] bits.
    BarrierAccess,
    /// Reserved, zeros (see [`Section::Reserved1`]).
    Reserved7,
    /// Reserved, zeros (see [`Section::Reserved1`]).
    Reserved8,
    /// Reserved, empty (see [`Section::Reserved1`]).
    Reserved9,
    /// Reserved, zeros (see [`Section::Reserved1`]).
    Reserved10,
    /// Reserved, zeros (see [`Section::Reserved1`]).
    Reserved11,
    /// Reserved, empty (see [`Section::Reserved1`]).
    Reserved12,
    /// Per node, its unit vector in fixed point ([`fixed_xyz`]).
    NodeXyzFixed,
    /// `[column][node / 64]` bits, set at the stored column's marked chain
    /// nodes (see [`PieceKinds`]).
    PieceChain,
    /// `[column][node / 64]` bits, set at the stored column's marked tree
    /// nodes.
    PieceTree,
    /// Per edge, its twin (the reverse edge of the same shared info), or
    /// [`NO_TWIN`]. A node's in-edges are derived from it: the twins of its
    /// out-edges, plus the edges without a twin ([`Section::LoneInEdge`]);
    /// so are edges' sources and end headings. Read through
    /// [`Sections::in_edges`], [`Sections::edge_source`] and
    /// [`Sections::heading_end`].
    EdgeTwin,
    /// `[node / 64]` bits, set at the targets of the edges without a twin.
    LoneInPresent,
    /// The edges without a twin, sorted by (target, edge).
    LoneInEdge,
    /// The end headings of the `LoneInEdge` edges, in its order.
    LoneHeadingEnd,
    /// Per node, its rank in the CCH elimination order
    /// ([`crate::cch_order`]); empty when the package was written without
    /// one (searches then have no potentials).
    CchRank,
    /// Format 3 (id 129): the scalars a query reads, as sorted 16-byte
    /// entries `key u32, flags u32 (bit 0: must understand), value u64`
    /// ([`PackageParams`]). Format 2 keeps them in the JSON metadata and
    /// `RequestMeta`.
    PackageParams,
    /// Format 3 (id 128): one 32-byte [`ProfileSlot`] per profile slot, at
    /// most [`MAX_PROFILE_SLOTS`]; the entry's index is the slot's bit in
    /// every access and restriction mask. Format 2 has six fixed slots, one
    /// per [`MobilityProfile`], with their columns and bounds in the header.
    ProfileSlots,
    /// Format 3 (id 130), replacing [`Section::EdgeProfileAccess`]: per edge
    /// its slot bits (bits 0-13) and the SAR bits (bit 14 physically
    /// drivable, bit 15 against a vehicle one-way); read through
    /// [`EdgeAccess`].
    EdgeAccess,
    /// Format 3 (id 131), replacing [`Section::SimpleMask`]: u16 slot bits.
    SimpleMask16,
    /// Format 3 (id 132), replacing [`Section::ComplexMask`]: u16 slot bits.
    ComplexMask16,
    /// Format 3 (id 133), replacing [`Section::BarrierAccess`]: per barrier
    /// node the slot bits it closes (bits 0-15) and gates (bits 16-31).
    BarrierAccess32,
    /// Format 3 (id 134), replacing [`Section::NodeReachSaturated`]: u16
    /// slot bits.
    NodeReachSaturated16,
    /// Format 3 (id 140): per node the low 32 bits of its OSM node id
    /// ([`Sections::osm_node_id`]).
    NodeSourceIdLow,
    /// Format 3 (id 141): per node the high 16 bits of its OSM node id,
    /// [`NO_SOURCE_NODE_HIGH`] for a node with no OSM node.
    NodeSourceIdHigh,
    /// Format 3 (id 256): one 96-byte [`RegionInfo`], the package's place in
    /// a bundle of regions (a stand-alone package is a bundle of one).
    RegionInfo,
    /// Format 3 (id 320), when nodes are numbered by rank
    /// ([`PackageLayout::nodes_by_rank`]): the dissection tree of the order,
    /// one 20-byte [`crate::cch_order::CellTreeEntry`] per cell in
    /// post-order. Every cell is one range of ranks, so of node ids.
    CchCellTree,
    /// Format 3 (id 135), replacing [`Section::ShapeStart`]: u64 byte
    /// offsets ([`ByteOffsets`]).
    ShapeStart64,
    /// Format 3 (id 136), replacing [`Section::AttrClassStart`]: u64 byte
    /// offsets.
    AttrClassStart64,
    /// Format 3 (id 137), replacing [`Section::StringStart`]: u64 byte
    /// offsets.
    StringStart64,
    /// Format 3 (id 138), with [`Section::GridBlockCellStart`] replacing
    /// [`Section::RequestGrid`] and [`Section::GridCellStart`]: the request
    /// grid's covered blocks of [`GRID_BLOCK_CELLS`]² lattice cells, sorted,
    /// as 16-byte entries `key u64` ([`grid_block_key`]), `base u64` (the
    /// block's first [`Section::GridEntries`] index). The cell spacing is
    /// [`param_key::REQUEST_GRID_SPACING`] (`docs/design/format-3.md`,
    /// section 9.3).
    GridBlocks,
    /// Format 3 (id 139): per covered block, its `GRID_BLOCK_CELLS²` + 1
    /// cell starts relative to the block's base, cells row-major
    /// (latitude, then longitude).
    GridBlockCellStart,
    /// Format 3 (id 142), replacing [`Section::SharedInfoCostTuple`]: u32
    /// costing tuple rows ([`CostTuples`]).
    SharedInfoCostTuple32,
    /// Format 3 (id 322), optional, with [`Section::CchUpHead`]: the CCH
    /// topology of the node order ([`crate::cch::CchArcs`]), by rank: where
    /// each rank's upward arcs start (`node_count + 1` u64). Derived data:
    /// neither REQUIRED nor IDENTITY. Needs nodes numbered by rank.
    CchFirstUp,
    /// Format 3 (id 323), optional: per CCH arc the rank of its higher end
    /// (see [`Section::CchFirstUp`]).
    CchUpHead,
    /// Format 3 (id 324), optional, with the topology: customized CCH
    /// metrics ([`crate::cch::customize`]) of the stored columns whose bits
    /// the entry's `param` sets, in column order; per column the weights
    /// lower → higher rank of every arc, then higher → lower (f32).
    CchMetric,
    /// Format 3 (id 257), optional, with [`Section::PortalEdge`]: one 64-byte
    /// [`RegionNeighbour`] per neighbouring region the portals lead to.
    /// Neither REQUIRED nor IDENTITY, so a bundle can record a re-match
    /// without changing the region's identity.
    RegionNeighbours,
    /// Format 3 (id 258), optional: the stub nodes, owned by a neighbour, as
    /// bits (`[node / 64]`, bit `node % 64`). Present exactly when
    /// [`RegionInfo::flags`] has [`REGION_HAS_NODE_OWNER`]. IDENTITY, not
    /// REQUIRED: an engine that ignores it routes over the stubs, which are
    /// real roads compiled with the same rules.
    NodeOwner,
    /// Format 3 (id 259), optional: one 8-byte [`PortalEdge`] per edge
    /// between an owned node and a stub, sorted by edge. IDENTITY.
    PortalEdge,
    /// Format 3 (id 260), optional: one 24-byte [`PortalRef`] per portal
    /// edge, in [`Section::PortalEdge`] order: how a neighbour names the same
    /// edge. IDENTITY.
    PortalRef,
    /// Format 3 (id 262), optional: per column of its `param` (a bitmask), in
    /// column order, a lower bound on the cost from each entering portal
    /// edge's source to each leaving portal edge's source, entering × leaving
    /// in [`Section::PortalEdge`] order, row-major, `f32::INFINITY` for none
    /// (the stored CCH metric's distances, rounded down). Derived data:
    /// neither REQUIRED nor IDENTITY. Needs the portal sections.
    PortalBound,
    /// Format 3 (id 321), optional: the package's cells at two levels
    /// ([`crate::cell_directory`]), one 64-byte
    /// [`crate::cell_directory::CellEntry`] each. Derived data: neither
    /// REQUIRED nor IDENTITY. Needs nodes numbered by rank.
    CellDirectory,
    /// Format 3 (id 512), optional, with the `elevation` attribute group:
    /// per shared info three u16 words ([`crate::elevation::SegmentElevation`]),
    /// climb and descent in decimetres along the shape and four grade codes,
    /// sampled from a terrain file. IDENTITY (it changes answers once a
    /// profile reads it), not REQUIRED: an engine that doesn't know it routes
    /// without it.
    SegmentElevation,
    /// Format 3 (id 640), optional: per edge its rank in the turn CCH
    /// ([`crate::turn_cch::derived_ranks`], by target node first; u32), of
    /// the stored turn metrics ([`crate::turn_metric`]). Its `param` is the
    /// revision of the turn costs they count: an engine with other turn
    /// costs leaves the metrics alone. Derived data, as the four below:
    /// neither REQUIRED nor IDENTITY. The five come together, and have the
    /// highest ids, so that a compile appends them to a finished package.
    TurnRank,
    /// Format 3 (id 641): per rank of the turn CCH its elimination-tree
    /// parent, `u32::MAX` for a root. Its `param`, and the three below's,
    /// is the stored metrics' bits ([`crate::turn_metric::metric_bit`]).
    TurnParent,
    /// Format 3 (id 642): per stored turn metric (by ascending bit) and
    /// direction (up, then down), where each rank's usable arcs start among
    /// the direction's (`edge_count + 1` u32).
    TurnArcFirst,
    /// Format 3 (id 643): per arc of [`Section::TurnArcFirst`], in its order,
    /// the rank of its higher end.
    TurnArcHead,
    /// Format 3 (id 644): and its weight (f32).
    TurnArcWeight,
    /// Format 3 (id 326), optional: the CCH arcs searches need, of the stored
    /// columns the entry's `param` names, and whether a walking column's
    /// weigh its costs with slopes ([`crate::search_arcs::param`]).
    /// Replaces [`Section::CchMetric`] and, for searches, the topology.
    /// Derived data: neither REQUIRED nor IDENTITY. Needs nodes numbered by
    /// rank.
    CchSearchArcs,
    /// Format 3 (id 143), with [`PackageLayout::packed_edges`], as the
    /// sections after it: the edges' targets, twins and classes, in blocks of
    /// one cache line ([`crate::edges::EdgeBlock`]). They replace
    /// [`WIDE_EDGE_SECTIONS`].
    EdgeBlocks,
    /// Format 3 (id 144): the targets that don't fit a block, as `[edge,
    /// target]` by edge.
    EdgeFarTarget,
    /// Format 3 (id 145): the twins that don't, as `[edge, twin]` by edge.
    EdgeFarTwin,
    /// Format 3 (id 146): per edge class its access, inferred speed, flags,
    /// road rank and junction byte ([`crate::edges::ClassFields`]).
    EdgeClassFields,
    /// Format 3 (id 147): per edge class and cost column (a class's columns
    /// together) the f64 seconds a metre takes.
    EdgeClassPace,
    /// Format 3 (id 148): the durations no pace gives, as `[column, edge, f32
    /// bits]`, in that order.
    EdgeExactDuration,
    /// Format 3 (id 149): the targets of [`Section::LoneInEdge`]'s edges, in
    /// its order, which is by target: what a search for a node's own reads.
    LoneInTarget,
}

/// The sections [`PackageLayout::packed_edges`] replaces: an array per edge
/// field.
pub const WIDE_EDGE_SECTIONS: [Section; 8] = [
    Section::EdgeTarget,
    Section::EdgeTwin,
    Section::EdgeAccess,
    Section::EdgeFlags,
    Section::EdgeRoadRank,
    Section::EdgeJunction,
    Section::EdgeInferredSpeed,
    Section::EdgeDuration,
];

/// The `param` of a section whose values count turn floors
/// ([`Section::counts_turn_floors`]): the bitmask of its `columns` (a package
/// has at most [`MAX_PROFILE_SLOTS`]) below the floors' revision.
pub fn turn_floor_param(columns: u32) -> u32 {
    const { assert!(crate::turn_cost::TURN_FLOOR_REVISION < 1 << 8) };
    debug_assert!(columns < 1 << 16);
    crate::turn_cost::TURN_FLOOR_REVISION << 16 | columns
}

/// The floors' revision of a [`turn_floor_param`]. The eight bits above it
/// are the slopes' in [`crate::search_arcs::param`], and 0 elsewhere.
fn turn_floor_revision(param: u32) -> u32 {
    param >> 16 & 0xff
}

/// Every section this build knows, of any format; the internal index of
/// [`Section`] (not its format-3 id, see [`Section::id`]).
pub const SECTION_COUNT: usize = Section::LoneInTarget as usize + 1;
/// The sections a format-2 table lists, in slot order: `Metadata` to
/// `CchRank`.
pub const FORMAT2_SECTION_COUNT: usize = Section::CchRank as usize + 1;

/// Every [`Section`], by internal index.
pub const SECTIONS: [Section; SECTION_COUNT] = [
    Section::Metadata,
    Section::NodeFirstOut,
    Section::NodeLatE7,
    Section::NodeLngE7,
    Section::NodeLatLng,
    Section::EdgeTarget,
    Section::EdgeId,
    Section::EdgeLength,
    Section::EdgeSharedInfo,
    Section::EdgeHeadingStart,
    Section::EdgeFlags,
    Section::EdgeRoadRank,
    Section::EdgeCost,
    Section::EdgeDuration,
    Section::SharedInfoWay,
    Section::SharedInfoName,
    Section::SharedInfoRef,
    Section::SharedInfoRouteRefStart,
    Section::SharedInfoRouteRefPool,
    Section::SimpleFrom,
    Section::SimpleTo,
    Section::SimpleVia,
    Section::SimpleMask,
    Section::ComplexTo,
    Section::ComplexMask,
    Section::ComplexPrefixStart,
    Section::ComplexPrefixPool,
    Section::EdgeProfileAccess,
    Section::Reserved1,
    Section::Reserved2,
    Section::Reserved3,
    Section::Reserved4,
    Section::ComplexFirst,
    Section::ComplexByFirst,
    Section::ShapeStart,
    Section::ShapeBytes,
    Section::ExactShapeShared,
    Section::ExactShapeStart,
    Section::ExactShapePoints,
    Section::SharedInfoCostFlags,
    Section::SharedInfoCostClasses,
    Section::SharedInfoSpeeds,
    Section::EdgeInferredSpeed,
    Section::ConditionalEdges,
    Section::ConditionalShared,
    Section::ConditionalStart,
    Section::ConditionalPool,
    Section::RequestMeta,
    Section::RequestGrid,
    Section::GridCellStart,
    Section::GridEntries,
    Section::NodeIdDelta,
    Section::NodeIdWide,
    Section::ComponentExceptions,
    Section::SharedInfoIdGaps,
    Section::SharedAttrClass,
    Section::AttrClassStart,
    Section::AttrClassBytes,
    Section::StringStart,
    Section::StringBytes,
    Section::OpposingExceptionEdge,
    Section::OpposingExceptionValue,
    Section::LegOpposingExceptionEdge,
    Section::LegOpposingExceptionValue,
    Section::NodeRoundaboutExits,
    Section::ComponentSizes,
    Section::NodeReachSaturated,
    Section::ModeMaskExceptions,
    Section::TierExceptions,
    Section::EdgeJunction,
    Section::Reserved5,
    Section::Reserved6,
    Section::NodeLatLngNodes,
    Section::SharedInfoCostTuple,
    Section::SharedInfoWayWideShared,
    Section::SharedInfoWayWide,
    Section::SharedInfoLegalReason,
    Section::BarrierNode,
    Section::BarrierClass,
    Section::BarrierAccess,
    Section::Reserved7,
    Section::Reserved8,
    Section::Reserved9,
    Section::Reserved10,
    Section::Reserved11,
    Section::Reserved12,
    Section::NodeXyzFixed,
    Section::PieceChain,
    Section::PieceTree,
    Section::EdgeTwin,
    Section::LoneInPresent,
    Section::LoneInEdge,
    Section::LoneHeadingEnd,
    Section::CchRank,
    Section::PackageParams,
    Section::ProfileSlots,
    Section::EdgeAccess,
    Section::SimpleMask16,
    Section::ComplexMask16,
    Section::BarrierAccess32,
    Section::NodeReachSaturated16,
    Section::NodeSourceIdLow,
    Section::NodeSourceIdHigh,
    Section::RegionInfo,
    Section::CchCellTree,
    Section::ShapeStart64,
    Section::AttrClassStart64,
    Section::StringStart64,
    Section::GridBlocks,
    Section::GridBlockCellStart,
    Section::SharedInfoCostTuple32,
    Section::CchFirstUp,
    Section::CchUpHead,
    Section::CchMetric,
    Section::RegionNeighbours,
    Section::NodeOwner,
    Section::PortalEdge,
    Section::PortalRef,
    Section::PortalBound,
    Section::CellDirectory,
    Section::SegmentElevation,
    Section::TurnRank,
    Section::TurnParent,
    Section::TurnArcFirst,
    Section::TurnArcHead,
    Section::TurnArcWeight,
    Section::CchSearchArcs,
    Section::EdgeBlocks,
    Section::EdgeFarTarget,
    Section::EdgeFarTwin,
    Section::EdgeClassFields,
    Section::EdgeClassPace,
    Section::EdgeExactDuration,
    Section::LoneInTarget,
];

/// Whether a section is in format-3 packages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presence {
    /// In every format-3 package.
    Mandatory,
    /// In a format-3 package exactly when its header says so
    /// (`NodeLatE7`, `NodeLngE7`: when positions are not derived; the edge
    /// fields' two layouts).
    Conditional,
    /// Not in format 3; its id is never reused.
    Retired,
    /// In a format-3 package or not, as its compile chose (the stored CCH
    /// potentials, a region's stubs and portals).
    Optional,
}

impl Section {
    /// The section with internal index `index`.
    pub fn from_index(index: usize) -> Option<Self> {
        SECTIONS.get(index).copied()
    }

    /// The format-3 section id: format 2's slot number for the sections
    /// that keep their layout, ids from 128 up for the bump's new layouts
    /// (`docs/design/format-3.md`, section 6).
    pub const fn id(self) -> u32 {
        match self {
            Self::ProfileSlots => 128,
            Self::PackageParams => 129,
            Self::EdgeAccess => 130,
            Self::SimpleMask16 => 131,
            Self::ComplexMask16 => 132,
            Self::BarrierAccess32 => 133,
            Self::NodeReachSaturated16 => 134,
            Self::NodeSourceIdLow => 140,
            Self::NodeSourceIdHigh => 141,
            Self::RegionInfo => 256,
            Self::CchCellTree => 320,
            Self::ShapeStart64 => 135,
            Self::AttrClassStart64 => 136,
            Self::StringStart64 => 137,
            Self::GridBlocks => 138,
            Self::GridBlockCellStart => 139,
            Self::SharedInfoCostTuple32 => 142,
            Self::EdgeBlocks => 143,
            Self::EdgeFarTarget => 144,
            Self::EdgeFarTwin => 145,
            Self::EdgeClassFields => 146,
            Self::EdgeClassPace => 147,
            Self::EdgeExactDuration => 148,
            Self::LoneInTarget => 149,
            Self::CchFirstUp => 322,
            Self::CchUpHead => 323,
            Self::CchSearchArcs => 326,
            Self::CchMetric => 324,
            Self::RegionNeighbours => 257,
            Self::NodeOwner => 258,
            Self::PortalEdge => 259,
            Self::PortalRef => 260,
            Self::PortalBound => 264,
            Self::CellDirectory => 321,
            Self::SegmentElevation => 512,
            Self::TurnRank => 640,
            Self::TurnParent => 641,
            Self::TurnArcFirst => 642,
            Self::TurnArcHead => 643,
            Self::TurnArcWeight => 644,
            other => other as u32,
        }
    }

    /// The known section with format-3 id `id`, retired or not.
    pub fn from_id(id: u32) -> Option<Self> {
        match id {
            128 => Some(Self::ProfileSlots),
            129 => Some(Self::PackageParams),
            130 => Some(Self::EdgeAccess),
            131 => Some(Self::SimpleMask16),
            132 => Some(Self::ComplexMask16),
            133 => Some(Self::BarrierAccess32),
            134 => Some(Self::NodeReachSaturated16),
            140 => Some(Self::NodeSourceIdLow),
            141 => Some(Self::NodeSourceIdHigh),
            256 => Some(Self::RegionInfo),
            320 => Some(Self::CchCellTree),
            135 => Some(Self::ShapeStart64),
            136 => Some(Self::AttrClassStart64),
            137 => Some(Self::StringStart64),
            138 => Some(Self::GridBlocks),
            139 => Some(Self::GridBlockCellStart),
            142 => Some(Self::SharedInfoCostTuple32),
            143 => Some(Self::EdgeBlocks),
            144 => Some(Self::EdgeFarTarget),
            145 => Some(Self::EdgeFarTwin),
            146 => Some(Self::EdgeClassFields),
            147 => Some(Self::EdgeClassPace),
            148 => Some(Self::EdgeExactDuration),
            149 => Some(Self::LoneInTarget),
            322 => Some(Self::CchFirstUp),
            323 => Some(Self::CchUpHead),
            326 => Some(Self::CchSearchArcs),
            324 => Some(Self::CchMetric),
            257 => Some(Self::RegionNeighbours),
            258 => Some(Self::NodeOwner),
            259 => Some(Self::PortalEdge),
            260 => Some(Self::PortalRef),
            264 => Some(Self::PortalBound),
            321 => Some(Self::CellDirectory),
            512 => Some(Self::SegmentElevation),
            640 => Some(Self::TurnRank),
            641 => Some(Self::TurnParent),
            642 => Some(Self::TurnArcFirst),
            643 => Some(Self::TurnArcHead),
            644 => Some(Self::TurnArcWeight),
            id if (id as usize) < FORMAT2_SECTION_COUNT => Self::from_index(id as usize),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        SECTION_NAMES[self as usize]
    }

    /// The element size in bytes.
    pub fn element_bytes(self) -> usize {
        SECTION_ELEMENT_BYTES[self as usize]
    }

    fn is_wide_edge_section(self) -> bool {
        WIDE_EDGE_SECTIONS.contains(&self)
    }

    fn is_packed_edge_section(self) -> bool {
        self as usize >= Self::EdgeBlocks as usize && self as usize <= Self::LoneInTarget as usize
    }

    /// Whether a format-2 table lists the section.
    pub fn in_format_2(self) -> bool {
        (self as usize) < FORMAT2_SECTION_COUNT
    }

    /// Whether, and when, format-3 packages hold the section.
    pub fn format_3_presence(self) -> Presence {
        match self {
            Self::EdgeId
            | Self::Reserved1
            | Self::Reserved2
            | Self::Reserved3
            | Self::Reserved4
            | Self::RequestMeta
            | Self::NodeIdDelta
            | Self::NodeIdWide
            | Self::Reserved5
            | Self::Reserved6
            | Self::Reserved7
            | Self::Reserved8
            | Self::Reserved9
            | Self::Reserved10
            | Self::Reserved11
            | Self::Reserved12
            | Self::EdgeProfileAccess
            | Self::SimpleMask
            | Self::ComplexMask
            | Self::BarrierAccess
            | Self::NodeReachSaturated
            | Self::CchRank
            | Self::ShapeStart
            | Self::AttrClassStart
            | Self::StringStart
            | Self::RequestGrid
            | Self::GridCellStart
            | Self::SharedInfoCostTuple => Presence::Retired,
            Self::NodeLatE7 | Self::NodeLngE7 | Self::CchCellTree => Presence::Conditional,
            _ if self.is_wide_edge_section() || self.is_packed_edge_section() => {
                Presence::Conditional
            }
            Self::CchFirstUp
            | Self::CchUpHead
            | Self::CchMetric
            | Self::CchSearchArcs
            | Self::RegionNeighbours
            | Self::NodeOwner
            | Self::PortalEdge
            | Self::PortalRef
            | Self::PortalBound
            | Self::CellDirectory
            | Self::SegmentElevation
            | Self::TurnRank
            | Self::TurnParent
            | Self::TurnArcFirst
            | Self::TurnArcHead
            | Self::TurnArcWeight => Presence::Optional,
            _ => Presence::Mandatory,
        }
    }

    /// Whether the section's values count turn floors
    /// ([`crate::turn_cost`]): its `param` is then its columns and the
    /// floors' revision ([`turn_floor_param`]), and a build with another
    /// revision skips the section.
    pub fn counts_turn_floors(self) -> bool {
        matches!(self, Self::CchSearchArcs | Self::PortalBound)
    }

    /// The `param` a format-3 table entry of the section carries: the
    /// record revision for [`Section::AttrClassBytes`], 0 for the others
    /// (but [`Section::CchMetric`] and [`Section::CchSearchArcs`], whose
    /// `param` is their columns).
    pub fn format_3_param(self) -> u32 {
        match self {
            Section::AttrClassBytes => LEG_ATTRS_REVISION,
            _ => 0,
        }
    }

    /// The flags a format-3 entry of the section carries: every section a
    /// format-3 package holds is REQUIRED but the cell tree, the stored
    /// potentials and the region sections; all but the JSON metadata (which
    /// no query reads), the cell tree, the stored potentials and the region
    /// neighbours are IDENTITY. The cell tree only says how the ranks group
    /// into cells: a query never reads it, and the node order it describes
    /// is in the identity through every per-node section. The stubs and
    /// portals say which nodes the region owns and how its seams are named,
    /// so they are in the identity, but an engine that ignores them answers
    /// every request as before (`docs/design/format-3.md`, section 3).
    pub fn format_3_flags(self) -> u32 {
        match self {
            Self::Metadata => SECTION_REQUIRED,
            Self::CchCellTree
            | Self::CchFirstUp
            | Self::CchUpHead
            | Self::CchMetric
            | Self::CchSearchArcs
            | Self::RegionNeighbours
            | Self::PortalBound
            | Self::CellDirectory
            | Self::TurnRank
            | Self::TurnParent
            | Self::TurnArcFirst
            | Self::TurnArcHead
            | Self::TurnArcWeight => 0,
            Self::NodeOwner | Self::PortalEdge | Self::PortalRef | Self::SegmentElevation => {
                SECTION_IDENTITY
            }
            _ => SECTION_REQUIRED | SECTION_IDENTITY,
        }
    }

    /// Whether a package of `format` with `layout` must hold the section (an
    /// optional section is never required).
    pub fn is_written(self, format: PackageFormat, layout: PackageLayout) -> bool {
        match format {
            PackageFormat::V2 => self.in_format_2(),
            PackageFormat::V3 => match self.format_3_presence() {
                Presence::Mandatory => true,
                Presence::Conditional => match self {
                    Self::CchCellTree => layout.nodes_by_rank,
                    _ if self.is_wide_edge_section() => !layout.packed_edges,
                    _ if self.is_packed_edge_section() => layout.packed_edges,
                    _ => !layout.node_e7_derived,
                },
                Presence::Retired | Presence::Optional => false,
            },
        }
    }
}

/// The stored turn metrics' sections, in id order.
const TURN_SECTIONS: [Section; 5] = [
    Section::TurnRank,
    Section::TurnParent,
    Section::TurnArcFirst,
    Section::TurnArcHead,
    Section::TurnArcWeight,
];

/// The reserved sections format 2 fills with `column_count *
/// ceil(node_count / 64)` zeros (see [`Section::Reserved1`]).
pub const RESERVED_ZERO_SECTIONS: [Section; 6] = [
    Section::Reserved5,
    Section::Reserved6,
    Section::Reserved7,
    Section::Reserved8,
    Section::Reserved10,
    Section::Reserved11,
];

/// The [`Section::EdgeJunction`] byte: bits 0-2 the [`TrafficControl`] a
/// vehicle meets on the edge before leaving it at its end, bit 3 set when the
/// edge ends at a junction where it yields to a road of a higher class or
/// enters a roundabout (a minor approach). Bits 4-7 are zero.
pub mod junction {
    use crate::TrafficControl;

    pub const CONTROL_MASK: u8 = 0b111;
    pub const MINOR_APPROACH: u8 = 1 << 3;

    pub fn encode(control: TrafficControl, minor_approach: bool) -> u8 {
        control as u8 | if minor_approach { MINOR_APPROACH } else { 0 }
    }

    pub fn control(byte: u8) -> TrafficControl {
        TrafficControl::from_code(byte & CONTROL_MASK)
    }

    pub fn minor_approach(byte: u8) -> bool {
        byte & MINOR_APPROACH != 0
    }
}

pub const SECTION_ELEMENT_BYTES: [usize; SECTION_COUNT] = [
    1,                                       // Metadata (JSON)
    4,                                       // NodeFirstOut
    4,                 // NodeLatE7 (empty when derived from NodeXyzFixed, see `PackageLayout`)
    4,                 // NodeLngE7 (likewise)
    8,                 // NodeLatLng: (lat, lng) f64 pairs of the NodeLatLngNodes
    4,                 // EdgeTarget
    4,                 // EdgeId: edge id - base (the header's edge id base)
    4,                 // EdgeLength
    4,                 // EdgeSharedInfo
    2,                 // EdgeHeadingStart
    1,                 // EdgeFlags
    1,                 // EdgeRoadRank
    4,                 // EdgeCost (f32, column-major)
    4,                 // EdgeDuration (f32, column-major)
    4,                 // SharedInfoWay: way id, or WAY_ID_WIDE
    4,                 // SharedInfoName: name token per attribute class
    4,                 // SharedInfoRef: ref token, likewise
    4,  // SharedInfoRouteRefStart: offsets into SharedInfoRouteRefPool per attribute class + 1
    4,  // SharedInfoRouteRefPool
    4,  // SimpleFrom
    4,  // SimpleTo
    4,  // SimpleVia
    1,  // SimpleMask
    4,  // ComplexTo
    1,  // ComplexMask
    4,  // ComplexPrefixStart
    4,  // ComplexPrefixPool
    1,  // EdgeProfileAccess (bit per profile slot: mobility mode mask overlap)
    4,  // Reserved1 (empty)
    4,  // Reserved2 (empty)
    4,  // Reserved3 (empty)
    4,  // Reserved4 (empty)
    4,  // ComplexFirst: first prefix edge per row of ComplexByFirst order
    4,  // ComplexByFirst: complex rows sorted by first prefix edge
    4, // ShapeStart: byte offset of every SHAPE_START_STRIDEth shared-info shape in ShapeBytes, then its length
    1, // ShapeBytes: varint-encoded E7 polylines (see `encode_shape`)
    4, // ExactShapeShared: sorted shared infos whose shape is not exact E7
    4, // ExactShapeStart: point offsets into ExactShapePoints (len + 1)
    8, // ExactShapePoints: (lat, lng) f64 pairs
    1, // SharedInfoCostFlags (`costing::EdgeCostFlags`), per costing tuple
    4, // SharedInfoCostClasses (`costing::EdgeCostClasses::pack`), likewise
    4, // SharedInfoSpeeds: (maxspeed, free flow, constrained) km/h, NaN = none, likewise
    2, // EdgeInferredSpeed: km/h + 1, 0 = none
    4, // ConditionalEdges: sorted edges whose shared info has conditional tags
    4, // ConditionalShared: sorted shared infos with conditional tags
    4, // ConditionalStart: offsets into ConditionalPool (len + 1)
    4, // ConditionalPool: string ids (request string table)
    8, // RequestMeta: see `request::Meta`
    8, // RequestGrid: [min lat, min lng, cell degrees, rows, cols]
    4, // GridCellStart
    4, // GridEntries: representative compact edges per grid cell
    4, // NodeIdDelta: node id - base (empty when the ids do not fit)
    8, // NodeIdWide: node ids (only when NodeIdDelta cannot hold them)
    4, // ComponentExceptions: (node, component id) pairs differing from the default
    8, // SharedInfoIdGaps: (shared info, ids skipped up to it) where ids skip values
    4, // SharedAttrClass
    4, // AttrClassStart
    1, // AttrClassBytes: varint-encoded correlation attributes + leg shared info
    4, // StringStart
    1, // StringBytes
    4, // OpposingExceptionEdge: sorted compact edges
    4, // OpposingExceptionValue: compact edge (u32::MAX: none)
    4, // LegOpposingExceptionEdge: sorted compact edges
    4, // LegOpposingExceptionValue: compact edge (u32::MAX: none)
    4, // NodeRoundaboutExits: (node, count) pairs for nodes with exits
    4, // ComponentSizes: (component id, size) pairs
    1, // NodeReachSaturated: profile bits whose reach count saturates at the node
    4, // ModeMaskExceptions: (edge, mode mask) where profile bits do not rebuild it
    4, // TierExceptions: (edge, tier code) where the edge's tier is not its shared info's
    1, // EdgeJunction: `junction::encode` per edge
    8, // Reserved5 (zeros)
    4, // Reserved6 (zeros)
    4, // NodeLatLngNodes: sorted nodes with an exact position in NodeLatLng
    2, // SharedInfoCostTuple: costing tuple per shared info
    4, // SharedInfoWayWideShared: sorted shared infos with a wide way id
    8, // SharedInfoWayWide: their way ids
    1, // SharedInfoLegalReason: `sar::LegalReason` per shared info
    4, // BarrierNode: sorted barrier nodes
    1, // BarrierClass: their `sar::SarBarrierClass` codes, 0 for none
    2, // BarrierAccess: their `barrier::BarrierAccess` bits
    8, // Reserved7 (zeros)
    4, // Reserved8 (zeros)
    4, // Reserved9 (empty)
    8, // Reserved10 (zeros)
    4, // Reserved11 (zeros)
    4, // Reserved12 (empty)
    4, // NodeXyzFixed: [node][x, y, z] unit vector times 2^31
    8, // PieceChain: [column][node / 64] marked chain nodes
    8, // PieceTree: [column][node / 64] marked tree nodes
    4, // EdgeTwin: the reverse edge of the same shared info, NO_TWIN for none
    8, // LoneInPresent: [node / 64] targets of edges without a twin
    4, // LoneInEdge: edges without a twin, sorted by (target, edge)
    2, // LoneHeadingEnd: their end headings
    4, // CchRank: [node] rank in the CCH elimination order (format 2)
    16, // PackageParams: (key u32, flags u32, value u64) entries (format 3)
    32, // ProfileSlots: one ProfileSlot per slot (format 3)
    2, // EdgeAccess: slot bits 0-13, SAR bits 14-15 per edge (format 3)
    2, // SimpleMask16 (format 3)
    2, // ComplexMask16 (format 3)
    4, // BarrierAccess32: closed u16, gate u16 (format 3)
    2, // NodeReachSaturated16 (format 3)
    4, // NodeSourceIdLow: low 32 bits of each node's OSM id (format 3)
    2, // NodeSourceIdHigh: high 16 bits, NO_SOURCE_NODE_HIGH for none (format 3)
    REGION_INFO_BYTES, // RegionInfo: one RegionInfo (format 3)
    crate::cch_order::CELL_TREE_ENTRY_BYTES, // CchCellTree: one CellTreeEntry per cell (format 3)
    8, // ShapeStart64 (format 3)
    8, // AttrClassStart64 (format 3)
    8, // StringStart64 (format 3)
    16, // GridBlocks: (key u64, base u64) per covered block (format 3)
    4, // GridBlockCellStart: block-relative cell starts (format 3)
    4, // SharedInfoCostTuple32 (format 3)
    8, // CchFirstUp (format 3, optional)
    4, // CchUpHead (format 3, optional)
    4, // CchMetric: f32 weights (format 3, optional)
    REGION_NEIGHBOUR_BYTES, // RegionNeighbours (format 3, optional)
    8, // NodeOwner: u64 stub bits (format 3, optional)
    PORTAL_EDGE_BYTES, // PortalEdge (format 3, optional)
    PORTAL_REF_BYTES, // PortalRef (format 3, optional)
    4, // PortalBound: f32 bounds (format 3, optional)
    crate::cell_directory::CELL_ENTRY_BYTES, // CellDirectory: one CellEntry per cell (format 3, optional)
    2, // SegmentElevation: three u16 words per shared info (format 3, optional)
    4, // TurnRank (format 3, optional)
    4, // TurnParent (format 3, optional)
    4, // TurnArcFirst (format 3, optional)
    4, // TurnArcHead (format 3, optional)
    4, // TurnArcWeight (format 3, optional)
    4, // CchSearchArcs: u32 words (format 3, optional)
    size_of::<EdgeBlock>(), // EdgeBlocks: ten edges each (format 3)
    8, // EdgeFarTarget: edge u32, target u32 (format 3)
    8, // EdgeFarTwin: edge u32, twin u32 (format 3)
    8, // EdgeClassFields: one ClassFields (format 3)
    8, // EdgeClassPace: f64 per class and column (format 3)
    12, // EdgeExactDuration: column u32, edge u32, f32 (format 3)
    4, // LoneInTarget: the targets of LoneInEdge (format 3)
];

pub const SECTION_NAMES: [&str; SECTION_COUNT] = [
    "Metadata",
    "NodeFirstOut",
    "NodeLatE7",
    "NodeLngE7",
    "NodeLatLng",
    "EdgeTarget",
    "EdgeId",
    "EdgeLength",
    "EdgeSharedInfo",
    "EdgeHeadingStart",
    "EdgeFlags",
    "EdgeRoadRank",
    "EdgeCost",
    "EdgeDuration",
    "SharedInfoWay",
    "SharedInfoName",
    "SharedInfoRef",
    "SharedInfoRouteRefStart",
    "SharedInfoRouteRefPool",
    "SimpleFrom",
    "SimpleTo",
    "SimpleVia",
    "SimpleMask",
    "ComplexTo",
    "ComplexMask",
    "ComplexPrefixStart",
    "ComplexPrefixPool",
    "EdgeProfileAccess",
    "Reserved1",
    "Reserved2",
    "Reserved3",
    "Reserved4",
    "ComplexFirst",
    "ComplexByFirst",
    "ShapeStart",
    "ShapeBytes",
    "ExactShapeShared",
    "ExactShapeStart",
    "ExactShapePoints",
    "SharedInfoCostFlags",
    "SharedInfoCostClasses",
    "SharedInfoSpeeds",
    "EdgeInferredSpeed",
    "ConditionalEdges",
    "ConditionalShared",
    "ConditionalStart",
    "ConditionalPool",
    "RequestMeta",
    "RequestGrid",
    "GridCellStart",
    "GridEntries",
    "NodeIdDelta",
    "NodeIdWide",
    "ComponentExceptions",
    "SharedInfoIdGaps",
    "SharedAttrClass",
    "AttrClassStart",
    "AttrClassBytes",
    "StringStart",
    "StringBytes",
    "OpposingExceptionEdge",
    "OpposingExceptionValue",
    "LegOpposingExceptionEdge",
    "LegOpposingExceptionValue",
    "NodeRoundaboutExits",
    "ComponentSizes",
    "NodeReachSaturated",
    "ModeMaskExceptions",
    "TierExceptions",
    "EdgeJunction",
    "Reserved5",
    "Reserved6",
    "NodeLatLngNodes",
    "SharedInfoCostTuple",
    "SharedInfoWayWideShared",
    "SharedInfoWayWide",
    "SharedInfoLegalReason",
    "BarrierNode",
    "BarrierClass",
    "BarrierAccess",
    "Reserved7",
    "Reserved8",
    "Reserved9",
    "Reserved10",
    "Reserved11",
    "Reserved12",
    "NodeXyzFixed",
    "PieceChain",
    "PieceTree",
    "EdgeTwin",
    "LoneInPresent",
    "LoneInEdge",
    "LoneHeadingEnd",
    "CchRank",
    "PackageParams",
    "ProfileSlots",
    "EdgeAccess",
    "SimpleMask16",
    "ComplexMask16",
    "BarrierAccess32",
    "NodeReachSaturated16",
    "NodeSourceIdLow",
    "NodeSourceIdHigh",
    "RegionInfo",
    "CchCellTree",
    "ShapeStart64",
    "AttrClassStart64",
    "StringStart64",
    "GridBlocks",
    "GridBlockCellStart",
    "SharedInfoCostTuple32",
    "CchFirstUp",
    "CchUpHead",
    "CchMetric",
    "RegionNeighbours",
    "NodeOwner",
    "PortalEdge",
    "PortalRef",
    "PortalBound",
    "CellDirectory",
    "SegmentElevation",
    "TurnRank",
    "TurnParent",
    "TurnArcFirst",
    "TurnArcHead",
    "TurnArcWeight",
    "CchSearchArcs",
    "EdgeBlocks",
    "EdgeFarTarget",
    "EdgeFarTwin",
    "EdgeClassFields",
    "EdgeClassPace",
    "EdgeExactDuration",
    "LoneInTarget",
];

#[derive(Debug, thiserror::Error)]
pub enum RoutingPackageError {
    #[error("routing package i/o failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("routing package is invalid: {0}")]
    Invalid(String),
    /// The file is a routing package of a format older than this build reads.
    #[error("routing package uses an outdated format ({0}); recompile this package")]
    Outdated(String),
    #[error("routing package cannot be built from this graph: {0}")]
    Unsupported(String),
    /// The file is a routing package of a format newer than this build reads.
    #[error("routing package uses a newer format ({0}); update this app")]
    TooNew(String),
}

impl RoutingPackageError {
    /// Whether the file is missing.
    pub fn is_missing(&self) -> bool {
        matches!(self, Self::Io(error) if error.kind() == std::io::ErrorKind::NotFound)
    }
}

/// Graph-level facts about the package, stored as its JSON metadata section.
///
/// The compiler writes the road graph's full quality manifest as `quality`;
/// readers take the [`PackageQuality`] view of it (unknown fields are skipped),
/// so the format crate needs no road graph types.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RoutingPackageMetadata<Q = PackageQuality> {
    pub graph_id: String,
    pub country_code: Option<String>,
    pub road_graph_schema_version: u32,
    pub road_graph_blake3_hash_hex: String,
    /// Road graph counts (the package holds the nodes that edges use).
    pub node_count: usize,
    pub directed_edge_count: usize,
    pub shared_edge_info_count: usize,
    /// Union of every edge's mobility mode mask.
    pub mode_mask_union: u32,
    pub quality: Q,
    /// The costing model the stored costs were baked with
    /// (`wayfarer_costing::COSTING_MODEL_VERSION`).
    pub costing_model_version: u32,
    /// The package's SAR data (the physical graph, legal reasons and barrier
    /// nodes, see [`crate::sar`]): the minimum factors of the SAR
    /// relaxations, which the bound metrics of SAR columns use.
    pub sar: crate::sar::SarPackageInfo,
    /// Where [`Section::SegmentElevation`]'s heights came from: absent
    /// without the `elevation` group.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elevation: Option<ElevationSource>,
}

/// The terrain file a package's elevation was sampled from, recorded in its
/// metadata.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ElevationSource {
    /// The terrain file's hash (`wayfarer_terrain::terrain::terrain_hash`),
    /// in hex.
    pub terrain_hash_hex: String,
    /// Its post spacing in lattice ticks (120 = 1″).
    pub spacing_ticks: u32,
    /// Its sources text: the DEMs with their licences and attribution.
    pub sources: String,
    /// The version of the compiler's sampling rules
    /// (`wayfarer_compiler`'s `ELEVATION_SAMPLER_VERSION`).
    pub sampler_version: u32,
}

/// Keys of [`Section::PackageParams`] (`docs/design/format-3.md`, section
/// 5.4). Key 9 (country code) is reserved and not written yet.
pub mod param_key {
    /// The costing model the stored costs were baked with. Must understand.
    pub const COSTING_MODEL_VERSION: u32 = 1;
    /// The SAR minimum factors (f64 bits): legal access, wrong way, vehicle
    /// on paths. Must understand.
    pub const SAR_LEGAL_ACCESS_MIN_FACTOR: u32 = 2;
    pub const SAR_WRONG_WAY_MIN_FACTOR: u32 = 3;
    pub const SAR_VEHICLE_ON_PATHS_MIN_FACTOR: u32 = 4;
    /// The union of every edge's mobility mode mask.
    pub const MODE_MASK_UNION: u32 = 5;
    /// The component most nodes belong to (`u32::MAX`: none). Must
    /// understand.
    pub const DEFAULT_COMPONENT: u32 = 6;
    /// The reach cap `NodeReachSaturated` answers for. Must understand.
    pub const REACH_CAP: u32 = 7;
    /// The package's time zone, the conditional restrictions' local time:
    /// the string id of a POSIX TZ rule ([`crate::time_zone`]). Optional
    /// (UTC without it); must understand, so that an engine that would
    /// evaluate the restrictions in UTC refuses the package.
    pub const TIME_ZONE: u32 = 8;
    /// Retired: the draft revision that development builds wrote while
    /// format 3 was being built. A package that has it is a draft and is
    /// refused (`Outdated`); the key is never reused.
    pub const DRAFT_REVISION: u32 = 10;
    /// The request grid's cell spacing on the global lattice, in
    /// [`super::LATTICE_TICKS_PER_DEGREE`] ticks: latitude in the low 32
    /// bits, longitude in the high 32. Format 3; must understand.
    pub const REQUEST_GRID_SPACING: u32 = 11;
    /// The [`crate::AttributeGroups`] the attribute classes store, written
    /// when there are any (absent: none). Not must-understand: an engine
    /// that doesn't know the groups doesn't read their fields either.
    pub const ATTRIBUTE_GROUPS: u32 = 12;
}

/// Ticks of the global lattice per degree (a tick is 1/120″;
/// `docs/design/format-3.md`, section 9.1). Every grid spacing divides it.
pub const LATTICE_TICKS_PER_DEGREE: u32 = 432_000;
/// Format 3's request grid spacing: 12″ in both axes.
pub const REQUEST_GRID_SPACING_TICKS: u32 = 1_440;
/// Cells per side of a request grid block ([`Section::GridBlocks`]).
pub const GRID_BLOCK_CELLS: usize = 64;
/// Cell starts a block holds in [`Section::GridBlockCellStart`].
pub const GRID_BLOCK_STARTS: usize = GRID_BLOCK_CELLS * GRID_BLOCK_CELLS + 1;

/// The [`Section::GridBlocks`] key of block `(block_lat, block_lng)`
/// (lattice cell `(i, j)` is in block `(i.div_euclid(64), j.div_euclid(64))`):
/// each index offset by 2^31, latitude in the high half, so keys sort as
/// the blocks do, latitude first.
pub const fn grid_block_key(block_lat: i32, block_lng: i32) -> u64 {
    (((block_lat as u32) ^ (1 << 31)) as u64) << 32 | ((block_lng as u32) ^ (1 << 31)) as u64
}

/// The lattice cell index of `degrees` (a latitude or longitude, clamped to
/// ±180°) for cells of `spacing` ticks: `floor(degrees × ticks per degree /
/// spacing)`. The compiler and the engine both place points with it.
pub fn lattice_cell(degrees: f64, spacing: u32) -> i32 {
    let per_degree = f64::from(LATTICE_TICKS_PER_DEGREE / spacing.max(1));
    let degrees = if degrees.is_nan() {
        0.0
    } else {
        degrees.clamp(-180.0, 180.0)
    };
    (degrees * per_degree).floor() as i32
}

/// [`Section::PackageParams`] entry flag: an engine that doesn't know the
/// key must refuse the package.
pub const PARAM_MUST_UNDERSTAND: u32 = 1 << 0;

/// The scalars a query reads beyond the sections: [`Section::PackageParams`]
/// in format 3; in format 2 the JSON metadata's costing model, SAR factors
/// and mode mask union and `RequestMeta`'s default component and reach cap.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PackageParams {
    pub costing_model_version: u32,
    pub sar: crate::sar::SarPackageInfo,
    pub mode_mask_union: u32,
    /// The component most nodes belong to (`u32::MAX`: none).
    pub default_component: u32,
    /// The reach cap `NodeReachSaturated` answers for.
    pub reach_cap: u64,
    /// Format 3's request grid spacing in lattice ticks, (latitude,
    /// longitude); `None` in format 2, whose dense grid states its own.
    pub request_grid_spacing: Option<[u32; 2]>,
    /// The string id of the package's time zone, a POSIX TZ rule
    /// ([`param_key::TIME_ZONE`]); `None`: UTC (always in format 2).
    pub time_zone: Option<u32>,
    /// The optional attribute groups the attribute classes store (none in
    /// format 2, and when the key is absent).
    pub attribute_groups: crate::AttributeGroups,
}

impl PackageParams {
    /// Whether key `key` must be understood, for the keys this build knows.
    fn known_key_flags(key: u32) -> Option<u32> {
        use param_key::*;
        match key {
            COSTING_MODEL_VERSION
            | SAR_LEGAL_ACCESS_MIN_FACTOR
            | SAR_WRONG_WAY_MIN_FACTOR
            | SAR_VEHICLE_ON_PATHS_MIN_FACTOR
            | DEFAULT_COMPONENT
            | REACH_CAP
            | TIME_ZONE
            | DRAFT_REVISION
            | REQUEST_GRID_SPACING => Some(PARAM_MUST_UNDERSTAND),
            MODE_MASK_UNION | ATTRIBUTE_GROUPS => Some(0),
            _ => None,
        }
    }

    /// The section's words: two per entry (`key | flags << 32`, value),
    /// sorted by key.
    pub fn to_section(&self) -> Vec<u64> {
        use param_key::*;
        let mut entries = vec![
            (COSTING_MODEL_VERSION, u64::from(self.costing_model_version)),
            (
                SAR_LEGAL_ACCESS_MIN_FACTOR,
                self.sar.legal_access_min_factor.to_bits(),
            ),
            (
                SAR_WRONG_WAY_MIN_FACTOR,
                self.sar.wrong_way_min_factor.to_bits(),
            ),
            (
                SAR_VEHICLE_ON_PATHS_MIN_FACTOR,
                self.sar.vehicle_on_paths_min_factor.to_bits(),
            ),
            (MODE_MASK_UNION, u64::from(self.mode_mask_union)),
            (DEFAULT_COMPONENT, u64::from(self.default_component)),
            (REACH_CAP, self.reach_cap),
        ];
        if let Some(time_zone) = self.time_zone {
            entries.push((TIME_ZONE, u64::from(time_zone)));
        }
        if let Some([lat, lng]) = self.request_grid_spacing {
            entries.push((
                REQUEST_GRID_SPACING,
                u64::from(lat) | (u64::from(lng) << 32),
            ));
        }
        if !self.attribute_groups.is_empty() {
            entries.push((ATTRIBUTE_GROUPS, u64::from(self.attribute_groups.0)));
        }
        entries
            .into_iter()
            .flat_map(|(key, value)| {
                let flags = Self::known_key_flags(key).unwrap_or(0);
                [u64::from(key) | (u64::from(flags) << 32), value]
            })
            .collect()
    }

    /// Reads a [`Section::PackageParams`] section: entries sorted by key,
    /// known keys with their flags and present, an unknown must-understand
    /// key `TooNew`, no draft revision (a draft is `Outdated`), and a
    /// request grid spacing that divides a degree of the lattice in both
    /// axes.
    pub fn from_section(bytes: &[u8]) -> Result<Self, RoutingPackageError> {
        use param_key::*;
        let invalid = |message: String| RoutingPackageError::Invalid(message);
        if !bytes.len().is_multiple_of(16) {
            return Err(invalid("package parameters are malformed".into()));
        }
        let mut values = std::collections::BTreeMap::new();
        let mut previous = None;
        for entry in bytes.as_chunks::<16>().0 {
            let key = u32::from_le_bytes(entry[0..4].try_into().unwrap());
            let flags = u32::from_le_bytes(entry[4..8].try_into().unwrap());
            let value = u64::from_le_bytes(entry[8..16].try_into().unwrap());
            if previous.is_some_and(|previous| previous >= key) {
                return Err(invalid("package parameters are not sorted by key".into()));
            }
            previous = Some(key);
            if flags & !PARAM_MUST_UNDERSTAND != 0 {
                return Err(invalid(format!(
                    "package parameter {key} has unknown flags"
                )));
            }
            match Self::known_key_flags(key) {
                Some(expected) if expected != flags => {
                    return Err(invalid(format!(
                        "package parameter {key} has the wrong flags"
                    )));
                }
                Some(_) => {
                    values.insert(key, value);
                }
                None if flags & PARAM_MUST_UNDERSTAND != 0 => {
                    return Err(RoutingPackageError::TooNew(format!(
                        "the package needs parameter {key}, which this build doesn't read"
                    )));
                }
                None => {}
            }
        }
        // Development builds wrote drafts of format 3 with a draft revision;
        // released format 3 has none.
        if let Some(revision) = values.get(&DRAFT_REVISION) {
            return Err(RoutingPackageError::Outdated(format!(
                "a draft of format 3 (draft revision {revision}) from a development build; recompile it"
            )));
        }
        let get = |key: u32| {
            values
                .get(&key)
                .copied()
                .ok_or_else(|| invalid(format!("package parameter {key} is missing")))
        };
        let get_u32 = |key: u32| {
            u32::try_from(get(key)?)
                .map_err(|_| invalid(format!("package parameter {key} is out of range")))
        };
        Ok(Self {
            costing_model_version: get_u32(COSTING_MODEL_VERSION)?,
            sar: crate::sar::SarPackageInfo {
                legal_access_min_factor: f64::from_bits(get(SAR_LEGAL_ACCESS_MIN_FACTOR)?),
                wrong_way_min_factor: f64::from_bits(get(SAR_WRONG_WAY_MIN_FACTOR)?),
                vehicle_on_paths_min_factor: f64::from_bits(get(SAR_VEHICLE_ON_PATHS_MIN_FACTOR)?),
            },
            mode_mask_union: get_u32(MODE_MASK_UNION)?,
            default_component: get_u32(DEFAULT_COMPONENT)?,
            reach_cap: get(REACH_CAP)?,
            request_grid_spacing: Some({
                let value = get(REQUEST_GRID_SPACING)?;
                let spacing = [value as u32, (value >> 32) as u32];
                if spacing
                    .iter()
                    .any(|ticks| *ticks == 0 || !LATTICE_TICKS_PER_DEGREE.is_multiple_of(*ticks))
                {
                    return Err(invalid(
                        "the request grid spacing doesn't divide a degree".into(),
                    ));
                }
                spacing
            }),
            time_zone: values
                .get(&TIME_ZONE)
                .map(|&id| {
                    u32::try_from(id).map_err(|_| {
                        invalid(format!("package parameter {TIME_ZONE} is out of range"))
                    })
                })
                .transpose()?,
            attribute_groups: crate::AttributeGroups(
                values.get(&ATTRIBUTE_GROUPS).map_or(0, |bits| *bits as u32),
            ),
        })
    }
}

/// A section of a format-3 package this build doesn't know (and that isn't
/// REQUIRED, so the package opened without it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownSection {
    pub id: u32,
    pub param: u32,
    pub flags: u32,
    pub element_bytes: u32,
    pub byte_len: u64,
}

/// What readers use of the road graph's quality manifest.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase", default)]
pub struct PackageQuality {
    pub status: PackageQualityStatus,
    pub reasons: Vec<String>,
}

/// The road graph's quality verdict, as its manifest stores it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PackageQualityStatus {
    #[default]
    Ready,
    Warning,
    Stale,
}

/// Plain-old-data element types that may be viewed in place: the primitive
/// integers and floats a section stores.
///
/// Sealed: [`PackageFile::slice`] reinterprets mapped bytes as `T`, which is
/// sound only for types with no padding, no invalid bit patterns and an
/// alignment of at most 8, so outside crates cannot add implementations.
pub trait Pod: sealed::Sealed + Copy + 'static {}

mod sealed {
    pub trait Sealed {}
}

macro_rules! pod {
    ($($t:ty),*) => {$(
        impl sealed::Sealed for $t {}
        impl Pod for $t {}
    )*};
}
pod!(
    u8, u16, u32, i32, u64, i64, f32, f64, [u64; 2], [u32; 2], [u32; 3], EdgeBlock
);

pub(crate) enum Storage {
    Mapped(Mmap),
    Owned(PackageBytes),
}

impl Storage {
    pub(crate) fn bytes(&self) -> &[u8] {
        match self {
            Self::Mapped(map) => map,
            Self::Owned(bytes) => bytes.as_slice(),
        }
    }
}

/// A package's bytes held in memory, 8-byte aligned so that its sections are
/// read in place, as from a mapped file.
///
/// For a package that is not a file on this machine: fetched over a network,
/// kept in a browser's storage, embedded in a program or handed over by a
/// host language. [`Self::zeroed`] and [`Self::as_mut_slice`] fill it with
/// one copy straight from wherever the bytes are (a reader, a JavaScript
/// array); [`Self::copy_from_slice`] copies a slice.
#[derive(Clone, Default)]
pub struct PackageBytes {
    words: Vec<u64>,
    len: usize,
}

impl PackageBytes {
    /// `len` zero bytes, to fill through [`Self::as_mut_slice`].
    pub fn zeroed(len: usize) -> Self {
        Self {
            words: vec![0; len.div_ceil(8)],
            len,
        }
    }

    /// A copy of `bytes`.
    pub fn copy_from_slice(bytes: &[u8]) -> Self {
        let mut copy = Self::zeroed(bytes.len());
        copy.as_mut_slice().copy_from_slice(bytes);
        copy
    }

    /// The bytes.
    pub fn as_slice(&self) -> &[u8] {
        // SAFETY: a `Vec<u64>` is a valid, initialised byte buffer of
        // `8 * words.len()` bytes; `len` never exceeds that.
        unsafe { std::slice::from_raw_parts(self.words.as_ptr().cast::<u8>(), self.len) }
    }

    /// The bytes, to fill.
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: as in `as_slice`; every byte pattern is a valid `u64`.
        unsafe { std::slice::from_raw_parts_mut(self.words.as_mut_ptr().cast::<u8>(), self.len) }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

impl From<&[u8]> for PackageBytes {
    fn from(bytes: &[u8]) -> Self {
        Self::copy_from_slice(bytes)
    }
}

impl std::fmt::Debug for PackageBytes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PackageBytes")
            .field("len", &self.len)
            .finish()
    }
}

/// Where an open reads a package from ([`PackageFile::open_source`]).
///
/// Non-exhaustive: a region bundle may become a source later, without a new
/// entry point.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum PackageSource {
    /// A package file, memory-mapped as [`PackageFile::open`] does.
    Path(PathBuf),
    /// A package held in memory.
    Bytes(PackageBytes),
}

impl From<PathBuf> for PackageSource {
    fn from(path: PathBuf) -> Self {
        Self::Path(path)
    }
}

impl From<&Path> for PackageSource {
    fn from(path: &Path) -> Self {
        Self::Path(path.to_path_buf())
    }
}

impl From<PackageBytes> for PackageSource {
    fn from(bytes: PackageBytes) -> Self {
        Self::Bytes(bytes)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PackageCounts {
    pub node_count: usize,
    pub edge_count: usize,
    pub shared_info_count: usize,
    pub simple_restriction_count: usize,
    pub complex_restriction_count: usize,
    pub column_count: usize,
}

/// How derivable per-element data is stored; kept in the header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PackageLayout {
    /// Node E7 positions are recomputed from `NodeXyzFixed` and the exact
    /// positions (checked at build), so `NodeLatE7`/`NodeLngE7` are not
    /// stored.
    pub node_e7_derived: bool,
    /// The smallest edge id: `EdgeId` stores `id - base`.
    pub edge_id_base: u64,
    /// Format 3: node `i` has rank `i` in the CCH elimination order, a
    /// cell-major order ([`crate::cch_order::cell_major_order_until`])
    /// whose dissection tree is [`Section::CchCellTree`]. Format 3 stores no
    /// [`Section::CchRank`]; without this flag the package has no order.
    pub nodes_by_rank: bool,
    /// Format 3: the edges' targets, twins, access, flags, road ranks,
    /// junctions, inferred speeds and durations are packed
    /// ([`crate::edges`]), not an array each.
    pub packed_edges: bool,
}

// Header layout (little endian).
pub const HEADER_VERSION: usize = 8;
pub const HEADER_SECTION_COUNT: usize = 12;
/// Six counts as u64 (see [`PackageCounts`]), then a reserved u64 (format
/// 1's landmark count), zero.
pub const HEADER_COUNTS: usize = 16; // 7 x u64
pub const HEADER_LAYOUT_FLAGS: usize = 72;
pub const HEADER_EDGE_ID_BASE: usize = 80;
pub const HEADER_PROFILE_COLUMNS: usize = 96; // 6 x u8
pub const HEADER_HEURISTIC: usize = 104; // 6 x f64
pub const HEADER_ROOT_CHECKSUM: usize = 152; // 32 bytes
pub const LAYOUT_NODE_E7_DERIVED: u32 = 1 << 0;
/// Format 3's header layout flag [`PackageLayout::nodes_by_rank`].
pub const LAYOUT_NODES_BY_RANK: u32 = 1 << 1;
/// Format 3's header layout flag [`PackageLayout::packed_edges`].
pub const LAYOUT_PACKED_EDGES: u32 = 1 << 2;

// Format 3 header (little endian; `docs/design/format-3.md`, section 2.1).
// The magic and version are where format 2 has them, and the table entry
// count is where format 2 has its section count.
pub const HEADER_V3_TABLE_OFFSET: usize = 16; // u64, 64-aligned
pub const HEADER_V3_COUNTS: usize = 24; // 6 x u64 (see [`PackageCounts`])
/// u64; bit 0 [`LAYOUT_NODE_E7_DERIVED`], bit 1 [`LAYOUT_NODES_BY_RANK`],
/// bit 2 [`LAYOUT_PACKED_EDGES`], every other bit must be zero.
pub const HEADER_V3_LAYOUT_FLAGS: usize = 72;
pub const HEADER_V3_EDGE_ID_BASE: usize = 80;
pub const HEADER_V3_ROOT_CHECKSUM: usize = 224; // 32 bytes
/// The format-3 header bytes that must be zero. Profile columns and
/// heuristic costs are in [`Section::ProfileSlots`].
const HEADER_V3_ZERO: std::ops::Range<usize> = 88..HEADER_V3_ROOT_CHECKSUM;

/// A validated routing package file: its storage, header and section table.
/// The engine wraps it with its query-time state.
pub struct PackageFile {
    pub(crate) storage: Storage,
    pub(crate) counts: PackageCounts,
    pub(crate) layout: PackageLayout,
    /// Each known section's (offset, length); (0, 0) for one the package
    /// doesn't hold.
    pub(crate) sections: [(usize, usize); SECTION_COUNT],
    /// The identity hash (format 3), or the root checksum (format 2).
    pub(crate) dataset_hash: String,
    /// The root checksum.
    pub(crate) content_hash: String,
    pub(crate) unknown_sections: Vec<UnknownSection>,
    /// The attribute-class record revision ([`LEG_ATTRS_REVISION`]) the
    /// package was written with; 0 for format 2, whose records hold exactly
    /// revision 1's fields.
    pub(crate) leg_attrs_revision: u32,
    /// The columns [`Section::CchMetric`] holds, as a bitmask (its param); 0
    /// when the section is absent.
    pub(crate) cch_metric_columns: u32,
    /// The columns [`Section::CchSearchArcs`] holds, as a bitmask (its
    /// param); 0 when the section is absent.
    pub(crate) cch_search_columns: u32,
    /// The revision of the slopes its walking columns' arcs weigh (its
    /// param's other half, [`crate::search_arcs::param`]); 0: none.
    pub(crate) cch_search_slopes: u32,
    /// The columns [`Section::PortalBound`] holds, as a bitmask (its param).
    pub(crate) portal_bound_columns: u32,
    /// The [`Section::TurnRank`] entry's `param`, and the arc sections'; 0
    /// without stored turn metrics.
    turn_revision: u32,
    turn_metrics: u32,
    /// In format 3 the costing model, SAR factors and mode mask union come
    /// from [`Section::PackageParams`] (see [`Self::params`]), not the JSON.
    pub(crate) metadata: RoutingPackageMetadata,
    pub(crate) params: PackageParams,
    /// The profiles' mask bits, stored columns and heuristic costs.
    pub(crate) profiles: ProfileMap,
    pub(crate) format_version: u32,
    /// The edge id lookup, built on first use (see [`Sections::edge_for_id`]).
    pub(crate) edge_id_lookup: OnceLock<Vec<u32>>,
    /// Format 3's [`Section::RegionInfo`]; `None` for format 2.
    pub(crate) region: Option<RegionInfo>,
    /// The nodes with an OSM id, sorted by it (then by node), built on first
    /// use (see [`Sections::nodes_with_osm_id`]).
    pub(crate) osm_node_lookup: OnceLock<Vec<u32>>,
    /// Which checks the open ran.
    pub(crate) validation: ValidationMode,
    /// What the checks left by [`Self::open_deferred`] found, once run;
    /// `None` when the open left none.
    pub(crate) deferred: Option<OnceLock<Result<(), String>>>,
}

impl std::fmt::Debug for PackageFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PackageFile")
            .field("counts", &self.counts)
            .field("dataset_hash", &self.dataset_hash)
            .field("graph_id", &self.metadata.graph_id)
            .field("profiles", &self.profiles)
            .finish()
    }
}

/// The profile's index among the [`PROFILE_SLOTS`] this build knows, which
/// is also its slot in format 2 (below [`FORMAT_2_PROFILE_SLOTS`]). A
/// format-3 package numbers its slots in [`Section::ProfileSlots`]: ask the
/// package ([`PackageFile::profile_bit`]).
#[allow(deprecated)]
pub fn profile_slot(profile: MobilityProfile) -> usize {
    match profile {
        MobilityProfile::Default => 0,
        MobilityProfile::Wheeled => 1,
        MobilityProfile::Tracked => 2,
        MobilityProfile::Emergency => 3,
        MobilityProfile::OnFoot => 4,
        MobilityProfile::Legged => 5,
        MobilityProfile::Bicycle => 6,
        MobilityProfile::Truck => 7,
    }
}

/// Every profile this build knows, by [`profile_slot`].
#[allow(deprecated)]
pub const KNOWN_PROFILES: [MobilityProfile; PROFILE_SLOTS] = [
    MobilityProfile::Default,
    MobilityProfile::Wheeled,
    MobilityProfile::Tracked,
    MobilityProfile::Emergency,
    MobilityProfile::OnFoot,
    MobilityProfile::Legged,
    MobilityProfile::Bicycle,
    MobilityProfile::Truck,
];

/// The profile's bit in the compiler's build masks: format 2's masks for
/// its six profiles, then bit 6 for `Bicycle` and bit 7 for `Truck`. Road
/// graphs and the compiler build every mask in these bits, and the writer
/// maps them to the package's ([`PackageWriter::set_slot_profiles`]). A
/// package's own bits come from [`PackageFile::profile_bit`].
pub fn format_2_profile_bit(profile: MobilityProfile) -> u8 {
    1 << profile_slot(profile)
}

/// The build bits ([`format_2_profile_bit`]) format 2's masks hold.
pub const FORMAT_2_PROFILE_BITS: u8 = (1 << FORMAT_2_PROFILE_SLOTS) - 1;

/// Profile codes of [`ProfileSlot::code`] (`docs/design/format-3.md`,
/// section 5.1).
pub mod profile_code {
    pub const WHEELED: u16 = 1;
    pub const TRACKED: u16 = 2;
    pub const EMERGENCY: u16 = 3;
    pub const ON_FOOT: u16 = 4;
    pub const LEGGED: u16 = 5;
    /// Reserved for a 1.x compiler: an engine that doesn't know a code keeps
    /// its slot and matches no profile to it.
    pub const BICYCLE: u16 = 6;
    pub const HGV: u16 = 7;
    pub const MOTORCYCLE: u16 = 8;
    pub const BUS: u16 = 9;
    /// Codes from here up are private.
    pub const PRIVATE: u16 = 0x8000;
}

/// The profile code of `profile`; `Default` is the API's alias of
/// `Wheeled` and shares its slot.
#[allow(deprecated)]
pub fn profile_code(profile: MobilityProfile) -> u16 {
    match profile {
        MobilityProfile::Default | MobilityProfile::Wheeled => profile_code::WHEELED,
        MobilityProfile::Tracked => profile_code::TRACKED,
        MobilityProfile::Emergency => profile_code::EMERGENCY,
        MobilityProfile::OnFoot => profile_code::ON_FOOT,
        MobilityProfile::Legged => profile_code::LEGGED,
        MobilityProfile::Bicycle => profile_code::BICYCLE,
        MobilityProfile::Truck => profile_code::HGV,
    }
}

/// The profiles a format-3 compile gives a slot, in slot order; a compile
/// with the `bicycle` or `truck` attribute group appends `Bicycle` and
/// `Truck` ([`format_3_slot_profiles`]).
pub const FORMAT_3_SLOT_PROFILES: [MobilityProfile; 5] = [
    MobilityProfile::Wheeled,
    MobilityProfile::Tracked,
    MobilityProfile::Emergency,
    MobilityProfile::OnFoot,
    MobilityProfile::Legged,
];

/// One entry of [`Section::ProfileSlots`]: profile code u16, flags u16
/// (zero), stored column u32 ([`NO_SLOT_COLUMN`] when the engine derives
/// the costs), heuristic cost per metre f64, 16 zero bytes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProfileSlot {
    pub code: u16,
    pub column: u32,
    pub heuristic_cost_per_m: f64,
}

impl ProfileSlot {
    pub fn to_bytes(self) -> [u8; PROFILE_SLOT_BYTES] {
        let mut bytes = [0u8; PROFILE_SLOT_BYTES];
        bytes[0..2].copy_from_slice(&self.code.to_le_bytes());
        bytes[4..8].copy_from_slice(&self.column.to_le_bytes());
        bytes[8..16].copy_from_slice(&self.heuristic_cost_per_m.to_le_bytes());
        bytes
    }

    /// A slot's bytes; `None` when its flags or reserved bytes are not zero.
    pub fn from_bytes(bytes: &[u8; PROFILE_SLOT_BYTES]) -> Option<Self> {
        (bytes[2..4] == [0, 0] && bytes[16..].iter().all(|byte| *byte == 0)).then(|| Self {
            code: u16::from_le_bytes([bytes[0], bytes[1]]),
            column: u32::from_le_bytes(bytes[4..8].try_into().unwrap()),
            heuristic_cost_per_m: f64::from_le_bytes(bytes[8..16].try_into().unwrap()),
        })
    }
}

/// The bytes of [`Section::RegionInfo`].
pub const REGION_INFO_BYTES: usize = 96;
/// [`RegionInfo::flags`] bit 0: the package holds foreign-owned stub nodes,
/// listed in a `NodeOwner` section (id [`NODE_OWNER_SECTION_ID`]).
pub const REGION_HAS_NODE_OWNER: u32 = 1 << 0;
/// The format-3 id of [`Section::NodeOwner`] (`docs/design/format-3.md`,
/// section 6).
pub const NODE_OWNER_SECTION_ID: u32 = 258;
/// The bytes of one [`RegionNeighbour`] ([`Section::RegionNeighbours`]).
pub const REGION_NEIGHBOUR_BYTES: usize = 64;
/// The bytes of one [`PortalEdge`] ([`Section::PortalEdge`]).
pub const PORTAL_EDGE_BYTES: usize = 8;
/// The bytes of one [`PortalRef`] ([`Section::PortalRef`]).
pub const PORTAL_REF_BYTES: usize = 24;
/// [`PortalEdge::flags`] bit 0: the edge enters the region, from a stub to an
/// owned node (clear: it leaves, from an owned node to a stub).
pub const PORTAL_ENTERING: u16 = 1 << 0;
/// A [`PortalRef`] end named by nothing: OSM ids are positive, so 0 names
/// none. Packages name an end without an OSM node (a crossing the compiler
/// inserted, or a plaza centre) by its position instead
/// ([`portal_ref_position_node`]).
pub const PORTAL_REF_NO_NODE: i64 = 0;

/// How a [`PortalRef`] names an end without an OSM node: by its E7
/// position, as a negative number (OSM ids are positive), so that every
/// compile that makes the node names it alike.
pub fn portal_ref_position_node(lat_e7: i32, lng_e7: i32) -> i64 {
    let lat = (i64::from(lat_e7) + 900_000_000).clamp(0, (1 << 31) - 1);
    let lng = i64::from(lng_e7) + (1 << 31);
    -1 - ((lat << 32) | lng)
}

/// The E7 position a [`portal_ref_position_node`] names; `None` for an OSM
/// node or [`PORTAL_REF_NO_NODE`].
pub fn portal_ref_node_position(node: i64) -> Option<(i32, i32)> {
    if node >= 0 {
        return None;
    }
    let bits = -1 - node;
    let lat = (bits >> 32) - 900_000_000;
    let lng = (bits & 0xffff_ffff) - (1 << 31);
    Some((lat as i32, lng as i32))
}

/// One neighbouring region in [`Section::RegionNeighbours`]: who the
/// portals with its index lead to, and what they were matched against.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RegionNeighbour {
    /// The neighbour's [`RegionInfo::region_id`].
    pub region_id: [u8; 16],
    /// The neighbour's identity hash the portals were matched against; zero
    /// when they were not matched against a separate package (a virtual
    /// seam, whose neighbour is the rest of the same package).
    pub identity_hash: [u8; 32],
    /// The [`PortalEdge`]s whose neighbour index is this entry.
    pub portal_count: u32,
    /// Of those, the ones the neighbour's portal table has no match for.
    pub unmatched_count: u32,
}

impl RegionNeighbour {
    pub fn to_bytes(self) -> [u8; REGION_NEIGHBOUR_BYTES] {
        let mut bytes = [0u8; REGION_NEIGHBOUR_BYTES];
        bytes[0..16].copy_from_slice(&self.region_id);
        bytes[16..48].copy_from_slice(&self.identity_hash);
        bytes[48..52].copy_from_slice(&self.portal_count.to_le_bytes());
        bytes[52..56].copy_from_slice(&self.unmatched_count.to_le_bytes());
        bytes
    }

    /// An entry's bytes; `None` when its reserved bytes are not zero.
    pub fn from_bytes(bytes: &[u8; REGION_NEIGHBOUR_BYTES]) -> Option<Self> {
        let u32_at = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        bytes[56..].iter().all(|byte| *byte == 0).then(|| Self {
            region_id: bytes[0..16].try_into().unwrap(),
            identity_hash: bytes[16..48].try_into().unwrap(),
            portal_count: u32_at(48),
            unmatched_count: u32_at(52),
        })
    }
}

/// One edge between an owned node and a stub ([`Section::PortalEdge`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PortalEdge {
    /// The package's edge.
    pub edge: u32,
    /// Its index into [`Section::RegionNeighbours`]: the stub's owner.
    pub neighbour: u16,
    /// [`PORTAL_ENTERING`]; other bits are zero.
    pub flags: u16,
}

impl PortalEdge {
    /// Whether the edge enters the region (stub → owned node).
    pub fn entering(&self) -> bool {
        self.flags & PORTAL_ENTERING != 0
    }

    pub fn to_bytes(self) -> [u8; PORTAL_EDGE_BYTES] {
        let mut bytes = [0u8; PORTAL_EDGE_BYTES];
        bytes[0..4].copy_from_slice(&self.edge.to_le_bytes());
        bytes[4..6].copy_from_slice(&self.neighbour.to_le_bytes());
        bytes[6..8].copy_from_slice(&self.flags.to_le_bytes());
        bytes
    }

    pub fn from_bytes(bytes: &[u8; PORTAL_EDGE_BYTES]) -> Self {
        Self {
            edge: u32::from_le_bytes(bytes[0..4].try_into().unwrap()),
            neighbour: u16::from_le_bytes(bytes[4..6].try_into().unwrap()),
            flags: u16::from_le_bytes(bytes[6..8].try_into().unwrap()),
        }
    }
}

/// How a neighbour names a portal edge ([`Section::PortalRef`]): the OSM
/// way and the OSM nodes the edge leaves and reaches (an end without one by
/// its position, [`portal_ref_position_node`]). A negative way id is a
/// plaza of that OSM way, as in edge references.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PortalRef {
    pub way_id: i64,
    pub from_node: i64,
    pub to_node: i64,
}

impl PortalRef {
    pub fn to_bytes(self) -> [u8; PORTAL_REF_BYTES] {
        let mut bytes = [0u8; PORTAL_REF_BYTES];
        bytes[0..8].copy_from_slice(&self.way_id.to_le_bytes());
        bytes[8..16].copy_from_slice(&self.from_node.to_le_bytes());
        bytes[16..24].copy_from_slice(&self.to_node.to_le_bytes());
        bytes
    }

    pub fn from_bytes(bytes: &[u8; PORTAL_REF_BYTES]) -> Self {
        let i64_at = |at: usize| i64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
        Self {
            way_id: i64_at(0),
            from_node: i64_at(8),
            to_node: i64_at(16),
        }
    }
}
/// [`Section::NodeSourceIdHigh`] of a node with no OSM node (a crossing the
/// compiler inserted, or a plaza centre); its low part is zero.
pub const NO_SOURCE_NODE_HIGH: u16 = u16::MAX;
/// The largest OSM node id [`Section::NodeSourceIdLow`] and
/// [`Section::NodeSourceIdHigh`] hold: a high part of
/// [`NO_SOURCE_NODE_HIGH`] means none.
pub const MAX_SOURCE_NODE_ID: i64 = ((NO_SOURCE_NODE_HIGH as i64) << 32) - 1;

/// [`RegionInfo::cut_rule`] values: how a bundle cut the region from its
/// neighbours. A reader keeps a rule it doesn't know; only region code acts
/// on it.
pub mod cut_rule {
    /// A stand-alone package, or no rule.
    pub const NONE: u32 = 0;
    /// Cut along a boundary polygon: the package holds the roads with a node
    /// inside it, whole. A stand-alone package compiled with a clip polygon
    /// ([`crate::clip::ClipPolygon`]) has this rule and no neighbours.
    pub const POLYGON: u32 = 1;
    /// A minimum cut within a band ([`super::RegionInfo::cut_param`] is the
    /// band width in metres).
    pub const BANDED_MIN_CUT: u32 = 2;
    /// A dissection cell ([`super::RegionInfo::cut_param`] is its level).
    pub const DISSECTION_CELL: u32 = 3;
    /// A container of a container map
    /// (`wayfarer_package::container_map`): [`super::RegionInfo::cut_param`]
    /// is its index in the map and the boundary hash is the map's hash.
    pub const CONTAINER_MAP: u32 = 4;
}

/// [`Section::RegionInfo`]: where the package sits in a bundle of regions
/// (`docs/design/format-3.md`, section 5.5). A stand-alone package is a
/// bundle of one: zero ids, halo and flags, the extent of its nodes and, when
/// it was compiled with a clip polygon, that polygon's hash and
/// [`cut_rule::POLYGON`] (zero otherwise).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RegionInfo {
    /// Assigned by the bundle; zero for a stand-alone package.
    pub region_id: [u8; 16],
    pub bundle_id: [u8; 16],
    /// The owned nodes' bounding box in E7: min lat, min lng, max lat, max
    /// lng. All zero for a package without nodes.
    pub extent_e7: [i32; 4],
    /// The hash of the region's boundary (for a stand-alone package the clip
    /// polygon's, [`crate::clip::ClipPolygon::hash`]), or zero.
    pub boundary_hash: [u8; 32],
    pub halo_m: u32,
    /// One of [`cut_rule`], or a later rule.
    pub cut_rule: u32,
    /// The band width in metres, or the cell level, by [`Self::cut_rule`].
    pub cut_param: u32,
    /// [`REGION_HAS_NODE_OWNER`]; other bits are for later formats.
    pub flags: u32,
}

impl RegionInfo {
    /// The region info of a stand-alone package whose nodes span
    /// `extent_e7` (min lat, min lng, max lat, max lng).
    pub fn stand_alone(extent_e7: [i32; 4]) -> Self {
        Self {
            extent_e7,
            ..Self::default()
        }
    }

    /// This region cut to the clip polygon with `hash`
    /// ([`crate::clip::ClipPolygon::hash`]).
    pub fn clipped_to(self, hash: [u8; 32]) -> Self {
        Self {
            boundary_hash: hash,
            cut_rule: cut_rule::POLYGON,
            ..self
        }
    }

    pub fn to_bytes(self) -> [u8; REGION_INFO_BYTES] {
        let mut bytes = [0u8; REGION_INFO_BYTES];
        bytes[0..16].copy_from_slice(&self.region_id);
        bytes[16..32].copy_from_slice(&self.bundle_id);
        for (at, value) in self.extent_e7.iter().enumerate() {
            bytes[32 + at * 4..36 + at * 4].copy_from_slice(&value.to_le_bytes());
        }
        bytes[48..80].copy_from_slice(&self.boundary_hash);
        bytes[80..84].copy_from_slice(&self.halo_m.to_le_bytes());
        bytes[84..88].copy_from_slice(&self.cut_rule.to_le_bytes());
        bytes[88..92].copy_from_slice(&self.cut_param.to_le_bytes());
        bytes[92..96].copy_from_slice(&self.flags.to_le_bytes());
        bytes
    }

    pub fn from_bytes(bytes: &[u8; REGION_INFO_BYTES]) -> Self {
        let u32_at = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        Self {
            region_id: bytes[0..16].try_into().unwrap(),
            bundle_id: bytes[16..32].try_into().unwrap(),
            extent_e7: std::array::from_fn(|at| u32_at(32 + at * 4) as i32),
            boundary_hash: bytes[48..80].try_into().unwrap(),
            halo_m: u32_at(80),
            cut_rule: u32_at(84),
            cut_param: u32_at(88),
            flags: u32_at(92),
        }
    }

    /// Whether the extent is a box on the globe (min not above max, inside
    /// ±90° and ±180°) or, for a package without nodes, all zero.
    pub fn extent_is_valid(&self, node_count: usize) -> bool {
        let [min_lat, min_lng, max_lat, max_lng] = self.extent_e7;
        if node_count == 0 {
            return self.extent_e7 == [0; 4];
        }
        const LAT: i32 = 900_000_000;
        const LNG: i32 = 1_800_000_000;
        min_lat <= max_lat
            && min_lng <= max_lng
            && min_lat >= -LAT
            && max_lat <= LAT
            && min_lng >= -LNG
            && max_lng <= LNG
    }
}

/// The [`Section::NodeSourceIdLow`] and [`Section::NodeSourceIdHigh`]
/// values of an OSM node id, `None` for no OSM node; `Err` for a negative
/// id or one above [`MAX_SOURCE_NODE_ID`].
pub fn split_source_node_id(id: Option<i64>) -> Result<(u32, u16), i64> {
    match id {
        None => Ok((0, NO_SOURCE_NODE_HIGH)),
        Some(id) if (0..=MAX_SOURCE_NODE_ID).contains(&id) => Ok((id as u32, (id >> 32) as u16)),
        Some(id) => Err(id),
    }
}

/// The OSM node id of a node's [`Section::NodeSourceIdLow`] and
/// [`Section::NodeSourceIdHigh`] values; `None` for no OSM node.
#[inline]
pub fn join_source_node_id(low: u32, high: u16) -> Option<i64> {
    (high != NO_SOURCE_NODE_HIGH).then(|| (i64::from(high) << 32) | i64::from(low))
}

/// The profiles a format-3 compile gives a slot, in slot order:
/// [`FORMAT_3_SLOT_PROFILES`], then `Bicycle` when `bicycle` and `Truck`
/// when `truck`.
pub fn format_3_slot_profiles(bicycle: bool, truck: bool) -> Vec<MobilityProfile> {
    let mut profiles = FORMAT_3_SLOT_PROFILES.to_vec();
    if bicycle {
        profiles.push(MobilityProfile::Bicycle);
    }
    if truck {
        profiles.push(MobilityProfile::Truck);
    }
    profiles
}

/// The format-3 slots of `profiles` (in slot order) with a compile's
/// columns and bounds (indexed by [`profile_slot`]).
pub fn format_3_slots(
    profiles: &[MobilityProfile],
    profile_columns: [u8; PROFILE_SLOTS],
    heuristic_cost_per_m: [f64; PROFILE_SLOTS],
) -> Vec<ProfileSlot> {
    profiles
        .iter()
        .map(|profile| {
            let column = profile_columns[profile_slot(*profile)];
            ProfileSlot {
                code: profile_code(*profile),
                column: if column == NO_COLUMN {
                    NO_SLOT_COLUMN
                } else {
                    u32::from(column)
                },
                heuristic_cost_per_m: heuristic_cost_per_m[profile_slot(*profile)],
            }
        })
        .collect()
}

/// Format 3's slot bits of build bits ([`format_2_profile_bit`]), for
/// the slots of [`FORMAT_3_SLOT_PROFILES`]: format 2's `Default` bit goes
/// (it always equals `Wheeled`'s, as their mode masks are the same) and
/// the others move down one. The bicycle and truck bits are dropped.
pub fn format_3_profile_bits(format_2_bits: u8) -> u16 {
    u16::from(format_2_bits & crate::sar::ACCESS_PROFILE_BITS) >> 1
}

/// Format 3's slot bits of build bits ([`format_2_profile_bit`]) for a
/// package whose slots are `profiles`, in slot order. Bits of profiles
/// without a slot are dropped.
pub fn slot_bits_of(build_bits: u8, profiles: &[MobilityProfile]) -> u16 {
    profiles
        .iter()
        .enumerate()
        .fold(0u16, |bits, (slot, profile)| {
            if build_bits & format_2_profile_bit(*profile) != 0 {
                bits | (1 << slot)
            } else {
                bits
            }
        })
}

/// The SAR bits of a compiler's edge access word ([`edge_access_word`]):
/// bits 14 and 15, where [`Section::EdgeAccess`] keeps them.
pub const EDGE_ACCESS_SAR_BITS: u16 = 0xC000;

/// A compiler's edge access word: the edge's build bits
/// ([`format_2_profile_bit`]) in bits 0-7 and its SAR bits
/// (`crate::sar::ACCESS_*`, bits 6-7 of format 2's byte) in bits 14-15.
pub fn edge_access_word(build_bits: u8, sar_bits: u8) -> u16 {
    u16::from(build_bits) | (u16::from(sar_bits & !crate::sar::ACCESS_PROFILE_BITS) << 8)
}

/// Format 2's [`Section::EdgeProfileAccess`] byte of an edge access word
/// ([`edge_access_word`]): its format-2 profile bits and its SAR bits.
pub fn format_2_edge_access(word: u16) -> u8 {
    (word as u8 & FORMAT_2_PROFILE_BITS) | ((word & EDGE_ACCESS_SAR_BITS) >> 8) as u8
}

/// [`Section::EdgeAccess`] of a format-2 [`Section::EdgeProfileAccess`]
/// byte: the slot bits ([`format_3_profile_bits`]) and the SAR bits moved
/// from bits 6-7 to 14-15.
pub fn format_3_edge_access(format_2_access: u8) -> u16 {
    format_3_profile_bits(format_2_access)
        | (u16::from(format_2_access & !crate::sar::ACCESS_PROFILE_BITS) << 8)
}

/// How a package's profiles map to its mask bits, stored columns and
/// heuristic costs: format 2's fixed slots, or format 3's
/// [`Section::ProfileSlots`] (where `Default` shares `Wheeled`'s slot and a
/// profile without a slot has bit 0).
#[derive(Debug, Clone, PartialEq)]
pub struct ProfileMap {
    /// Per [`profile_slot`] index.
    bits: [u16; PROFILE_SLOTS],
    columns: [Option<usize>; PROFILE_SLOTS],
    heuristic_cost_per_m: [f64; PROFILE_SLOTS],
    /// The slots the masks' bits number, known profile or not.
    slot_count: usize,
}

impl ProfileMap {
    /// Format 2's fixed slots, with the header's columns and bounds.
    pub fn format_2(
        profile_columns: [u8; PROFILE_SLOTS],
        heuristic_cost_per_m: [f64; PROFILE_SLOTS],
    ) -> Self {
        Self {
            bits: std::array::from_fn(|slot| {
                if slot < FORMAT_2_PROFILE_SLOTS {
                    1 << slot
                } else {
                    0
                }
            }),
            columns: std::array::from_fn(|slot| {
                let column = profile_columns[slot];
                (slot < FORMAT_2_PROFILE_SLOTS && column != NO_COLUMN)
                    .then_some(usize::from(column))
            }),
            heuristic_cost_per_m,
            slot_count: FORMAT_2_PROFILE_SLOTS,
        }
    }

    /// Format 3's slots. A slot whose code this build doesn't know keeps
    /// its bit and matches no profile; a known code may have one slot.
    pub fn format_3(slots: &[ProfileSlot]) -> Result<Self, RoutingPackageError> {
        let invalid = |message: &str| RoutingPackageError::Invalid(message.to_string());
        if slots.len() > MAX_PROFILE_SLOTS {
            return Err(invalid("too many profile slots"));
        }
        let mut map = Self {
            bits: [0; PROFILE_SLOTS],
            columns: [None; PROFILE_SLOTS],
            heuristic_cost_per_m: [0.0; PROFILE_SLOTS],
            slot_count: slots.len(),
        };
        let mut codes = Vec::with_capacity(slots.len());
        for (index, slot) in slots.iter().enumerate() {
            if slot.code == 0 || codes.contains(&slot.code) {
                return Err(invalid("profile slot codes are invalid"));
            }
            codes.push(slot.code);
            if slot.heuristic_cost_per_m.is_nan() || slot.heuristic_cost_per_m < 0.0 {
                return Err(invalid("profile slot heuristic cost is invalid"));
            }
            for profile in KNOWN_PROFILES {
                if profile_code(profile) == slot.code {
                    let at = profile_slot(profile);
                    map.bits[at] = 1 << index;
                    map.columns[at] = (slot.column != NO_SLOT_COLUMN)
                        .then(|| usize::try_from(slot.column).unwrap_or(usize::MAX));
                    map.heuristic_cost_per_m[at] = slot.heuristic_cost_per_m;
                }
            }
        }
        Ok(map)
    }

    /// The profile's bit in the package's masks; 0 when it has no slot.
    #[inline]
    pub fn bit(&self, profile: MobilityProfile) -> u16 {
        self.bits[profile_slot(profile)]
    }

    /// The profile's stored column; `None` when the engine derives its
    /// costs (or it has no slot).
    pub fn column(&self, profile: MobilityProfile) -> Option<usize> {
        self.columns[profile_slot(profile)]
    }

    pub fn heuristic_cost_per_m(&self, profile: MobilityProfile) -> f64 {
        self.heuristic_cost_per_m[profile_slot(profile)]
    }

    /// The number of slots the masks' bits number.
    pub fn slot_count(&self) -> usize {
        self.slot_count
    }

    /// Every bit a mask may set: one per slot.
    pub fn slot_bits(&self) -> u16 {
        ((1u32 << self.slot_count) - 1) as u16
    }

    fn stored_columns(&self) -> impl Iterator<Item = usize> + '_ {
        self.columns.iter().flatten().copied()
    }

    fn heuristic_costs(&self) -> &[f64] {
        &self.heuristic_cost_per_m
    }
}

/// A section of profile masks, one per element: u8 in format 2, u16 slot
/// bits in format 3. Test with a package's [`PackageFile::profile_bit`].
#[derive(Debug, Clone, Copy)]
pub enum ProfileMasks<'g> {
    Narrow(&'g [u8]),
    Wide(&'g [u16]),
}

impl ProfileMasks<'_> {
    #[inline]
    pub fn get(&self, index: usize) -> u16 {
        match self {
            Self::Narrow(masks) => u16::from(masks[index]),
            Self::Wide(masks) => masks[index],
        }
    }

    pub fn len(&self) -> usize {
        match self {
            Self::Narrow(masks) => masks.len(),
            Self::Wide(masks) => masks.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Every mask, widened.
    pub fn iter(&self) -> impl Iterator<Item = u16> + '_ {
        (0..self.len()).map(|index| self.get(index))
    }
}

/// Byte offsets into a byte pool: format 2's u32 sections, format 3's u64
/// ones ([`Section::ShapeStart64`], [`Section::AttrClassStart64`],
/// [`Section::StringStart64`]).
#[derive(Clone, Copy)]
pub enum ByteOffsets<'g> {
    Narrow(&'g [u32]),
    Wide(&'g [u64]),
}

impl Default for ByteOffsets<'_> {
    fn default() -> Self {
        Self::Narrow(&[])
    }
}

impl ByteOffsets<'_> {
    #[inline]
    pub fn get(&self, index: usize) -> Option<u64> {
        match self {
            Self::Narrow(offsets) => offsets.get(index).map(|offset| u64::from(*offset)),
            Self::Wide(offsets) => offsets.get(index).copied(),
        }
    }

    /// The bytes `[offsets[index], offsets[index + 1])` of `pool`, if both
    /// offsets are there and in order inside it.
    #[inline]
    pub fn range(&self, index: usize) -> Option<std::ops::Range<usize>> {
        let start = usize::try_from(self.get(index)?).ok()?;
        let end = usize::try_from(self.get(index.checked_add(1)?)?).ok()?;
        (start <= end).then_some(start..end)
    }

    pub fn len(&self) -> usize {
        match self {
            Self::Narrow(offsets) => offsets.len(),
            Self::Wide(offsets) => offsets.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Every offset, widened.
    pub fn iter(&self) -> impl Iterator<Item = u64> + '_ {
        (0..self.len()).filter_map(|index| self.get(index))
    }

    /// Whether the offsets start at 0, never decrease and end at `len`
    /// (none at all is valid only when `allow_empty`).
    pub fn bound(&self, len: usize, allow_empty: bool) -> bool {
        if self.is_empty() {
            return allow_empty;
        }
        self.get(0) == Some(0)
            && self.iter().zip(self.iter().skip(1)).all(|(a, b)| a <= b)
            && self.get(self.len() - 1) == Some(len as u64)
    }
}

/// Each shared info's costing tuple row: format 2's u16
/// [`Section::SharedInfoCostTuple`], format 3's u32
/// [`Section::SharedInfoCostTuple32`].
#[derive(Clone, Copy)]
pub enum CostTuples<'g> {
    Narrow(&'g [u16]),
    Wide(&'g [u32]),
}

impl Default for CostTuples<'_> {
    fn default() -> Self {
        Self::Narrow(&[])
    }
}

impl CostTuples<'_> {
    #[inline]
    pub fn get(&self, shared: usize) -> usize {
        match self {
            Self::Narrow(rows) => usize::from(rows[shared]),
            Self::Wide(rows) => rows[shared] as usize,
        }
    }

    pub fn len(&self) -> usize {
        match self {
            Self::Narrow(rows) => rows.len(),
            Self::Wide(rows) => rows.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.len()).map(|shared| self.get(shared))
    }
}

/// The profile bits and SAR bits of an edge, as [`Section::EdgeAccess`] has
/// them: slot bits 0-13, SAR bits 14-15. Format 2's slot bits are 0-5.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EdgeAccess(pub u16);

impl EdgeAccess {
    /// The slot bits of the profiles with legal access to the edge.
    #[inline]
    pub fn profiles(self) -> u16 {
        self.0 & !EDGE_ACCESS_SAR_BITS
    }

    /// The SAR bits of the edge, in format 2's places
    /// ([`crate::sar::ACCESS_VEHICLE_PHYSICAL`],
    /// [`crate::sar::ACCESS_WRONG_WAY`]) whatever the format.
    #[inline]
    pub fn sar(self) -> u8 {
        (self.0 >> 8) as u8 & !crate::sar::ACCESS_PROFILE_BITS
    }
}

/// Per barrier node its [`crate::barrier::BarrierAccess`]: u16 in format 2
/// ([`Section::BarrierAccess`]), u32 in format 3
/// ([`Section::BarrierAccess32`]).
#[derive(Debug, Clone, Copy)]
pub enum BarrierAccesses<'g> {
    Narrow(&'g [u16]),
    Wide(&'g [u32]),
}

impl BarrierAccesses<'_> {
    #[inline]
    pub fn get(&self, index: usize) -> crate::barrier::BarrierAccess {
        match self {
            Self::Narrow(access) => crate::barrier::BarrierAccess::from_format_2(access[index]),
            Self::Wide(access) => crate::barrier::BarrierAccess(access[index]),
        }
    }

    pub fn len(&self) -> usize {
        match self {
            Self::Narrow(access) => access.len(),
            Self::Wide(access) => access.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// What [`PackageFile::move_into_place`] puts before the unique part of the
/// name of a package it moved aside.
const REPLACED_INFIX: &str = ".replaced-";

/// [`PackageFile::move_into_place`] when a rename over `path` failed: moves
/// the package at `path` aside, `temp` into its place, and deletes the old
/// one if nothing has it open any more. Puts the old one back if the second
/// rename fails.
fn move_into_place_aside(temp: &Path, path: &Path) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos());
    let mut aside = path.as_os_str().to_owned();
    aside.push(format!(
        "{REPLACED_INFIX}{}-{nanos}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let aside = PathBuf::from(aside);
    std::fs::rename(path, &aside)?;
    if let Err(error) = std::fs::rename(temp, path) {
        let _ = std::fs::rename(&aside, path);
        return Err(error);
    }
    // Fails while an engine still has it mapped; a later call retries.
    let _ = std::fs::remove_file(&aside);
    Ok(())
}

/// Deletes the packages [`move_into_place_aside`] moved aside from `path`
/// that nothing has open any more. Best effort: errors are ignored.
fn remove_replaced(path: &Path) {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return;
    };
    let prefix = format!("{name}{REPLACED_INFIX}");
    let dir = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(unique) = file_name
            .to_str()
            .and_then(|file_name| file_name.strip_prefix(&prefix))
        else {
            continue;
        };
        if !unique.is_empty()
            && unique
                .bytes()
                .all(|byte| byte.is_ascii_digit() || byte == b'-')
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// One section's size and hash, as the section table records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutingPackageSection {
    /// The section's name; `"unknown"` for a format-3 section this build
    /// doesn't know.
    pub name: &'static str,
    /// The format-3 section id (format 2: the slot number).
    pub id: u32,
    pub byte_len: u64,
    pub blake3_hex: String,
}

/// What [`PackageFile::verify`] checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutingPackageVerification {
    /// The package's dataset hash: the identity hash in format 3, the root
    /// checksum in format 2.
    pub dataset_hash: String,
    /// The root checksum.
    pub content_hash: String,
    pub byte_len: u64,
    /// In file order.
    pub sections: Vec<RoutingPackageSection>,
    /// The token that lets [`PackageFile::open_with`] skip the checks this
    /// verify ran, until the file changes ([`PackageValidation::Trusted`]).
    /// `None` when the file changed during the verify or its modification
    /// time can't be read.
    pub trust_token: Option<String>,
}

/// The checks an open runs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum PackageValidation {
    /// Every check of [`PackageFile::open`].
    #[default]
    Full,
    /// A [`RoutingPackageVerification::trust_token`] of the file: when it
    /// matches the file (its root checksum, length and modification time)
    /// and this build's version, the open checks the header, the section
    /// table, the cell tree, the cell directory and the cells of the
    /// coarsest level's top runs, and nothing else; `verify` checked the
    /// rest. Any other token opens with every check.
    Trusted(String),
}

/// The checks an open ran ([`PackageFile::validation`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ValidationMode {
    /// Every check of [`PackageFile::open`].
    #[default]
    Full,
    /// The checks of [`PackageValidation::Trusted`], on a token that matched.
    Trusted,
}

/// What a trust token binds: the root checksum (`content_hash`), the file's
/// length and modification time (`stamp`), and the version of the build
/// whose checks passed. `None` without a modification time. Public for the
/// bundle compile, which opens again the packages its compiles just checked.
#[doc(hidden)]
pub fn trust_token(content_hash: &str, stamp: &std::fs::Metadata) -> Option<String> {
    let modified = stamp
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some(format!(
        "wft1:{content_hash}:{}:{modified}:{}",
        stamp.len(),
        env!("CARGO_PKG_VERSION")
    ))
}

/// Maps the package file at `path`, with its metadata as the open handle
/// sees it.
fn map_package(path: &Path) -> Result<(Mmap, std::fs::Metadata), RoutingPackageError> {
    let file = File::open(path)?;
    let stamp = file.metadata()?;
    // SAFETY: packages are written atomically (temp file + rename, see
    // `move_into_place`) and never modified in place; the mapping is
    // validated before any use. `File::open` shares delete access on
    // Windows, which lets a newer package be moved into place while this
    // one stays mapped.
    let map = unsafe { Mmap::map(&file)? };
    Ok((map, stamp))
}

impl PackageFile {
    /// Whether the edge id lookup has been built (by a request that names an
    /// edge id: blocks, overlays, multipliers, opened edges, hints).
    pub fn edge_id_lookup_built(&self) -> bool {
        self.edge_id_lookup.get().is_some()
    }

    /// Opens a package: checks the header, the root checksum over the header
    /// and section table, and every section's bounds and structure. Sections
    /// are not hashed (see [`Self::verify`]). An older package format is
    /// `Outdated`.
    pub fn open(path: &Path) -> Result<Self, RoutingPackageError> {
        Self::from_storage(Storage::Mapped(map_package(path)?.0), true)
    }

    /// Opens a package with the checks `validation` names. A trust token
    /// that doesn't match the file (it changed since the verify, or another
    /// build verified it) opens with every check, as [`Self::open`];
    /// [`Self::validation`] says which ran. On a token that matches, the
    /// open reads the header, the section table, the cell tree and
    /// directory and the top cells: O(cells), not O(file).
    pub fn open_with(
        path: &Path,
        validation: &PackageValidation,
    ) -> Result<Self, RoutingPackageError> {
        let mut graph = Self::open_deferred(path, validation)?;
        if graph.deferred.take().is_some() && graph.check_trusted().is_err() {
            graph.validation = ValidationMode::Full;
            graph.check_sections()?;
        }
        Ok(graph)
    }

    /// [`Self::open_with`], except that on a trust token that matches the
    /// open reads the header, the section table and the package's
    /// parameters, and leaves the checks of the cell tree, the cell
    /// directory and the top cells to [`Self::check_deferred`]. Those read a
    /// few megabytes spread over a package of two million edges, which adds
    /// up for a host that opens hundreds of packages and routes on a few.
    /// Call `check_deferred` before the first route on the package.
    pub fn open_deferred(
        path: &Path,
        validation: &PackageValidation,
    ) -> Result<Self, RoutingPackageError> {
        let PackageValidation::Trusted(token) = validation else {
            return Self::open(path);
        };
        let (map, stamp) = map_package(path)?;
        let mut graph = Self::from_storage(Storage::Mapped(map), false)?;
        if trust_token(&graph.content_hash, &stamp).as_deref() == Some(token.as_str()) {
            graph.validation = ValidationMode::Trusted;
            graph.deferred = Some(OnceLock::new());
        } else {
            graph.check_sections()?;
        }
        Ok(graph)
    }

    /// Runs the checks [`Self::open_deferred`] left, on the first call;
    /// later calls return what they found. Nothing to do on a package
    /// opened any other way.
    pub fn check_deferred(&self) -> Result<(), RoutingPackageError> {
        let Some(deferred) = &self.deferred else {
            return Ok(());
        };
        if let Some(found) = deferred.get() {
            return found.clone().map_err(RoutingPackageError::Invalid);
        }
        // Not inside `get_or_init`: the checks run on rayon's threads, and
        // one that waits for them can pick up another route that needs the
        // same package checked.
        let found = self.check_trusted().map_err(|error| match error {
            RoutingPackageError::Invalid(what) => what,
            other => other.to_string(),
        });
        deferred
            .get_or_init(|| found)
            .clone()
            .map_err(RoutingPackageError::Invalid)
    }

    /// Every check `open` runs on the sections, on a package parsed without
    /// them.
    fn check_sections(&self) -> Result<(), RoutingPackageError> {
        self.validate()?;
        self.validate_request_sections()
    }

    /// Appends `turns` to the finished format-3 package at `path`, which must
    /// hold none yet: the sections go where the table was, and the table
    /// and header are written anew, so nothing else is read or moved and the
    /// file is what a writer holding every section would have written. Not
    /// atomic: a failure leaves a file that doesn't open, so call it on a
    /// file not in place yet ([`Self::move_into_place`]), and one no
    /// [`PackageFile`] has mapped. Returns the bytes added.
    pub fn append_turn_metrics(
        path: &Path,
        turns: &crate::turn_metric::TurnMetrics,
    ) -> Result<u64, RoutingPackageError> {
        use std::io::{Read, Seek, SeekFrom};
        let invalid = |what: &str| {
            Err(RoutingPackageError::Unsupported(format!(
                "stored turn metrics {what}"
            )))
        };
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)?;
        let old_len = file.metadata()?.len();
        let file_len = usize::try_from(old_len)
            .map_err(|_| RoutingPackageError::Unsupported("the package is too large".into()))?;
        let mut header = vec![0u8; HEADER_FIXED_BYTES.min(file_len)];
        file.read_exact(&mut header)?;
        let mut table = Vec::new();
        let parsed = parse_header(&header, file_len, |offset, len| {
            table = vec![0u8; len];
            file.seek(SeekFrom::Start(offset as u64))?;
            file.read_exact(&mut table)?;
            Ok(table.clone())
        })?;
        if parsed.version < 3 || !parsed.layout.nodes_by_rank {
            return invalid("need a format-3 package with nodes numbered by rank");
        }
        if turns.metrics.is_empty() || turns.revision == 0 {
            return invalid("need a metric and a turn cost revision");
        }
        let first_id = Section::TurnRank.id();
        let (table_offset, table_len) = parsed.table;
        if parsed.entries.iter().any(|entry| entry.id >= first_id)
            || (table_offset + table_len).next_multiple_of(SECTION_ALIGN) != file_len
        {
            return invalid("go after every other section, once");
        }
        // Writes a section where the last one ended, and its entry.
        let mut out = std::io::BufWriter::with_capacity(1 << 20, file);
        out.seek(SeekFrom::Start(table_offset as u64))?;
        let mut at = table_offset;
        let mut added = 0u32;
        let mask = turns.mask();
        let mut put = |section: Section, param: u32, parts: &[&[u8]]| -> std::io::Result<()> {
            let mut hasher = blake3::Hasher::new();
            let mut len = 0;
            for part in parts {
                hasher.update(part);
                out.write_all(part)?;
                len += part.len();
            }
            table.extend_from_slice(&section.id().to_le_bytes());
            table.extend_from_slice(&param.to_le_bytes());
            table.extend_from_slice(&section.format_3_flags().to_le_bytes());
            table.extend_from_slice(&(section.element_bytes() as u32).to_le_bytes());
            table.extend_from_slice(&(at as u64).to_le_bytes());
            table.extend_from_slice(&(len as u64).to_le_bytes());
            table.extend_from_slice(hasher.finalize().as_bytes());
            let end = at + len;
            at = end.next_multiple_of(SECTION_ALIGN);
            out.write_all(&[0u8; SECTION_ALIGN][..at - end])?;
            added += 1;
            Ok(())
        };
        put(Section::TurnRank, turns.revision, &[pod_bytes(&turns.rank)])?;
        put(Section::TurnParent, mask, &[pod_bytes(&turns.parent)])?;
        let parts = turns.directions().map(|arcs| pod_bytes(&arcs.first));
        put(Section::TurnArcFirst, mask, &parts.collect::<Vec<_>>())?;
        let parts = turns.directions().map(|arcs| pod_bytes(&arcs.head));
        put(Section::TurnArcHead, mask, &parts.collect::<Vec<_>>())?;
        let parts = turns.directions().map(|arcs| pod_bytes(&arcs.weight));
        put(Section::TurnArcWeight, mask, &parts.collect::<Vec<_>>())?;
        let table_offset = at;
        out.write_all(&table)?;
        let end = table_offset + table.len();
        let len = end.next_multiple_of(SECTION_ALIGN);
        out.write_all(&[0u8; SECTION_ALIGN][..len - end])?;
        let entries = parsed.entries.len() as u32 + added;
        header[HEADER_SECTION_COUNT..HEADER_SECTION_COUNT + 4]
            .copy_from_slice(&entries.to_le_bytes());
        header[HEADER_V3_TABLE_OFFSET..HEADER_V3_TABLE_OFFSET + 8]
            .copy_from_slice(&(table_offset as u64).to_le_bytes());
        let root = root_checksum(&header, HEADER_V3_ROOT_CHECKSUM, &table);
        header[HEADER_V3_ROOT_CHECKSUM..HEADER_V3_ROOT_CHECKSUM + 32]
            .copy_from_slice(root.as_bytes());
        out.seek(SeekFrom::Start(0))?;
        out.write_all(&header)?;
        let file = out.into_inner().map_err(|error| error.into_error())?;
        file.sync_all()?;
        Ok(len as u64 - old_len)
    }

    /// The checks the open ran.
    pub fn validation(&self) -> ValidationMode {
        self.validation
    }

    /// What a trusted open checks besides the header and table, which
    /// parsing them checks: the cell tree, the cell directory's structure
    /// and the cells of the coarsest level's top runs (the separators no
    /// cell holds, which a route's search reaches first).
    fn check_trusted(&self) -> Result<(), RoutingPackageError> {
        // The directory's check reads the adjacency at every cell's start.
        self.read_ahead_pages::<u32>(
            Section::NodeFirstOut,
            self.stored_cell_entries()
                .flatten()
                .map(|entry| entry.node_start as usize),
        );
        if self.layout.nodes_by_rank
            && !crate::cch_order::is_cell_tree(&self.cell_tree(), self.counts.node_count)
        {
            return Err(RoutingPackageError::Invalid(
                "the cell tree is invalid".into(),
            ));
        }
        self.check_edge_classes()?;
        self.check_cell_directory()?;
        let Some(directory) = self.cell_directory() else {
            return Ok(());
        };
        let Some(top) = directory.level_count().checked_sub(1) else {
            return Ok(());
        };
        let top_runs = || {
            let entries = directory.level(top).iter().enumerate();
            entries
                .filter(|(_, entry)| !entry.is_cell())
                .map(|(index, _)| index)
        };
        for index in top_runs() {
            self.read_ahead_ranges(&directory.ranges(top, index));
        }
        // A twin can lie anywhere in the package, and its edge is checked
        // against it.
        let fields = self.edge_fields();
        let twins = top_runs()
            .flat_map(|index| directory.ranges(top, index).edges)
            .map(|edge| fields.twin(edge as usize))
            .filter(|twin| *twin != NO_TWIN)
            .map(|twin| twin as usize)
            .collect::<Vec<_>>();
        self.read_ahead_pages::<u32>(Section::EdgeSharedInfo, twins.iter().copied());
        if self.layout.packed_edges {
            self.read_ahead_pages::<EdgeBlock>(
                Section::EdgeBlocks,
                twins.iter().map(|twin| twin / crate::edges::BLOCK_EDGES),
            );
        } else {
            for section in [Section::EdgeTwin, Section::EdgeTarget] {
                self.read_ahead_pages::<u32>(section, twins.iter().copied());
            }
        }
        for index in top_runs() {
            self.check_cell(&directory, top, index)?;
        }
        Ok(())
    }

    /// Asks the system to start reading `elements` of `section`, where the
    /// package is a mapped file and the platform has such a hint
    /// (`madvise`): a check of ranges in many sections then waits for the
    /// disk about once rather than at each of them. Out of range elements
    /// are left out.
    fn read_ahead<T>(&self, section: Section, elements: Range<usize>) {
        #[cfg(unix)]
        if let Storage::Mapped(map) = &self.storage {
            let (offset, len) = self.sections[section as usize];
            let size = std::mem::size_of::<T>();
            let start = elements.start.saturating_mul(size).min(len);
            let end = elements.end.saturating_mul(size).min(len);
            if start < end {
                let _ = map.advise_range(memmap2::Advice::WillNeed, offset + start, end - start);
            }
        }
        #[cfg(not(unix))]
        let _ = (section, elements, std::mem::size_of::<T>());
    }

    /// [`Self::read_ahead`] of the pages that hold `elements` of `section`.
    /// Elements far from each other each cost a fault otherwise, which reads
    /// far more around it than its page.
    fn read_ahead_pages<T>(&self, section: Section, elements: impl Iterator<Item = usize>) {
        let page_elements = 4096 / size_of::<T>();
        let mut pages = elements
            .map(|element| element / page_elements)
            .collect::<Vec<_>>();
        pages.sort_unstable();
        pages.dedup();
        for run in pages.chunk_by(|a, b| a + 1 == *b) {
            self.read_ahead::<T>(
                section,
                run[0] * page_elements..(run[run.len() - 1] + 1) * page_elements,
            );
        }
    }

    /// Hints for reading parts of the package before they are used.
    #[doc(hidden)]
    pub fn ahead(&self) -> crate::read_ahead::ReadAhead<'_> {
        #[cfg(unix)]
        return crate::read_ahead::ReadAhead::new(match &self.storage {
            Storage::Mapped(map) => Some(map),
            Storage::Owned(_) => None,
        });
        #[cfg(not(unix))]
        crate::read_ahead::ReadAhead::new()
    }

    /// [`Self::read_ahead`] of what [`Self::check_cell`] reads of an entry
    /// with `ranges`.
    fn read_ahead_ranges(&self, ranges: &crate::cell_directory::CellRanges) {
        let range = |r: &Range<u64>| r.start as usize..r.end as usize;
        let (nodes, edges) = (range(&ranges.nodes), range(&ranges.edges));
        let shared = range(&ranges.shared);
        self.read_ahead::<u16>(Section::NodeSourceIdHigh, nodes.clone());
        self.read_ahead::<u32>(Section::NodeSourceIdLow, nodes.clone());
        for section in [Section::EdgeSharedInfo, Section::EdgeLength] {
            self.read_ahead::<u32>(section, edges.clone());
        }
        // Whichever of the two the package has.
        self.read_ahead::<EdgeBlock>(Section::EdgeBlocks, PackedEdges::blocks_of(edges.clone()));
        for section in [Section::EdgeTarget, Section::EdgeTwin] {
            self.read_ahead::<u32>(section, edges.clone());
        }
        self.read_ahead::<u16>(Section::EdgeHeadingStart, edges.clone());
        for section in [Section::EdgeJunction, Section::EdgeRoadRank] {
            self.read_ahead::<u8>(section, edges.clone());
        }
        for column in 0..self.counts.column_count {
            let base = column * self.counts.edge_count;
            for section in [Section::EdgeCost, Section::EdgeDuration] {
                self.read_ahead::<f32>(section, base + edges.start..base + edges.end);
            }
        }
        self.read_ahead::<u8>(Section::SharedInfoLegalReason, shared.clone());
        match self.cost_tuples() {
            CostTuples::Narrow(_) => {
                self.read_ahead::<u16>(Section::SharedInfoCostTuple, shared);
            }
            CostTuples::Wide(_) => {
                self.read_ahead::<u32>(Section::SharedInfoCostTuple32, shared);
            }
        }
        for words in crate::search_arcs::words_of(
            self.slice::<u32>(Section::CchSearchArcs),
            self.cch_search_columns,
            self.counts.node_count,
            nodes.clone(),
        ) {
            self.read_ahead::<u32>(Section::CchSearchArcs, words);
        }
        let first_up = self.slice::<u64>(Section::CchFirstUp);
        self.read_ahead::<u64>(Section::CchFirstUp, nodes.start..nodes.end + 1);
        if let (Some(start), Some(end)) = (first_up.get(nodes.start), first_up.get(nodes.end)) {
            let (start, end) = (*start as usize, *end as usize);
            self.read_ahead::<u32>(Section::CchUpHead, start..end);
            let arcs = self.slice::<u32>(Section::CchUpHead).len();
            let blocks = self.slice::<f32>(Section::CchMetric).len();
            for block in 0..blocks.checked_div(arcs).unwrap_or(0) {
                let base = block * arcs;
                self.read_ahead::<f32>(Section::CchMetric, base + start..base + end);
            }
        }
    }

    /// Opens a package held in memory.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, RoutingPackageError> {
        Self::from_storage(Self::owned(bytes), true)
    }

    /// A package held in memory with its header and table parsed but none
    /// of `open`'s checks of the sections run, for tests of the range
    /// checks ([`Self::check_cell`]) and fuzzing. Nothing may route on it:
    /// the searches index by the sections unchecked.
    #[doc(hidden)]
    pub fn from_bytes_unvalidated(bytes: &[u8]) -> Result<Self, RoutingPackageError> {
        Self::from_storage(Self::owned(bytes), false)
    }

    /// 8-byte aligned storage holding a copy of `bytes`.
    fn owned(bytes: &[u8]) -> Storage {
        Storage::Owned(PackageBytes::copy_from_slice(bytes))
    }

    /// Opens a package from `source` with the checks `validation` names. A
    /// file opens as [`Self::open_with`] does. Bytes in memory open with
    /// every check of [`Self::open`] whatever `validation` says: a trust
    /// token binds a file's length and modification time, which bytes don't
    /// have. They are not copied again.
    pub fn open_source(
        source: PackageSource,
        validation: &PackageValidation,
    ) -> Result<Self, RoutingPackageError> {
        match source {
            PackageSource::Path(path) => Self::open_with(&path, validation),
            PackageSource::Bytes(bytes) => Self::from_storage(Storage::Owned(bytes), true),
        }
    }

    /// Checks a package file end to end: the header, the root checksum, every
    /// section's hash against the section table, zero padding, the length,
    /// and the sections' structure. Reads the whole file once; meant for the
    /// install-time check of a package that came over a network.
    pub fn verify(path: &Path) -> Result<RoutingPackageVerification, RoutingPackageError> {
        use std::io::{Seek, SeekFrom};
        let mut file = File::open(path)?;
        let stamp = file.metadata()?;
        let byte_len = stamp.len();
        let file_len = usize::try_from(byte_len)
            .map_err(|_| RoutingPackageError::Invalid("file exceeds the address space".into()))?;
        let mut prefix = vec![0u8; HEADER_FIXED_BYTES.min(file_len)];
        file.read_exact(&mut prefix)?;
        let header = parse_header(&prefix, file_len, |offset, len| {
            let mut table = vec![0u8; len];
            file.seek(SeekFrom::Start(offset as u64))?;
            file.read_exact(&mut table)?;
            Ok(table)
        })?;
        // The table and the sections in file order, with the padding between
        // them; the table itself is covered by the root checksum.
        let mut regions = header
            .entries
            .iter()
            .map(|entry| (entry.offset, entry.len, Some(entry)))
            .chain(std::iter::once((header.table.0, header.table.1, None)))
            .collect::<Vec<_>>();
        regions.sort_by_key(|(offset, len, _)| (*offset, *offset + *len));
        file.seek(SeekFrom::Start(HEADER_FIXED_BYTES as u64))?;
        let mut sections = Vec::with_capacity(header.entries.len());
        let mut at = HEADER_FIXED_BYTES;
        let mut buffer = vec![0u8; 1 << 20];
        let skip_padding = |file: &mut File, at: &mut usize, to: usize| {
            let mut padding = vec![0u8; to - *at];
            file.read_exact(&mut padding)?;
            if padding.iter().any(|byte| *byte != 0) {
                return Err(RoutingPackageError::Invalid(
                    "section padding is not zero".into(),
                ));
            }
            *at = to;
            Ok(())
        };
        for (offset, len, entry) in regions {
            skip_padding(&mut file, &mut at, offset)?;
            let mut hasher = blake3::Hasher::new();
            let mut remaining = len;
            while remaining > 0 {
                let chunk = remaining.min(buffer.len());
                file.read_exact(&mut buffer[..chunk])?;
                hasher.update(&buffer[..chunk]);
                remaining -= chunk;
            }
            at += len;
            let Some(entry) = entry else {
                continue;
            };
            let hash = hasher.finalize();
            let name = entry.section.map_or("unknown", Section::name);
            if hash.as_bytes() != &entry.hash {
                return Err(RoutingPackageError::Invalid(format!(
                    "section {name} (id {}) does not match its checksum",
                    entry.id
                )));
            }
            sections.push(RoutingPackageSection {
                name,
                id: entry.id,
                byte_len: len as u64,
                blake3_hex: hash.to_hex().to_string(),
            });
        }
        skip_padding(&mut file, &mut at, file_len)?;
        // Structure (bounds, monotone offsets, index ranges) on the hashed bytes.
        let graph = Self::open(path)?;
        graph.check_stored_potentials_exact()?;
        graph.check_cell_directory_exact()?;
        graph.check_portals_exact()?;
        // The file `open` mapped is the one hashed if the path still names a
        // file of the same length and modification time.
        let unchanged = std::fs::metadata(path).is_ok_and(|now| {
            now.len() == stamp.len() && now.modified().ok() == stamp.modified().ok()
        });
        let trust_token = trust_token(&graph.content_hash, &stamp).filter(|_| unchanged);
        Ok(RoutingPackageVerification {
            dataset_hash: graph.dataset_hash,
            content_hash: graph.content_hash,
            byte_len,
            sections,
            trust_token,
        })
    }

    /// Writes `bytes` to `path` atomically (tests).
    #[doc(hidden)]
    pub fn write_file(path: &Path, bytes: &[u8]) -> Result<(), RoutingPackageError> {
        Self::write_atomically(path, |file| file.write_all(bytes))
    }

    /// Streams `writer`'s encoding to `path` atomically (a temp file of its
    /// own, [`crate::temp_file::create_beside`], then a rename).
    pub fn write_encoded(path: &Path, writer: &PackageWriter) -> Result<(), RoutingPackageError> {
        Self::write_atomically(path, |file| {
            let mut buffered = std::io::BufWriter::with_capacity(1 << 20, file);
            writer.write_to(&mut buffered)?;
            buffered.flush()
        })
    }

    fn write_atomically(
        path: &Path,
        write: impl FnOnce(&mut File) -> std::io::Result<()>,
    ) -> Result<(), RoutingPackageError> {
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            std::fs::create_dir_all(parent)?;
        }
        let (temp, file) = crate::temp_file::create_beside(path, "tmp")?;
        let result = (|| {
            let mut file = file;
            write(&mut file)?;
            file.sync_all()?;
            drop(file);
            Self::move_into_place(&temp, path)
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&temp);
        }
        Ok(result?)
    }

    /// Moves a finished package from `temp` onto `path`, replacing the file
    /// there even while it is open.
    ///
    /// A rename does that on Linux, macOS, and Windows on NTFS and ReFS
    /// (std renames with POSIX semantics there): an engine that has the old
    /// file open keeps reading it until it closes. Where Windows can't rename
    /// with POSIX semantics (FAT32, exFAT, some network shares), a rename over
    /// a memory-mapped package fails with "Access is denied". There the open
    /// package is renamed aside instead to
    /// `<name>.replaced-<unique>` (allowed: packages are opened with delete
    /// sharing, see [`Self::open`]), the new one takes its place, and the old
    /// one is deleted as soon as nothing has it open: at once if it can be,
    /// otherwise by the next call for the same `path`. Between the two
    /// renames `path` is briefly missing, so an open at that moment fails
    /// with not found. A process that opened the package without delete
    /// sharing (outside Wayfarer) still blocks the replacement.
    pub fn move_into_place(temp: &Path, path: &Path) -> std::io::Result<()> {
        remove_replaced(path);
        match std::fs::rename(temp, path) {
            Err(error)
                if cfg!(windows)
                    && error.kind() == std::io::ErrorKind::PermissionDenied
                    && path.is_file() =>
            {
                move_into_place_aside(temp, path)
            }
            result => result,
        }
    }

    fn from_storage(storage: Storage, validate: bool) -> Result<Self, RoutingPackageError> {
        let bytes = storage.bytes();
        if !(bytes.as_ptr() as usize).is_multiple_of(8) {
            return Err(RoutingPackageError::Invalid(
                "storage is not 8-byte aligned".into(),
            ));
        }
        let header = parse_header(bytes, bytes.len(), |offset, len| {
            Ok(bytes[offset..offset + len].to_vec())
        })?;
        Self::from_parsed(storage, header, validate)
    }

    /// The package whose sections lie in `storage` where `header` says.
    fn from_parsed(
        storage: Storage,
        header: ParsedHeader,
        validate: bool,
    ) -> Result<Self, RoutingPackageError> {
        let bytes = storage.bytes();
        let section_bytes = |section: Section| {
            let (offset, len) = header.sections[section as usize];
            &bytes[offset..offset + len]
        };
        let mut metadata =
            serde_json::from_slice::<RoutingPackageMetadata>(section_bytes(Section::Metadata))
                .map_err(|error| RoutingPackageError::Invalid(format!("metadata: {error}")))?;
        let params = if header.version >= 3 {
            // The JSON is informational: queries read the parameters.
            let params = PackageParams::from_section(section_bytes(Section::PackageParams))?;
            metadata.costing_model_version = params.costing_model_version;
            metadata.sar = params.sar;
            metadata.mode_mask_union = params.mode_mask_union;
            params
        } else {
            let meta = section_bytes(Section::RequestMeta);
            let word = |at: usize| {
                meta.get(at * 8..at * 8 + 8)
                    .map(|word| u64::from_le_bytes(word.try_into().unwrap()))
            };
            if meta.len() != crate::request::META_LEN * 8
                || word(0) != Some(crate::request::REQUEST_LAYOUT)
            {
                return Err(RoutingPackageError::Invalid(
                    "request metadata is missing or of another layout".into(),
                ));
            }
            PackageParams {
                costing_model_version: metadata.costing_model_version,
                sar: metadata.sar,
                mode_mask_union: metadata.mode_mask_union,
                default_component: u32::try_from(word(3).unwrap_or_default()).map_err(|_| {
                    RoutingPackageError::Invalid("request sections are inconsistent".into())
                })?,
                reach_cap: word(5).unwrap_or_default(),
                request_grid_spacing: None,
                time_zone: None,
                attribute_groups: crate::AttributeGroups::NONE,
            }
        };
        let profiles = if header.version >= 3 {
            let slots = section_bytes(Section::ProfileSlots)
                .as_chunks::<PROFILE_SLOT_BYTES>()
                .0
                .iter()
                .map(ProfileSlot::from_bytes)
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| RoutingPackageError::Invalid("profile slots are invalid".into()))?;
            ProfileMap::format_3(&slots)?
        } else {
            ProfileMap::format_2(header.profile_columns, header.heuristic_cost_per_m)
        };
        let region = if header.version >= 3 {
            let bytes = section_bytes(Section::RegionInfo);
            let bytes = <&[u8; REGION_INFO_BYTES]>::try_from(bytes).map_err(|_| {
                RoutingPackageError::Invalid("a format-3 package holds one region info".into())
            })?;
            let region = RegionInfo::from_bytes(bytes);
            let unknown_flags = region.flags & !REGION_HAS_NODE_OWNER;
            if unknown_flags != 0 {
                return Err(RoutingPackageError::TooNew(format!(
                    "the package needs region flags {unknown_flags:#x}, which this build doesn't read"
                )));
            }
            let has_node_owner = header.sections[Section::NodeOwner as usize] != (0, 0);
            if (region.flags & REGION_HAS_NODE_OWNER != 0) != has_node_owner {
                return Err(RoutingPackageError::Invalid(
                    "region info and the node owner section disagree".into(),
                ));
            }
            if !region.extent_is_valid(header.counts.node_count) {
                return Err(RoutingPackageError::Invalid(
                    "region extent is invalid".into(),
                ));
            }
            Some(region)
        } else {
            None
        };
        if !params.attribute_groups.leg_groups().is_empty() && header.leg_attrs_revision < 2 {
            return Err(RoutingPackageError::Invalid(
                "the package lists attribute groups its attribute classes can't hold".into(),
            ));
        }
        let graph = Self {
            storage,
            counts: header.counts,
            layout: header.layout,
            sections: header.sections,
            dataset_hash: header.identity_hash_hex,
            content_hash: header.root_checksum_hex,
            unknown_sections: header.unknown_sections,
            leg_attrs_revision: header.leg_attrs_revision,
            cch_metric_columns: header.cch_metric_columns,
            cch_search_columns: header.cch_search_columns,
            cch_search_slopes: header.cch_search_slopes,
            portal_bound_columns: header.portal_bound_columns,
            turn_revision: header.turn_revision,
            turn_metrics: header.turn_metrics,
            metadata,
            params,
            profiles,
            format_version: header.version,
            edge_id_lookup: OnceLock::new(),
            region,
            osm_node_lookup: OnceLock::new(),
            validation: ValidationMode::Full,
            deferred: None,
        };
        if validate {
            graph.validate()?;
            graph.validate_request_sections()?;
            if graph.params.time_zone.is_some() && graph.time_zone().is_none() {
                return Err(RoutingPackageError::Invalid(
                    "the package's time zone is not a POSIX TZ rule".into(),
                ));
            }
        }
        Ok(graph)
    }

    /// A section's bytes, whatever its element size (for sections of
    /// records decoded one by one).
    fn section_raw(&self, section: Section) -> &[u8] {
        let (offset, len) = self.sections[section as usize];
        &self.storage.bytes()[offset..offset + len]
    }

    pub fn slice<T: Pod>(&self, section: Section) -> &[T] {
        let (offset, len) = self.sections[section as usize];
        debug_assert_eq!(
            std::mem::size_of::<T>(),
            SECTION_ELEMENT_BYTES[section as usize]
        );
        let bytes = &self.storage.bytes()[offset..offset + len];
        // SAFETY: offsets are 64-byte aligned within 8-byte-aligned storage,
        // lengths are multiples of the element size (checked at open), and every
        // `Pod` type accepts any bit pattern.
        unsafe {
            std::slice::from_raw_parts(bytes.as_ptr().cast::<T>(), len / std::mem::size_of::<T>())
        }
    }

    fn validate(&self) -> Result<(), RoutingPackageError> {
        let invalid = |message: &str| Err(RoutingPackageError::Invalid(message.to_string()));
        let c = self.counts;
        // Counts come straight from the header: every size derived from them
        // is checked arithmetic, and one that overflows matches no section.
        let expect = |section: Section, elements: Option<usize>| {
            elements
                .and_then(|elements| elements.checked_mul(SECTION_ELEMENT_BYTES[section as usize]))
                == Some(self.sections[section as usize].1)
        };
        let mul = |a: usize, b: usize| a.checked_mul(b);
        let plus_one = |a: usize| a.checked_add(1);
        let stored_nodes = if self.layout.node_e7_derived {
            0
        } else {
            c.node_count
        };
        let lat_lng = self.slice::<f64>(Section::NodeLatLng).len();
        self.check_piece_kinds()?;
        // Costing inputs per costing tuple.
        let cost_rows = self.slice::<u8>(Section::SharedInfoCostFlags).len();
        // Name and ref tokens per attribute class (classes are checked
        // against the shared infos with the request sections).
        let token_rows = self
            .byte_offsets(Section::AttrClassStart, Section::AttrClassStart64)
            .len()
            .saturating_sub(1);
        // Format 3 implies the edge ids and drops format 1's reserved slots.
        let format_3 = self.format_version >= 3;
        let reserved_words = if format_3 {
            Some(0)
        } else {
            c.column_count.checked_mul(c.node_count.div_ceil(64))
        };
        let stored_edge_ids = if format_3 { 0 } else { c.edge_count };
        let source_ids = if format_3 { c.node_count } else { 0 };
        let (simple_mask, complex_mask, edge_access) = if format_3 {
            (
                Section::SimpleMask16,
                Section::ComplexMask16,
                Section::EdgeAccess,
            )
        } else {
            (
                Section::SimpleMask,
                Section::ComplexMask,
                Section::EdgeProfileAccess,
            )
        };
        // The edge fields in arrays, or packed.
        let packed = self.layout.packed_edges;
        let wide = |elements: usize| Some(if packed { 0 } else { elements });
        let blocks = if packed {
            c.edge_count.div_ceil(crate::edges::BLOCK_EDGES)
        } else {
            0
        };
        let classes = self.slice::<u64>(Section::EdgeClassFields).len();
        let fixed = [
            (Section::NodeFirstOut, plus_one(c.node_count)),
            (Section::NodeXyzFixed, mul(c.node_count, 3)),
            (Section::NodeLatE7, Some(stored_nodes)),
            (Section::NodeLngE7, Some(stored_nodes)),
            (Section::EdgeTarget, wide(c.edge_count)),
            (Section::EdgeId, Some(stored_edge_ids)),
            (Section::EdgeLength, Some(c.edge_count)),
            (Section::EdgeSharedInfo, Some(c.edge_count)),
            (Section::EdgeHeadingStart, Some(c.edge_count)),
            (Section::EdgeFlags, wide(c.edge_count)),
            (Section::EdgeRoadRank, wide(c.edge_count)),
            (Section::EdgeCost, mul(c.edge_count, c.column_count)),
            (
                Section::EdgeDuration,
                mul(c.edge_count, c.column_count).and_then(wide),
            ),
            (Section::EdgeBlocks, Some(blocks)),
            (Section::EdgeClassPace, mul(classes, c.column_count)),
            (Section::SharedInfoWay, Some(c.shared_info_count)),
            (Section::SharedInfoName, Some(token_rows)),
            (Section::SharedInfoRef, Some(token_rows)),
            (Section::SharedInfoRouteRefStart, plus_one(token_rows)),
            (Section::SimpleFrom, Some(c.simple_restriction_count)),
            (Section::SimpleTo, Some(c.simple_restriction_count)),
            (Section::SimpleVia, Some(c.simple_restriction_count)),
            (simple_mask, Some(c.simple_restriction_count)),
            (Section::ComplexTo, Some(c.complex_restriction_count)),
            (complex_mask, Some(c.complex_restriction_count)),
            (
                Section::ComplexPrefixStart,
                plus_one(c.complex_restriction_count),
            ),
            (Section::EdgeTwin, wide(c.edge_count)),
            (edge_access, wide(c.edge_count)),
            (Section::Reserved1, Some(0)),
            (Section::Reserved2, Some(0)),
            (Section::Reserved3, Some(0)),
            (Section::Reserved4, Some(0)),
            (Section::Reserved5, reserved_words),
            (Section::Reserved6, reserved_words),
            (Section::Reserved7, reserved_words),
            (Section::Reserved8, reserved_words),
            (Section::Reserved9, Some(0)),
            (Section::Reserved10, reserved_words),
            (Section::Reserved11, reserved_words),
            (Section::Reserved12, Some(0)),
            (Section::ComplexFirst, Some(c.complex_restriction_count)),
            (Section::ComplexByFirst, Some(c.complex_restriction_count)),
            (
                if format_3 {
                    Section::ShapeStart64
                } else {
                    Section::ShapeStart
                },
                plus_one(c.shared_info_count.div_ceil(SHAPE_START_STRIDE)),
            ),
            (Section::SharedInfoCostFlags, Some(cost_rows)),
            (Section::SharedInfoCostClasses, Some(cost_rows)),
            (Section::SharedInfoSpeeds, mul(cost_rows, 3)),
            (Section::EdgeInferredSpeed, wide(c.edge_count)),
            (
                if format_3 {
                    Section::SharedInfoCostTuple32
                } else {
                    Section::SharedInfoCostTuple
                },
                Some(c.shared_info_count),
            ),
            (Section::SharedInfoLegalReason, Some(c.shared_info_count)),
            (Section::EdgeJunction, wide(c.edge_count)),
            (Section::NodeSourceIdLow, Some(source_ids)),
            (Section::NodeSourceIdHigh, Some(source_ids)),
            (Section::RegionInfo, Some(usize::from(format_3))),
        ];
        if fixed
            .iter()
            .any(|(section, count)| !expect(*section, *count))
        {
            return invalid("section length does not match header counts");
        }
        if RESERVED_ZERO_SECTIONS.iter().any(|section| {
            let (offset, len) = self.sections[*section as usize];
            !all_of(&self.storage.bytes()[offset..offset + len], |byte| {
                *byte == 0
            })
        }) {
            return invalid("reserved section is not zero");
        }
        let nodes = self.slice::<u32>(Section::NodeLatLngNodes);
        if lat_lng != nodes.len() * 2
            || nodes.windows(2).any(|pair| pair[0] >= pair[1])
            || nodes
                .last()
                .is_some_and(|node| *node as usize >= c.node_count)
        {
            return invalid("exact node positions are invalid");
        }
        let tuples = cost_rows;
        let max_tuples = if format_3 {
            MAX_COST_TUPLES_3
        } else {
            MAX_COST_TUPLES
        };
        if tuples > max_tuples || (c.shared_info_count > 0 && tuples == 0) {
            return invalid("costing tuples are invalid");
        }
        let wide_shared = self.slice::<u32>(Section::SharedInfoWayWideShared);
        if wide_shared.len() != self.slice::<i64>(Section::SharedInfoWayWide).len()
            || wide_shared.windows(2).any(|pair| pair[0] >= pair[1])
            || wide_shared
                .last()
                .is_some_and(|shared| *shared as usize >= c.shared_info_count)
        {
            return invalid("wide way ids are invalid");
        }
        if !self.metadata.sar.is_valid() {
            return invalid("sar minimum factors are invalid");
        }
        let barrier_nodes = self.slice::<u32>(Section::BarrierNode);
        let barrier_classes = self.slice::<u8>(Section::BarrierClass);
        let barrier_access = self.barrier_accesses();
        let slot_count = self.profiles.slot_count();
        if barrier_nodes.len() != barrier_classes.len()
            || barrier_nodes.len() != barrier_access.len()
            || barrier_nodes.windows(2).any(|pair| pair[0] >= pair[1])
            || barrier_nodes
                .last()
                .is_some_and(|node| *node as usize >= c.node_count)
            || barrier_classes.iter().enumerate().any(|(at, class)| {
                let access = barrier_access.get(at);
                (*class != 0 && crate::sar::SarBarrierClass::from_code(*class).is_none())
                    || !access.is_valid(slot_count)
                    || (*class == 0 && !access.has_effect())
            })
        {
            return invalid("barrier nodes are invalid");
        }
        // Headings are whole degrees below 360, or none (see
        // `check_ranges` for the out-edges').
        if !all_of(self.slice::<u16>(Section::LoneHeadingEnd), heading_is_valid) {
            return invalid("edge headings out of range");
        }
        if c.node_count >= u32::MAX as usize || c.edge_count >= u32::MAX as usize {
            return invalid("graph exceeds u32 indexing");
        }
        if self
            .profiles
            .stored_columns()
            .any(|column| column >= c.column_count)
        {
            return invalid("profile column out of range");
        }
        // The ends of the adjacency offsets (`check_ranges` checks that
        // they ascend).
        let first_out = self.slice::<u32>(Section::NodeFirstOut);
        if first_out.first() != Some(&0)
            || first_out.last().map(|last| *last as usize) != Some(c.edge_count)
        {
            return invalid("node adjacency offsets are not monotonic");
        }
        let n = c.node_count as u32;
        let e = c.edge_count as u32;
        let s = c.shared_info_count as u32;
        if !self.profiles.heuristic_costs().iter().all(|v| *v >= 0.0) {
            return invalid("edge costs, durations, lengths or bound factors are invalid");
        }
        // The lookup is built on first use: the ids must be distinct, and
        // span no more than the compiler allows.
        let span_limit = edge_id_span_limit(c.edge_count);
        // Ids are the base plus a slot below the span limit, in u64.
        if self
            .layout
            .edge_id_base
            .checked_add(span_limit as u64)
            .is_none()
        {
            return invalid("edge id base overflows");
        }
        if !distinct_below(self.slice::<u32>(Section::EdgeId), span_limit) {
            return invalid("edge ids are not distinct or span too many values");
        }
        self.check_edge_classes()?;
        if let EdgeFields::Packed(packed) = self.edge_fields()
            && !packed.check_lists(c.node_count)
        {
            return invalid("the edges' far ends or listed durations are invalid");
        }
        // Everything per node, edge and shared info, over the whole package.
        let lone = self.check_ranges(0..c.node_count, 0..c.edge_count, 0..c.shared_info_count)?;
        self.check_twins(lone)?;
        // Before the potentials, whose walking arcs may need it.
        self.check_segment_elevation()?;
        self.check_stored_potentials()?;
        self.check_stored_turns()?;
        self.check_region_sections()?;
        self.check_cell_directory()?;
        let pool_len = self.slice::<u32>(Section::SharedInfoRouteRefPool).len();
        let starts = self.slice::<u32>(Section::SharedInfoRouteRefStart);
        if starts.first().is_some_and(|first| *first != 0)
            || starts.windows(2).any(|pair| pair[0] > pair[1])
            || starts.last().is_some_and(|last| *last as usize != pool_len)
        {
            return invalid("route-ref token offsets are invalid");
        }
        let simple_from = self.slice::<u32>(Section::SimpleFrom);
        if simple_from.windows(2).any(|pair| pair[0] > pair[1])
            || simple_from.iter().any(|v| *v >= e)
            || self.slice::<u32>(Section::SimpleTo).iter().any(|v| *v >= e)
            || self
                .slice::<u32>(Section::SimpleVia)
                .iter()
                .any(|v| *v >= n)
        {
            return invalid("simple restrictions are invalid");
        }
        let complex_to = self.slice::<u32>(Section::ComplexTo);
        let prefix_pool = self.slice::<u32>(Section::ComplexPrefixPool);
        let prefix_starts = self.slice::<u32>(Section::ComplexPrefixStart);
        let complex_first = self.slice::<u32>(Section::ComplexFirst);
        let complex_by_first = self.slice::<u32>(Section::ComplexByFirst);
        if complex_first.windows(2).any(|pair| pair[0] > pair[1])
            || complex_by_first
                .iter()
                .any(|row| *row as usize >= c.complex_restriction_count)
        {
            return invalid("complex restriction first-edge index is invalid");
        }
        if complex_to.windows(2).any(|pair| pair[0] > pair[1])
            || complex_to.iter().any(|v| *v >= e)
            || prefix_pool.iter().any(|v| *v >= e)
            || prefix_starts.windows(2).any(|pair| pair[0] >= pair[1])
            || prefix_starts.first().is_some_and(|first| *first != 0)
            || prefix_starts
                .last()
                .is_some_and(|last| *last as usize != prefix_pool.len())
        {
            return invalid("complex restrictions are invalid");
        }
        let conditional = self.slice::<u32>(Section::ConditionalEdges);
        if conditional.windows(2).any(|pair| pair[0] >= pair[1])
            || conditional.iter().any(|edge| *edge >= e)
        {
            return invalid("conditional edge list is invalid");
        }
        let conditional_shared = self.slice::<u32>(Section::ConditionalShared);
        let conditional_start = self.slice::<u32>(Section::ConditionalStart);
        if conditional_shared.windows(2).any(|pair| pair[0] >= pair[1])
            || conditional_shared.iter().any(|shared| *shared >= s)
            || conditional_start.len() != conditional_shared.len() + 1
            || conditional_start.first() != Some(&0)
            || conditional_start.windows(2).any(|pair| pair[0] > pair[1])
            || conditional_start.last().map(|last| *last as usize)
                != Some(self.slice::<u32>(Section::ConditionalPool).len())
        {
            return invalid("conditional tag lists are invalid");
        }
        let shape_bytes = self.sections[Section::ShapeBytes as usize].1;
        let shapes_ok = match self.byte_offsets(Section::ShapeStart, Section::ShapeStart64) {
            ByteOffsets::Narrow(starts) => {
                starts.first().is_none_or(|first| *first == 0)
                    && ascending(starts)
                    && starts
                        .last()
                        .is_none_or(|last| *last as usize == shape_bytes)
            }
            ByteOffsets::Wide(starts) => {
                starts.first().is_none_or(|first| *first == 0)
                    && ascending(starts)
                    && starts.last().is_none_or(|last| *last == shape_bytes as u64)
            }
        };
        if !shapes_ok {
            return invalid("shape offsets are invalid");
        }
        let exact_shared = self.slice::<u32>(Section::ExactShapeShared);
        let exact_start = self.slice::<u32>(Section::ExactShapeStart);
        if exact_shared.windows(2).any(|pair| pair[0] >= pair[1])
            || exact_shared.iter().any(|shared| *shared >= s)
            || exact_start.len() != exact_shared.len() + 1
            || exact_start.first() != Some(&0)
            || exact_start.windows(2).any(|pair| pair[0] > pair[1])
            || exact_start.last().map(|last| *last as usize * 2)
                != Some(self.slice::<f64>(Section::ExactShapePoints).len())
        {
            return invalid("exact shapes are invalid");
        }
        self.check_chain_marks()?;
        Ok(())
    }

    /// Marked chain nodes see what the route search's walks rely on (see
    /// [`PieceKinds`]): over the stored column's usable arcs, leaving out
    /// its marked tree nodes, at most two neighbours, no self-loop, and at
    /// most one arc each way to each. A walk then has at most one way to
    /// continue at every chain node. Needs the adjacency, twins and costs
    /// checked.
    fn check_chain_marks(&self) -> Result<(), RoutingPackageError> {
        use rayon::prelude::*;
        let view = self.view();
        let chain = self.slice::<u64>(Section::PieceChain);
        if chain.is_empty() {
            return Ok(());
        }
        let c = self.counts;
        let words = c.node_count.div_ceil(64);
        let valid = (0..c.column_count).into_par_iter().all(|column| {
            let Some(kinds) = view.piece_kinds.column(column) else {
                return false;
            };
            let cost = &view.edge_cost[column * c.edge_count..(column + 1) * c.edge_count];
            chain[column * words..(column + 1) * words]
                .par_iter()
                .enumerate()
                .all(|(word, bits)| {
                    let mut bits = *bits;
                    while bits != 0 {
                        let node = (word * 64) as u32 + bits.trailing_zeros();
                        bits &= bits - 1;
                        if !chain_node_is_valid(&view, kinds, cost, node) {
                            return false;
                        }
                    }
                    true
                })
        });
        if valid {
            Ok(())
        } else {
            Err(RoutingPackageError::Invalid(
                "piece kinds are invalid".into(),
            ))
        }
    }

    /// [`Section::SegmentElevation`]: three words per shared info, present
    /// exactly when the parameters list the `elevation` group, and with no
    /// unknown grade code (every 4-bit code is one).
    fn check_segment_elevation(&self) -> Result<(), RoutingPackageError> {
        let words = self.slice::<u16>(Section::SegmentElevation);
        let present = self.has_section(Section::SegmentElevation);
        let listed = self
            .params
            .attribute_groups
            .contains(crate::AttributeGroups::ELEVATION);
        if present != listed {
            return Err(RoutingPackageError::Invalid(
                "the segment elevation section and the elevation attribute group disagree".into(),
            ));
        }
        if present && Some(words.len()) != self.counts.shared_info_count.checked_mul(3) {
            return Err(RoutingPackageError::Invalid(
                "the segment elevation section does not hold three words per shared info".into(),
            ));
        }
        Ok(())
    }

    /// The stored CCH sections (`docs/design/stored-potentials.md`): the
    /// topology needs nodes numbered by rank, and must be one (see
    /// [`crate::cch::check_stored_arcs`]) whose arcs cover every edge; a
    /// metric needs the topology, names stored columns, holds two weights
    /// per arc and column, and no weight is negative or NaN. What the
    /// searches and the customization rely on; that the arrays are the ones
    /// the package's graph gives is [`Self::verify`]'s check.
    fn check_stored_potentials(&self) -> Result<(), RoutingPackageError> {
        let invalid = |what: &str| {
            Err(RoutingPackageError::Invalid(format!(
                "the stored CCH {what} is invalid"
            )))
        };
        let first_up = self.slice::<u64>(Section::CchFirstUp);
        let up_head = self.slice::<u32>(Section::CchUpHead);
        let metric = self.slice::<f32>(Section::CchMetric);
        let topology = self.has_section(Section::CchFirstUp);
        if topology != self.has_section(Section::CchUpHead) {
            return invalid("topology");
        }
        if topology {
            let view = self.view();
            let graph = crate::cch::CchGraph {
                first_out: view.first_out,
                edge_target: view.edge_targets(),
                lone_in_edge: view.lone_in_edge,
                lone_in_present: view.lone_in_present,
            };
            // The global part of `check_stored_arcs`, then its per-node
            // part by range.
            if !self.layout.nodes_by_rank
                || first_up.len() != self.counts.node_count + 1
                || first_up[0] != 0
                || first_up[self.counts.node_count] != up_head.len() as u64
                || up_head.len() >= crate::cch::UP_BIT as usize
                || self.counts.node_count >= crate::cch::NO_NODE as usize
                || !self.check_arc_topology()
                || !crate::cch::arcs_cover_edges(&graph, first_up, up_head)
            {
                return invalid("topology");
            }
        }
        let stored_columns = u32::try_from(self.counts.column_count)
            .ok()
            .filter(|count| *count < 32)
            .map_or(u32::MAX, |count| (1u32 << count) - 1);
        if self.has_section(Section::CchSearchArcs)
            && (!self.layout.nodes_by_rank
                || self.cch_search_columns & !stored_columns != 0
                || (self.cch_search_slopes != 0 && !self.has_section(Section::SegmentElevation))
                || !crate::search_arcs::check(
                    self.slice::<u32>(Section::CchSearchArcs),
                    self.cch_search_columns,
                    self.counts.node_count,
                ))
        {
            return invalid("search arcs");
        }
        if !self.has_section(Section::CchMetric) {
            return Ok(());
        }
        let columns = self.cch_metric_columns;
        let expected = (columns.count_ones() as usize)
            .checked_mul(2)
            .and_then(|weights| weights.checked_mul(up_head.len()));
        if !topology
            || columns == 0
            || columns & !stored_columns != 0
            || expected != Some(metric.len())
            || !self.check_arc_metric()
        {
            return invalid("metric");
        }
        Ok(())
    }

    /// The stored turn metrics (`docs/design/stored-turn-metrics.md`): the
    /// five sections come together, in a package with nodes numbered by
    /// rank, and hold what a query relies on
    /// ([`crate::turn_metric::StoredTurns::is_well_formed`]). That the
    /// metrics are the ones the package's turns give is
    /// `wayfarer_costing::turns::check_stored`'s check (the turn costs are
    /// not known here).
    fn check_stored_turns(&self) -> Result<(), RoutingPackageError> {
        let present = TURN_SECTIONS
            .iter()
            .filter(|section| self.has_section(**section))
            .count();
        if present == 0 {
            return Ok(());
        }
        if present != TURN_SECTIONS.len()
            || !self.layout.nodes_by_rank
            || !self.view().turns.is_well_formed(self.counts.edge_count)
        {
            return Err(RoutingPackageError::Invalid(
                "the stored turn metrics are invalid".into(),
            ));
        }
        Ok(())
    }

    /// [`Self::check_arc_range`]'s topology part over every node, by blocks
    /// in parallel.
    fn check_arc_topology(&self) -> bool {
        use rayon::prelude::*;
        let first_up = self.slice::<u64>(Section::CchFirstUp);
        let up_head = self.slice::<u32>(Section::CchUpHead);
        let n = self.counts.node_count;
        ascending(first_up)
            && (0..n.div_ceil(CHECK_NODES)).into_par_iter().all(|chunk| {
                let start = chunk * CHECK_NODES;
                crate::cch::check_arcs_range(first_up, up_head, start..(start + CHECK_NODES).min(n))
            })
    }

    /// No stored weight is negative or NaN (whole-package form of
    /// [`Self::check_arc_range`]'s metric part).
    fn check_arc_metric(&self) -> bool {
        all_of(self.slice::<f32>(Section::CchMetric), |weight| {
            *weight >= 0.0
        })
    }

    /// The cell directory's structure, when the package has one (see
    /// [`Self::cell_directory`]).
    fn check_cell_directory(&self) -> Result<(), RoutingPackageError> {
        if !self.has_section(Section::CellDirectory) {
            return Ok(());
        }
        if !self.layout.nodes_by_rank || self.cell_directory().is_none() {
            return Err(RoutingPackageError::Invalid(
                "the cell directory is invalid".into(),
            ));
        }
        Ok(())
    }

    /// The cell directory ([`Section::CellDirectory`]), when the package
    /// has a valid one: its entries tile the package level by level and fit
    /// the cell tree and the adjacency
    /// ([`crate::cell_directory::check_entries`]). `open` refuses a package
    /// whose directory doesn't.
    pub fn cell_directory(&self) -> Option<crate::cell_directory::CellDirectory> {
        if !self.has_section(Section::CellDirectory) {
            return None;
        }
        let entries = self.stored_cell_entries().collect::<Option<Vec<_>>>()?;
        crate::cell_directory::check_entries(
            entries,
            self.cell_totals(),
            &self.cell_tree(),
            self.slice::<u32>(Section::NodeFirstOut),
        )
    }

    /// The cell directory's entries as stored, unchecked: `None` for one
    /// that doesn't parse.
    fn stored_cell_entries(
        &self,
    ) -> impl Iterator<Item = Option<crate::cell_directory::CellEntry>> + '_ {
        let (offset, len) = self.sections[Section::CellDirectory as usize];
        self.storage.bytes()[offset..offset + len]
            .as_chunks::<{ crate::cell_directory::CELL_ENTRY_BYTES }>()
            .0
            .iter()
            .map(crate::cell_directory::CellEntry::from_bytes)
    }

    /// Where a cell directory's levels end: the package's totals.
    fn cell_totals(&self) -> crate::cell_directory::CellTotals {
        crate::cell_directory::CellTotals {
            node_count: self.counts.node_count as u64,
            edge_count: self.counts.edge_count as u64,
            shared_count: self.counts.shared_info_count as u64,
            shape_len: self.sections[Section::ShapeBytes as usize].1 as u64,
        }
    }

    /// Whether the cell directory is the one the package's sections give,
    /// bit for bit ([`crate::cell_directory::build`] at the directory's own
    /// levels' node bounds is not recoverable from the entries, so it is
    /// rebuilt at [`crate::cell_directory::CELL_LEVEL_NODES`], the bounds a
    /// compile writes). Derived data, outside the identity hash.
    fn check_cell_directory_exact(&self) -> Result<(), RoutingPackageError> {
        use crate::cell_directory::CELL_LEVEL_NODES;
        if !self.has_section(Section::CellDirectory) {
            return Ok(());
        }
        let invalid = || {
            RoutingPackageError::Invalid(
                "the cell directory is not the one the package's sections give".into(),
            )
        };
        let built = self
            .build_cell_directory(&CELL_LEVEL_NODES)?
            .ok_or_else(invalid)?;
        let (offset, len) = self.sections[Section::CellDirectory as usize];
        if built.to_bytes() != self.storage.bytes()[offset..offset + len] {
            return Err(invalid());
        }
        Ok(())
    }

    /// The cell directory of the package's sections at `levels` (node
    /// bounds per level), as a compile writes it
    /// ([`crate::cell_directory::build`]); `None` without the rank layout,
    /// or when shared infos don't follow their first edge. `verify` compares
    /// the stored one with this at [`crate::cell_directory::CELL_LEVEL_NODES`].
    pub fn build_cell_directory(
        &self,
        levels: &[u32],
    ) -> Result<Option<crate::cell_directory::CellDirectory>, RoutingPackageError> {
        use crate::cell_directory::DirectoryInputs;
        if !self.layout.nodes_by_rank || levels.is_empty() {
            return Ok(None);
        }
        let invalid = || RoutingPackageError::Invalid("a shape start is out of bounds".to_string());
        let tree = self.cell_tree();
        let inputs = DirectoryInputs {
            tree: &tree,
            totals: self.cell_totals(),
            first_out: self.slice::<u32>(Section::NodeFirstOut),
            edge_shared_info: self.slice::<u32>(Section::EdgeSharedInfo),
            first_up: self.slice::<u64>(Section::CchFirstUp),
        };
        let shape_start = self.slice::<u64>(Section::ShapeStart64);
        let shape_bytes = self.slice::<u8>(Section::ShapeBytes);
        let shape_of = |shared: u64| -> Result<u64, RoutingPackageError> {
            let block = shared as usize / SHAPE_START_STRIDE;
            let start = *shape_start.get(block).ok_or_else(invalid)?;
            let mut at = start as usize;
            for _ in 0..shared as usize % SHAPE_START_STRIDE {
                at = skip_shape(shape_bytes, at).ok_or_else(invalid)?;
            }
            Ok(at as u64)
        };
        let bytes = self.storage.bytes();
        crate::cell_directory::build(
            &inputs,
            levels,
            shape_of,
            |section| self.sections[section as usize].1,
            |section, range| {
                let (offset, _) = self.sections[section as usize];
                Ok(Cow::Borrowed(
                    &bytes[offset + range.start..offset + range.end],
                ))
            },
        )
    }

    /// Whether the stored CCH sections are the ones the package's graph
    /// gives, bit for bit: the topology built from its node graph, and each
    /// stored column's metric customized from the column's costs. They are
    /// derived data, outside the identity hash (format-3 section 3), so a
    /// package with them must route as one without them.
    fn check_stored_potentials_exact(&self) -> Result<(), RoutingPackageError> {
        use crate::cch::{CchArcs, CchGraph, CustomizationArrays};
        let topology = self.has_section(Section::CchFirstUp);
        if !topology && !self.has_section(Section::CchSearchArcs) {
            return Ok(());
        }
        let invalid = |what: &str| {
            RoutingPackageError::Invalid(format!(
                "the stored CCH {what} is not the one the package's graph gives"
            ))
        };
        let view = self.view();
        let graph = CchGraph {
            first_out: view.first_out,
            edge_target: view.edge_targets(),
            lone_in_edge: view.lone_in_edge,
            lone_in_present: view.lone_in_present,
        };
        let arcs = CchArcs::build(&graph, None).ok_or_else(|| invalid("topology"))?;
        if topology && (*arcs.first_up != *view.cch_first_up || *arcs.up_head != *view.cch_up_head)
        {
            return Err(invalid("topology"));
        }
        let columns = view.cch_metric_columns | view.cch_search_columns;
        if columns == 0 {
            return Ok(());
        }
        let arrays =
            CustomizationArrays::build(&graph, &arcs).ok_or_else(|| invalid("topology"))?;
        let same = |a: &[f32], b: &[f32]| {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.to_bits() == b.to_bits())
        };
        let edges = view.edge_count;
        // The walking columns' arcs that weigh slopes are not checked here:
        // this crate doesn't know the costing (`wayfarer_costing::slopes`).
        for column in (0..32).filter(|column| columns & (1 << column) != 0) {
            if let Some((stored_up, stored_down)) = view.stored_cch_metric(column) {
                let cost = &view.edge_cost[column * edges..(column + 1) * edges];
                let (up, down) = crate::cch::customize(&arcs, &arrays, cost);
                if !same(&up, stored_up) || !same(&down, stored_down) {
                    return Err(invalid("metric"));
                }
            }
        }
        if view.cch_search_columns != 0 {
            let floors = crate::turn_cost::turn_floors(&view);
            for column in (0..32).filter(|column| view.cch_search_columns & (1 << column) != 0) {
                let Some(stored) = view.stored_search_arcs(column) else {
                    continue;
                };
                let cost = &view.edge_cost[column * edges..(column + 1) * edges];
                let given = crate::search_arcs::build(&arcs, &arrays, cost, &floors);
                if given.as_deref() != Some(stored.words()) {
                    return Err(invalid("search arcs"));
                }
            }
        }
        Ok(())
    }

    /// The region sections (`docs/design/format-3.md`, section 6): the stub
    /// bits cover the nodes and no more; portal edges, their references and
    /// the neighbours come together and need the stubs; portal edges are
    /// sorted and distinct, name a neighbour, and each joins an owned node
    /// and a stub in the direction its flag says; each neighbour counts its
    /// portals. That every edge between an owned node and a stub is listed,
    /// and that each reference names its edge, is [`Self::verify`]'s check.
    fn check_region_sections(&self) -> Result<(), RoutingPackageError> {
        let invalid = |what: &str| {
            Err(RoutingPackageError::Invalid(format!(
                "the region's {what} are invalid"
            )))
        };
        let node_count = self.counts.node_count;
        let owner = self.slice::<u64>(Section::NodeOwner);
        if self.has_section(Section::NodeOwner) {
            let tail_bits = node_count % 64;
            if owner.len() != node_count.div_ceil(64)
                || (tail_bits != 0 && owner[owner.len() - 1] >> tail_bits != 0)
            {
                return invalid("stub nodes");
            }
        }
        let portals = self.has_section(Section::PortalEdge);
        if portals != self.has_section(Section::PortalRef)
            || portals != self.has_section(Section::RegionNeighbours)
        {
            return invalid("portal sections");
        }
        if !portals {
            return if self.has_section(Section::PortalBound) {
                invalid("portal bounds")
            } else {
                Ok(())
            };
        }
        if !self.has_section(Section::NodeOwner) {
            return invalid("portal sections");
        }
        let neighbours = self.region_neighbours().ok_or_else(|| {
            RoutingPackageError::Invalid("the region's neighbours are invalid".into())
        })?;
        if neighbours.is_empty() || neighbours.len() > usize::from(u16::MAX) + 1 {
            return invalid("neighbours");
        }
        let view = self.view();
        let count = view.portal_edge_count();
        if view.portal_ref.len() / PORTAL_REF_BYTES != count {
            return invalid("portal references");
        }
        let mut per_neighbour = vec![0u64; neighbours.len()];
        let mut previous = None;
        for index in 0..count {
            let portal = view.portal_edge(index);
            let edge = portal.edge as usize;
            if previous.is_some_and(|previous| previous >= portal.edge)
                || edge >= self.counts.edge_count
                || usize::from(portal.neighbour) >= neighbours.len()
                || portal.flags & !PORTAL_ENTERING != 0
            {
                return invalid("portal edges");
            }
            previous = Some(portal.edge);
            let source_stub = view.is_stub(view.edge_source(edge));
            let target_stub = view.is_stub(view.edge_target(edge));
            if source_stub == target_stub || portal.entering() != source_stub {
                return invalid("portal edges");
            }
            per_neighbour[usize::from(portal.neighbour)] += 1;
        }
        for (neighbour, portals) in neighbours.iter().zip(&per_neighbour) {
            if u64::from(neighbour.portal_count) != *portals
                || neighbour.unmatched_count > neighbour.portal_count
            {
                return invalid("neighbours");
            }
        }
        if self.has_section(Section::PortalBound) {
            let columns = self.portal_bound_columns;
            let entering = (0..count)
                .filter(|i| view.portal_edge(*i).entering())
                .count();
            let size = entering * (count - entering);
            let stored_columns = u32::try_from(self.counts.column_count)
                .ok()
                .filter(|count| *count < 32)
                .map_or(u32::MAX, |count| (1u32 << count) - 1);
            if columns & !stored_columns != 0
                || view.portal_bound.len() != size * columns.count_ones() as usize
                || view
                    .portal_bound
                    .iter()
                    .any(|bound| bound.is_nan() || *bound < 0.0)
            {
                return invalid("portal bounds");
            }
        }
        Ok(())
    }

    /// Whether the portal edges are every edge between an owned node and a
    /// stub, and each reference names its edge: its shared info's way and
    /// the OSM nodes of its ends (an end without one by its position).
    fn check_portals_exact(&self) -> Result<(), RoutingPackageError> {
        if !self.has_section(Section::NodeOwner) {
            return Ok(());
        }
        let view = self.view();
        let mut listed = 0usize;
        let mut next = 0usize;
        let count = view.portal_edge_count();
        for edge in 0..self.counts.edge_count {
            let crossing =
                view.is_stub(view.edge_source(edge)) != view.is_stub(view.edge_target(edge));
            if !crossing {
                continue;
            }
            if next >= count || view.portal_edge(next).edge as usize != edge {
                return Err(RoutingPackageError::Invalid(format!(
                    "edge {edge} joins an owned node and a stub but is not a portal edge"
                )));
            }
            if view.portal_ref(next) != view.portal_ref_of_edge(edge) {
                return Err(RoutingPackageError::Invalid(format!(
                    "portal edge {edge}'s reference does not name it"
                )));
            }
            next += 1;
            listed += 1;
        }
        if listed != count {
            return Err(RoutingPackageError::Invalid(
                "a portal edge does not join an owned node and a stub".into(),
            ));
        }
        Ok(())
    }

    /// The region's neighbours ([`Section::RegionNeighbours`]), empty without
    /// the section; `None` when an entry's reserved bytes are not zero.
    pub fn region_neighbours(&self) -> Option<Vec<RegionNeighbour>> {
        self.section_raw(Section::RegionNeighbours)
            .as_chunks::<REGION_NEIGHBOUR_BYTES>()
            .0
            .iter()
            .map(RegionNeighbour::from_bytes)
            .collect()
    }

    /// The checks of `open` that read one node's, edge's or shared info's
    /// own entries (and, for twins, its twin's): over `nodes`, their
    /// out-edges `edges` and the shared infos `shared` (`docs/design/
    /// paged-package.md`, PG-2). `open` runs them over the whole package;
    /// a cell's are its entry's ranges ([`Self::check_cell`]). They need
    /// the global checks done (section lengths, the adjacency's ends), and
    /// `edges` to be `nodes`' out-edges. Returns how many of `nodes`'
    /// out-edges have no twin.
    ///
    /// Nodes: the adjacency offsets ascend and stay within the edges; a
    /// node without an OSM id has no low bits. Edges: targets and shared
    /// infos in range, junction codes, headings, road ranks, costs and
    /// durations not negative or NaN, lengths finite; a twin is an edge of
    /// the same shared info back to the node, whose twin is the edge.
    /// Shared infos: legal reasons and costing tuples.
    pub fn check_ranges(
        &self,
        nodes: Range<usize>,
        edges: Range<usize>,
        shared: Range<usize>,
    ) -> Result<usize, RoutingPackageError> {
        use rayon::prelude::*;
        let invalid = |message: &str| Err(RoutingPackageError::Invalid(message.to_string()));
        let c = self.counts;
        if nodes.start > nodes.end
            || nodes.end > c.node_count
            || edges.start > edges.end
            || edges.end > c.edge_count
            || shared.start > shared.end
            || shared.end > c.shared_info_count
        {
            return invalid("a checked range is out of bounds");
        }
        let first_out = &self.slice::<u32>(Section::NodeFirstOut)[nodes.start..=nodes.end];
        if !ascending(first_out)
            || first_out
                .last()
                .is_some_and(|last| *last as usize > c.edge_count)
        {
            return invalid("node adjacency offsets are not monotonic");
        }
        let high = self.slice::<u16>(Section::NodeSourceIdHigh);
        let low = self.slice::<u32>(Section::NodeSourceIdLow);
        if !high.is_empty()
            && high[nodes.clone()]
                .iter()
                .zip(&low[nodes.clone()])
                .any(|(high, low)| *high == NO_SOURCE_NODE_HIGH && *low != 0)
        {
            return invalid("node source ids are invalid");
        }
        let (n, s) = (c.node_count as u32, c.shared_info_count as u32);
        let fields = self.edge_fields();
        let targets_ok = match &fields {
            EdgeFields::Wide(wide) => all_of(&wide.target[edges.clone()], |v| *v < n),
            // Their classes were checked once for all.
            EdgeFields::Packed(packed) => packed.check_edges(edges.clone(), c.node_count),
        };
        if !targets_ok
            || !all_of(
                &self.slice::<u32>(Section::EdgeSharedInfo)[edges.clone()],
                |v| *v < s,
            )
        {
            return invalid("edge reference out of range");
        }
        if let EdgeFields::Wide(wide) = &fields {
            if !all_of(&wide.junction[edges.clone()], |byte| {
                junction_is_valid(*byte)
            }) {
                return invalid("edge junction section is malformed");
            }
            if !all_of(&wide.road_rank[edges.clone()], |rank| {
                road_type_from_rank(*rank).is_some()
            }) {
                return invalid("edge road rank out of range");
            }
        }
        if !all_of(
            &self.slice::<u16>(Section::EdgeHeadingStart)[edges.clone()],
            heading_is_valid,
        ) {
            return invalid("edge headings out of range");
        }
        // The searches need non-negative arc costs: a negative or NaN one
        // breaks the label order (a path's predecessors can then form a
        // cycle). Infinity marks an edge a column can't use.
        let columns_ok = |values: &[f32]| {
            (0..c.column_count).all(|column| {
                let base = column * c.edge_count;
                all_of(&values[base + edges.start..base + edges.end], |v| *v >= 0.0)
            })
        };
        let durations_ok = match &fields {
            EdgeFields::Wide(wide) => columns_ok(wide.duration),
            // Not negative, as the lengths and the paces aren't.
            EdgeFields::Packed(_) => true,
        };
        if !columns_ok(self.slice(Section::EdgeCost))
            || !durations_ok
            || !all_of(
                &self.slice::<f32>(Section::EdgeLength)[edges.clone()],
                |v| v.is_finite() && *v >= 0.0,
            )
        {
            return invalid("edge costs, durations, lengths or bound factors are invalid");
        }
        if !all_of(
            &self.slice::<u8>(Section::SharedInfoLegalReason)[shared.clone()],
            |reason| crate::sar::LegalReason(*reason).is_valid(),
        ) {
            return invalid("legal reasons are invalid");
        }
        let tuples = self.slice::<u8>(Section::SharedInfoCostFlags).len();
        let rows_ok = match self.cost_tuples() {
            CostTuples::Narrow(rows) => {
                all_of(&rows[shared.clone()], |row| usize::from(*row) < tuples)
            }
            CostTuples::Wide(rows) => all_of(&rows[shared.clone()], |row| (*row as usize) < tuples),
        };
        if !rows_ok {
            return invalid("costing tuples are invalid");
        }
        // Twins, by blocks of nodes in parallel: the edges without a twin,
        // or `None` at a bad twin.
        let first_out = self.slice::<u32>(Section::NodeFirstOut);
        let edge_shared = self.slice::<u32>(Section::EdgeSharedInfo);
        nodes
            .into_par_iter()
            .with_min_len(CHECK_NODES)
            .try_fold(
                || 0usize,
                |mut lone, node| {
                    for edge in first_out[node]..first_out[node + 1] {
                        let twin = fields.twin(edge as usize);
                        if twin == NO_TWIN {
                            lone += 1;
                            continue;
                        }
                        let at = twin as usize;
                        if at >= c.edge_count
                            || twin == edge
                            || fields.twin(at) != edge
                            || fields.target(at) as usize != node
                            || edge_shared[at] != edge_shared[edge as usize]
                        {
                            return None;
                        }
                    }
                    Some(lone)
                },
            )
            .try_reduce(|| 0, |a, b| Some(a + b))
            .ok_or_else(|| RoutingPackageError::Invalid("edge twins are invalid".into()))
    }

    /// The stored CCH topology's and metric's checks over `nodes`: the
    /// first up-arcs ascend over them, each node's heads are above it and
    /// below the node count, strictly ascending, and its parent's (but the
    /// parent), and the stored weights of their arcs are not negative or
    /// NaN; and so for the stored search arcs of the blocks that hold them
    /// ([`crate::search_arcs::check_range`]). True without either. A head's parent may be in
    /// another range: its list is read, so the check of a cell assumes its
    /// ancestors' lists are checked (they are the separators above it).
    fn check_arc_range(&self, nodes: Range<usize>) -> bool {
        let first_up = self.slice::<u64>(Section::CchFirstUp);
        let up_head = self.slice::<u32>(Section::CchUpHead);
        if self.cch_search_columns != 0
            && !crate::search_arcs::check_range(
                self.slice::<u32>(Section::CchSearchArcs),
                self.cch_search_columns,
                self.counts.node_count,
                nodes.clone(),
            )
        {
            return false;
        }
        if first_up.is_empty() {
            return true;
        }
        let Some(bounds) = first_up.get(nodes.start..=nodes.end) else {
            return false;
        };
        if !ascending(bounds)
            || bounds
                .last()
                .is_some_and(|last| *last > up_head.len() as u64)
            || !crate::cch::check_arcs_range(first_up, up_head, nodes.clone())
        {
            return false;
        }
        let arcs = bounds[0] as usize..bounds[bounds.len() - 1] as usize;
        let metric = self.slice::<f32>(Section::CchMetric);
        let arc_count = up_head.len();
        if arc_count == 0 {
            return true;
        }
        (0..metric.len() / arc_count).all(|block| {
            let base = block * arc_count;
            all_of(&metric[base + arcs.start..base + arcs.end], |weight| {
                *weight >= 0.0
            })
        })
    }

    /// [`Self::check_ranges`] and the stored arcs' checks over entry
    /// `index` of `level` of the package's cell directory: what `open`
    /// checks of the cell's own bytes. A package `open` accepted passes
    /// every entry (with the cell's ancestors checked first, the top runs
    /// of higher ranks, for the stored arcs).
    pub fn check_cell(
        &self,
        directory: &crate::cell_directory::CellDirectory,
        level: usize,
        index: usize,
    ) -> Result<(), RoutingPackageError> {
        let ranges = directory.ranges(level, index);
        let range = |r: Range<u64>| r.start as usize..r.end as usize;
        self.check_ranges(
            range(ranges.nodes.clone()),
            range(ranges.edges),
            range(ranges.shared),
        )?;
        if !self.check_arc_range(range(ranges.nodes)) {
            return Err(RoutingPackageError::Invalid(
                "the stored CCH topology is invalid".into(),
            ));
        }
        Ok(())
    }

    /// The edge classes' own checks, which the edges' rely on
    /// ([`PackedEdges::check_classes`]).
    fn check_edge_classes(&self) -> Result<(), RoutingPackageError> {
        let EdgeFields::Packed(packed) = self.edge_fields() else {
            return Ok(());
        };
        let fields_ok = |fields: crate::edges::ClassFields| {
            junction_is_valid(fields.junction())
                && road_type_from_rank(fields.road_rank()).is_some()
        };
        if !packed.check_classes(fields_ok) {
            return Err(RoutingPackageError::Invalid(
                "the edge classes are invalid".into(),
            ));
        }
        Ok(())
    }

    /// Twins pair edges
    /// of one shared info between the same two nodes in opposite directions
    /// (an involution without fixed points), and `LoneInEdge` lists exactly
    /// the edges without a twin, by (target, edge), with their targets'
    /// bits in `LoneInPresent`. Then the twins of a node's out-edges and its
    /// lone in-edges are exactly the edges into it.
    /// `lone` is the count of edges without a twin, from the per-node part
    /// of the check ([`Self::check_ranges`]).
    fn check_twins(&self, lone: usize) -> Result<(), RoutingPackageError> {
        let c = self.counts;
        let invalid = || RoutingPackageError::Invalid("edge twins are invalid".into());
        let fields = self.edge_fields();
        let rank = self.slice::<u32>(Section::CchRank);
        // n distinct ranks below n: a permutation.
        if !rank.is_empty() && (rank.len() != c.node_count || !distinct_below(rank, c.node_count)) {
            return Err(invalid());
        }
        if self.layout.nodes_by_rank
            && !crate::cch_order::is_cell_tree(&self.cell_tree(), c.node_count)
        {
            return Err(RoutingPackageError::Invalid(
                "the CCH cell tree is invalid".into(),
            ));
        }
        let present = self.slice::<u64>(Section::LoneInPresent);
        let list = self.slice::<u32>(Section::LoneInEdge);
        if present.len() != c.node_count.div_ceil(64)
            || list.len() != lone
            || self.slice::<u16>(Section::LoneHeadingEnd).len() != lone
        {
            return Err(invalid());
        }
        let targets = self.slice::<u32>(Section::LoneInTarget);
        if self.layout.packed_edges && targets.len() != lone {
            return Err(invalid());
        }
        let mut bits = vec![0u64; present.len()];
        let mut previous = None;
        for (at, edge) in list.iter().enumerate() {
            if *edge as usize >= c.edge_count || fields.twin(*edge as usize) != NO_TWIN {
                return Err(invalid());
            }
            let target = fields.target(*edge as usize);
            if previous.is_some_and(|key| key >= (target, *edge))
                || targets.get(at).is_some_and(|stored| *stored != target)
            {
                return Err(invalid());
            }
            previous = Some((target, *edge));
            bits[target as usize / 64] |= 1 << (target % 64);
        }
        if bits != present {
            return Err(invalid());
        }
        Ok(())
    }

    /// Piece kinds: one word per (column, 64 nodes) in each section, or none
    /// at all; a node is not both; no bits past the last node.
    fn check_piece_kinds(&self) -> Result<(), RoutingPackageError> {
        let c = self.counts;
        let invalid = || RoutingPackageError::Invalid("piece kinds are invalid".into());
        let words = c.node_count.div_ceil(64);
        let tail = c.node_count % 64;
        let chain = self.slice::<u64>(Section::PieceChain);
        let tree = self.slice::<u64>(Section::PieceTree);
        if chain.len() != tree.len()
            || (!chain.is_empty() && Some(chain.len()) != c.column_count.checked_mul(words))
        {
            return Err(invalid());
        }
        for (index, (a, b)) in chain.iter().zip(tree).enumerate() {
            let last = index % words == words - 1;
            if a & b != 0 || (last && tail != 0 && (a | b) >> tail != 0) {
                return Err(invalid());
            }
        }
        Ok(())
    }

    /// The format version in the file's header.
    pub fn format_version(&self) -> u32 {
        self.format_version
    }

    pub fn layout(&self) -> PackageLayout {
        self.layout
    }

    /// A section's (offset, length) in the file.
    pub fn section_range(&self, section: Section) -> (usize, usize) {
        self.sections[section as usize]
    }

    pub fn counts(&self) -> PackageCounts {
        self.counts
    }

    /// The package's dataset hash, in hex: what overlay sets, results and
    /// bundle indexes bind to. In format 3 the identity hash, over the header
    /// and the sections flagged IDENTITY (adding or moving any other section
    /// keeps it); in format 2 the root checksum ([`Self::content_hash`]).
    pub fn dataset_hash(&self) -> &str {
        &self.dataset_hash
    }

    /// The package's root checksum, in hex: covers every byte of the file.
    pub fn content_hash(&self) -> &str {
        &self.content_hash
    }

    /// Where the package sits in a bundle of regions (format 3); `None` for
    /// format 2.
    pub fn region_info(&self) -> Option<&RegionInfo> {
        self.region.as_ref()
    }

    /// The dissection tree of the node order ([`Section::CchCellTree`]),
    /// in post-order; empty unless nodes are numbered by rank
    /// ([`PackageLayout::nodes_by_rank`]).
    pub fn cell_tree(&self) -> Vec<crate::cch_order::CellTreeEntry> {
        let (offset, len) = self.sections[Section::CchCellTree as usize];
        self.storage.bytes()[offset..offset + len]
            .as_chunks::<{ crate::cch_order::CELL_TREE_ENTRY_BYTES }>()
            .0
            .iter()
            .map(crate::cch_order::CellTreeEntry::from_bytes)
            .collect()
    }

    /// Whether the package states every node's OSM node id (format 3).
    pub fn has_osm_node_ids(&self) -> bool {
        self.format_version >= 3
    }

    /// The format a writer would write this package in.
    pub fn package_format(&self) -> PackageFormat {
        PackageFormat::from_version(self.format_version).unwrap_or_default()
    }

    /// The scalars queries read beyond the sections.
    pub fn params(&self) -> &PackageParams {
        &self.params
    }

    /// The package's time zone ([`param_key::TIME_ZONE`]), the local time of
    /// its conditional restrictions; `None`: UTC. Its rule was checked when
    /// the package opened.
    pub fn time_zone(&self) -> Option<crate::time_zone::PosixTimeZone> {
        crate::time_zone::PosixTimeZone::parse(self.time_zone_rule()?)
    }

    /// The POSIX TZ rule of [`Self::time_zone`], as stored.
    pub fn time_zone_rule(&self) -> Option<&str> {
        self.view().string(self.params.time_zone?)
    }

    /// The format-3 sections this build doesn't know, which it skipped.
    pub fn unknown_sections(&self) -> &[UnknownSection] {
        &self.unknown_sections
    }

    /// Whether the package holds `section` (in format 3 retired sections and
    /// a conditional section its header leaves out are absent; an optional
    /// one is there when its table has it).
    pub fn has_section(&self, section: Section) -> bool {
        if self.package_format() == PackageFormat::V3
            && section.format_3_presence() == Presence::Optional
        {
            return self.sections[section as usize] != (0, 0);
        }
        section.is_written(self.package_format(), self.layout)
    }

    pub fn metadata(&self) -> &RoutingPackageMetadata {
        &self.metadata
    }

    pub fn graph_id(&self) -> &str {
        &self.metadata.graph_id
    }

    /// Whether the package stores a cost column for the profile (else the
    /// engine derives its costs).
    pub fn supports_profile(&self, profile: MobilityProfile) -> bool {
        self.profiles.column(profile).is_some()
    }

    /// The profile's bit in the package's masks ([`ProfileMasks`],
    /// [`EdgeAccess`], [`crate::barrier::BarrierAccess`]); 0 when the
    /// package has no slot for it.
    #[inline]
    pub fn profile_bit(&self, profile: MobilityProfile) -> u16 {
        self.profiles.bit(profile)
    }

    /// The package's profile slots.
    pub fn profiles(&self) -> &ProfileMap {
        &self.profiles
    }

    /// A mask section of the package's format: `narrow` in format 2, `wide`
    /// in format 3.
    pub fn profile_masks(&self, narrow: Section, wide: Section) -> ProfileMasks<'_> {
        if self.format_version >= 3 {
            ProfileMasks::Wide(self.slice(wide))
        } else {
            ProfileMasks::Narrow(self.slice(narrow))
        }
    }

    /// The byte offsets of format 2's `narrow` section or format 3's `wide`
    /// one.
    pub fn byte_offsets(&self, narrow: Section, wide: Section) -> ByteOffsets<'_> {
        if self.format_version >= 3 {
            ByteOffsets::Wide(self.slice(wide))
        } else {
            ByteOffsets::Narrow(self.slice(narrow))
        }
    }

    /// Each shared info's costing tuple row.
    pub fn cost_tuples(&self) -> CostTuples<'_> {
        if self.format_version >= 3 {
            CostTuples::Wide(self.slice(Section::SharedInfoCostTuple32))
        } else {
            CostTuples::Narrow(self.slice(Section::SharedInfoCostTuple))
        }
    }

    /// The edge fields the package packs, or has an array each of.
    fn edge_fields(&self) -> EdgeFields<'_> {
        if self.layout.packed_edges {
            return EdgeFields::Packed(PackedEdges {
                edge_count: self.counts.edge_count,
                column_count: self.counts.column_count,
                blocks: self.slice(Section::EdgeBlocks),
                far_target: self.slice(Section::EdgeFarTarget),
                far_twin: self.slice(Section::EdgeFarTwin),
                class_fields: self.slice(Section::EdgeClassFields),
                class_pace: self.slice(Section::EdgeClassPace),
                exact_duration: self.slice(Section::EdgeExactDuration),
            });
        }
        EdgeFields::Wide(WideEdges {
            target: self.slice(Section::EdgeTarget),
            twin: self.slice(Section::EdgeTwin),
            access: self.profile_masks(Section::EdgeProfileAccess, Section::EdgeAccess),
            flags: self.slice(Section::EdgeFlags),
            road_rank: self.slice(Section::EdgeRoadRank),
            junction: self.slice(Section::EdgeJunction),
            inferred_speed: self.slice(Section::EdgeInferredSpeed),
            duration: self.slice(Section::EdgeDuration),
        })
    }

    fn barrier_accesses(&self) -> BarrierAccesses<'_> {
        if self.format_version >= 3 {
            BarrierAccesses::Wide(self.slice(Section::BarrierAccess32))
        } else {
            BarrierAccesses::Narrow(self.slice(Section::BarrierAccess))
        }
    }

    pub fn byte_len(&self) -> usize {
        self.storage.bytes().len()
    }

    /// The name and size of every known section the package holds, for size
    /// reports.
    pub fn section_sizes(&self) -> Vec<(&'static str, usize)> {
        SECTIONS
            .iter()
            .filter(|section| self.has_section(**section))
            .map(|section| (section.name(), self.sections[*section as usize].1))
            .collect()
    }

    /// Ready to route: nodes, edges, and some ground-mode edge.
    pub fn is_ready(&self) -> bool {
        self.counts.node_count > 0
            && self.counts.edge_count > 0
            && self.metadata.mode_mask_union & crate::MobilityMode::ALL_GROUND != 0
    }

    /// Whether some edge may admit the profile: the package has a slot for
    /// it and an edge of its modes.
    pub fn has_route_edges_for_profile(&self, profile: MobilityProfile) -> bool {
        self.profile_bit(profile) != 0
            && self.metadata.mode_mask_union & profile.mobility_mode_mask() != 0
    }

    pub fn view(&self) -> Sections<'_> {
        Sections {
            first_out: self.slice(Section::NodeFirstOut),
            node_xyz_fixed: self.slice(Section::NodeXyzFixed),
            node_lat_e7: self.slice(Section::NodeLatE7),
            node_lng_e7: self.slice(Section::NodeLngE7),
            node_lat_lng: self.slice(Section::NodeLatLng),
            node_lat_lng_nodes: self.slice(Section::NodeLatLngNodes),
            edges: self.edge_fields(),
            edge_id_delta: self.slice(Section::EdgeId),
            edge_ids_implied: self.format_version >= 3,
            built_edge_id_lookup: &self.edge_id_lookup,
            edge_id_base: self.layout.edge_id_base,
            node_source_low: self.slice(Section::NodeSourceIdLow),
            node_source_high: self.slice(Section::NodeSourceIdHigh),
            built_osm_node_lookup: &self.osm_node_lookup,
            edge_length: self.slice(Section::EdgeLength),
            edge_shared_info: self.slice(Section::EdgeSharedInfo),
            heading_start: self.slice(Section::EdgeHeadingStart),
            lone_heading_end: self.slice(Section::LoneHeadingEnd),
            cch_rank: self.slice(Section::CchRank),
            nodes_by_rank: self.layout.nodes_by_rank,
            edge_cost: self.slice(Section::EdgeCost),
            si_way: WayIds {
                ids: self.slice(Section::SharedInfoWay),
                wide_shared: self.slice(Section::SharedInfoWayWideShared),
                wide: self.slice(Section::SharedInfoWayWide),
            },
            si_name: self.class_tokens(Section::SharedInfoName),
            si_ref: self.class_tokens(Section::SharedInfoRef),
            si_route_refs: RouteRefs {
                start: self.slice(Section::SharedInfoRouteRefStart),
                pool: self.slice(Section::SharedInfoRouteRefPool),
                class: self.slice(Section::SharedAttrClass),
            },
            si_attr_class: self.slice(Section::SharedAttrClass),
            simple_from: self.slice(Section::SimpleFrom),
            simple_to: self.slice(Section::SimpleTo),
            simple_mask: self.profile_masks(Section::SimpleMask, Section::SimpleMask16),
            complex_to: self.slice(Section::ComplexTo),
            complex_mask: self.profile_masks(Section::ComplexMask, Section::ComplexMask16),
            complex_prefix_start: self.slice(Section::ComplexPrefixStart),
            complex_prefix_pool: self.slice(Section::ComplexPrefixPool),
            lone_in_present: self.slice(Section::LoneInPresent),
            lone_in_edge: self.slice(Section::LoneInEdge),
            lone_in_target: self.slice(Section::LoneInTarget),
            shape_start: self.byte_offsets(Section::ShapeStart, Section::ShapeStart64),
            shape_bytes: self.slice(Section::ShapeBytes),
            exact_shape_shared: self.slice(Section::ExactShapeShared),
            exact_shape_start: self.slice(Section::ExactShapeStart),
            exact_shape_points: self.slice(Section::ExactShapePoints),
            si_cost_flags: self.slice(Section::SharedInfoCostFlags),
            si_cost_classes: self.slice(Section::SharedInfoCostClasses),
            si_speeds: self.slice(Section::SharedInfoSpeeds),
            si_cost_tuple: self.cost_tuples(),
            si_legal_reason: self.slice(Section::SharedInfoLegalReason),
            si_elevation: self.slice(Section::SegmentElevation),
            barrier_node: self.slice(Section::BarrierNode),
            barrier_class: self.slice(Section::BarrierClass),
            barrier_access: self.barrier_accesses(),
            profiles: &self.profiles,
            piece_kinds: PieceKinds {
                chain: self.slice(Section::PieceChain),
                tree: self.slice(Section::PieceTree),
                words: self.counts.node_count.div_ceil(64),
            },
            sar: self.metadata.sar,
            conditional_edges: self.slice(Section::ConditionalEdges),
            conditional_shared: self.slice(Section::ConditionalShared),
            conditional_start: self.slice(Section::ConditionalStart),
            conditional_pool: self.slice(Section::ConditionalPool),
            string_start: self.byte_offsets(Section::StringStart, Section::StringStart64),
            string_bytes: self.slice(Section::StringBytes),
            cch_first_up: self.slice(Section::CchFirstUp),
            cch_up_head: self.slice(Section::CchUpHead),
            cch_metric: self.slice(Section::CchMetric),
            cch_metric_columns: self.cch_metric_columns,
            cch_search_arcs: self.slice(Section::CchSearchArcs),
            cch_search_columns: self.cch_search_columns,
            cch_search_slopes: self.cch_search_slopes,
            node_owner: self.slice(Section::NodeOwner),
            portal_edge: self.section_raw(Section::PortalEdge),
            portal_ref: self.section_raw(Section::PortalRef),
            portal_bound: self.slice(Section::PortalBound),
            portal_bound_columns: self.portal_bound_columns,
            turns: crate::turn_metric::StoredTurns {
                revision: self.turn_revision,
                metrics: self.turn_metrics,
                rank: self.slice(Section::TurnRank),
                parent: self.slice(Section::TurnParent),
                first: self.slice(Section::TurnArcFirst),
                head: self.slice(Section::TurnArcHead),
                weight: self.slice(Section::TurnArcWeight),
            },
            node_count: self.counts.node_count,
            edge_count: self.counts.edge_count,
        }
    }

    fn class_tokens(&self, section: Section) -> ClassTokens<'_> {
        ClassTokens {
            tokens: self.slice(section),
            class: self.slice(Section::SharedAttrClass),
        }
    }

    pub fn column_for(&self, profile: MobilityProfile) -> Option<usize> {
        self.profiles.column(profile)
    }

    pub fn heuristic_cost_per_m(&self, profile: MobilityProfile) -> f64 {
        self.profiles.heuristic_cost_per_m(profile)
    }
}

pub struct ParsedHeader {
    version: u32,
    counts: PackageCounts,
    layout: PackageLayout,
    profile_columns: [u8; PROFILE_SLOTS],
    heuristic_cost_per_m: [f64; PROFILE_SLOTS],
    /// Each known section's (offset, length); (0, 0) when absent.
    sections: [(usize, usize); SECTION_COUNT],
    /// Every table entry, in table order.
    entries: Vec<TableEntry>,
    /// The section table's (offset, length).
    table: (usize, usize),
    unknown_sections: Vec<UnknownSection>,
    /// The [`Section::AttrClassBytes`] entry's `param` (format 3), or 0
    /// (format 2, whose records hold exactly revision 1's fields).
    leg_attrs_revision: u32,
    /// The [`Section::CchMetric`] entry's `param`, or 0 without one.
    cch_metric_columns: u32,
    /// The columns and slopes of the [`Section::CchSearchArcs`] entry's
    /// `param` ([`crate::search_arcs::of_param`]), or 0 without one.
    cch_search_columns: u32,
    cch_search_slopes: u32,
    /// The [`Section::PortalBound`] entry's `param`, or 0 without one.
    portal_bound_columns: u32,
    /// See [`PackageFile`]'s fields of the same names.
    turn_revision: u32,
    turn_metrics: u32,
    root_checksum_hex: String,
    identity_hash_hex: String,
}

/// One section table entry, as read.
struct TableEntry {
    id: u32,
    /// The known section of that id.
    section: Option<Section>,
    offset: usize,
    len: usize,
    hash: [u8; 32],
}

/// Parses and checks the header and section table of a `file_len`-byte
/// package whose first bytes are `header`; `read_table(offset, len)` returns
/// the section table's bytes.
pub fn parse_header(
    header: &[u8],
    file_len: usize,
    read_table: impl FnOnce(usize, usize) -> Result<Vec<u8>, RoutingPackageError>,
) -> Result<ParsedHeader, RoutingPackageError> {
    if header.len() < HEADER_FIXED_BYTES || &header[0..8] != MAGIC {
        return Err(RoutingPackageError::Invalid(
            "not a routing package (missing header magic)".into(),
        ));
    }
    let version = u32::from_le_bytes(
        header[HEADER_VERSION..HEADER_VERSION + 4]
            .try_into()
            .unwrap(),
    );
    let readable = MIN_READ_FORMAT_VERSION..=MAX_READ_FORMAT_VERSION;
    if version < MIN_READ_FORMAT_VERSION {
        return Err(RoutingPackageError::Outdated(format!(
            "routing package format {version}, this build reads formats {readable:?}"
        )));
    }
    if version > MAX_READ_FORMAT_VERSION {
        return Err(RoutingPackageError::TooNew(format!(
            "routing package format {version}, this build reads formats {readable:?}"
        )));
    }
    if version == 2 {
        parse_header_v2(header, file_len, read_table)
    } else {
        parse_header_v3(header, file_len, read_table)
    }
}

fn read_u32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

fn read_u64(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

/// The root checksum: blake3 over the header with its checksum field (at
/// `checksum_at`) zeroed, then the table.
fn root_checksum(header: &[u8], checksum_at: usize, table: &[u8]) -> blake3::Hash {
    let mut zeroed = header[..HEADER_FIXED_BYTES].to_vec();
    zeroed[checksum_at..checksum_at + 32].fill(0);
    let mut root = blake3::Hasher::new();
    root.update(&zeroed);
    root.update(table);
    root.finalize()
}

/// The six counts at `at` (u64 each).
fn read_counts(header: &[u8], at: usize) -> Result<PackageCounts, RoutingPackageError> {
    // `as usize` would truncate on 32-bit targets.
    let count = |slot: usize| {
        usize::try_from(read_u64(header, at + slot * 8)).map_err(|_| {
            RoutingPackageError::Invalid("header count exceeds this target's address space".into())
        })
    };
    Ok(PackageCounts {
        node_count: count(0)?,
        edge_count: count(1)?,
        shared_info_count: count(2)?,
        simple_restriction_count: count(3)?,
        complex_restriction_count: count(4)?,
        column_count: count(5)?,
    })
}

fn read_profiles(
    header: &[u8],
    columns_at: usize,
    heuristic_at: usize,
) -> ([u8; PROFILE_SLOTS], [f64; PROFILE_SLOTS]) {
    let mut profile_columns = [NO_COLUMN; PROFILE_SLOTS];
    profile_columns[..FORMAT_2_PROFILE_SLOTS]
        .copy_from_slice(&header[columns_at..columns_at + FORMAT_2_PROFILE_SLOTS]);
    let mut heuristic_cost_per_m = [0.0; PROFILE_SLOTS];
    for (slot, value) in heuristic_cost_per_m[..FORMAT_2_PROFILE_SLOTS]
        .iter_mut()
        .enumerate()
    {
        *value = f64::from_bits(read_u64(header, heuristic_at + slot * 8));
    }
    (profile_columns, heuristic_cost_per_m)
}

/// Format 2: a positional table of [`FORMAT2_SECTION_COUNT`] entries right
/// after the header, sections in table order.
fn parse_header_v2(
    header: &[u8],
    file_len: usize,
    read_table: impl FnOnce(usize, usize) -> Result<Vec<u8>, RoutingPackageError>,
) -> Result<ParsedHeader, RoutingPackageError> {
    let invalid = |message: &str| RoutingPackageError::Invalid(message.to_string());
    let listed = FORMAT2_SECTION_COUNT;
    if read_u32(header, HEADER_SECTION_COUNT) as usize != listed {
        return Err(invalid("unexpected section count"));
    }
    let table_len = listed * TABLE_ENTRY_BYTES;
    let table_end = HEADER_FIXED_BYTES + table_len;
    if file_len < table_end {
        return Err(invalid("truncated section table"));
    }
    let table = read_table(HEADER_FIXED_BYTES, table_len)?;
    let root = root_checksum(header, HEADER_ROOT_CHECKSUM, &table);
    if root.as_bytes()[..] != header[HEADER_ROOT_CHECKSUM..HEADER_ROOT_CHECKSUM + 32] {
        return Err(invalid(
            "header or section table does not match the root checksum",
        ));
    }
    let counts = read_counts(header, HEADER_COUNTS)?;
    if read_u64(header, HEADER_COUNTS + 6 * 8) != 0 {
        return Err(invalid("reserved header count is not zero"));
    }
    let layout = PackageLayout {
        node_e7_derived: read_u32(header, HEADER_LAYOUT_FLAGS) & LAYOUT_NODE_E7_DERIVED != 0,
        edge_id_base: read_u64(header, HEADER_EDGE_ID_BASE),
        nodes_by_rank: false,
        packed_edges: false,
    };
    let (profile_columns, heuristic_cost_per_m) =
        read_profiles(header, HEADER_PROFILE_COLUMNS, HEADER_HEURISTIC);
    let mut sections = [(0usize, 0usize); SECTION_COUNT];
    let mut entries = Vec::with_capacity(listed);
    let mut previous_end = table_end;
    for (index, section) in sections.iter_mut().enumerate().take(listed) {
        let entry = &table[index * TABLE_ENTRY_BYTES..(index + 1) * TABLE_ENTRY_BYTES];
        let read = |at: usize| usize::try_from(read_u64(entry, at)).ok();
        let (Some(offset), Some(len)) = (read(0), read(8)) else {
            return Err(invalid("section out of bounds or misaligned"));
        };
        // Sections are laid out in table order, each after the previous one.
        if !offset.is_multiple_of(SECTION_ALIGN)
            || offset < previous_end
            || offset.checked_add(len).is_none_or(|end| end > file_len)
            || !len.is_multiple_of(SECTION_ELEMENT_BYTES[index])
        {
            return Err(invalid("section out of bounds or misaligned"));
        }
        previous_end = offset + len;
        *section = (offset, len);
        entries.push(TableEntry {
            id: index as u32,
            section: Section::from_index(index),
            offset,
            len,
            hash: entry[16..48].try_into().unwrap(),
        });
    }
    if previous_end.next_multiple_of(SECTION_ALIGN) != file_len {
        return Err(invalid("file length does not match the section table"));
    }
    let root_checksum_hex = root.to_hex().to_string();
    Ok(ParsedHeader {
        version: 2,
        counts,
        layout,
        profile_columns,
        heuristic_cost_per_m,
        sections,
        entries,
        table: (HEADER_FIXED_BYTES, table_len),
        unknown_sections: Vec::new(),
        leg_attrs_revision: 0,
        cch_metric_columns: 0,
        cch_search_columns: 0,
        cch_search_slopes: 0,
        portal_bound_columns: 0,
        turn_revision: 0,
        turn_metrics: 0,
        identity_hash_hex: root_checksum_hex.clone(),
        root_checksum_hex,
    })
}

/// Format 3 (`docs/design/format-3.md`, section 2): a tagged table anywhere
/// after the header (its offset is in the header), entries sorted by (id,
/// param), sections in any order, packed with zero padding to 64 bytes.
fn parse_header_v3(
    header: &[u8],
    file_len: usize,
    read_table: impl FnOnce(usize, usize) -> Result<Vec<u8>, RoutingPackageError>,
) -> Result<ParsedHeader, RoutingPackageError> {
    let invalid = |message: String| RoutingPackageError::Invalid(message);
    let entry_count = read_u32(header, HEADER_SECTION_COUNT) as usize;
    if entry_count > MAX_TABLE_ENTRIES {
        return Err(invalid(format!(
            "the section table has {entry_count} entries, more than {MAX_TABLE_ENTRIES}"
        )));
    }
    let table_len = entry_count * TABLE_ENTRY_BYTES_V3;
    let table_offset = usize::try_from(read_u64(header, HEADER_V3_TABLE_OFFSET))
        .ok()
        .filter(|offset| {
            offset.is_multiple_of(SECTION_ALIGN)
                && *offset >= HEADER_FIXED_BYTES
                && offset
                    .checked_add(table_len)
                    .is_some_and(|end| end <= file_len)
        })
        .ok_or_else(|| invalid("section table out of bounds or misaligned".into()))?;
    let table = read_table(table_offset, table_len)?;
    let root = root_checksum(header, HEADER_V3_ROOT_CHECKSUM, &table);
    if root.as_bytes()[..] != header[HEADER_V3_ROOT_CHECKSUM..HEADER_V3_ROOT_CHECKSUM + 32] {
        return Err(invalid(
            "header or section table does not match the root checksum".into(),
        ));
    }
    let counts = read_counts(header, HEADER_V3_COUNTS)?;
    let flags = read_u64(header, HEADER_V3_LAYOUT_FLAGS);
    let unknown_flags =
        flags & !u64::from(LAYOUT_NODE_E7_DERIVED | LAYOUT_NODES_BY_RANK | LAYOUT_PACKED_EDGES);
    if unknown_flags != 0 {
        return Err(RoutingPackageError::TooNew(format!(
            "the package needs layout flags {unknown_flags:#x}, which this build doesn't read"
        )));
    }
    let layout = PackageLayout {
        node_e7_derived: flags & u64::from(LAYOUT_NODE_E7_DERIVED) != 0,
        edge_id_base: read_u64(header, HEADER_V3_EDGE_ID_BASE),
        nodes_by_rank: flags & u64::from(LAYOUT_NODES_BY_RANK) != 0,
        packed_edges: flags & u64::from(LAYOUT_PACKED_EDGES) != 0,
    };
    if header[HEADER_V3_ZERO].iter().any(|byte| *byte != 0) {
        return Err(invalid("reserved header bytes are not zero".into()));
    }

    let mut sections = [(0usize, 0usize); SECTION_COUNT];
    let mut present = [false; SECTION_COUNT];
    let mut entries = Vec::with_capacity(entry_count);
    let mut unknown_sections = Vec::new();
    let mut leg_attrs_revision = 0;
    let mut cch_metric_columns = 0;
    let (mut cch_search_columns, mut cch_search_slopes) = (0, 0);
    let mut portal_bound_columns = 0;
    let (mut turn_revision, mut turn_metrics) = (0, 0);
    let mut identity = blake3::Hasher::new();
    identity.update(IDENTITY_HASH_TAG);
    let mut identity_header = header[..HEADER_FIXED_BYTES].to_vec();
    // The entry count and table offset change when a non-identity section is
    // added or moved; the checksum covers those.
    identity_header[HEADER_SECTION_COUNT..HEADER_V3_COUNTS].fill(0);
    identity_header[HEADER_V3_ROOT_CHECKSUM..].fill(0);
    identity.update(&identity_header);
    let mut previous_key = None;
    for raw in table.as_chunks::<TABLE_ENTRY_BYTES_V3>().0 {
        let (id, param, flags, elem) = (
            read_u32(raw, 0),
            read_u32(raw, 4),
            read_u32(raw, 8),
            read_u32(raw, 12),
        );
        if previous_key.is_some_and(|key| key >= (id, param)) {
            return Err(invalid(
                "section table entries are not sorted by (id, param) or repeat one".into(),
            ));
        }
        previous_key = Some((id, param));
        let (Some(offset), Some(len)) = (
            usize::try_from(read_u64(raw, 16)).ok(),
            usize::try_from(read_u64(raw, 24)).ok(),
        ) else {
            return Err(invalid(format!("section {id} out of bounds or misaligned")));
        };
        if flags & !(SECTION_REQUIRED | SECTION_IDENTITY) != 0 {
            return Err(invalid(format!(
                "section {id} has unknown flags {flags:#x}"
            )));
        }
        if elem == 0
            || !offset.is_multiple_of(SECTION_ALIGN)
            || offset < HEADER_FIXED_BYTES
            || offset.checked_add(len).is_none_or(|end| end > file_len)
            || !len.is_multiple_of(elem as usize)
        {
            return Err(invalid(format!("section {id} out of bounds or misaligned")));
        }
        // Derived data under other turn costs is no use here.
        let section = Section::from_id(id).filter(|known| {
            !known.counts_turn_floors()
                || turn_floor_revision(param) == crate::turn_cost::TURN_FLOOR_REVISION
        });
        match section {
            Some(known) => {
                if known.format_3_presence() == Presence::Retired {
                    return Err(invalid(format!(
                        "section {id} ({}) is retired in format 3",
                        known.name()
                    )));
                }
                let param_ok = match known {
                    Section::AttrClassBytes => param >= 1,
                    Section::CchMetric => param != 0,
                    Section::CchSearchArcs => crate::search_arcs::of_param(param).0 != 0,
                    Section::PortalBound => param & 0xffff != 0 && param >> 24 == 0,
                    Section::TurnRank => param != 0,
                    Section::TurnParent => param != 0,
                    // The table is in id order: the first of them came.
                    Section::TurnArcFirst | Section::TurnArcHead | Section::TurnArcWeight => {
                        param == turn_metrics
                    }
                    _ => param == 0,
                };
                if elem as usize != known.element_bytes()
                    || flags != known.format_3_flags()
                    || !param_ok
                {
                    return Err(invalid(format!(
                        "section {id} ({}) has the wrong element size, flags or parameter",
                        known.name()
                    )));
                }
                if present[known as usize] {
                    return Err(invalid(format!(
                        "section {id} ({}) appears more than once",
                        known.name()
                    )));
                }
                if known == Section::AttrClassBytes {
                    leg_attrs_revision = param;
                }
                if known == Section::CchMetric {
                    cch_metric_columns = param;
                }
                if known == Section::CchSearchArcs {
                    (cch_search_columns, cch_search_slopes) = crate::search_arcs::of_param(param);
                }
                if known == Section::PortalBound {
                    portal_bound_columns = param & 0xffff;
                }
                match known {
                    Section::TurnRank => turn_revision = param,
                    Section::TurnParent => turn_metrics = param,
                    _ => {}
                }
                sections[known as usize] = (offset, len);
                present[known as usize] = true;
            }
            None if flags & SECTION_REQUIRED != 0 && id >= EXPERIMENTAL_SECTION_ID => {
                return Err(invalid(format!(
                    "experimental section {id:#x} is flagged REQUIRED"
                )));
            }
            None if flags & SECTION_REQUIRED != 0 => {
                return Err(RoutingPackageError::TooNew(format!(
                    "the package needs section {id}, which this build doesn't read"
                )));
            }
            None => unknown_sections.push(UnknownSection {
                id,
                param,
                flags,
                element_bytes: elem,
                byte_len: len as u64,
            }),
        }
        let hash: [u8; 32] = raw[32..64].try_into().unwrap();
        if flags & SECTION_IDENTITY != 0 {
            identity.update(&raw[0..16]);
            identity.update(&raw[24..32]);
            identity.update(&hash);
        }
        entries.push(TableEntry {
            id,
            section,
            offset,
            len,
            hash,
        });
    }
    // The header, the table and the sections, in file order: each starts
    // where the one before ends, rounded up to 64 bytes, so they don't
    // overlap and only padding lies between them; the file ends at the last
    // end rounded up.
    let mut regions = entries
        .iter()
        .map(|entry| (entry.offset, entry.len))
        .chain([(0, HEADER_FIXED_BYTES), (table_offset, table_len)])
        .collect::<Vec<_>>();
    regions.sort_unstable_by_key(|(offset, len)| (*offset, *offset + *len));
    let mut end = 0usize;
    for (offset, len) in regions {
        if offset != end.next_multiple_of(SECTION_ALIGN) {
            return Err(invalid(
                "sections overlap, or leave more than padding between them".into(),
            ));
        }
        end = offset + len;
    }
    if end.next_multiple_of(SECTION_ALIGN) != file_len {
        return Err(invalid(
            "file length does not match the section table".into(),
        ));
    }
    for section in SECTIONS {
        if section.format_3_presence() == Presence::Optional {
            continue;
        }
        let expected = section.is_written(PackageFormat::V3, layout);
        if present[section as usize] != expected {
            return Err(invalid(format!(
                "section {} ({}) is {}",
                section.id(),
                section.name(),
                if expected {
                    "missing"
                } else {
                    "present against its rule"
                }
            )));
        }
    }
    Ok(ParsedHeader {
        version: 3,
        counts,
        layout,
        profile_columns: [NO_COLUMN; PROFILE_SLOTS],
        heuristic_cost_per_m: [0.0; PROFILE_SLOTS],
        sections,
        entries,
        table: (table_offset, table_len),
        unknown_sections,
        leg_attrs_revision,
        cch_metric_columns,
        cch_search_columns,
        cch_search_slopes,
        portal_bound_columns,
        turn_revision,
        turn_metrics,
        root_checksum_hex: root.to_hex().to_string(),
        identity_hash_hex: identity.finalize().to_hex().to_string(),
    })
}

/// Borrowed, pre-sliced access to every section; built once per query.
#[derive(Clone, Copy)]
pub struct Sections<'g> {
    pub first_out: &'g [u32],
    /// Per node, its rank in the CCH elimination order; empty without one
    /// (format 1), or when the rank is the node id (`nodes_by_rank`).
    /// Checked to be a permutation at open. Read through [`Self::cch_ranks`].
    pub cch_rank: &'g [u32],
    /// Node `i` has rank `i` (format 3's rank numbering).
    pub nodes_by_rank: bool,
    /// Per node its unit vector in fixed point ([`fixed_xyz`]); read through
    /// [`Self::xyz`].
    pub node_xyz_fixed: &'g [i32],
    /// Empty when E7 positions derive from `node_xyz_fixed`.
    pub node_lat_e7: &'g [i32],
    pub node_lng_e7: &'g [i32],
    /// Exact (lat, lng) pairs of `node_lat_lng_nodes`.
    pub node_lat_lng: &'g [f64],
    /// The sorted nodes that are not their E7 position.
    pub node_lat_lng_nodes: &'g [u32],
    /// The edges' targets, twins, access, flags, road ranks, junctions,
    /// inferred speeds and durations, packed or not: read them through
    /// [`Self::edge_target`] and its siblings.
    pub edges: EdgeFields<'g>,
    /// Edge id - `edge_id_base` per edge (see [`Self::edge_id`]); empty
    /// when the ids are implied.
    pub edge_id_delta: &'g [u32],
    /// Edge `i` has id `edge_id_base + i` (format 3).
    pub edge_ids_implied: bool,
    /// The id lookup, built on first use (see [`Self::edge_id_lookup`]).
    pub built_edge_id_lookup: &'g OnceLock<Vec<u32>>,
    pub edge_id_base: u64,
    /// Per node the low 32 and high 16 bits of its OSM node id (format 3;
    /// empty in format 2); read through [`Self::osm_node_id`].
    pub node_source_low: &'g [u32],
    pub node_source_high: &'g [u16],
    /// The reverse lookup, built on first use (see
    /// [`Self::nodes_with_osm_id`]).
    pub built_osm_node_lookup: &'g OnceLock<Vec<u32>>,
    pub edge_length: &'g [f32],
    pub edge_shared_info: &'g [u32],
    pub heading_start: &'g [u16],
    pub edge_cost: &'g [f32],
    pub si_way: WayIds<'g>,
    /// Name and ref tokens of a shared info (`si_name[shared]`).
    pub si_name: ClassTokens<'g>,
    pub si_ref: ClassTokens<'g>,
    /// Route-ref tokens of a shared info (`si_route_refs.get(shared)`).
    pub si_route_refs: RouteRefs<'g>,
    /// The attribute class of each shared info ([`Section::SharedAttrClass`]).
    pub si_attr_class: &'g [u32],
    pub simple_from: &'g [u32],
    pub simple_to: &'g [u32],
    /// Slot bits per simple restriction (test with [`Self::profile_bit`]).
    pub simple_mask: ProfileMasks<'g>,
    pub complex_to: &'g [u32],
    pub complex_mask: ProfileMasks<'g>,
    pub complex_prefix_start: &'g [u32],
    pub complex_prefix_pool: &'g [u32],
    /// `[node / 64]` bits at the targets of `lone_in_edge`.
    pub lone_in_present: &'g [u64],
    /// The edges without a twin, sorted by (target, edge).
    pub lone_in_edge: &'g [u32],
    /// The targets of `lone_in_edge`, with packed edges; empty without
    /// (see [`Sections::lone_in_edges`]).
    pub lone_in_target: &'g [u32],
    /// Their end headings.
    pub lone_heading_end: &'g [u16],
    /// Byte offsets of every [`SHAPE_START_STRIDE`]th shape in
    /// `shape_bytes`, then its length.
    pub shape_start: ByteOffsets<'g>,
    pub shape_bytes: &'g [u8],
    pub exact_shape_shared: &'g [u32],
    pub exact_shape_start: &'g [u32],
    pub exact_shape_points: &'g [f64],
    /// Costing inputs per costing tuple: index them with
    /// [`Self::cost_tuple`].
    pub si_cost_flags: &'g [u8],
    pub si_cost_classes: &'g [u32],
    pub si_speeds: &'g [f32],
    /// Each shared info's costing tuple.
    pub si_cost_tuple: CostTuples<'g>,
    /// Each shared info's [`crate::sar::LegalReason`] byte.
    pub si_legal_reason: &'g [u8],
    /// The sorted barrier nodes, their SAR classes and their access in
    /// normal routing.
    pub barrier_node: &'g [u32],
    pub barrier_class: &'g [u8],
    pub barrier_access: BarrierAccesses<'g>,
    /// The package's profile slots.
    pub profiles: &'g ProfileMap,
    /// Each stored column's marked chain and tree nodes.
    pub piece_kinds: PieceKinds<'g>,
    /// The package's SAR data.
    pub sar: crate::sar::SarPackageInfo,
    pub conditional_edges: &'g [u32],
    pub conditional_shared: &'g [u32],
    pub conditional_start: &'g [u32],
    pub conditional_pool: &'g [u32],
    pub string_start: ByteOffsets<'g>,
    pub string_bytes: &'g [u8],
    /// The stored CCH topology (node ids are ranks), checked at open; empty
    /// when the package stores none (see `docs/design/stored-potentials.md`).
    pub cch_first_up: &'g [u64],
    pub cch_up_head: &'g [u32],
    /// The stored metrics: per column of `cch_metric_columns` (a bitmask),
    /// in column order, the up weights of every arc then the down weights.
    /// Read through [`Self::stored_cch_metric`].
    pub cch_metric: &'g [f32],
    pub cch_metric_columns: u32,
    /// The stored search arcs of `cch_search_columns` (a bitmask), checked
    /// at open. Read through [`Self::stored_search_arcs`] and
    /// [`Self::stored_slope_arcs`].
    pub cch_search_arcs: &'g [u32],
    pub cch_search_columns: u32,
    /// The revision of the slopes its walking columns' arcs weigh; 0: none.
    pub cch_search_slopes: u32,
    /// The stub nodes' bits ([`Section::NodeOwner`]), checked at open; empty
    /// when the package owns every node. Read through [`Self::is_stub`].
    pub node_owner: &'g [u64],
    /// The portal edges and their references ([`Section::PortalEdge`],
    /// [`Section::PortalRef`]), checked at open. Read through
    /// [`Self::portal_edge`] and [`Self::portal_ref`].
    pub portal_edge: &'g [u8],
    pub portal_ref: &'g [u8],
    /// The portal bounds ([`Section::PortalBound`]): per column of
    /// `portal_bound_columns` (a bitmask), in column order, entering ×
    /// leaving bounds, checked at open. Read through [`Self::portal_bounds`].
    pub portal_bound: &'g [f32],
    pub portal_bound_columns: u32,
    /// The stored turn metrics ([`Section::TurnRank`] and the four after
    /// it), checked at open; empty without them.
    pub turns: crate::turn_metric::StoredTurns<'g>,
    /// [`Section::SegmentElevation`]: three words per shared info, empty
    /// without the `elevation` group. Read through
    /// [`Self::segment_elevation`].
    pub si_elevation: &'g [u16],
    pub node_count: usize,
    pub edge_count: usize,
}

/// In-edges a node holds without allocating ([`InEdges`]).
const IN_EDGES_INLINE: usize = 8;

/// Collects a node's (in-edge, source) pairs, inline up to
/// [`IN_EDGES_INLINE`].
#[derive(Default)]
struct InEdgeBuffer {
    inline: [(u32, u32); IN_EDGES_INLINE],
    len: usize,
    spilled: Vec<(u32, u32)>,
}

impl InEdgeBuffer {
    #[inline]
    fn push(&mut self, item: (u32, u32)) {
        if self.len < IN_EDGES_INLINE {
            self.inline[self.len] = item;
            self.len += 1;
        } else {
            if self.spilled.is_empty() {
                self.spilled.extend_from_slice(&self.inline);
            }
            self.spilled.push(item);
        }
    }

    /// The pairs in ascending edge order (edges are distinct).
    #[inline]
    fn into_sorted(mut self) -> InEdges {
        if !self.spilled.is_empty() {
            self.spilled.sort_unstable();
            return InEdges::Spilled(self.spilled.into_iter());
        }
        // Insertion sort: a node has a few in-edges, mostly in order already.
        let items = &mut self.inline[..self.len];
        for at in 1..items.len() {
            let item = items[at];
            let mut to = at;
            while to > 0 && items[to - 1].0 > item.0 {
                items[to] = items[to - 1];
                to -= 1;
            }
            items[to] = item;
        }
        InEdges::Inline {
            items: self.inline,
            at: 0,
            len: self.len,
        }
    }
}

/// The edges into a node, each with its source, in ascending edge order
/// ([`Sections::in_edges`]).
pub enum InEdges {
    /// At most `IN_EDGES_INLINE` (8) in-edges.
    Inline {
        items: [(u32, u32); IN_EDGES_INLINE],
        at: usize,
        len: usize,
    },
    /// Derived, for a node with more than `IN_EDGES_INLINE` (8) in-edges.
    Spilled(std::vec::IntoIter<(u32, u32)>),
}

impl Iterator for InEdges {
    /// (edge, its source)
    type Item = (u32, u32);

    #[inline]
    fn next(&mut self) -> Option<(u32, u32)> {
        match self {
            InEdges::Inline { items, at, len } => {
                let item = *items[..*len].get(*at)?;
                *at += 1;
                Some(item)
            }
            InEdges::Spilled(items) => items.next(),
        }
    }
}

/// What a node is in a stored column's piece classification (see
/// [`PieceKinds`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PieceKind {
    /// A junction, an unmarked node of a piece, or no data.
    Other,
    /// A marked degree-2 node of the 2-core.
    Chain,
    /// A marked node off the 2-core (in a dead-end tree).
    Tree,
}

/// Per stored column, the nodes the route search may walk through without
/// queueing labels. On the undirected simple graph
/// of the column's usable arcs, peeling nodes of degree at most one leaves
/// the 2-core, whose nodes of degree three or more are junctions; the other
/// nodes form pieces (a dead-end tree off one junction, or a chain of
/// degree-2 core nodes with the trees hanging off it between one or two
/// junctions). A node of a piece with a junction neighbour is marked, as a
/// chain node (in the core) or a tree node, unless it or a node of the trees
/// below it is a turn restriction's via node or can turn round without a
/// U-turn (a usable self-loop, two segments or two same-direction edges to
/// one neighbour).
#[derive(Clone, Copy)]
pub struct PieceKinds<'g> {
    /// `[column][node / 64]`.
    chain: &'g [u64],
    tree: &'g [u64],
    words: usize,
}

impl<'g> PieceKinds<'g> {
    /// Builds kinds from `[column][node / 64]` bit words (tests, in-memory
    /// packages).
    pub fn new(chain: &'g [u64], tree: &'g [u64], node_count: usize) -> Self {
        Self {
            chain,
            tree,
            words: node_count.div_ceil(64),
        }
    }

    /// Whether the package classifies its columns.
    pub fn is_present(&self) -> bool {
        !self.chain.is_empty()
    }

    /// Column `column`'s bits, if the package has them.
    pub fn column(&self, column: usize) -> Option<ColumnPieceKinds<'g>> {
        let range = column * self.words..(column + 1) * self.words;
        Some(ColumnPieceKinds {
            chain: self.chain.get(range.clone())?,
            tree: self.tree.get(range)?,
        })
    }
}

/// One stored column's [`PieceKinds`].
#[derive(Clone, Copy)]
pub struct ColumnPieceKinds<'g> {
    chain: &'g [u64],
    tree: &'g [u64],
}

impl<'g> ColumnPieceKinds<'g> {
    /// The words `node`'s marks are read from.
    pub(crate) fn words_of(&self, node: u32) -> [&'g [u64]; 2] {
        let word = node as usize / 64;
        [self.chain, self.tree].map(|bits| bits.get(word..word + 1).unwrap_or(&[]))
    }

    #[inline]
    pub fn kind(&self, node: u32) -> PieceKind {
        let (word, bit) = (node as usize / 64, 1u64 << (node % 64));
        if self.chain[word] & bit != 0 {
            PieceKind::Chain
        } else if self.tree[word] & bit != 0 {
            PieceKind::Tree
        } else {
            PieceKind::Other
        }
    }
}

/// Whether chain node `node` of a column (`kinds`, arc costs `cost`) sees
/// at most two neighbours over the usable arcs, leaving out tree nodes, no
/// self-loop, and at most one arc each way to each (see
/// `PackageFile::check_chain_marks`).
fn chain_node_is_valid(
    view: &Sections<'_>,
    kinds: ColumnPieceKinds<'_>,
    cost: &[f32],
    node: u32,
) -> bool {
    let n = node as usize;
    let mut neighbours = [u32::MAX; 2];
    // Per direction (out, in), the neighbours an arc already reaches.
    let mut seen = [[false; 2]; 2];
    let mut visit = |direction: usize, edge: u32, other: u32| {
        if !cost[edge as usize].is_finite() || kinds.kind(other) == PieceKind::Tree {
            return true;
        }
        if other == node {
            return false;
        }
        let slot = match neighbours.iter().position(|seen| *seen == other) {
            Some(slot) => slot,
            None => match neighbours.iter().position(|seen| *seen == u32::MAX) {
                Some(slot) => {
                    neighbours[slot] = other;
                    slot
                }
                None => return false,
            },
        };
        !std::mem::replace(&mut seen[direction][slot], true)
    };
    // The in-edges are the out-edges' twins and the lone in-edges (see
    // `Sections::in_edges`), in any order.
    for edge in view.first_out[n]..view.first_out[n + 1] {
        let target = view.edge_target(edge as usize);
        if !visit(0, edge, target) {
            return false;
        }
        let twin = view.edge_twin(edge as usize);
        if twin != NO_TWIN && !visit(1, twin, target) {
            return false;
        }
    }
    if view.lone_in_present[n / 64] & (1 << (n % 64)) != 0 {
        for edge in &view.lone_in_edge[view.lone_in_edges(node)] {
            if !visit(1, *edge, view.edge_source(*edge as usize)) {
                return false;
            }
        }
    }
    true
}

/// A token per shared info, read as `tokens[shared]`: stored per attribute
/// class (a shared info's name and ref are part of its class's key, so the
/// class determines them).
#[derive(Clone, Copy)]
pub struct ClassTokens<'g> {
    tokens: &'g [u32],
    /// The attribute class per shared info.
    class: &'g [u32],
}

impl std::ops::Index<usize> for ClassTokens<'_> {
    type Output = u32;

    #[inline]
    fn index(&self, shared: usize) -> &u32 {
        &self.tokens[self.class[shared] as usize]
    }
}

/// Sorted route-ref tokens per shared info, stored per attribute class (the
/// class key holds the route refs).
#[derive(Clone, Copy)]
pub struct RouteRefs<'g> {
    /// Offsets into `pool`, one per class + 1.
    start: &'g [u32],
    pool: &'g [u32],
    /// The attribute class per shared info.
    class: &'g [u32],
}

impl<'g> RouteRefs<'g> {
    /// Shared info `shared`'s route-ref tokens, sorted and distinct.
    #[inline]
    pub fn get(&self, shared: usize) -> &'g [u32] {
        let row = self.class[shared] as usize;
        let (start, end) = (self.start[row] as usize, self.start[row + 1] as usize);
        &self.pool[start..end]
    }
}

/// Way ids per shared info: `u32`, with [`WAY_ID_WIDE`] marking the ids
/// kept in a sorted exception list (synthetic negative ids, and ids from
/// `u32::MAX` up).
#[derive(Clone, Copy)]
pub struct WayIds<'g> {
    pub ids: &'g [u32],
    pub wide_shared: &'g [u32],
    pub wide: &'g [i64],
}

impl WayIds<'_> {
    /// The OSM way id of shared info `shared` (0: none).
    #[inline]
    pub fn get(&self, shared: usize) -> i64 {
        match self.ids[shared] {
            WAY_ID_WIDE => self
                .wide_shared
                .binary_search(&(shared as u32))
                .map_or(0, |at| self.wide[at]),
            id => i64::from(id),
        }
    }

    /// Whether two shared infos belong to the same (known) way.
    #[inline]
    pub fn same_way(&self, left: usize, right: usize) -> bool {
        let (a, b) = (self.ids[left], self.ids[right]);
        if a != WAY_ID_WIDE && b != WAY_ID_WIDE {
            return a != 0 && a == b;
        }
        let way = self.get(left);
        way != 0 && way == self.get(right)
    }

    pub fn len(&self) -> usize {
        self.ids.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Elements per task in the open checks' parallel scans: large enough that
/// a small section is one task, run where it is called.
pub(crate) const CHECK_CHUNK: usize = 1 << 16;

/// Nodes per task where an open check walks each node's edges.
const CHECK_NODES: usize = 1 << 13;

/// Whether `ok` holds for every value; checked in parallel by chunks, as
/// any section the size of the graph faults its pages in.
/// Headings are whole degrees below 360 (costing folds their differences
/// into 0..=180 and would overflow past it), or none.
fn heading_is_valid(heading: &u16) -> bool {
    *heading < 360 || *heading == NO_HEADING
}

fn junction_is_valid(byte: u8) -> bool {
    byte & !(junction::CONTROL_MASK | junction::MINOR_APPROACH) == 0
        && byte & junction::CONTROL_MASK <= TrafficControl::MAX_CODE
}

pub(crate) fn all_of<T: Sync>(values: &[T], ok: impl Fn(&T) -> bool + Sync) -> bool {
    use rayon::prelude::*;
    values
        .par_chunks(CHECK_CHUNK)
        .all(|chunk| chunk.iter().all(&ok))
}

/// Whether `values` never decrease, checked in parallel.
pub(crate) fn ascending<T: PartialOrd + Sync>(values: &[T]) -> bool {
    use rayon::prelude::*;
    values
        .par_windows(2)
        .with_min_len(CHECK_CHUNK)
        .all(|pair| pair[0] <= pair[1])
}

/// Whether `values` are distinct and below `limit`, checked in parallel
/// against a bitset of the values seen.
pub(crate) fn distinct_below(values: &[u32], limit: usize) -> bool {
    use rayon::prelude::*;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    let seen: Vec<AtomicU64> = (0..limit.div_ceil(64))
        .into_par_iter()
        .with_min_len(CHECK_CHUNK)
        .map(|_| AtomicU64::new(0))
        .collect();
    all_of(values, |value| {
        let value = *value as usize;
        let bit = 1 << (value % 64);
        value < limit && seen[value / 64].fetch_or(bit, Relaxed) & bit == 0
    })
}

/// The largest span of edge ids (largest id - smallest + 1) a package may
/// have for `edge_count` edges: the lookup from ids to edges is that long.
pub fn edge_id_span_limit(edge_count: usize) -> usize {
    edge_count
        .saturating_mul(4)
        .max(1 << 20)
        .min(u32::MAX as usize)
}

/// Mean Earth radius used for chord distances; any constant works as long as
/// the heuristic factor was derived with the same metric.
pub const EARTH_RADIUS_M: f64 = 6_371_008.8;

/// The unit vector of a position in degrees. Deterministic (see
/// [`crate::math`]): the compiler stores it in fixed point as
/// `NodeXyzFixed` ([`fixed_xyz`]).
pub fn unit_xyz(lat_deg: f64, lng_deg: f64) -> [f64; 3] {
    let (lat, lng) = (lat_deg.to_radians(), lng_deg.to_radians());
    let cos_lat = math::cos(lat);
    [
        cos_lat * math::cos(lng),
        cos_lat * math::sin(lng),
        math::sin(lat),
    ]
}

/// Straight 3-D chord between two unit vectors, in metres. Never exceeds the
/// great-circle distance, so it is a valid lower bound on any road path.
#[inline]
pub fn chord_m(a: [f64; 3], b: [f64; 3]) -> f64 {
    let (dx, dy, dz) = (a[0] - b[0], a[1] - b[1], a[2] - b[2]);
    (dx * dx + dy * dy + dz * dz).sqrt() * EARTH_RADIUS_M
}

impl<'g> Sections<'g> {
    /// The profile's bit in the package's masks; 0 without a slot.
    #[inline]
    pub fn profile_bit(&self, profile: MobilityProfile) -> u16 {
        self.profiles.bit(profile)
    }

    /// The node `edge` enters.
    #[inline]
    pub fn edge_target(&self, edge: usize) -> u32 {
        self.edges.target(edge)
    }

    /// Every edge's [`Self::edge_target`].
    #[inline]
    pub fn edge_targets(&self) -> EdgeTargets<'g> {
        self.edges.targets()
    }

    /// The twin of `edge` or [`NO_TWIN`] (see [`Section::EdgeTwin`]).
    #[inline]
    pub fn edge_twin(&self, edge: usize) -> u32 {
        self.edges.twin(edge)
    }

    /// The `EDGE_FLAG_*` bits of `edge`.
    #[inline]
    pub fn edge_flags(&self, edge: usize) -> u8 {
        self.edges.flags(edge)
    }

    /// The [`road_type_rank`] of `edge`.
    #[inline]
    pub fn edge_road_rank(&self, edge: usize) -> u8 {
        self.edges.road_rank(edge)
    }

    /// The inferred speed of `edge` in km/h, plus one; 0 for none.
    #[inline]
    pub fn edge_inferred_speed(&self, edge: usize) -> u16 {
        self.edges.inferred_speed(edge)
    }

    /// The slot bits of the profiles with legal access to `edge`, and its
    /// SAR bits.
    #[inline]
    pub fn edge_access(&self, edge: usize) -> EdgeAccess {
        self.edges.access(edge)
    }

    /// Cost column `column`'s durations of the edges.
    #[inline]
    pub fn edge_durations(&self, column: usize) -> EdgeDurations<'g> {
        self.edges.durations(column, self.edge_length)
    }

    /// The edges into `node` with their sources, in ascending edge order:
    /// the twins of the node's out-edges, whose sources are those out-edges'
    /// targets, and the node's edges without a twin (see
    /// [`Section::EdgeTwin`]).
    #[inline]
    pub fn in_edges(&self, node: usize) -> InEdges {
        let mut items = InEdgeBuffer::default();
        for out in self.first_out[node]..self.first_out[node + 1] {
            let (target, twin) = self.edges.target_and_twin(out as usize);
            if twin != NO_TWIN {
                items.push((twin, target));
            }
        }
        if self.lone_in_present[node / 64] & (1 << (node % 64)) != 0 {
            for edge in &self.lone_in_edge[self.lone_in_edges(node as u32)] {
                items.push((*edge, self.edge_source(*edge as usize)));
            }
        }
        items.into_sorted()
    }

    /// The rows of `lone_in_edge` whose edges enter `node`.
    #[inline]
    pub fn lone_in_edges(&self, node: u32) -> std::ops::Range<usize> {
        fn run<T>(rows: &[T], node: u32, target: impl Fn(&T) -> u32) -> std::ops::Range<usize> {
            let start = rows.partition_point(|row| target(row) < node);
            let more = rows[start..].iter().take_while(|row| target(row) == node);
            start..start + more.count()
        }
        if self.lone_in_target.is_empty() {
            run(self.lone_in_edge, node, |edge| {
                self.edge_target(*edge as usize)
            })
        } else {
            run(self.lone_in_target, node, |target| *target)
        }
    }

    /// The node `edge` leaves: its twin's target, or for an edge without a
    /// twin the node whose out-edges hold it (a binary search of
    /// `first_out`).
    #[inline]
    pub fn edge_source(&self, edge: usize) -> u32 {
        match self.edge_twin(edge) {
            NO_TWIN => self.lone_edge_source(edge),
            twin => self.edge_target(twin as usize),
        }
    }

    /// The nodes `edge` leaves and enters ([`Self::edge_source`],
    /// [`Self::edge_target`]), for less than one at a time.
    #[inline]
    pub fn edge_ends(&self, edge: usize) -> (u32, u32) {
        let (target, twin) = self.edges.target_and_twin(edge);
        let source = match twin {
            NO_TWIN => self.lone_edge_source(edge),
            twin => self.edge_target(twin as usize),
        };
        (source, target)
    }

    /// Reads the memory `edge`'s fields are in
    /// ([`crate::edges::EdgeFields::touch`]).
    #[inline]
    pub fn touch_edge(&self, edge: usize) -> u32 {
        self.edges.touch(edge)
    }

    /// The heading in which `edge` ends ([`NO_HEADING`] for none): its
    /// twin's start heading reversed ([`reverse_heading`]; the compiler pairs
    /// edges only where that holds), or for an edge without a twin from
    /// `LoneHeadingEnd`.
    #[inline]
    pub fn heading_end(&self, edge: usize) -> u16 {
        match self.edge_twin(edge) {
            NO_TWIN => self.lone_heading_end(edge),
            twin => reverse_heading(self.heading_start[twin as usize]),
        }
    }

    /// `edge`'s row of `LoneHeadingEnd`, found by (target, edge).
    #[cold]
    fn lone_heading_end(&self, edge: usize) -> u16 {
        let rows = self.lone_in_edges(self.edge_target(edge));
        let before =
            self.lone_in_edge[rows.clone()].partition_point(|lone| (*lone as usize) < edge);
        self.lone_heading_end[rows.start + before]
    }

    /// The node whose out-edges hold `edge`: the last with its first
    /// out-edge at or before it.
    #[cold]
    fn lone_edge_source(&self, edge: usize) -> u32 {
        (self
            .first_out
            .partition_point(|first| *first as usize <= edge)
            - 1) as u32
    }

    /// The edge's [`junction`] byte.
    #[inline]
    pub fn junction(&self, edge: usize) -> u8 {
        self.edges.junction(edge)
    }

    /// The [`crate::sar::LegalReason`] of shared info `shared`.
    #[inline]
    pub fn legal_reason(&self, shared: usize) -> crate::sar::LegalReason {
        crate::sar::LegalReason(self.si_legal_reason[shared])
    }

    /// The barrier class of `node`, when it has a barrier that affects
    /// vehicles.
    #[inline]
    pub fn barrier(&self, node: u32) -> Option<crate::sar::SarBarrierClass> {
        let at = self.barrier_node.binary_search(&node).ok()?;
        crate::sar::SarBarrierClass::from_code(self.barrier_class[at])
    }

    /// The SAR class and normal-routing access of `node`, when it is a
    /// barrier node.
    #[inline]
    pub fn barrier_at(
        &self,
        node: u32,
    ) -> Option<(
        Option<crate::sar::SarBarrierClass>,
        crate::barrier::BarrierAccess,
    )> {
        let at = self.barrier_node.binary_search(&node).ok()?;
        Some((
            crate::sar::SarBarrierClass::from_code(self.barrier_class[at]),
            self.barrier_access.get(at),
        ))
    }

    /// The complex-restriction automata of the profile with `profile_bit`,
    /// built on first use.
    #[inline]
    pub fn xyz(&self, node: u32) -> [f64; 3] {
        let at = node as usize * 3;
        let fixed = &self.node_xyz_fixed[at..at + 3];
        xyz_from_fixed([fixed[0], fixed[1], fixed[2]])
    }

    /// How far, in metres of chord, [`Self::xyz`] may lie from the node's
    /// exact unit vector ([`FIXED_XYZ_MARGIN_M`]). A straight-line bound to
    /// an exact point (a snapped location) subtracts it to stay admissible.
    #[inline]
    pub fn xyz_margin_m(&self) -> f64 {
        FIXED_XYZ_MARGIN_M
    }

    /// The id of compact edge `edge`.
    #[inline]
    pub fn edge_id(&self, edge: usize) -> u64 {
        if self.edge_ids_implied {
            return self.edge_id_base + edge as u64;
        }
        self.edge_id_base + u64::from(self.edge_id_delta[edge])
    }

    /// `hint` when it is the compact edge with `edge_id`, else the compact
    /// edge with `edge_id` through the lookup ([`Self::edge_for_id`]). Callers
    /// that carry compact edges pass them as hints and never build the lookup.
    #[inline]
    pub fn edge_for_id_hinted(&self, hint: Option<u32>, edge_id: u64) -> Option<u32> {
        if self.edge_ids_implied {
            return self.edge_for_id(edge_id);
        }
        hint.filter(|edge| {
            self.edge_id_delta
                .get(*edge as usize)
                .is_some_and(|delta| self.edge_id_base + u64::from(*delta) == edge_id)
        })
        .or_else(|| self.edge_for_id(edge_id))
    }

    /// The compact edge with `edge_id`.
    #[inline]
    pub fn edge_for_id(&self, edge_id: u64) -> Option<u32> {
        let slot = edge_id.checked_sub(self.edge_id_base)?;
        if self.edge_ids_implied {
            return u32::try_from(slot)
                .ok()
                .filter(|edge| (*edge as usize) < self.edge_count);
        }
        self.edge_id_lookup()
            .get(usize::try_from(slot).ok()?)
            .copied()
            .filter(|edge| *edge != u32::MAX)
    }

    /// Whether `node` is a stub, owned by a neighbouring region
    /// ([`Section::NodeOwner`]); false in a package that owns every node.
    #[inline]
    pub fn is_stub(&self, node: u32) -> bool {
        self.node_owner
            .get(node as usize / 64)
            .is_some_and(|bits| bits >> (node % 64) & 1 != 0)
    }

    /// The number of stubs: nodes another region owns ([`Self::is_stub`]).
    pub fn stub_count(&self) -> usize {
        self.node_owner
            .iter()
            .map(|bits| bits.count_ones() as usize)
            .sum()
    }

    /// The number of portal edges ([`Section::PortalEdge`]).
    pub fn portal_edge_count(&self) -> usize {
        self.portal_edge.len() / PORTAL_EDGE_BYTES
    }

    /// The indices of the entering portal edges and of the leaving ones, in
    /// [`Section::PortalEdge`] order: the rows and columns of
    /// [`Self::portal_bounds`].
    pub fn portal_sides(&self) -> (Vec<u32>, Vec<u32>) {
        (0..self.portal_edge_count() as u32)
            .partition(|index| self.portal_edge(*index as usize).entering())
    }

    /// Cost column `column`'s portal bounds, entering × leaving row-major
    /// (see [`Section::PortalBound`]); `None` when the package stores none
    /// for the column.
    pub fn portal_bounds(&self, column: usize) -> Option<&'g [f32]> {
        let bit = 1u32.checked_shl(column as u32)?;
        if self.portal_bound_columns & bit == 0 {
            return None;
        }
        let count = self.portal_bound_columns.count_ones() as usize;
        let size = self.portal_bound.len() / count.max(1);
        let index = (self.portal_bound_columns & (bit - 1)).count_ones() as usize;
        self.portal_bound.get(size * index..size * (index + 1))
    }

    /// Portal edge `index` (below [`Self::portal_edge_count`]).
    pub fn portal_edge(&self, index: usize) -> PortalEdge {
        let at = index * PORTAL_EDGE_BYTES;
        PortalEdge::from_bytes(
            self.portal_edge[at..at + PORTAL_EDGE_BYTES]
                .try_into()
                .unwrap(),
        )
    }

    /// The reference of portal edge `index`.
    pub fn portal_ref(&self, index: usize) -> PortalRef {
        let at = index * PORTAL_REF_BYTES;
        PortalRef::from_bytes(
            self.portal_ref[at..at + PORTAL_REF_BYTES]
                .try_into()
                .unwrap(),
        )
    }

    /// How a neighbour names `edge`: its shared info's way and the OSM nodes
    /// of its ends (an end without one by its position,
    /// [`portal_ref_position_node`]).
    pub fn portal_ref_of_edge(&self, edge: usize) -> PortalRef {
        let node = |node: u32| {
            self.osm_node_id(node).unwrap_or_else(|| {
                let (lat, lng) = self.node_e7(node);
                portal_ref_position_node(lat, lng)
            })
        };
        PortalRef {
            way_id: self.si_way.get(self.edge_shared_info[edge] as usize),
            from_node: node(self.edge_source(edge)),
            to_node: node(self.edge_target(edge)),
        }
    }

    /// Whether `node` is the end `name` names in a [`PortalRef`]: its OSM
    /// node, its position for a node without one, any node without one for
    /// [`PORTAL_REF_NO_NODE`].
    fn is_portal_end(&self, node: u32, name: i64) -> bool {
        match (self.osm_node_id(node), name) {
            (Some(osm), name) => osm == name,
            (None, PORTAL_REF_NO_NODE) => true,
            (None, name) => portal_ref_node_position(name) == Some(self.node_e7(node)),
        }
    }

    /// The edges `reference` names: out of the nodes of its from-node, to
    /// the nodes of its to-node, on its way. Usually one; none when the
    /// package doesn't hold the edge. When neither end is an OSM node, every
    /// node is scanned, so this is meant for the few such references.
    pub fn edges_of_portal_ref(&self, reference: PortalRef) -> Vec<u32> {
        let on_way =
            |edge: usize| self.si_way.get(self.edge_shared_info[edge] as usize) == reference.way_id;
        let mut edges = Vec::new();
        if reference.from_node > 0 {
            for source in self.nodes_with_osm_id(reference.from_node) {
                let source = *source as usize;
                for edge in self.first_out[source]..self.first_out[source + 1] {
                    let edge = edge as usize;
                    if self.is_portal_end(self.edge_target(edge), reference.to_node) && on_way(edge)
                    {
                        edges.push(edge as u32);
                    }
                }
            }
        } else if reference.to_node > 0 {
            for target in self.nodes_with_osm_id(reference.to_node) {
                for (edge, source) in self.in_edges(*target as usize) {
                    if self.is_portal_end(source, reference.from_node) && on_way(edge as usize) {
                        edges.push(edge);
                    }
                }
            }
            edges.sort_unstable();
        } else if reference.from_node != PORTAL_REF_NO_NODE
            || reference.to_node != PORTAL_REF_NO_NODE
        {
            for source in 0..self.node_count as u32 {
                if self.osm_node_id(source).is_some()
                    || !self.is_portal_end(source, reference.from_node)
                {
                    continue;
                }
                let source = source as usize;
                for edge in self.first_out[source]..self.first_out[source + 1] {
                    let edge = edge as usize;
                    if self.is_portal_end(self.edge_target(edge), reference.to_node) && on_way(edge)
                    {
                        edges.push(edge as u32);
                    }
                }
            }
        }
        edges
    }

    /// The stored metric of cost column `column`, its up and down weights by
    /// arc of the stored topology; `None` when the package stores none for
    /// the column.
    pub fn stored_cch_metric(&self, column: usize) -> Option<(&'g [f32], &'g [f32])> {
        let bit = 1u32.checked_shl(column as u32)?;
        if self.cch_metric_columns & bit == 0 {
            return None;
        }
        let arcs = self.cch_up_head.len();
        let index = (self.cch_metric_columns & (bit - 1)).count_ones() as usize;
        let weights = self
            .cch_metric
            .get(2 * arcs * index..2 * arcs * (index + 1))?;
        Some(weights.split_at(arcs))
    }

    /// The stored search arcs of cost column `column`; `None` when the
    /// package stores none that weigh the column's own costs.
    pub fn stored_search_arcs(&self, column: usize) -> Option<crate::search_arcs::SearchArcs<'g>> {
        self.search_arcs_of(self.flat_search_columns(), column)
    }

    /// The stored search arcs of the walking profile's column `column` that
    /// weigh its costs with slopes of `revision`
    /// (`wayfarer_costing::slopes`); `None` when the package stores none.
    pub fn stored_slope_arcs(
        &self,
        column: usize,
        revision: u32,
    ) -> Option<crate::search_arcs::SearchArcs<'g>> {
        let sloped = self.cch_search_columns & !self.flat_search_columns();
        (self.cch_search_slopes == revision)
            .then(|| self.search_arcs_of(sloped, column))
            .flatten()
    }

    /// The columns whose stored search arcs weigh the column's own costs:
    /// all, but the walking profiles' where theirs weigh slopes.
    pub fn flat_search_columns(&self) -> u32 {
        if self.cch_search_slopes == 0 {
            return self.cch_search_columns;
        }
        [MobilityProfile::OnFoot, MobilityProfile::Legged]
            .into_iter()
            .filter_map(|profile| self.profiles.column(profile))
            .fold(self.cch_search_columns, |columns, column| {
                columns & !(1 << column)
            })
    }

    /// Column `column`'s search arcs if it is among `columns`.
    fn search_arcs_of(
        &self,
        columns: u32,
        column: usize,
    ) -> Option<crate::search_arcs::SearchArcs<'g>> {
        (columns >> column & 1 != 0)
            .then(|| {
                crate::search_arcs::SearchArcs::of_column(
                    self.cch_search_arcs,
                    self.cch_search_columns,
                    self.node_count,
                    column,
                )
            })
            .flatten()
    }

    /// Every node's CCH rank: the stored ranks, the node ids when nodes are
    /// numbered by rank, `None` for a package without an order.
    pub fn cch_ranks(&self) -> Option<std::borrow::Cow<'g, [u32]>> {
        if self.nodes_by_rank {
            Some(std::borrow::Cow::Owned(
                (0..self.node_count as u32).collect(),
            ))
        } else if self.cch_rank.len() == self.node_count && self.node_count > 0 {
            Some(std::borrow::Cow::Borrowed(self.cch_rank))
        } else {
            None
        }
    }

    /// The OSM node id of compact node `node`: `None` for a node with no OSM
    /// node, or in a format-2 package, which doesn't store them.
    #[inline]
    pub fn osm_node_id(&self, node: u32) -> Option<i64> {
        let at = node as usize;
        join_source_node_id(
            *self.node_source_low.get(at)?,
            *self.node_source_high.get(at)?,
        )
    }

    /// The compact nodes of OSM node `osm_id`, in node order: usually one,
    /// none in a format-2 package. The lookup is built on first use (one
    /// sort of the nodes, under a lock that other threads wait on).
    pub fn nodes_with_osm_id(&self, osm_id: i64) -> &'g [u32] {
        if self.node_source_low.is_empty() {
            return &[];
        }
        let low = self.node_source_low;
        let high = self.node_source_high;
        let key =
            |node: u32| (u64::from(high[node as usize]) << 32) | u64::from(low[node as usize]);
        let sorted = self.built_osm_node_lookup.get_or_init(|| {
            let mut nodes = (0..low.len() as u32)
                .filter(|node| high[*node as usize] != NO_SOURCE_NODE_HIGH)
                .collect::<Vec<_>>();
            nodes.sort_unstable_by_key(|node| (key(*node), *node));
            nodes
        });
        let Ok((wanted_low, wanted_high)) = split_source_node_id(Some(osm_id)) else {
            return &[];
        };
        let wanted = (u64::from(wanted_high) << 32) | u64::from(wanted_low);
        let start = sorted.partition_point(|node| key(*node) < wanted);
        let end = start + sorted[start..].partition_point(|node| key(*node) == wanted);
        &sorted[start..end]
    }

    /// The compact edge per (edge id - base), `u32::MAX` for none: built
    /// from the edge ids on first use (one pass over them, under a lock that
    /// other threads wait on). Empty when the ids are implied (and so is the
    /// lookup).
    pub fn edge_id_lookup(&self) -> &'g [u32] {
        if self.edge_id_delta.is_empty() {
            return &[];
        }
        self.built_edge_id_lookup.get_or_init(|| {
            // Open checked that the ids are distinct and their span bounded.
            let span = self
                .edge_id_delta
                .iter()
                .max()
                .map_or(0, |max| *max as usize + 1);
            let mut lookup = vec![u32::MAX; span];
            for (edge, slot) in self.edge_id_delta.iter().enumerate() {
                lookup[*slot as usize] = edge as u32;
            }
            lookup
        })
    }

    /// Shared info `shared`'s elevation along its shape, `None` when the
    /// package stores no elevation. A shared info outside the terrain reads
    /// as [`crate::elevation::SegmentElevation::UNKNOWN`].
    #[inline]
    pub fn segment_elevation(&self, shared: usize) -> Option<crate::elevation::SegmentElevation> {
        let words = self.si_elevation.get(shared * 3..shared * 3 + 3)?;
        Some(crate::elevation::SegmentElevation::from_words([
            words[0], words[1], words[2],
        ]))
    }

    /// Edge `edge`'s elevation in its travel direction (the shared info's,
    /// reversed for an edge that runs against the shape).
    #[inline]
    pub fn edge_elevation(&self, edge: usize) -> Option<crate::elevation::SegmentElevation> {
        let record = self.segment_elevation(*self.edge_shared_info.get(edge)? as usize)?;
        Some(if self.edge_flags(edge) & EDGE_FLAG_SHAPE_REVERSED != 0 {
            record.reversed()
        } else {
            record
        })
    }

    /// Shared info `shared`'s row of the costing inputs (`si_cost_flags`,
    /// `si_cost_classes`, `si_speeds`).
    #[inline]
    pub fn cost_tuple(&self, shared: usize) -> usize {
        self.si_cost_tuple.get(shared)
    }

    /// The node's position in E7 (rounded when it is not an exact E7 value;
    /// see [`Self::node_lat_lng`]).
    #[inline]
    pub fn node_e7(&self, node: u32) -> (i32, i32) {
        match (
            self.node_lat_e7.get(node as usize),
            self.node_lng_e7.get(node as usize),
        ) {
            (Some(lat), Some(lng)) => (*lat, *lng),
            _ => {
                // A node whose exact position is not an E7 value rounds it;
                // the others round-trip through the fixed-point vector.
                if let Ok(at) = self.node_lat_lng_nodes.binary_search(&node)
                    && let Some(pair) = self.node_lat_lng.get(at * 2..at * 2 + 2)
                {
                    return (to_e7(pair[0]), to_e7(pair[1]));
                }
                let at = node as usize * 3;
                let fixed = &self.node_xyz_fixed[at..at + 3];
                e7_from_fixed_xyz([fixed[0], fixed[1], fixed[2]])
            }
        }
    }

    /// The node's exact position in degrees.
    #[inline]
    pub fn node_lat_lng(&self, node: u32) -> (f64, f64) {
        let at = if self.node_lat_lng_nodes.is_empty() {
            None
        } else {
            self.node_lat_lng_nodes.binary_search(&node).ok()
        };
        match at.and_then(|at| self.node_lat_lng.get(at * 2..at * 2 + 2)) {
            Some(pair) => (pair[0], pair[1]),
            None => {
                let (lat, lng) = self.node_e7(node);
                (from_e7(lat), from_e7(lng))
            }
        }
    }

    /// String `id` of the package's string table.
    pub fn string(&self, id: u32) -> Option<&'g str> {
        std::str::from_utf8(
            self.string_bytes
                .get(self.string_start.range(id as usize)?)?,
        )
        .ok()
    }

    /// The `*:conditional` tags of shared info `shared` (empty for most).
    pub fn conditional_restrictions(&self, shared: u32) -> Vec<String> {
        let Ok(at) = self.conditional_shared.binary_search(&shared) else {
            return Vec::new();
        };
        let (start, end) = (
            self.conditional_start[at] as usize,
            self.conditional_start[at + 1] as usize,
        );
        self.conditional_pool[start..end]
            .iter()
            .filter_map(|id| self.string(*id).map(str::to_string))
            .collect()
    }

    /// The exact points of shared info `shared`'s shape when it is not an
    /// exact E7 polyline (stored apart from `ShapeBytes`).
    fn exact_shape(&self, shared: u32) -> Option<&'g [f64]> {
        if self.exact_shape_shared.is_empty() {
            return None;
        }
        let at = self.exact_shape_shared.binary_search(&shared).ok()?;
        let (start, end) = (
            self.exact_shape_start[at] as usize,
            self.exact_shape_start[at + 1] as usize,
        );
        self.exact_shape_points.get(start * 2..end * 2)
    }

    /// Shared info `shared`'s shape in its stored direction, its first point
    /// at node `from` and its last at `to` (the edge's nodes, in shape order).
    pub fn shared_shape(&self, shared: u32, from: u32, to: u32, out: &mut Vec<GeoPoint>) {
        self.shape_from(
            shared,
            &mut (0, 0),
            || (self.node_e7(from), self.node_e7(to)),
            out,
        );
    }

    /// [`Self::shared_shape`] with the ends' positions given, which only a
    /// polyline in `ShapeBytes` reads. `next` is a shape and where it starts
    /// in its block's bytes, such as the one after the shape last read: a
    /// later shape of the block is looked for from there.
    fn shape_from(
        &self,
        shared: u32,
        next: &mut (usize, usize),
        ends: impl FnOnce() -> ((i32, i32), (i32, i32)),
        out: &mut Vec<GeoPoint>,
    ) {
        out.clear();
        if let Some(points) = self.exact_shape(shared) {
            out.extend(
                points
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|pair| GeoPoint::new(pair[0], pair[1])),
            );
            return;
        }
        let shared = shared as usize;
        let block = shared / SHAPE_START_STRIDE;
        let Some(bytes) = self
            .shape_start
            .range(block)
            .and_then(|range| self.shape_bytes.get(range))
        else {
            return;
        };
        // The shapes before it in its block.
        let first = block * SHAPE_START_STRIDE;
        let (shape, mut at) = match *next {
            // The first shape of a block starts it, wherever the shape
            // before it ended in its own block.
            (shape, at) if first < shape && shape <= shared => (shape, at),
            _ => (first, 0),
        };
        for _ in shape..shared {
            match skip_shape(bytes, at) {
                Some(next) => at = next,
                None => return,
            }
        }
        let decoded = skip_shape(bytes, at).and_then(|end| {
            *next = (shared + 1, end);
            let (from, to) = ends();
            decode_shape(&bytes[at..end], from, to, out)
        });
        if decoded.is_none() {
            out.clear();
        }
    }

    /// The edge's polyline in travel direction: the road graph geometry of
    /// its shared info (reversed for edges that run against it), as
    /// `directed_geometry` returns it. Clears `out` and leaves it empty when
    /// the stored shape is malformed.
    pub fn edge_shape(&self, edge: u32, out: &mut Vec<GeoPoint>) {
        let index = edge as usize;
        let shared = self.edge_shared_info[index];
        let reversed = self.edge_flags(index) & EDGE_FLAG_SHAPE_REVERSED != 0;
        let (source, target) = self.edge_ends(index);
        let (from, to) = if reversed {
            (target, source)
        } else {
            (source, target)
        };
        self.shared_shape(shared, from, to, out);
        if reversed {
            out.reverse();
        }
    }
}

/// Reads the shapes of many roads, as [`Sections::shared_shape`] reads one.
///
/// Roads near each other in shared info order share nodes and blocks of
/// shapes: the reader keeps the positions of recent nodes (two arctangents
/// each in a package that stores unit vectors only) and where the last shape
/// ended, so reading in that order looks for each shape from the one before.
pub struct ShapeReader<'v, 'g> {
    sections: &'v Sections<'g>,
    /// Recent nodes and their positions, each at its index modulo the
    /// length; `u32::MAX` is no node.
    nodes: Vec<(u32, (i32, i32))>,
    next: (usize, usize),
}

impl<'v, 'g> ShapeReader<'v, 'g> {
    const NODES: usize = 1_024;

    pub fn new(sections: &'v Sections<'g>) -> Self {
        Self {
            sections,
            nodes: vec![(u32::MAX, (0, 0)); Self::NODES],
            next: (0, 0),
        }
    }

    /// [`Sections::shared_shape`].
    pub fn shared_shape(&mut self, shared: u32, from: u32, to: u32, out: &mut Vec<GeoPoint>) {
        let Self {
            sections,
            nodes,
            next,
        } = self;
        let mut position = |node: u32| {
            let kept = &mut nodes[node as usize % Self::NODES];
            if kept.0 != node {
                *kept = (node, sections.node_e7(node));
            }
            kept.1
        };
        sections.shape_from(shared, next, || (position(from), position(to)), out);
    }
}

/// Scale of [`fixed_xyz`]: a unit vector component `v` is stored as
/// `round(v * 2^31)`, clamped to `i32`.
pub const FIXED_XYZ_SCALE: f64 = 2_147_483_648.0;

/// A bound, in metres of chord, on the distance between a unit vector and
/// its fixed-point value decoded ([`xyz_from_fixed`]): each component is off
/// by at most 2^-32 (2^-31 where 1.0 is clamped), so the vector by at most
/// `sqrt(3) * 2^-31 * EARTH_RADIUS_M` = 5.2 mm. Rounded up.
pub const FIXED_XYZ_MARGIN_M: f64 = 0.01;

/// A unit vector in fixed point, as `NodeXyzFixed` stores it. Exact IEEE
/// operations only (a power-of-two scale, `round`), so every platform gives
/// the same values.
pub fn fixed_xyz(xyz: [f64; 3]) -> [i32; 3] {
    xyz.map(|v| {
        (v * FIXED_XYZ_SCALE)
            .round()
            .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
    })
}

/// The unit vector a [`fixed_xyz`] value stands for (exact: a power-of-two
/// scale).
#[inline]
pub fn xyz_from_fixed(fixed: [i32; 3]) -> [f64; 3] {
    fixed.map(|v| f64::from(v) / FIXED_XYZ_SCALE)
}

/// E7 position of a [`fixed_xyz`] vector. The latitude comes from
/// `atan2(z, |(x, y)|)`, well conditioned at every latitude; the longitude
/// loses precision towards the poles, which the builder detects by
/// round-tripping every node whose position is an E7 value (others store
/// their exact position). Deterministic (see [`crate::math`]).
pub fn e7_from_fixed_xyz(fixed: [i32; 3]) -> (i32, i32) {
    let [x, y, z] = xyz_from_fixed(fixed);
    let lat = math::atan2(z, (x * x + y * y).sqrt()).to_degrees();
    let lng = math::atan2(y, x).to_degrees();
    (to_e7(lat), to_e7(lng))
}

/// E7 fixed point to degrees. Division (not `* 1e-7`) reproduces OSM
/// coordinates bit for bit.
#[inline]
pub fn from_e7(value: i32) -> f64 {
    f64::from(value) / 1e7
}

/// Degrees to E7 fixed point.
#[inline]
pub fn to_e7(value: f64) -> i32 {
    (value * 1e7).round() as i32
}

/// Whether `value` degrees round-trip exactly through E7.
#[inline]
pub fn is_exact_e7(value: f64) -> bool {
    let e7 = (value * 1e7).round();
    (-2e9..=2e9).contains(&e7) && (e7 / 1e7).to_bits() == value.to_bits()
}

pub fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

#[inline]
pub fn get_varint(bytes: &[u8], at: &mut usize) -> Option<u64> {
    let mut value = 0u64;
    for shift in (0..64).step_by(7) {
        let byte = *bytes.get(*at)?;
        *at += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}

#[inline]
pub fn zigzag(value: i64) -> u64 {
    ((value << 1) ^ (value >> 63)) as u64
}

#[inline]
pub fn unzigzag(value: u64) -> i64 {
    ((value >> 1) as i64) ^ -((value & 1) as i64)
}

/// Appends one shape: a header varint `(coded_points << 1) | explicit`, then
/// zigzag lat/lng deltas. With `endpoints` (the E7 positions of the shape's
/// start and end nodes, which then equal its first and last points) only
/// the interior points are coded, as deltas from the start node; otherwise
/// every point is coded, starting from (0, 0).
pub fn encode_shape(
    out: &mut Vec<u8>,
    points: &[(i32, i32)],
    endpoints: Option<((i32, i32), (i32, i32))>,
) {
    let implicit = endpoints.filter(|(start, end)| {
        points.len() >= 2 && points[0] == *start && points[points.len() - 1] == *end
    });
    let (coded, mut previous) = match implicit {
        Some((start, _)) => (&points[1..points.len() - 1], start),
        None => (points, (0, 0)),
    };
    put_varint(
        out,
        ((coded.len() as u64) << 1) | u64::from(implicit.is_none()),
    );
    for point in coded {
        put_varint(out, zigzag(i64::from(point.0) - i64::from(previous.0)));
        put_varint(out, zigzag(i64::from(point.1) - i64::from(previous.1)));
        previous = *point;
    }
}

/// The end of the shape [`encode_shape`] wrote at `at` in `bytes`, without
/// decoding its points: its header, then two varints per coded point (a
/// varint ends at a byte below 0x80). `None` when `bytes` ends first.
#[inline]
pub fn skip_shape(bytes: &[u8], at: usize) -> Option<usize> {
    let mut at = at;
    let header = get_varint(bytes, &mut at)?;
    let mut varints = usize::try_from(header >> 1).ok()?.checked_mul(2)?;
    while varints > 0 {
        let byte = *bytes.get(at)?;
        at += 1;
        if byte < 0x80 {
            varints -= 1;
        }
    }
    Some(at)
}

pub fn decode_shape(
    bytes: &[u8],
    start: (i32, i32),
    end: (i32, i32),
    out: &mut Vec<GeoPoint>,
) -> Option<()> {
    let mut at = 0;
    let header = get_varint(bytes, &mut at)?;
    let explicit = header & 1 != 0;
    let count = usize::try_from(header >> 1).ok()?;
    // Every coded point takes at least two bytes.
    if count > bytes.len() / 2 {
        return None;
    }
    let point = |(lat, lng): (i32, i32)| GeoPoint::new(from_e7(lat), from_e7(lng));
    out.reserve(count + 2);
    let mut previous = if explicit { (0, 0) } else { start };
    if !explicit {
        out.push(point(start));
    }
    for _ in 0..count {
        let lat = i64::from(previous.0) + unzigzag(get_varint(bytes, &mut at)?);
        let lng = i64::from(previous.1) + unzigzag(get_varint(bytes, &mut at)?);
        previous = (i32::try_from(lat).ok()?, i32::try_from(lng).ok()?);
        out.push(point(previous));
    }
    if !explicit {
        out.push(point(end));
    }
    (at == bytes.len()).then_some(())
}

/// A polyline with its haversine segment lengths, for interpolating several
/// points along it. Interpolation matches the record geometry the reference
/// oracle (`crate::reference`) interpolates:
/// the same segment lengths summed in the same order, then linear
/// interpolation in degrees within the segment.
#[derive(Default)]
pub struct MeasuredPolyline {
    pub points: Vec<GeoPoint>,
    segments_m: Vec<f64>,
    total_m: f64,
}

impl MeasuredPolyline {
    /// Loads `edge`'s directed shape and measures it.
    pub fn load_edge(&mut self, view: &Sections<'_>, edge: u32) {
        view.edge_shape(edge, &mut self.points);
        self.segments_m.clear();
        self.segments_m.extend(
            self.points
                .windows(2)
                .map(|window| window[0].distance_to(window[1])),
        );
        self.total_m = self.segments_m.iter().sum::<f64>();
    }

    pub fn point_at_fraction(&self, fraction: f64) -> Option<GeoPoint> {
        let geometry = &self.points;
        if geometry.len() < 2 {
            return None;
        }
        let fraction = fraction.clamp(0.0, 1.0);
        if self.total_m <= f64::EPSILON {
            return geometry.first().copied();
        }
        let target_distance_m = self.total_m * fraction;
        let mut distance_before_m = 0.0;
        for (window, segment_distance_m) in geometry.windows(2).zip(&self.segments_m) {
            let segment_distance_m = *segment_distance_m;
            if segment_distance_m <= f64::EPSILON {
                continue;
            }
            if distance_before_m + segment_distance_m >= target_distance_m {
                let segment_fraction =
                    ((target_distance_m - distance_before_m) / segment_distance_m).clamp(0.0, 1.0);
                return Some(GeoPoint::new(
                    window[0].lat + (window[1].lat - window[0].lat) * segment_fraction,
                    window[0].lng + (window[1].lng - window[0].lng) * segment_fraction,
                ));
            }
            distance_before_m += segment_distance_m;
        }
        geometry.last().copied()
    }
}

/// A section's typed storage, viewable as little-endian bytes.
pub trait SectionBytes {
    fn bytes(&self) -> &[u8];
}

/// The bytes of `values`.
fn pod_bytes<T: Pod>(values: &[T]) -> &[u8] {
    // SAFETY: `Pod` types have no padding and any value is a valid byte
    // sequence on the (little-endian) target.
    unsafe {
        std::slice::from_raw_parts(values.as_ptr().cast::<u8>(), std::mem::size_of_val(values))
    }
}

impl<T: Pod> SectionBytes for Vec<T> {
    fn bytes(&self) -> &[u8] {
        pod_bytes(self)
    }
}

/// Where a section's bytes are until the package is written.
enum SectionData {
    /// The typed vector, moved in.
    Memory(Box<dyn SectionBytes + Send + Sync>),
    /// Written to the writer's spill file at `offset` (aligned as in a
    /// package, so that it can be read in place) when it was put, and hashed
    /// then.
    Spilled {
        offset: u64,
        len: usize,
        hash: [u8; 32],
    },
}

/// Lays sections out at aligned offsets. Sections keep their typed vectors
/// (moved in, not copied) until they are hashed and streamed to the
/// destination, or, for a writer made with [`PackageWriter::spilling`], go
/// to a spill file as they are put, so a build holds only the sections it
/// still reads.
///
/// A writer writes format 2 unless [`Self::with_format`] says otherwise.
/// Format 2 puts the table after the header and the sections in slot order;
/// format 3 puts the sections in id order after the header and the table
/// after them. A section the format doesn't hold is dropped when it is put.
pub struct PackageWriter {
    format: PackageFormat,
    header: Vec<u8>,
    /// Whether node E7 positions are derived (from the header's layout):
    /// format 3 then leaves `NodeLatE7` and `NodeLngE7` out.
    node_e7_derived: bool,
    /// Whether nodes are numbered by rank (format 3 then holds
    /// `CchCellTree`).
    nodes_by_rank: bool,
    /// Whether [`Self::pack_edges`] packed the edge fields.
    packed_edges: bool,
    sections: Vec<Option<SectionData>>,
    /// [`Section::CchMetric`]'s columns (its `param`), set by
    /// [`Self::put_cch_metric`].
    cch_metric_columns: u32,
    /// [`Section::PortalBound`]'s columns (its `param`), set by
    /// [`Self::put_portal_bounds`].
    portal_bound_columns: u32,
    /// [`Section::CchSearchArcs`]'s columns (its `param`), set by
    /// [`Self::put_cch_search_arcs`].
    cch_search_columns: u32,
    cch_search_slopes: u32,
    /// The header's counts, set by [`Self::set_header`].
    counts: Option<PackageCounts>,
    /// The attribute-class record revision the request sections were
    /// encoded at ([`Self::set_leg_attrs_revision`]).
    leg_attrs_revision: u32,
    /// Format 3's profile slots, in slot order
    /// ([`Self::set_slot_profiles`]).
    slot_profiles: Vec<MobilityProfile>,
    /// The spill file and its length so far.
    spill: Option<(File, u64)>,
    /// The first failed spill write, reported by [`Self::write_to`].
    spill_error: Option<std::io::Error>,
    /// Section hashes and the final header, computed once by `seal`.
    sealed: OnceLock<Sealed>,
}

/// A writer's final header, table and layout.
struct Sealed {
    header: Vec<u8>,
    table: Vec<u8>,
    /// The sections the file holds, in file order, with their offsets.
    order: Vec<(Section, usize)>,
    table_offset: usize,
    byte_len: usize,
}

impl PackageWriter {
    pub fn new(
        counts: PackageCounts,
        layout: PackageLayout,
        profile_columns: [u8; PROFILE_SLOTS],
        heuristic_cost_per_m: [f64; PROFILE_SLOTS],
    ) -> Self {
        let mut writer = Self::with_spill(None);
        writer.set_header(counts, layout, profile_columns, heuristic_cost_per_m);
        writer
    }

    /// A writer that writes each section to `spill` (an empty file, readable
    /// and writable) as it is put, and copies them from there in file order
    /// when the package is written. Call [`Self::set_header`] before
    /// sealing or writing it.
    pub fn spilling(spill: File) -> Self {
        Self::with_spill(Some(spill))
    }

    /// A writer that keeps its sections in memory, before its header is
    /// known: call [`Self::set_header`] before sealing or writing it.
    pub fn in_memory() -> Self {
        Self::with_spill(None)
    }

    /// The writer, writing `format`. Call it before putting any section.
    pub fn with_format(mut self, format: PackageFormat) -> Self {
        assert!(
            self.header.is_empty() && self.sections.iter().all(Option::is_none),
            "the package format is set before the header and the sections"
        );
        self.format = format;
        self
    }

    pub fn format(&self) -> PackageFormat {
        self.format
    }

    /// The profiles format 3 gives a slot, in slot order (by default
    /// [`FORMAT_3_SLOT_PROFILES`]; see [`format_3_slot_profiles`]). Every
    /// mask put after it maps its build bits to these slots. Call it
    /// before the header and the masks.
    pub fn set_slot_profiles(&mut self, profiles: Vec<MobilityProfile>) {
        assert!(
            self.header.is_empty(),
            "the profile slots are set before the header"
        );
        assert!(profiles.len() <= MAX_PROFILE_SLOTS);
        self.slot_profiles = profiles;
    }

    /// The profiles format 3 gives a slot, in slot order.
    pub fn slot_profiles(&self) -> &[MobilityProfile] {
        &self.slot_profiles
    }

    /// The package's bits of build bits: format 2's own bits, or format 3's
    /// slot bits.
    fn package_bits(&self, build_bits: u8) -> u16 {
        match self.format {
            PackageFormat::V2 => u16::from(build_bits & FORMAT_2_PROFILE_BITS),
            PackageFormat::V3 => slot_bits_of(build_bits, &self.slot_profiles),
        }
    }

    fn with_spill(spill: Option<File>) -> Self {
        Self {
            format: PackageFormat::V2,
            header: Vec::new(),
            node_e7_derived: false,
            nodes_by_rank: false,
            packed_edges: false,
            sections: (0..SECTION_COUNT).map(|_| None).collect(),
            cch_metric_columns: 0,
            portal_bound_columns: 0,
            cch_search_columns: 0,
            cch_search_slopes: 0,
            counts: None,
            leg_attrs_revision: LEG_ATTRS_REVISION,
            slot_profiles: FORMAT_3_SLOT_PROFILES.to_vec(),
            spill: spill.map(|file| (file, 0)),
            spill_error: None,
            sealed: OnceLock::new(),
        }
    }

    /// Sets the header, and in format 2 puts the [`RESERVED_ZERO_SECTIONS`]
    /// its counts size. [`Self::new`] does this. The profile columns and
    /// heuristic costs are format 2's, by [`profile_slot`]: format 3 puts
    /// them in [`Section::ProfileSlots`] ([`format_3_slots`]).
    pub fn set_header(
        &mut self,
        counts: PackageCounts,
        layout: PackageLayout,
        profile_columns: [u8; PROFILE_SLOTS],
        heuristic_cost_per_m: [f64; PROFILE_SLOTS],
    ) {
        let (counts_at, flags_at, base_at) = match self.format {
            PackageFormat::V2 => (HEADER_COUNTS, HEADER_LAYOUT_FLAGS, HEADER_EDGE_ID_BASE),
            PackageFormat::V3 => (
                HEADER_V3_COUNTS,
                HEADER_V3_LAYOUT_FLAGS,
                HEADER_V3_EDGE_ID_BASE,
            ),
        };
        let mut header = vec![0u8; HEADER_FIXED_BYTES];
        header[0..8].copy_from_slice(MAGIC);
        header[HEADER_VERSION..HEADER_VERSION + 4]
            .copy_from_slice(&self.format.version().to_le_bytes());
        // Format 3's entry count and table offset are set when sealing.
        if self.format == PackageFormat::V2 {
            header[HEADER_SECTION_COUNT..HEADER_SECTION_COUNT + 4]
                .copy_from_slice(&(FORMAT2_SECTION_COUNT as u32).to_le_bytes());
        }
        // Format 2 has a seventh, reserved count (format 1's landmark
        // count), zero.
        let values = [
            counts.node_count,
            counts.edge_count,
            counts.shared_info_count,
            counts.simple_restriction_count,
            counts.complex_restriction_count,
            counts.column_count,
        ];
        for (index, value) in values.iter().enumerate() {
            let at = counts_at + index * 8;
            header[at..at + 8].copy_from_slice(&(*value as u64).to_le_bytes());
        }
        let mut flags = if layout.node_e7_derived {
            LAYOUT_NODE_E7_DERIVED
        } else {
            0
        };
        // Format 2 has no rank numbering.
        if layout.nodes_by_rank {
            assert_eq!(
                self.format,
                PackageFormat::V3,
                "only format 3 numbers nodes by rank"
            );
            flags |= LAYOUT_NODES_BY_RANK;
        }
        header[flags_at..flags_at + 4].copy_from_slice(&flags.to_le_bytes());
        header[base_at..base_at + 8].copy_from_slice(&layout.edge_id_base.to_le_bytes());
        if self.format == PackageFormat::V2 {
            header[HEADER_PROFILE_COLUMNS..HEADER_PROFILE_COLUMNS + FORMAT_2_PROFILE_SLOTS]
                .copy_from_slice(&profile_columns[..FORMAT_2_PROFILE_SLOTS]);
            for (slot, value) in heuristic_cost_per_m[..FORMAT_2_PROFILE_SLOTS]
                .iter()
                .enumerate()
            {
                let at = HEADER_HEURISTIC + slot * 8;
                header[at..at + 8].copy_from_slice(&value.to_le_bytes());
            }
        }
        self.header = header;
        if self.format == PackageFormat::V3 {
            let slots = format_3_slots(&self.slot_profiles, profile_columns, heuristic_cost_per_m)
                .into_iter()
                .flat_map(ProfileSlot::to_bytes)
                .collect::<Vec<u8>>();
            self.put(Section::ProfileSlots, slots);
        }
        self.node_e7_derived = layout.node_e7_derived;
        self.nodes_by_rank = layout.nodes_by_rank;
        debug_assert!(!layout.packed_edges, "`pack_edges` packs them");
        self.counts = Some(counts);
        if self.format == PackageFormat::V2 {
            let words = counts.column_count * counts.node_count.div_ceil(64);
            for section in RESERVED_ZERO_SECTIONS {
                match SECTION_ELEMENT_BYTES[section as usize] {
                    8 => self.put(section, vec![0u64; words]),
                    _ => self.put(section, vec![0u32; words]),
                }
            }
        }
    }

    /// Whether the package holds `section`: in the writer's format, and,
    /// for `NodeLatE7` and `NodeLngE7` in format 3, not derived.
    fn writes(&self, section: Section) -> bool {
        if self.format == PackageFormat::V3 && section.format_3_presence() == Presence::Optional {
            let put = self.sections[section as usize].is_some();
            // The stored CCH sections, by rank.
            return match section {
                Section::SegmentElevation
                | Section::RegionNeighbours
                | Section::NodeOwner
                | Section::PortalEdge
                | Section::PortalRef
                | Section::PortalBound => put,
                _ => self.nodes_by_rank && put,
            };
        }
        section.is_written(
            self.format,
            PackageLayout {
                node_e7_derived: self.node_e7_derived,
                edge_id_base: 0,
                nodes_by_rank: self.nodes_by_rank,
                packed_edges: self.packed_edges,
            },
        )
    }

    /// Puts a section. One the writer's format doesn't hold is dropped.
    pub fn put<T: Pod + Send + Sync>(&mut self, section: Section, data: Vec<T>) {
        debug_assert!(
            SECTION_ELEMENT_BYTES[section as usize].is_multiple_of(std::mem::size_of::<T>())
        );
        let held = match self.format {
            PackageFormat::V2 => section.in_format_2(),
            PackageFormat::V3 => section.format_3_presence() != Presence::Retired,
        };
        if !held {
            return;
        }
        self.sealed.take();
        let Some((file, end)) = &mut self.spill else {
            self.sections[section as usize] = Some(SectionData::Memory(Box::new(data)));
            return;
        };
        let bytes = data.bytes();
        let offset = end.next_multiple_of(SECTION_ALIGN as u64);
        if self.spill_error.is_none() {
            use std::io::{Seek, SeekFrom};
            let written = file
                .seek(SeekFrom::Start(offset))
                .and_then(|_| file.write_all(bytes));
            if let Err(error) = written {
                self.spill_error = Some(error);
            }
        }
        *end = offset + bytes.len() as u64;
        let hash = *hash_section(bytes).as_bytes();
        self.sections[section as usize] = Some(SectionData::Spilled {
            offset,
            len: bytes.len(),
            hash,
        });
    }

    /// Puts a section of profile masks in build bits
    /// ([`format_2_profile_bit`]): format 2's (`narrow`) bits, or as `wide`
    /// with the slot bits of [`Self::set_slot_profiles`] in format 3.
    pub fn put_profile_masks(&mut self, narrow: Section, wide: Section, masks: Vec<u8>) {
        match self.format {
            PackageFormat::V2 => self.put(
                narrow,
                masks
                    .into_iter()
                    .map(|mask| mask & FORMAT_2_PROFILE_BITS)
                    .collect::<Vec<u8>>(),
            ),
            PackageFormat::V3 => {
                let wide_masks = masks
                    .into_iter()
                    .map(|mask| self.package_bits(mask))
                    .collect::<Vec<u16>>();
                self.put(wide, wide_masks);
            }
        }
    }

    /// Puts byte offsets: format 2's u32 `narrow` section (refusing offsets
    /// past 4 GiB) or format 3's u64 `wide` one.
    pub fn put_byte_offsets(
        &mut self,
        narrow: Section,
        wide: Section,
        offsets: Vec<u64>,
    ) -> Result<(), RoutingPackageError> {
        match self.format {
            PackageFormat::V2 => {
                let narrow_offsets = offsets
                    .into_iter()
                    .map(u32::try_from)
                    .collect::<Result<Vec<u32>, _>>()
                    .map_err(|_| {
                        RoutingPackageError::Unsupported(format!(
                            "{} exceeds 4 GiB, which format 2 can't address",
                            narrow.name()
                        ))
                    })?;
                self.put(narrow, narrow_offsets);
            }
            PackageFormat::V3 => self.put(wide, offsets),
        }
        Ok(())
    }

    /// Puts each shared info's costing tuple row: format 2's u16
    /// [`Section::SharedInfoCostTuple`] (refusing rows past
    /// [`MAX_COST_TUPLES`]) or format 3's u32
    /// [`Section::SharedInfoCostTuple32`].
    pub fn put_cost_tuples(&mut self, rows: Vec<u32>) -> Result<(), RoutingPackageError> {
        match self.format {
            PackageFormat::V2 => {
                let narrow = rows
                    .into_iter()
                    .map(u16::try_from)
                    .collect::<Result<Vec<u16>, _>>()
                    .map_err(|_| {
                        RoutingPackageError::Unsupported(format!(
                            "more than {MAX_COST_TUPLES} distinct costing tuples, which format 2 can't index"
                        ))
                    })?;
                self.put(Section::SharedInfoCostTuple, narrow);
            }
            PackageFormat::V3 => self.put(Section::SharedInfoCostTuple32, rows),
        }
        Ok(())
    }

    /// Puts edge access words ([`edge_access_word`]): format 2's
    /// [`Section::EdgeProfileAccess`] bytes ([`format_2_edge_access`]), or
    /// format 3's [`Section::EdgeAccess`] (the slot bits of
    /// [`Self::set_slot_profiles`] and the SAR bits).
    pub fn put_edge_access(&mut self, access: Vec<u16>) {
        match self.format {
            PackageFormat::V2 => {
                let narrow = access
                    .into_iter()
                    .map(format_2_edge_access)
                    .collect::<Vec<u8>>();
                self.put(Section::EdgeProfileAccess, narrow);
            }
            PackageFormat::V3 => {
                let wide = access
                    .into_iter()
                    .map(|word| self.package_bits(word as u8) | (word & EDGE_ACCESS_SAR_BITS))
                    .collect::<Vec<u16>>();
                self.put(Section::EdgeAccess, wide);
            }
        }
    }

    /// Puts barrier access values in build bits (a road graph's u16,
    /// [`crate::barrier::BarrierAccess::from_format_2`]): format 2's
    /// [`Section::BarrierAccess`], or format 3's
    /// [`Section::BarrierAccess32`] (both sets of bits as slot bits).
    pub fn put_barrier_access(&mut self, access: Vec<u16>) {
        let wide = access
            .into_iter()
            .map(|access| {
                let access = crate::barrier::BarrierAccess::from_format_2(access);
                crate::barrier::BarrierAccess::new(
                    self.package_bits(access.closed() as u8),
                    self.package_bits(access.gate() as u8),
                )
            })
            .collect::<Vec<_>>();
        match self.format {
            PackageFormat::V2 => self.put(
                Section::BarrierAccess,
                wide.into_iter()
                    .map(crate::barrier::BarrierAccess::to_format_2)
                    .collect::<Vec<u16>>(),
            ),
            PackageFormat::V3 => self.put(
                Section::BarrierAccess32,
                wide.into_iter()
                    .map(|access| access.0)
                    .collect::<Vec<u32>>(),
            ),
        }
    }

    /// Puts the stored CCH topology: [`Section::CchFirstUp`] and
    /// [`Section::CchUpHead`]. Only a format-3 package with nodes numbered
    /// by rank (its header's layout) holds them.
    pub fn put_cch_topology(&mut self, first_up: Vec<u64>, up_head: Vec<u32>) {
        self.put(Section::CchFirstUp, first_up);
        self.put(Section::CchUpHead, up_head);
    }

    /// Puts the stored metrics of the cost columns in `columns` (a bitmask,
    /// its [`Section::CchMetric`] `param`): per column in column order, the
    /// up weights of every arc of the stored topology, then the down
    /// weights. Dropped without a stored topology, or for no column.
    pub fn put_cch_metric(&mut self, columns: u32, weights: Vec<f32>) {
        if columns == 0 || self.sections[Section::CchUpHead as usize].is_none() {
            return;
        }
        self.cch_metric_columns = columns;
        self.put(Section::CchMetric, weights);
    }

    /// Puts the search arcs of the cost columns in `columns` (a bitmask;
    /// none: nothing), laid out by [`crate::search_arcs::section`], the
    /// walking profiles' weighing their costs with slopes of revision
    /// `slopes` (0: their stored costs, [`crate::search_arcs::param`]). Only
    /// a format-3 package with nodes numbered by rank holds them.
    pub fn put_cch_search_arcs(&mut self, columns: u32, slopes: u32, words: Vec<u32>) {
        if columns == 0 {
            return;
        }
        self.cch_search_columns = columns;
        self.cch_search_slopes = slopes;
        self.put(Section::CchSearchArcs, words);
    }

    /// Packs the edge fields put so far ([`crate::edges::pack`]): puts the
    /// packed sections in the place of [`WIDE_EDGE_SECTIONS`]. `paces` are
    /// each cost column's ([`crate::edges::Paces`]). It comes after the
    /// header, those sections and the lengths, before the cell directory.
    /// Only format 3 packs them, and not edges of too many classes: the
    /// arrays then stay. Returns whether they were packed.
    pub fn pack_edges(&mut self, paces: &[Vec<f64>]) -> std::io::Result<bool> {
        let Some(counts) = self.counts else {
            return Ok(false);
        };
        if self.format != PackageFormat::V3
            || self.packed_edges
            || paces.len() != counts.column_count
        {
            return Ok(false);
        }
        if let Some(error) = &self.spill_error {
            return Err(std::io::Error::new(error.kind(), error.to_string()));
        }
        let spill = match &self.spill {
            Some((file, _)) => Some(map_spill(file)?),
            None => None,
        };
        let edges = counts.edge_count;
        let packed = {
            let wide = WideEdges {
                target: self.put_slice(spill.as_ref(), Section::EdgeTarget, edges)?,
                twin: self.put_slice(spill.as_ref(), Section::EdgeTwin, edges)?,
                access: ProfileMasks::Wide(self.put_slice(
                    spill.as_ref(),
                    Section::EdgeAccess,
                    edges,
                )?),
                flags: self.put_slice(spill.as_ref(), Section::EdgeFlags, edges)?,
                road_rank: self.put_slice(spill.as_ref(), Section::EdgeRoadRank, edges)?,
                junction: self.put_slice(spill.as_ref(), Section::EdgeJunction, edges)?,
                inferred_speed: self.put_slice(
                    spill.as_ref(),
                    Section::EdgeInferredSpeed,
                    edges,
                )?,
                duration: self.put_slice(
                    spill.as_ref(),
                    Section::EdgeDuration,
                    edges * counts.column_count,
                )?,
            };
            let length = self.put_slice(spill.as_ref(), Section::EdgeLength, edges)?;
            let lone_in_target = u32s(self.bytes_in(spill.as_ref(), Section::LoneInEdge)?)
                .iter()
                .map(|edge| wide.target[*edge as usize])
                .collect::<Vec<_>>();
            crate::edges::pack(&wide, length, paces).map(|packed| (packed, lone_in_target))
        };
        drop(spill);
        let Some((packed, lone_in_target)) = packed else {
            return Ok(false);
        };
        for section in WIDE_EDGE_SECTIONS {
            self.sections[section as usize] = None;
        }
        self.put(Section::EdgeBlocks, packed.blocks);
        self.put(Section::EdgeFarTarget, packed.far_target);
        self.put(Section::EdgeFarTwin, packed.far_twin);
        self.put(Section::EdgeClassFields, packed.class_fields);
        self.put(Section::EdgeClassPace, packed.class_pace);
        self.put(Section::EdgeExactDuration, packed.exact_duration);
        self.put(Section::LoneInTarget, lone_in_target);
        self.header[HEADER_V3_LAYOUT_FLAGS] |= LAYOUT_PACKED_EDGES as u8;
        self.packed_edges = true;
        Ok(true)
    }

    /// The `len` elements put as `section`, read in place.
    fn put_slice<'s, T: Pod>(
        &'s self,
        spill: Option<&'s Mmap>,
        section: Section,
        len: usize,
    ) -> std::io::Result<&'s [T]> {
        let bytes = self.bytes_in(spill, section)?;
        // SAFETY: every `Pod` type accepts any bit pattern.
        let (before, elements, after) = unsafe { bytes.align_to::<T>() };
        if !before.is_empty() || !after.is_empty() || elements.len() != len {
            return Err(std::io::Error::other(format!(
                "{} was not put for every edge",
                section.name()
            )));
        }
        Ok(elements)
    }

    /// Puts [`Section::CellDirectory`], built from the sections put so far
    /// ([`crate::cell_directory::build`] with `levels`), so it is put last,
    /// after every section its hashes cover. Only a format-3 package with
    /// nodes numbered by rank and a header holds one; one whose shared
    /// infos don't follow their first edge gets none. Returns whether it
    /// was put.
    pub fn put_cell_directory(&mut self, levels: &[u32]) -> std::io::Result<bool> {
        use crate::cell_directory::{CellTotals, DirectoryInputs};
        let Some(counts) = self.counts else {
            return Ok(false);
        };
        if self.format != PackageFormat::V3 || !self.nodes_by_rank || levels.is_empty() {
            return Ok(false);
        }
        if let Some(error) = &self.spill_error {
            return Err(std::io::Error::new(error.kind(), error.to_string()));
        }
        let spill = match &self.spill {
            Some((file, _)) => Some(map_spill(file)?),
            None => None,
        };
        let read_all = |section| self.bytes_in(spill.as_ref(), section);
        let tree = read_all(Section::CchCellTree)?
            .as_chunks::<{ crate::cch_order::CELL_TREE_ENTRY_BYTES }>()
            .0
            .iter()
            .map(crate::cch_order::CellTreeEntry::from_bytes)
            .collect::<Vec<_>>();
        let first_out = u32s(read_all(Section::NodeFirstOut)?);
        let edge_shared_info = u32s(read_all(Section::EdgeSharedInfo)?);
        let first_up = u64s(read_all(Section::CchFirstUp)?);
        let shape_start = u64s(read_all(Section::ShapeStart64)?);
        let inputs = DirectoryInputs {
            tree: &tree,
            totals: CellTotals {
                node_count: counts.node_count as u64,
                edge_count: counts.edge_count as u64,
                shared_count: counts.shared_info_count as u64,
                shape_len: self.section_len(Section::ShapeBytes as usize) as u64,
            },
            first_out: &first_out,
            edge_shared_info: &edge_shared_info,
            first_up: &first_up,
        };
        let shapes = read_all(Section::ShapeBytes)?;
        let shape_of = |shared: u64| -> std::io::Result<u64> {
            let invalid = || std::io::Error::other("a shape start is out of bounds");
            let block = shared as usize / SHAPE_START_STRIDE;
            let (start, end) = (
                *shape_start.get(block).ok_or_else(invalid)?,
                *shape_start.get(block + 1).ok_or_else(invalid)?,
            );
            let bytes = shapes
                .get(start as usize..end as usize)
                .ok_or_else(invalid)?;
            let mut at = 0;
            for _ in 0..shared as usize % SHAPE_START_STRIDE {
                at = skip_shape(bytes, at).ok_or_else(invalid)?;
            }
            Ok(start + at as u64)
        };
        let directory = crate::cell_directory::build(
            &inputs,
            levels,
            shape_of,
            |section| self.section_len(section as usize),
            |section, range| {
                read_all(section)?
                    .get(range)
                    .map(Cow::Borrowed)
                    .ok_or_else(|| std::io::Error::other("a section range is out of bounds"))
            },
        )?;
        drop((
            tree,
            first_out,
            edge_shared_info,
            first_up,
            shape_start,
            spill,
        ));
        let Some(directory) = directory else {
            return Ok(false);
        };
        self.put(Section::CellDirectory, directory.to_bytes());
        Ok(true)
    }

    /// Puts the sections of a region with stubs: the region info replaced by
    /// `seam`'s, and its stubs, portals and neighbours. Format 3 only.
    pub fn put_seam(&mut self, seam: &crate::region::Seam) {
        self.put(Section::RegionInfo, seam.region.to_bytes().to_vec());
        self.put(
            Section::RegionNeighbours,
            seam.neighbours
                .iter()
                .flat_map(|neighbour| neighbour.to_bytes())
                .collect::<Vec<u8>>(),
        );
        self.put(Section::NodeOwner, seam.node_owner.clone());
        self.put(
            Section::PortalEdge,
            seam.portal_edges
                .iter()
                .flat_map(|portal| portal.to_bytes())
                .collect::<Vec<u8>>(),
        );
        self.put(
            Section::PortalRef,
            seam.portal_refs
                .iter()
                .flat_map(|reference| reference.to_bytes())
                .collect::<Vec<u8>>(),
        );
    }

    /// Puts the portal bounds of the cost columns in `columns` (a bitmask,
    /// its [`Section::PortalBound`] `param`), as
    /// [`crate::region::portal_bounds`] gives them.
    pub fn put_portal_bounds(&mut self, columns: u32, bounds: Vec<f32>) {
        self.portal_bound_columns = columns;
        self.put(Section::PortalBound, bounds);
    }

    /// The package put so far, to read (every section that isn't optional
    /// must have been put): what the sections put after it are derived from.
    /// A spilling writer's sections are read in place from the spill file;
    /// one in memory encodes itself. The sections are this process's own and
    /// are not checked: open the written file for that.
    pub fn read_back(&self) -> Result<PackageFile, RoutingPackageError> {
        if let Some(error) = &self.spill_error {
            return Err(std::io::Error::new(error.kind(), error.to_string()).into());
        }
        let Some((spill, _)) = &self.spill else {
            let mut bytes = PackageBytes::zeroed(self.byte_len());
            self.write_to(&mut bytes.as_mut_slice())?;
            return PackageFile::from_storage(Storage::Owned(bytes), false);
        };
        let sealed = self.sealed();
        let mut header = parse_header(&sealed.header, sealed.byte_len, |_, _| {
            Ok(sealed.table.clone())
        })?;
        for (section, _) in &sealed.order {
            // The header's offsets are the written file's.
            if let Some(SectionData::Spilled { offset, len, .. }) =
                &self.sections[*section as usize]
            {
                header.sections[*section as usize] = (*offset as usize, *len);
            }
        }
        let map = map_spill(spill)?;
        PackageFile::from_parsed(Storage::Mapped(map), header, false)
    }

    /// A section's bytes, in memory or in the spill file mapped as `spill`
    /// (empty when it was not put).
    fn bytes_in<'s>(
        &'s self,
        spill: Option<&'s Mmap>,
        section: Section,
    ) -> std::io::Result<&'s [u8]> {
        match (&self.sections[section as usize], spill) {
            (Some(SectionData::Spilled { offset, len, .. }), Some(map)) => map
                .get(*offset as usize..)
                .and_then(|bytes| bytes.get(..*len))
                .ok_or_else(|| std::io::Error::other("the spill file is too short")),
            _ => Ok(self.section_bytes(section as usize).unwrap_or_default()),
        }
    }

    /// The revision of the attribute-class records put
    /// ([`Section::AttrClassBytes`]'s `param`): [`LEG_ATTRS_REVISION`]
    /// unless set, 1 for records without the optional attribute groups.
    pub fn set_leg_attrs_revision(&mut self, revision: u32) {
        self.leg_attrs_revision = revision;
    }

    /// The `param` of a format-3 table entry of `section`.
    fn param(&self, section: Section) -> u32 {
        match section {
            Section::CchMetric => self.cch_metric_columns,
            Section::PortalBound => turn_floor_param(self.portal_bound_columns),
            Section::CchSearchArcs => {
                crate::search_arcs::param(self.cch_search_columns, self.cch_search_slopes)
                    .expect("the columns and the revision fit")
            }
            Section::AttrClassBytes => self.leg_attrs_revision,
            _ => section.format_3_param(),
        }
    }

    pub fn put_metadata<Q: Serialize>(&mut self, metadata: &RoutingPackageMetadata<Q>) {
        let bytes = serde_json::to_vec(metadata).expect("metadata serializes");
        self.put(Section::Metadata, bytes);
    }

    /// The bytes of a section held in memory (empty if it was not put);
    /// `None` for a section in the spill file.
    pub fn section_bytes(&self, index: usize) -> Option<&[u8]> {
        match &self.sections[index] {
            None => Some(&[]),
            Some(SectionData::Memory(section)) => Some(section.bytes()),
            Some(SectionData::Spilled { .. }) => None,
        }
    }

    /// The byte length of a section (0 if it was not put).
    pub fn section_len(&self, index: usize) -> usize {
        match &self.sections[index] {
            None => 0,
            Some(SectionData::Memory(section)) => section.bytes().len(),
            Some(SectionData::Spilled { len, .. }) => *len,
        }
    }

    /// Where a format-2 package's first section starts.
    pub fn first_section_offset() -> usize {
        (HEADER_FIXED_BYTES + FORMAT2_SECTION_COUNT * TABLE_ENTRY_BYTES)
            .next_multiple_of(SECTION_ALIGN)
    }

    /// The sections the package holds, in file order (by id: format 2's slot
    /// order, then format 3's new ids), each with its offset; the table's
    /// offset; the file's length.
    fn layout(&self) -> (Vec<(Section, usize)>, usize, usize) {
        let mut sections = SECTIONS
            .into_iter()
            .filter(|section| self.writes(*section))
            .collect::<Vec<_>>();
        sections.sort_by_key(|section| section.id());
        let (table_len, mut offset) = match self.format {
            PackageFormat::V2 => (
                FORMAT2_SECTION_COUNT * TABLE_ENTRY_BYTES,
                Self::first_section_offset(),
            ),
            PackageFormat::V3 => (sections.len() * TABLE_ENTRY_BYTES_V3, HEADER_FIXED_BYTES),
        };
        let mut order = Vec::with_capacity(sections.len());
        for section in sections {
            order.push((section, offset));
            offset = (offset + self.section_len(section as usize)).next_multiple_of(SECTION_ALIGN);
        }
        match self.format {
            PackageFormat::V2 => (order, HEADER_FIXED_BYTES, offset),
            PackageFormat::V3 => (
                order,
                offset,
                (offset + table_len).next_multiple_of(SECTION_ALIGN),
            ),
        }
    }

    /// Total encoded size.
    pub fn byte_len(&self) -> usize {
        self.layout().2
    }

    /// The final header and section table (computed once: every section
    /// hashed, then the root checksum).
    pub fn seal(&self) -> (&[u8], &[u8]) {
        let sealed = self.sealed();
        (&sealed.header, &sealed.table)
    }

    /// Every section in memory hashed (in parallel; spilled ones were hashed
    /// when put), then the table, then the root checksum over the header and
    /// table.
    fn sealed(&self) -> &Sealed {
        assert!(!self.header.is_empty(), "the package header is not set");
        self.sealed.get_or_init(|| {
            use rayon::prelude::*;
            let (order, table_offset, byte_len) = self.layout();
            let hashes = order
                .par_iter()
                .map(|(section, _)| match &self.sections[*section as usize] {
                    Some(SectionData::Spilled { hash, .. }) => *hash,
                    _ => *hash_section(self.section_bytes(*section as usize).unwrap_or_default())
                        .as_bytes(),
                })
                .collect::<Vec<_>>();
            let mut header = self.header.clone();
            let mut table = Vec::new();
            let checksum_at = match self.format {
                PackageFormat::V2 => {
                    for ((section, offset), hash) in order.iter().zip(&hashes) {
                        table.extend_from_slice(&(*offset as u64).to_le_bytes());
                        table.extend_from_slice(
                            &(self.section_len(*section as usize) as u64).to_le_bytes(),
                        );
                        table.extend_from_slice(hash);
                    }
                    HEADER_ROOT_CHECKSUM
                }
                PackageFormat::V3 => {
                    for ((section, offset), hash) in order.iter().zip(&hashes) {
                        table.extend_from_slice(&section.id().to_le_bytes());
                        table.extend_from_slice(&self.param(*section).to_le_bytes());
                        table.extend_from_slice(&section.format_3_flags().to_le_bytes());
                        table.extend_from_slice(&(section.element_bytes() as u32).to_le_bytes());
                        table.extend_from_slice(&(*offset as u64).to_le_bytes());
                        table.extend_from_slice(
                            &(self.section_len(*section as usize) as u64).to_le_bytes(),
                        );
                        table.extend_from_slice(hash);
                    }
                    header[HEADER_SECTION_COUNT..HEADER_SECTION_COUNT + 4]
                        .copy_from_slice(&(order.len() as u32).to_le_bytes());
                    header[HEADER_V3_TABLE_OFFSET..HEADER_V3_TABLE_OFFSET + 8]
                        .copy_from_slice(&(table_offset as u64).to_le_bytes());
                    HEADER_V3_ROOT_CHECKSUM
                }
            };
            let root = root_checksum(&header, checksum_at, &table);
            header[checksum_at..checksum_at + 32].copy_from_slice(root.as_bytes());
            Sealed {
                header,
                table,
                order,
                table_offset,
                byte_len,
            }
        })
    }

    /// Streams the encoded package to `out`.
    pub fn write_to(&self, out: &mut impl Write) -> std::io::Result<()> {
        if let Some(error) = &self.spill_error {
            return Err(std::io::Error::new(
                error.kind(),
                format!("writing a package section to the spill file failed: {error}"),
            ));
        }
        let sealed = self.sealed();
        fn emit(out: &mut impl Write, written: &mut usize, bytes: &[u8]) -> std::io::Result<()> {
            out.write_all(bytes)?;
            *written += bytes.len();
            Ok(())
        }
        fn pad_to(out: &mut impl Write, written: &mut usize, to: usize) -> std::io::Result<()> {
            let zeros = [0u8; SECTION_ALIGN];
            while *written < to {
                let count = (to - *written).min(SECTION_ALIGN);
                emit(out, written, &zeros[..count])?;
            }
            Ok(())
        }
        let mut written = 0usize;
        emit(out, &mut written, &sealed.header)?;
        if self.format == PackageFormat::V2 {
            emit(out, &mut written, &sealed.table)?;
        }
        for (section, offset) in &sealed.order {
            pad_to(out, &mut written, *offset)?;
            let index = *section as usize;
            match (&self.sections[index], &self.spill) {
                (Some(SectionData::Spilled { offset, len, .. }), Some((file, _))) => {
                    use std::io::{Seek, SeekFrom};
                    let mut file = file;
                    file.seek(SeekFrom::Start(*offset))?;
                    let copied = std::io::copy(&mut file.take(*len as u64), out)?;
                    if copied != *len as u64 {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::UnexpectedEof,
                            "the package spill file is shorter than its sections",
                        ));
                    }
                    written += *len;
                }
                _ => emit(
                    out,
                    &mut written,
                    self.section_bytes(index).unwrap_or_default(),
                )?,
            }
        }
        if self.format == PackageFormat::V3 {
            pad_to(out, &mut written, sealed.table_offset)?;
            emit(out, &mut written, &sealed.table)?;
        }
        pad_to(out, &mut written, sealed.byte_len)
    }

    /// Encodes into an owned buffer (in-memory engines and tests).
    pub fn finish(self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.byte_len());
        self.write_to(&mut out)
            .expect("writing to a Vec cannot fail");
        out
    }
}

/// A writer's spill file, to read the sections put so far in place.
fn map_spill(spill: &File) -> std::io::Result<Mmap> {
    // SAFETY: the file is the writer's own scratch file, and only grows,
    // past the sections it holds now.
    unsafe { Mmap::map(spill) }
}

/// Little-endian u32s of `bytes` (a trailing partial value is dropped).
fn u32s(bytes: &[u8]) -> Vec<u32> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|bytes| u32::from_le_bytes(*bytes))
        .collect()
}

/// Little-endian u64s of `bytes` (likewise).
fn u64s(bytes: &[u8]) -> Vec<u64> {
    bytes
        .as_chunks::<8>()
        .0
        .iter()
        .map(|bytes| u64::from_le_bytes(*bytes))
        .collect()
}

/// A section's checksum: BLAKE3 over its bytes.
fn hash_section(bytes: &[u8]) -> blake3::Hash {
    blake3::hash(bytes)
}

/// The road class rank stored in `EdgeRoadRank` (higher is a bigger road).
pub fn road_type_rank(road_type: RoadType) -> u8 {
    match road_type {
        RoadType::Path => 1,
        RoadType::Track => 2,
        RoadType::Other => 3,
        RoadType::Residential => 4,
        RoadType::Tertiary => 5,
        RoadType::Secondary => 6,
        RoadType::Primary => 7,
        RoadType::Motorway => 8,
    }
}

/// Inverse of [`road_type_rank`].
pub fn road_type_from_rank(rank: u8) -> Option<RoadType> {
    Some(match rank {
        1 => RoadType::Path,
        2 => RoadType::Track,
        3 => RoadType::Other,
        4 => RoadType::Residential,
        5 => RoadType::Tertiary,
        6 => RoadType::Secondary,
        7 => RoadType::Primary,
        8 => RoadType::Motorway,
        _ => return None,
    })
}

#[cfg(test)]
mod shape_codec_tests {
    use super::*;

    fn decoded(bytes: &[u8], start: (i32, i32), end: (i32, i32)) -> Option<Vec<(i32, i32)>> {
        let mut out = Vec::new();
        decode_shape(bytes, start, end, &mut out)?;
        Some(out.iter().map(|p| (to_e7(p.lat), to_e7(p.lng))).collect())
    }

    #[test]
    fn skip_shape_finds_each_shape_end() {
        // Implicit and explicit shapes, with short and multi-byte deltas.
        let shapes: Vec<Vec<(i32, i32)>> = vec![
            vec![(10, 20), (11, 21)],
            vec![(10, 20), (500_000_000, -1_000_000), (11, 21)],
            vec![(0, 0)],
            vec![(1, 2), (3, 4), (-5_000, 6_000), (7, 8)],
        ];
        let mut bytes = Vec::new();
        let mut ends = Vec::new();
        for points in &shapes {
            let endpoints = (points.len() >= 2).then(|| (points[0], points[points.len() - 1]));
            encode_shape(&mut bytes, points, endpoints);
            ends.push(bytes.len());
        }
        let mut at = 0;
        for end in &ends {
            at = skip_shape(&bytes, at).unwrap();
            assert_eq!(at, *end);
        }
        assert_eq!(skip_shape(&bytes, at), None);
        assert_eq!(skip_shape(&bytes[..bytes.len() - 1], ends[2]), None);
    }

    #[test]
    fn shapes_round_trip_with_implicit_and_explicit_endpoints() {
        let points = [
            (500_647_000, 199_448_000),
            (500_647_123, 199_447_544),
            (500_640_000, 199_460_000),
            (-899_999_999, 1_799_999_999),
            (500_650_000, 199_450_000),
        ];
        let (start, end) = (points[0], points[4]);

        let mut implicit = Vec::new();
        encode_shape(&mut implicit, &points, Some((start, end)));
        assert_eq!(implicit[0] & 1, 0, "endpoints match the nodes");
        assert_eq!(decoded(&implicit, start, end).unwrap(), points);

        // Nodes elsewhere: the endpoints are stored and the nodes ignored.
        let mut explicit = Vec::new();
        encode_shape(&mut explicit, &points, Some(((1, 1), end)));
        assert_eq!(explicit[0] & 1, 1);
        assert_eq!(decoded(&explicit, (7, 7), (8, 8)).unwrap(), points);

        // A degenerate shape stays degenerate (no boundary point).
        let mut single = Vec::new();
        encode_shape(&mut single, &points[..1], Some((start, start)));
        assert_eq!(decoded(&single, start, start).unwrap(), &points[..1]);

        // Truncated or padded streams are rejected, never read past.
        assert!(decoded(&implicit[..implicit.len() - 1], start, end).is_none());
        let mut padded = implicit.clone();
        padded.push(0);
        assert!(decoded(&padded, start, end).is_none());
        assert!(decoded(&[0xff; 12], start, end).is_none());
    }

    #[test]
    fn e7_conversion_reproduces_osm_degrees() {
        for value in [
            0,
            1,
            -1,
            500_647_123,
            -899_999_999,
            1_799_999_999,
            199_448_001,
        ] {
            let degrees = f64::from(value) / 1e7;
            assert_eq!(to_e7(degrees), value);
            assert_eq!(from_e7(to_e7(degrees)), degrees);
            assert!(is_exact_e7(degrees));
        }
        assert!(!is_exact_e7(0.1 + 0.2));
    }

    /// Fixed-point unit vectors lie within `FIXED_XYZ_MARGIN_M` of the exact
    /// ones, and E7 positions round-trip through them up to 60° of latitude
    /// (a deterministic sample of E7 values, plus the axes and poles).
    #[test]
    fn fixed_point_vectors_are_close_and_round_trip_e7() {
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = |range: i64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % (2 * range as u64 + 1)) as i64 - range
        };
        let mut worst = 0.0f64;
        let mut points = vec![
            (0, 0),
            (900_000_000, 0),
            (-900_000_000, 0),
            (0, 1_800_000_000),
        ];
        points.extend((0..200_000).map(|_| (next(600_000_000) as i32, next(1_800_000_000) as i32)));
        for (index, (lat, lng)) in points.into_iter().enumerate() {
            let exact = unit_xyz(from_e7(lat), from_e7(lng));
            let fixed = fixed_xyz(exact);
            worst = worst.max(chord_m(exact, xyz_from_fixed(fixed)));
            if index >= 3 {
                // Not at the poles, where every longitude is the same point.
                assert_eq!(e7_from_fixed_xyz(fixed), (lat, lng), "{lat} {lng}");
            }
        }
        assert!(worst <= FIXED_XYZ_MARGIN_M / 1.5, "{worst}");
        assert_eq!(fixed_xyz([1.0, -1.0, 0.0]), [i32::MAX, i32::MIN, 0]);
    }
}

#[cfg(test)]
mod replace_tests {
    use super::*;

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    /// The new package takes the path while the old one stays mapped and
    /// readable; once it is unmapped, the next replacement leaves no file
    /// behind. Through the rename on Linux and macOS, through the move aside
    /// on Windows.
    #[test]
    fn a_mapped_package_is_replaced_and_keeps_its_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("routing.mrt");
        let temp = dir.path().join("routing.mrt.tmp");
        std::fs::write(&path, b"old package").unwrap();
        let file = File::open(&path).unwrap();
        // SAFETY: the test changes the file only by renames.
        let map = unsafe { Mmap::map(&file) }.unwrap();
        drop(file);

        std::fs::write(&temp, b"new package").unwrap();
        PackageFile::move_into_place(&temp, &path).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new package");
        assert_eq!(&map[..], b"old package");

        drop(map);
        std::fs::write(&temp, b"newer package").unwrap();
        PackageFile::move_into_place(&temp, &path).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"newer package");
        assert_eq!(names(dir.path()), ["routing.mrt"]);
    }

    /// The Windows fallback on its own, on any platform: the old file is
    /// moved aside and deleted, or left for the next call while it is open.
    #[test]
    fn moving_aside_replaces_the_package_and_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("routing.mrt");
        let temp = dir.path().join("routing.mrt.tmp");
        std::fs::write(&path, b"old package").unwrap();
        let file = File::open(&path).unwrap();
        // SAFETY: the test changes the file only by renames.
        let map = unsafe { Mmap::map(&file) }.unwrap();

        std::fs::write(&temp, b"new package").unwrap();
        move_into_place_aside(&temp, &path).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new package");
        assert_eq!(&map[..], b"old package");
        assert!(!temp.exists());

        drop(map);
        drop(file);
        // Whatever the first call could not delete goes now.
        std::fs::write(&temp, b"newer package").unwrap();
        move_into_place_aside(&temp, &path).unwrap();
        remove_replaced(&path);
        assert_eq!(std::fs::read(&path).unwrap(), b"newer package");
        assert_eq!(names(dir.path()), ["routing.mrt"]);
    }

    /// Only names this module made for this path are deleted.
    #[test]
    fn cleanup_deletes_only_packages_moved_aside_from_the_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("routing.mrt");
        let kept = [
            "other.mrt.replaced-12-34-0",
            "routing.mrt.replaced-",
            "routing.mrt.replaced-notes",
            "routing.mrt.tmp",
            "routing.mrt",
        ];
        for name in kept.iter().chain(&["routing.mrt.replaced-12-34-0"]) {
            std::fs::write(dir.path().join(name), b"").unwrap();
        }
        remove_replaced(&path);
        let mut kept = kept.map(str::to_string).to_vec();
        kept.sort();
        assert_eq!(names(dir.path()), kept);
    }
}

#[cfg(test)]
mod identity_tests {
    use super::*;

    #[test]
    fn source_node_ids_split_and_join() {
        for id in [
            0,
            1,
            4_294_967_295,
            4_294_967_296,
            14_392_565_185,
            MAX_SOURCE_NODE_ID,
        ] {
            let (low, high) = split_source_node_id(Some(id)).unwrap();
            assert_ne!(high, NO_SOURCE_NODE_HIGH);
            assert_eq!(join_source_node_id(low, high), Some(id));
        }
        assert_eq!(split_source_node_id(None), Ok((0, NO_SOURCE_NODE_HIGH)));
        assert_eq!(join_source_node_id(0, NO_SOURCE_NODE_HIGH), None);
        for id in [-1, MAX_SOURCE_NODE_ID + 1, i64::MAX] {
            assert_eq!(split_source_node_id(Some(id)), Err(id));
        }
    }

    #[test]
    fn region_info_round_trips() {
        let region = RegionInfo {
            region_id: [1; 16],
            bundle_id: [2; 16],
            extent_e7: [-10, -2_000, 30, 1_800_000_000],
            boundary_hash: [3; 32],
            halo_m: 4,
            cut_rule: cut_rule::DISSECTION_CELL,
            cut_param: 6,
            flags: REGION_HAS_NODE_OWNER,
        };
        let bytes = region.to_bytes();
        assert_eq!(RegionInfo::from_bytes(&bytes), region);
        assert_eq!(&bytes[32..36], &(-10i32).to_le_bytes());
        assert!(region.extent_is_valid(1));
        assert!(!region.extent_is_valid(0));
        assert!(RegionInfo::default().extent_is_valid(0));
        assert_eq!(
            RegionInfo::stand_alone([1, 2, 3, 4]).to_bytes()[..32],
            [0; 32]
        );
    }
}

#[cfg(test)]
mod check_tests {
    use super::*;

    /// The parallel scans find a bad value in any chunk, on any number of
    /// threads, as the serial scans did.
    #[test]
    fn parallel_checks_find_a_bad_value_in_any_chunk() {
        let n = CHECK_CHUNK * 3 + 17;
        for threads in [1, 4] {
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .build()
                .unwrap();
            pool.install(|| {
                let values = (0..n as u32).collect::<Vec<_>>();
                assert!(all_of(&values, |v| (*v as usize) < n));
                assert!(ascending(&values));
                assert!(distinct_below(&values, n));
                assert!(all_of::<u32>(&[], |_| false));
                assert!(ascending::<u32>(&[]));
                assert!(distinct_below(&[], 0));
                for at in [0, CHECK_CHUNK - 1, CHECK_CHUNK, 2 * CHECK_CHUNK + 5, n - 1] {
                    assert!(!all_of(&values, |v| *v as usize != at), "{at}");
                    let mut bad = values.clone();
                    // A step down, at a chunk's edge too.
                    bad[at] = if at == 0 { 2 } else { bad[at - 1] - 1 };
                    if at + 1 < n {
                        assert!(!ascending(&bad[..]), "{threads} threads, at {at}");
                    }
                    // A repeat far from its first, and a value past the limit.
                    let mut repeat = values.clone();
                    repeat[at] = values[(at + n / 2) % n];
                    assert!(!distinct_below(&repeat, n), "{threads} threads, at {at}");
                    assert!(!distinct_below(&values, n - 1));
                }
            });
        }
    }
}

#[cfg(test)]
mod width_tests {
    use super::*;

    /// Format 2 refuses offsets and tuple rows past its widths; format 3
    /// writes them in its wide sections.
    #[test]
    fn the_writer_narrows_for_format_2_and_widens_for_format_3() {
        let mut v2 = PackageWriter::in_memory();
        let error = v2
            .put_byte_offsets(Section::ShapeStart, Section::ShapeStart64, vec![0, 1 << 32])
            .unwrap_err();
        assert!(error.to_string().contains("4 GiB"), "{error}");
        v2.put_byte_offsets(Section::StringStart, Section::StringStart64, vec![0, 7])
            .unwrap();
        let error = v2.put_cost_tuples(vec![0, 1 << 16]).unwrap_err();
        assert!(error.to_string().contains("costing tuples"), "{error}");
        v2.put_cost_tuples(vec![0, u32::from(u16::MAX)]).unwrap();
        assert!(v2.sections[Section::StringStart as usize].is_some());
        assert!(v2.sections[Section::StringStart64 as usize].is_none());
        assert!(v2.sections[Section::SharedInfoCostTuple as usize].is_some());

        let mut v3 = PackageWriter::in_memory().with_format(PackageFormat::V3);
        v3.put_byte_offsets(Section::ShapeStart, Section::ShapeStart64, vec![0, 1 << 32])
            .unwrap();
        v3.put_cost_tuples(vec![0, 1 << 16]).unwrap();
        assert!(v3.sections[Section::ShapeStart as usize].is_none());
        assert!(v3.sections[Section::ShapeStart64 as usize].is_some());
        assert!(v3.sections[Section::SharedInfoCostTuple as usize].is_none());
        assert!(v3.sections[Section::SharedInfoCostTuple32 as usize].is_some());
    }

    #[test]
    fn lattice_cells_and_block_keys_sort_south_to_north_then_west_to_east() {
        assert_eq!(lattice_cell(0.0, REQUEST_GRID_SPACING_TICKS), 0);
        assert_eq!(lattice_cell(-0.0001, REQUEST_GRID_SPACING_TICKS), -1);
        assert_eq!(lattice_cell(1.0, REQUEST_GRID_SPACING_TICKS), 300);
        assert_eq!(lattice_cell(-180.0, REQUEST_GRID_SPACING_TICKS), -54_000);
        assert_eq!(lattice_cell(400.0, REQUEST_GRID_SPACING_TICKS), 54_000);
        assert_eq!(lattice_cell(f64::NAN, REQUEST_GRID_SPACING_TICKS), 0);
        let keys = [(-2, 5), (-1, -3), (-1, 0), (0, -1), (0, 0), (1, -9)]
            .map(|(lat, lng)| grid_block_key(lat, lng));
        assert!(keys.is_sorted() && keys.windows(2).all(|pair| pair[0] != pair[1]));
    }
}
