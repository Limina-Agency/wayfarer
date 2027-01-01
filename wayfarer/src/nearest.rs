//! Nearest targets: the `k` targets cheapest to reach from a source (or to
//! reach it from), by route cost.
//!
//! The answer is defined by the matrix: the `k` cheapest reachable cells of
//! the matrix between the source and every target, ties by target index.
//! With more targets than `k`, only the cells that can be among them are
//! searched:
//!
//! 1. Every target gets a lower bound on its cell from the CCH potentials,
//!    without a search: destination-only roads open, no approach costs and
//!    the cheapest edge costs, so it bounds the matrix's cell on every pass
//!    (strict, confined to the cell's own pockets, or relaxed), whichever
//!    candidates that cell then uses.
//! 2. The `k` targets of the least bounds get their matrix cells: a matrix
//!    of the source and those targets alone, since a cell does not depend on
//!    the other targets (each is confined to its own two points'
//!    destination-only pockets). With fewer than `k` reachable, twice as
//!    many, and so on.
//! 3. The targets whose bound does not exceed the k-th cost get their cells
//!    too, and the `k` cheapest of all are the answer: every other target's
//!    cell costs more.
//!
//! Where no potentials are close to the request's costs (a speed cap, other
//! costing options), or too many bounds stay below the k-th cost, a column
//! is searched in full, and from the source a row expansion stops early
//! instead of flooding to the farthest target: a bounding row stops once
//! `after` targets (first `2k`) have their path, and its paths and the lower
//! bounds it reports for the targets it left open take the place of step 1's
//! bounds. With fewer than `k` cells found, `after` doubles and the row runs
//! again.
//!
//! With a dynamic overlay's split or virtual edges, or a visited-edge
//! budget (which applies to whole rows), the matrix row or column is
//! searched in full. Overlays are applied once, into the options of every
//! search.

use crate::correlator::Correlator;
use crate::limits::MAX_NEAREST_TARGETS;
use crate::matrix::{RowStop, matrix_cell_grid};
use crate::search::RoutingEngine;
use crate::trip::{apply_query_overlays, invalid_point};
use crate::types::{
    CorrelatedLocation, CorrelationPolicy, NearestDirection, NearestHit, NearestRequest,
    NearestResult, RouteError, RouteMatrixCell, RouteMatrixCellStatus, RouteMatrixRequest,
};

impl NearestRequest {
    /// Checks the request against [`crate::limits`]: `k` between 1 and the
    /// target count, at most [`MAX_NEAREST_TARGETS`] targets, valid
    /// coordinates, and the overlays and options a matrix accepts.
    /// [`RoutingEngine::nearest`] runs it first.
    pub fn validate(&self) -> Result<(), RouteError> {
        if self.targets.len() > MAX_NEAREST_TARGETS {
            return Err(RouteError::RequestTooLarge {
                what: "nearest targets",
            });
        }
        if self.k == 0 || self.k > self.targets.len() {
            return Err(RouteError::InvalidRequest {
                reason: "k must be between 1 and the target count",
            });
        }
        if invalid_point(self.source) || self.targets.iter().copied().any(invalid_point) {
            return Err(RouteError::InvalidRequest {
                reason: "location coordinates",
            });
        }
        self.matrix(vec![self.source], Vec::new()).validate()
    }

    fn matrix(
        &self,
        sources: Vec<crate::GeoPoint>,
        targets: Vec<crate::GeoPoint>,
    ) -> RouteMatrixRequest {
        RouteMatrixRequest {
            sources,
            targets,
            profile: self.profile,
            options: self.options.clone(),
            overlays: self.overlays.clone(),
            departure_at_ms: self.departure_at_ms,
            traffic_speeds: self.traffic_speeds.clone(),
            include_edge_ids: self.include_edge_ids,
            max_duration_s: None,
            max_distance_m: None,
        }
    }

    /// The matrix between the source and `points`, some of the targets, in
    /// the request's direction.
    fn between(&self, points: Vec<crate::GeoPoint>) -> RouteMatrixRequest {
        match self.direction {
            NearestDirection::FromSource => self.matrix(vec![self.source], points),
            NearestDirection::ToSource => self.matrix(points, vec![self.source]),
        }
    }
}

/// How many cells beyond `k` the k-th cost may leave in question before a
/// row or column search is the better way to settle them.
const MOST_MORE_CELLS: usize = 32;

/// What the searches of one request add up to.
#[derive(Default)]
struct Searched {
    rows: usize,
    visited_edges: usize,
}

impl RoutingEngine {
    /// The `request.k` targets cheapest to travel to from `request.source`
    /// (or, `to_source`, from which to travel to it), cheapest first: the
    /// `k` cheapest reachable cells of the matrix between the source and
    /// every target, with their costs, durations, distances and paths. A
    /// request that fails [`NearestRequest::validate`] fails with its
    /// reason; so does one whose source has no road within reach
    /// (`no_candidate`) or that is cancelled. Unreachable targets are left
    /// out, so there may be fewer than `k` hits.
    pub fn nearest(&self, mut request: NearestRequest) -> Result<NearestResult, RouteError> {
        request.validate()?;
        let access = self.route_graph_view();
        if !access.is_ready() {
            return Err(RouteError::GraphNotReady);
        }
        if !access.has_route_edges_for_profile(request.profile) {
            return Err(RouteError::ImpossibleMobilityProfile {
                profile: request.profile,
            });
        }
        self.validate_sar(&request.options, request.profile)?;
        // Overlays are applied once, into the options every search shares.
        apply_query_overlays(
            self,
            &request.overlays,
            request.traffic_speeds.as_ref(),
            request.profile,
            request.departure_at_ms,
            &mut request.options,
        )?;
        request.overlays.clear();
        request.traffic_speeds = None;
        request.options.cancellation.check()?;

        let policy = CorrelationPolicy::from(&request.options);
        let correlator = Correlator::new(access);
        let correlate = |point, role| {
            correlator
                .search_expanding(point, request.profile, role, &policy, &Default::default())
                .candidates
        };
        // From the source, the source is the origin and the targets the
        // destinations; to it, the other way round.
        let (source_role, target_role) = match request.direction {
            NearestDirection::FromSource => (
                crate::access::AccessRole::Origin,
                crate::access::AccessRole::Destination,
            ),
            NearestDirection::ToSource => (
                crate::access::AccessRole::Destination,
                crate::access::AccessRole::Origin,
            ),
        };
        let source = correlate(request.source, source_role);
        if source.is_empty() {
            return Err(RouteError::NoCandidate {
                endpoint: match request.direction {
                    NearestDirection::FromSource => "origin",
                    NearestDirection::ToSource => "destination",
                },
            });
        }
        let targets = request
            .targets
            .iter()
            .map(|target| correlate(*target, target_role))
            .collect::<Vec<_>>();
        let no_candidate_target_indexes = (0..targets.len())
            .filter(|target| targets[*target].is_empty())
            .collect::<Vec<_>>();

        let mut searched = Searched::default();
        let hits = if self.searches_in_full(&request) {
            self.nearest_in_full(&request, &mut searched)?
        } else {
            let mut cells = NearestCells::new(&request);
            match self.nearest_by_bounds(&mut cells, &source, &targets, &mut searched)? {
                Some(hits) => hits,
                None => match request.direction {
                    NearestDirection::ToSource => self.nearest_in_full(&request, &mut searched)?,
                    NearestDirection::FromSource => {
                        self.nearest_from_source(&mut cells, &source, &targets, &mut searched)?
                    }
                },
            }
        };
        Ok(NearestResult {
            target_count: request.targets.len(),
            hits,
            no_candidate_target_indexes,
            row_count: searched.rows,
            visited_edge_count: searched.visited_edges,
        })
    }

    /// Whether the row or column is searched in full: no more targets than `k`, a visited-edge budget, or a dynamic
    /// overlay patch.
    fn searches_in_full(&self, request: &NearestRequest) -> bool {
        request.targets.len() <= request.k
            || request.options.max_visited_edge_count.is_some()
            || request
                .options
                .dynamic_overlay
                .as_ref()
                .is_some_and(|overlay| {
                    !overlay.split_edge_ranges.is_empty() || !overlay.virtual_edges.is_empty()
                })
    }

    /// Every cell of the matrix row or column.
    fn nearest_in_full(
        &self,
        request: &NearestRequest,
        searched: &mut Searched,
    ) -> Result<Vec<NearestHit>, RouteError> {
        let all = self.matrix(request.between(request.targets.clone()));
        searched.add(&all);
        request.options.cancellation.check()?;
        let target = |cell: &RouteMatrixCell| match request.direction {
            NearestDirection::FromSource => cell.target_index,
            NearestDirection::ToSource => cell.source_index,
        };
        Ok(cheapest(
            all.cells.iter().map(|cell| (target(cell), cell)),
            request.k,
        ))
    }

    /// The search by bounds of the module docs; `None` when no potentials
    /// are close to the request's costs or too many targets stay in
    /// question. The cells searched by then are in `cells`.
    fn nearest_by_bounds(
        &self,
        cells: &mut NearestCells<'_>,
        source: &[CorrelatedLocation],
        targets: &[Vec<CorrelatedLocation>],
        searched: &mut Searched,
    ) -> Result<Option<Vec<NearestHit>>, RouteError> {
        let request = cells.request;
        let source = [source];
        let targets = targets.iter().map(Vec::as_slice).collect::<Vec<_>>();
        let (sources, targets) = match request.direction {
            NearestDirection::FromSource => (&source[..], &targets[..]),
            NearestDirection::ToSource => (&targets[..], &source[..]),
        };
        let mut stop = RowStop {
            by_potentials: true,
            ..Default::default()
        };
        self.package().in_matrix_pool(|| {
            self.matrix_cells(
                &request.between(request.targets.clone()),
                sources,
                targets,
                &mut matrix_cell_grid(sources.len(), targets.len()),
                true,
                None,
                None,
                Some(&mut stop),
            )
        })?;
        if !stop.by_potentials {
            return Ok(None);
        }
        let mut order = stop.bounds;
        order.retain(|(_, bound)| bound.is_finite());
        order.sort_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)));
        let order_of =
            |bounds: &[(usize, f64)]| bounds.iter().map(|(target, _)| *target).collect::<Vec<_>>();
        let mut first = request.k.min(order.len());
        loop {
            cells.search(self, &order_of(&order[..first]), searched)?;
            let found = cells.hits();
            if found.len() == request.k {
                let kth = found[request.k - 1].cost;
                let end = order.partition_point(|(_, bound)| *bound <= kth);
                if end > first + request.k.max(MOST_MORE_CELLS) {
                    return Ok(None);
                }
                cells.search(self, &order_of(&order[..end]), searched)?;
                return Ok(Some(cells.hits()));
            }
            if first == order.len() {
                return Ok(Some(found));
            }
            first = first.saturating_mul(2).min(order.len());
        }
    }

    /// The early-stopping row of the module docs.
    fn nearest_from_source(
        &self,
        cells: &mut NearestCells<'_>,
        source: &[CorrelatedLocation],
        targets: &[Vec<CorrelatedLocation>],
        searched: &mut Searched,
    ) -> Result<Vec<NearestHit>, RouteError> {
        let request = cells.request;
        let matrix_request = request.between(request.targets.clone());
        let source_candidates = [source];
        let target_candidates = targets.iter().map(Vec::as_slice).collect::<Vec<_>>();
        let searchable = targets.iter().filter(|target| !target.is_empty()).count();
        let mut after = request.k.saturating_mul(2).min(searchable).max(1);
        loop {
            let mut stop = RowStop {
                after,
                ..Default::default()
            };
            let mut bounding = matrix_cell_grid(1, request.targets.len());
            let (expansions, visited, _) = self.package().in_matrix_pool(|| {
                self.matrix_cells(
                    &matrix_request,
                    &source_candidates,
                    &target_candidates,
                    &mut bounding,
                    true,
                    None,
                    None,
                    Some(&mut stop),
                )
            })?;
            searched.rows += expansions;
            searched.visited_edges += visited;
            request.options.cancellation.check()?;

            let mut open = vec![false; request.targets.len()];
            for (target, _) in &stop.bounds {
                open[*target] = true;
            }
            let settled = (0..request.targets.len())
                .filter(|target| !open[*target] && !targets[*target].is_empty())
                .collect::<Vec<_>>();
            cells.search(self, &settled, searched)?;
            let found = cells.hits();
            if stop.bounds.is_empty() {
                return Ok(found);
            }
            if found.len() == request.k {
                // Every open target whose bound does not exceed the k-th cost
                // may still beat it (or tie it at a lower index): search
                // those cells too. The k-th cost can only fall, so the others
                // stay out.
                let kth = found[request.k - 1].cost;
                let contenders = stop
                    .bounds
                    .iter()
                    .filter(|(_, bound)| *bound <= kth)
                    .map(|(target, _)| *target)
                    .collect::<Vec<_>>();
                cells.search(self, &contenders, searched)?;
                return Ok(cells.hits());
            }
            // Fewer than k reachable among the settled: settle more. A row
            // asked for every target stops only once it has them all.
            if after >= searchable {
                return Ok(found);
            }
            after = after.saturating_mul(2).min(searchable);
        }
    }
}

/// The cells of a nearest request searched so far, by target.
struct NearestCells<'r> {
    request: &'r NearestRequest,
    cells: Vec<Option<RouteMatrixCell>>,
}

impl<'r> NearestCells<'r> {
    fn new(request: &'r NearestRequest) -> Self {
        Self {
            request,
            cells: vec![None; request.targets.len()],
        }
    }

    /// Searches the cells of those of `targets` that have none yet.
    fn search(
        &mut self,
        engine: &RoutingEngine,
        targets: &[usize],
        searched: &mut Searched,
    ) -> Result<(), RouteError> {
        let request = self.request;
        let wanted = targets
            .iter()
            .copied()
            .filter(|target| self.cells[*target].is_none())
            .collect::<Vec<_>>();
        if wanted.is_empty() {
            return Ok(());
        }
        let points = wanted
            .iter()
            .map(|target| request.targets[*target])
            .collect();
        let found = engine.matrix(request.between(points));
        searched.add(&found);
        request.options.cancellation.check()?;
        for cell in found.cells {
            let index = match request.direction {
                NearestDirection::FromSource => cell.target_index,
                NearestDirection::ToSource => cell.source_index,
            };
            self.cells[wanted[index]] = Some(cell);
        }
        Ok(())
    }

    /// The `k` cheapest of them.
    fn hits(&self) -> Vec<NearestHit> {
        cheapest(
            self.cells
                .iter()
                .enumerate()
                .filter_map(|(target, cell)| Some((target, cell.as_ref()?))),
            self.request.k,
        )
    }
}

impl Searched {
    fn add(&mut self, result: &crate::RouteMatrixResult) {
        self.rows += result.source_expansion_count;
        self.visited_edges += result.visited_edge_count;
    }
}

/// The `k` cheapest reachable cells, as hits for their targets, ties by
/// target index.
fn cheapest<'c>(
    cells: impl Iterator<Item = (usize, &'c RouteMatrixCell)>,
    k: usize,
) -> Vec<NearestHit> {
    let mut hits = cells
        .filter(|(_, cell)| cell.status == RouteMatrixCellStatus::Reachable)
        .filter_map(|(target_index, cell)| {
            Some(NearestHit {
                target_index,
                cost: cell.cost?,
                distance_m: cell.distance_m?,
                duration_s: cell.duration_s?,
                edge_ids: cell.edge_ids.clone(),
            })
        })
        .collect::<Vec<_>>();
    hits.sort_by(|a, b| {
        a.cost
            .total_cmp(&b.cost)
            .then(a.target_index.cmp(&b.target_index))
    });
    hits.truncate(k);
    hits
}
