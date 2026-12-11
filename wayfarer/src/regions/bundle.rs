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
//! [`Bundle::route_forward`] is the one-directional A*, kept as a reference.

use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use rustc_hash::FxHashMap;
use wayfarer_package::bundle::Manifest;
use wayfarer_package::format::{PortalRef, RoutingPackageError};

use super::bounds::Ordered;
use super::{RegionEdge, SeamError, bundle_bidir, bundle_search, with_plain_query};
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
use crate::{RoutingEngine, RoutingPackage, SnapRequest};

/// Offsets are lowered by this share against rounding, as the seam
/// prototype's.
const OFFSET_MARGIN: f64 = 1.0 - 1e-9;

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
    entering_sources: Vec<u32>,
    leaving_sources: Vec<u32>,
    /// By leaving column: the region and entering row it crosses into.
    crosses_into: Vec<Option<(usize, usize)>>,
    /// By entering row: the region and leaving column it comes from.
    comes_from: Vec<Option<(usize, usize)>>,
    summary: BundleRegionSummary,
}

/// Containers of one bundle, opened together (see the module docs).
pub struct Bundle {
    pub(super) regions: Vec<Region>,
    /// Potential scratch per container (forward, backward), pooled: a
    /// scratch's slots take 4 bytes per node of its container, set on first
    /// use.
    scratch: Mutex<Vec<Vec<[PotentialScratch; 2]>>>,
    /// Dense label slots and bound caches of the two-directional search per
    /// container, pooled the same way.
    search_state: Mutex<Vec<Vec<bundle_bidir::RegionState>>>,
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
        let mut bundle_id = None;
        let mut entering_at = FxHashMap::<PortalRef, (usize, usize)>::default();
        let mut regions = Vec::with_capacity(packages.len());
        for (at, package) in packages.into_iter().enumerate() {
            let file = package.file();
            let view = file.view();
            let info = file
                .region_info()
                .filter(|_| view.portal_edge_count() > 0)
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
            let (entering, leaving) = view.portal_sides();
            let source =
                |index: &u32| view.edge_source(view.portal_edge(*index as usize).edge as usize);
            for (row, index) in entering.iter().enumerate() {
                entering_at
                    .entry(view.portal_ref(*index as usize))
                    .or_insert((at, row));
            }
            let owned_node_count = (0..view.node_count as u32)
                .filter(|node| !view.is_stub(*node))
                .count();
            let summary = BundleRegionSummary {
                region_id: hex(&info.region_id),
                node_count: view.node_count,
                owned_node_count,
                portal_edges_entering: entering.len(),
                portal_edges_leaving: leaving.len(),
                matched_leaving: 0,
                portal_bound_columns: (0..32)
                    .filter(|column| view.portal_bound_columns & (1 << column) != 0)
                    .collect(),
            };
            regions.push(Region {
                region_id: info.region_id,
                entering_sources: entering.iter().map(source).collect(),
                leaving_sources: leaving.iter().map(source).collect(),
                entering: entering
                    .iter()
                    .map(|index| view.portal_edge(*index as usize).edge)
                    .collect(),
                leaving: leaving
                    .iter()
                    .map(|index| view.portal_edge(*index as usize).edge)
                    .collect(),
                crosses_into: vec![None; leaving.len()],
                comes_from: vec![None; entering.len()],
                summary,
                engine: RoutingEngine::from_package(package.clone()),
                package,
            });
        }
        let mut ids = regions.iter().map(|r| r.region_id).collect::<Vec<_>>();
        ids.sort_unstable();
        if ids.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(BundleError::NotABundle(
                "two packages share a region id".into(),
            ));
        }
        for at in 0..regions.len() {
            let package = regions[at].package.clone();
            let view = package.file().view();
            let (_, leaving) = view.portal_sides();
            for (column, index) in leaving.iter().enumerate() {
                let Some((into, row)) = entering_at
                    .get(&view.portal_ref(*index as usize))
                    .copied()
                    .filter(|(other, _)| *other != at)
                else {
                    continue;
                };
                regions[at].crosses_into[column] = Some((into, row));
                regions[at].summary.matched_leaving += 1;
                regions[into].comes_from[row] = Some((at, column));
            }
        }
        Ok(Self {
            regions,
            scratch: Mutex::new(Vec::new()),
            search_state: Mutex::new(Vec::new()),
        })
    }

    /// The bundle a manifest (`wayfarer bundle`) names: its packages,
    /// opened from paths relative to the manifest, must have the dataset and
    /// content hashes it records.
    pub fn open(manifest: &Path) -> Result<Self, BundleError> {
        let text = std::fs::read_to_string(manifest)
            .map_err(|error| BundleError::Manifest(format!("{}: {error}", manifest.display())))?;
        let parsed: Manifest = serde_json::from_str(&text)
            .map_err(|error| BundleError::Manifest(error.to_string()))?;
        if parsed.manifest_version != 1 {
            return Err(BundleError::Manifest(format!(
                "manifest version {} (this build reads 1)",
                parsed.manifest_version
            )));
        }
        let base = manifest.parent().unwrap_or(Path::new("."));
        let mut packages = Vec::with_capacity(parsed.regions.len());
        for region in &parsed.regions {
            let package = RoutingPackage::open(&base.join(&region.path))?;
            if package.dataset_hash() != region.dataset_hash
                || package.content_hash() != region.content_hash
            {
                return Err(BundleError::Manifest(format!(
                    "{} changed since the manifest was written",
                    region.path
                )));
            }
            packages.push(Arc::new(package));
        }
        let bundle = Self::new(packages)?;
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

    pub fn region_count(&self) -> usize {
        self.regions.len()
    }

    /// Container `region`'s package.
    pub fn package(&self, region: usize) -> &Arc<RoutingPackage> {
        &self.regions[region].package
    }

    /// The containers and how their portals matched.
    pub fn summary(&self) -> Vec<BundleRegionSummary> {
        self.regions.iter().map(|r| r.summary.clone()).collect()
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
    /// whose source the container owns, nearest first.
    pub fn snap(&self, request: &SnapRequest) -> Vec<BundleLocation> {
        let mut found = Vec::new();
        for (at, region) in self.regions.iter().enumerate() {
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
        let pooled = self
            .scratch
            .lock()
            .ok()
            .and_then(|mut pool| pool.pop())
            .unwrap_or_else(|| {
                (0..self.regions.len())
                    .map(|_| Default::default())
                    .collect()
            });
        let scratch: Vec<[RefCell<PotentialScratch>; 2]> = pooled
            .into_iter()
            .map(|pair| pair.map(RefCell::new))
            .collect();
        let forward_scratch = scratch.iter().map(|s| &s[0]).collect::<Vec<_>>();
        let backward_scratch = scratch.iter().map(|s| &s[1]).collect::<Vec<_>>();
        let (to_targets, reached, guided) =
            self.guidance(&views, &guides, column, &targets, false, &forward_scratch);
        let mut stats = BundleQueryStats {
            guided_region_count: guided,
            reached_state_count: reached,
            ..Default::default()
        };
        let from_sources = if bidirectional {
            let (from_sources, reached, _) =
                self.guidance(&views, &guides, column, &sources, true, &backward_scratch);
            stats.reached_state_count += reached;
            from_sources
        } else {
            Vec::new()
        };
        stats.overlay_us = started.elapsed().as_secs_f64() * 1e6;
        let get = |potentials: &[Option<LazyPotential<'_>>], region: usize, node: u32| {
            potentials[region]
                .as_ref()
                .map_or(f64::INFINITY, |potential| potential.get(node))
        };

        let searched = crate::clock::Stopwatch::start();
        let (path, counters) = if bidirectional {
            let search = bundle_bidir::Search {
                bundle: self,
                sides: &sides,
                origins: &origin_locations,
                destinations: &destination_locations,
                origin_ends: &origin_ends,
                destination_ends: &destination_ends,
                forward: |region: usize, node: u32| get(&to_targets, region, node),
                backward: |region: usize, node: u32| get(&from_sources, region, node),
            };
            let mut state = self
                .search_state
                .lock()
                .ok()
                .and_then(|mut pool| pool.pop())
                .unwrap_or_else(|| {
                    views
                        .iter()
                        .map(|view| {
                            bundle_bidir::RegionState::new(view.edge_count, view.node_count)
                        })
                        .collect()
                });
            let (path, counters) = search.run(&mut state);
            if let Ok(mut pool) = self.search_state.lock() {
                pool.push(state);
            }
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
                potential: |region: usize, node: u32| get(&to_targets, region, node),
            }
            .run()
        };
        stats.search_us = searched.elapsed().as_secs_f64() * 1e6;
        stats.crossing_count = counters.crossings;
        stats.replayed_count = counters.replayed;
        stats.unresolved_replay_count = counters.unresolved_replays;
        stats.unmatched_crossing_count = counters.unmatched;
        drop((to_targets, from_sources, forward_scratch, backward_scratch));
        if let Ok(mut pool) = self.scratch.lock() {
            pool.push(
                scratch
                    .into_iter()
                    .map(|pair| pair.map(RefCell::into_inner))
                    .collect(),
            );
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

    /// Each container's potential towards `ends` (by container: package
    /// nodes and their offsets in request costs), or with `reversed` from
    /// them, and the overlay states and containers it reached (see the
    /// module docs).
    fn guidance<'a>(
        &self,
        views: &[SearchGraph<'a>],
        guides: &[Guide<'a>],
        column: usize,
        ends: &[Vec<(u32, f64)>],
        reversed: bool,
        scratch: &[&'a RefCell<PotentialScratch>],
    ) -> (Vec<Option<LazyPotential<'a>>>, usize, usize) {
        // Offsets in the column's metric, as `CchPotential::with_offsets`
        // takes them.
        let metric_ends = ends
            .iter()
            .zip(guides)
            .map(|(ends, guide)| {
                let scale = guide.factor * POTENTIAL_MARGIN;
                ends.iter()
                    .map(|(node, offset)| (*node, offset / scale * (1.0 - 1e-12)))
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        // Per entering portal state: forward, a bound from its source (the
        // stub it crosses from) to the ends; reversed, from the ends to it.
        // Each starts at the CCH distance in the container that holds the
        // ends, in the column's metric, a hair low.
        let mut label: Vec<Vec<f64>> = self
            .regions
            .iter()
            .map(|r| vec![f64::INFINITY; r.entering_sources.len()])
            .collect();
        let mut heap = BinaryHeap::new();
        for (at, region) in self.regions.iter().enumerate() {
            if metric_ends[at].is_empty() {
                continue;
            }
            let guide = &guides[at];
            let plain = CchPotential::new(
                guide.topology,
                guide.metric,
                &metric_ends[at],
                reversed,
                1.0,
                scratch[at],
            );
            if reversed {
                // From the ends to each leaving source: the state its edge
                // crosses into.
                for (column, source) in region.leaving_sources.iter().enumerate() {
                    let value = plain.get(*source);
                    if let (true, Some((into, row))) =
                        (value.is_finite(), region.crosses_into[column])
                        && value < label[into][row]
                    {
                        label[into][row] = value;
                        heap.push(Reverse((Ordered(value), into, row)));
                    }
                }
            } else {
                for (row, source) in region.entering_sources.iter().enumerate() {
                    let value = plain.get(*source);
                    if value.is_finite() {
                        label[at][row] = value;
                        heap.push(Reverse((Ordered(value), at, row)));
                    }
                }
            }
        }
        // Over the overlay: forward backwards (the state a leaving edge
        // crosses into bounds every row of its container), reversed onwards
        // (a row bounds the state each leaving edge crosses into).
        let mut reached = 0;
        while let Some(Reverse((Ordered(value), at, row))) = heap.pop() {
            if value > label[at][row] {
                continue;
            }
            reached += 1;
            if reversed {
                let bounds = views[at].portal_bounds(column).expect("checked");
                let here = &self.regions[at];
                let width = here.leaving.len();
                for (leaving, into) in here.crosses_into.iter().enumerate() {
                    let Some((into, next_row)) = *into else {
                        continue;
                    };
                    let candidate = value + f64::from(bounds[row * width + leaving]);
                    if candidate < label[into][next_row] {
                        label[into][next_row] = candidate;
                        heap.push(Reverse((Ordered(candidate), into, next_row)));
                    }
                }
            } else {
                let Some((from, leaving)) = self.regions[at].comes_from[row] else {
                    continue;
                };
                let bounds = views[from].portal_bounds(column).expect("checked");
                let width = self.regions[from].leaving.len();
                for previous in 0..self.regions[from].entering.len() {
                    let candidate = value + f64::from(bounds[previous * width + leaving]);
                    if candidate < label[from][previous] {
                        label[from][previous] = candidate;
                        heap.push(Reverse((Ordered(candidate), from, previous)));
                    }
                }
            }
        }
        // Forward: the ends and each leaving source at the bound of the
        // state it crosses into. Reversed: the ends and each entering source
        // at its own state's bound.
        let mut guided = 0;
        let potentials = self
            .regions
            .iter()
            .enumerate()
            .map(|(at, region)| {
                let mut seeds = metric_ends[at].clone();
                if reversed {
                    for (row, source) in region.entering_sources.iter().enumerate() {
                        if label[at][row].is_finite() {
                            seeds.push((*source, label[at][row] * OFFSET_MARGIN));
                        }
                    }
                } else {
                    for (leaving, into) in region.crosses_into.iter().enumerate() {
                        if let Some((into, row)) = into
                            && label[*into][*row].is_finite()
                        {
                            seeds.push((
                                region.leaving_sources[leaving],
                                label[*into][*row] * OFFSET_MARGIN,
                            ));
                        }
                    }
                }
                if seeds.is_empty() {
                    return None;
                }
                guided += 1;
                Some(LazyPotential {
                    guide: guides[at],
                    seeds,
                    reversed,
                    scratch: scratch[at],
                    built: std::cell::OnceCell::new(),
                })
            })
            .collect();
        (potentials, reached, guided)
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

/// A container's potential, built when the search first reaches the
/// container: a route across many containers touches few of them.
struct LazyPotential<'a> {
    guide: Guide<'a>,
    seeds: Vec<(u32, f64)>,
    reversed: bool,
    scratch: &'a RefCell<PotentialScratch>,
    built: std::cell::OnceCell<CchPotential<'a>>,
}

impl LazyPotential<'_> {
    fn get(&self, node: u32) -> f64 {
        self.built
            .get_or_init(|| {
                CchPotential::new(
                    self.guide.topology,
                    self.guide.metric,
                    &self.seeds,
                    self.reversed,
                    self.guide.factor,
                    self.scratch,
                )
            })
            .get(node)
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
