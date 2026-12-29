//! Builds a routing package straight from an in-memory `RoadGraph`.
//!
//! Every directed edge is costed with the default costing model
//! (`wayfarer_costing`) from the road graph's own records, the costing
//! the reference oracle (`wayfarer::reference`) applies to the same
//! records, so the stored weights are the record weights cast to f32 by
//! construction. Nodes are the
//! endpoints of edges, ordered along a Hilbert curve over a fixed world
//! lattice; edges are grouped by source node and ordered by edge id within a
//! node, and shared infos by id. The build, or the compile before it, first
//! gives the road graph its package ids (`order`), so those ids, and with
//! them every order and id in the package, follow from the graph itself
//! rather than from the order the compiler built it in.

mod elevation;
mod order;
mod pieces;
mod request;

use order::package_node_key;
pub use order::renumber_in_package_order;

/// Reports named checkpoints of a package build (with their live heap) when
/// set; the compiler's opt-in `benchmark-profiling` build installs a reporter.
/// Unset (the normal case) it costs one atomic load per checkpoint.
pub static PACKAGE_BUILD_CHECKPOINT: std::sync::OnceLock<fn(&str)> = std::sync::OnceLock::new();

/// `WAYFARER_DEBUG`: print build sub-phase timings and section stats.
/// Read only with the `debug-env` feature, so a library build never prints.
fn trace() -> bool {
    cfg!(feature = "debug-env") && std::env::var_os("WAYFARER_DEBUG").is_some()
}

use std::collections::BTreeMap;
use std::io::Write;
use std::time::Instant;

use crate::CompileStage;
use crate::job::Job;
use serde::{Deserialize, Serialize};

use rayon::prelude::*;
use rustc_hash::FxHashMap;
use wayfarer_package::{
    AttributeGroups, MobilityMode, RoadEdge, SharedEdgeInfo, TraversalDirection,
};
use wayfarer_road_graph::{
    EdgeColumn, NodeColumn, ResolvedEdgeRestriction, RoadGraph, RoadGraphAccessMaskCount,
    RoadGraphPackageManifest, RoadGraphQualityManifest, RoadNetwork, SharedEdgeInfos,
    SharedInfoIndex,
};

use wayfarer_costing::slopes::{WALKING_PROFILES, WALKING_SLOPE_REVISION};
use wayfarer_costing::turns::StoredTurnMetric;
use wayfarer_costing::{
    COSTING_MODEL_VERSION, CostModel, EdgeCostClasses, EdgeCostDecision, EdgeCostFlags,
    EdgeCostInputs, NoOverrides, RouteCostingOptions,
};
use wayfarer_package::MobilityProfile;
use wayfarer_package::cch::{CchArcs, CchGraph, CustomizationArrays};
use wayfarer_package::cch_order::CellTreeEntry;
use wayfarer_package::cell_directory::CELL_LEVEL_NODES;
use wayfarer_package::edges::Paces;
use wayfarer_package::elevation::SegmentElevation;
use wayfarer_package::format::{
    EDGE_FLAG_BARRIER_AT_TARGET, EDGE_FLAG_COMPLEX_RESTRICTION_FIRST,
    EDGE_FLAG_COMPLEX_RESTRICTION_TO, EDGE_FLAG_LINK, EDGE_FLAG_SHAPE_REVERSED,
    EDGE_FLAG_SIMPLE_RESTRICTION_FROM, FORMAT_2_PROFILE_BITS, KNOWN_PROFILES, MAX_COST_TUPLES,
    MAX_COST_TUPLES_3, MAX_SOURCE_NODE_ID, NO_COLUMN, NO_HEADING, NO_TOKEN, NO_TWIN,
    PORTAL_ENTERING, PROFILE_SLOTS, PackageCounts, PackageFile, PackageFormat, PackageLayout,
    PackageParams, PackageWriter, REQUEST_GRID_SPACING_TICKS, RegionInfo, RoutingPackageError,
    RoutingPackageMetadata, SHAPE_START_STRIDE, Section, WAY_ID_WIDE, e7_from_fixed_xyz,
    edge_access_word, edge_id_span_limit, encode_shape, fixed_xyz, format_2_profile_bit,
    format_3_slot_profiles, is_exact_e7, profile_slot, reverse_heading, split_source_node_id,
    to_e7, unit_xyz, xyz_from_fixed,
};
use wayfarer_package::format::{junction, road_type_rank};
use wayfarer_package::request::derived_opposing;
use wayfarer_package::sar::{SarPackageInfo, edge_sar_bits};
use wayfarer_package::search_arcs;
use wayfarer_package::turn_cost::{TurnGraph, sorted_token_sets_intersect, turn_floors};

#[derive(Debug, Clone)]
pub struct PackageBuildOptions {
    /// Profiles that receive a cost/duration column. `Default` always shares
    /// the `Wheeled` column because both use the same costing policy.
    pub profiles: Vec<MobilityProfile>,
    /// Store the CCH elimination order (`Section::CchRank`), from which the
    /// engine builds its potentials (the default). Without it searches
    /// bound with the straight line alone (tests and benchmarks).
    pub cch_order: bool,
    /// The package format to write: format 3 (the default,
    /// `docs/design/format-3.md`), or format 2 for engines older than 0.6.
    pub package_format: PackageFormat,
    /// The CCH potentials the package stores (format 3 with `cch_order`).
    /// `None`: the default, the search arcs of `wheeled` and `on_foot`, of
    /// those that have a column.
    pub stored_potentials: Option<StoredPotentials>,
    /// The turn metrics the package stores (format 3 with `cch_order`),
    /// appended to the written package. Default: none.
    pub stored_turn_metrics: StoredTurnMetrics,
    /// The package's time zone, a POSIX TZ rule (format 3 only): the local
    /// time of its conditional restrictions. `None`: UTC.
    pub time_zone: Option<String>,
    /// Write the cell directory (format 3 with `cch_order`;
    /// `docs/design/paged-package.md` section 4.2), the default. Derived
    /// data: a package without it routes the same.
    pub cell_directory: bool,
    /// Pack the edges' fields (format 3; `docs/design/packed-edges.md`), the
    /// default. A package with an array per field routes the same, and
    /// engines of 0.8 read it, but it is larger.
    pub packed_edges: bool,
    /// The optional attribute groups the attribute classes store (format 3
    /// only: format 2's records have no fields for them). None writes leg
    /// attribute revision 1, the bytes of a build without them.
    /// [`AttributeGroups::ELEVATION`] samples [`Self::terrain`] into
    /// `Section::SegmentElevation` (`elevation`).
    pub attribute_groups: AttributeGroups,
    /// The terrain file the `elevation` group samples.
    pub terrain: Option<std::path::PathBuf>,
    /// Cut the package as a container of a bundle (format 3 only): its
    /// nodes outside the container are stubs owned by the neighbour, and its
    /// portal edges are stored (`docs/design/format-3.md`, section 6).
    pub container: Option<ContainerOptions>,
    /// The hash of the clip polygon the input was cut to
    /// ([`wayfarer_package::clip::ClipPolygon::hash`]), recorded in the
    /// region info (format 3 only). `None`: not clipped.
    pub clip_hash: Option<[u8; 32]>,
}

impl Default for PackageBuildOptions {
    fn default() -> Self {
        Self {
            profiles: vec![MobilityProfile::Wheeled, MobilityProfile::OnFoot],
            cch_order: true,
            package_format: PackageFormat::V3,
            stored_potentials: None,
            stored_turn_metrics: StoredTurnMetrics::default(),
            time_zone: None,
            cell_directory: true,
            packed_edges: true,
            attribute_groups: AttributeGroups::NONE,
            terrain: None,
            container: None,
            clip_hash: None,
        }
    }
}

/// How a container compile cuts its package. The cut is applied to the
/// written package before it is moved into place.
#[derive(Debug, Clone)]
pub struct ContainerOptions {
    /// The halo the input was clipped with, in metres (recorded).
    pub halo_m: u32,
    pub rule: ContainerRule,
}

/// Where a container's border runs.
#[derive(Debug, Clone)]
pub enum ContainerRule {
    /// Container `container` of a container map
    /// ([`wayfarer_package::container_map::map_seam`]): any number of
    /// neighbours.
    Map {
        map: std::sync::Arc<wayfarer_package::container_map::ContainerMap>,
        container: u32,
    },
    /// The input holds the container and a halo around it, and the nodes
    /// beyond the container's border become stubs of the one neighbour
    /// ([`wayfarer_package::region::ContainerCut`]).
    Band {
        /// The container's nominal border, with cells at least `band_m`
        /// wide.
        boundary: std::sync::Arc<wayfarer_package::boundary::Boundary>,
        /// The band around the border in which the cut may run, in metres.
        band_m: u32,
        region_id: [u8; 16],
        bundle_id: [u8; 16],
        neighbour_id: [u8; 16],
        /// A package whose portal edges are the cut to keep (the
        /// neighbour's, or this container's previous version) instead of a
        /// new minimum cut.
        frozen_cut: Option<std::path::PathBuf>,
    },
}

/// What a container cut made ([`ContainerOptions`]).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase", default)]
pub struct ContainerReport {
    /// Nodes the container owns, and stubs (owned by its neighbours).
    pub owned_node_count: usize,
    pub stub_node_count: usize,
    /// The neighbours that own stubs at the end of a portal edge.
    pub neighbour_count: usize,
    /// Nodes within the band of the border, where the cut runs (a band
    /// cut).
    pub band_node_count: usize,
    /// The minimum cut's size in node pairs (0 for a frozen cut or a map).
    pub cut_pair_count: usize,
    /// With a map: nodes its exceptions name, and nodes beyond its grid's
    /// runs (owned by the nearest run).
    pub exception_node_count: usize,
    pub nearest_node_count: usize,
    /// Portal edges from a stub into the container, and out of it.
    pub portal_edges_entering: usize,
    pub portal_edges_leaving: usize,
    /// With a frozen cut: its portal edges this package holds no edge for,
    /// and this package's portal edges the frozen package doesn't hold.
    pub frozen_unresolved_count: usize,
    pub unmatched_portal_count: usize,
    /// The columns whose portal bounds the package stores (every column
    /// with search arcs), as a bitmask.
    pub portal_bound_columns: u32,
    pub cut_ms: u128,
    /// Building the search arcs and the portal bounds.
    pub portal_bounds_ms: u128,
}

/// The CCH potentials a package stores (`docs/design/stored-potentials.md`),
/// a set: the search arcs of the cost columns its items name, and the
/// topology. The engine reads a column's search arcs in place instead of
/// building them on a profile's first route. A profile without them, or a
/// request with costs of its own, customizes a metric on the topology, which
/// the engine builds then unless it is stored. They are derived data,
/// outside the dataset hash: a package routes the same with or without
/// them. Empty: none. Default: `[wheeled, on_foot]`, of those the package
/// has a column for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(transparent)]
pub struct StoredPotentials(pub Vec<StoredPotential>);

impl Default for StoredPotentials {
    fn default() -> Self {
        Self::profiles([MobilityProfile::Wheeled, MobilityProfile::OnFoot])
    }
}

impl StoredPotentials {
    /// None stored.
    pub fn none() -> Self {
        Self(Vec::new())
    }

    /// Every column's search arcs.
    pub fn all() -> Self {
        Self(vec![StoredPotential::Set(StoredPotentialSet::All)])
    }

    /// The search arcs of the columns `profiles` route on.
    pub fn profiles(profiles: impl IntoIterator<Item = MobilityProfile>) -> Self {
        Self(profiles.into_iter().map(StoredPotential::Profile).collect())
    }

    /// The default for a package with these columns: a profile without one
    /// is left out.
    fn default_for(profile_columns: &[u8; PROFILE_SLOTS]) -> Self {
        let mut stored = Self::default();
        stored.0.retain(|item| match item {
            StoredPotential::Profile(profile) => {
                profile_columns[profile_slot(*profile)] != NO_COLUMN
            }
            StoredPotential::Set(_) => true,
        });
        stored
    }

    /// What `options` stores for a package with these columns (see
    /// [`Self::columns`]).
    fn of(
        options: &PackageBuildOptions,
        profile_columns: &[u8; PROFILE_SLOTS],
        column_count: usize,
    ) -> Result<(u32, bool), RoutingPackageError> {
        match &options.stored_potentials {
            Some(stored) => stored.columns(profile_columns, column_count),
            None => Self::default_for(profile_columns).columns(profile_columns, column_count),
        }
    }

    /// The columns whose search arcs are stored, as a bitmask, and whether
    /// the topology is. A named profile must have a column.
    fn columns(
        &self,
        profile_columns: &[u8; PROFILE_SLOTS],
        column_count: usize,
    ) -> Result<(u32, bool), RoutingPackageError> {
        let (mut columns, mut topology) = (0u32, false);
        for item in &self.0 {
            match item {
                StoredPotential::Set(StoredPotentialSet::Topology) => topology = true,
                StoredPotential::Set(StoredPotentialSet::All) => {
                    columns |= (1u32 << column_count) - 1;
                }
                StoredPotential::Profile(profile) => {
                    let column = profile_columns[profile_slot(*profile)];
                    if column == NO_COLUMN {
                        let name = serde_json::to_value(profile).unwrap_or_default();
                        return Err(RoutingPackageError::Unsupported(format!(
                            "stored potentials for {} need its cost column \
                             (add it to the stored profiles)",
                            name.as_str().unwrap_or("the profile")
                        )));
                    }
                    columns |= 1u32 << column;
                }
            }
        }
        Ok((columns, topology))
    }
}

/// An item of [`StoredPotentials`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(untagged)]
pub enum StoredPotential {
    /// `"topology"`: the topology; `"all"`: every column's search arcs.
    Set(StoredPotentialSet),
    /// A profile (`"wheeled"`, `"on_foot"`, …): the search arcs of the column
    /// it routes on (`default` is `wheeled`'s).
    Profile(MobilityProfile),
}

/// See [`StoredPotential::Set`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum StoredPotentialSet {
    Topology,
    All,
}

/// The turn metrics a package stores (`docs/design/stored-turn-metrics.md`):
/// per profile named, the usable arcs of the customized turn CCH its
/// requests gain from ([`StoredTurnMetric::of`]): a vehicle's large matrices
/// are answered from it, and a walker's routes bounded by it. An engine
/// reads them in place; without them a host can have it build them
/// (`prepare_turn_potentials`), which takes several times their memory.
/// Derived data, outside the dataset hash: a package routes the same with or
/// without them. Default: none.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(transparent)]
pub struct StoredTurnMetrics(pub Vec<MobilityProfile>);

impl StoredTurnMetrics {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn metrics(&self) -> Vec<StoredTurnMetric> {
        self.0.iter().copied().map(StoredTurnMetric::of).collect()
    }
}

/// What the package build made: counts of what it stored and its timings.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase", default)]
pub struct PackageBuildReport {
    pub node_count: usize,
    pub edge_count: usize,
    pub shared_info_count: usize,
    pub simple_restriction_count: usize,
    pub complex_restriction_count: usize,
    pub skipped_restriction_count: usize,
    pub skipped_simple_missing_to_edge: usize,
    pub byte_len: usize,
    /// Whether the edges' fields are packed (`docs/design/packed-edges.md`):
    /// yes, unless they have too many classes or the request says otherwise.
    pub packed_edges: bool,
    pub heuristic_cost_per_m: Vec<(MobilityProfile, f64)>,
    /// Points across all stored shapes (one per shared info).
    pub shape_point_count: usize,
    /// Shapes with a point that is not an exact E7 value (stored exactly too).
    pub shape_inexact_count: usize,
    /// Shapes stored with explicit endpoints (they differ from the nodes').
    pub shape_explicit_count: usize,
    pub shape_byte_len: usize,
    /// Nodes whose position is not an exact E7 value (positions stored as f64).
    pub node_inexact_count: usize,
    /// Bytes of the request sections (`request.rs`).
    pub request_byte_len: usize,
    /// Edges whose opposing edge the adjacency rule does not reproduce.
    pub request_opposing_exception_count: usize,
    /// Edges without a twin (`Section::LoneInEdge`).
    #[serde(default)]
    pub lone_edge_count: usize,
    /// Edges whose mode mask or tier is stored as an exception.
    pub mode_mask_exception_count: usize,
    pub tier_exception_count: usize,
    /// Distinct (cost flags, cost classes, speeds) tuples of the shared infos.
    pub cost_tuple_count: usize,
    /// Shared infos whose way id does not fit `u32` (synthetic negative ids).
    pub way_id_wide_count: usize,
    /// Paths R5 `vehicle_on_paths` can open (physically drivable, no legal
    /// vehicle access), by width class: unknown, under 2.5 m, 2.5–3 m, 3 m
    /// or more.
    pub sar_path_edge_count_by_width: [usize; 4],
    /// Barrier nodes: with an effect in normal routing or a SAR class.
    pub barrier_node_count: usize,
    pub assemble_ms: u128,
    /// Computing the CCH order (nested dissection).
    pub cch_order_ms: u128,
    /// Building the stored CCH topology and customizing the stored metrics.
    pub stored_potentials_ms: u128,
    /// Bytes of the stored CCH sections.
    pub stored_potentials_byte_len: usize,
    /// Building and appending the stored turn metrics, and their bytes.
    #[serde(default)]
    pub stored_turn_metrics_ms: u128,
    #[serde(default)]
    pub stored_turn_metrics_byte_len: usize,
    pub request_ms: u128,
    pub total_ms: u128,
    /// The container cut, for a container compile.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container: Option<ContainerReport>,
    /// The `elevation` group, when it was asked for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elevation: Option<ElevationReport>,
}

/// What the `elevation` group stored.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase", default)]
pub struct ElevationReport {
    /// Bytes of `Section::SegmentElevation`.
    pub byte_len: usize,
    /// Shared infos with a sample outside the terrain (no elevation stored).
    pub unknown_count: usize,
    /// Climb summed over every shared info along its shape, in metres.
    pub total_climb_m: u64,
    /// Height samples taken (30 m steps and shape points).
    pub sample_count: u64,
    /// Terrain blocks the shapes touch (16 KiB of heights each in memory).
    pub terrain_block_count: usize,
    /// The terrain file's hash, in hex.
    pub terrain_hash: String,
    /// Wall time of reading the terrain and sampling, in milliseconds.
    pub ms: u128,
}

/// The package's shared infos as the elevation sampler reads them: shapes as
/// stored (E7), in package order.
struct PackageSegments<'s, F> {
    count: usize,
    nodes: &'s [(u32, u32)],
    info_of: &'s F,
}

impl<'g, F> elevation::Segments for PackageSegments<'_, F>
where
    F: Fn(u32) -> wayfarer_road_graph::SharedInfoRef<'g> + Sync,
{
    fn count(&self) -> usize {
        self.count
    }

    fn facts(&self, shared: usize) -> elevation::SegmentFacts {
        let info = (self.info_of)(shared as u32);
        elevation::SegmentFacts {
            way: info.osm_way_id,
            nodes: self.nodes[shared],
            road_type: info.attrs.road_type,
            level: info.attrs.is_bridge || info.attrs.is_tunnel || info.attrs.is_ferry,
        }
    }

    fn shape(&self, shared: usize, out: &mut Vec<(i32, i32)>) {
        out.clear();
        out.extend(
            (self.info_of)(shared as u32)
                .geometry
                .iter()
                .map(|(lat, lng)| (to_e7(lat), to_e7(lng))),
        );
    }
}

/// The road graph's normalized identity tokens (corridor turn discounts
/// compare names, refs and route refs by them). Token equality is exactly
/// the trimmed, ASCII-case-insensitive string equality the turn costing
/// applies, and tokens are numbered in the order they are first asked for.
#[derive(Default)]
struct TokenInterner {
    normalized: FxHashMap<String, u32>,
    /// The value looked up, normalized: a new string only for a new token.
    scratch: String,
}

impl TokenInterner {
    /// `value`'s token, or `None` for an absent or blank one.
    fn token(&mut self, value: Option<&str>) -> Option<u32> {
        let trimmed = value?.trim();
        if trimmed.is_empty() {
            return None;
        }
        self.scratch.clear();
        self.scratch.push_str(trimmed);
        self.scratch.make_ascii_lowercase();
        if let Some(token) = self.normalized.get(&self.scratch) {
            return Some(*token);
        }
        let token = u32::try_from(self.normalized.len()).expect("token table overflow");
        self.normalized.insert(self.scratch.clone(), token);
        Some(token)
    }
}

#[cfg(test)]
thread_local! {
    /// Tests: store node E7 positions even when they are derivable, to
    /// exercise both layouts.
    static STORE_DERIVABLE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn store_derivable() -> bool {
    #[cfg(test)]
    return STORE_DERIVABLE.with(std::cell::Cell::get);
    #[cfg(not(test))]
    false
}

/// The sub-phases of the package build before the CCH order, in order: each
/// reports its share of [`CompileStage::BuildPackage`] as it ends.
const BUILD_STEPS: [&str; 8] = [
    "nodes",
    "edge order",
    "edge fields",
    "costs",
    "restrictions",
    "shapes",
    "request sections",
    "adjacency, positions, heuristic",
];

/// No class of the package ([`per_class`]).
const NO_CLASS: u32 = request::NO_PACKAGE_CLASS;

/// The error a build returns when its job was cancelled; the caller reads the
/// job, not this error, to tell a cancel from a failure.
pub(crate) fn cancelled_error() -> RoutingPackageError {
    RoutingPackageError::Invalid("the build was cancelled".into())
}

/// Ends sub-phases: checks the job for a cancel, reports progress, and prints
/// timings with `WAYFARER_DEBUG` (feature `debug-env`).
struct PhaseClock<'j, 'a> {
    enabled: bool,
    last: Instant,
    job: &'j Job<'a>,
}

impl<'j, 'a> PhaseClock<'j, 'a> {
    fn new(job: &'j Job<'a>) -> Self {
        Self {
            enabled: trace(),
            last: Instant::now(),
            job,
        }
    }

    fn lap(&mut self, phase: &str) -> Result<(), RoutingPackageError> {
        if let Some(step) = BUILD_STEPS.iter().position(|step| *step == phase) {
            self.job.report(
                CompileStage::BuildPackage,
                Some((step + 1) as f64 / BUILD_STEPS.len() as f64),
                0,
                format!("Built {phase}"),
            );
        }
        if self.job.cancelled() {
            return Err(cancelled_error());
        }
        self.time(phase);
        Ok(())
    }

    /// Ends a sub-phase without checking for a cancel (once the package is
    /// in place, a cancel is too late).
    fn time(&mut self, phase: &str) {
        if self.enabled {
            eprintln!(
                "package build: {phase} {:.0} ms",
                self.last.elapsed().as_secs_f64() * 1e3
            );
        }
        if let Some(hook) = PACKAGE_BUILD_CHECKPOINT.get() {
            hook(phase);
        }
        self.last = Instant::now();
    }
}

/// Runs `build` with a job that is never cancelled and reports nowhere.
fn without_job<T>(build: impl FnOnce(&Job<'_>) -> T) -> T {
    let never = || false;
    let mut ignore = |_: &crate::job::Report| {};
    build(&Job::new(&never, &mut ignore))
}

/// Profiles whose mode mask overlaps an edge's or a restriction's (none for
/// zero: a restriction that binds no routed mode binds no profile), in
/// build bits ([`wayfarer_package::format::format_2_profile_bit`]).
fn profile_bits(mobility_mode_mask: u32) -> u8 {
    KNOWN_PROFILES.iter().fold(0u8, |bits, profile| {
        if mobility_mode_mask & profile.mobility_mode_mask() != 0 {
            bits | (1 << profile_slot(*profile))
        } else {
            bits
        }
    })
}

/// The mobility modes of the profiles with `build_bits`: the base modes
/// every package has, and the bicycle and truck modes when their profiles
/// have a slot.
fn profile_mode_mask(build_bits: u8) -> u32 {
    let mut mask = wayfarer_package::MobilityMode::BASE;
    for profile in [MobilityProfile::Bicycle, MobilityProfile::Truck] {
        if build_bits & format_2_profile_bit(profile) != 0 {
            mask |= profile.mobility_mode_mask();
        }
    }
    mask
}

/// Keeps only the `written` mobility modes in the metadata's mode masks, so
/// that a package without the bicycle or truck slot records the modes it
/// routes, as it did before those profiles: the mode union and the edge
/// access-mask tally, whose pairs that then coincide are merged.
fn mask_metadata_modes(
    metadata: &mut RoutingPackageMetadata<RoadGraphQualityManifest>,
    written: u32,
) {
    metadata.mode_mask_union &= written;
    let report = &mut metadata.quality.builder_report;
    let mut merged: Vec<RoadGraphAccessMaskCount> = Vec::new();
    for entry in &report.access_mask_distribution {
        let mobility_mode_mask = entry.mobility_mode_mask & written;
        match merged.iter_mut().find(|merged| {
            (merged.osm_mode_mask, merged.mobility_mode_mask)
                == (entry.osm_mode_mask, mobility_mode_mask)
        }) {
            Some(merged) => merged.count += entry.count,
            None => merged.push(RoadGraphAccessMaskCount {
                mobility_mode_mask,
                ..entry.clone()
            }),
        }
    }
    merged.sort_by_key(|entry| {
        (
            entry.mobility_mode_mask,
            entry.osm_mode_mask,
            std::cmp::Reverse(entry.count),
        )
    });
    report.access_mask_distribution = merged;
}

/// The profile's name in requests and attribute groups.
#[allow(deprecated)]
fn profile_name(profile: MobilityProfile) -> &'static str {
    match profile {
        MobilityProfile::Default => "default",
        MobilityProfile::Wheeled => "wheeled",
        MobilityProfile::Tracked => "tracked",
        MobilityProfile::Emergency => "emergency",
        MobilityProfile::OnFoot => "on_foot",
        MobilityProfile::Legged => "legged",
        MobilityProfile::Bicycle => "bicycle",
        MobilityProfile::Truck => "truck",
    }
}

fn restriction_mobility_mode_mask(restriction: &ResolvedEdgeRestriction) -> u32 {
    match restriction {
        ResolvedEdgeRestriction::Simple {
            mobility_mode_mask, ..
        }
        | ResolvedEdgeRestriction::Complex {
            mobility_mode_mask, ..
        } => *mobility_mode_mask,
    }
}

/// Road graph package metadata for `graph`: its manifest's schema, hash,
/// counts and quality when the caller has one, else the graph's own counts.
pub fn package_metadata(
    graph: &RoadGraph,
    manifest: Option<&RoadGraphPackageManifest>,
) -> RoutingPackageMetadata<RoadGraphQualityManifest> {
    let mode_mask_union = graph
        .graph
        .edge_weights()
        .fold(0, |mask, edge| mask | edge.mobility_mode_mask);
    match manifest {
        Some(manifest) => RoutingPackageMetadata {
            graph_id: graph.graph_id.clone(),
            country_code: graph.country_code.clone(),
            road_graph_schema_version: manifest.graph_schema_version,
            road_graph_blake3_hash_hex: manifest.blake3_hash_hex.clone(),
            node_count: manifest.node_count,
            directed_edge_count: manifest.directed_edge_count,
            shared_edge_info_count: manifest.shared_edge_info_count,
            mode_mask_union,
            quality: manifest.quality.clone(),
            costing_model_version: COSTING_MODEL_VERSION,
            sar: SarPackageInfo::default(),
            elevation: None,
        },
        None => RoutingPackageMetadata {
            graph_id: graph.graph_id.clone(),
            country_code: graph.country_code.clone(),
            road_graph_schema_version: wayfarer_road_graph::ROAD_GRAPH_SNAPSHOT_VERSION,
            road_graph_blake3_hash_hex: String::new(),
            node_count: graph.node_count(),
            directed_edge_count: graph.edge_count(),
            shared_edge_info_count: graph.shared_edge_infos.len(),
            mode_mask_union,
            quality: Default::default(),
            costing_model_version: COSTING_MODEL_VERSION,
            sar: SarPackageInfo::default(),
            elevation: None,
        },
    }
}

/// Format 2's CCH order of the package's node graph, as each node's rank
/// (empty without `options.cch_order`).
fn order_ranks(
    options: &PackageBuildOptions,
    first_out: &[u32],
    edge_target: &[u32],
    node_xyz: &[i32],
    job: &Job<'_>,
) -> Result<Vec<u32>, RoutingPackageError> {
    if !options.cch_order {
        return Ok(Vec::new());
    }
    let graph = wayfarer_package::cch_order::NodeGraph::new(first_out, edge_target);
    // A cancel stops the order between its big cells.
    let (order, _) =
        wayfarer_package::cch_order::elimination_order_until(&graph, node_xyz, &|| job.cancelled())
            .ok_or_else(cancelled_error)?;
    Ok(wayfarer_package::cch_order::ranks(&order))
}

/// The cell-major CCH order of a graph in the package's order `package`:
/// rank → node over the nodes edges use, and its dissection tree. It is the
/// order format 2 stores, with the nodes of degree ≤ 2 moved into their
/// cells, computed on the same node graph and positions.
fn cell_major_order(
    package: &order::PackageOrder,
    job: &Job<'_>,
) -> Result<(Vec<u32>, Vec<CellTreeEntry>), RoutingPackageError> {
    let node_graph =
        wayfarer_package::cch_order::NodeGraph::new(&package.first_out, &package.edge_target);
    let (order, tree, _) = wayfarer_package::cch_order::cell_major_order_until(
        &node_graph,
        &package.node_xyz,
        &|| job.cancelled(),
    )
    .ok_or_else(cancelled_error)?;
    job.check().map_err(|_| cancelled_error())?;
    Ok((order, tree))
}

/// Builds the package sections of `graph`.
pub fn build_package(
    graph: &RoadGraph,
    metadata: &RoutingPackageMetadata<RoadGraphQualityManifest>,
    options: &PackageBuildOptions,
) -> Result<(PackageWriter, PackageBuildReport), RoutingPackageError> {
    without_job(|job| {
        build_package_from(GraphSource::Borrowed(graph), metadata, options, job, None)
    })
}

/// Whether a package with `options` numbers its nodes by CCH rank: the build
/// then gives the graph its ids itself, and [`renumber_in_package_order`]
/// before it would only move the graph once more.
pub(crate) fn numbers_nodes_by_rank(options: &PackageBuildOptions) -> bool {
    options.package_format == PackageFormat::V3 && options.cch_order
}

/// Whether an E7 value is one [`is_exact_e7`] takes: `from_e7` of it then is
/// exact.
fn is_e7(value: i32) -> bool {
    (-2_000_000_000..=2_000_000_000).contains(&value)
}

/// What the package derives from an attribute class of the graph alone.
struct ClassFacts {
    legal_reason: u8,
    road_rank: u8,
    is_link: bool,
    is_conditional: bool,
    cost_flags: EdgeCostFlags,
    cost_classes: EdgeCostClasses,
    /// [`edge_sar_bits`] by direction ([`direction_index`]), without and
    /// with legal access for vehicles.
    sar_bits: [[u8; 2]; 2],
}

impl ClassFacts {
    fn new(attrs: &SharedEdgeInfo) -> Self {
        let sar_bits = |direction| {
            [0, MobilityMode::WHEELED].map(|modes| edge_sar_bits(attrs, direction, modes))
        };
        Self {
            legal_reason: attrs.legal_reason,
            road_rank: road_type_rank(attrs.road_type),
            is_link: attrs.is_link,
            is_conditional: !attrs.conditional_restrictions.is_empty(),
            cost_flags: EdgeCostFlags::from_shared_info(attrs),
            cost_classes: EdgeCostClasses::from_shared_info(attrs),
            sar_bits: [
                sar_bits(TraversalDirection::Forward),
                sar_bits(TraversalDirection::Backward),
            ],
        }
    }

    /// [`edge_sar_bits`] of an edge of the class.
    fn sar_bits(&self, direction: TraversalDirection, mobility_mode_mask: u32) -> u8 {
        let legal = mobility_mode_mask & MobilityMode::WHEELED != 0;
        self.sar_bits[direction_index(direction)][usize::from(legal)]
    }
}

fn direction_index(direction: TraversalDirection) -> usize {
    usize::from(direction == TraversalDirection::Backward)
}

/// Each edge's opposing edge as `wayfarer_road_graph::opposing_edge_indices`
/// pairs them (over the same shared info and segment, the other way; the last
/// edge of a repeated one; `u32::MAX` for none), with `edge_shared` giving
/// each edge's shared info as an index below `shared_count`: grouped by it
/// instead of sorted.
fn opposing_edges(network: &RoadNetwork, edge_shared: &[u32], shared_count: usize) -> Vec<u32> {
    let mut first = vec![0u32; shared_count + 1];
    for shared in edge_shared {
        first[*shared as usize + 1] += 1;
    }
    for shared in 0..shared_count {
        first[shared + 1] += first[shared];
    }
    let mut fill = first.clone();
    let mut by_shared = vec![0u32; edge_shared.len()];
    for (edge, shared) in edge_shared.iter().enumerate() {
        let slot = &mut fill[*shared as usize];
        by_shared[*slot as usize] = edge as u32;
        *slot += 1;
    }
    drop(fill);
    let key = |edge: usize| {
        (
            network.edge_segment_index(edge),
            network.edge_traversal_direction(edge),
        )
    };
    edge_shared
        .par_iter()
        .enumerate()
        .map(|(edge, shared)| {
            let group = first[*shared as usize] as usize..first[*shared as usize + 1] as usize;
            let (segment, direction) = key(edge);
            by_shared[group]
                .iter()
                .rev()
                .copied()
                .find(|other| {
                    let (other_segment, other_direction) = key(*other as usize);
                    other_segment == segment && other_direction != direction
                })
                .unwrap_or(u32::MAX)
        })
        .collect()
}

/// The road graph a package is built from: borrowed (and copied), or owned,
/// so that the build can reorder it and free each column once the sections
/// derived from it are built.
enum GraphSource<'a> {
    Borrowed(&'a RoadGraph),
    Owned(Box<RoadGraph>),
}

/// Builds the sections of `source`'s graph. With a `spill` file each section
/// goes there as soon as it is built and nothing later reads it (see
/// [`PackageWriter::spilling`]); the build computes the sections in an order
/// that frees most of them before the request sections (the build's peak)
/// and the CCH order.
#[allow(deprecated)]
fn build_package_from(
    source: GraphSource<'_>,
    metadata: &RoutingPackageMetadata<RoadGraphQualityManifest>,
    options: &PackageBuildOptions,
    job: &Job<'_>,
    spill: Option<std::fs::File>,
) -> Result<(PackageWriter, PackageBuildReport), RoutingPackageError> {
    // The graph is reordered into the package's order and its columns are
    // freed as the sections built from them are put; a borrowed graph is
    // copied first.
    let mut graph = match source {
        GraphSource::Borrowed(graph) => Box::new(graph.clone()),
        GraphSource::Owned(graph) => graph,
    };
    let mut writer = match spill {
        Some(file) => PackageWriter::spilling(file),
        None => PackageWriter::in_memory(),
    }
    .with_format(options.package_format);
    let implied_ids = options.package_format == PackageFormat::V3;
    // The bicycle and truck profiles get a slot with their attribute groups
    // (format 3), so a build without them writes the bytes it wrote before
    // those profiles existed.
    let slot_profiles = format_3_slot_profiles(
        implied_ids && options.attribute_groups.contains(AttributeGroups::BICYCLE),
        implied_ids && options.attribute_groups.contains(AttributeGroups::TRUCK),
    );
    let profile_bits_written = slot_profiles
        .iter()
        .fold(FORMAT_2_PROFILE_BITS, |bits, profile| {
            bits | format_2_profile_bit(*profile)
        });
    for profile in &options.profiles {
        if format_2_profile_bit(*profile) & profile_bits_written == 0 {
            return Err(RoutingPackageError::Unsupported(format!(
                "the {} profile needs the {} attribute group (format 3)",
                profile_name(*profile),
                profile_name(*profile)
            )));
        }
    }
    // The engine derives bicycle and truck costs with grades on a package
    // with elevation; a stored column, costed before the heights are
    // sampled, would not match them. The on-foot column would not either,
    // but the engine reads it as a lower bound: slopes only slow a walker.
    if options
        .attribute_groups
        .contains(AttributeGroups::ELEVATION)
        && let Some(profile) = options
            .profiles
            .iter()
            .find(|profile| matches!(profile, MobilityProfile::Bicycle | MobilityProfile::Truck))
    {
        return Err(RoutingPackageError::Unsupported(format!(
            "the {} profile can't store a column in a package with elevation (its costs \
             read grades): leave it out of the stored profiles",
            profile_name(*profile)
        )));
    }
    writer.set_slot_profiles(slot_profiles);
    let mut metadata = metadata.clone();
    mask_metadata_modes(&mut metadata, profile_mode_mask(profile_bits_written));
    let metadata = &metadata;
    writer.put_metadata(metadata);
    let started = Instant::now();
    job.report(
        CompileStage::BuildPackage,
        Some(0.0),
        0,
        "Costing edges and building the package sections",
    );
    let mut clock = PhaseClock::new(job);
    let mut report = PackageBuildReport::default();

    // Format 3 implies the ids from the graph's order, so the graph is
    // renumbered here (its node, edge and shared-info ids change): by rank,
    // below, or into the package's order when it stores no CCH order.
    let nodes_by_rank = numbers_nodes_by_rank(options);
    if implied_ids && !nodes_by_rank && !order::has_package_order_ids(&graph) {
        order::renumber_in_package_order(&mut graph)?;
    }
    // What the package doesn't read goes before the graph is reordered, so
    // that it isn't reordered with it.
    graph.graph.release_node_columns(&[
        NodeColumn::EdgeCounts,
        NodeColumn::Junction,
        NodeColumn::RoundaboutEntryCount,
    ]);
    graph
        .graph
        .release_edge_columns(&[EdgeColumn::BaseCost, EdgeColumn::OsmModeMasks]);
    // Format 3 numbers nodes by CCH rank (`docs/design/format-3.md`, section
    // 8): the cell-major order of the graph in package order, then the graph
    // renumbered by it, so that every dissection cell is one range of node
    // ids, edges, shared infos and shapes. It runs first, so it reports as
    // the start of the build; the CCH order stage then has nothing left.
    let (cell_tree, ranked_node_xyz) = if nodes_by_rank {
        job.report(
            CompileStage::BuildPackage,
            Some(0.0),
            0,
            "Ordering nodes for CCH potentials",
        );
        let order_started = Instant::now();
        let package = order::PackageOrder::of(&graph)?;
        let (order, tree) = cell_major_order(&package, job)?;
        let node_xyz = order::renumber_by_rank(&mut graph, package, &order)?;
        drop(order);
        report.cch_order_ms = order_started.elapsed().as_millis();
        job.report(
            CompileStage::BuildPackage,
            Some(0.0),
            0,
            "Ordered nodes for CCH potentials",
        );
        clock.lap("cch order")?;
        (tree, node_xyz)
    } else {
        (Vec::new(), Vec::new())
    };

    // Columns: one per distinct costing policy requested.
    let mut column_profiles = Vec::<MobilityProfile>::new();
    let mut profile_columns = [NO_COLUMN; PROFILE_SLOTS];
    for profile in &options.profiles {
        let canonical = match profile {
            MobilityProfile::Default => MobilityProfile::Wheeled,
            other => *other,
        };
        if !column_profiles.contains(&canonical) {
            column_profiles.push(canonical);
        }
    }
    for (column, profile) in column_profiles.iter().enumerate() {
        profile_columns[profile_slot(*profile)] = column as u8;
        if *profile == MobilityProfile::Wheeled {
            profile_columns[profile_slot(MobilityProfile::Default)] = column as u8;
        }
    }

    let RoadGraph {
        graph: mut network,
        shared_edge_infos: shared_infos,
        resolved_restrictions,
        ..
    } = *graph;
    let raw_edge_count = network.edge_count();
    let raw_node_count = network.node_count();
    if raw_edge_count == 0 {
        return Err(RoutingPackageError::Unsupported(
            "the graph has no edges".into(),
        ));
    }
    if raw_edge_count >= u32::MAX as usize || raw_node_count >= u32::MAX as usize {
        return Err(RoutingPackageError::Unsupported(
            "the graph exceeds u32 indexing".into(),
        ));
    }
    // Shared infos by id (the last of a duplicated id wins, as in the road
    // graph's own index). Every edge must resolve its shared info.
    let shared_by_id = SharedInfoIndex::new(&shared_infos);
    let edge_shared_raw = (0..raw_edge_count)
        .into_par_iter()
        .map(|raw_edge| {
            shared_by_id
                .get(network.edge_shared_info_id(raw_edge))
                .map(|index| index as u32)
        })
        .collect::<Option<Vec<u32>>>()
        .ok_or_else(|| {
            RoutingPackageError::Unsupported("an edge's shared edge info is missing".into())
        })?;
    drop(shared_by_id);
    // Correlation pairs opposing edges by (shared info, segment, direction),
    // the last edge of a key winning: found in the graph's own edge order,
    // before the edges are reordered.
    let correlation_raw = opposing_edges(&network, &edge_shared_raw, shared_infos.len());
    // Each component's node count over the whole graph, edgeless nodes too.
    let mut component_sizes = FxHashMap::<u32, usize>::default();
    for node in 0..raw_node_count {
        if let Some(component) = network.node_component_id(node) {
            *component_sizes.entry(component).or_default() += 1;
        }
    }
    // Not read by the package. Format 3 keeps the OSM node ids, written in
    // package order below.
    if !implied_ids {
        network.release_node_columns(&[NodeColumn::SourceNodeId]);
    }
    network.release_edge_columns(&[EdgeColumn::SegmentIndex]);

    // Nodes: the endpoints of edges, ordered along a Hilbert curve over the world
    // lattice (see `package_node_key`), then by node id: after
    // `renumber_in_package_order`, the order the ids already follow.
    let mut node_used = vec![false; raw_node_count];
    for (source, target) in network.sources().iter().zip(network.targets()) {
        node_used[*source as usize] = true;
        node_used[*target as usize] = true;
    }
    let mut nodes = (0..raw_node_count as u32)
        .filter(|raw| node_used[*raw as usize])
        .collect::<Vec<_>>();
    drop(node_used);
    if nodes_by_rank {
        // Node ids are ranks, and the graph was just renumbered by them.
        let id = |raw: &u32| (network.node_id(*raw as usize), *raw);
        if !nodes.is_sorted_by_key(id) {
            nodes.par_sort_by_cached_key(id);
        }
    } else {
        nodes.par_sort_by_cached_key(|raw| {
            let (lat, lng) = network.node_lat_lng(*raw as usize);
            (
                package_node_key(lat, lng, None),
                network.node_id(*raw as usize),
                *raw,
            )
        });
    }
    let node_count = nodes.len();

    // Edges: grouped by compact source node, ordered by edge id within a node
    // (the adjacency order of the road graph's index, which keeps
    // tie-breaking comparable). Edge ids are unique (checked below), so the
    // order is total.
    let raw_node_to_compact = {
        let mut compact = vec![u32::MAX; raw_node_count];
        for (index, raw) in nodes.iter().enumerate() {
            compact[*raw as usize] = index as u32;
        }
        compact
    };
    // The graph in package order: node `i` and edge `i` are compact node and
    // edge `i` from here on. A graph renumbered in that order (every format-3
    // build) already is.
    let edge_key = |raw: usize| {
        (
            raw_node_to_compact[network.sources()[raw] as usize],
            network.edge_id(raw),
        )
    };
    let edges_in_order = (1..raw_edge_count)
        .into_par_iter()
        .all(|raw| edge_key(raw - 1) <= edge_key(raw));
    let (edge_shared_raw, correlation_opposing) = if edges_in_order {
        (edge_shared_raw, correlation_raw)
    } else {
        let mut edge_raw = (0..raw_edge_count as u32).collect::<Vec<_>>();
        edge_raw.par_sort_unstable_by_key(|&raw| (edge_key(raw as usize), raw));
        let shared = edge_raw
            .par_iter()
            .map(|raw| edge_shared_raw[*raw as usize])
            .collect::<Vec<_>>();
        let mut compact_of_raw = vec![0u32; raw_edge_count];
        for (compact, raw) in edge_raw.iter().enumerate() {
            compact_of_raw[*raw as usize] = compact as u32;
        }
        let opposing = edge_raw
            .par_iter()
            .map(|raw| match correlation_raw[*raw as usize] {
                u32::MAX => u32::MAX,
                opposing => compact_of_raw[opposing as usize],
            })
            .collect::<Vec<_>>();
        drop(compact_of_raw);
        network.permute_edges(&edge_raw);
        (shared, opposing)
    };
    drop(raw_node_to_compact);
    if nodes.len() != raw_node_count || !nodes.is_sorted() {
        network.permute_nodes(&nodes);
    }
    drop(nodes);
    if implied_ids {
        // Format 3: every node's OSM node id, low 32 and high 16 bits.
        let (low, high) = (0..node_count)
            .map(|node| split_source_node_id(network.node_source_node_id(node)))
            .collect::<Result<(Vec<u32>, Vec<u16>), i64>>()
            .map_err(|id| {
                RoutingPackageError::Unsupported(format!(
                    "OSM node id {id} is outside what format 3 stores (0 to {MAX_SOURCE_NODE_ID})"
                ))
            })?;
        network.release_node_columns(&[NodeColumn::SourceNodeId]);
        writer.put(Section::NodeSourceIdLow, low);
        writer.put(Section::NodeSourceIdHigh, high);
    }
    let edge_count = network.edge_count();
    let edge_source = network.take_sources();
    let edge_target = network.take_targets();

    // Barrier nodes: compact nodes whose barrier affects some profile
    // (`BarrierAccess`) or vehicles under SAR `barriers` (a class).
    let mut barrier_node = Vec::new();
    let mut barrier_class = Vec::new();
    let mut barrier_access = Vec::new();
    for compact in 0..node_count {
        let (class, access) = network.node_barrier(compact);
        // Only the bits of the profiles the package has a slot for.
        let written = u16::from(profile_bits_written) * 0x0101;
        let access = access & written;
        if class != 0 || access != 0 {
            barrier_node.push(compact as u32);
            barrier_class.push(class);
            barrier_access.push(access);
        }
    }
    network.release_node_columns(&[NodeColumn::Barrier]);
    report.barrier_node_count = barrier_node.len();
    writer.put(Section::BarrierClass, barrier_class);
    writer.put_barrier_access(barrier_access);
    clock.lap("nodes")?;

    // Edge ids: a dense lookup from (id - base) to the compact edge.
    let edge_id_base = (0..edge_count)
        .map(|edge| network.edge_id(edge))
        .min()
        .unwrap_or(0);
    let edge_id_span = (0..edge_count)
        .map(|edge| network.edge_id(edge) - edge_id_base)
        .max()
        .map_or(0, |span| span as usize + 1);
    if edge_id_span > edge_id_span_limit(edge_count) {
        return Err(RoutingPackageError::Unsupported(format!(
            "edge ids span {edge_id_span} values for {edge_count} edges"
        )));
    }
    let mut edge_id_lookup = vec![u32::MAX; edge_id_span];
    for edge in 0..edge_count {
        let id = network.edge_id(edge);
        let slot = &mut edge_id_lookup[(id - edge_id_base) as usize];
        if *slot != u32::MAX {
            return Err(RoutingPackageError::Unsupported(format!(
                "edge id {id} is not unique"
            )));
        }
        *slot = edge as u32;
    }
    clock.lap("edge order")?;

    // Shared infos used by some edge, in shared-info id order, so a shared
    // info's id follows from its index (see `request::shared_info_id`).
    let mut shared_used = vec![false; shared_infos.len()];
    for raw in &edge_shared_raw {
        shared_used[*raw as usize] = true;
    }
    let mut shared_raw = (0..shared_infos.len() as u32)
        .filter(|raw| shared_used[*raw as usize])
        .collect::<Vec<_>>();
    drop(shared_used);
    shared_raw.sort_unstable_by_key(|raw| shared_infos.at(*raw as usize).shared_edge_info_id);
    let mut shared_compact_by_raw = vec![u32::MAX; shared_infos.len()];
    for (shared, raw) in shared_raw.iter().enumerate() {
        shared_compact_by_raw[*raw as usize] = shared as u32;
    }
    // The shape of a shared info runs between the nodes of its first edge
    // (in compact order); its endpoints are implicit when every edge using
    // it agrees on those nodes' positions.
    const NO_NODES: (u32, u32) = (u32::MAX, u32::MAX);
    let mut si_nodes = vec![NO_NODES; shared_raw.len()];
    let mut si_consistent = vec![true; shared_raw.len()];
    let mut edge_shared_info = Vec::with_capacity(edge_count);
    let node_e7_of = |network: &RoadNetwork, compact: u32| {
        let (lat, lng) = network.node_lat_lng(compact as usize);
        (to_e7(lat), to_e7(lng))
    };
    for edge in 0..edge_count {
        let shared = shared_compact_by_raw[edge_shared_raw[edge] as usize];
        let backward = network.edge_traversal_direction(edge) == TraversalDirection::Backward;
        let shape_nodes = if backward {
            (edge_target[edge], edge_source[edge])
        } else {
            (edge_source[edge], edge_target[edge])
        };
        let first = &mut si_nodes[shared as usize];
        if *first == NO_NODES {
            *first = shape_nodes;
        }
        let (from, to) = *first;
        if *first == shape_nodes {
            // As for nearly every edge: no position to compare.
        } else if node_e7_of(&network, from) != node_e7_of(&network, shape_nodes.0)
            || node_e7_of(&network, to) != node_e7_of(&network, shape_nodes.1)
        {
            si_consistent[shared as usize] = false;
        }
        edge_shared_info.push(shared);
    }
    drop(shared_compact_by_raw);
    drop(edge_shared_raw);
    let shared_count = shared_raw.len();
    let info_of = |shared: u32| shared_infos.at(shared_raw[shared as usize] as usize);
    // A shared info's attributes are those of its class, and a region has a
    // class for every twenty shared infos or so: what follows from the
    // attributes alone is worked out once a class.
    let graph_classes = shared_infos.classes();
    let shared_graph_class = shared_raw
        .iter()
        .map(|raw| shared_infos.edges()[*raw as usize].class)
        .collect::<Vec<_>>();
    let class_facts = (0..graph_classes.len() as u32)
        .into_par_iter()
        .map(|class| ClassFacts::new(graph_classes.get(class)))
        .collect::<Vec<_>>();
    let facts_of = |shared: u32| &class_facts[shared_graph_class[shared as usize] as usize];

    // Per-edge fields.
    let edge_length = network.take_distances();
    let heading_start = (0..edge_count)
        .into_par_iter()
        .map(|edge| network.edge_start_heading_deg(edge).unwrap_or(NO_HEADING))
        .collect::<Vec<_>>();
    let heading_end = (0..edge_count)
        .into_par_iter()
        .map(|edge| network.edge_end_heading_deg(edge).unwrap_or(NO_HEADING))
        .collect::<Vec<_>>();
    network.release_edge_columns(&[EdgeColumn::Headings]);
    // Profile bits (legal access), plus the SAR bits: physically drivable,
    // and against a vehicle one-way (`wayfarer_package::sar`).
    let edge_profile_access = edge_shared_info
        .par_iter()
        .enumerate()
        .map(|(edge, shared)| {
            let mobility_mode_mask = network.edge_mobility_mode_mask(edge);
            edge_access_word(
                profile_bits(mobility_mode_mask) & profile_bits_written,
                facts_of(*shared)
                    .sar_bits(network.edge_traversal_direction(edge), mobility_mode_mask),
            )
        })
        .collect::<Vec<_>>();
    writer.put(
        Section::SharedInfoLegalReason,
        (0..shared_count as u32)
            .map(|shared| facts_of(shared).legal_reason)
            .collect::<Vec<u8>>(),
    );
    writer.put(
        Section::EdgeJunction,
        (0..edge_count)
            .into_par_iter()
            .map(|edge| {
                junction::encode(
                    network.edge_end_control(edge),
                    network.edge_end_minor_approach(edge),
                )
            })
            .collect::<Vec<u8>>(),
    );
    writer.put(
        Section::EdgeRoadRank,
        edge_shared_info
            .par_iter()
            .map(|shared| facts_of(*shared).road_rank)
            .collect::<Vec<_>>(),
    );
    // Inferred speed + 1, 0 for none.
    let edge_inferred_speed = (0..edge_count)
        .into_par_iter()
        .map(|edge| match network.edge_inferred_speed_kph(edge) {
            None => Ok(0),
            Some(speed) => speed.checked_add(1).ok_or_else(|| {
                RoutingPackageError::Unsupported(format!("inferred speed {speed} is out of range"))
            }),
        })
        .collect::<Result<Vec<u16>, _>>()?;
    writer.put(Section::EdgeInferredSpeed, edge_inferred_speed);
    let mut edge_flags = edge_shared_info
        .par_iter()
        .enumerate()
        .map(|(edge, shared)| {
            let mut flags = if facts_of(*shared).is_link {
                EDGE_FLAG_LINK
            } else {
                0
            };
            if network.edge_traversal_direction(edge) == TraversalDirection::Backward {
                flags |= EDGE_FLAG_SHAPE_REVERSED;
            }
            flags
        })
        .collect::<Vec<_>>();
    let mut has_barrier = vec![false; node_count];
    for node in &barrier_node {
        has_barrier[*node as usize] = true;
    }
    for (flags, target) in edge_flags.iter_mut().zip(&edge_target) {
        if has_barrier[*target as usize] {
            *flags |= EDGE_FLAG_BARRIER_AT_TARGET;
        }
    }
    drop(has_barrier);
    writer.put(Section::BarrierNode, barrier_node);

    // Costing attributes (derived columns read these): a table of the
    // distinct (flags, classes, speeds) tuples in order of first use, and each
    // shared info's row of it.
    // Format 2 indexes the tuples with a u16, format 3 with a u32.
    let max_tuples = match options.package_format {
        PackageFormat::V2 => MAX_COST_TUPLES,
        PackageFormat::V3 => MAX_COST_TUPLES_3,
    };
    let mut tuple_rows = FxHashMap::<(u8, u32, [u32; 3]), u32>::default();
    let (mut si_cost_flags, mut si_cost_classes, mut si_speeds) =
        (Vec::new(), Vec::new(), Vec::new());
    let mut si_cost_tuple = Vec::with_capacity(shared_count);
    const NO_ROW: u32 = u32::MAX;
    let mut class_tuple = vec![NO_ROW; class_facts.len()];
    for class in &shared_graph_class {
        let row = &mut class_tuple[*class as usize];
        if *row == NO_ROW {
            let info = graph_classes.get(*class);
            let facts = &class_facts[*class as usize];
            let (flags, classes) = (facts.cost_flags.0, facts.cost_classes.pack());
            let speeds = [
                info.maxspeed_kph,
                info.free_flow_speed_kph,
                info.constrained_speed_kph,
            ]
            .map(|speed| speed.unwrap_or(f32::NAN));
            let key = (flags, classes, speeds.map(f32::to_bits));
            let next = si_cost_flags.len();
            *row = match tuple_rows.get(&key) {
                Some(row) => *row,
                None => {
                    if next >= max_tuples {
                        return Err(RoutingPackageError::Unsupported(format!(
                            "more than {max_tuples} distinct costing tuples"
                        )));
                    }
                    si_cost_flags.push(flags);
                    si_cost_classes.push(classes);
                    si_speeds.extend_from_slice(&speeds);
                    tuple_rows.insert(key, next as u32);
                    next as u32
                }
            };
        }
        si_cost_tuple.push(*row);
    }
    drop(class_tuple);
    drop(tuple_rows);
    report.cost_tuple_count = si_cost_flags.len();
    writer.put(Section::SharedInfoCostFlags, si_cost_flags);
    writer.put(Section::SharedInfoCostClasses, si_cost_classes);
    writer.put(Section::SharedInfoSpeeds, si_speeds);
    writer.put_cost_tuples(si_cost_tuple)?;
    writer.put(
        Section::ConditionalEdges,
        (0..edge_count as u32)
            .filter(|edge| facts_of(edge_shared_info[*edge as usize]).is_conditional)
            .collect::<Vec<_>>(),
    );

    // Identity tokens per attribute class of the graph.
    // Numbered over the package's shared infos in order, so the numbers
    // follow from the package (not from every shared info the graph holds,
    // in the graph's build order).
    let mut class_used = vec![false; class_facts.len()];
    let class_count = class_facts.len();
    let mut interner = TokenInterner::default();
    let (mut class_ref, mut class_name) =
        (vec![NO_TOKEN; class_count], vec![NO_TOKEN; class_count]);
    let mut route_ref_tokens = vec![Vec::new(); class_count];
    for class in &shared_graph_class {
        let at = *class as usize;
        if std::mem::replace(&mut class_used[at], true) {
            continue;
        }
        let attrs = graph_classes.get(*class);
        class_ref[at] = interner
            .token(attrs.ref_name.as_deref())
            .unwrap_or(NO_TOKEN);
        class_name[at] = interner.token(attrs.name.as_deref()).unwrap_or(NO_TOKEN);
        let mut tokens = (attrs.route_refs.iter())
            .filter_map(|route_ref| interner.token(Some(route_ref)))
            .collect::<Vec<_>>();
        tokens.sort_unstable();
        tokens.dedup();
        route_ref_tokens[at] = tokens;
    }
    drop(interner);
    drop(class_used);
    let mut class_route_ref_start = vec![0u32];
    let mut class_route_ref_pool = Vec::new();
    for tokens in route_ref_tokens {
        class_route_ref_pool.extend(tokens);
        class_route_ref_start.push(class_route_ref_pool.len() as u32);
    }
    // Way ids: `u32`, and the others (synthetic negative ids) apart.
    let (mut si_way_wide_shared, mut si_way_wide) = (Vec::new(), Vec::new());
    let si_way = (0..shared_count as u32)
        .map(|shared| {
            let id = info_of(shared).osm_way_id;
            match u32::try_from(id) {
                Ok(narrow) if narrow != WAY_ID_WIDE => narrow,
                _ => {
                    si_way_wide_shared.push(shared);
                    si_way_wide.push(id);
                    WAY_ID_WIDE
                }
            }
        })
        .collect::<Vec<_>>();
    report.way_id_wide_count = si_way_wide.len();
    writer.put(Section::SharedInfoWay, si_way);
    writer.put(Section::SharedInfoWayWideShared, si_way_wide_shared);
    writer.put(Section::SharedInfoWayWide, si_way_wide);
    clock.lap("edge fields")?;

    // Costs and durations per column, from the road graph's records.
    let column_count = column_profiles.len();
    let costing = RouteCostingOptions::default();
    // What costing reads of an edge but its own length, access and speed
    // follows from its class and direction.
    let class_inputs = (0..class_facts.len() * 2)
        .into_par_iter()
        .map(|at| {
            let class = at / 2;
            let road_edge = RoadEdge {
                traversal_direction: [TraversalDirection::Forward, TraversalDirection::Backward]
                    [at % 2],
                ..RoadEdge::default()
            };
            EdgeCostInputs::from_parts(
                &road_edge,
                graph_classes.get(class as u32),
                class_facts[class].cost_classes,
            )
        })
        .collect::<Vec<_>>();
    // Edge `edge`'s cost and (unrounded) duration, with its elevation when given; `None`
    // where the profile may not use it.
    let cost_edge = |policy: &CostModel<'_>, edge: usize, elevation: Option<SegmentElevation>| {
        let class = shared_graph_class[edge_shared_info[edge] as usize] as usize;
        let direction = network.edge_traversal_direction(edge);
        let mobility_mode_mask = network.edge_mobility_mode_mask(edge);
        let inputs = EdgeCostInputs {
            edge_id: network.edge_id(edge),
            distance_m: edge_length[edge],
            mobility_mode_mask,
            inferred_speed_kph: network.edge_inferred_speed_kph(edge),
            sar_access: class_facts[class].sar_bits(direction, mobility_mode_mask),
            ..class_inputs[class * 2 + direction_index(direction)]
        }
        .with_elevation(elevation);
        match policy.edge_cost_inputs(&inputs, &NoOverrides) {
            EdgeCostDecision::Allowed(costed) => Some((costed.cost as f32, costed.duration_s)),
            _ => None,
        }
    };
    let mut edge_cost = vec![f32::INFINITY; edge_count * column_count];
    let mut edge_duration = vec![f32::INFINITY; edge_count * column_count];
    let mut edge_paces = Vec::with_capacity(column_count);
    for (column, profile) in column_profiles.iter().enumerate() {
        let policy = CostModel::new(*profile, &costing);
        let range = column * edge_count..(column + 1) * edge_count;
        let paces = edge_cost[range.clone()]
            .par_iter_mut()
            .zip(&mut edge_duration[range])
            .enumerate()
            .fold(Paces::default, |mut paces, (edge, (cost, duration))| {
                if let Some((costed, seconds)) = cost_edge(&policy, edge, None) {
                    (*cost, *duration) = (costed, seconds as f32);
                    paces.add(edge_length[edge], seconds);
                }
                paces
            })
            .reduce(Paces::default, Paces::merge);
        edge_paces.push(paces.into_vec());
    }
    let wheeled = 1u8 << profile_slot(MobilityProfile::Wheeled);
    for edge in 0..edge_count {
        let access = edge_profile_access[edge];
        let class = facts_of(edge_shared_info[edge]).cost_classes;
        if access as u8 & wheeled == 0
            && wayfarer_package::format::format_2_edge_access(access)
                & wayfarer_package::sar::ACCESS_VEHICLE_PHYSICAL
                != 0
            && class.path_class != wayfarer_package::sar::SarPathClass::None
        {
            report.sar_path_edge_count_by_width[class.width as usize] += 1;
        }
    }
    writer.put(Section::EdgeDuration, edge_duration);
    clock.lap("costs")?;

    // Restrictions, from the road graph's resolved restrictions.
    let edge_for_id = |edge_id: u64| -> Option<u32> {
        edge_id
            .checked_sub(edge_id_base)
            .and_then(|slot| edge_id_lookup.get(slot as usize))
            .copied()
            .filter(|edge| *edge != u32::MAX)
    };
    let mut simple_by_pair = BTreeMap::<(u64, u64), Vec<(i64, u32)>>::new();
    let mut complex_by_to = BTreeMap::<u64, Vec<(Vec<u64>, u32)>>::new();
    // A row that binds no profile of the package (a road graph resolved
    // before such restrictions were left out, or one that binds only the
    // bicycle or truck mode of a package without their slots) would only
    // flag its edges.
    for restriction in resolved_restrictions.iter().filter(|restriction| {
        profile_bits(restriction_mobility_mode_mask(restriction)) & profile_bits_written != 0
    }) {
        match restriction {
            ResolvedEdgeRestriction::Simple {
                from_edge_id,
                to_edge_id,
                via_node_id,
                mobility_mode_mask,
                ..
            } => simple_by_pair
                .entry((*from_edge_id, *to_edge_id))
                .or_default()
                .push((*via_node_id, *mobility_mode_mask)),
            ResolvedEdgeRestriction::Complex {
                from_edge_id,
                to_edge_id,
                via_edge_ids,
                mobility_mode_mask,
                ..
            } => {
                let mut prefix = Vec::with_capacity(via_edge_ids.len() + 1);
                prefix.push(*from_edge_id);
                prefix.extend(via_edge_ids.iter().copied());
                complex_by_to
                    .entry(*to_edge_id)
                    .or_default()
                    .push((prefix, *mobility_mode_mask));
            }
        }
    }
    let mut simple_rows = Vec::<(u32, u32, u32, u8)>::new();
    for ((from_id, to_id), restrictions) in &simple_by_pair {
        let Some(from) = edge_for_id(*from_id) else {
            report.skipped_restriction_count += restrictions.len();
            continue;
        };
        // The via node is the end of the from edge; the stored id is an OSM id.
        match edge_for_id(*to_id) {
            Some(to) => {
                for (_via, mask) in restrictions {
                    simple_rows.push((
                        from,
                        to,
                        edge_target[from as usize],
                        profile_bits(*mask) & profile_bits_written,
                    ));
                }
                edge_flags[from as usize] |= EDGE_FLAG_SIMPLE_RESTRICTION_FROM;
            }
            None => {
                report.skipped_restriction_count += restrictions.len();
                report.skipped_simple_missing_to_edge += restrictions.len();
            }
        }
    }
    drop(simple_by_pair);
    let mut complex_rows = Vec::<(u32, Vec<u32>, u8)>::new();
    for (to_id, restrictions) in &complex_by_to {
        let Some(to) = edge_for_id(*to_id) else {
            report.skipped_restriction_count += restrictions.len();
            continue;
        };
        for (prefix, mask) in restrictions {
            let mapped = prefix
                .iter()
                .map(|id| edge_for_id(*id))
                .collect::<Option<Vec<_>>>();
            match mapped {
                Some(prefix) if !prefix.is_empty() => {
                    complex_rows.push((to, prefix, profile_bits(*mask) & profile_bits_written));
                    edge_flags[to as usize] |= EDGE_FLAG_COMPLEX_RESTRICTION_TO;
                }
                _ => report.skipped_restriction_count += 1,
            }
        }
    }
    drop(complex_by_to);
    drop(resolved_restrictions);
    simple_rows.sort_unstable();
    complex_rows.sort();
    let mut complex_by_first = (0..complex_rows.len() as u32).collect::<Vec<_>>();
    complex_by_first.sort_by_key(|row| (complex_rows[*row as usize].1[0], *row));
    let complex_first = complex_by_first
        .iter()
        .map(|row| complex_rows[*row as usize].1[0])
        .collect::<Vec<_>>();
    for first in &complex_first {
        edge_flags[*first as usize] |= EDGE_FLAG_COMPLEX_RESTRICTION_FIRST;
    }
    let mut complex_prefix_start = vec![0u32];
    let mut complex_prefix_pool = Vec::new();
    for (_, prefix, _) in &complex_rows {
        complex_prefix_pool.extend_from_slice(prefix);
        complex_prefix_start.push(complex_prefix_pool.len() as u32);
    }
    // Via nodes: where a restricted transition happens (for the pieces).
    let mut restricted = vec![false; node_count];
    for (from, _, _, _) in &simple_rows {
        restricted[edge_target[*from as usize] as usize] = true;
    }
    for edge in &complex_prefix_pool {
        restricted[edge_target[*edge as usize] as usize] = true;
    }
    let (simple_restriction_count, complex_restriction_count) =
        (simple_rows.len(), complex_rows.len());
    writer.put(
        Section::SimpleFrom,
        simple_rows.iter().map(|row| row.0).collect::<Vec<_>>(),
    );
    writer.put(
        Section::SimpleTo,
        simple_rows.iter().map(|row| row.1).collect::<Vec<_>>(),
    );
    writer.put(
        Section::SimpleVia,
        simple_rows.iter().map(|row| row.2).collect::<Vec<_>>(),
    );
    writer.put_profile_masks(
        Section::SimpleMask,
        Section::SimpleMask16,
        simple_rows.iter().map(|row| row.3).collect::<Vec<_>>(),
    );
    drop(simple_rows);
    writer.put(
        Section::ComplexTo,
        complex_rows.iter().map(|row| row.0).collect::<Vec<_>>(),
    );
    writer.put_profile_masks(
        Section::ComplexMask,
        Section::ComplexMask16,
        complex_rows.iter().map(|row| row.2).collect::<Vec<_>>(),
    );
    drop(complex_rows);
    writer.put(Section::ComplexPrefixStart, complex_prefix_start);
    writer.put(Section::ComplexPrefixPool, complex_prefix_pool);
    writer.put(Section::ComplexFirst, complex_first);
    writer.put(Section::ComplexByFirst, complex_by_first);
    clock.lap("restrictions")?;

    // Shapes: the road graph geometry of each shared info, as E7 deltas with
    // implicit endpoints where every edge agrees on the nodes; shapes with a
    // point that is not an exact E7 value are also stored exactly.
    let mut shape_start = Vec::with_capacity(shared_count.div_ceil(SHAPE_START_STRIDE) + 1);
    let mut shape_bytes = Vec::new();
    let mut exact_shape_shared = Vec::new();
    let mut exact_shape_start = vec![0u32];
    let mut exact_shape_points = Vec::<f64>::new();
    shape_start.push(0u64);
    for shared in 0..shared_count {
        let info = info_of(shared as u32);
        let (from, to) = si_nodes[shared];
        let endpoints =
            si_consistent[shared].then(|| (node_e7_of(&network, from), node_e7_of(&network, to)));
        // Points kept as E7 pairs within the E7 range are exact as they are.
        let as_kept = info
            .geometry
            .as_fixed()
            .filter(|points| points.iter().all(|&(lat, lng)| is_e7(lat) && is_e7(lng)));
        let converted;
        let (points, exact) = match as_kept {
            Some(points) => (points, true),
            None => {
                converted = (info.geometry.iter())
                    .map(|(lat, lng)| (to_e7(lat), to_e7(lng)))
                    .collect::<Vec<_>>();
                let exact =
                    (info.geometry.iter()).all(|(lat, lng)| is_exact_e7(lat) && is_exact_e7(lng));
                (converted.as_slice(), exact)
            }
        };
        report.shape_point_count += points.len();
        if !exact {
            report.shape_inexact_count += 1;
            exact_shape_shared.push(shared as u32);
            for (lat, lng) in info.geometry.iter() {
                exact_shape_points.extend([lat, lng]);
            }
            exact_shape_start.push((exact_shape_points.len() / 2) as u32);
        }
        let before = shape_bytes.len();
        encode_shape(&mut shape_bytes, points, endpoints);
        if shape_bytes
            .get(before)
            .is_some_and(|header| header & 1 != 0)
        {
            report.shape_explicit_count += 1;
        }
        let end = shape_bytes.len() as u64;
        // The offset of every SHAPE_START_STRIDEth shape, then the end.
        if (shared + 1).is_multiple_of(SHAPE_START_STRIDE) || shared + 1 == shared_count {
            shape_start.push(end);
        }
    }
    report.shape_byte_len = shape_bytes.len()
        + shape_start.len()
            * match options.package_format {
                PackageFormat::V2 => 4,
                PackageFormat::V3 => 8,
            };
    drop(si_consistent);
    writer.put_byte_offsets(Section::ShapeStart, Section::ShapeStart64, shape_start)?;
    writer.put(Section::ShapeBytes, shape_bytes);
    writer.put(Section::ExactShapeShared, exact_shape_shared);
    writer.put(Section::ExactShapeStart, exact_shape_start);
    writer.put(Section::ExactShapePoints, exact_shape_points);
    clock.lap("shapes")?;

    // Which columns' CCH search arcs, and whether the topology, to store. A
    // container's search arcs wait for its cut (`cut_container`): the turns
    // at its stubs are its neighbours'.
    let (mut potential_columns, potential_topology) = if nodes_by_rank {
        StoredPotentials::of(options, &profile_columns, column_count)?
    } else {
        (0, false)
    };
    if options.container.is_some() {
        potential_columns = 0;
    }
    // The walking columns' costs with slopes, which their search arcs weigh
    // in a package with elevation (`wayfarer_costing::slopes`). A
    // container's weigh the stored, flat costs, as its portal bounds do.
    let mut sloped_costs = Vec::<(usize, Vec<f32>)>::new();

    // The `elevation` group (format 3): heights per shared info from the
    // terrain file, and where they came from in the metadata.
    if implied_ids
        && options
            .attribute_groups
            .contains(AttributeGroups::ELEVATION)
    {
        let started = Instant::now();
        let path = options.terrain.as_deref().ok_or_else(|| {
            RoutingPackageError::Unsupported("the elevation group needs a terrain file".into())
        })?;
        let segments = PackageSegments {
            count: shared_count,
            nodes: &si_nodes,
            info_of: &info_of,
        };
        let bytes = std::fs::read(path).map_err(|error| {
            RoutingPackageError::Unsupported(format!("terrain file {}: {error}", path.display()))
        })?;
        let terrain =
            elevation::read_terrain(&bytes, &segments).map_err(RoutingPackageError::Unsupported)?;
        drop(bytes);
        let output = elevation::sample_elevation(&terrain, &segments);
        drop(terrain);
        let words = output
            .records
            .iter()
            .flat_map(|record| record.to_words())
            .collect::<Vec<u16>>();
        let terrain_hash = wayfarer_terrain::hex(&output.hash);
        report.elevation = Some(ElevationReport {
            byte_len: words.len() * 2,
            unknown_count: output.unknown_count,
            total_climb_m: output.climb_dm / 10,
            sample_count: output.sample_count,
            terrain_block_count: output.terrain_blocks_kept,
            terrain_hash: terrain_hash.clone(),
            ms: started.elapsed().as_millis(),
        });
        writer.put(Section::SegmentElevation, words);
        for profile in WALKING_PROFILES {
            let column = profile_columns[profile_slot(profile)];
            if column == NO_COLUMN
                || potential_columns & (1 << column) == 0
                || options.container.is_some()
            {
                continue;
            }
            let policy = CostModel::new(profile, &costing);
            let costs = (0..edge_count)
                .into_par_iter()
                .map(|edge| {
                    let record = output.records[edge_shared_info[edge] as usize];
                    let elevation = if edge_flags[edge] & EDGE_FLAG_SHAPE_REVERSED != 0 {
                        record.reversed()
                    } else {
                        record
                    };
                    cost_edge(&policy, edge, Some(elevation))
                        .map_or(f32::INFINITY, |(cost, _)| cost)
                })
                .collect();
            sloped_costs.push((usize::from(column), costs));
        }
        let mut metadata = metadata.clone();
        metadata.elevation = Some(wayfarer_package::format::ElevationSource {
            terrain_hash_hex: terrain_hash,
            spacing_ticks: output.spacing_ticks,
            sources: output.sources,
            sampler_version: elevation::ELEVATION_SAMPLER_VERSION,
        });
        writer.put_metadata(&metadata);
        clock.lap("elevation")?;
    }
    drop(class_inputs);
    network.release_edge_columns(&[EdgeColumn::InferredSpeed]);

    // Node positions: unit vectors in fixed point, and E7 / exact positions
    // only when they cannot be recomputed from them. A node whose position
    // is not an E7 value reads its E7 position from its exact one, so only
    // the others need to round-trip.
    let node_lat = |node: usize| network.node_lat_lng(node).0;
    let node_lng = |node: usize| network.node_lat_lng(node).1;
    let node_xyz = if nodes_by_rank {
        // Worked out for the order; the nodes are still in it.
        ranked_node_xyz
    } else {
        (0..node_count)
            .flat_map(|node| fixed_xyz(unit_xyz(node_lat(node), node_lng(node))))
            .collect()
    };
    let node_lat_e7 = (0..node_count)
        .map(|node| to_e7(node_lat(node)))
        .collect::<Vec<_>>();
    let node_lng_e7 = (0..node_count)
        .map(|node| to_e7(node_lng(node)))
        .collect::<Vec<_>>();
    let node_e7_derived = !store_derivable()
        && (0..node_count).all(|node| {
            let at = node * 3;
            !is_exact_e7(node_lat(node))
                || !is_exact_e7(node_lng(node))
                || e7_from_fixed_xyz([node_xyz[at], node_xyz[at + 1], node_xyz[at + 2]])
                    == (node_lat_e7[node], node_lng_e7[node])
        });
    let (node_lat_e7, node_lng_e7) = if node_e7_derived {
        (Vec::new(), Vec::new())
    } else {
        (node_lat_e7, node_lng_e7)
    };
    if implied_ids {
        // A stand-alone package is a bundle of one: its region info holds
        // only the nodes' extent and the clip polygon's hash.
        let extent = (0..node_count)
            .map(|node| (to_e7(node_lat(node)), to_e7(node_lng(node))))
            .fold(None, |extent: Option<[i32; 4]>, (lat, lng)| {
                Some(match extent {
                    None => [lat, lng, lat, lng],
                    Some([a, b, c, d]) => [a.min(lat), b.min(lng), c.max(lat), d.max(lng)],
                })
            })
            .unwrap_or_default();
        let mut region = RegionInfo::stand_alone(extent);
        if let Some(hash) = options.clip_hash {
            region = region.clipped_to(hash);
        }
        writer.put(Section::RegionInfo, region.to_bytes().to_vec());
    }
    writer.put(Section::NodeLatE7, node_lat_e7);
    writer.put(Section::NodeLngE7, node_lng_e7);
    report.node_inexact_count = (0..node_count)
        .filter(|node| !is_exact_e7(node_lat(*node)) || !is_exact_e7(node_lng(*node)))
        .count();
    // Exact positions of the nodes that are not their E7 value; the others
    // read their E7 position.
    let node_lat_lng_nodes = (0..node_count as u32)
        .filter(|node| {
            let node = *node as usize;
            !is_exact_e7(node_lat(node)) || !is_exact_e7(node_lng(node))
        })
        .collect::<Vec<_>>();
    let node_lat_lng = node_lat_lng_nodes
        .iter()
        .flat_map(|node| [node_lat(*node as usize), node_lng(*node as usize)])
        .collect::<Vec<_>>();
    network.release_node_columns(&[NodeColumn::LatLng]);
    writer.put(Section::NodeLatLng, node_lat_lng);
    writer.put(Section::NodeLatLngNodes, node_lat_lng_nodes);
    let layout = PackageLayout {
        node_e7_derived,
        edge_id_base,
        nodes_by_rank,
        packed_edges: false,
    };

    // Out-adjacency.
    let mut first_out = vec![0u32; node_count + 1];
    for source in &edge_source {
        first_out[*source as usize + 1] += 1;
    }
    for node in 0..node_count {
        first_out[node + 1] += first_out[node];
    }

    // Admissible, consistent A* factor: the smallest cost per metre any edge
    // realises, measured against max(polyline length, endpoint chord) so it
    // also bounds partially traversed destination edges.
    let mut heuristic_cost_per_m = [0.0f64; PROFILE_SLOTS];
    for (column, profile) in column_profiles.iter().enumerate() {
        let mut factor = f64::INFINITY;
        for edge in 0..edge_count {
            let cost = f64::from(edge_cost[column * edge_count + edge]);
            if !cost.is_finite() {
                continue;
            }
            let (s, t) = (edge_source[edge] as usize, edge_target[edge] as usize);
            // Against the stored (fixed-point) vectors, as the query measures
            // chords: the bound stays consistent.
            let xyz = |node: usize| {
                xyz_from_fixed([
                    node_xyz[node * 3],
                    node_xyz[node * 3 + 1],
                    node_xyz[node * 3 + 2],
                ])
            };
            let chord = wayfarer_package::format::chord_m(xyz(s), xyz(t));
            let span = f64::from(edge_length[edge]).max(chord);
            if span > 0.0 {
                factor = factor.min(cost / span);
            }
        }
        let factor = if factor.is_finite() {
            factor * 0.999
        } else {
            0.0
        };
        heuristic_cost_per_m[profile_slot(*profile)] = factor;
        if *profile == MobilityProfile::Wheeled {
            #[allow(deprecated)]
            let default = MobilityProfile::Default;
            heuristic_cost_per_m[profile_slot(default)] = factor;
        }
        report.heuristic_cost_per_m.push((*profile, factor));
    }
    writer.put(Section::EdgeLength, edge_length);
    clock.lap("adjacency, positions, heuristic")?;

    // Clean pieces per column, for the route search's walks, from the
    // incoming adjacency: compact edges grouped by target, ascending edge
    // index.
    let mut first_in = vec![0u32; node_count + 1];
    for target in &edge_target {
        first_in[*target as usize + 1] += 1;
    }
    for node in 0..node_count {
        first_in[node + 1] += first_in[node];
    }
    let mut in_cursor = first_in.clone();
    let mut in_edges = vec![0u32; edge_count];
    for (edge, target) in edge_target.iter().enumerate() {
        let slot = &mut in_cursor[*target as usize];
        in_edges[*slot as usize] = edge as u32;
        *slot += 1;
    }
    drop(in_cursor);
    let piece_bits = pieces::piece_bits(
        &pieces::PieceInput {
            node_count,
            edge_count,
            first_out: &first_out,
            first_in: &first_in,
            in_edges: &in_edges,
            edge_source: &edge_source,
            edge_target: &edge_target,
            edge_cost: &edge_cost,
            edge_shared_info: &edge_shared_info,
            restricted: &restricted,
        },
        column_count,
    );
    drop(restricted);
    if trace() {
        eprintln!(
            "  piece (chain, tree) nodes per column: {:?}",
            piece_bits.counts
        );
    }
    writer.put(Section::PieceChain, piece_bits.chain);
    writer.put(Section::PieceTree, piece_bits.tree);
    clock.lap("pieces")?;

    // Twins: stored as each edge's reverse edge (`Section::EdgeTwin`) and the
    // few edges without one.
    let edge_opposing = (0..edge_count as u32)
        .into_par_iter()
        .map(|edge| {
            derived_opposing(
                &first_out,
                &edge_source,
                &edge_target,
                &edge_shared_info,
                &edge_flags,
                edge,
            )
            .unwrap_or(NO_TWIN)
        })
        .collect::<Vec<_>>();
    let edge_twin = edge_twins(&edge_opposing, &heading_start, &heading_end);
    let mut lone_in_edge = (0..edge_count as u32)
        .filter(|edge| edge_twin[*edge as usize] == NO_TWIN)
        .collect::<Vec<_>>();
    lone_in_edge.sort_unstable_by_key(|edge| (edge_target[*edge as usize], *edge));
    let mut lone_in_present = vec![0u64; node_count.div_ceil(64)];
    for edge in &lone_in_edge {
        let target = edge_target[*edge as usize] as usize;
        lone_in_present[target / 64] |= 1 << (target % 64);
    }
    report.lone_edge_count = lone_in_edge.len();

    // Stored potentials, from the adjacency, the lone in-edges, the turns
    // and the costs.
    if potential_columns != 0 || potential_topology {
        let potentials_started = Instant::now();
        let turns = BuildTurns {
            first_out: &first_out,
            first_in: &first_in,
            in_edges: &in_edges,
            edge_source: &edge_source,
            edge_target: &edge_target,
            edge_shared_info: &edge_shared_info,
            edge_flags: &edge_flags,
            heading_start: &heading_start,
            heading_end: &heading_end,
            shared_infos: &shared_infos,
            shared_raw: &shared_raw,
            shared_graph_class: &shared_graph_class,
            class_name: &class_name,
            class_ref: &class_ref,
            class_route_ref_start: &class_route_ref_start,
            class_route_ref_pool: &class_route_ref_pool,
        };
        let graph = CchGraph {
            first_out: &first_out,
            edge_target: (&edge_target).into(),
            lone_in_edge: &lone_in_edge,
            lone_in_present: &lone_in_present,
        };
        let stored = stored_potentials(
            &graph,
            &turns,
            &edge_cost,
            &sloped_costs,
            potential_columns,
            potential_topology,
        )?;
        report.stored_potentials_byte_len = stored.byte_len();
        writer.put_cch_search_arcs(stored.columns, stored.slopes, stored.search_arcs);
        if let Some((first_up, up_head)) = stored.topology {
            writer.put_cch_topology(first_up, up_head);
        }
        report.stored_potentials_ms = potentials_started.elapsed().as_millis();
        clock.lap("stored potentials")?;
    }
    drop(sloped_costs);
    drop(first_in);
    drop(in_edges);
    writer.put(Section::EdgeHeadingStart, heading_start);
    // Derived from the twins' start headings, but for the edges without a
    // twin.
    let lone_heading_end = lone_in_edge
        .iter()
        .map(|edge| heading_end[*edge as usize])
        .collect::<Vec<_>>();
    drop(heading_end);
    writer.put(Section::LoneHeadingEnd, lone_heading_end);
    writer.put(Section::EdgeTwin, edge_twin);
    clock.lap("twins")?;

    writer.put(Section::EdgeCost, edge_cost);
    writer.put(Section::LoneInPresent, lone_in_present);
    writer.put(Section::LoneInEdge, lone_in_edge);

    // Request sections (correlation, legs). Format 2 stores no attribute
    // group.
    let stored_attribute_groups = if implied_ids {
        options.attribute_groups
    } else {
        AttributeGroups::NONE
    };
    let request_started = Instant::now();
    let request_sections = request::build_request_sections(&request::RequestBuildInput {
        network: &network,
        shared_infos: &shared_infos,
        component_sizes: &component_sizes,
        first_out: &first_out,
        edge_source: &edge_source,
        edge_target: &edge_target,
        edge_id_base,
        edge_id_lookup: &edge_id_lookup,
        correlation_opposing: &correlation_opposing,
        derived_opposing: &edge_opposing,
        edge_shared_info: &edge_shared_info,
        edge_profile_access: &edge_profile_access,
        profile_bits: profile_bits_written,
        shared_raw: &shared_raw,
        implied_ids,
        time_zone: options.time_zone.as_deref(),
        attribute_groups: stored_attribute_groups,
    })?;
    report.request_byte_len = request_sections.byte_len();
    report.request_opposing_exception_count = request_sections.opposing_exception_count();
    report.mode_mask_exception_count = request_sections.mode_mask_exception_count();
    report.tier_exception_count = request_sections.tier_exception_count();
    report.request_ms = request_started.elapsed().as_millis();
    drop(shared_raw);
    drop(correlation_opposing);
    drop(edge_opposing);
    drop(component_sizes);
    // Not stored: engines build the lookup from the ids on first use.
    drop(edge_id_lookup);
    // Derived from the twins and the out-adjacency.
    drop(edge_source);
    writer.put_edge_access(edge_profile_access);
    writer.put(Section::EdgeFlags, edge_flags);
    if implied_ids {
        // Format 3 stores no edge ids: edge `i` has id `edge_id_base + i`.
        if (0..edge_count)
            .into_par_iter()
            .any(|edge| network.edge_id(edge) - edge_id_base != edge as u64)
        {
            return Err(RoutingPackageError::Unsupported(
                "format 3 needs edge ids in package order (edge i has id base + i); renumber the graph first (`renumber_in_package_order`), as a compile does".into(),
            ));
        }
    } else {
        writer.put(
            Section::EdgeId,
            (0..edge_count)
                .map(|edge| (network.edge_id(edge) - edge_id_base) as u32)
                .collect::<Vec<_>>(),
        );
    }
    drop(network);
    // Name and ref tokens per attribute class of the package: its key holds
    // the name and ref, so every graph class it stands for has the same
    // tokens.
    let package_class = request_sections.package_class_of();
    let class_count = request_sections.class_count();
    let si_name = per_class(&class_name, package_class, class_count, "name")?;
    let si_ref = per_class(&class_ref, package_class, class_count, "ref")?;
    let (si_route_ref_start, si_route_ref_pool) = per_class_lists(
        &class_route_ref_start,
        &class_route_ref_pool,
        package_class,
        class_count,
    )?;
    writer.put(Section::SharedInfoName, si_name);
    writer.put(Section::SharedInfoRef, si_ref);
    writer.put(Section::SharedInfoRouteRefStart, si_route_ref_start);
    writer.put(Section::SharedInfoRouteRefPool, si_route_ref_pool);
    writer.put(Section::EdgeSharedInfo, edge_shared_info);
    writer.put(
        Section::PackageParams,
        PackageParams {
            costing_model_version: metadata.costing_model_version,
            sar: metadata.sar,
            mode_mask_union: metadata.mode_mask_union,
            default_component: request_sections.default_component(),
            reach_cap: wayfarer_package::request::SATURATION_CAP as u64,
            request_grid_spacing: Some([REQUEST_GRID_SPACING_TICKS; 2]),
            time_zone: request_sections.time_zone(),
            attribute_groups: stored_attribute_groups,
        }
        .to_section(),
    );
    writer.set_leg_attrs_revision(if stored_attribute_groups.leg_groups().is_empty() {
        1
    } else {
        wayfarer_package::format::LEG_ATTRS_REVISION
    });
    request_sections.put(&mut writer)?;
    clock.lap("request sections")?;

    drop(shared_infos);
    // The CCH order, from the node graph and the fixed-point positions
    // (integer arithmetic: the same on every platform). Format 3 ordered
    // the nodes first, and node ids are their ranks.
    let cch_rank = if !nodes_by_rank {
        job.report(
            CompileStage::CchOrder,
            Some(0.0),
            0,
            "Ordering nodes for CCH potentials",
        );
        let order_started = Instant::now();
        let cch_rank = order_ranks(options, &first_out, &edge_target, &node_xyz, job)?;
        report.cch_order_ms = order_started.elapsed().as_millis();
        job.check().map_err(|_| cancelled_error())?;
        job.report(
            CompileStage::CchOrder,
            Some(1.0),
            0,
            "Ordered nodes for CCH potentials",
        );
        clock.lap("cch order")?;
        cch_rank
    } else {
        if nodes_by_rank {
            // Ordered at the start of the build.
            for fraction in [0.0, 1.0] {
                job.report(
                    CompileStage::CchOrder,
                    Some(fraction),
                    0,
                    "Ordered nodes for CCH potentials",
                );
            }
            job.check().map_err(|_| cancelled_error())?;
        }
        Vec::new()
    };
    let counts = PackageCounts {
        node_count,
        edge_count,
        shared_info_count: shared_count,
        simple_restriction_count,
        complex_restriction_count,
        column_count,
    };
    writer.set_header(counts, layout, profile_columns, heuristic_cost_per_m);
    writer.put(Section::NodeFirstOut, first_out);
    writer.put(Section::NodeXyzFixed, node_xyz);
    writer.put(Section::CchRank, cch_rank);
    writer.put(
        Section::CchCellTree,
        cell_tree
            .into_iter()
            .flat_map(CellTreeEntry::to_bytes)
            .collect::<Vec<u8>>(),
    );
    writer.put(Section::EdgeTarget, edge_target);

    if options.packed_edges {
        report.packed_edges = writer.pack_edges(&edge_paces)?;
        clock.lap("packed edges")?;
    }

    // The cell directory, last: its hashes cover the sections above.
    if nodes_by_rank && options.cell_directory {
        writer.put_cell_directory(&CELL_LEVEL_NODES)?;
        clock.lap("cell directory")?;
    }

    report.node_count = node_count;
    report.edge_count = edge_count;
    report.shared_info_count = counts.shared_info_count;
    report.simple_restriction_count = counts.simple_restriction_count;
    report.complex_restriction_count = counts.complex_restriction_count;
    report.byte_len = writer.byte_len();
    report.assemble_ms = started
        .elapsed()
        .as_millis()
        .saturating_sub(report.cch_order_ms);
    report.total_ms = started.elapsed().as_millis();
    Ok((writer, report))
}

/// A build's graph as the turn floors read it, before its sections are put.
struct BuildTurns<'a> {
    first_out: &'a [u32],
    first_in: &'a [u32],
    in_edges: &'a [u32],
    edge_source: &'a [u32],
    edge_target: &'a [u32],
    edge_shared_info: &'a [u32],
    edge_flags: &'a [u8],
    heading_start: &'a [u16],
    heading_end: &'a [u16],
    shared_infos: &'a SharedEdgeInfos,
    /// By shared info of the package: its index in `shared_infos`.
    shared_raw: &'a [u32],
    /// By shared info of the package: its class in `shared_infos`, and the
    /// name tokens by that class.
    shared_graph_class: &'a [u32],
    class_name: &'a [u32],
    class_ref: &'a [u32],
    class_route_ref_start: &'a [u32],
    class_route_ref_pool: &'a [u32],
}

impl BuildTurns<'_> {
    fn route_refs(&self, class: usize) -> &[u32] {
        let range = self.class_route_ref_start[class]..self.class_route_ref_start[class + 1];
        &self.class_route_ref_pool[range.start as usize..range.end as usize]
    }
}

impl TurnGraph for BuildTurns<'_> {
    fn node_count(&self) -> usize {
        self.first_out.len() - 1
    }

    fn edge_count(&self) -> usize {
        self.edge_target.len()
    }

    fn out_edges(&self, node: usize) -> std::ops::Range<u32> {
        self.first_out[node]..self.first_out[node + 1]
    }

    fn edges_into(&self, node: usize, into: &mut Vec<u32>) {
        let range = self.first_in[node] as usize..self.first_in[node + 1] as usize;
        into.extend_from_slice(&self.in_edges[range]);
    }

    fn edge_source(&self, edge: u32) -> u32 {
        self.edge_source[edge as usize]
    }

    fn edge_target(&self, edge: u32) -> u32 {
        self.edge_target[edge as usize]
    }

    fn shared_info(&self, edge: u32) -> u32 {
        self.edge_shared_info[edge as usize]
    }

    fn flags(&self, edge: u32) -> u8 {
        self.edge_flags[edge as usize]
    }

    fn heading_start(&self, edge: u32) -> u16 {
        self.heading_start[edge as usize]
    }

    fn heading_end(&self, edge: u32) -> u16 {
        self.heading_end[edge as usize]
    }

    fn road_rank(&self, edge: u32) -> u8 {
        let raw = self.shared_raw[self.shared_info(edge) as usize];
        road_type_rank(self.shared_infos.at(raw as usize).attrs.road_type)
    }

    fn same_corridor(&self, left: u32, right: u32) -> bool {
        let way = |shared: u32| {
            let raw = self.shared_raw[shared as usize];
            self.shared_infos.at(raw as usize).osm_way_id
        };
        let class = |shared: u32| self.shared_graph_class[shared as usize] as usize;
        let same = |tokens: &[u32]| {
            let token = tokens[class(left)];
            token != NO_TOKEN && token == tokens[class(right)]
        };
        (way(left) != 0 && way(left) == way(right))
            || same(self.class_ref)
            || same(self.class_name)
            || sorted_token_sets_intersect(
                self.route_refs(class(left)),
                self.route_refs(class(right)),
            )
    }

    /// A container's stubs are marked after the build.
    fn is_complete(&self, _node: usize) -> bool {
        true
    }
}

/// The CCH sections of a package ([`stored_potentials`]).
#[derive(Default)]
struct StoredCch {
    /// The columns with search arcs (a bitmask), and those.
    columns: u32,
    search_arcs: Vec<u32>,
    /// The revision of the slopes that the walking columns' arcs weigh
    /// ([`search_arcs::param`]); 0: none.
    slopes: u32,
    /// `first_up` and `up_head`.
    topology: Option<(Vec<u64>, Vec<u32>)>,
}

impl StoredCch {
    fn byte_len(&self) -> usize {
        let topology = self.topology.as_ref().map_or(0, |(first_up, up_head)| {
            8 * first_up.len() + 4 * up_head.len()
        });
        topology + 4 * self.search_arcs.len()
    }
}

/// What the engine reads of the CCH of `graph` (nodes numbered by rank):
/// the search arcs of the cost columns in `columns` (a bitmask), and the
/// topology when `topology` says so. The arcs of a column in `sloped` weigh
/// the costs given there instead of its stored ones. The metrics are the ones
/// the engine's own build and customization give, bit for bit, the turn floors
/// of `turns` included, less the arcs no shortest path takes
/// ([`search_arcs::build`]).
/// A column whose arcs outgrow their layout is left out: the engine
/// customizes it.
fn stored_potentials(
    graph: &CchGraph<'_>,
    turns: &BuildTurns<'_>,
    edge_cost: &[f32],
    sloped: &[(usize, Vec<f32>)],
    columns: u32,
    topology: bool,
) -> Result<StoredCch, RoutingPackageError> {
    let arcs = CchArcs::build(graph, None).ok_or_else(|| {
        RoutingPackageError::Unsupported("the CCH topology exceeds 2^31 arcs".into())
    })?;
    let edges = graph.edge_count();
    let mut stored = StoredCch::default();
    if columns != 0 {
        let floors = turn_floors(turns);
        let arrays = CustomizationArrays::build(graph, &arcs)
            .expect("a built topology has an arc for every edge");
        let mut parts = Vec::new();
        for column in (0..32).filter(|column| columns & (1 << column) != 0) {
            let sloped = sloped.iter().find(|(sloped, _)| *sloped == column);
            let cost = match sloped {
                Some((_, cost)) => cost,
                None => &edge_cost[column * edges..(column + 1) * edges],
            };
            if let Some(part) = search_arcs::build(&arcs, &arrays, cost, &floors) {
                stored.columns |= 1 << column;
                if sloped.is_some() {
                    stored.slopes = WALKING_SLOPE_REVISION;
                }
                parts.push(part);
            }
        }
        if stored.columns != 0 {
            stored.search_arcs = search_arcs::section(&parts);
        }
    }
    if topology {
        let CchArcs {
            first_up, up_head, ..
        } = arcs;
        stored.topology = Some((first_up.into_vec(), up_head.into_vec()));
    }
    Ok(stored)
}

/// Each edge's twin ([`Section::EdgeTwin`]): the edge the adjacency rule
/// for opposing edges finds (`opposing`, from `request::derived_opposing`:
/// out of the target, back to the source over the same shared info, against
/// its shape; [`NO_TWIN`] for none), when the rule pairs the two both ways
/// and each one's end heading is the other's start heading reversed
/// ([`reverse_heading`]); [`NO_TWIN`] otherwise. A twin then determines the
/// edge's source, its end heading and its place among its target's in-edges.
fn edge_twins(opposing: &[u32], heading_start: &[u16], heading_end: &[u16]) -> Vec<u32> {
    opposing
        .par_iter()
        .enumerate()
        .map(|(e, twin)| {
            if *twin == NO_TWIN {
                return NO_TWIN;
            }
            let t = *twin as usize;
            let paired = opposing[t] as usize == e
                && heading_end[e] == reverse_heading(heading_start[t])
                && heading_end[t] == reverse_heading(heading_start[e]);
            if paired { *twin } else { NO_TWIN }
        })
        .collect()
}

/// `values` (one per attribute class of the graph) as one value per class of
/// the package, with `package_class` giving each graph class's (`NO_CLASS`
/// for one the package doesn't use), failing if two graph classes of a
/// package class disagree: the reader takes the class's value for every
/// shared info of it.
fn per_class(
    values: &[u32],
    package_class: &[u32],
    class_count: usize,
    what: &str,
) -> Result<Vec<u32>, RoutingPackageError> {
    const UNSET: u32 = u32::MAX - 1;
    debug_assert!(values.iter().all(|value| *value != UNSET));
    let mut by_class = vec![UNSET; class_count];
    for (value, class) in values.iter().zip(package_class) {
        if *class == NO_CLASS {
            continue;
        }
        let slot = &mut by_class[*class as usize];
        if *slot == UNSET {
            *slot = *value;
        } else if *slot != *value {
            return Err(RoutingPackageError::Invalid(format!(
                "attribute class {class} has shared infos with different {what} tokens"
            )));
        }
    }
    // A class no shared info uses (none today) reads as no token.
    for slot in &mut by_class {
        if *slot == UNSET {
            *slot = NO_TOKEN;
        }
    }
    Ok(by_class)
}

/// Lists (`start` offsets into `pool`, one per graph class + 1) as one list
/// per class of the package (as [`per_class`]).
fn per_class_lists(
    start: &[u32],
    pool: &[u32],
    package_class: &[u32],
    class_count: usize,
) -> Result<(Vec<u32>, Vec<u32>), RoutingPackageError> {
    let list = |at: usize| &pool[start[at] as usize..start[at + 1] as usize];
    let mut first = vec![u32::MAX; class_count];
    for (at, class) in package_class.iter().enumerate() {
        if *class == NO_CLASS {
            continue;
        }
        let slot = &mut first[*class as usize];
        if *slot == u32::MAX {
            *slot = at as u32;
        } else if list(*slot as usize) != list(at) {
            return Err(RoutingPackageError::Invalid(format!(
                "attribute class {class} has shared infos with different route refs"
            )));
        }
    }
    let mut class_start = Vec::with_capacity(class_count + 1);
    let mut class_pool = Vec::new();
    class_start.push(0u32);
    for at in first {
        // A class no shared info uses (none today) has no route refs.
        if at != u32::MAX {
            class_pool.extend_from_slice(list(at as usize));
        }
        class_start.push(class_pool.len() as u32);
    }
    Ok((class_start, class_pool))
}

/// Builds the package of `graph` in memory (in-memory engines and tests).
pub fn package_bytes(
    graph: &RoadGraph,
    options: &PackageBuildOptions,
) -> Result<(Vec<u8>, PackageBuildReport), RoutingPackageError> {
    let metadata = package_metadata(graph, None);
    let (writer, report) = build_package(graph, &metadata, options)?;
    Ok((writer.finish(), report))
}

/// Writes the routing package of `graph` to `path` atomically. The manifest
/// supplies the road graph's schema, hash, counts and quality.
pub fn write_package(
    graph: &RoadGraph,
    manifest: Option<&RoadGraphPackageManifest>,
    path: &std::path::Path,
    options: &PackageBuildOptions,
) -> Result<PackageBuildReport, RoutingPackageError> {
    let metadata = package_metadata(graph, manifest);
    let (mut writer, mut report) = build_package(graph, &metadata, options)?;
    without_job(|job| {
        let mut clock = PhaseClock::new(job);
        if options.stored_turn_metrics.is_empty() {
            PackageFile::write_encoded(path, &writer)?;
        } else {
            let turns = write_file(path, &mut writer, options, false, job)?.turns;
            report.add_turn_metrics(turns);
        }
        clock.time("write");
        Ok::<_, RoutingPackageError>(())
    })?;
    Ok(report)
}

/// [`write_package`], consuming `graph` and freeing it before the CCH
/// order.
pub fn write_package_consuming(
    graph: RoadGraph,
    manifest: Option<&RoadGraphPackageManifest>,
    path: &std::path::Path,
    options: &PackageBuildOptions,
) -> Result<PackageBuildReport, RoutingPackageError> {
    without_job(|job| {
        write_package_for_job(graph, manifest, path, options, None, false, job)
            .map(|(report, _)| report)
    })
}

/// What a written package holds, read from the file this write made before
/// it was moved into place: another compile to the same path may replace it
/// at any moment after.
#[derive(Debug, Clone)]
pub(crate) struct WrittenPackage {
    pub byte_len: u64,
    pub dataset_hash: String,
    pub content_hash: String,
    pub format_version: u32,
    pub costing_model_version: u32,
    pub node_count: u64,
    pub edge_count: u64,
}

impl WrittenPackage {
    fn of(file: &PackageFile) -> Self {
        let counts = file.counts();
        Self {
            byte_len: file.byte_len() as u64,
            dataset_hash: file.dataset_hash().to_string(),
            content_hash: file.content_hash().to_string(),
            format_version: file.format_version(),
            costing_model_version: file.metadata().costing_model_version,
            node_count: counts.node_count as u64,
            edge_count: counts.edge_count as u64,
        }
    }
}

/// [`write_package_consuming`] for a compile job: reports the build, CCH
/// order and write stages, and stops within about a second of a cancel, leaving no
/// file at `path` (nor a temp file beside it). After a cancel the error says only that;
/// the job tells the caller it was a cancel. With a `spill_dir` the sections
/// go to a file there as they are built (removed after the write), instead
/// of staying in memory until the write. With `open_written` the finished
/// file is opened (every check) before it is moved into place, and what it
/// holds returned; a file that doesn't open is not moved into place.
pub(crate) fn write_package_for_job(
    graph: RoadGraph,
    manifest: Option<&RoadGraphPackageManifest>,
    path: &std::path::Path,
    options: &PackageBuildOptions,
    spill_dir: Option<&std::path::Path>,
    open_written: bool,
    job: &Job<'_>,
) -> Result<(PackageBuildReport, Option<WrittenPackage>), RoutingPackageError> {
    let metadata = package_metadata(&graph, manifest);
    let spill_path = spill_dir.map(|dir| dir.join("package-sections.spill"));
    let spill = match &spill_path {
        Some(spill_path) => {
            if let Some(dir) = spill_path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            Some(
                std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .open(spill_path)?,
            )
        }
        None => None,
    };
    let result = (|| {
        let (mut writer, mut report) = build_package_from(
            GraphSource::Owned(Box::new(graph)),
            &metadata,
            options,
            job,
            spill,
        )?;
        let mut clock = PhaseClock::new(job);
        let written = write_file(path, &mut writer, options, open_written, job)?;
        report.container = written.container;
        report.add_turn_metrics(written.turns);
        clock.time("write");
        Ok((report, written.package))
    })();
    if let Some(spill_path) = &spill_path {
        let _ = std::fs::remove_file(spill_path);
    }
    result
}

/// Bytes handed to the file per write while writing a package, so a cancel
/// or a progress report never waits on more than this.
const WRITE_CHUNK: usize = 4 << 20;

/// What [`write_file`] returns.
struct Written {
    /// The cut's report.
    container: Option<ContainerReport>,
    /// Milliseconds and bytes of the stored turn metrics.
    turns: (u128, u64),
    /// What the package holds, when the write opened it.
    package: Option<WrittenPackage>,
}

impl PackageBuildReport {
    fn add_turn_metrics(&mut self, (ms, bytes): (u128, u64)) {
        self.stored_turn_metrics_ms = ms;
        self.stored_turn_metrics_byte_len = bytes as usize;
        self.byte_len += bytes as usize;
    }
}

/// Writes `writer` to `path` as [`PackageFile::write_encoded`] does (the same
/// bytes, through a temp file of its own beside `path`, synced, then moved
/// into place with [`PackageFile::move_into_place`], which replaces an open
/// package), reporting [`CompileStage::WritePackage`] and checking the job
/// between chunks. On any error or cancel the temp file is removed and
/// `path` is untouched. With a `container` the package is cut
/// ([`cut_container`]) before it is written, and with stored turn metrics
/// they are appended to the file ([`append_turn_metrics`]); a container, or
/// with `open_written` any package, is then opened (every check) and read
/// ([`WrittenPackage`]) before it is moved into place.
fn write_file(
    path: &std::path::Path,
    writer: &mut PackageWriter,
    options: &PackageBuildOptions,
    open_written: bool,
    job: &Job<'_>,
) -> Result<Written, RoutingPackageError> {
    let container = match &options.container {
        Some(container) => {
            job.report(
                CompileStage::WritePackage,
                Some(0.0),
                0,
                "Cutting the container",
            );
            let report = cut_container(writer, container, options)?;
            if job.cancelled() {
                return Err(cancelled_error());
            }
            Some(report)
        }
        None => None,
    };
    let total = writer.byte_len();
    job.report(
        CompileStage::WritePackage,
        Some(0.0),
        0,
        "Checksumming the package sections",
    );
    // Hashes every section; the write below reuses the result.
    let _ = writer.seal();
    if job.cancelled() {
        return Err(cancelled_error());
    }
    // The directories this write creates, deepest first, so that a failed
    // or cancelled write takes them away again.
    let mut created = Vec::new();
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        let mut missing = Some(parent);
        while let Some(dir) = missing.filter(|dir| !dir.as_os_str().is_empty() && !dir.exists()) {
            created.push(dir.to_path_buf());
            missing = dir.parent();
        }
        std::fs::create_dir_all(parent)?;
    }
    // A temp file of this write's own: another compile to the same path
    // writes through one of its own.
    let (temp, file) = match wayfarer_package::temp_file::create_beside(path, "tmp") {
        Ok(created) => created,
        Err(error) => {
            remove_created(&created);
            return Err(error.into());
        }
    };
    let result = (|| -> Result<Written, RoutingPackageError> {
        let mut file = file;
        let mut out = ProgressFile {
            file: &mut file,
            written: 0,
            reported: 0,
            total,
            job,
        };
        let mut buffered = std::io::BufWriter::with_capacity(1 << 20, &mut out);
        writer.write_to(&mut buffered)?;
        buffered.flush()?;
        drop(buffered);
        file.sync_all()?;
        drop(file);
        if job.cancelled() {
            return Err(cancelled_error());
        }
        let turns = if options.stored_turn_metrics.is_empty() {
            (0, 0)
        } else {
            job.report(
                CompileStage::WritePackage,
                Some(1.0),
                0,
                "Storing the turn metrics",
            );
            append_turn_metrics(&temp, &options.stored_turn_metrics, job)?
        };
        let written = if open_written || container.is_some() {
            let file = PackageFile::open(&temp).map_err(|error| {
                RoutingPackageError::Invalid(format!(
                    "the written package cannot be opened: {error}"
                ))
            })?;
            Some(WrittenPackage::of(&file))
        } else {
            None
        };
        // Replaces a package that is open, on Windows too.
        PackageFile::move_into_place(&temp, path)?;
        Ok(Written {
            container,
            turns,
            package: written,
        })
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
        remove_created(&created);
        if job.cancelled() {
            return Err(cancelled_error());
        }
    }
    let report = result?;
    job.report(
        CompileStage::WritePackage,
        Some(1.0),
        total,
        "Routing package written",
    );
    Ok(report)
}

/// Removes the directories a failed write created, deepest first.
fn remove_created(created: &[std::path::PathBuf]) {
    for dir in created {
        // Only if empty: something else may have been put there meanwhile.
        let _ = std::fs::remove_dir(dir);
    }
}

/// Builds the turn metrics `stored` names from the written package at
/// `temp` and appends them to it: from the package, after the build's own
/// memory is freed. A cancel ends it between its steps (some seconds each
/// on a country). Returns the milliseconds it took and the bytes added.
fn append_turn_metrics(
    temp: &std::path::Path,
    stored: &StoredTurnMetrics,
    job: &Job<'_>,
) -> Result<(u128, u64), RoutingPackageError> {
    let started = Instant::now();
    let turns = {
        let file = PackageFile::open(temp)?;
        wayfarer_costing::turns::build_turn_metrics(&file.view(), &stored.metrics(), &|| {
            job.check().map_err(|_| cancelled_error())
        })?
    };
    let bytes = PackageFile::append_turn_metrics(temp, &turns)?;
    Ok((started.elapsed().as_millis(), bytes))
}

/// Cuts the package `writer` holds as `container` says: puts the region
/// sections and the portal bounds, worked out from the sections put before,
/// so that the file is written once.
fn cut_container(
    writer: &mut PackageWriter,
    container: &ContainerOptions,
    options: &PackageBuildOptions,
) -> Result<ContainerReport, RoutingPackageError> {
    use wayfarer_package::region::{ContainerCut, container_seam, portal_bounds, search_arcs_of};
    let started = Instant::now();
    let file = writer.read_back()?;
    let (seam, mut report) = match &container.rule {
        ContainerRule::Map {
            map,
            container: index,
        } => {
            let (seam, cut) = wayfarer_package::container_map::map_seam(
                &file,
                map,
                *index as usize,
                container.halo_m,
            )?;
            let report = ContainerReport {
                exception_node_count: cut.exception_nodes,
                nearest_node_count: cut.nearest_nodes,
                ..ContainerReport::default()
            };
            (seam, report)
        }
        ContainerRule::Band {
            boundary,
            band_m,
            region_id,
            bundle_id,
            neighbour_id,
            frozen_cut,
        } => {
            let frozen = frozen_cut.as_deref().map(PackageFile::open).transpose()?;
            let cut = ContainerCut {
                boundary,
                band_m: f64::from(*band_m),
                halo_m: container.halo_m,
                region_id: *region_id,
                bundle_id: *bundle_id,
                neighbour_id: *neighbour_id,
                frozen: frozen.as_ref(),
            };
            let (seam, cut) = container_seam(&file, &cut)?;
            let report = ContainerReport {
                band_node_count: cut.band_count,
                cut_pair_count: cut.cut_pairs,
                frozen_unresolved_count: cut.frozen_unresolved,
                unmatched_portal_count: seam.neighbours[0].unmatched_count as usize,
                ..ContainerReport::default()
            };
            (seam, report)
        }
    };
    let stubs: usize = seam
        .node_owner
        .iter()
        .map(|word| word.count_ones() as usize)
        .sum();
    let entering = seam
        .portal_edges
        .iter()
        .filter(|portal| portal.flags & PORTAL_ENTERING != 0)
        .count();
    report.owned_node_count = file.view().node_count - stubs;
    report.stub_node_count = stubs;
    report.neighbour_count = seam.neighbours.len();
    report.portal_edges_entering = entering;
    report.portal_edges_leaving = seam.portal_edges.len() - entering;
    report.cut_ms = started.elapsed().as_millis();
    let bounds_started = Instant::now();
    let mut profile_columns = [NO_COLUMN; PROFILE_SLOTS];
    for profile in KNOWN_PROFILES {
        if let Some(column) = file.view().profiles.column(profile) {
            profile_columns[profile_slot(profile)] = column as u8;
        }
    }
    let column_count = file.counts().column_count;
    let (columns, _) = StoredPotentials::of(options, &profile_columns, column_count)?;
    drop(file);
    // The turns at the stubs are the neighbours', so the search arcs come
    // after the seam, and the bounds from the search arcs.
    writer.put_seam(&seam);
    let (stored, arcs) = search_arcs_of(&writer.read_back()?.view(), columns)?;
    writer.put_cch_search_arcs(stored, 0, arcs);
    if let Some((columns, bounds)) = portal_bounds(&writer.read_back()?.view()) {
        report.portal_bound_columns = columns;
        writer.put_portal_bounds(columns, bounds);
    }
    report.portal_bounds_ms = bounds_started.elapsed().as_millis();
    Ok(report)
}

/// The package file being written: hands the file at most [`WRITE_CHUNK`] per
/// write, reports progress every 1% and fails the write once the job is
/// cancelled.
struct ProgressFile<'f, 'j, 'a> {
    file: &'f mut std::fs::File,
    written: usize,
    reported: usize,
    total: usize,
    job: &'j Job<'a>,
}

impl Write for ProgressFile<'_, '_, '_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self.job.cancelled() {
            return Err(std::io::Error::other("the write was cancelled"));
        }
        let count = self.file.write(&bytes[..bytes.len().min(WRITE_CHUNK)])?;
        self.written += count;
        if self.written - self.reported >= (self.total / 100).max(1) {
            self.reported = self.written;
            self.job.report(
                CompileStage::WritePackage,
                Some(self.written as f64 / self.total.max(1) as f64),
                self.written,
                "Writing the routing package",
            );
        }
        Ok(count)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn tokens_are_numbered_by_first_use_and_ignore_case_and_blanks() {
        let mut interner = TokenInterner::default();
        let values = ["A 1", " a 1 ", "", "  ", "E 40", "É", "é", "a 1", "e 40"];
        assert_eq!(
            values.map(|value| interner.token(Some(value))),
            [
                Some(0),
                Some(0),
                None,
                None,
                Some(1),
                Some(2),
                Some(3),
                Some(0),
                Some(1)
            ]
        );
        assert_eq!(interner.token(None), None);
    }

    #[test]
    fn opposing_edges_pair_as_the_road_graph_does() {
        for graph in [curved_graph(), compact_layout_graph(), grid_graph(5)] {
            let index = SharedInfoIndex::new(&graph.shared_edge_infos);
            let shared = (0..graph.graph.edge_count())
                .map(|edge| index.get(graph.graph.edge_shared_info_id(edge)).unwrap() as u32)
                .collect::<Vec<_>>();
            assert_eq!(
                opposing_edges(&graph.graph, &shared, graph.shared_edge_infos.len()),
                wayfarer_road_graph::opposing_edge_indices(&graph)
            );
        }
    }

    #[allow(deprecated)]
    #[test]
    fn stored_potentials_are_a_set_of_columns() {
        use MobilityProfile::{Default, OnFoot, Tracked, Wheeled};
        let mut slots = [NO_COLUMN; PROFILE_SLOTS];
        for (profile, column) in [(Default, 0), (Wheeled, 0), (OnFoot, 1)] {
            slots[profile_slot(profile)] = column;
        }
        let columns = |stored: StoredPotentials| stored.columns(&slots, 2);
        assert_eq!(columns(StoredPotentials::default()).unwrap(), (0b11, false));
        assert_eq!(columns(StoredPotentials::none()).unwrap(), (0, false));
        assert_eq!(columns(StoredPotentials::all()).unwrap(), (0b11, false));
        // The default leaves out a profile without a column.
        let mut drive_only = slots;
        drive_only[profile_slot(OnFoot)] = NO_COLUMN;
        assert_eq!(
            StoredPotentials::default_for(&drive_only),
            StoredPotentials::profiles([Wheeled])
        );
        assert!(StoredPotentials::default().columns(&drive_only, 1).is_err());
        assert_eq!(
            columns(StoredPotentials::profiles([OnFoot])).unwrap(),
            (0b10, false)
        );
        assert_eq!(
            columns(StoredPotentials::profiles([Default, OnFoot])).unwrap(),
            (0b11, false)
        );
        let topology = StoredPotentials(vec![StoredPotential::Set(StoredPotentialSet::Topology)]);
        assert_eq!(columns(topology).unwrap(), (0, true));
        assert!(columns(StoredPotentials::profiles([Tracked])).is_err());
        // JSON: a list of items, `[]` for none.
        let parsed: StoredPotentials =
            serde_json::from_str(r#"["topology", "all", "on_foot", "default"]"#).unwrap();
        assert_eq!(
            parsed.0,
            [
                StoredPotential::Set(StoredPotentialSet::Topology),
                StoredPotential::Set(StoredPotentialSet::All),
                StoredPotential::Profile(OnFoot),
                StoredPotential::Profile(Default),
            ]
        );
        assert_eq!(
            serde_json::to_string(&StoredPotentials::default()).unwrap(),
            r#"["wheeled","on_foot"]"#
        );
        assert!(serde_json::from_str::<StoredPotentials>(r#"["bogus"]"#).is_err());
    }

    use wayfarer_package::{DirectionalAccess, RoadType};
    use wayfarer_road_graph::{RoadGraph, RoadGraphBuilder, RoutableWay};

    use super::*;
    use wayfarer::internals::GraphAccess;

    /// The package of `graph`, opened by the engine.
    fn in_memory(graph: &RoadGraph) -> (wayfarer::RoutingPackage, PackageBuildReport) {
        let (bytes, report) = package_bytes(graph, &format_2_options()).unwrap();
        (
            wayfarer::RoutingPackage::from_bytes(&bytes).unwrap(),
            report,
        )
    }
    use wayfarer_package::{GeoPoint, directed_geometry};

    /// Curved two-way and one-way streets sharing nodes, so edges run both
    /// with and against their shared-info shapes.
    fn curved_graph() -> RoadGraph {
        let mut builder = RoadGraphBuilder::new("compact-shapes");
        let ways = [
            (
                1,
                vec![
                    (50.0, 19.9),
                    (50.0004, 19.9003),
                    (50.0011, 19.9004),
                    (50.0015, 19.9011),
                ],
                vec![Some(1), None, None, Some(2)],
                DirectionalAccess::Both,
            ),
            (
                2,
                vec![(50.0015, 19.9011), (50.0019, 19.90155), (50.0021, 19.9023)],
                vec![Some(2), None, Some(3)],
                DirectionalAccess::Forward,
            ),
            (
                3,
                vec![(50.0021, 19.9023), (50.00135, 19.90251), (50.0, 19.9)],
                vec![Some(3), None, Some(1)],
                DirectionalAccess::Both,
            ),
        ];
        for (osm_way_id, points, source_node_ids, directional_access) in ways {
            builder.push_way(RoutableWay {
                osm_way_id,
                points,
                source_node_ids,
                road_type: RoadType::Residential,
                directional_access,
                highway: Some("residential".into()),
                ..Default::default()
            });
        }
        builder.finish()
    }

    #[test]
    fn derived_and_stored_layouts_reproduce_road_graph_ids_and_geometry() {
        let road_graph = curved_graph();
        let access = GraphAccess::new(&road_graph);
        for stored in [false, true] {
            STORE_DERIVABLE.with(|flag| flag.set(stored));
            let (graph, report) = in_memory(&road_graph);
            STORE_DERIVABLE.with(|flag| flag.set(false));
            assert_eq!(!graph.file().layout().node_e7_derived, stored);
            assert!(report.shape_point_count > 2 * report.shared_info_count);
            assert_eq!(report.shape_explicit_count, 0);
            let view = graph.file().view();
            let mut shape = Vec::new();
            let mut reversed = 0;
            for edge in 0..view.edge_count as u32 {
                let edge_id = view.edge_id(edge as usize);
                assert_eq!(view.edge_for_id(edge_id), Some(edge));
                let record = access.edge_by_id(edge_id).unwrap();
                view.edge_shape(edge, &mut shape);
                let expected: Vec<GeoPoint> =
                    directed_geometry(record.shared_info, record.edge.traversal_direction);
                assert!(expected.len() >= 3);
                assert_eq!(shape, expected, "edge {edge} stored={stored}");
                reversed += usize::from(
                    view.edge_flags(edge as usize)
                        & wayfarer_package::format::EDGE_FLAG_SHAPE_REVERSED
                        != 0,
                );
            }
            assert!(reversed > 0, "some edge runs against its shape");
        }
    }

    #[test]
    fn inexact_coordinates_are_kept_exactly() {
        let mut builder = RoadGraphBuilder::new("inexact");
        builder.push_way(RoutableWay {
            osm_way_id: 1,
            points: vec![(50.0, 19.9), (50.0 + 0.1 + 0.2, 19.9 + 1.0 / 3.0)],
            road_type: RoadType::Residential,
            directional_access: DirectionalAccess::Both,
            highway: Some("residential".into()),
            ..Default::default()
        });
        let road_graph = builder.finish();
        let (graph, report) = in_memory(&road_graph);
        assert!(report.shape_inexact_count > 0);
        assert!(report.node_inexact_count > 0);
        let access = GraphAccess::new(&road_graph);
        let view = graph.file().view();
        let request = graph.file().request_view().unwrap();
        let mut shape = Vec::new();
        for edge in 0..view.edge_count as u32 {
            let record = access.edge_by_id(view.edge_id(edge as usize)).unwrap();
            view.edge_shape(edge, &mut shape);
            assert_eq!(
                shape,
                directed_geometry(record.shared_info, record.edge.traversal_direction)
            );
            let leg = request.leg_record(edge).unwrap();
            assert_eq!(leg.source.lat, record.source.lat);
            assert_eq!(leg.target.lng, record.target.lng);
        }
    }

    /// Streets with posted limits (some shared, so costing tuples repeat), a
    /// synthetic and an over-`u32` way id, steps past the end of the streets
    /// (outside the driving column's network: unlike a footway, R5
    /// never opens them) and a node that is not an E7 position.
    fn compact_layout_graph() -> RoadGraph {
        let mut builder = RoadGraphBuilder::new("compact-layout");
        let street =
            |osm_way_id: i64, points: Vec<(f64, f64)>, maxspeed: Option<&str>| RoutableWay {
                osm_way_id,
                points,
                road_type: RoadType::Residential,
                directional_access: DirectionalAccess::Both,
                highway: Some("residential".into()),
                maxspeed: maxspeed.map(Into::into),
                ..Default::default()
            };
        builder.push_way(street(1, vec![(50.0, 19.9), (50.001, 19.9)], Some("30")));
        builder.push_way(street(
            -9_000_000_000_001,
            vec![(50.001, 19.9), (50.001, 19.901)],
            Some("30"),
        ));
        builder.push_way(street(
            5_000_000_000,
            vec![(50.001, 19.901), (50.0, 19.901)],
            Some("50"),
        ));
        builder.push_way(street(
            7,
            vec![(50.0, 19.901), (50.0 + 0.0001 / 3.0, 19.901 + 0.0001 / 7.0)],
            None,
        ));
        builder.push_way(RoutableWay {
            osm_way_id: 9,
            points: vec![(50.001, 19.901), (50.002, 19.902)],
            road_type: RoadType::Path,
            directional_access: DirectionalAccess::Both,
            highway: Some("steps".into()),
            ..Default::default()
        });
        builder.finish()
    }

    #[test]
    fn compact_layout_reproduces_the_road_graph() {
        let road_graph = compact_layout_graph();
        let access = GraphAccess::new(&road_graph);
        let (graph, report) = in_memory(&road_graph);
        let view = graph.file().view();
        let request = graph.file().request_view().unwrap();
        assert!(!graph.file().edge_id_lookup_built());
        assert_eq!(report.way_id_wide_count, 2);
        assert!(report.cost_tuple_count < view.si_cost_tuple.len());
        assert_eq!(report.node_inexact_count, view.node_lat_lng_nodes.len());
        assert!(report.node_inexact_count > 0);
        for edge in 0..view.edge_count as u32 {
            let edge_id = view.edge_id(edge as usize);
            // The lookup built on first use.
            assert_eq!(view.edge_for_id(edge_id), Some(edge));
            let record = access.edge_by_id(edge_id).unwrap();
            let shared = view.edge_shared_info[edge as usize] as usize;
            let info = record.shared_info;
            assert_eq!(view.si_way.get(shared), info.osm_way_id);
            let tuple = view.cost_tuple(shared);
            assert_eq!(
                view.si_cost_flags[tuple],
                EdgeCostFlags::from_shared_info(info).0
            );
            assert_eq!(
                view.si_cost_classes[tuple],
                EdgeCostClasses::from_shared_info(info).pack()
            );
            let speed = |value: Option<f32>| value.unwrap_or(f32::NAN).to_bits();
            assert_eq!(
                view.si_speeds[tuple * 3..tuple * 3 + 3]
                    .iter()
                    .map(|value| value.to_bits())
                    .collect::<Vec<_>>(),
                [
                    speed(info.maxspeed_kph),
                    speed(info.free_flow_speed_kph),
                    speed(info.constrained_speed_kph)
                ]
            );
            let leg = request.leg_record(edge).unwrap();
            assert_eq!(leg.shared_info.osm_way_id, info.osm_way_id);
            for (node, expected) in [
                (view.edge_source(edge as usize), &record.source),
                (view.edge_target(edge as usize), &record.target),
            ] {
                let (lat, lng) = view.node_lat_lng(node);
                assert_eq!(
                    (lat.to_bits(), lng.to_bits()),
                    (expected.lat.to_bits(), expected.lng.to_bits())
                );
            }
        }
        // Ways compare by id, wide ones included.
        for left in 0..view.si_way.len() {
            for right in 0..view.si_way.len() {
                let (a, b) = (view.si_way.get(left), view.si_way.get(right));
                assert_eq!(view.si_way.same_way(left, right), a != 0 && a == b);
            }
        }
    }

    #[test]
    fn open_rejects_duplicate_edge_ids() {
        let (mut bytes, _) = package_bytes(&compact_layout_graph(), &format_2_options()).unwrap();
        let (offset, len) = PackageFile::from_bytes(&bytes)
            .unwrap()
            .section_range(Section::EdgeId);
        assert!(len >= 8);
        let first = bytes[offset..offset + 4].to_vec();
        bytes[offset + 4..offset + 8].copy_from_slice(&first);
        assert!(matches!(
            PackageFile::from_bytes(&bytes),
            Err(RoutingPackageError::Invalid(message)) if message.contains("edge ids")
        ));
    }

    /// Two streets sharing a node, one of whose ends has no OSM node and one
    /// an id above 2^32, renumbered as a compile does.
    fn source_id_graph(far_end: Option<i64>) -> RoadGraph {
        let mut builder = RoadGraphBuilder::new("source-ids");
        builder.push_way(RoutableWay {
            osm_way_id: 1,
            points: vec![(50.0, 19.9), (50.001, 19.9), (50.002, 19.9)],
            source_node_ids: vec![Some(11), Some(12), Some(13)],
            road_type: RoadType::Residential,
            ..RoutableWay::default()
        });
        builder.push_way(RoutableWay {
            osm_way_id: 2,
            points: vec![(50.002, 19.9), (50.002, 19.902), (50.003, 19.904)],
            source_node_ids: vec![Some(13), Some((7 << 32) + 5), far_end],
            road_type: RoadType::Residential,
            ..RoutableWay::default()
        });
        let mut graph = builder.finish();
        wayfarer_road_graph::enhance_road_graph(&mut graph);
        order::renumber_in_package_order(&mut graph).unwrap();
        graph
    }

    /// Format 2, which keeps the road graph's ids that the tests compare.
    fn format_2_options() -> PackageBuildOptions {
        PackageBuildOptions {
            package_format: PackageFormat::V2,
            ..PackageBuildOptions::default()
        }
    }

    fn format_3_options() -> PackageBuildOptions {
        PackageBuildOptions {
            package_format: PackageFormat::V3,
            ..PackageBuildOptions::default()
        }
    }

    /// Format 3 states every node's OSM node id and a stand-alone region;
    /// format 2 states neither.
    #[test]
    fn format_3_writes_osm_node_ids_and_its_region() {
        let graph = source_id_graph(None);
        let expected = [
            ((50.0, 19.9), Some(11)),
            ((50.002, 19.9), Some(13)),
            ((50.003, 19.904), None),
        ];
        let (bytes, _) = package_bytes(&graph, &format_3_options()).unwrap();
        let package = PackageFile::from_bytes(&bytes).unwrap();
        let view = package.view();
        assert!(package.has_osm_node_ids());
        assert_eq!(view.node_count, expected.len());
        let mut extent = [i32::MAX, i32::MAX, i32::MIN, i32::MIN];
        for node in 0..view.node_count as u32 {
            let (lat, lng) = view.node_lat_lng(node);
            let (_, id) = expected
                .iter()
                .find(|((a, b), _)| (lat - a).abs() < 1e-9 && (lng - b).abs() < 1e-9)
                .unwrap_or_else(|| panic!("node {node} at {lat}, {lng}"));
            assert_eq!(view.osm_node_id(node), *id, "node {node}");
            if let Some(id) = id {
                assert_eq!(view.nodes_with_osm_id(*id), &[node]);
            }
            let (lat_e7, lng_e7) = view.node_e7(node);
            extent = [
                extent[0].min(lat_e7),
                extent[1].min(lng_e7),
                extent[2].max(lat_e7),
                extent[3].max(lng_e7),
            ];
        }
        // Shape points are not nodes; unknown and negative ids match none.
        assert!(view.nodes_with_osm_id(12).is_empty());
        assert!(view.nodes_with_osm_id((7 << 32) + 5).is_empty());
        assert!(view.nodes_with_osm_id(-11).is_empty());
        assert_eq!(
            package.region_info(),
            Some(&RegionInfo::stand_alone(extent))
        );
        assert_eq!(extent, [500_000_000, 199_000_000, 500_030_000, 199_040_000]);

        let (bytes, _) = package_bytes(&graph, &format_2_options()).unwrap();
        let package = PackageFile::from_bytes(&bytes).unwrap();
        let view = package.view();
        assert!(!package.has_osm_node_ids());
        assert_eq!(package.region_info(), None);
        assert_eq!(view.osm_node_id(0), None);
        assert!(view.nodes_with_osm_id(11).is_empty());
    }

    /// A grid of two-way streets, big enough to cut into containers.
    fn grid_graph(side: i64) -> RoadGraph {
        let mut builder = RoadGraphBuilder::new("grid");
        let at = |row: i64, column: i64| (50.0 + 0.001 * row as f64, 19.9 + 0.0015 * column as f64);
        for line in 0..side {
            for across in [false, true] {
                let cells = (0..side)
                    .map(|k| if across { (line, k) } else { (k, line) })
                    .collect::<Vec<_>>();
                builder.push_way(RoutableWay {
                    osm_way_id: 2 * line + i64::from(across) + 1,
                    points: cells.iter().map(|(r, c)| at(*r, *c)).collect(),
                    // One node without an OSM node, as the compiler's own.
                    source_node_ids: cells
                        .iter()
                        .map(|(r, c)| Some(r * side + c + 1).filter(|id| *id != side + 2))
                        .collect(),
                    road_type: RoadType::Residential,
                    ..RoutableWay::default()
                });
            }
        }
        let mut graph = builder.finish();
        wayfarer_road_graph::enhance_road_graph(&mut graph);
        order::renumber_in_package_order(&mut graph).unwrap();
        graph
    }

    /// The writer's cut gives the bytes of the finished package cut
    /// afterwards, whether its sections are in memory or in a spill file.
    #[test]
    fn a_container_is_cut_before_the_write_as_after_it() {
        use wayfarer_package::container_map::{map_package, partition};
        let graph = grid_graph(12);
        let (bytes, _) = package_bytes(&graph, &format_3_options()).unwrap();
        let whole = PackageFile::from_bytes(&bytes).unwrap();
        let columns = whole.view().cch_search_columns;
        assert_ne!(columns, 0);
        let (map, _) = partition(&whole, 200).unwrap();
        assert!(map.containers.len() > 1);
        let map = std::sync::Arc::new(map);
        let dir = tempfile::tempdir().unwrap();
        for container in 0..map.containers.len() {
            let (cut, seam, _) = map_package(&whole, &map, container, 500).unwrap();
            let expected = wayfarer_package::region::with_search_arcs(&cut, columns).unwrap();
            let options = ContainerOptions {
                halo_m: 500,
                rule: ContainerRule::Map {
                    map: map.clone(),
                    container: container as u32,
                },
            };
            for spill in [false, true] {
                let spill = spill.then(|| {
                    std::fs::OpenOptions::new()
                        .read(true)
                        .write(true)
                        .create(true)
                        .truncate(true)
                        .open(dir.path().join("spill"))
                        .unwrap()
                });
                let (mut writer, _) = without_job(|job| {
                    build_package_from(
                        GraphSource::Borrowed(&graph),
                        &package_metadata(&graph, None),
                        &format_3_options(),
                        job,
                        spill,
                    )
                })
                .unwrap();
                let report = cut_container(&mut writer, &options, &format_3_options()).unwrap();
                assert!(writer.finish() == expected);
                assert_eq!(
                    report.portal_edges_entering + report.portal_edges_leaving,
                    seam.portal_edges.len()
                );
                assert_eq!(report.portal_bound_columns, columns);
            }
        }
    }

    /// An id at the top of the 48-bit range is stored; one past it, or a
    /// negative one, fails a format-3 compile and not a format-2 one.
    #[test]
    fn format_3_refuses_osm_node_ids_it_cannot_store() {
        let graph = source_id_graph(Some(MAX_SOURCE_NODE_ID));
        let (bytes, _) = package_bytes(&graph, &format_3_options()).unwrap();
        let package = PackageFile::from_bytes(&bytes).unwrap();
        assert_eq!(
            package.view().nodes_with_osm_id(MAX_SOURCE_NODE_ID).len(),
            1
        );
        for id in [MAX_SOURCE_NODE_ID + 1, -3] {
            let graph = source_id_graph(Some(id));
            assert!(matches!(
                package_bytes(&graph, &format_3_options()),
                Err(RoutingPackageError::Unsupported(message)) if message.contains(&id.to_string())
            ));
            package_bytes(&graph, &format_2_options()).unwrap();
        }
    }
}
