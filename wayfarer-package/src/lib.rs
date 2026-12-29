//! The routing package (`routing.mrt`) as a file format, shared by the route
//! compiler that writes it and the engine that reads it:
//!
//! - the road vocabulary it stores (nodes, directed edges, the attributes they
//!   share, mobility profiles, and the enums and mode masks those use), which
//!   the road graph builder speaks too;
//! - [`format`](mod@format): the header, section table and sections, opening and
//!   verifying a file ([`format::PackageFile`]), the section view queries
//!   read, the shape codec and the writer;
//! - [`request`]: the request sections endpoint correlation and route legs
//!   read, and the codecs the compiler encodes them with.
//! - [`region`]: a package's stub nodes and portal edges in a bundle of
//!   regions: the container cut (a banded minimum cut around a
//!   [`boundary`], or a frozen one) and the virtual seam that cuts a
//!   package along its own dissection.
//! - [`clip`]: the polygon a package is cut to, in one canonical form with
//!   one hash.
//!
//! A package is one memory-mappable file holding the road network of an
//! OpenStreetMap extract, with per-profile edge costs, turn restrictions and
//! the node order of CCH potentials, in checksummed sections. Compiling one from OSM data is
//! the route compiler's job and answering routes is the engine's; this crate
//! opens, verifies, reads and writes the file.
//!
//! ```no_run
//! use wayfarer_package::format::{PackageFile, ROUTING_PACKAGE_FORMAT_VERSION};
//! use std::path::Path;
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let path = Path::new("routing.mrt");
//!
//! // Hashes every section against the section table. Reads the whole file,
//! // so do it once, when a package is installed.
//! let verification = PackageFile::verify(path)?;
//! println!("{} bytes, dataset hash {}", verification.byte_len, verification.dataset_hash);
//!
//! // Opening maps the file and checks the header and each section's bounds,
//! // without hashing the sections.
//! let package = PackageFile::open(path)?;
//! let counts = package.counts();
//! println!(
//!     "{}: format {} (this build writes {}), {} nodes, {} directed edges",
//!     package.graph_id(),
//!     package.format_version(),
//!     ROUTING_PACKAGE_FORMAT_VERSION,
//!     counts.node_count,
//!     counts.edge_count,
//! );
//! # Ok(())
//! # }
//! ```
//!
//! # Stability
//!
//! The layout is versioned by [`format::ROUTING_PACKAGE_FORMAT_VERSION`]. A
//! build opens the formats [`format::MIN_READ_FORMAT_VERSION`] through that
//! version: a layout change keeps reading the previous format for at least one
//! release, an older format is reported as `Outdated` and a newer
//! format as `TooNew`. A package also records the costing model its stored
//! costs were baked with, which the engine must match. The format is
//! little-endian only, and the [`request`], [`codec`] and [`raw`] modules are
//! doc-hidden and not part of the supported API.
//!
//! Format 3 (`docs/design/format-3.md`: a tagged section table, an identity
//! hash apart from the content hash, implied ids numbered by CCH rank,
//! `PackageParams`) is the format a 0.5 compile writes. This build still
//! opens format 2, and writes it when asked ([`format::PackageFormat::V2`])
//! for engines older than 0.6. The drafts of format 3 that development
//! builds wrote are refused as `Outdated`.

pub mod barrier;
pub mod boundary;
pub mod bundle;
#[doc(hidden)]
pub mod bundle_landmarks;
#[doc(hidden)]
pub mod bundle_portals;
mod cancel;
pub mod cch;
pub mod cch_order;
pub mod cch_push;
pub mod cell_directory;
pub mod clip;
#[doc(hidden)]
pub mod codec;
pub mod components;
pub mod container_map;
pub mod edges;
pub mod elevation;
pub mod format;
mod keyed_file;
pub mod math;
#[doc(hidden)]
pub mod raw;
#[doc(hidden)]
pub mod read_ahead;
pub mod region;
#[doc(hidden)]
pub mod request;
pub mod sar;
pub mod search_arcs;
mod setters;
#[doc(hidden)]
pub mod sort;
#[doc(hidden)]
pub mod temp_file;
pub mod time_zone;
pub mod turn_cch;
pub mod turn_cost;
pub mod turn_metric;
pub mod wire;

pub use cancel::CancelToken;

use serde::{Deserialize, Serialize};
use std::sync::Arc;

pub type ModeMask = u32;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RoadNode {
    pub id: i64,
    pub lat: f64,
    pub lng: f64,
    #[serde(default)]
    pub source_node_id: Option<i64>,
    #[serde(default)]
    pub component_id: Option<u32>,
    #[serde(default)]
    pub incoming_edge_count: u16,
    #[serde(default)]
    pub outgoing_edge_count: u16,
    #[serde(default)]
    pub incident_edge_count: u16,
    #[serde(default)]
    pub junction_kind: RoadJunctionKind,
    #[serde(default)]
    pub highest_incident_road_type: Option<RoadType>,
    #[serde(default)]
    pub roundabout_entry_count: u16,
    #[serde(default)]
    pub roundabout_exit_count: u16,
    #[serde(default)]
    pub is_complex_junction: bool,
    /// The node's [`sar::SarBarrierClass`] code, 0 for none: barriers that
    /// affect vehicles, for the SAR `barriers` relaxation.
    #[serde(default)]
    pub barrier_class: u8,
    /// The node's [`barrier::BarrierAccess`] bits, 0 for none: the profiles
    /// its barrier closes or gates in normal routing.
    #[serde(default)]
    pub barrier_access: u16,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RoadEdge {
    pub edge_id: u64,
    pub shared_edge_info_id: u64,
    pub distance_m: f32,
    pub base_cost: f32,
    pub mobility_mode_mask: ModeMask,
    pub osm_forward_mode_mask: ModeMask,
    pub osm_reverse_mode_mask: ModeMask,
    #[serde(default)]
    pub traversal_direction: TraversalDirection,
    #[serde(default)]
    pub segment_index: u32,
    #[serde(default)]
    pub start_heading_deg: Option<u16>,
    #[serde(default)]
    pub end_heading_deg: Option<u16>,
    #[serde(default)]
    pub inferred_speed_kph: Option<u16>,
    #[serde(default)]
    pub opposing_edge_id: Option<u64>,
    #[serde(default)]
    pub hierarchy_tier: Option<RoadHierarchyTier>,
    /// The traffic control a vehicle meets on this edge before leaving it at
    /// its end: one tagged at the end node, or on the edge's own stretch for
    /// this direction (see `wayfarer-road-graph`'s builder).
    #[serde(default)]
    pub end_control: TrafficControl,
    /// The edge ends at a junction where it yields: a road of a higher class
    /// meets it there, or it enters a roundabout.
    #[serde(default)]
    pub end_minor_approach: bool,
}

impl RoadEdge {
    /// The OSM modes that may use the edge in its direction.
    pub fn direction_osm_mode_mask(&self) -> ModeMask {
        match self.traversal_direction {
            TraversalDirection::Forward => self.osm_forward_mode_mask,
            TraversalDirection::Backward => self.osm_reverse_mode_mask,
        }
    }

    /// An edge no mode may legally use: kept for SAR only (a drivable way
    /// the law closes to every mode, see [`sar`]). Normal routing never
    /// uses it, and graph statistics leave it out.
    pub fn is_sar_only(&self) -> bool {
        self.direction_osm_mode_mask() == 0
    }

    /// The time to drive the edge at its inferred speed, when it has one.
    pub fn estimated_travel_time_s(&self) -> Option<f32> {
        self.inferred_speed_kph.and_then(|speed| {
            let speed_mps = speed as f32 * 1000.0 / 3600.0;
            (speed_mps > 0.0).then_some(self.distance_m / speed_mps)
        })
    }
}

/// A traffic control on a vehicle's way through a junction (OSM
/// `highway=traffic_signals|stop|give_way`, `crossing=traffic_signals`).
/// Stronger controls have larger codes; an edge keeps the strongest it meets.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum TrafficControl {
    #[default]
    None = 0,
    GiveWay = 1,
    /// Signals of a pedestrian crossing away from a junction.
    CrossingSignals = 2,
    Stop = 3,
    TrafficSignals = 4,
}

impl TrafficControl {
    pub const MAX_CODE: u8 = TrafficControl::TrafficSignals as u8;

    /// Inverse of `as u8`; unknown codes read as `None`.
    pub fn from_code(code: u8) -> Self {
        match code {
            1 => Self::GiveWay,
            2 => Self::CrossingSignals,
            3 => Self::Stop,
            4 => Self::TrafficSignals,
            _ => Self::None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct SharedEdgeInfo {
    pub shared_edge_info_id: u64,
    pub osm_way_id: i64,
    pub road_type: RoadType,
    pub geometry: Vec<(f64, f64)>,
    #[serde(default)]
    pub directional_access: DirectionalAccess,
    #[serde(default)]
    pub highway: Option<Arc<str>>,
    #[serde(default)]
    pub name: Option<Arc<str>>,
    #[serde(default)]
    pub ref_name: Option<Arc<str>>,
    #[serde(default)]
    pub route_refs: Vec<String>,
    #[serde(default)]
    pub access: Option<Arc<str>>,
    #[serde(default)]
    pub service: Option<Arc<str>>,
    #[serde(default)]
    pub surface: Option<Arc<str>>,
    #[serde(default)]
    pub tracktype: Option<Arc<str>>,
    #[serde(default)]
    pub smoothness: Option<Arc<str>>,
    #[serde(default)]
    pub maxspeed_kph: Option<f32>,
    /// Direction-specific limits from `maxspeed:forward` / `maxspeed:backward`.
    /// `maxspeed_kph` stays the way-level value; these override it for a
    /// directed edge whose traversal matches the way's digitisation direction
    /// (`forward`) or opposes it (`backward`). Both `None` is the common case.
    #[serde(default)]
    pub maxspeed_forward_kph: Option<f32>,
    #[serde(default)]
    pub maxspeed_backward_kph: Option<f32>,
    /// `maxspeed:hgv` — a lower limit that applies only to heavy goods
    /// vehicles, so it cannot be folded into `maxspeed_kph` without slowing
    /// every other profile.
    #[serde(default)]
    pub hgv_maxspeed_kph: Option<f32>,
    /// Physical and legal limits, as hard gates for a vehicle profile.
    /// Centimetres and kilograms so a threshold comparison is integral; `None`
    /// means unconstrained, which is also what an unparseable tag yields — a
    /// limit that cannot be read must not become a limit that blocks.
    #[serde(default)]
    pub max_height_cm: Option<u16>,
    #[serde(default)]
    pub max_width_cm: Option<u16>,
    /// `width` — the carriageway's physical width, distinct from the posted
    /// `maxwidth` limit and roughly two orders of magnitude more common.
    #[serde(default)]
    pub physical_width_cm: Option<u16>,
    #[serde(default)]
    pub max_weight_kg: Option<u32>,
    /// `maxaxleload` — measured ~3x more frequent than `maxweight`, so an HGV
    /// profile that reads only the latter misses most real restrictions.
    #[serde(default)]
    pub max_axle_load_kg: Option<u32>,
    /// Signed percent, positive uphill along the way's digitisation direction.
    #[serde(default)]
    pub incline_percent: Option<i8>,
    #[serde(default)]
    pub is_4wd_only: bool,
    #[serde(default)]
    pub is_motorroad: bool,
    #[serde(default)]
    pub is_lit: bool,
    /// Raw difficulty and pedestrian-context tags. Kept as strings here on the
    /// same rule as `surface`/`tracktype`/`smoothness`: the tile build reduces
    /// them to cost classes, and the string never reaches the search payload.
    #[serde(default)]
    pub sac_scale: Option<Arc<str>>,
    #[serde(default)]
    pub mtb_scale: Option<Arc<str>>,
    #[serde(default)]
    pub trail_visibility: Option<Arc<str>>,
    #[serde(default)]
    pub sidewalk: Option<Arc<str>>,
    #[serde(default)]
    pub crossing: Option<Arc<str>>,
    #[serde(default)]
    pub lane_count: Option<u8>,
    #[serde(default)]
    pub lanes: Option<Arc<str>>,
    #[serde(default)]
    pub turn_lanes: Option<Arc<str>>,
    #[serde(default)]
    pub turn_lanes_forward: Option<Arc<str>>,
    #[serde(default)]
    pub turn_lanes_backward: Option<Arc<str>>,
    #[serde(default)]
    pub lane_connectivity_available: bool,
    #[serde(default)]
    pub speed_source: Option<Arc<str>>,
    #[serde(default)]
    pub free_flow_speed_kph: Option<f32>,
    #[serde(default)]
    pub constrained_speed_kph: Option<f32>,
    #[serde(default)]
    pub admin_country_id: Option<Arc<str>>,
    #[serde(default)]
    pub admin_region_id: Option<Arc<str>>,
    #[serde(default)]
    pub timezone_id: Option<Arc<str>>,
    #[serde(default)]
    pub conditional_restrictions: Vec<String>,
    #[serde(default)]
    pub is_link: bool,
    #[serde(default)]
    pub is_roundabout: bool,
    #[serde(default)]
    pub is_bridge: bool,
    #[serde(default)]
    pub is_tunnel: bool,
    #[serde(default)]
    pub has_ford: bool,
    #[serde(default)]
    pub is_service_like: bool,
    #[serde(default)]
    pub is_destination_only: bool,
    #[serde(default)]
    pub osm_forward_mode_mask: ModeMask,
    #[serde(default)]
    pub osm_reverse_mode_mask: ModeMask,
    #[serde(default)]
    pub hierarchy_tier: Option<RoadHierarchyTier>,
    #[serde(default)]
    pub layer: Option<i16>,
    #[serde(default)]
    pub level: Option<Arc<str>>,
    #[serde(default)]
    pub destination: Option<Arc<str>>,
    #[serde(default)]
    pub destination_ref: Option<Arc<str>>,
    #[serde(default)]
    pub destination_street: Option<Arc<str>>,
    #[serde(default)]
    pub junction_ref: Option<Arc<str>>,
    #[serde(default)]
    pub is_toll: bool,
    #[serde(default)]
    pub is_ferry: bool,
    #[serde(default)]
    pub has_gate: bool,
    #[serde(default)]
    pub is_access_restricted: bool,
    /// The [`sar::LegalReason`] byte of the way: the tag deciding vehicle
    /// access and whether vehicles are legally denied on a drivable way.
    #[serde(default)]
    pub legal_reason: u8,
    // Attributes for bicycle, truck and motorcycle profiles (leg attribute
    // revision 2, `docs/design/format-3.md` section 5.3). No stored profile
    // reads them yet.
    /// The bicycle route networks the way belongs to, as
    /// [`BicycleNetwork`] bits, from `route=bicycle` and `route=mtb`
    /// relations.
    #[serde(default)]
    pub bicycle_network: u8,
    /// The cycle lane along the way's digitisation direction, and against
    /// it (`cycleway`, `cycleway:left|right|both`, resolved for the driving
    /// side and the way's one-way direction).
    #[serde(default)]
    pub cycle_lane_forward: CycleLane,
    #[serde(default)]
    pub cycle_lane_backward: CycleLane,
    /// A paved shoulder on the side traffic in that direction keeps to
    /// (`shoulder=*`, resolved like the cycle lanes).
    #[serde(default)]
    pub has_shoulder_forward: bool,
    #[serde(default)]
    pub has_shoulder_backward: bool,
    /// `bicycle=use_sidepath`: cyclists must use a parallel cycleway.
    #[serde(default)]
    pub bicycle_use_sidepath: bool,
    /// `bicycle=dismount`: cyclists may push their bicycle, not ride it.
    #[serde(default)]
    pub bicycle_dismount: bool,
    /// `maxlength`, the longest vehicle allowed.
    #[serde(default)]
    pub max_length_cm: Option<u16>,
    /// Raw `hgv` access tag. `designated` marks the designated truck
    /// network.
    #[serde(default)]
    pub hgv: Option<Arc<str>>,
    /// The dangerous-goods classes denied on the way, as [`Hazmat`] bits
    /// (`hazmat=no`, `hazmat:<class>=no`, ADR tunnel categories).
    #[serde(default)]
    pub hazmat_denied: u16,
    /// Raw `hov` tag (high-occupancy vehicles).
    #[serde(default)]
    pub hov: Option<Arc<str>>,
    /// `indoor=*` other than `no`: a corridor or room inside a building.
    #[serde(default)]
    pub is_indoor: bool,
    /// A toll road that takes only cash (`payment:cash|coins|notes=yes`
    /// and no other `payment:*=yes`).
    #[serde(default)]
    pub is_toll_cash_only: bool,
    /// `type=connectivity` relations whose `from` member is this way: which
    /// lanes lead to which lanes of the `to` way.
    #[serde(default)]
    pub lane_connectivity: Vec<LaneConnectivity>,
}

impl SharedEdgeInfo {
    /// Clears the attributes of the [`AttributeGroups`] not in `keep`, for a
    /// package that stores only `keep` (format 2 and leg attribute revision
    /// 1 store none).
    pub fn keep_attribute_groups(&mut self, keep: AttributeGroups) {
        if !keep.contains(AttributeGroups::BICYCLE) {
            self.bicycle_network = 0;
            self.cycle_lane_forward = CycleLane::None;
            self.cycle_lane_backward = CycleLane::None;
            self.has_shoulder_forward = false;
            self.has_shoulder_backward = false;
            self.bicycle_use_sidepath = false;
            self.bicycle_dismount = false;
        }
        if !keep.contains(AttributeGroups::TRUCK) {
            self.max_length_cm = None;
            self.hgv = None;
            self.hazmat_denied = 0;
        }
        if !keep.contains(AttributeGroups::ROAD_FLAGS) {
            self.hov = None;
            self.is_indoor = false;
            self.is_toll_cash_only = false;
        }
        if !keep.contains(AttributeGroups::LANE_CONNECTIVITY) {
            self.lane_connectivity = Vec::new();
        }
    }
}

/// The optional attribute groups of leg attribute revision 2, which a
/// compile chooses (`--attributes`) and a package lists in its parameters,
/// so a reader can tell "not stored" from "stored, and none here".
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct AttributeGroups(pub u32);

impl AttributeGroups {
    pub const NONE: Self = Self(0);
    /// `bicycle_network`, the cycle lanes, shoulders, `use_sidepath` and
    /// `dismount`.
    pub const BICYCLE: Self = Self(1 << 0);
    /// `max_length_cm`, `hgv` and `hazmat_denied`.
    pub const TRUCK: Self = Self(1 << 1);
    /// `hov`, `is_indoor` and `is_toll_cash_only`.
    pub const ROAD_FLAGS: Self = Self(1 << 2);
    /// `lane_connectivity`.
    pub const LANE_CONNECTIVITY: Self = Self(1 << 3);
    /// Climb, descent and grades per shared info, sampled from a terrain
    /// file ([`crate::format::Section::SegmentElevation`]). Not in the
    /// attribute classes, and not part of [`Self::ALL`]: it needs a terrain
    /// file as a second input.
    pub const ELEVATION: Self = Self(1 << 4);
    /// The four groups read from OSM tags (`all` in a request): the groups
    /// the attribute classes store. [`Self::ELEVATION`] is asked for by name.
    pub const ALL: Self = Self(0b1111);
    /// Each group with its name, in bit order.
    pub const NAMED: [(Self, &'static str); 5] = [
        (Self::BICYCLE, "bicycle"),
        (Self::TRUCK, "truck"),
        (Self::ROAD_FLAGS, "road_flags"),
        (Self::LANE_CONNECTIVITY, "lane_connectivity"),
        (Self::ELEVATION, "elevation"),
    ];

    /// The groups the attribute classes store ([`Self::ALL`]'s bits): the
    /// ones that need leg attribute records of revision 2.
    pub fn leg_groups(self) -> Self {
        Self(self.0 & Self::ALL.0)
    }

    pub fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    pub fn is_empty(&self) -> bool {
        self.0 == 0
    }

    pub fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// The groups' names, in bit order; unknown bits are left out.
    pub fn names(self) -> Vec<&'static str> {
        Self::NAMED
            .iter()
            .filter(|(group, _)| self.contains(*group))
            .map(|(_, name)| *name)
            .collect()
    }

    /// A group by name (`road-flags` and `road_flags` both work), or `all`
    /// and `none`.
    pub fn from_name(name: &str) -> Option<Self> {
        let name = name.trim().replace('-', "_");
        match name.as_str() {
            "all" => Some(Self::ALL),
            "none" => Some(Self::NONE),
            _ => Self::NAMED
                .iter()
                .find(|(_, known)| *known == name)
                .map(|(group, _)| *group),
        }
    }
}

impl Serialize for AttributeGroups {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.names())
    }
}

impl<'de> Deserialize<'de> for AttributeGroups {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let names = Vec::<String>::deserialize(deserializer)?;
        names.iter().try_fold(Self::NONE, |groups, name| {
            Self::from_name(name)
                .map(|group| groups.union(group))
                .ok_or_else(|| {
                    serde::de::Error::custom(format!(
                        "unknown attribute group {name:?} (expected bicycle, truck, road_flags, \
                         lane_connectivity, elevation, all or none)"
                    ))
                })
        })
    }
}

#[cfg(feature = "schema")]
impl schemars::JsonSchema for AttributeGroups {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "AttributeGroups".into()
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        let _ = generator;
        schemars::json_schema!({
            "type": "array",
            "items": {
                "type": "string",
                "enum": ["bicycle", "truck", "road_flags", "lane_connectivity", "elevation", "all", "none"]
            }
        })
    }
}

/// Bits of [`SharedEdgeInfo::bicycle_network`]: the `network` of a
/// `route=bicycle` relation, or a `route=mtb` relation.
pub struct BicycleNetwork;

impl BicycleNetwork {
    /// `network=icn`.
    pub const INTERNATIONAL: u8 = 1 << 0;
    /// `network=ncn`.
    pub const NATIONAL: u8 = 1 << 1;
    /// `network=rcn`.
    pub const REGIONAL: u8 = 1 << 2;
    /// `network=lcn`, or a bicycle route with no or another network.
    pub const LOCAL: u8 = 1 << 3;
    /// `route=mtb`, any network.
    pub const MOUNTAIN: u8 = 1 << 4;

    /// The bit a route relation sets: `None` for routes other than bicycle
    /// and mountain bike.
    pub fn from_route(route: &str, network: Option<&str>) -> Option<u8> {
        match route {
            "mtb" => Some(Self::MOUNTAIN),
            "bicycle" => Some(match network.map(str::trim) {
                Some("icn") => Self::INTERNATIONAL,
                Some("ncn") => Self::NATIONAL,
                Some("rcn") => Self::REGIONAL,
                _ => Self::LOCAL,
            }),
            _ => None,
        }
    }
}

/// Bits of [`SharedEdgeInfo::hazmat_denied`].
pub struct Hazmat;

impl Hazmat {
    /// `hazmat=no`: every dangerous good.
    pub const ALL: u16 = 1 << 0;
    /// `hazmat:water=no`: goods that pollute water.
    pub const WATER: u16 = 1 << 1;
    /// `hazmat:explosive=no`.
    pub const EXPLOSIVE: u16 = 1 << 2;
    /// `hazmat:flammable=no`.
    pub const FLAMMABLE: u16 = 1 << 3;
    /// `hazmat:gas=no`.
    pub const GAS: u16 = 1 << 4;
    /// ADR tunnel categories B to E: `hazmat:B=no` denies the loads
    /// restricted in a category B tunnel, and so on.
    pub const ADR_B: u16 = 1 << 5;
    pub const ADR_C: u16 = 1 << 6;
    pub const ADR_D: u16 = 1 << 7;
    pub const ADR_E: u16 = 1 << 8;

    /// The bits a way's tags deny; `tag` looks a key up.
    pub fn from_tags<'a>(tag: impl Fn(&str) -> Option<&'a str>) -> u16 {
        let denies = |key: &str| matches!(tag(key).map(str::trim), Some("no"));
        let mut bits = 0;
        for (key, bit) in [
            ("hazmat", Self::ALL),
            ("hazmat:water", Self::WATER),
            ("hazmat:explosive", Self::EXPLOSIVE),
            ("hazmat:flammable", Self::FLAMMABLE),
            ("hazmat:gas", Self::GAS),
            ("hazmat:B", Self::ADR_B),
            ("hazmat:C", Self::ADR_C),
            ("hazmat:D", Self::ADR_D),
            ("hazmat:E", Self::ADR_E),
        ] {
            if denies(key) {
                bits |= bit;
            }
        }
        bits
    }
}

/// The cycle lane along one direction of a way, weakest to strongest
/// separation from motor traffic.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum CycleLane {
    #[default]
    None = 0,
    /// Shared with motor traffic or buses, or a shoulder cyclists use
    /// (`shared_lane`, `share_busway`, `shoulder`).
    Shared = 1,
    /// A painted lane on the carriageway (`lane`, `opposite_lane`).
    Lane = 2,
    /// A track beside the carriageway, physically separated (`track`,
    /// `opposite_track`).
    Track = 3,
    /// Mapped as its own way beside this one (`separate`).
    Separate = 4,
}

impl CycleLane {
    /// Inverse of `as u8`; unknown codes read as `None`.
    pub fn from_code(code: u8) -> Self {
        match code {
            1 => Self::Shared,
            2 => Self::Lane,
            3 => Self::Track,
            4 => Self::Separate,
            _ => Self::None,
        }
    }

    /// A `cycleway*` value, and whether it runs against a one-way
    /// (`opposite*`); `None` for values that name no lane (`no`,
    /// `crossing`, unknown values).
    pub fn from_value(value: &str) -> Option<(Self, bool)> {
        Some(match value.trim() {
            "shared_lane" | "share_busway" | "shoulder" => (Self::Shared, false),
            "lane" => (Self::Lane, false),
            "track" => (Self::Track, false),
            "separate" => (Self::Separate, false),
            "opposite_share_busway" => (Self::Shared, true),
            "opposite_lane" => (Self::Lane, true),
            "opposite_track" => (Self::Track, true),
            _ => return None,
        })
    }
}

/// One `type=connectivity` relation as its `from` way stores it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct LaneConnectivity {
    /// The `to` way.
    pub to_way_id: i64,
    /// The `via` node, when the relation names one (the junction the lanes
    /// connect at); `None` with via ways, or when the ways meet once.
    #[serde(default)]
    pub via_node_id: Option<i64>,
    /// The `via` ways in member order, for a connection over several ways.
    #[serde(default)]
    pub via_way_ids: Vec<i64>,
    /// The raw `connectivity` value, `from:to` lane pairs separated by `|`,
    /// for example `1:1|2:2,3`.
    pub connectivity: Arc<str>,
}

/// How curvy a polyline of `(lat, lng)` points is, from 0 (straight) to 15:
/// the total turning angle per kilometre, bucketed. Motorcycle and scenic
/// costings read it. It is computed from a shared info's shape, not stored
/// with the attributes: a curvature per attribute class would split classes
/// by shape (63 k classes become 133 k on Małopolskie).
pub fn curvature(points: impl IntoIterator<Item = (f64, f64)>) -> u8 {
    let mut points = points.into_iter();
    let Some(mut previous) = points.next() else {
        return 0;
    };
    let mut heading = None::<f64>;
    let mut turned_deg = 0.0;
    let mut length_m = 0.0;
    for point in points {
        let (lat0, lng0) = previous;
        let (lat1, lng1) = point;
        let cos_lat = math::cos(((lat0 + lat1) * 0.5).to_radians());
        let dy = (lat1 - lat0) * 111_320.0;
        let dx = (lng1 - lng0) * 111_320.0 * cos_lat;
        let step = (dx * dx + dy * dy).sqrt();
        if step < 0.5 {
            continue;
        }
        let bearing = math::atan2(dx, dy).to_degrees();
        if let Some(last) = heading {
            let mut delta = (bearing - last).abs() % 360.0;
            if delta > 180.0 {
                delta = 360.0 - delta;
            }
            turned_deg += delta;
        }
        heading = Some(bearing);
        length_m += step;
        previous = point;
    }
    if length_m < 1.0 {
        return 0;
    }
    // Degrees turned per kilometre, over at least 200 m so that one bend in
    // a short piece of road doesn't read as a mountain pass; 1,500 or more
    // (a hairpin every ~120 m) is the top bucket.
    let per_km = turned_deg * 1000.0 / length_m.max(200.0);
    (per_km / 100.0).floor().clamp(0.0, 15.0) as u8
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RoadType {
    Motorway,
    Primary,
    Secondary,
    Tertiary,
    Residential,
    Track,
    Path,
    #[default]
    Other,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RoadHierarchyTier {
    #[default]
    Local,
    Collector,
    Arterial,
    Highway,
}

impl RoadType {
    pub fn cost_factor(self) -> f32 {
        match self {
            Self::Motorway => 1.0,
            Self::Primary => 1.0,
            Self::Secondary => 1.2,
            Self::Tertiary => 1.5,
            Self::Residential => 2.0,
            Self::Track => 5.0,
            Self::Path => 8.0,
            Self::Other => 3.0,
        }
    }

    pub fn from_highway(highway: Option<&str>) -> Self {
        match highway {
            Some("motorway" | "motorway_link" | "trunk" | "trunk_link") => Self::Motorway,
            Some("primary" | "primary_link") => Self::Primary,
            Some("secondary" | "secondary_link") => Self::Secondary,
            Some("tertiary" | "tertiary_link") => Self::Tertiary,
            Some("residential" | "living_street" | "service" | "unclassified") => Self::Residential,
            Some("track") => Self::Track,
            Some("path" | "footway" | "cycleway" | "bridleway" | "steps" | "pedestrian") => {
                Self::Path
            }
            _ => Self::Other,
        }
    }
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, Default,
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum TraversalDirection {
    #[default]
    Forward,
    Backward,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RoadJunctionKind {
    #[default]
    Unknown,
    DeadEnd,
    Through,
    Intersection,
    Roundabout,
    Complex,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum DirectionalAccess {
    #[default]
    Both,
    Forward,
    Backward,
    Closed,
}

impl DirectionalAccess {
    pub fn allows_forward(self) -> bool {
        matches!(self, Self::Both | Self::Forward)
    }

    pub fn allows_backward(self) -> bool {
        matches!(self, Self::Both | Self::Backward)
    }
}

pub struct OsmMode;

impl OsmMode {
    pub const MOTOR_VEHICLE: ModeMask = 1 << 0;
    pub const BICYCLE: ModeMask = 1 << 1;
    pub const FOOT: ModeMask = 1 << 2;
    pub const BUS: ModeMask = 1 << 3;
    pub const HGV: ModeMask = 1 << 4;
    pub const EMERGENCY: ModeMask = 1 << 5;
    pub const ALL: ModeMask =
        Self::MOTOR_VEHICLE | Self::BICYCLE | Self::FOOT | Self::BUS | Self::HGV | Self::EMERGENCY;
}

pub struct MobilityMode;

impl MobilityMode {
    pub const WHEELED: ModeMask = 1 << 0;
    pub const TRACKED: ModeMask = 1 << 1;
    pub const ON_FOOT: ModeMask = 1 << 2;
    pub const LEGGED: ModeMask = 1 << 3;
    pub const AERIAL: ModeMask = 1 << 4;
    /// Emergency vehicles: the ways motor vehicles, buses or HGVs may use,
    /// busways included. Every edge open to `WHEELED` has it too.
    pub const EMERGENCY: ModeMask = 1 << 5;
    /// Bicycles: the ways open to OSM's bicycle mode, and those cyclists
    /// may push along (`bicycle=dismount` on a way open to walkers).
    pub const BICYCLE: ModeMask = 1 << 6;
    /// Heavy goods vehicles: the ways open to OSM's HGV mode, after the
    /// way's `hgv` tag.
    pub const TRUCK: ModeMask = 1 << 7;
    pub const ALL_GROUND: ModeMask =
        Self::WHEELED | Self::TRACKED | Self::ON_FOOT | Self::LEGGED | Self::EMERGENCY;
    /// The modes of the profiles every package has a slot for (format 2's
    /// six fixed slots), without the bicycle and truck modes whose slots
    /// come with their attribute groups.
    pub const BASE: ModeMask = Self::ALL_GROUND | Self::AERIAL;
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase", default)]
pub struct RoadGraphNamedCount {
    pub name: String,
    pub count: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct GeoPoint {
    pub lat: f64,
    pub lng: f64,
}

impl GeoPoint {
    pub fn new(lat: f64, lng: f64) -> Self {
        Self { lat, lng }
    }

    pub fn distance_to(self, other: Self) -> f64 {
        haversine_m(self, other)
    }
}

impl From<(f64, f64)> for GeoPoint {
    fn from(value: (f64, f64)) -> Self {
        Self::new(value.0, value.1)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum MobilityProfile {
    /// Routed and costed exactly as `Wheeled`.
    #[deprecated(
        since = "0.8.0",
        note = "use `MobilityProfile::Wheeled`, which routes the same; `default` is removed before 1.0"
    )]
    Default,
    /// A road vehicle (car, van, truck), costed close to driving time.
    /// Private and destination-only roads only at a route's ends.
    Wheeled,
    /// A tracked or off-road vehicle on the vehicle network: tracks are
    /// strongly preferred, and speeds are capped (30 km/h on tracks, 42 km/h
    /// on main roads). Private and destination-only roads only at a route's
    /// ends.
    Tracked,
    /// An emergency vehicle: the roads cars may use and busways, and not
    /// confined to through roads (it may cross private and destination-only
    /// roads).
    Emergency,
    /// A person walking, costed close to walking time (about 5 km/h), as
    /// Valhalla's pedestrian costing: footways, paths and streets alike.
    OnFoot,
    /// Travel on foot that keeps to tracks and paths: the ways `OnFoot` may
    /// use, and bikeable ways `foot=no` closes to it (a cycleway with
    /// `foot=no`, a track with `access=no, bicycle=yes`). Tracks and paths cost
    /// half as much as streets, main roads are avoided more strongly, and the
    /// pace on tracks and paths is faster (6–6.5 km/h).
    Legged,
    /// A bicycle: the ways cyclists may use, in the directions they may
    /// ride them (`oneway:bicycle`), costed by a rider's speed on the
    /// surface and grade, with cycle lanes and cycle routes preferred and
    /// `bicycle=dismount` stretches at walking pace. A package has it when
    /// it was compiled with the `bicycle` attribute group.
    Bicycle,
    /// A heavy goods vehicle: the roads cars may use less those closed to
    /// HGVs (`hgv=no`), at truck speeds (`maxspeed:hgv`, at most 90 km/h),
    /// with the request's height, width, weight, axle load, length and
    /// hazardous loads as hard limits. A package has it when it was
    /// compiled with the `truck` attribute group.
    Truck,
}

impl MobilityProfile {
    #[allow(deprecated)]
    pub fn mobility_mode_mask(self) -> ModeMask {
        match self {
            Self::Default | Self::Wheeled => MobilityMode::WHEELED,
            Self::Tracked => MobilityMode::TRACKED,
            // Edges built before the emergency mode existed (and road graphs
            // of tests) carry only the wheeled and tracked bits.
            Self::Emergency => {
                MobilityMode::WHEELED | MobilityMode::TRACKED | MobilityMode::EMERGENCY
            }
            Self::OnFoot => MobilityMode::ON_FOOT,
            Self::Legged => MobilityMode::LEGGED,
            Self::Bicycle => MobilityMode::BICYCLE,
            Self::Truck => MobilityMode::TRUCK,
        }
    }
}

/// A directed edge with its end nodes and shared attributes, as routing reads
/// it from a package (or a road graph, in tests).
#[derive(Debug, Clone, PartialEq)]
pub struct GraphViewEdge {
    pub edge: RoadEdge,
    pub source: RoadNode,
    pub target: RoadNode,
    /// The raw (dense) indexes of the edge's end nodes in the graph it was read from.
    pub source_index: u32,
    pub target_index: u32,
    pub raw_edge_index: usize,
    /// The edge's attributes, one copy for all edges of an attribute class.
    /// What the class does not share is left at its default here and is the
    /// edge's own: `edge.shared_edge_info_id`, `osm_way_id` and `geometry`.
    pub shared_info: Arc<SharedEdgeInfo>,
    /// The OSM way the edge comes from, 0 when unknown.
    pub osm_way_id: i64,
    /// The edge's polyline in its stored direction (see
    /// [`Self::directed_geometry`]).
    pub geometry: Vec<GeoPoint>,
    /// The edge's elevation in its direction of travel (the `elevation`
    /// group), `None` when the package has none or the edge is off the
    /// terrain.
    pub elevation: Option<crate::elevation::SegmentElevation>,
}

impl GraphViewEdge {
    /// The edge's polyline in its direction of travel.
    pub fn directed_geometry(&self) -> Vec<GeoPoint> {
        let mut points = self.geometry.clone();
        if self.edge.traversal_direction == TraversalDirection::Backward {
            points.reverse();
        }
        points
    }
}

/// Great-circle distance in meters. Query time only (snapping, correlation):
/// it uses the platform libm and must not feed a package; the compiler uses
/// [`math::haversine_m`].
#[allow(clippy::disallowed_methods)]
pub fn haversine_m(a: GeoPoint, b: GeoPoint) -> f64 {
    let lat1 = a.lat.to_radians();
    let lat2 = b.lat.to_radians();
    let dlat = (b.lat - a.lat).to_radians();
    let dlng = (b.lng - a.lng).to_radians();
    let h = (dlat / 2.0).sin().powi(2) + lat1.cos() * lat2.cos() * (dlng / 2.0).sin().powi(2);
    2.0 * EARTH_RADIUS_M * h.sqrt().asin()
}

const EARTH_RADIUS_M: f64 = 6_371_000.0;

/// Query time only, like [`haversine_m`].
#[allow(clippy::disallowed_methods)]
pub fn lat_lng_envelope_for_radius(point: GeoPoint, radius_m: u32) -> (f64, f64, f64, f64) {
    let lat_delta = f64::from(radius_m) / 111_320.0;
    let lng_delta =
        f64::from(radius_m) / (111_320.0 * point.lat.to_radians().cos().abs().max(0.01));
    (
        point.lat - lat_delta,
        point.lng - lng_delta,
        point.lat + lat_delta,
        point.lng + lng_delta,
    )
}

pub fn directed_geometry(info: &SharedEdgeInfo, direction: TraversalDirection) -> Vec<GeoPoint> {
    let mut points = info
        .geometry
        .iter()
        .map(|(lat, lng)| GeoPoint::new(*lat, *lng))
        .collect::<Vec<_>>();
    if direction == TraversalDirection::Backward {
        points.reverse();
    }
    points
}

#[cfg(test)]
mod attribute_tests {
    use super::*;

    #[test]
    fn bicycle_networks_by_route_and_network() {
        assert_eq!(
            BicycleNetwork::from_route("bicycle", Some("ncn")),
            Some(BicycleNetwork::NATIONAL)
        );
        assert_eq!(
            BicycleNetwork::from_route("bicycle", None),
            Some(BicycleNetwork::LOCAL)
        );
        assert_eq!(
            BicycleNetwork::from_route("mtb", Some("rcn")),
            Some(BicycleNetwork::MOUNTAIN)
        );
        assert_eq!(BicycleNetwork::from_route("hiking", Some("rwn")), None);
    }

    #[test]
    fn hazmat_bits_from_tags() {
        let tags = [
            ("hazmat:water", "no"),
            ("hazmat:D", "no"),
            ("hazmat:explosive", "yes"),
        ];
        let tag = |key: &str| {
            tags.iter()
                .find(|(k, _)| *k == key)
                .map(|(_, value)| *value)
        };
        assert_eq!(Hazmat::from_tags(tag), Hazmat::WATER | Hazmat::ADR_D);
        assert_eq!(
            Hazmat::from_tags(|key| (key == "hazmat").then_some("no")),
            Hazmat::ALL
        );
        assert_eq!(Hazmat::from_tags(|_| None), 0);
    }

    #[test]
    fn cycle_lane_values() {
        assert_eq!(
            CycleLane::from_value("lane"),
            Some((CycleLane::Lane, false))
        );
        assert_eq!(
            CycleLane::from_value("opposite_track"),
            Some((CycleLane::Track, true))
        );
        assert_eq!(CycleLane::from_value("no"), None);
        assert_eq!(CycleLane::from_value("crossing"), None);
        for lane in [
            CycleLane::None,
            CycleLane::Shared,
            CycleLane::Lane,
            CycleLane::Track,
            CycleLane::Separate,
        ] {
            assert_eq!(CycleLane::from_code(lane as u8), lane);
        }
        assert_eq!(CycleLane::from_code(9), CycleLane::None);
    }

    #[test]
    fn curvature_grows_with_turning() {
        // A straight kilometre east along the equator.
        let straight = (0..=10).map(|i| (0.0, f64::from(i) * 0.0009));
        assert_eq!(curvature(straight), 0);
        // A zig-zag turning 90 degrees every ~140 m: 573 degrees a
        // kilometre.
        let zigzag = (0..=10).map(|i| {
            let step = f64::from(i) * 0.0009;
            (if i % 2 == 0 { 0.0 } else { 0.0009 }, step)
        });
        assert_eq!(curvature(zigzag), 5);
        // Hairpins every ~50 m saturate.
        let hairpins = (0..=10).map(|i| {
            (
                f64::from(i) * 0.00001,
                if i % 2 == 0 { 0.0 } else { 0.00045 },
            )
        });
        assert_eq!(curvature(hairpins), 15);
        // One gentle bend in a short piece of road is not curvy.
        let bend = [(0.0, 0.0), (0.0, 0.0005), (0.0001, 0.001)];
        assert!(curvature(bend) <= 1, "{}", curvature(bend));
        assert_eq!(curvature(std::iter::empty()), 0);
        assert_eq!(curvature([(1.0, 1.0)]), 0);
    }
}
