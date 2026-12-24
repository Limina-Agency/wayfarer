//! Reference searches: the parity oracle for tests and harnesses.
//!
//! Test support, not a production path. [`ReferenceEngine`] answers route,
//! matrix and isochrone requests with plain Dijkstra over the in-memory road
//! graph's own records ([`GraphAccess`]): edge costs and durations from
//! `CostingPolicy` (so every costing option and per-edge
//! block/avoid/multiplier applies exactly as the package's columns and
//! overrides are meant to), turn costs from
//! `CostingPolicy::transition_cost_for_records`, and simple and complex
//! restrictions from the road graph's resolved restrictions. The searches read
//! a routing package only for the elevation sampled when it was built (the
//! road graph has none) and for the order of in-edges; correlation and route legs run on one built in
//! memory from the same road graph, as the engine's do.
//!
//! The search semantics are the routing package's (see `package/search.rs`,
//! `package/search/analysis.rs` and `package/search/patch.rs`), written out
//! independently and without goal direction:
//!
//! - one label per directed edge (per arc with an overlay), or per edge and
//!   path context with [`ReferenceEngine::with_path_context`], which makes
//!   the oracle exact under complex restrictions; seeds on the partially
//!   traversed origin edges, destinations finished from the source node of
//!   the destination edge (never onto an edge already on the path);
//! - a direct same-edge path when an origin lies behind a destination on one
//!   edge (routes take the first such pair, matrices the cheapest);
//! - dynamic overlays as a patch: split edges leave the graph and their usable
//!   ranges become fragments between stops (range ends and connector
//!   attachments), connectors are virtual arcs, a connector starts a new
//!   restriction context, and turn costs and restrictions apply where an arc
//!   enters an edge at its start node;
//! - isochrones as one bounded expansion that records reach per relaxation
//!   (a U-turn onto the opposing edge pays its turn cost, as on routes) and
//!   reports boundary crossings per contour. Isochrone overlays are limited
//!   to full blocks. A reverse isochrone grows chains backwards over the
//!   in-edges (in the package's order), with restriction contexts of chains
//!   (`Records::backward_context`), and by time keeps the cheaper
//!   of two labels that tie on time, as the package expansion does.
//!
//! Budgets (`max_visited_edge_count`) are ignored by routes and matrices: the
//! oracle always searches to completion. Isochrones honour
//! `max_expansion_edge_count` with the package expansion's counting.

use rustc_hash::FxHashMap;

use crate::correlator::{CandidateSearch, Correlator};
use crate::costing::CostingPolicy;
use crate::graph_access::GraphAccess;
use crate::graph_view::PackageGraphView;
use crate::matrix::components_are_disconnected as matrix_components_are_disconnected;
use crate::matrix::{
    MatrixPath, apply_matrix_error, apply_matrix_path, cell_mut, matrix_cell_grid, retries_relaxed,
    take_relaxed_cells,
};
use crate::package::destination::strict_destination_only;
use crate::package::search::approach_cost_of;
use crate::route_leg::build_route_result;
use crate::search::{SearchRoute, components_are_disconnected, relaxed_correlation_retry};
use crate::types::{
    CorrelatedLocation, CorrelationPolicy, GeoPoint, LegRequest, LegResult, MobilityProfile,
    RouteAreaIsochroneRequest, RouteAreaIsochroneResult, RouteError, RouteIsochroneRequest,
    RouteIsochroneResult, RouteMatrixCell, RouteMatrixRequest, RouteMatrixResult, RouteOptions,
};

mod isochrone;
mod overlay;
mod plain;
mod queue;
mod records;

use isochrone::{IsochronePass, isochrone, isochrone_pass, isochrone_result};
use overlay::{OverlayModel, OverlayPath, overlay_route, overlay_search};
use plain::{PlainPath, cheapest_direct, plain_route, plain_search};
use records::Records;

const NONE: u32 = u32::MAX;
const FRACTION_EPSILON: f64 = f64::EPSILON;
/// A seed shorter than this traverses nothing.
const TRAVERSED_EPSILON: f64 = 1e-9;

/// A candidate's costed access stretch (`crate::access`), written out as
/// (cost, duration, distance): its snap distance at the access pace, the
/// time times the cost factor for its cost; a priced access as priced. Zeros
/// without one.
fn access_of(candidate: &CorrelatedLocation) -> Access {
    let Some(access) = &candidate.access else {
        return Access::default();
    };
    if let Some(priced) = &access.priced {
        return Access {
            cost: priced.cost,
            duration_s: priced.duration_s,
            distance_m: priced.distance_m,
        };
    }
    let distance_m = if candidate.distance_m.is_finite() {
        candidate.distance_m.max(0.0)
    } else {
        0.0
    };
    let duration_s = distance_m / access.pace_mps;
    Access {
        cost: access.cost_factor * duration_s,
        duration_s,
        distance_m,
    }
}

/// The totals of a path's costed access stretches, which matrix cells and
/// isochrone reach include and route searches leave to leg building.
#[derive(Debug, Clone, Copy, Default)]
struct Access {
    cost: f64,
    duration_s: f64,
    distance_m: f64,
}

impl std::ops::Add for Access {
    type Output = Self;

    fn add(self, other: Self) -> Self {
        Self {
            cost: self.cost + other.cost,
            duration_s: self.duration_s + other.duration_s,
            distance_m: self.distance_m + other.distance_m,
        }
    }
}

/// Approach costs (`package::search::approach_costs`), written out: each
/// `(target, candidate)`'s snap distance beyond the nearest candidate of the
/// same target, priced by `approach_cost_of`; a candidate with costed access
/// pays its access cost instead.
fn approach_costs(candidates: &[(usize, &CorrelatedLocation)]) -> Vec<f64> {
    let distance = |candidate: &CorrelatedLocation| {
        if candidate.distance_m.is_finite() {
            candidate.distance_m.max(0.0)
        } else {
            0.0
        }
    };
    let mut nearest = FxHashMap::<usize, f64>::default();
    for (target, candidate) in candidates {
        let entry = nearest.entry(*target).or_insert(f64::INFINITY);
        *entry = entry.min(distance(candidate));
    }
    candidates
        .iter()
        .map(|(target, candidate)| match &candidate.access {
            Some(_) => access_of(candidate).cost,
            None => approach_cost_of(distance(candidate) - nearest[target]),
        })
        .collect()
}

/// The approach costs of one endpoint's candidates.
fn endpoint_approach(candidates: &[CorrelatedLocation]) -> Vec<f64> {
    approach_costs(
        &candidates
            .iter()
            .map(|candidate| (0, candidate))
            .collect::<Vec<_>>(),
    )
}
/// Records kept per query before the cache starts over (bounds memory on
/// regional searches).
const RECORD_CACHE_LIMIT: usize = 400_000;

/// The reference engine over one road graph. See the module docs.
pub struct ReferenceEngine<'a> {
    access: GraphAccess<'a>,
    /// The same road graph as a routing package, for correlation and route
    /// legs.
    view: PackageGraphView,
    path_context: usize,
    /// Destination-only edges grouped into pockets per profile slot, on
    /// first use.
    destination_pockets:
        [std::cell::OnceCell<DestinationPockets>; wayfarer_package::format::PROFILE_SLOTS],
}

/// The road graph's destination-only edges a profile may use, by connected
/// pocket (`package::destination`, written out over the graph's own
/// records).
struct DestinationPockets {
    pocket_of: FxHashMap<u64, usize>,
    members: Vec<Vec<u64>>,
}

impl<'a> ReferenceEngine<'a> {
    /// The reference engine over `graph`. `package` must be the routing
    /// package built from this same graph (with the default build options):
    /// correlation and route legs read it.
    pub fn new(
        graph: &'a wayfarer_road_graph::RoadGraph,
        package: std::sync::Arc<crate::RoutingPackage>,
    ) -> Self {
        Self::from_access(GraphAccess::new(graph), package)
    }

    /// As [`ReferenceEngine::new`], over a prepared graph access.
    pub fn from_access(
        access: GraphAccess<'a>,
        package: std::sync::Arc<crate::RoutingPackage>,
    ) -> Self {
        Self {
            access,
            view: PackageGraphView::new(package),
            path_context: 0,
            destination_pockets: Default::default(),
        }
    }

    fn destination_pockets(&self, profile: MobilityProfile) -> &DestinationPockets {
        self.destination_pockets[wayfarer_package::format::profile_slot(profile)].get_or_init(
            || {
                let mask = profile.mobility_mode_mask();
                let records = (0..self.access.raw_edge_count())
                    .filter_map(|raw| self.access.edge_record_by_raw_edge_index(raw))
                    .filter(|record| {
                        record.shared_info.is_destination_only
                            && record.edge.mobility_mode_mask & mask != 0
                    })
                    .map(|record| {
                        (
                            record.edge.edge_id,
                            record.source_index.index(),
                            record.target_index.index(),
                        )
                    })
                    .collect::<Vec<_>>();
                // Merge pockets until no edge joins two: slow, plain and exact.
                let mut pocket_of_node = FxHashMap::<usize, usize>::default();
                let mut members = Vec::<Vec<(u64, usize, usize)>>::new();
                for record in records {
                    let (_, source, target) = record;
                    let mut pocket = None;
                    for node in [source, target] {
                        if let Some(found) = pocket_of_node.get(&node).copied() {
                            match pocket {
                                None => pocket = Some(found),
                                Some(kept) if kept != found => {
                                    let moved = std::mem::take(&mut members[found]);
                                    for (_, source, target) in &moved {
                                        pocket_of_node.insert(*source, kept);
                                        pocket_of_node.insert(*target, kept);
                                    }
                                    members[kept].extend(moved);
                                }
                                Some(_) => {}
                            }
                        }
                    }
                    let pocket = pocket.unwrap_or_else(|| {
                        members.push(Vec::new());
                        members.len() - 1
                    });
                    members[pocket].push(record);
                    pocket_of_node.insert(source, pocket);
                    pocket_of_node.insert(target, pocket);
                }
                let members = members
                    .into_iter()
                    .filter(|pocket| !pocket.is_empty())
                    .map(|pocket| pocket.into_iter().map(|(edge, ..)| edge).collect())
                    .collect::<Vec<Vec<u64>>>();
                let pocket_of = members
                    .iter()
                    .enumerate()
                    .flat_map(|(index, pocket)| pocket.iter().map(move |edge| (*edge, index)))
                    .collect();
                DestinationPockets { pocket_of, members }
            },
        )
    }

    /// Records for one pass: strict (destination-only edges blocked but for
    /// the pockets around `endpoints`) or relaxed.
    fn records<'r>(
        &'r self,
        profile: MobilityProfile,
        options: &'r RouteOptions,
        allow_destination_only: bool,
        endpoints: impl IntoIterator<Item = u64>,
    ) -> Records<'r> {
        let mut records = Records::new(&self.access, profile, options, allow_destination_only);
        records.package_order = Some(self.view.routing_package().view());
        if !allow_destination_only {
            let pockets = self.destination_pockets(profile);
            let unblocked = endpoints
                .into_iter()
                .filter_map(|edge| pockets.pocket_of.get(&edge))
                .flat_map(|pocket| pockets.members[*pocket].iter().copied())
                .collect();
            records.unblocked = Some((CostingPolicy::new(profile, options), unblocked));
        }
        records
    }

    /// Routes and matrices (plain and overlay) keep one label per (edge or
    /// arc, last `edges` traversed edges) instead of one per edge. With
    /// `edges` at least the longest required prefix of a complex
    /// restriction, they are exact under complex restrictions too: one label
    /// per edge can lose a legal continuation when the cheapest way onto an
    /// edge is the start of a forbidden sequence and a dearer way onto it is
    /// not.
    ///
    /// Isochrones report a boundary crossing per relaxation, so a finer key
    /// would add crossings rather than change reach: with any `edges > 0`
    /// they key labels by the longest suffix of the path that starts some
    /// required prefix (found by comparing suffixes with every prefix), the
    /// coarsest key that is still exact.
    pub fn with_path_context(mut self, edges: usize) -> Self {
        self.path_context = edges;
        self
    }

    /// As [`ReferenceEngine::new`], owning the graph (a loaded snapshot, for
    /// whole-region comparisons).
    pub fn from_owned_graph(
        graph: std::sync::Arc<wayfarer_road_graph::RoadGraph>,
        package: std::sync::Arc<crate::RoutingPackage>,
    ) -> ReferenceEngine<'static> {
        let index = std::sync::Arc::new(crate::graph_access::RouteGraphIndex::build(&graph));
        ReferenceEngine::from_access(GraphAccess::from_owned(graph, index), package)
    }

    fn ready(&self, profile: MobilityProfile) -> Result<(), RouteError> {
        if !self.access.is_ready() {
            return Err(RouteError::GraphNotReady);
        }
        if !self.access.has_route_edges_for_profile(profile) {
            return Err(RouteError::ImpossibleMobilityProfile { profile });
        }
        Ok(())
    }

    fn correlate(
        &self,
        point: GeoPoint,
        profile: MobilityProfile,
        role: crate::access::AccessRole,
        policy: &CorrelationPolicy,
        options: &crate::types::RouteEndpointOptions,
    ) -> CandidateSearch {
        let correlator = Correlator::new(&self.view);
        let search = correlator.search_expanding(point, profile, role, policy, options);
        if search.candidates.is_empty()
            && options.has_scoring_hints()
            && let Some(retry) = relaxed_correlation_retry(
                &correlator,
                point,
                profile,
                policy,
                options,
                search.clone(),
            )
        {
            return retry;
        }
        search
    }

    /// The shortest route, with legs built from the road graph's records.
    /// Alternatives are not searched.
    pub fn route_leg(&self, request: LegRequest) -> Result<LegResult, RouteError> {
        self.ready(request.profile)?;
        let policy = CorrelationPolicy::from(&request.options);
        let origins = self
            .correlate(
                request.origin,
                request.profile,
                crate::access::AccessRole::Origin,
                &policy,
                &request.origin_options,
            )
            .candidates;
        if origins.is_empty() {
            return Err(RouteError::NoCandidate { endpoint: "origin" });
        }
        let destinations = self
            .correlate(
                request.destination,
                request.profile,
                crate::access::AccessRole::Destination,
                &policy,
                &request.destination_options,
            )
            .candidates;
        if destinations.is_empty() {
            return Err(RouteError::NoCandidate {
                endpoint: "destination",
            });
        }
        // Components are the legal network's (see the engine's route).
        if crate::sar::SarOpenEdges::of(&request.options).is_none()
            && components_are_disconnected(&self.view, &origins, &destinations)
        {
            return Err(RouteError::Disconnected);
        }
        let strict = strict_destination_only(&request.options, request.profile);
        let route = match self.route_search(&request, &origins, &destinations, !strict) {
            Err(error) if strict && error.is_no_path() => {
                self.route_search(&request, &origins, &destinations, true)?
            }
            result => result?,
        };
        let mut result = build_route_result(&self.view, route, request.profile, &request.options)?;
        crate::sar::add_off_network_uses(
            &mut result,
            request.origin,
            request.destination,
            request.profile,
            &request.options,
        );
        Ok(result)
    }

    fn route_search(
        &self,
        request: &LegRequest,
        origins: &[CorrelatedLocation],
        destinations: &[CorrelatedLocation],
        allow_destination_only: bool,
    ) -> Result<SearchRoute, RouteError> {
        let records = self.records(
            request.profile,
            &request.options,
            allow_destination_only,
            origins
                .iter()
                .chain(destinations)
                .map(|location| location.edge_id),
        );
        if let Some(model) = request
            .options
            .dynamic_overlay
            .as_ref()
            .map(|overlay| OverlayModel::new(&records, overlay))
            .filter(|model| !model.is_empty())
        {
            let targets = destinations.iter().map(|location| (0, location));
            let path = overlay_search(
                &records,
                &model,
                origins,
                targets.collect(),
                1,
                self.path_context,
            )
            .pop()
            .flatten()
            .ok_or(RouteError::NoPath {
                visited_edge_count: 0,
            })?;
            return Ok(overlay_route(
                &self.view,
                request,
                origins,
                destinations,
                path,
            ));
        }
        // The cheapest origin behind a destination on the same edge competes
        // with the searched path.
        let direct = cheapest_direct(&records, origins, destinations);
        let targets = destinations.iter().map(|location| (0, location)).collect();
        let searched = plain_search(&records, origins, targets, 1, self.path_context)
            .pop()
            .flatten();
        let path = match (searched, direct) {
            (Some(searched), Some(direct))
                if direct.total <= searched.total + 1e-7 * searched.total.max(1.0) =>
            {
                direct
            }
            (Some(searched), _) => searched,
            (None, direct) => direct.ok_or(RouteError::NoPath {
                visited_edge_count: 0,
            })?,
        };
        Ok(plain_route(
            &self.view,
            &origins[path.origin],
            &destinations[path.destination],
            path,
        ))
    }

    /// Every cell, one expansion per source row. Dynamic overlays drop their
    /// endpoint connectors, which belong to a route's own endpoints.
    pub fn matrix(&self, request: RouteMatrixRequest) -> RouteMatrixResult {
        let source_count = request.sources.len();
        let target_count = request.targets.len();
        let mut cells = matrix_cell_grid(source_count, target_count);
        let result = |cells, source_expansion_count, expanded: [Vec<Option<u32>>; 2]| {
            let [sources, targets] = expanded;
            RouteMatrixResult {
                source_count,
                target_count,
                cells,
                source_expansion_count,
                visited_edge_count: 0,
                settled_node_count: 0,
                source_expanded_correlation_distances_m: sources,
                target_expanded_correlation_distances_m: targets,
            }
        };
        if let Err(error) = self.ready(request.profile) {
            for cell in &mut cells {
                apply_matrix_error(cell, &error);
            }
            return result(cells, 0, Default::default());
        }
        let policy = CorrelationPolicy::from(&request.options);
        let policy = &policy;
        let correlate = |role| {
            move |point| {
                Correlator::new(&self.view).search_expanding(
                    point,
                    request.profile,
                    role,
                    policy,
                    &Default::default(),
                )
            }
        };
        let source_searches = request
            .sources
            .iter()
            .copied()
            .map(correlate(crate::access::AccessRole::Origin))
            .collect::<Vec<_>>();
        let target_searches = request
            .targets
            .iter()
            .copied()
            .map(correlate(crate::access::AccessRole::Destination))
            .collect::<Vec<_>>();
        let expanded = [
            crate::matrix::expanded_correlation_distances(&source_searches),
            crate::matrix::expanded_correlation_distances(&target_searches),
        ];
        let sources = source_searches
            .into_iter()
            .map(|search| search.candidates)
            .collect::<Vec<_>>();
        let targets = target_searches
            .into_iter()
            .map(|search| search.candidates)
            .collect::<Vec<_>>();
        for (source, candidates) in sources.iter().enumerate() {
            if candidates.is_empty() {
                for target in 0..target_count {
                    apply_matrix_error(
                        cell_mut(&mut cells, target_count, source, target),
                        &RouteError::NoCandidate { endpoint: "origin" },
                    );
                }
            }
        }
        for (target, candidates) in targets.iter().enumerate() {
            if candidates.is_empty() {
                for source in 0..source_count {
                    let cell = cell_mut(&mut cells, target_count, source, target);
                    if cell.failure_reason.is_none() {
                        apply_matrix_error(
                            cell,
                            &RouteError::NoCandidate {
                                endpoint: "destination",
                            },
                        );
                    }
                }
            }
        }
        let strict = strict_destination_only(&request.options, request.profile);
        let mut expansions = self.matrix_pass(&request, &sources, &targets, &mut cells, !strict);
        // Cells that cannot connect without crossing a destination-only road
        // get the relaxed search, as routes do.
        if strict && cells.iter().any(retries_relaxed) {
            let mut relaxed = cells.clone();
            expansions += self.matrix_pass(&request, &sources, &targets, &mut relaxed, true);
            take_relaxed_cells(&mut cells, relaxed);
        }
        result(cells, expansions, expanded)
    }

    /// One pass over every row, strict or relaxed (see `records`); returns
    /// the rows expanded. A strict pass unblocks, for each cell, the pockets
    /// of its own two points only, as a route between them does: a row
    /// searches its targets in groups by those pockets.
    fn matrix_pass(
        &self,
        request: &RouteMatrixRequest,
        sources: &[Vec<CorrelatedLocation>],
        targets: &[Vec<CorrelatedLocation>],
        cells: &mut [RouteMatrixCell],
        allow_destination_only: bool,
    ) -> usize {
        let target_count = targets.len();
        let records = self.records(
            request.profile,
            &request.options,
            allow_destination_only,
            sources
                .iter()
                .chain(targets)
                .flatten()
                .map(|location| location.edge_id),
        );
        let overlay = request
            .options
            .dynamic_overlay
            .as_ref()
            .map(crate::package::search::patch::analysis_overlay);
        let model = overlay
            .as_ref()
            .map(|overlay| OverlayModel::new(&records, overlay))
            .filter(|model| !model.is_empty());
        // Connectors, and roads a SAR request opens, may join weak components.
        let has_connectors = model.as_ref().is_some_and(|model| model.has_connectors())
            || crate::sar::SarOpenEdges::of(&request.options).is_some();
        let pockets = (!allow_destination_only).then(|| self.destination_pockets(request.profile));
        let pockets_of = |locations: &[CorrelatedLocation]| {
            let mut found = pockets.map_or_else(Vec::new, |pockets| {
                locations
                    .iter()
                    .filter_map(|location| pockets.pocket_of.get(&location.edge_id).copied())
                    .collect()
            });
            found.sort_unstable();
            found.dedup();
            found
        };
        let mut expansions = 0;
        for (source, origins) in sources.iter().enumerate() {
            if origins.is_empty() {
                continue;
            }
            // Cells across weak components are not searched (without
            // connectors, which may join them).
            let open = (0..target_count)
                .filter(|target| {
                    !targets[*target].is_empty()
                        && (has_connectors
                            || !matrix_components_are_disconnected(
                                &self.view,
                                origins,
                                &targets[*target],
                            ))
                })
                .collect::<Vec<_>>();
            if open.is_empty() && targets.iter().all(Vec::is_empty) {
                continue;
            }
            expansions += 1;
            let origin_pockets = pockets_of(origins);
            let mut groups = std::collections::BTreeMap::<Vec<usize>, Vec<usize>>::new();
            for target in open {
                let mut key = origin_pockets.clone();
                key.extend(pockets_of(&targets[target]));
                key.sort_unstable();
                key.dedup();
                groups.entry(key).or_default().push(target);
            }
            let mut paths = vec![None; target_count];
            for group in groups.into_values() {
                let records = self.records(
                    request.profile,
                    &request.options,
                    allow_destination_only,
                    origins
                        .iter()
                        .chain(group.iter().flat_map(|target| &targets[*target]))
                        .map(|location| location.edge_id),
                );
                let model = overlay
                    .as_ref()
                    .map(|overlay| OverlayModel::new(&records, overlay))
                    .filter(|model| !model.is_empty());
                let mut found = self.matrix_row(
                    &records,
                    model.as_ref(),
                    origins,
                    targets,
                    &group,
                    target_count,
                );
                for target in group {
                    paths[target] = found[target].take();
                }
            }
            for (target, path) in paths.into_iter().enumerate() {
                if targets[target].is_empty() {
                    continue;
                }
                let cell = cell_mut(cells, target_count, source, target);
                if let Some(path) = path {
                    apply_matrix_path(cell, path);
                } else if matrix_components_are_disconnected(&self.view, origins, &targets[target])
                {
                    apply_matrix_error(cell, &RouteError::Disconnected);
                } else {
                    apply_matrix_error(
                        cell,
                        &RouteError::NoPath {
                            visited_edge_count: 0,
                        },
                    );
                }
            }
        }
        expansions
    }

    /// The paths from `origins` to the `open` targets, on `records` (with an
    /// overlay's `model`), by target.
    fn matrix_row(
        &self,
        records: &Records<'_>,
        model: Option<&OverlayModel<'_>>,
        origins: &[CorrelatedLocation],
        targets: &[Vec<CorrelatedLocation>],
        open: &[usize],
        target_count: usize,
    ) -> Vec<Option<MatrixPath>> {
        let candidates = open
            .iter()
            .flat_map(|target| {
                targets[*target]
                    .iter()
                    .map(move |location| (*target, location))
            })
            .collect::<Vec<_>>();
        match model {
            Some(model) => overlay_search(
                records,
                model,
                origins,
                candidates,
                target_count,
                self.path_context,
            )
            .into_iter()
            .map(|path| path.map(OverlayPath::matrix_path))
            .collect(),
            None => {
                let mut paths = plain_search(
                    records,
                    origins,
                    candidates,
                    target_count,
                    self.path_context,
                );
                // A target ahead of an origin on the same edge may be
                // reached directly, at the cheapest such pair.
                for target in open {
                    if let Some(direct) = cheapest_direct(records, origins, &targets[*target])
                        && paths[*target].as_ref().is_none_or(|searched| {
                            direct.total <= searched.total + 1e-7 * searched.total.max(1.0)
                        })
                    {
                        paths[*target] = Some(direct);
                    }
                }
                paths
                    .into_iter()
                    .map(|path| path.map(PlainPath::matrix_path))
                    .collect()
            }
        }
    }

    /// One bounded expansion from the origin's candidates. Overlays may only
    /// fully block edges (the costing policy applies those).
    pub fn isochrone(
        &self,
        request: RouteIsochroneRequest,
    ) -> Result<RouteIsochroneResult, RouteError> {
        let mut result = self.isochrone_buckets(&request)?;
        // The engine's polygon builder over the oracle's buckets.
        crate::isochrone::polygon::draw(self.view.routing_package().view(), &request, &mut result);
        Ok(result)
    }

    /// The oracle's isochrone without polygons.
    fn isochrone_buckets(
        &self,
        request: &RouteIsochroneRequest,
    ) -> Result<RouteIsochroneResult, RouteError> {
        self.ready(request.profile)?;
        if let Some(overlay) = &request.options.dynamic_overlay {
            assert!(
                overlay.virtual_edges.is_empty()
                    && overlay
                        .split_edge_ranges
                        .iter()
                        .all(|split| split.usable_ranges.is_empty()),
                "the reference isochrone models overlays of full blocks only"
            );
        }
        let policy = CorrelationPolicy::from(&request.options);
        let correlator = Correlator::new(&self.view);
        let origins = crate::isochrone::origin_candidates(request, |point| {
            correlator
                .search_expanding(
                    point,
                    request.profile,
                    crate::isochrone::access_role(request),
                    &policy,
                    &Default::default(),
                )
                .candidates
        })?;
        self.isochrone_of(request, &origins)
    }

    /// Reachability of an area, as the engine's `area_isochrone` runs it:
    /// the area's roads seed one origin (`crate::isochrone::area`), and the
    /// oracle's isochrone of those candidates follows.
    pub fn area_isochrone(
        &self,
        request: RouteAreaIsochroneRequest,
    ) -> Result<RouteAreaIsochroneResult, RouteError> {
        let point = crate::isochrone::area::point_request(&request)?;
        crate::isochrone::area::validate_area(&request.area)?;
        crate::isochrone::validate_request(&point)?;
        self.ready(point.profile)?;
        let origins = crate::isochrone::area::area_candidates(
            &self.view,
            &request.area,
            point.profile,
            point.direction,
        )?;
        let mut result = self.isochrone_of(&point, &origins)?;
        crate::isochrone::polygon::draw(self.view.routing_package().view(), &point, &mut result);
        Ok(crate::isochrone::area::area_result(
            &point,
            origins.candidates.len(),
            result,
        ))
    }

    /// The oracle's isochrone of snapped origins, without polygons.
    fn isochrone_of(
        &self,
        request: &RouteIsochroneRequest,
        origins: &crate::isochrone::OriginCandidates,
    ) -> Result<RouteIsochroneResult, RouteError> {
        let context = self.path_context > 0;
        let pass = |allow_destination_only: bool| {
            let records = self.records(
                request.profile,
                &request.options,
                allow_destination_only,
                origins.candidates.iter().map(|location| location.edge_id),
            );
            isochrone(&records, request, origins, context)
        };
        if !strict_destination_only(&request.options, request.profile) {
            return Ok(pass(true));
        }
        if origins.snapped.len() > 1 {
            return Ok(self.multi_origin_isochrone(request, origins, context));
        }
        let strict = pass(false);
        if !crate::isochrone::trapped(&strict) {
            return Ok(strict);
        }
        Ok(crate::isochrone::pick_relaxed(strict, pass(true)))
    }

    /// Several origins with destination-only roads confined: as the engine
    /// does (`crate::isochrone::origin_fallbacks`), each trapped origin's
    /// relaxed isochrone merged with the strict isochrone of the others.
    fn multi_origin_isochrone(
        &self,
        request: &RouteIsochroneRequest,
        origins: &crate::isochrone::OriginCandidates,
        context: bool,
    ) -> RouteIsochroneResult {
        let records = |set: &crate::isochrone::OriginCandidates, allow_destination_only| {
            self.records(
                request.profile,
                &request.options,
                allow_destination_only,
                set.candidates.iter().map(|location| location.edge_id),
            )
        };
        let mut pass = |set: &[usize], allow_destination_only: bool, budget: Option<usize>| {
            let set = origins.only(set);
            let records = records(&set, allow_destination_only);
            let pass = isochrone_pass(&records, request, &set, context, budget);
            let reach = crate::isochrone::outcome_reach(
                pass.reached_order.iter().filter_map(|raw| {
                    let [(cost, _), (duration_s, _), (distance_m, _)] = pass.reached[raw];
                    records
                        .edge(*raw)
                        .map(|edge| (edge.id(), cost, duration_s, distance_m))
                }),
                request,
            );
            Ok((reach, pass))
        };
        let (strict, relaxed) =
            crate::isochrone::origin_fallbacks(origins.snapped.len(), &mut pass)
                .expect("reference passes do not fail");
        let mut merged = None::<IsochronePass>;
        for pass in strict.into_iter().chain(relaxed) {
            merged = Some(match merged {
                None => pass,
                Some(merged) => merged.merge(pass, &request.contours),
            });
        }
        let merged = merged.expect("at least one pass");
        isochrone_result(&records(origins, true), request, origins, merged)
    }
}
