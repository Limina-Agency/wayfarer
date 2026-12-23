//! A bundle: containers compiled separately with halos
//! (`wayfarer_package::region::container_seam`), opened together, and routed
//! across (`docs/design/format-3.md`, section 6).
//!
//! Every node is owned by one container, and a route's labels live in the
//! container that owns the node they reach. A container expands only its own
//! nodes. An edge that leads to one of its stubs is a leaving portal edge;
//! the label continues in the neighbour, on the neighbour's copy of the same
//! edge (the entering portal edge with the same [`PortalRef`]), at the same
//! cost. Turn costs, restrictions and junction delays are taken in the
//! container that owns the junction, which holds both edges.
//!
//! The search is the A* of the seam prototype (module `search`) with a
//! container in each label. Its potential uses what the bundle stores: each
//! container's own CCH and its portal bounds (`PortalBound`
//! of `wayfarer_package`). For a set of targets, `D(s)` is a lower bound on
//! the cost from entering portal state `s` (the source of an entering edge,
//! about to cross it) to the targets, by a Dijkstra backwards over the
//! overlay the bounds make, starting from each container's CCH distance from
//! its entering sources to its own targets. Container `C`'s potential is
//!
//! `pi_C(v) = min(d_C(v, targets C owns), min over leaving edges l of C of
//! d_C(v, source of l) + D(state l crosses into))`,
//!
//! one CCH potential with the leaving sources as targets at their offsets.
//! It is admissible: a route from `v` either stays on nodes `C` owns, which
//! `C`'s graph holds, or leaves through a leaving edge, and every stretch it
//! spends in a container between crossings is bounded below by that
//! container's bounds. It is consistent across a crossing of edge `(u, w)`:
//! `pi_C(u) <= D(s) <= w(u, w) + pi_Q(w)`, since `D(s)` is a minimum over
//! `Q`'s CCH distances from `u`, which `Q`'s graph reaches through the edge.
//!
//! A complex restriction can span a crossing. Its automaton state is a
//! container's own; on a crossing the state is rebuilt in the neighbour by
//! replaying, on the neighbour's copies, the edges since the path's state
//! was last the root (the automaton's state depends on nothing before that).
//!
//! [`Bundle::route`] searches from both ends (module `bundle_bidir`), with
//! the package search's semantics: backward labels live in the container
//! that owns their edge's source and cross back over entering portal edges
//! onto the neighbour's leaving copy. The backward potential mirrors the
//! forward one: `E(s)`, a Dijkstra forwards over the bounds from the
//! origins, bounds the cost from the origins to entering state `s`, and
//! container `C`'s potential is one reversed CCH potential from its own
//! origins and its entering sources at their `E`. The sides use average
//! potentials, so the stopping test of the package search holds.
//! Both overlay searches are A*s guided by landmarks (`Landmarks`); they
//! stop at a radius past the route's overlay cost and cap the states they
//! didn't settle, which keeps the potentials admissible and consistent
//! (`Bundle::guidance`).
//! [`Bundle::route_forward`] is the one-directional A*, kept as a reference.

use std::cell::{OnceCell, RefCell};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use rayon::prelude::*;
use rustc_hash::FxHashMap;
use wayfarer_package::bundle::Manifest;
use wayfarer_package::bundle_landmarks::{self, StoredLandmarks};
use wayfarer_package::format::{
    GRID_BLOCK_CELLS, PackageValidation, PortalRef, RoutingPackageError,
    RoutingPackageVerification, ValidationMode, grid_block_key, lattice_cell,
};
use wayfarer_package::lat_lng_envelope_for_radius;
use wayfarer_package::request::RequestGrid;

use super::bounds::Ordered;
use super::{RegionEdge, SeamError, bundle_bidir, bundle_search, with_plain_query};
use crate::limits::MAX_CORRELATION_DISTANCE_M;
use crate::package::SearchGraph;
use crate::package::cch::{
    CchMetric, CchPotential, CchTopology, POTENTIAL_MARGIN, PotentialScratch,
};
use crate::package::columns::{ColumnHandle, PotentialBase};
use crate::package::search::analysis::resolve_location;
use crate::package::search::{
    SearchCounters, SearchOutcome, SearchPath, SearchQuery, approach_costs, run as run_package,
};
use crate::types::{CompactEdgeHint, CorrelatedLocation, MobilityProfile, RouteCostingOptions};
use crate::{GeoPoint, RoutePackageMemoryProfile, RoutingEngine, RoutingPackage, SnapRequest};

/// Offsets are lowered by this share against rounding, as the seam
/// prototype's.
const OFFSET_MARGIN: f64 = 1.0 - 1e-9;

/// The overlay's radius past its estimate of the route's cost (see
/// [`Bundle::guidance`]): this share of the estimate, plus
/// [`RADIUS_SLACK`] in the column's metric. Any radius keeps routes exact;
/// past it a state's bound is the landmarks' rather than the overlay's, so
/// one under the route's cost only weakens the potentials. At 1.05 every
/// search settled the same edges as with the overlay to 1.25 on 1,000
/// Poland routes over 246 containers (wheeled and on foot) and 286 car
/// routes across Europe's 297. At 1.0, 83 of 200 Poland routes settled
/// more (all on foot), and 10 of 250 random European ones (one 4.5 times
/// as many edges).
const RADIUS_FACTOR: f64 = 1.05;
const RADIUS_SLACK: f64 = 600.0;

/// Landmarks the overlay chooses per column ([`Landmarks`]).
const LANDMARK_COUNT: usize = 16;

/// Landmarks a route's overlay uses per side ([`LandmarkBound`]).
const ACTIVE_LANDMARKS: usize = 4;

/// States tried for one that reaches most of the overlay, to choose the
/// landmarks from.
const START_ATTEMPTS: usize = 8;

/// How [`Bundle::choose_landmarks`] chooses and measures: raise it with any
/// change that gives other landmarks or distances, so that files written
/// before are measured again ([`Bundle::store_landmarks`]).
const LANDMARK_RULE: u32 = 1;

/// The landmarks' bounds are lowered by this share against rounding.
const HEURISTIC_MARGIN: f64 = 1.0 - 1e-9;

/// No entering state (a leaving edge no neighbour lists).
const NO_STATE: u32 = u32::MAX;

/// Bytes of per-container route memory (potential scratch and label pages)
/// a pooled route state keeps between routes by default; see
/// [`Bundle::set_kept_state_bytes`]. The same as a desktop package keeps
/// per pooled search state.
pub const DEFAULT_KEPT_STATE_BYTES: usize = 64 << 20;

/// Why a bundle could not be opened or a bundle route could not run.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum BundleError {
    #[error(transparent)]
    Package(#[from] RoutingPackageError),
    /// The manifest is unreadable, or names packages that changed.
    #[error("manifest: {0}")]
    Manifest(String),
    /// The packages are not the containers of one bundle.
    #[error("not a bundle: {0}")]
    NotABundle(String),
    /// A container stores no portal bounds for the profile's column.
    #[error("region {region} stores no portal bounds for column {column}")]
    NoBounds { region: usize, column: usize },
    /// A location names a region the bundle doesn't have.
    #[error("no region {0}")]
    NoRegion(usize),
    #[error(transparent)]
    Query(#[from] SeamError),
}

/// A location on one container's edge (an edge of
/// [`Bundle::package`]`(region)`).
#[derive(Debug, Clone, PartialEq)]
pub struct BundleLocation {
    pub region: usize,
    pub location: CorrelatedLocation,
}

/// A route across a bundle's containers ([`Bundle::route`]), or a single
/// package's ([`package_route`]).
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct BundlePath {
    /// Without approach costs (`LegResult::cost`).
    pub cost: f64,
    /// With the approach costs of the chosen candidates, which the searches
    /// minimise: compare these.
    pub total_cost: f64,
    pub distance_m: f64,
    pub duration_s: f64,
    /// The edges, destination edge last, each in the container that owns
    /// its source.
    pub edges: Vec<RegionEdge>,
    /// The same edges by OSM way and nodes, the same in every package.
    pub edge_refs: Vec<PortalRef>,
    pub origin_index: usize,
    pub destination_index: usize,
    /// Consecutive edges in different containers.
    pub portal_crossings: usize,
    pub settled_edge_count: usize,
    pub visited_edge_count: usize,
    /// The bundle search's own counts (`None` for [`package_route`]).
    pub bundle: Option<BundleQueryStats>,
}

/// What one bundle route did besides the search.
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct BundleQueryStats {
    /// Containers whose forward potential holds a target or reaches one
    /// over the overlay.
    pub guided_region_count: usize,
    /// Entering portal states the overlay reached (both directions).
    pub reached_state_count: usize,
    /// The overlay and the potentials' set-up, microseconds.
    pub overlay_us: f64,
    /// The search, microseconds.
    pub search_us: f64,
    /// Edges the two-directional search settled forwards (the rest it
    /// settled backwards); `None` for the forward search.
    pub forward_settled_count: Option<usize>,
    /// Labels that crossed into a neighbour.
    pub crossing_count: usize,
    /// Crossings whose restriction state was replayed in the neighbour.
    pub replayed_count: usize,
    /// Replays with an edge the neighbour doesn't hold (the state restarts
    /// at the root there).
    pub unresolved_replay_count: usize,
    /// Leaving edges reached that no neighbour lists.
    pub unmatched_crossing_count: usize,
}

/// One container of a bundle, and its portals.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct BundleRegionSummary {
    pub region_id: String,
    pub node_count: usize,
    pub owned_node_count: usize,
    pub portal_edges_entering: usize,
    pub portal_edges_leaving: usize,
    /// Leaving portal edges a neighbour lists as entering.
    pub matched_leaving: usize,
    /// The columns whose portal bounds the package stores.
    pub portal_bound_columns: Vec<usize>,
    /// The checks the package's open ran (see [`BundleValidation`]).
    pub validation: ValidationMode,
}

/// The checks [`Bundle::open_with`] runs on each package.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum BundleValidation {
    /// Every check of [`RoutingPackage::open`] on every package. Those read
    /// most of each file: on Europe's 297 containers (50.5 GB) about 50 s
    /// and 30 to 40 GB read on every open.
    #[default]
    Full,
    /// Trust tokens from [`Bundle::verify`], by package path as the
    /// manifest names it. A package whose token still matches its file
    /// opens with [`PackageValidation::Trusted`]'s checks, O(cells) rather
    /// than O(file), those of its sections run by the first route that
    /// reaches the container ([`RoutingPackage::open_deferred`]): the open
    /// reads each package's header, tables and portals only, and a route
    /// fails when a check does. One without a token, or whose token no
    /// longer matches, opens with every check.
    Trusted(BTreeMap<String, String>),
}

/// What [`Bundle::verify`] checked: each package, by path as the manifest
/// names it, in manifest order.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct BundleVerification {
    pub regions: Vec<(String, RoutingPackageVerification)>,
}

impl BundleVerification {
    /// The trust tokens for [`BundleValidation::Trusted`] (packages whose
    /// verify gave one).
    pub fn trust_tokens(&self) -> BTreeMap<String, String> {
        self.regions
            .iter()
            .filter_map(|(path, verified)| Some((path.clone(), verified.trust_token.clone()?)))
            .collect()
    }
}

/// What a bundle holds for routes besides its packages' mappings
/// ([`Bundle::memory`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct BundleMemory {
    /// Route states pooled between routes (one per route run at once, up
    /// to a few).
    pub pooled_states: usize,
    /// Bytes the pooled states keep for containers between routes:
    /// potential scratch and the search's label pages, at most
    /// [`Bundle::kept_state_bytes`] each after a route.
    pub state_bytes: usize,
    /// Containers some pooled state keeps memory for.
    pub containers_held: usize,
    /// Bytes each pooled state holds whatever routes ran: per container,
    /// the label pages' directories and the shared empty pages.
    pub state_fixed_bytes: usize,
    /// Portal bounds transposed for the forward overlay, per container
    /// and column on first use (at most the size of the stored bounds).
    pub transposed_bytes: usize,
    /// The overlay's landmarks: per column on first use, 16 bytes per
    /// overlay state and landmark.
    pub landmark_bytes: usize,
}

/// Per-container memory of one route, pooled between routes: built as a
/// route reaches each container, and kept for the containers the latest
/// routes used, up to a byte budget.
struct RouteState {
    /// Potential scratch (forward, backward), paged by rank.
    scratch: Vec<[PotentialScratch; 2]>,
    /// The two-directional search's label slots and bound caches.
    search: Vec<bundle_bidir::RegionState>,
    /// By container: the route (counting `routes`) that last used it.
    last_used: Vec<u64>,
    routes: u64,
}

impl RouteState {
    fn new(views: &[SearchGraph<'_>]) -> Self {
        Self {
            scratch: views
                .iter()
                .map(|_| [PotentialScratch::paged(), PotentialScratch::paged()])
                .collect(),
            search: views
                .iter()
                .map(|view| bundle_bidir::RegionState::new(view.edge_count, view.node_count))
                .collect(),
            last_used: vec![0; views.len()],
            routes: 0,
        }
    }

    /// Bytes kept for container `at`.
    fn held(&self, at: usize) -> usize {
        self.scratch[at]
            .iter()
            .map(PotentialScratch::held_bytes)
            .sum::<usize>()
            + self.search[at].page_bytes()
    }

    fn free(&mut self, at: usize) {
        self.scratch[at].iter_mut().for_each(PotentialScratch::free);
        self.search[at].release();
    }

    /// After a route that used the containers `used` marks (and those
    /// whose search state was written): frees the containers used least
    /// recently, largest first among equals, until at most `keep` bytes
    /// are held.
    fn trim(&mut self, mut used: Vec<bool>, keep: usize) {
        self.routes += 1;
        for (at, search) in self.search.iter_mut().enumerate() {
            used[at] |= search.take_used();
        }
        let mut held = Vec::new();
        let mut total = 0;
        for (at, used) in used.into_iter().enumerate() {
            if used {
                self.last_used[at] = self.routes;
            }
            let bytes = self.held(at);
            if bytes > 0 {
                total += bytes;
                held.push((self.last_used[at], Reverse(bytes), at));
            }
        }
        if total <= keep {
            return;
        }
        held.sort_unstable();
        for (_, Reverse(bytes), at) in held {
            if total <= keep {
                break;
            }
            self.free(at);
            total -= bytes;
        }
    }
}

pub(super) struct Region {
    pub(super) package: Arc<RoutingPackage>,
    engine: RoutingEngine,
    region_id: [u8; 16],
    /// Portal edges (package edges), entering and leaving, in
    /// `PortalEdge` order (sorted by edge): the rows and columns of the
    /// portal bounds.
    entering: Vec<u32>,
    leaving: Vec<u32>,
    /// The sources of `entering` and of `leaving`, read on first use
    /// ([`Self::sources`]).
    sources: OnceLock<PortalSources>,
    /// By leaving column: the region and entering row it crosses into.
    crosses_into: Vec<Option<(usize, usize)>>,
    /// By entering row: the region and leaving column it comes from.
    comes_from: Vec<Option<(usize, usize)>>,
    /// By leaving column: the overlay state it crosses into
    /// ([`Bundle::first_state`] plus the row), or [`NO_STATE`].
    crosses_into_state: Vec<u32>,
    /// By column: the portal bounds transposed (leaving × entering), for
    /// the forward overlay's walk down a column, made on first use.
    transposed: Box<[OnceLock<Box<[f32]>>]>,
}

/// The source nodes of a container's portal edges.
struct PortalSources {
    entering: Vec<u32>,
    leaving: Vec<u32>,
}

impl Region {
    /// The portal edges' sources. Finding them reads the edges' twins all
    /// over the package, so opening a bundle leaves it to the first route
    /// that needs the container's.
    fn sources(&self) -> &PortalSources {
        self.sources.get_or_init(|| {
            let view = self.package.file().view();
            // Side by side: on a cold package each waits for the disk.
            let of = |edges: &[u32]| {
                edges
                    .par_iter()
                    .with_min_len(16)
                    .map(|edge| view.edge_source(*edge as usize))
                    .collect()
            };
            PortalSources {
                entering: of(&self.entering),
                leaving: of(&self.leaving),
            }
        })
    }

    fn summary(&self) -> BundleRegionSummary {
        let view = self.package.file().view();
        BundleRegionSummary {
            region_id: hex(&self.region_id),
            node_count: view.node_count,
            owned_node_count: view.node_count - view.stub_count(),
            portal_edges_entering: self.entering.len(),
            portal_edges_leaving: self.leaving.len(),
            matched_leaving: self.crosses_into.iter().flatten().count(),
            portal_bound_columns: (0..32)
                .filter(|column| view.portal_bound_columns & (1 << column) != 0)
                .collect(),
            validation: self.package.validation(),
        }
    }
}

/// One side of a container's portal edges, as [`Bundle::new`] matches them:
/// the package edges and their references.
#[derive(Default)]
struct PortalSide {
    edges: Vec<u32>,
    refs: Vec<PortalRef>,
}

/// `view`'s portal edges, entering and leaving.
fn portal_sides(view: &wayfarer_package::format::Sections<'_>) -> [PortalSide; 2] {
    let mut sides = <[PortalSide; 2]>::default();
    for index in 0..view.portal_edge_count() {
        let portal = view.portal_edge(index);
        let side = &mut sides[usize::from(!portal.entering())];
        side.edges.push(portal.edge);
        side.refs.push(view.portal_ref(index));
    }
    sides
}

/// Containers of one bundle, opened together (see the module docs).
pub struct Bundle {
    pub(super) regions: Vec<Region>,
    /// Per-container route memory, pooled ([`RouteState`]).
    states: Mutex<Vec<RouteState>>,
    /// What each pooled state keeps after a route
    /// ([`Self::set_kept_state_bytes`]).
    kept_state_bytes: AtomicUsize,
    /// The overlay's states (entering portal edges) numbered across the
    /// containers: container `r`'s rows from `first_state[r]`; one more
    /// entry holds the count.
    first_state: Vec<u32>,
    /// By overlay state: its container.
    state_region: Vec<u32>,
    /// The overlay's labels and heaps, pooled.
    overlay: Mutex<Vec<OverlayLabels>>,
    /// By column: the overlay's landmarks, read or chosen on first use.
    landmarks: Box<[OnceLock<Landmarks>]>,
    /// The manifest the bundle opened from, which its stored landmarks sit
    /// beside ([`Self::store_landmarks`]).
    manifest: Option<PathBuf>,
    /// Which containers' request grids cover each grid block, made on the
    /// first snap ([`Self::containers_near`]).
    snap_index: OnceLock<SnapIndex>,
}

/// The request grid blocks ([`GRID_BLOCK_CELLS`]² lattice cells, about 24 by
/// 15 km at 50° N) each container's grid covers, for finding the containers
/// near a point without reading every container's grid
/// ([`Bundle::containers_near`]).
struct SnapIndex {
    /// By grid spacing (one in practice).
    lattices: Vec<SnapLattice>,
    /// Containers without a lattice grid (format 2's dense grid), checked
    /// for every point.
    unindexed: Vec<u32>,
}

/// The containers whose request grids have one spacing ([`SnapIndex`]).
struct SnapLattice {
    /// Cell spacing in lattice ticks, (latitude, longitude).
    spacing: [u32; 2],
    /// `(block key, container)` per block a container's grid covers,
    /// sorted.
    blocks: Vec<(u64, u32)>,
}

impl SnapIndex {
    fn new(regions: &[Region]) -> Self {
        let covered = regions
            .par_iter()
            .map(|region| match region.package.file().request_grid() {
                Some(RequestGrid::Lattice {
                    spacing, blocks, ..
                }) => Some((
                    spacing,
                    blocks
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|block| block[0])
                        .collect(),
                )),
                _ => None,
            })
            .collect::<Vec<Option<([u32; 2], Vec<u64>)>>>();
        let mut lattices = Vec::<SnapLattice>::new();
        let mut unindexed = Vec::new();
        for (at, covered) in covered.into_iter().enumerate() {
            let Some((spacing, keys)) = covered else {
                unindexed.push(at as u32);
                continue;
            };
            let at_spacing = match lattices.iter().position(|other| other.spacing == spacing) {
                Some(found) => found,
                None => {
                    lattices.push(SnapLattice {
                        spacing,
                        blocks: Vec::new(),
                    });
                    lattices.len() - 1
                }
            };
            lattices[at_spacing]
                .blocks
                .extend(keys.into_iter().map(|key| (key, at as u32)));
        }
        for lattice in &mut lattices {
            lattice.blocks.sort_unstable();
        }
        Self {
            lattices,
            unindexed,
        }
    }

    /// The containers whose grid covers a block that meets the box, or that
    /// have no lattice grid, ascending: the only ones whose grid lists an
    /// entry in a cell meeting the box (`RequestGrid::entries_in` reads the
    /// same blocks).
    fn covering(&self, min_lat: f64, min_lng: f64, max_lat: f64, max_lng: f64) -> Vec<usize> {
        let side = GRID_BLOCK_CELLS as i32;
        let mut found = self
            .unindexed
            .iter()
            .map(|at| *at as usize)
            .collect::<Vec<_>>();
        for SnapLattice { spacing, blocks } in &self.lattices {
            let rows = lattice_cell(min_lat, spacing[0]).div_euclid(side)
                ..=lattice_cell(max_lat, spacing[0]).div_euclid(side);
            let cols = lattice_cell(min_lng, spacing[1]).div_euclid(side)
                ..=lattice_cell(max_lng, spacing[1]).div_euclid(side);
            for row in rows {
                for col in cols.clone() {
                    let key = grid_block_key(row, col);
                    let first = blocks.partition_point(|(other, _)| *other < key);
                    found.extend(
                        blocks[first..]
                            .iter()
                            .take_while(|(other, _)| *other == key)
                            .map(|(_, at)| *at as usize),
                    );
                }
            }
        }
        found.sort_unstable();
        found.dedup();
        found
    }
}

/// Route states a bundle pools at most (more routes at once allocate their
/// own and drop them).
const POOLED_STATES: usize = 8;

fn read_manifest(manifest: &Path) -> Result<Manifest, BundleError> {
    let text = std::fs::read_to_string(manifest)
        .map_err(|error| BundleError::Manifest(format!("{}: {error}", manifest.display())))?;
    let parsed: Manifest =
        serde_json::from_str(&text).map_err(|error| BundleError::Manifest(error.to_string()))?;
    if parsed.manifest_version != 1 {
        return Err(BundleError::Manifest(format!(
            "manifest version {} (this build reads 1)",
            parsed.manifest_version
        )));
    }
    Ok(parsed)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

impl Bundle {
    /// The bundle of `packages`: containers of one bundle with distinct
    /// region ids and portal edges, matched by reference. Prepares each
    /// package's potentials.
    pub fn new(packages: Vec<Arc<RoutingPackage>>) -> Result<Self, BundleError> {
        if packages.is_empty() || packages.len() > usize::from(u16::MAX) + 1 {
            return Err(BundleError::NotABundle(format!(
                "{} packages (1 to 65,536)",
                packages.len()
            )));
        }
        // Each container's portal sections, read side by side: a cold open
        // waits for the disk here.
        let portals = packages
            .par_iter()
            .map(|package| portal_sides(&package.file().view()))
            .collect::<Vec<_>>();
        let mut bundle_id = None;
        let mut entering_at = FxHashMap::<PortalRef, (usize, usize)>::default();
        entering_at.reserve(
            portals
                .iter()
                .map(|[entering, _]| entering.refs.len())
                .sum(),
        );
        let mut leaving_refs = Vec::with_capacity(packages.len());
        let mut regions = Vec::with_capacity(packages.len());
        for (at, (package, [entering, leaving])) in packages.into_iter().zip(portals).enumerate() {
            let info = package
                .file()
                .region_info()
                .filter(|_| !entering.edges.is_empty() || !leaving.edges.is_empty())
                .ok_or_else(|| {
                    BundleError::NotABundle(format!("package {at} is not a region with portals"))
                })?;
            if *bundle_id.get_or_insert(info.bundle_id) != info.bundle_id {
                return Err(BundleError::NotABundle(format!(
                    "package {at} is in another bundle"
                )));
            }
            if package.prepare_potentials().is_none() {
                return Err(SeamError::NoPotentials.into());
            }
            for (row, reference) in entering.refs.iter().enumerate() {
                entering_at.entry(*reference).or_insert((at, row));
            }
            regions.push(Region {
                region_id: info.region_id,
                sources: OnceLock::new(),
                crosses_into: vec![None; leaving.edges.len()],
                comes_from: vec![None; entering.edges.len()],
                crosses_into_state: vec![NO_STATE; leaving.edges.len()],
                entering: entering.edges,
                leaving: leaving.edges,
                transposed: (0..32).map(|_| OnceLock::new()).collect(),
                engine: RoutingEngine::from_package(package.clone()),
                package,
            });
            leaving_refs.push(leaving.refs);
        }
        let mut ids = regions.iter().map(|r| r.region_id).collect::<Vec<_>>();
        ids.sort_unstable();
        if ids.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(BundleError::NotABundle(
                "two packages share a region id".into(),
            ));
        }
        for (at, refs) in leaving_refs.iter().enumerate() {
            for (column, reference) in refs.iter().enumerate() {
                let Some((into, row)) = entering_at
                    .get(reference)
                    .copied()
                    .filter(|(other, _)| *other != at)
                else {
                    continue;
                };
                regions[at].crosses_into[column] = Some((into, row));
                regions[into].comes_from[row] = Some((at, column));
            }
        }
        let mut first_state = Vec::with_capacity(regions.len() + 1);
        let mut state_region = Vec::new();
        for (at, region) in regions.iter().enumerate() {
            first_state.push(state_region.len() as u32);
            state_region.extend(std::iter::repeat_n(at as u32, region.entering.len()));
        }
        first_state.push(state_region.len() as u32);
        for region in &mut regions {
            region.crosses_into_state = region
                .crosses_into
                .iter()
                .map(|into| into.map_or(NO_STATE, |(into, row)| first_state[into] + row as u32))
                .collect();
        }
        Ok(Self {
            regions,
            states: Mutex::new(Vec::new()),
            kept_state_bytes: AtomicUsize::new(DEFAULT_KEPT_STATE_BYTES),
            first_state,
            state_region,
            overlay: Mutex::new(Vec::new()),
            landmarks: (0..32).map(|_| OnceLock::new()).collect(),
            manifest: None,
            snap_index: OnceLock::new(),
        })
    }

    /// The bundle a manifest (`wayfarer bundle`) names: its packages,
    /// opened from paths relative to the manifest, must have the dataset and
    /// content hashes it records. Every package is checked in full
    /// ([`BundleValidation::Full`]); see [`Self::open_with`].
    pub fn open(manifest: &Path) -> Result<Self, BundleError> {
        Self::open_with(manifest, &BundleValidation::Full)
    }

    /// [`Self::open`] with the checks `validation` names. The packages open
    /// side by side.
    pub fn open_with(manifest: &Path, validation: &BundleValidation) -> Result<Self, BundleError> {
        let parsed = read_manifest(manifest)?;
        let base = manifest.parent().unwrap_or(Path::new("."));
        let packages = parsed
            .regions
            .par_iter()
            .map(|region| {
                let checks = match validation {
                    BundleValidation::Trusted(tokens) => tokens
                        .get(&region.path)
                        .map_or(PackageValidation::Full, |token| {
                            PackageValidation::Trusted(token.clone())
                        }),
                    BundleValidation::Full => PackageValidation::Full,
                };
                let package = RoutingPackage::open_deferred(
                    &base.join(&region.path),
                    RoutePackageMemoryProfile::Desktop,
                    &checks,
                )?;
                if package.dataset_hash() != region.dataset_hash
                    || package.content_hash() != region.content_hash
                {
                    return Err(BundleError::Manifest(format!(
                        "{} changed since the manifest was written",
                        region.path
                    )));
                }
                Ok(Arc::new(package))
            })
            .collect::<Result<Vec<_>, BundleError>>()?;
        let mut bundle = Self::new(packages)?;
        bundle.manifest = Some(manifest.to_path_buf());
        for (region, entry) in bundle.regions.iter().zip(&parsed.regions) {
            if hex(&region.region_id) != entry.region_id {
                return Err(BundleError::Manifest(format!(
                    "{} is region {}, not {}",
                    entry.path,
                    hex(&region.region_id),
                    entry.region_id
                )));
            }
        }
        Ok(bundle)
    }

    /// Checks every package of a manifest end to end
    /// ([`RoutingPackage::verify`]: reads each file once, side by side) and
    /// that each still has the hashes the manifest records. Its
    /// [`BundleVerification::trust_tokens`] let later opens skip the checks
    /// ([`BundleValidation::Trusted`]).
    pub fn verify(manifest: &Path) -> Result<BundleVerification, BundleError> {
        let parsed = read_manifest(manifest)?;
        let base = manifest.parent().unwrap_or(Path::new("."));
        let regions = parsed
            .regions
            .par_iter()
            .map(|region| {
                let verified = RoutingPackage::verify(&base.join(&region.path))?;
                if verified.dataset_hash != region.dataset_hash
                    || verified.content_hash != region.content_hash
                {
                    return Err(BundleError::Manifest(format!(
                        "{} changed since the manifest was written",
                        region.path
                    )));
                }
                Ok((region.path.clone(), verified))
            })
            .collect::<Result<Vec<_>, BundleError>>()?;
        Ok(BundleVerification { regions })
    }

    pub fn region_count(&self) -> usize {
        self.regions.len()
    }

    /// Bytes of per-container route memory each pooled route state keeps
    /// after a route ([`DEFAULT_KEPT_STATE_BYTES`] unless set).
    pub fn kept_state_bytes(&self) -> usize {
        self.kept_state_bytes.load(Ordering::Relaxed)
    }

    /// Sets [`Self::kept_state_bytes`]. A route builds what it needs in each
    /// container it reaches whatever this is; after it, each pooled state
    /// frees the containers used least recently until it holds at most
    /// `bytes`. More keeps repeated routes in the same containers from
    /// building their memory again; 0 frees it all after each route.
    pub fn set_kept_state_bytes(&self, bytes: usize) {
        self.kept_state_bytes.store(bytes, Ordering::Relaxed);
    }

    /// What the bundle holds for routes besides the packages' mappings.
    pub fn memory(&self) -> BundleMemory {
        let mut memory = BundleMemory::default();
        if let Ok(states) = self.states.lock() {
            let mut held = vec![false; self.regions.len()];
            memory.pooled_states = states.len();
            for state in states.iter() {
                for (at, held) in held.iter_mut().enumerate() {
                    let bytes = state.held(at);
                    memory.state_bytes += bytes;
                    *held |= bytes > 0;
                }
                memory.state_fixed_bytes += state
                    .search
                    .iter()
                    .map(bundle_bidir::RegionState::fixed_bytes)
                    .sum::<usize>();
            }
            memory.containers_held = held.iter().filter(|held| **held).count();
        }
        memory.transposed_bytes = self
            .regions
            .iter()
            .flat_map(|region| region.transposed.iter())
            .filter_map(OnceLock::get)
            .map(|bounds| bounds.len() * size_of::<f32>())
            .sum();
        memory.landmark_bytes = self
            .landmarks
            .iter()
            .filter_map(OnceLock::get)
            .map(Landmarks::bytes)
            .sum();
        memory
    }

    /// Reads or chooses the overlay's landmarks for `profile`'s column now,
    /// rather than on the column's first route, and returns how long that
    /// took in milliseconds (zero if they were there before). Choosing them
    /// takes a few whole-bundle Dijkstras over the overlay; those
    /// [`Self::store_landmarks`] stored are read instead.
    pub fn prepare_overlay(&self, profile: MobilityProfile) -> Result<f64, BundleError> {
        let (column, bounds) = self.overlay_column(profile)?;
        if self.landmarks[column].get().is_some() {
            return Ok(0.0);
        }
        Ok(self.landmarks(column, &bounds).build_ms)
    }

    /// Stores the overlay's landmarks for `profile`'s column in a file
    /// beside the manifest the bundle opened from
    /// ([`bundle_landmarks::path`], 16 bytes per overlay state and landmark:
    /// 18 MB for Europe's 297 containers), so that later opens read them on
    /// the column's first route instead of choosing them, and returns its
    /// path. Meant to run once, after [`Self::verify`]. Routes are the same
    /// either way. A file measured on other packages (one container
    /// rebuilt, say) or damaged is ignored.
    pub fn store_landmarks(&self, profile: MobilityProfile) -> Result<PathBuf, BundleError> {
        let Some(manifest) = &self.manifest else {
            return Err(BundleError::Manifest(
                "the bundle was not opened from a manifest to store landmarks beside".into(),
            ));
        };
        let (column, bounds) = self.overlay_column(profile)?;
        let landmarks = self.landmarks(column, &bounds);
        let path = bundle_landmarks::path(manifest, column);
        landmarks
            .distances
            .write(&path, &self.landmark_key(column), self.state_region.len())
            .map_err(RoutingPackageError::Io)?;
        Ok(path)
    }

    /// The column `profile`'s plain routes use, the same in every
    /// container, and each container's portal bounds for it.
    fn overlay_column(
        &self,
        profile: MobilityProfile,
    ) -> Result<(usize, Vec<&[f32]>), BundleError> {
        let mut column = None;
        let mut bounds = Vec::with_capacity(self.regions.len());
        for (at, region) in self.regions.iter().enumerate() {
            let handle = region.package.request_column_sar(
                profile,
                &RouteCostingOptions::default(),
                true,
                None,
            );
            let view = region.package.view();
            let stored = match (&handle, handle.column(&view).potential) {
                (ColumnHandle::Stored { .. }, Some((PotentialBase::Stored(stored), _))) => stored,
                _ => return Err(SeamError::UnsupportedProfile.into()),
            };
            if *column.get_or_insert(stored) != stored {
                return Err(SeamError::UnsupportedProfile.into());
            }
            bounds.push(region.package.file().view().portal_bounds(stored).ok_or(
                BundleError::NoBounds {
                    region: at,
                    column: stored,
                },
            )?);
        }
        Ok((column.expect("a region"), bounds))
    }

    /// What `column`'s stored landmarks must have been measured on.
    fn landmark_key(&self, column: usize) -> [u8; 32] {
        bundle_landmarks::key(
            column,
            LANDMARK_RULE,
            self.regions.iter().map(|region| {
                (
                    &region.region_id,
                    region.package.content_hash(),
                    region.entering.len(),
                )
            }),
        )
    }

    /// Container `region`'s package. A trusted open leaves the checks of
    /// its sections to the first route through it: run
    /// [`RoutingPackage::check_deferred`] before routing on it alone.
    pub fn package(&self, region: usize) -> &Arc<RoutingPackage> {
        &self.regions[region].package
    }

    /// The containers and how their portals matched.
    pub fn summary(&self) -> Vec<BundleRegionSummary> {
        self.regions.iter().map(Region::summary).collect()
    }

    /// The container that owns the source of the edge `reference` names,
    /// and the edge there.
    pub fn locate(&self, reference: PortalRef) -> Option<RegionEdge> {
        self.regions.iter().enumerate().find_map(|(at, region)| {
            let view = region.package.file().view();
            view.edges_of_portal_ref(reference)
                .into_iter()
                .find(|edge| !view.is_stub(view.edge_source(*edge as usize)))
                .map(|edge| RegionEdge {
                    region: at as u16,
                    edge,
                })
        })
    }

    /// The same location in the bundle as `location` on `package` (a
    /// package of the same extract), on the container that owns its edge's
    /// source; `None` when no container holds that edge.
    pub fn translate(
        &self,
        package: &RoutingPackage,
        location: &CorrelatedLocation,
    ) -> Option<BundleLocation> {
        let view = package.view();
        let edge = resolve_location(view, location)?;
        let found = self.regions.iter().enumerate().find_map(|(at, region)| {
            let there = region.package.file().view();
            let copy = find_edge(&view, edge, &there)?;
            (!there.is_stub(there.edge_source(copy as usize))).then_some(RegionEdge {
                region: at as u16,
                edge: copy,
            })
        })?;
        Some(self.location_on(found, location))
    }

    /// `location` moved onto container edge `edge`.
    fn location_on(&self, edge: RegionEdge, location: &CorrelatedLocation) -> BundleLocation {
        let region = usize::from(edge.region);
        let view = self.regions[region].package.file().view();
        let mut location = location.clone();
        location.edge_id = view.edge_id(edge.edge as usize);
        location.compact_edge = CompactEdgeHint::of(edge.edge as usize);
        BundleLocation { region, location }
    }

    /// Snaps a point in every container, keeping the candidates on edges
    /// whose source the container owns, nearest first. Only the containers
    /// [`Self::containers_near`] finds for the request's radius are read:
    /// the others hold no such candidate, so the result is
    /// [`Self::snap_in`] over every container.
    pub fn snap(&self, request: &SnapRequest) -> Vec<BundleLocation> {
        self.snap_in(
            self.containers_near(request.point, request.radius_m()),
            request,
        )
    }

    /// The containers, ascending, that may hold an edge whose source they
    /// own within `radius_m` of `point` (clamped as a snap clamps it): those
    /// whose request grid lists, in a cell the snap's window meets, an edge
    /// with an end they own. Every edge a snap there considers runs over
    /// such an entry's shared info and starts at one of its ends, so no
    /// other container has a candidate [`Self::snap`] keeps.
    ///
    /// The first call lists the grid blocks each container covers (16 bytes
    /// a block; 57 KB for Poland's 255 containers). After that a point
    /// reads the grid cells under its window, the entries' end nodes and
    /// their owner bits in the containers whose blocks it meets, and keeps
    /// one or two (on Poland 1.03 a snap at 75 m, 1.29 at 1 km).
    pub fn containers_near(&self, point: GeoPoint, radius_m: u32) -> Vec<usize> {
        let radius_m = radius_m.min(MAX_CORRELATION_DISTANCE_M);
        let (min_lat, min_lng, max_lat, max_lng) = lat_lng_envelope_for_radius(point, radius_m);
        let index = self
            .snap_index
            .get_or_init(|| SnapIndex::new(&self.regions));
        let mut found = index.covering(min_lat, min_lng, max_lat, max_lng);
        found.retain(|at| {
            let file = self.regions[*at].package.file();
            let view = file.view();
            let Some(request) = file.request_view() else {
                return true;
            };
            request
                .grid_entries_in(min_lat, min_lng, max_lat, max_lng)
                .into_iter()
                .any(|entry| {
                    let entry = entry as usize;
                    !view.is_stub(view.edge_source(entry)) || !view.is_stub(view.edge_target[entry])
                })
        });
        found
    }

    /// [`Self::snap`] in the containers `regions` only: the others'
    /// spatial indexes are not read. Regions out of range are skipped.
    pub fn snap_in(
        &self,
        regions: impl IntoIterator<Item = usize>,
        request: &SnapRequest,
    ) -> Vec<BundleLocation> {
        let mut found = Vec::new();
        for at in regions {
            let Some(region) = self.regions.get(at) else {
                continue;
            };
            let view = region.package.view();
            for candidate in region.engine.snap(request.clone()).candidates {
                let Some(edge) = resolve_location(view, &candidate) else {
                    continue;
                };
                if !view.is_stub(view.edge_source(edge as usize)) {
                    found.push(BundleLocation {
                        region: at,
                        location: candidate,
                    });
                }
            }
        }
        found.sort_by(|a, b| {
            a.location
                .distance_m
                .total_cmp(&b.location.distance_m)
                .then(a.region.cmp(&b.region))
        });
        found
    }

    /// Where leaving edge `edge` of `region` crosses into: the neighbour and
    /// its copy of the edge.
    pub(super) fn cross(&self, region: usize, edge: u32) -> Option<(usize, u32)> {
        let here = &self.regions[region];
        let column = here.leaving.binary_search(&edge).ok()?;
        let (into, row) = here.crosses_into[column]?;
        Some((into, self.regions[into].entering[row]))
    }

    /// Where entering edge `edge` of `region` comes from: the neighbour and
    /// its copy of the edge.
    pub(super) fn cross_back(&self, region: usize, edge: u32) -> Option<(usize, u32)> {
        let here = &self.regions[region];
        let row = here.entering.binary_search(&edge).ok()?;
        let (from, column) = here.comes_from[row]?;
        Some((from, self.regions[from].leaving[column]))
    }

    /// Edge `edge` of container `from` in container `to`.
    pub(super) fn same_edge(&self, from: usize, edge: u32, to: usize) -> Option<u32> {
        find_edge(
            &self.regions[from].package.file().view(),
            edge,
            &self.regions[to].package.file().view(),
        )
    }

    /// The best route from one of `origins` to one of `destinations` (each
    /// endpoint's candidates, as [`Self::snap`] gives them) for `profile`'s
    /// stored column with the default costing, by the two-directional
    /// search; `None`: no path.
    pub fn route(
        &self,
        profile: MobilityProfile,
        origins: &[BundleLocation],
        destinations: &[BundleLocation],
    ) -> Result<Option<BundlePath>, BundleError> {
        self.route_by(profile, origins, destinations, true)
    }

    /// [`Self::route`] by the forward search alone (the first prototype,
    /// kept for comparison).
    pub fn route_forward(
        &self,
        profile: MobilityProfile,
        origins: &[BundleLocation],
        destinations: &[BundleLocation],
    ) -> Result<Option<BundlePath>, BundleError> {
        self.route_by(profile, origins, destinations, false)
    }

    fn route_by(
        &self,
        profile: MobilityProfile,
        origins: &[BundleLocation],
        destinations: &[BundleLocation],
        bidirectional: bool,
    ) -> Result<Option<BundlePath>, BundleError> {
        for location in origins.iter().chain(destinations) {
            if location.region >= self.regions.len() {
                return Err(BundleError::NoRegion(location.region));
            }
        }
        let started = crate::clock::Stopwatch::start();
        let handles = self
            .regions
            .iter()
            .map(|r| {
                r.package
                    .request_column_sar(profile, &RouteCostingOptions::default(), true, None)
            })
            .collect::<Vec<_>>();
        let options = crate::types::RouteOptions::default();
        let views = self
            .regions
            .iter()
            .map(|r| {
                r.package
                    .view()
                    .with_transitions(crate::transitions::Transitions::of(
                        &options,
                        profile,
                        r.package.profile_bit(profile),
                    ))
            })
            .collect::<Vec<_>>();
        let mut sides = Vec::with_capacity(self.regions.len());
        let mut guides = Vec::with_capacity(self.regions.len());
        let mut column = None;
        for (at, (handle, view)) in handles.iter().zip(&views).enumerate() {
            let side = bundle_search::Side::new(view, handle, profile);
            let potentials = view.cch.ok_or(SeamError::NoPotentials)?;
            let stored = match (handle, side.column.potential) {
                (ColumnHandle::Stored { .. }, Some((PotentialBase::Stored(stored), _))) => {
                    Some(stored)
                }
                _ => None,
            };
            let stored = stored.ok_or(SeamError::UnsupportedProfile)?;
            if *column.get_or_insert(stored) != stored {
                return Err(SeamError::UnsupportedProfile.into());
            }
            if view.portal_bounds(stored).is_none() {
                return Err(BundleError::NoBounds {
                    region: at,
                    column: stored,
                });
            }
            let metric = potentials
                .stored_metric(view, stored)
                .ok_or(SeamError::UnsupportedProfile)?;
            let plan = crate::package::search::potential_plan(
                *view,
                &side.column,
                &FxHashMap::default(),
                false,
            )
            .ok_or(SeamError::UnsupportedProfile)?;
            guides.push(Guide {
                topology: &potentials.topology,
                metric,
                factor: plan.factor,
            });
            sides.push(side);
        }
        let column = column.expect("a region");
        let endpoints = |locations: &[BundleLocation]| {
            locations
                .iter()
                .map(|location| {
                    let view = views[location.region];
                    let edge = resolve_location(view, &location.location)
                        .ok_or(SeamError::MissingEdge(location.location.edge_id))?;
                    // On the container that owns the edge's source.
                    let (region, edge) = if view.is_stub(view.edge_source(edge as usize)) {
                        (0..self.regions.len())
                            .filter(|other| *other != location.region)
                            .find_map(|other| {
                                let copy = self.same_edge(location.region, edge, other)?;
                                let there = views[other];
                                (!there.is_stub(there.edge_source(copy as usize)))
                                    .then_some((other, copy))
                            })
                            .ok_or(SeamError::MissingEdge(location.location.edge_id))?
                    } else {
                        (location.region, edge)
                    };
                    Ok(bundle_search::Endpoint { region, edge })
                })
                .collect::<Result<Vec<_>, BundleError>>()
        };
        let origin_ends = endpoints(origins)?;
        let destination_ends = endpoints(destinations)?;
        let origin_locations = origins
            .iter()
            .map(|o| o.location.clone())
            .collect::<Vec<_>>();
        let destination_locations = destinations
            .iter()
            .map(|d| d.location.clone())
            .collect::<Vec<_>>();

        // The potentials (see the module docs). A candidate's node counts at
        // what it adds to a path there: the rest of its edge and its
        // approach cost.
        let origin_approach = approach_costs(&origin_locations);
        let destination_approach = approach_costs(&destination_locations);
        let mut targets = vec![Vec::new(); self.regions.len()];
        for (index, (end, location)) in destination_ends
            .iter()
            .zip(&destination_locations)
            .enumerate()
        {
            let cost = sides[end.region].cost(end.edge);
            let fraction = location.fraction_along_edge.clamp(0.0, 1.0);
            if cost.is_finite() {
                targets[end.region].push((
                    views[end.region].edge_source(end.edge as usize),
                    cost * fraction + destination_approach[index],
                ));
            }
        }
        let mut sources = vec![Vec::new(); self.regions.len()];
        for (index, (end, location)) in origin_ends.iter().zip(&origin_locations).enumerate() {
            let cost = sides[end.region].cost(end.edge);
            let remaining = (1.0 - location.fraction_along_edge).clamp(0.0, 1.0);
            let view = views[end.region];
            // The node the seed reaches, in the container that owns it.
            let at = if view.is_stub(view.edge_target[end.edge as usize]) {
                self.cross(end.region, end.edge)
            } else {
                Some((end.region, end.edge))
            };
            if let (true, Some((region, edge))) = (cost.is_finite(), at) {
                sources[region].push((
                    views[region].edge_target[edge as usize],
                    cost * remaining + origin_approach[index],
                ));
            }
        }
        // The checks a trusted open left, in the containers the potentials
        // start from; the others' run when the search reaches them
        // ([`Guided::build`]).
        for (region, (targets, sources)) in self.regions.iter().zip(targets.iter().zip(&sources)) {
            if !targets.is_empty() || !sources.is_empty() {
                region.package.check_deferred()?;
            }
        }
        let mut state = self
            .states
            .lock()
            .ok()
            .and_then(|mut pool| pool.pop())
            .unwrap_or_else(|| RouteState::new(&views));
        let scratch: Vec<[RefCell<PotentialScratch>; 2]> = std::mem::take(&mut state.scratch)
            .into_iter()
            .map(|pair| pair.map(RefCell::new))
            .collect();
        let forward_scratch = scratch.iter().map(|s| &s[0]).collect::<Vec<_>>();
        let backward_scratch = scratch.iter().map(|s| &s[1]).collect::<Vec<_>>();
        let bounds = views
            .iter()
            .map(|view| view.portal_bounds(column).expect("checked"))
            .collect::<Vec<_>>();
        let (to_targets, from_sources, overlay) = self.guidance(
            &guides,
            &bounds,
            column,
            [&targets, &sources],
            bidirectional,
            [&forward_scratch, &backward_scratch],
        );
        let mut stats = BundleQueryStats {
            guided_region_count: overlay.guided,
            reached_state_count: overlay.reached,
            ..Default::default()
        };
        stats.overlay_us = started.elapsed().as_secs_f64() * 1e6;

        let searched = crate::clock::Stopwatch::start();
        let (path, counters) = if bidirectional {
            let search = bundle_bidir::Search {
                bundle: self,
                sides: &sides,
                origins: &origin_locations,
                destinations: &destination_locations,
                origin_ends: &origin_ends,
                destination_ends: &destination_ends,
                forward: |region: usize, node: u32| to_targets.get(region, node),
                backward: |region: usize, node: u32| {
                    from_sources
                        .as_ref()
                        .map_or(f64::INFINITY, |from| from.get(region, node))
                },
            };
            let (path, counters) = search.run(&mut state.search);
            stats.forward_settled_count = Some(counters.settled_forward);
            (
                path,
                bundle_search::Counters {
                    settled: counters.settled,
                    visited: counters.visited,
                    labels: 0,
                    crossings: counters.crossings,
                    replayed: counters.replayed,
                    unresolved_replays: counters.unresolved_replays,
                    unmatched: counters.unmatched,
                },
            )
        } else {
            bundle_search::Search {
                bundle: self,
                sides: &sides,
                origins: &origin_locations,
                destinations: &destination_locations,
                origin_ends: &origin_ends,
                destination_ends: &destination_ends,
                potential: |region: usize, node: u32| to_targets.get(region, node),
            }
            .run()
        };
        stats.search_us = searched.elapsed().as_secs_f64() * 1e6;
        stats.crossing_count = counters.crossings;
        stats.replayed_count = counters.replayed;
        stats.unresolved_replay_count = counters.unresolved_replays;
        stats.unmatched_crossing_count = counters.unmatched;
        // The containers this route used: those holding an end, and those
        // whose potential the search built (the search state marks its own).
        let mut used = targets
            .iter()
            .zip(&sources)
            .map(|(targets, sources)| !targets.is_empty() || !sources.is_empty())
            .collect::<Vec<_>>();
        to_targets.mark_built(&mut used);
        let overlay = to_targets.overlay.clone();
        drop(to_targets);
        if let Some(from_sources) = from_sources {
            from_sources.mark_built(&mut used);
        }
        let mut failed = None;
        if let Some(mut overlay) = Rc::into_inner(overlay) {
            failed = overlay.failed.take();
            overlay.give_back(self);
        }
        drop((forward_scratch, backward_scratch));
        state.scratch = scratch
            .into_iter()
            .map(|pair| pair.map(RefCell::into_inner))
            .collect();
        state.trim(used, self.kept_state_bytes());
        if let Ok(mut pool) = self.states.lock()
            && pool.len() < POOLED_STATES.max(crate::query_pool::pooled_search_states())
        {
            pool.push(state);
        }
        if let Some(error) = failed {
            return Err(error.into());
        }
        Ok(path.map(|path| {
            let refs = path
                .edges
                .iter()
                .map(|edge| views[usize::from(edge.region)].portal_ref_of_edge(edge.edge as usize))
                .collect();
            BundlePath {
                portal_crossings: path
                    .edges
                    .windows(2)
                    .filter(|pair| pair[0].region != pair[1].region)
                    .count(),
                cost: path.cost,
                total_cost: path.cost
                    + origin_approach[path.origin_index]
                    + destination_approach[path.destination_index],
                distance_m: path.distance_m,
                duration_s: path.duration_s,
                edges: path.edges,
                edge_refs: refs,
                origin_index: path.origin_index,
                destination_index: path.destination_index,
                settled_edge_count: counters.settled,
                visited_edge_count: counters.visited,
                bundle: Some(stats),
            }
        }))
    }

    /// Each container's potential towards the targets and, with
    /// `bidirectional`, from the sources (`ends`: targets, sources; by
    /// container, package nodes and their offsets in request costs), and
    /// what the overlay did (see the module docs).
    ///
    /// The forward side (bounds to the targets) runs as an A* towards the
    /// sources, its heuristic the landmarks' lower bound on the cost from
    /// the sources ([`Landmarks`], [`LandmarkBound`]: computed for every
    /// state in one pass per side). The first state it settles that the
    /// sources seed gives the overlay's cost of the route (or a route
    /// within one container, if cheaper), a lower bound on its real cost,
    /// and the radius `R` is a share of it ([`RADIUS_FACTOR`],
    /// [`RADIUS_SLACK`]); the side stops once its key passes `R`. The
    /// reversed side (bounds from the sources) then runs as an A* towards
    /// the targets to the same radius, its heuristic the forward side's
    /// final labels. Only states
    /// whose bounds from the sources and to the targets add up to at most
    /// about `R` are settled: an ellipse around the route rather than the
    /// whole bundle.
    ///
    /// Each label `E` of a state the side didn't settle then reads as
    /// `max(min(E, R - h), b)`, `h` its side's heuristic and `b` the
    /// landmarks' bound on the label itself, at least zero ([`Overlay`]).
    /// That is exact: the A* proves `E + h > R` for a state it hasn't
    /// settled, so the label is still a lower bound, and it is consistent
    /// over the overlay (a minimum and maximum of consistent functions:
    /// `E`, `b`, and `R - h` with `h` consistent the other way). The
    /// potentials made from these labels are therefore admissible and
    /// consistent as before, and only weaker (the landmarks' bound rather
    /// than the overlay's) for nodes off a route costing more than `R`.
    /// Without a meeting there is no route
    /// over the overlay and no radius: each side runs to the end without a
    /// heuristic, so an infinite bound still proves a node useless.
    #[allow(clippy::too_many_arguments)]
    fn guidance<'s, 'a>(
        &'s self,
        guides: &'s [Guide<'a>],
        bounds: &[&[f32]],
        column: usize,
        ends: [&[Vec<(u32, f64)>]; 2],
        bidirectional: bool,
        scratch: [&'s [&'a RefCell<PotentialScratch>]; 2],
    ) -> (Guided<'s, 'a>, Option<Guided<'s, 'a>>, OverlayCounts) {
        // Offsets in the column's metric, as `CchPotential::with_offsets`
        // takes them.
        let metric_ends = |ends: &[Vec<(u32, f64)>]| {
            ends.iter()
                .zip(guides)
                .map(|(ends, guide)| {
                    let scale = guide.factor * POTENTIAL_MARGIN;
                    ends.iter()
                        .map(|(node, offset)| (*node, offset / scale * (1.0 - 1e-12)))
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>()
        };
        let (to, from) = (metric_ends(ends[0]), metric_ends(ends[1]));
        // Per entering portal state: forward, a bound from its source (the
        // stub it crosses from) to the targets; reversed, from the sources
        // to it. Each starts at the CCH distance in the container that holds
        // the ends, in the column's metric, a hair low.
        let mut forward = self.take_labels();
        let mut backward = self.take_labels();
        let (mut forward_seeds, mut backward_seeds) = (Vec::new(), Vec::new());
        let mut direct = f64::INFINITY;
        for (at, region) in self.regions.iter().enumerate() {
            let guide = &guides[at];
            if !to[at].is_empty() {
                let plain = CchPotential::new(
                    guide.topology,
                    guide.metric,
                    &to[at],
                    false,
                    1.0,
                    scratch[0][at],
                );
                let first = self.first_state[at];
                for (row, source) in region.sources().entering.iter().enumerate() {
                    let value = plain.get(*source);
                    if value.is_finite() {
                        forward.improve(first + row as u32, value);
                        forward_seeds.push(first + row as u32);
                    }
                }
                // A route that stays in the container.
                for (node, offset) in &from[at] {
                    direct = direct.min(offset + plain.get(*node));
                }
            }
            if !from[at].is_empty() {
                // From the sources to each leaving source: the state its
                // edge crosses into.
                let plain = CchPotential::new(
                    guide.topology,
                    guide.metric,
                    &from[at],
                    true,
                    1.0,
                    scratch[1][at],
                );
                for (source, into) in region
                    .sources()
                    .leaving
                    .iter()
                    .zip(&region.crosses_into_state)
                {
                    if *into != NO_STATE {
                        let value = plain.get(*source);
                        if value.is_finite() {
                            backward.improve(*into, value);
                            backward_seeds.push(*into);
                        }
                    }
                }
            }
        }
        let landmarks = self.landmarks(column, bounds);
        let mut from_sources = std::mem::take(&mut forward.ahead);
        let mut to_targets = std::mem::take(&mut backward.ahead);
        LandmarkBound::new(
            landmarks,
            backward_seeds
                .iter()
                .map(|state| (*state, backward.label[*state as usize])),
            false,
            &forward_seeds,
        )
        .fill(landmarks, &mut from_sources);
        LandmarkBound::new(
            landmarks,
            forward_seeds
                .iter()
                .map(|state| (*state, forward.label[*state as usize])),
            true,
            &backward_seeds,
        )
        .fill(landmarks, &mut to_targets);
        drop((forward_seeds, backward_seeds));

        // 1. The forward side as an A* towards the sources, until its key
        // passes the radius of the best meeting so far. A state's meeting
        // is its forward label plus the reversed side's seed there (the
        // reversed side hasn't run yet): the least over the seeds is the
        // overlay's cost of the route, and once the key passes a meeting no
        // cheaper one is left (a seed's key is at most its meeting).
        let radius_of = |meeting: f64| {
            if meeting.is_finite() {
                meeting * RADIUS_FACTOR + RADIUS_SLACK
            } else {
                f64::INFINITY
            }
        };
        let mut reached = 0;
        let mut meeting = direct;
        {
            let mut ahead = |state: usize| from_sources[state];
            forward.rekey(&mut ahead);
            loop {
                let key = forward.top();
                if key.is_infinite() || key > radius_of(meeting) {
                    break;
                }
                let state = self.settle(&mut forward, &mut ahead, bounds, column, false) as usize;
                reached += 1;
                meeting = meeting.min(forward.label[state] + backward.label[state]);
            }
        }
        let radius = radius_of(meeting);
        if radius.is_finite() {
            // 2. The reversed side as an A* towards the targets, to the
            // radius, its heuristic the forward side's final labels (a
            // consistent lower bound on the cost to the targets, at least
            // the landmarks' bound).
            if bidirectional {
                let mut ahead = |state: usize| {
                    forward_final(&forward, radius, state, &from_sources, &to_targets)
                };
                backward.rekey(&mut ahead);
                reached += self.run_to(&mut backward, &mut ahead, radius, bounds, column, true);
            }
        } else {
            // No route over the overlay (or one side holds no end): each
            // side to the end, as plain Dijkstras.
            let mut none = |_: usize| 0.0;
            forward.rekey(&mut none);
            reached += self.run_to(
                &mut forward,
                &mut none,
                f64::INFINITY,
                bounds,
                column,
                false,
            );
            if bidirectional {
                reached += self.run_to(
                    &mut backward,
                    &mut none,
                    f64::INFINITY,
                    bounds,
                    column,
                    true,
                );
            }
        }
        // Containers whose forward potential holds a target or reaches one
        // over the states the overlay settled.
        let guided = self
            .regions
            .iter()
            .zip(&to)
            .filter(|(region, ends)| {
                !ends.is_empty()
                    || region
                        .crosses_into_state
                        .iter()
                        .any(|into| *into != NO_STATE && forward.settled[*into as usize])
            })
            .count();
        let overlay = Rc::new(Overlay {
            forward,
            backward,
            from_sources,
            to_targets,
            radius,
            failed: OnceCell::new(),
        });
        let built = || (0..self.regions.len()).map(|_| OnceCell::new()).collect();
        let to_targets = Guided {
            bundle: self,
            guides,
            scratch: scratch[0],
            ends: to,
            overlay: overlay.clone(),
            reversed: false,
            built: built(),
        };
        let from_sources = bidirectional.then(|| Guided {
            bundle: self,
            guides,
            scratch: scratch[1],
            ends: from,
            overlay,
            reversed: true,
            built: built(),
        });
        (to_targets, from_sources, OverlayCounts { reached, guided })
    }

    /// Settles states of `side` while its least key is at most `radius`;
    /// returns how many.
    fn run_to(
        &self,
        side: &mut OverlayLabels,
        ahead: &mut impl FnMut(usize) -> f64,
        radius: f64,
        bounds: &[&[f32]],
        column: usize,
        reversed: bool,
    ) -> usize {
        let mut settled = 0;
        loop {
            let key = side.top();
            if key.is_infinite() || key > radius {
                return settled;
            }
            self.settle(side, ahead, bounds, column, reversed);
            settled += 1;
        }
    }

    /// Settles the state on top of `side`'s heap (`top` found it current)
    /// and relaxes the states it bounds: forward backwards (the state a
    /// leaving edge crosses into bounds every row of its container, down
    /// a column of the bounds, read transposed), reversed onwards (a row
    /// bounds the state each leaving edge crosses into). A state's key is
    /// its label plus `ahead` of it (an A*; zero for a Dijkstra).
    /// `bounds`: each container's portal bounds for `column`.
    fn settle(
        &self,
        side: &mut OverlayLabels,
        ahead: &mut impl FnMut(usize) -> f64,
        bounds: &[&[f32]],
        column: usize,
        reversed: bool,
    ) -> u32 {
        let Reverse((_, state, Ordered(value))) = side.heap.pop().expect("a current key");
        side.settled[state as usize] = true;
        let at = self.state_region[state as usize] as usize;
        let row = (state - self.first_state[at]) as usize;
        if reversed {
            let here = &self.regions[at];
            let width = here.leaving.len();
            for (bound, into) in bounds[at][row * width..(row + 1) * width]
                .iter()
                .zip(&here.crosses_into_state)
            {
                if *into != NO_STATE {
                    let candidate = value + f64::from(*bound);
                    if candidate < side.label[*into as usize] {
                        let key = candidate + ahead(*into as usize);
                        side.set(*into, candidate, key);
                    }
                }
            }
        } else if let Some((from, leaving)) = self.regions[at].comes_from[row] {
            let height = self.regions[from].entering.len();
            let first = self.first_state[from] as usize;
            let bounds = &self.transposed(from, column)[leaving * height..(leaving + 1) * height];
            let labels = &mut side.label[first..first + height];
            for (previous, (bound, label)) in bounds.iter().zip(labels).enumerate() {
                let candidate = value + f64::from(*bound);
                if candidate < *label {
                    *label = candidate;
                    let state = first + previous;
                    side.heap.push(Reverse((
                        Ordered(candidate + ahead(state)),
                        state as u32,
                        Ordered(candidate),
                    )));
                }
            }
        }
        state
    }

    /// Container `region`'s portal bounds for `column` (stored, checked by
    /// the caller) transposed: by leaving column, the entering rows.
    fn transposed(&self, region: usize, column: usize) -> &[f32] {
        let here = &self.regions[region];
        here.transposed[column].get_or_init(|| {
            let view = here.package.file().view();
            let bounds = view.portal_bounds(column).expect("checked");
            let (height, width) = (here.entering.len(), here.leaving.len());
            let mut transposed = vec![0.0; height * width];
            if width > 0 {
                for (row, bounds) in bounds.chunks_exact(width).take(height).enumerate() {
                    for (leaving, bound) in bounds.iter().enumerate() {
                        transposed[leaving * height + row] = *bound;
                    }
                }
            }
            transposed.into_boxed_slice()
        })
    }

    /// The overlay's landmarks for `column` (`bounds`: each container's
    /// portal bounds for it), on first use read from the file
    /// [`Self::store_landmarks`] wrote, or without one chosen and measured.
    fn landmarks(&self, column: usize, bounds: &[&[f32]]) -> &Landmarks {
        self.landmarks[column].get_or_init(|| {
            self.stored_landmarks(column)
                .unwrap_or_else(|| self.choose_landmarks(column, bounds))
        })
    }

    fn stored_landmarks(&self, column: usize) -> Option<Landmarks> {
        let started = crate::clock::Stopwatch::start();
        let path = bundle_landmarks::path(self.manifest.as_deref()?, column);
        let states = self.state_region.len();
        let distances = StoredLandmarks::read(&path, &self.landmark_key(column), states)?;
        Some(Landmarks {
            distances,
            build_ms: started.elapsed_ms(),
        })
    }

    /// [`LANDMARK_COUNT`] states, each as far over the overlay from the
    /// ones before as any, there and back, and the overlay's distances from
    /// and to each. Measuring there and back keeps the landmarks in the part
    /// of the overlay where most states reach each other: the farthest state
    /// one way is often a dead end, which bounds nothing.
    fn choose_landmarks(&self, column: usize, bounds: &[&[f32]]) -> Landmarks {
        let started = crate::clock::Stopwatch::start();
        let count = self.state_region.len();
        // Distances from `start` (onwards) or to it (backwards).
        let distances = |start: u32, onwards: bool| {
            let mut side = OverlayLabels::sized(count);
            side.improve(start, 0.0);
            self.run_to(
                &mut side,
                &mut |_| 0.0,
                f64::INFINITY,
                bounds,
                column,
                onwards,
            );
            side.label
        };
        let both = |start: u32| rayon::join(|| distances(start, true), || distances(start, false));
        // The state whose least round trip to a chosen one is the longest.
        let farthest = |nearest: &[f64]| {
            nearest
                .iter()
                .enumerate()
                .filter(|(_, value)| value.is_finite() && **value > 0.0)
                .max_by(|a, b| a.1.total_cmp(b.1))
                .map(|(state, _)| state as u32)
        };
        let round_trips =
            |from: &[f64], to: &[f64]| from.iter().zip(to).map(|(a, b)| a + b).collect::<Vec<_>>();
        // Where to start: a state in the biggest part of the overlay whose
        // states reach each other (a few evenly spread tries; a state in a
        // small piece, such as roads one can't walk on, reaches little).
        let mut next = None;
        let mut best_reach = 0;
        for attempt in 0..START_ATTEMPTS {
            if count == 0 {
                break;
            }
            let start = (count * attempt / START_ATTEMPTS) as u32;
            let (from, to) = both(start);
            let trips = round_trips(&from, &to);
            let reach = trips.iter().filter(|value| value.is_finite()).count();
            if reach > best_reach {
                best_reach = reach;
                next = farthest(&trips).or(Some(start));
            }
            if 2 * reach >= count {
                break;
            }
        }
        let mut chosen = Vec::new();
        let (mut from_rows, mut to_rows) = (Vec::new(), Vec::new());
        let mut nearest = vec![f64::INFINITY; count];
        while let Some(landmark) = next.filter(|_| chosen.len() < LANDMARK_COUNT) {
            let (from, to) = both(landmark);
            for ((nearest, a), b) in nearest.iter_mut().zip(&from).zip(&to) {
                *nearest = nearest.min(a + b);
            }
            chosen.push(landmark);
            from_rows.push(from);
            to_rows.push(to);
            next = farthest(&nearest);
        }
        Landmarks {
            distances: StoredLandmarks {
                count: chosen.len(),
                from: from_rows.concat().into_boxed_slice(),
                to: to_rows.concat().into_boxed_slice(),
            },
            build_ms: started.elapsed_ms(),
        }
    }

    /// Overlay labels, all infinite, from the pool.
    fn take_labels(&self) -> OverlayLabels {
        let mut labels = self
            .overlay
            .lock()
            .ok()
            .and_then(|mut pool| pool.pop())
            .unwrap_or_default();
        labels.reset(self.state_region.len());
        labels
    }

    fn give_back(&self, labels: OverlayLabels) {
        if let Ok(mut pool) = self.overlay.lock()
            && pool.len() < 2 * POOLED_STATES
        {
            pool.push(labels);
        }
    }
}

/// A side's final label of `state` (see [`Bundle::guidance`]): settled,
/// or without a radius, its label; otherwise `max(min(label, radius - h),
/// b)`, `h` the side's heuristic there and `b` the landmarks' bound on the
/// label (at least zero).
#[inline]
fn final_label(
    side: &OverlayLabels,
    radius: f64,
    state: usize,
    h: impl FnOnce() -> f64,
    bound: impl FnOnce() -> f64,
) -> f64 {
    let label = side.label[state];
    if side.settled[state] || radius.is_infinite() {
        label
    } else {
        label.min(radius - h()).max(bound())
    }
}

/// What the overlay did for one route.
struct OverlayCounts {
    /// States settled, both sides.
    reached: usize,
    /// Containers whose forward potential holds a target or reaches one.
    guided: usize,
}

/// A few overlay states (landmarks) of one column and the overlay's
/// distances from and to each of them, measured over the whole bundle.
/// By the triangle inequality they bound the overlay distance between any
/// two states from below (ALT): `d(s, t) >= d(s, L) - d(t, L)` and `d(s,
/// t) >= d(L, t) - d(L, s)`. Those bounds are consistent, so they guide the
/// overlay's A*s towards the other end of a route.
pub(super) struct Landmarks {
    distances: StoredLandmarks,
    /// Choosing and measuring them, or reading them, milliseconds.
    build_ms: f64,
}

impl Landmarks {
    fn bytes(&self) -> usize {
        (self.distances.from.len() + self.distances.to.len()) * size_of::<f64>()
    }

    /// Landmarks.
    fn count(&self) -> usize {
        self.distances.count
    }

    /// States.
    fn states(&self) -> usize {
        self.distances.from.len() / self.count().max(1)
    }

    /// Landmark `l`'s distances from it and to it, by state.
    fn rows(&self, l: usize) -> (&[f64], &[f64]) {
        let n = self.states();
        let row = l * n..(l + 1) * n;
        (&self.distances.from[row.clone()], &self.distances.to[row])
    }
}

/// The landmarks' lower bound on the overlay distance between a set of
/// states, each seeded at an offset, and any state: to the seeds
/// (`towards`, as the forward labels: the cost to the targets) or from
/// them (as the reversed labels: the cost from the sources). Per landmark
/// `L`, with `o` the seeds' offsets:
///
/// - to the seeds: `d(s, L) - max(d(t, L) - o_t)` and `min(d(L, t) + o_t)
///   - d(L, s)`;
/// - from the seeds: `min(o_q + d(q, L)) - d(s, L)` and `d(L, s) - max(d(L,
///   q) - o_q)`.
///
/// Each is a distance to (or from) a fixed state plus a constant, hence
/// consistent, and so is their maximum over any of the landmarks. A term
/// whose subtrahend is infinite tells nothing and is skipped; an infinite
/// minuend proves the state can't reach the seeds (or be reached from
/// them). A route uses the [`ACTIVE_LANDMARKS`] landmarks that bound best
/// where it matters (see [`Self::new`]).
struct LandmarkBound {
    /// Per active landmark: its index and the constants of its two terms,
    /// with the `to` and the `from` distances.
    terms: Vec<(usize, f64, f64)>,
    towards: bool,
}

impl LandmarkBound {
    /// The bound for `seeds`, using the landmarks whose least bound over
    /// `probes` (states the other side starts from) is the highest.
    fn new(
        landmarks: &Landmarks,
        seeds: impl Iterator<Item = (u32, f64)> + Clone,
        towards: bool,
        probes: &[u32],
    ) -> Self {
        let mut terms = Vec::with_capacity(landmarks.count());
        for l in 0..landmarks.count() {
            let (from, to) = landmarks.rows(l);
            let (mut with_to, mut with_from) = if towards {
                (f64::NEG_INFINITY, f64::INFINITY)
            } else {
                (f64::INFINITY, f64::NEG_INFINITY)
            };
            let mut any = false;
            for (state, offset) in seeds.clone() {
                any = true;
                let (to, from) = (to[state as usize], from[state as usize]);
                if towards {
                    with_to = with_to.max(to - offset);
                    with_from = with_from.min(from + offset);
                } else {
                    with_to = with_to.min(offset + to);
                    with_from = with_from.max(from - offset);
                }
            }
            if !any {
                // No seeds: no bound (the side has nothing to reach).
                break;
            }
            terms.push((l, with_to, with_from));
        }
        let mut bound = Self { terms, towards };
        if bound.terms.len() > ACTIVE_LANDMARKS {
            let score = |term: &(usize, f64, f64)| {
                probes
                    .iter()
                    .map(|probe| bound.term(landmarks, term, *probe as usize))
                    .fold(f64::INFINITY, f64::min)
            };
            let mut scored = bound
                .terms
                .iter()
                .map(|term| (score(term), *term))
                .collect::<Vec<_>>();
            // Highest first; a NaN score (no probe) last.
            scored.sort_by(|a, b| b.0.total_cmp(&a.0));
            bound.terms = scored
                .into_iter()
                .take(ACTIVE_LANDMARKS)
                .map(|(_, term)| term)
                .collect();
        }
        bound
    }

    /// One landmark's bound at `state` (not lowered; minus infinity or NaN
    /// when it tells nothing).
    ///
    /// A skipped term needs no branch: with an infinite subtrahend the
    /// difference is minus infinity, or NaN if the minuend is infinite too,
    /// and `f64::max` ignores NaN.
    #[inline]
    fn term(
        &self,
        landmarks: &Landmarks,
        &(l, with_to, with_from): &(usize, f64, f64),
        state: usize,
    ) -> f64 {
        let (from, to) = landmarks.rows(l);
        // Towards: `to - with_to` and `with_from - from`; from the seeds
        // the other way round.
        let sign = if self.towards { 1.0 } else { -1.0 };
        (sign * (to[state] - with_to)).max(sign * (with_from - from[state]))
    }

    /// The bound at `state`, lowered by a hair against rounding (at least
    /// zero; infinite if the state can't reach the seeds, or be reached).
    #[cfg(test)]
    fn get(&self, landmarks: &Landmarks, state: usize) -> f64 {
        self.terms
            .iter()
            .map(|term| self.term(landmarks, term, state))
            .fold(0.0, f64::max)
            * HEURISTIC_MARGIN
    }

    /// The bound at every state, into `out`, as [`Self::get`] gives it: one
    /// pass per active landmark down its rows.
    fn fill(&self, landmarks: &Landmarks, out: &mut [f64]) {
        out.fill(0.0);
        let sign = if self.towards { 1.0 } else { -1.0 };
        for &(l, with_to, with_from) in &self.terms {
            let (from, to) = landmarks.rows(l);
            for ((out, to), from) in out.iter_mut().zip(to).zip(from) {
                *out = out
                    .max(sign * (to - with_to))
                    .max(sign * (with_from - from));
            }
        }
        for out in out.iter_mut() {
            *out *= HEURISTIC_MARGIN;
        }
    }
}

/// Both sides of a route's overlay, done: their labels, the landmarks'
/// bounds and the radius, which give each state's final label
/// ([`Bundle::guidance`]).
struct Overlay {
    forward: OverlayLabels,
    backward: OverlayLabels,
    /// By state, the landmarks' bounds: from the sources (the forward
    /// side's heuristic) and to the targets.
    from_sources: Vec<f64>,
    to_targets: Vec<f64>,
    /// Infinite without a meeting.
    radius: f64,
    /// The first container the search reached whose deferred checks failed
    /// ([`RoutingPackage::check_deferred`]): the route fails with it.
    failed: OnceCell<RoutingPackageError>,
}

impl Overlay {
    /// The final bound from entering state `state` to the targets.
    fn forward_label(&self, state: usize) -> f64 {
        forward_final(
            &self.forward,
            self.radius,
            state,
            &self.from_sources,
            &self.to_targets,
        )
    }

    /// The final bound from the sources to entering state `state`; its
    /// side's heuristic was the forward side's final labels.
    fn backward_label(&self, state: usize) -> f64 {
        final_label(
            &self.backward,
            self.radius,
            state,
            || self.forward_label(state),
            || self.from_sources[state],
        )
    }

    /// The pooled parts back to `bundle`.
    fn give_back(self, bundle: &Bundle) {
        let (mut forward, mut backward) = (self.forward, self.backward);
        forward.ahead = self.from_sources;
        backward.ahead = self.to_targets;
        bundle.give_back(forward);
        bundle.give_back(backward);
    }
}

/// The forward side's final label of `state`, its heuristic the bound from
/// the sources and its fallback the bound to the targets.
#[inline]
fn forward_final(
    forward: &OverlayLabels,
    radius: f64,
    state: usize,
    from_sources: &[f64],
    to_targets: &[f64],
) -> f64 {
    final_label(
        forward,
        radius,
        state,
        || from_sources[state],
        || to_targets[state],
    )
}

/// One side of the overlay: a label per state, whether it is settled,
/// the heap of (key, state, label), and room for a landmarks' bound.
#[derive(Default)]
struct OverlayLabels {
    label: Vec<f64>,
    settled: Vec<bool>,
    heap: BinaryHeap<Reverse<(Ordered, u32, Ordered)>>,
    ahead: Vec<f64>,
}

impl OverlayLabels {
    fn sized(count: usize) -> Self {
        let mut labels = Self::default();
        labels.reset(count);
        labels
    }

    /// All `count` labels infinite, nothing settled.
    fn reset(&mut self, count: usize) {
        self.label.clear();
        self.label.resize(count, f64::INFINITY);
        self.settled.clear();
        self.settled.resize(count, false);
        self.heap.clear();
        self.ahead.resize(count, 0.0);
    }

    /// A seed: `value` if below the state's label, keyed by itself.
    fn improve(&mut self, state: u32, value: f64) {
        if value < self.label[state as usize] {
            self.set(state, value, value);
        }
    }

    fn set(&mut self, state: u32, value: f64, key: f64) {
        self.label[state as usize] = value;
        self.heap
            .push(Reverse((Ordered(key), state, Ordered(value))));
    }

    /// The least key of a state not settled yet (stale entries dropped),
    /// or infinity.
    fn top(&mut self) -> f64 {
        while let Some(Reverse((Ordered(key), state, Ordered(value)))) = self.heap.peek() {
            if *value > self.label[*state as usize] {
                self.heap.pop();
            } else {
                return *key;
            }
        }
        f64::INFINITY
    }

    /// The heap's current entries keyed by their label plus `ahead` of
    /// their state, for an A* from here on.
    fn rekey(&mut self, ahead: &mut impl FnMut(usize) -> f64) {
        let entries = std::mem::take(&mut self.heap).into_vec();
        let current = entries
            .into_iter()
            .filter(|Reverse((_, state, Ordered(value)))| *value <= self.label[*state as usize])
            .map(|Reverse((_, state, value))| {
                Reverse((Ordered(value.0 + ahead(state as usize)), state, value))
            })
            .collect::<Vec<_>>();
        self.heap = BinaryHeap::from(current);
    }
}

/// Edge `edge` of `from` in `to`: the edge on the same way between nodes
/// at the same stored positions (packages of one extract store the same
/// positions), of the same shape and length when several match. Nodes with an OSM id
/// are found by it; the few without one by a scan.
fn find_edge(
    from: &wayfarer_package::format::Sections<'_>,
    edge: u32,
    to: &wayfarer_package::format::Sections<'_>,
) -> Option<u32> {
    let edge = edge as usize;
    let position = |view: &wayfarer_package::format::Sections<'_>, node: u32| {
        let at = node as usize * 3;
        [
            view.node_xyz_fixed[at],
            view.node_xyz_fixed[at + 1],
            view.node_xyz_fixed[at + 2],
        ]
    };
    let (source, target) = (from.edge_source(edge), from.edge_target[edge]);
    let (source_at, target_at) = (position(from, source), position(from, target));
    let way = from.portal_ref_of_edge(edge).way_id;
    let length = from.edge_length[edge];
    let sources: Vec<u32> = match from.osm_node_id(source) {
        Some(osm) => to.nodes_with_osm_id(osm).to_vec(),
        None => (0..to.node_count as u32)
            .filter(|node| to.osm_node_id(*node).is_none() && position(to, *node) == source_at)
            .collect(),
    };
    let mut found = Vec::new();
    for node in sources {
        for other in to.first_out[node as usize]..to.first_out[node as usize + 1] {
            let other_target = to.edge_target[other as usize];
            if position(to, other_target) == target_at
                && to.portal_ref_of_edge(other as usize).way_id == way
            {
                found.push(other);
            }
        }
    }
    if found.len() <= 1 {
        return found.first().copied();
    }
    // Several (a closed way's two directions, or parallel segments): the
    // one with the same shape, else the same length.
    let mut shape = Vec::new();
    from.edge_shape(edge as u32, &mut shape);
    let mut other_shape = Vec::new();
    found
        .iter()
        .copied()
        .find(|other| {
            other_shape.clear();
            to.edge_shape(*other, &mut other_shape);
            other_shape == shape && to.edge_length[*other as usize] == length
        })
        .or_else(|| {
            found
                .iter()
                .copied()
                .find(|other| to.edge_length[*other as usize] == length)
        })
        .or_else(|| found.first().copied())
}

/// What guides the search in one container: its CCH and the column's
/// metric, scaled to the query's costs by `factor`.
#[derive(Clone, Copy)]
struct Guide<'a> {
    topology: &'a CchTopology,
    metric: &'a CchMetric,
    factor: f64,
}

/// Each container's potential on one side (see the module docs), built
/// when the search first reaches the container: a route across many
/// containers touches few of them.
struct Guided<'s, 'a> {
    bundle: &'s Bundle,
    guides: &'s [Guide<'a>],
    scratch: &'s [&'a RefCell<PotentialScratch>],
    /// By container: the ends it holds, in the column's metric.
    ends: Vec<Vec<(u32, f64)>>,
    overlay: Rc<Overlay>,
    reversed: bool,
    built: Vec<OnceCell<Option<CchPotential<'a>>>>,
}

impl<'a> Guided<'_, 'a> {
    /// Marks in `used` the containers whose potential was built.
    fn mark_built(&self, used: &mut [bool]) {
        for (used, built) in used.iter_mut().zip(&self.built) {
            *used |= built.get().is_some();
        }
    }

    fn get(&self, region: usize, node: u32) -> f64 {
        self.built[region]
            .get_or_init(|| self.build(region))
            .as_ref()
            .map_or(f64::INFINITY, |potential| potential.get(node))
    }

    /// Forward: the ends and each leaving source at the bound of the state
    /// it crosses into. Reversed: the ends and each entering source at its
    /// own state's bound. `None` without either.
    fn build(&self, at: usize) -> Option<CchPotential<'a>> {
        let region = &self.bundle.regions[at];
        if let Err(error) = region.package.check_deferred() {
            let _ = self.overlay.failed.set(error);
            return None;
        }
        let mut seeds = self.ends[at].clone();
        if self.reversed {
            let first = self.bundle.first_state[at] as usize;
            for (row, source) in region.sources().entering.iter().enumerate() {
                let bound = self.overlay.backward_label(first + row);
                if bound.is_finite() {
                    seeds.push((*source, bound * OFFSET_MARGIN));
                }
            }
        } else {
            for (source, into) in region
                .sources()
                .leaving
                .iter()
                .zip(&region.crosses_into_state)
            {
                if *into != NO_STATE {
                    let bound = self.overlay.forward_label(*into as usize);
                    if bound.is_finite() {
                        seeds.push((*source, bound * OFFSET_MARGIN));
                    }
                }
            }
        }
        if seeds.is_empty() {
            return None;
        }
        let guide = self.guides[at];
        Some(CchPotential::new(
            guide.topology,
            guide.metric,
            &seeds,
            self.reversed,
            guide.factor,
            self.scratch[at],
        ))
    }
}

/// The production search on one package (bidirectional, as a plain route
/// runs it), with the same plain query as [`Bundle::route`]: the parity
/// reference.
pub fn package_route(
    package: &RoutingPackage,
    profile: MobilityProfile,
    origins: &[CorrelatedLocation],
    destinations: &[CorrelatedLocation],
) -> Result<Option<BundlePath>, SeamError> {
    with_plain_query(package, profile, origins, destinations, |plain| {
        let mut counters = SearchCounters::default();
        let mut state = package.take_state();
        let outcome = run_package(plain.view, &mut state, &plain.query, &mut counters);
        package.return_state(state);
        Ok(match outcome {
            SearchOutcome::Found(path) => Some(plain_path(
                plain.view,
                &plain.query,
                path,
                counters.settled_edge_count,
                counters.visited_edge_count,
            )),
            _ => None,
        })
    })
}

fn plain_path(
    g: SearchGraph<'_>,
    query: &SearchQuery<'_>,
    path: SearchPath,
    settled_edge_count: usize,
    visited_edge_count: usize,
) -> BundlePath {
    BundlePath {
        cost: path.cost,
        total_cost: path.cost
            + approach_costs(query.origins)[path.origin_index]
            + approach_costs(query.destinations)[path.destination_index],
        distance_m: path.distance_m,
        duration_s: path.duration_s,
        edges: path
            .edges
            .iter()
            .map(|edge| RegionEdge {
                region: 0,
                edge: *edge,
            })
            .collect(),
        edge_refs: path
            .edges
            .iter()
            .map(|edge| g.portal_ref_of_edge(*edge as usize))
            .collect(),
        origin_index: path.origin_index,
        destination_index: path.destination_index,
        portal_crossings: 0,
        settled_edge_count,
        visited_edge_count,
        bundle: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// States 0 → 1 (5), 1 → 2 (3), 2 → 0 (10), and state 3 on its own;
    /// the landmarks are states 0 and 2.
    fn landmarks() -> Landmarks {
        const INF: f64 = f64::INFINITY;
        Landmarks {
            distances: StoredLandmarks {
                count: 2,
                from: vec![0.0, 5.0, 8.0, INF, 10.0, 15.0, 0.0, INF].into_boxed_slice(),
                to: vec![0.0, 13.0, 10.0, INF, 8.0, 3.0, 0.0, INF].into_boxed_slice(),
            },
            build_ms: 0.0,
        }
    }

    fn close(got: f64, want: f64) {
        assert!(got <= want, "{got} over {want}");
        assert!(got >= want * (1.0 - 1e-8), "{got} under {want}");
    }

    #[test]
    fn landmark_bounds_are_lower_bounds_with_infinities() {
        let landmarks = landmarks();
        // To state 2 at 1: d(s, 2) + 1, exact through landmark 2.
        let towards = LandmarkBound::new(&landmarks, [(2, 1.0)].into_iter(), true, &[0]);
        for (state, want) in [(0, 9.0), (1, 4.0), (2, 1.0)] {
            close(towards.get(&landmarks, state), want);
        }
        // State 3 reaches neither landmark, which the target reaches.
        assert_eq!(towards.get(&landmarks, 3), f64::INFINITY);
        // From state 0 at 2: 2 + d(0, s), exact through landmark 0.
        let from = LandmarkBound::new(&landmarks, [(0, 2.0)].into_iter(), false, &[2]);
        for (state, want) in [(0, 2.0), (1, 7.0), (2, 10.0)] {
            close(from.get(&landmarks, state), want);
        }
        assert_eq!(from.get(&landmarks, 3), f64::INFINITY);
        // A seed no landmark reaches or is reached from: the states the
        // landmarks reach can't reach it either, and the seed's own bound
        // tells nothing (no NaN).
        let lost = LandmarkBound::new(&landmarks, [(3, 0.0)].into_iter(), true, &[0]);
        for state in 0..3 {
            assert_eq!(lost.get(&landmarks, state), f64::INFINITY);
        }
        assert_eq!(lost.get(&landmarks, 3), 0.0);
        let mixed = LandmarkBound::new(&landmarks, [(2, 1.0), (3, 0.0)].into_iter(), true, &[0]);
        for state in 0..3 {
            let value = mixed.get(&landmarks, state);
            assert!(!value.is_nan() && value <= [9.0, 4.0, 1.0][state]);
        }
        // No seeds: no bound.
        let none = LandmarkBound::new(&landmarks, std::iter::empty(), false, &[]);
        assert_eq!(none.get(&landmarks, 1), 0.0);
        // A pass over every state gives the same.
        for bound in [&towards, &from, &lost, &mixed, &none] {
            let mut all = vec![-1.0; 4];
            bound.fill(&landmarks, &mut all);
            for (state, value) in all.iter().enumerate() {
                assert_eq!(value.to_bits(), bound.get(&landmarks, state).to_bits());
            }
        }
    }
}
