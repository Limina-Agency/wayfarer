use std::collections::BTreeSet;

use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::access::AccessTotals;
use crate::cancellation::RouteCancellation;
use crate::correlator::{CandidateSearch, Correlator};
use crate::costing::CostingPolicy;
use crate::graph_view::PackageGraphView;
use crate::limits::{MAX_MATRIX_CELLS, MAX_STREAMED_MATRIX_CELLS};
use crate::package::SearchGraph;
use crate::package::columns::PotentialBase;
use crate::package::destination::relax_split_costs;
use crate::package::search::SearchState;
use crate::package::search::analysis::{
    AnalysisPath, AnalysisPoint, AnalysisQuery, MatrixSourceCandidate, MatrixTargetCandidate,
    PathPace, RowDetail, RowLimit, matrix_cell, matrix_column, matrix_row, overlay_split_costs,
    override_bounds, point_bounds, request_cost_overrides, request_duration_overrides,
    resolve_edge_id, resolve_location,
};
use crate::package::search::patch::{
    PatchCosts, PatchCounters, PatchGraph, PatchOutcome, PatchPath, PatchQuery, analysis_overlay,
    matrix_row as patch_row, run as run_patch,
};
use crate::package::turn_cch::{TurnMetric, TurnMetricKey};
use crate::package::turn_matrix::TurnCell;
use crate::search::RoutingEngine;
use crate::trip::{
    apply_query_overlays, invalid_point, validate_query_options, validate_query_overlays,
};
use crate::types::{
    CorrelatedLocation, CorrelationPolicy, MobilityProfile, RouteError, RouteMatrixCell,
    RouteMatrixCellStatus, RouteMatrixRequest, RouteMatrixResult, RouteMatrixSummary,
};

impl RouteMatrixRequest {
    /// Checks the request against [`crate::limits`]: at most
    /// [`MAX_MATRIX_CELLS`] cells, valid coordinates, the overlays and the
    /// options a route accepts (candidate limit, correlation distance,
    /// costing values, edge constraints and dynamic overlay caps). [`RoutingEngine::matrix`] runs
    /// it first; a host that wants a request-level error instead of failed
    /// cells calls it before.
    pub fn validate(&self) -> Result<(), RouteError> {
        self.validate_with(MAX_MATRIX_CELLS)
    }

    /// [`Self::validate`] for [`RoutingEngine::matrix_for_each`]: at most
    /// [`MAX_STREAMED_MATRIX_CELLS`] cells.
    pub fn validate_streamed(&self) -> Result<(), RouteError> {
        self.validate_with(MAX_STREAMED_MATRIX_CELLS)
    }

    fn validate_with(&self, max_cells: usize) -> Result<(), RouteError> {
        if self
            .sources
            .len()
            .checked_mul(self.targets.len())
            .is_none_or(|cells| cells > max_cells)
        {
            return Err(RouteError::RequestTooLarge {
                what: "matrix cells",
            });
        }
        if self
            .sources
            .iter()
            .chain(&self.targets)
            .copied()
            .any(invalid_point)
        {
            return Err(RouteError::InvalidRequest {
                reason: "location coordinates",
            });
        }
        if [self.max_duration_s, self.max_distance_m]
            .into_iter()
            .flatten()
            .any(|limit| limit.is_nan() || limit < 0.0)
        {
            return Err(RouteError::InvalidRequest {
                reason: "matrix cut-off",
            });
        }
        validate_query_overlays(&self.overlays)?;
        validate_query_options(&self.options)
    }

    /// The request's cut-off, or none.
    pub(crate) fn limit(&self) -> Option<RowLimit> {
        (self.max_duration_s.is_some() || self.max_distance_m.is_some()).then(|| RowLimit {
            max_duration_s: self.max_duration_s.unwrap_or(f64::INFINITY),
            max_distance_m: self.max_distance_m.unwrap_or(f64::INFINITY),
        })
    }
}

impl RoutingEngine {
    /// Travel between every source and every target, one cell per pair
    /// (source-major). A request that fails [`RouteMatrixRequest::validate`]
    /// fails every cell with the reason, except one with more than
    /// [`MAX_MATRIX_CELLS`] cells, which gets no cells at all.
    ///
    /// The cells are searched at once; [`Self::matrix_for_each`] searches
    /// larger matrices in blocks of sources and hands the cells over block
    /// by block instead of holding them all.
    pub fn matrix(&self, request: RouteMatrixRequest) -> RouteMatrixResult {
        let mut cells = Vec::new();
        let summary = self.matrix_blocks(request, MAX_MATRIX_CELLS, |block| {
            if cells.is_empty() {
                cells = block;
            } else {
                cells.extend(block);
            }
        });
        RouteMatrixResult {
            source_count: summary.source_count,
            target_count: summary.target_count,
            cells,
            source_expansion_count: summary.source_expansion_count,
            visited_edge_count: summary.visited_edge_count,
            settled_node_count: summary.settled_node_count,
            source_expanded_correlation_distances_m: summary
                .source_expanded_correlation_distances_m,
            target_expanded_correlation_distances_m: summary
                .target_expanded_correlation_distances_m,
        }
    }

    /// [`Self::matrix`], with each cell handed to `each` as soon as its block
    /// of sources is searched, in the same order (source-major), instead of
    /// one result holding every cell: memory stays that of one block, so a
    /// matrix may have up to [`MAX_STREAMED_MATRIX_CELLS`] cells (a
    /// 5,000 x 5,000 accessibility matrix). The cells are the ones
    /// [`Self::matrix`] gives. Returns the request's counters.
    ///
    /// A request that fails [`RouteMatrixRequest::validate_streamed`] hands
    /// over every cell failed with the reason, except one with more than
    /// [`MAX_STREAMED_MATRIX_CELLS`] cells, which hands over none (its
    /// summary's `error` says why).
    pub fn matrix_for_each(
        &self,
        request: RouteMatrixRequest,
        mut each: impl FnMut(RouteMatrixCell),
    ) -> RouteMatrixSummary {
        self.matrix_blocks(request, MAX_STREAMED_MATRIX_CELLS, |block| {
            block.into_iter().for_each(&mut each);
        })
    }

    /// Searches `request`'s cells (at most `max_cells`) in blocks of sources
    /// and hands each block's cells to `each`, in order.
    fn matrix_blocks(
        &self,
        mut request: RouteMatrixRequest,
        max_cells: usize,
        mut each: impl FnMut(Vec<RouteMatrixCell>),
    ) -> RouteMatrixSummary {
        let source_count = request.sources.len();
        let target_count = request.targets.len();
        let mut summary = RouteMatrixSummary {
            source_count,
            target_count,
            source_expansion_count: 0,
            visited_edge_count: 0,
            settled_node_count: 0,
            source_expanded_correlation_distances_m: Vec::new(),
            target_expanded_correlation_distances_m: Vec::new(),
            error: None,
        };
        let request_error = request.validate_with(max_cells).err();
        if source_count.saturating_mul(target_count) > max_cells {
            summary.error = request_error;
            return summary;
        }

        let graph_error = if request_error.is_some() {
            request_error
        } else if !self.route_graph_view().is_ready() {
            Some(RouteError::GraphNotReady)
        } else if !self
            .route_graph_view()
            .has_route_edges_for_profile(request.profile)
        {
            Some(RouteError::ImpossibleMobilityProfile {
                profile: request.profile,
            })
        } else if let Err(error) = self.validate_sar(&request.options, request.profile) {
            Some(error)
        } else if let Err(error) = apply_query_overlays(
            self,
            &request.overlays,
            request.traffic_speeds.as_ref(),
            request.profile,
            request.departure_at_ms,
            &mut request.options,
        ) {
            Some(error)
        } else {
            request.options.cancellation.check().err()
        };
        if let Some(error) = graph_error {
            for range in source_blocks(source_count, target_count) {
                let mut cells = matrix_cell_grid(range.len(), target_count);
                for cell in &mut cells {
                    cell.source_index += range.start;
                    apply_matrix_error(cell, &error);
                }
                each(cells);
            }
            summary.error = Some(error);
            return summary;
        }

        let policy = CorrelationPolicy::from(&request.options);
        let correlator = Correlator::new(self.route_graph_view());
        // Endpoints correlate in parallel, on the matrix pool: 1,500 Krakow
        // points take about 0.28 s on one thread, as long as their 1x1,500
        // matrix's cells.
        let (source_searches, target_searches) = self.package().in_matrix_pool(|| {
            let correlate = |points: &[crate::types::GeoPoint], role| {
                points
                    .par_iter()
                    .map(|point| {
                        correlator.search_expanding(
                            *point,
                            request.profile,
                            role,
                            &policy,
                            &Default::default(),
                        )
                    })
                    .collect::<Vec<_>>()
            };
            (
                correlate(&request.sources, crate::access::AccessRole::Origin),
                correlate(&request.targets, crate::access::AccessRole::Destination),
            )
        });
        summary.source_expanded_correlation_distances_m =
            expanded_correlation_distances(&source_searches);
        summary.target_expanded_correlation_distances_m =
            expanded_correlation_distances(&target_searches);
        let source_candidates = source_searches
            .iter()
            .map(|search| search.candidates.as_slice())
            .collect::<Vec<_>>();
        let target_candidates = target_searches
            .iter()
            .map(|search| search.candidates.as_slice())
            .collect::<Vec<_>>();

        // Once a block fails (cancelled), the rest fail with it unsearched.
        let mut failure = None;
        for range in source_blocks(source_count, target_count) {
            let block_request;
            let block = if range.len() == source_count {
                &request
            } else {
                block_request = RouteMatrixRequest {
                    sources: request.sources[range.clone()].to_vec(),
                    ..request.clone()
                };
                &block_request
            };
            let mut cells = matrix_cell_grid(range.len(), target_count);
            match &failure {
                Some(error) => {
                    for cell in &mut cells {
                        apply_matrix_error(cell, error);
                    }
                }
                None => match self.matrix_block(
                    block,
                    &source_candidates[range.clone()],
                    &target_candidates,
                    &mut cells,
                ) {
                    Ok((expansions, visited, settled)) => {
                        summary.source_expansion_count += expansions;
                        summary.visited_edge_count += visited;
                        summary.settled_node_count += settled;
                    }
                    Err(error) => {
                        summary.source_expansion_count = 0;
                        summary.visited_edge_count = 0;
                        summary.settled_node_count = 0;
                        failure = Some(error);
                    }
                },
            }
            for cell in &mut cells {
                cell.source_index += range.start;
            }
            each(cells);
        }
        summary.error = failure;
        summary
    }

    /// Searches every cell of one block of sources (`source_candidates`, the
    /// sources of `request`) and every target into `cells` (the block's grid,
    /// its source indexes the block's own): the strict pass, the cells kept
    /// to their own pockets, the relaxed pass and the cut-off. A failure
    /// (cancelled) fails every cell not failed yet with it.
    fn matrix_block(
        &self,
        request: &RouteMatrixRequest,
        source_candidates: &[&[CorrelatedLocation]],
        target_candidates: &[&[CorrelatedLocation]],
        cells: &mut [RouteMatrixCell],
    ) -> Result<(usize, usize, usize), RouteError> {
        let target_count = target_candidates.len();
        for (source_index, candidates) in source_candidates.iter().enumerate() {
            if candidates.is_empty() {
                for target_index in 0..target_count {
                    apply_matrix_error(
                        cell_mut(cells, target_count, source_index, target_index),
                        &RouteError::NoCandidate { endpoint: "origin" },
                    );
                }
            }
        }
        for (target_index, candidates) in target_candidates.iter().enumerate() {
            if candidates.is_empty() {
                for source_index in 0..source_candidates.len() {
                    let cell = cell_mut(cells, target_count, source_index, target_index);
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

        // Cells and rows search in parallel, on the package's matrix pool
        // (bounded by its memory profile).
        let strict = self
            .package()
            .confines_destination_only(&request.options, request.profile);
        let limit = request.limit();
        // Tests compare with re-running the whole matrix relaxed.
        #[cfg(test)]
        let only_retried = !test_mode::full_relaxed_pass();
        #[cfg(not(test))]
        let only_retried = true;
        let outcome = self.package().in_matrix_pool(|| {
            let mut outcome = self.matrix_cells(
                request,
                source_candidates,
                target_candidates,
                cells,
                !strict,
                None,
                None,
                None,
            );
            // The strict pass opens the pockets of every source and target
            // for every cell; a cell whose path crossed the pocket of
            // another point is searched again with its own two only.
            if let Ok((expansions, visited, settled)) = &mut outcome
                && strict
            {
                match self.confine_to_own_pockets(
                    request,
                    source_candidates,
                    target_candidates,
                    cells,
                ) {
                    Ok((more_expansions, more_visited, more_settled)) => {
                        *expansions += more_expansions;
                        *visited += more_visited;
                        *settled += more_settled;
                    }
                    Err(error) => outcome = Err(error),
                }
            }
            // With a cut-off, the strict cells left open at it: a relaxed
            // path within it is the answer only if they have no strict path
            // at all, which the stopped search does not tell.
            let open_at_limit = if limit.is_some() && strict {
                cells
                    .iter()
                    .map(|cell| cell.failure_reason.as_deref() == Some(LIMIT_OPEN))
                    .collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            // Cells that cannot connect without crossing a destination-only
            // road get the relaxed search, as routes do. Only those cells are
            // searched again (see `matrix_cells`' `retry`).
            if let Ok((expansions, visited, settled)) = &mut outcome
                && strict
                && cells.iter().any(retries_relaxed)
            {
                let retry = cells.iter().map(retries_relaxed).collect::<Vec<_>>();
                // The relaxed pass replaces only retried (unreachable) cells:
                // the copy leaves the others' paths out.
                let mut relaxed = cells
                    .iter()
                    .map(|cell| RouteMatrixCell {
                        edge_ids: Vec::new(),
                        failure_reason: cell.failure_reason.clone(),
                        ..*cell
                    })
                    .collect::<Vec<_>>();
                match self.matrix_cells(
                    request,
                    source_candidates,
                    target_candidates,
                    &mut relaxed,
                    true,
                    only_retried.then_some(retry.as_slice()),
                    None,
                    None,
                ) {
                    Ok((more_expansions, more_visited, more_settled)) => {
                        *expansions += more_expansions;
                        *visited += more_visited;
                        *settled += more_settled;
                        take_relaxed_cells(cells, relaxed);
                    }
                    Err(error) => outcome = Err(error),
                }
            }
            if let (Ok((expansions, visited, settled)), Some(limit)) = (&mut outcome, limit) {
                let uncertain = (0..cells.len())
                    .filter(|index| {
                        open_at_limit.get(*index).copied().unwrap_or(false)
                            && cell_within(&cells[*index], limit)
                    })
                    .collect::<Vec<_>>();
                if !uncertain.is_empty() {
                    match self.matrix_cells_unlimited(
                        request,
                        source_candidates,
                        target_candidates,
                        cells,
                        &uncertain,
                    ) {
                        Ok((more_expansions, more_visited, more_settled)) => {
                            *expansions += more_expansions;
                            *visited += more_visited;
                            *settled += more_settled;
                        }
                        Err(error) => outcome = Err(error),
                    }
                }
            }
            outcome
        });
        if let Some(limit) = limit {
            for cell in cells.iter_mut() {
                apply_limit(cell, limit);
            }
        }
        if !request.include_edge_ids {
            for cell in cells.iter_mut() {
                cell.edge_ids = Vec::new();
            }
        }
        if let Err(error) = &outcome {
            for cell in cells.iter_mut() {
                if cell.failure_reason.is_none() {
                    apply_matrix_error(cell, error);
                }
            }
        }
        outcome
    }

    /// Replaces the `cells` at `indexes` by the request's cells without its
    /// cut-off, searched as a matrix of their own sources and targets (a
    /// cell does not depend on the other points).
    fn matrix_cells_unlimited(
        &self,
        request: &RouteMatrixRequest,
        source_candidates: &[&[CorrelatedLocation]],
        target_candidates: &[&[CorrelatedLocation]],
        cells: &mut [RouteMatrixCell],
        indexes: &[usize],
    ) -> Result<(usize, usize, usize), RouteError> {
        let target_count = target_candidates.len();
        let (sources, targets) = cell_endpoints(indexes, target_count);
        let unlimited = RouteMatrixRequest {
            sources: sources
                .iter()
                .map(|source| request.sources[*source])
                .collect(),
            targets: targets
                .iter()
                .map(|target| request.targets[*target])
                .collect(),
            max_duration_s: None,
            max_distance_m: None,
            ..request.clone()
        };
        let mut searched = matrix_cell_grid(sources.len(), targets.len());
        let counts = self.matrix_block(
            &unlimited,
            &sources
                .iter()
                .map(|source| source_candidates[*source])
                .collect::<Vec<_>>(),
            &targets
                .iter()
                .map(|target| target_candidates[*target])
                .collect::<Vec<_>>(),
            &mut searched,
        )?;
        for index in indexes {
            let (source, target) = (index / target_count, index % target_count);
            let row = sources.binary_search(&source).unwrap_or_default();
            let column = targets.binary_search(&target).unwrap_or_default();
            let cell = std::mem::replace(
                &mut searched[row * targets.len() + column],
                matrix_cell_grid(1, 1).remove(0),
            );
            cells[*index] = RouteMatrixCell {
                source_index: source,
                target_index: target,
                ..cell
            };
        }
        Ok(counts)
    }
}

/// The sources and the targets, ascending, of the cells at `indexes` of a
/// grid of `target_count` columns.
fn cell_endpoints(indexes: &[usize], target_count: usize) -> (Vec<usize>, Vec<usize>) {
    let distinct = |end: &dyn Fn(usize) -> usize| {
        let mut ends = indexes.iter().map(|index| end(*index)).collect::<Vec<_>>();
        ends.sort_unstable();
        ends.dedup();
        ends
    };
    (
        distinct(&|index| index / target_count),
        distinct(&|index| index % target_count),
    )
}

/// The blocks of sources a matrix of `source_count` x `target_count` cells
/// is searched in: all of them up to [`MATRIX_BLOCK_CELLS`] cells, else
/// about that many cells each, but at least [`MATRIX_BLOCK_MIN_ROWS`]
/// sources per pool thread, so that the rows keep every thread busy.
fn source_blocks(
    source_count: usize,
    target_count: usize,
) -> impl Iterator<Item = std::ops::Range<usize>> {
    #[cfg(test)]
    let (block_cells, min_rows) = match test_mode::block_cells() {
        Some(cells) => (cells, 1),
        None => (MATRIX_BLOCK_CELLS, MATRIX_BLOCK_MIN_ROWS),
    };
    #[cfg(not(test))]
    let (block_cells, min_rows) = (MATRIX_BLOCK_CELLS, MATRIX_BLOCK_MIN_ROWS);
    let per_block = if source_count.saturating_mul(target_count) <= block_cells {
        source_count
    } else {
        (block_cells / target_count.max(1))
            .max(min_rows * rayon::current_num_threads())
            .clamp(1, source_count.max(1))
    }
    .max(1);
    (0..source_count.div_ceil(per_block))
        .map(move |block| block * per_block..((block + 1) * per_block).min(source_count))
}

/// The cells a matrix searches at once: as many as one result may hold
/// ([`MAX_MATRIX_CELLS`]), so that [`RoutingEngine::matrix`] searches its
/// cells in one block. A block holds about 120 MB of cells and as much
/// again of search results. Each block prepares its targets again (their
/// reaching sets and fields, see `matrix_cells`), so that smaller blocks
/// of many targets spend most of their time preparing: measured
/// 2026-12-08 on Malopolskie (4 threads, 400 x 5,000 on foot, 30-minute
/// cut-off), 46.7 s of CPU in blocks of 250,000 cells, 17.3 s (and 130 MB
/// more memory) in blocks of 1,000,000.
const MATRIX_BLOCK_CELLS: usize = MAX_MATRIX_CELLS;
/// The least sources of a block per pool thread.
const MATRIX_BLOCK_MIN_ROWS: usize = 16;

/// Whether `cell` has a path within `limit`.
fn cell_within(cell: &RouteMatrixCell, limit: RowLimit) -> bool {
    cell.status == RouteMatrixCellStatus::Reachable
        && limit.within(
            cell.duration_s.unwrap_or(f64::INFINITY),
            cell.distance_m.unwrap_or(f64::INFINITY),
        )
}

/// Reports `cell` beyond `limit` if it has no path within it: a path
/// beyond it, a row left open at it, or no path.
fn apply_limit(cell: &mut RouteMatrixCell, limit: RowLimit) {
    let beyond = match cell.status {
        RouteMatrixCellStatus::Reachable => !cell_within(cell, limit),
        RouteMatrixCellStatus::Unreachable => matches!(
            cell.failure_reason.as_deref(),
            Some(LIMIT_OPEN) | Some("no_path")
        ),
        _ => false,
    };
    if beyond {
        cell.status = RouteMatrixCellStatus::Unreachable;
        cell.distance_m = None;
        cell.duration_s = None;
        cell.cost = None;
        cell.edge_ids.clear();
        cell.failure_reason = Some(RouteMatrixCell::BEYOND_LIMIT.to_string());
    }
}

/// Each point's widened correlation distance, or nothing when none widened
/// (`RouteMatrixResult::source_expanded_correlation_distances_m`).
pub(crate) fn expanded_correlation_distances(searches: &[CandidateSearch]) -> Vec<Option<u32>> {
    if searches
        .iter()
        .all(|search| search.expanded_max_distance_m.is_none())
    {
        return Vec::new();
    }
    searches
        .iter()
        .map(|search| search.expanded_max_distance_m)
        .collect()
}

impl RoutingEngine {
    /// Fills every searchable cell from searches over the routing package, with
    /// per-edge block/avoid/multiplier options applied as exact cost
    /// overrides and a dynamic overlay as a patch (see
    /// `package::search::patch`; endpoint connectors belong to routes and are
    /// ignored). Non-default costing options run on a derived column (see
    /// `package::columns`). The error, for every searchable cell, is
    /// `GraphNotReady` without a package and `MissingEdgeMetadata` for a
    /// candidate edge the package does not hold.
    ///
    /// `retry` (row-major, one flag per cell) limits a relaxed pass to the
    /// cells the strict pass could not connect; the other cells keep whatever
    /// `cells` held. The relaxed query does not depend on the endpoints (no
    /// pockets are unblocked): pairwise searches only the flagged cells,
    /// which are independent. Rows search only the sources with a flagged
    /// cell and, without a visited-edge budget (which applies to a whole
    /// row), only towards their flagged targets: each target's path is exact
    /// whatever the others, though between paths of exactly equal cost a
    /// differently focused expansion could label another first (none did in
    /// the Krakow and Malopolskie matrices measured). The mode is chosen
    /// from the whole matrix either way.
    ///
    /// `confined` (strict passes only): the candidate edges whose
    /// destination-only pockets the pass unblocks, in place of every
    /// source's and target's; the query then does not depend on the
    /// endpoints either, so `retry` may limit such a pass too.
    ///
    /// `stop` (no dynamic overlay patch): rows, each stopping once
    /// `stop.after` of its targets have their final path (see
    /// [`matrix_row`]). The cells of the targets a row left open keep what
    /// `cells` held; their lower bounds go to `stop.bounds`.
    pub(crate) fn matrix_cells(
        &self,
        request: &RouteMatrixRequest,
        source_candidates: &[&[CorrelatedLocation]],
        target_candidates: &[&[CorrelatedLocation]],
        cells: &mut [RouteMatrixCell],
        allow_destination_only: bool,
        retry: Option<&[bool]>,
        confined: Option<&[u32]>,
        mut stop: Option<&mut RowStop>,
    ) -> Result<(usize, usize, usize), RouteError> {
        debug_assert!(retry.is_none() || allow_destination_only || confined.is_some());
        let stop_after = stop.as_ref().map(|stop| stop.after);
        let target_count = target_candidates.len();
        let retries = |source: usize, target: usize| {
            retry.is_none_or(|retry| retry[source * target_count + target])
        };
        let source_retries =
            |source: usize| retry.is_none_or(|_| (0..target_count).any(|t| retries(source, t)));
        // A relaxed row also searches only towards its retried targets, unless
        // a visited-edge budget makes the row's outcome depend on all of them.
        let retried_targets_only =
            retry.is_some() && request.options.max_visited_edge_count.is_none();
        let access = self.route_graph_view();
        let graph = access.routing_package();
        let overlay = request
            .options
            .dynamic_overlay
            .as_ref()
            .filter(|overlay| {
                !overlay.split_edge_ranges.is_empty() || !overlay.virtual_edges.is_empty()
            })
            .map(analysis_overlay);
        // SAR R1 and R2 open edges in a derived column; R2's entry and R4's
        // barriers are transition costs the view adds to turn costs.
        let handle = graph.request_column_sar(
            request.profile,
            &request.options.costing,
            allow_destination_only,
            crate::sar::edge_relaxations(&request.options, request.profile),
        );
        let view = graph
            .view()
            .with_transitions(crate::transitions::Transitions::of(
                &request.options,
                request.profile,
                graph.profile_bit(request.profile),
            ));
        let column = handle.column(&view);
        let resolve = |candidates: &&[CorrelatedLocation]| {
            let edges = candidates
                .iter()
                .map(|candidate| {
                    resolve_location(view, candidate).ok_or(RouteError::MissingEdgeMetadata {
                        edge_id: candidate.edge_id,
                    })
                })
                .collect::<Result<Vec<_>, _>>()?;
            let mut points = AnalysisPoint::of_candidates(candidates, edges);
            // Rows that stop early bound every candidate pair alike.
            if stop_after.is_some() {
                for point in &mut points {
                    point.approach = 0.0;
                    point.access = Default::default();
                }
            }
            Ok::<_, RouteError>(points)
        };
        let sources = source_candidates
            .iter()
            .map(resolve)
            .collect::<Result<Vec<_>, _>>()?;
        let targets = target_candidates
            .iter()
            .map(resolve)
            .collect::<Result<Vec<_>, _>>()?;
        let edges_of =
            |points: &Vec<AnalysisPoint>| points.iter().map(|point| point.edge).collect::<Vec<_>>();
        let source_edges = sources.iter().map(edges_of).collect::<Vec<_>>();
        let target_edges = targets.iter().map(edges_of).collect::<Vec<_>>();
        let candidates = targets
            .iter()
            .enumerate()
            .flat_map(|(target, points)| {
                points.iter().map(move |point| MatrixTargetCandidate {
                    target,
                    point: *point,
                })
            })
            .collect::<Vec<_>>();
        let costing = CostingPolicy::with_destination_only_policy(
            request.profile,
            &request.options,
            allow_destination_only,
        );
        let mut cost_overrides =
            request_cost_overrides(view, &request.options, &costing, request.profile);
        let mut durations = request_duration_overrides(
            view,
            column,
            &request.options,
            &costing,
            request.profile,
            &mut cost_overrides,
        );
        // The stored costs as they are, a strict pass's pockets aside.
        let stored_costs = cost_overrides.is_empty() && durations.is_empty();
        // A strict pass may start or end in the destination-only pockets of
        // its sources and targets (see `package::destination`).
        let unblocked = if allow_destination_only {
            FxHashMap::default()
        } else {
            let endpoints = match confined {
                Some(edges) => edges.to_vec(),
                None => source_edges
                    .iter()
                    .chain(&target_edges)
                    .flatten()
                    .copied()
                    .collect(),
            };
            graph.unblock_destination_pockets(
                &request.options,
                request.profile,
                endpoints,
                &mut cost_overrides,
                &mut durations,
            )
        };
        let column = column.with_durations(&durations);
        // The unblocked pockets' edges, each with its pocket: rows keep the
        // edges of the paths that cross one (see `RowDetail::marked`), and
        // the turn matrix searches them locally.
        let unblocked_pockets = if unblocked.is_empty() {
            FxHashMap::default()
        } else {
            let pockets = graph.destination_pockets(request.profile);
            unblocked
                .keys()
                .filter_map(|edge| Some((*edge, pockets.pocket_of(&view, *edge)?)))
                .collect::<FxHashMap<u32, u32>>()
        };
        let limit = request.limit();
        let split_cost = match &overlay {
            Some(overlay) => {
                let mut split_cost = overlay_split_costs(
                    view,
                    overlay,
                    &costing,
                    request.profile,
                    &mut cost_overrides,
                );
                relax_split_costs(&unblocked, &mut split_cost);
                split_cost
            }
            None => FxHashMap::default(),
        };
        // Discounted edges and fragments become gates of the potentials.
        let bounds = override_bounds(view, column, &cost_overrides, &split_cost);
        let heuristic_cost_per_m = bounds.heuristic_cost_per_m;
        // Discounts past the exact gates, over many cells: bound with the
        // request's own costs (M4). Overlays keep the gates, which their
        // patch's bounds share.
        let query_cost = |edge: u32| {
            cost_overrides
                .get(&edge)
                .copied()
                .unwrap_or_else(|| column.cost(edge))
        };
        // With a cut-off, rows bound labels by the straight line to their
        // open targets at the query's best pace, and cells by the straight
        // line between their ends. (A confined pass has a few cells, which
        // the pass before it found within reach.)
        let pace = (limit.is_some() && overlay.is_none() && confined.is_none())
            .then(|| PathPace::of(view, query_cost, |edge| column.duration(edge)));
        // With a cut-off, a cell whose ends are farther apart than a path
        // within it could cover is left open at it, unsearched.
        let reach = limit
            .zip(pace)
            .map(|(limit, pace)| CellReach::of(view, limit, pace, &sources, &targets, &retries));
        let within_reach =
            |source: usize, target: usize| reach.as_ref().is_none_or(|r| r.within(source, target));
        // Most cells a strict pass found no path for have none, as few roads
        // lead to or from one endpoint: one look around it answers all of
        // its cells, each of which would flood the region.
        let cut_off = if retry.is_some()
            && allow_destination_only
            && overlay.is_none()
            && request.options.max_visited_edge_count.is_none()
        {
            let pairs = (0..sources.len())
                .filter(|source| !sources[*source].is_empty())
                .flat_map(|source| (0..target_count).map(move |target| (source, target)))
                .filter(|(source, target)| {
                    !targets[*target].is_empty()
                        && retries(*source, *target)
                        && within_reach(*source, *target)
                })
                .collect::<Vec<_>>();
            cut_off_cells(
                view,
                &pairs,
                &source_edges,
                &target_edges,
                |edge| query_cost(edge).is_finite(),
                &request.options.cancellation,
            )
        } else {
            FxHashSet::default()
        };
        let searches = match &reach {
            Some(reach) => reach.cells,
            None => (0..sources.len())
                .filter(|source| !sources[*source].is_empty())
                .map(|source| {
                    (0..target_count)
                        .filter(|target| !targets[*target].is_empty() && retries(source, *target))
                        .count()
                })
                .sum::<usize>(),
        };
        let searches = searches - cut_off.len();
        let effort = limit
            .zip(pace)
            .zip(reach.as_ref())
            .map(|((limit, pace), reach)| {
                let potentials = view.cch.is_some() && column.potential.is_some();
                LimitedEffort::of(
                    view,
                    limit,
                    pace,
                    reach,
                    &source_edges,
                    request.profile,
                    potentials,
                )
            });
        // Exact many-to-many on the turn CCH where the request is one it
        // stands for (see `package::turn_matrix`): no overlay, early stop,
        // budget or SAR penalty, and costs at least the metric's on every
        // edge outside the unblocked pockets (which it searches locally).
        // Its cells need no request metric. The metric is one prepared
        // ahead, or built here when that takes less than searching the
        // cells.
        let turns = overlay.is_none()
            && stop_after.is_none()
            && request.options.max_visited_edge_count.is_none()
            && crate::sar::restriction_penalty(&request.options).is_none()
            && view.transitions.is_none_or(|t| t.sar.is_none())
            && wants_turn_matrix(searches, effort.as_ref());
        // Whether searching `cells` instead takes longer than building a
        // turn metric for them.
        let effort_us = |cells: usize| {
            let all = match &effort {
                Some(effort) => effort.pairwise.min(effort.rows),
                None => search_effort_us(view, &sources, &targets, searches, request.profile),
            };
            all * cells as f64 / searches.max(1) as f64
        };
        let on_foot = walks(request.profile);
        let pays = |cells: usize| (graph.matrix_turns).pays(&view, on_foot, effort_us(cells));
        // The metric of the query's own costs, the unblocked pockets' aside.
        let own_turns = |cost: &(dyn Fn(u32) -> f32 + Sync), build: bool| {
            let transitions = crate::package::search::metric_transitions(&view);
            graph.matrix_turns.request_metric(
                &view,
                || {
                    (0..view.edge_count as u32)
                        .into_par_iter()
                        .with_min_len(1 << 14)
                        .map(|edge| {
                            if unblocked_pockets.contains_key(&edge) {
                                f32::INFINITY
                            } else {
                                cost(edge)
                            }
                        })
                        .collect()
                },
                TurnMetricKey {
                    column: TurnMetricKey::REQUEST,
                    profile_bit: view.profile_bit(request.profile),
                    transitions,
                    masked: false,
                },
                build,
            )
        };
        let turn = turns
            .then(|| {
                let build = pays(searches);
                let near_stored = turn_matrix_plan(
                    view,
                    &column,
                    &cost_overrides,
                    view.profile_bit(request.profile),
                    &unblocked_pockets,
                    build,
                    |key| {
                        (view.turn_cch.and_then(|turns| turns.metric(&view, key)))
                            .or_else(|| graph.matrix_turns.built(&view, key))
                            .or_else(|| {
                                let effort = effort_us(searches);
                                if !(graph.matrix_turns).pays_by_now(&view, key, on_foot, effort) {
                                    return None;
                                }
                                // A strict pass leaves about a hundredth of
                                // its cells to the relaxed one: its metric
                                // too, if those pay for it.
                                let relaxed = TurnMetricKey {
                                    masked: false,
                                    ..key
                                };
                                let both = key.masked
                                    && !view.turn_cch.is_some_and(|turns| turns.has(relaxed))
                                    && (graph.matrix_turns).pays(
                                        &view,
                                        on_foot,
                                        effort * RETRIED_SHARE,
                                    );
                                let keys = [key, relaxed];
                                (graph.matrix_turns).build(&view, &keys[..1 + usize::from(both)]);
                                graph.matrix_turns.built(&view, key)
                            })
                    },
                );
                near_stored.or_else(|| own_turns(&query_cost, build))
            })
            .flatten();
        // Costs other than the potentials' leave their bounds weak: a speed
        // cap made each cell search a hundred times as long.
        let far_from_potentials = match column.potential {
            Some((PotentialBase::Stored(stored), _)) => !column.is_stored(&view, stored),
            Some((PotentialBase::Slopes(_), factor)) => factor < 1.0,
            Some((PotentialBase::Metric(_), _)) | None => false,
        } || cost_overrides.len()
            > unblocked.len() + view.edge_count / REQUEST_METRIC_OVERRIDE_SHARE;
        let overrides_below =
            || crate::package::search::OverridesBelow::of_column(view, &column, &cost_overrides);
        // The unblocked pockets of a strict pass gate edges a stored metric
        // has at their cost already: its bounds stay as good, and customizing
        // one for the request (4 s on Poland) gains nothing.
        let bounds_kept = || {
            matches!(column.potential, Some((PotentialBase::Stored(_), _)))
                && overrides_below() == Some(None)
        };
        let forced = crate::debug::request_metric();
        #[cfg(test)]
        let forced = test_mode::request_metric().or(forced);
        let request_metric = (overlay.is_none()
            && turn.is_none()
            && forced.unwrap_or_else(|| {
                (bounds.wants_request_metric(searches) && !bounds_kept())
                    || (far_from_potentials
                        && effort_us(searches)
                            > view.edge_count as f64 * REQUEST_METRIC_US_PER_EDGE)
            }))
        .then(|| crate::package::search::request_metric(view, query_cost))
        .flatten();
        // Compared once for all the cells, not in each one's search.
        let overrides_below = (request_metric.is_none() && turn.is_none() && overlay.is_none())
            .then(overrides_below)
            .flatten();
        let query = AnalysisQuery {
            column,
            profile_bit: view.profile_bit(request.profile),
            max_visited_edge_count: request.options.max_visited_edge_count,
            cancellation: &request.options.cancellation,
            cost_overrides,
            overrides_below,
            gates: bounds.gates.clone(),
            restriction_penalty: crate::sar::restriction_penalty(&request.options),
            request_metric,
        };
        if let Some(stop) = stop.as_mut().filter(|stop| stop.by_potentials) {
            debug_assert!(overlay.is_none());
            stop.by_potentials = false;
            if !far_from_potentials {
                let to_one = targets.len() == 1;
                let (one, many) = if to_one {
                    (&targets[0], &sources)
                } else {
                    debug_assert_eq!(sources.len(), 1);
                    (&sources[0], &targets)
                };
                let candidates = many
                    .iter()
                    .enumerate()
                    .flat_map(|(target, points)| {
                        points.iter().map(move |point| MatrixTargetCandidate {
                            target,
                            point: *point,
                        })
                    })
                    .collect::<Vec<_>>();
                let mut state = graph.take_state();
                let bounds = point_bounds(
                    view,
                    &mut state,
                    &query,
                    one,
                    &candidates,
                    many.len(),
                    to_one,
                );
                graph.return_state(state);
                if let Some(bounds) = bounds {
                    stop.by_potentials = true;
                    stop.bounds = bounds.into_iter().enumerate().collect();
                    return Ok((0, 0, 0));
                }
            }
            if sources.len() > 1 {
                return Ok((0, 0, 0));
            }
        }
        let edge_cost = |edge: u32| query.edge_cost(view, edge);
        let costs = PatchCosts {
            column,
            edge_cost: &edge_cost,
            split_cost: &split_cost,
        };
        let resolve_id = |edge_id: u64| resolve_edge_id(view, edge_id);
        let patch = overlay
            .as_ref()
            .map(|overlay| PatchGraph::new(view, overlay, &costs, &resolve_id))
            .filter(|patch| !patch.is_empty());
        let patch_template = PatchQuery {
            costs: PatchCosts {
                column,
                edge_cost: &edge_cost,
                split_cost: &split_cost,
            },
            // The scaled fallback does not cover the patch's bounds at
            // virtual points, which go along edges at column cost.
            potentials: !bounds.fell_back(),
            gates: &bounds.gates,
            profile_bit: view.profile_bit(request.profile),
            origins: &[],
            destinations: &[],
            origin_edges: &[],
            destination_edges: &[],
            origin_targets: &[],
            destination_targets: &[],
            max_visited_edge_count: request.options.max_visited_edge_count,
            cancellation: &request.options.cancellation,
            heuristic_cost_per_m,
            bidirectional: true,
            restriction_penalty: crate::sar::restriction_penalty(&request.options),
            pieces: None,
        };
        // Edge ids only where they are returned, or where the pocket check
        // after a strict pass reads them (see `confine_to_own_pockets`). That
        // check reads only the unblocked pockets' edges, so a path that is
        // not returned keeps those alone: whole paths of a block of cells
        // would take gigabytes.
        let keep_edge_ids = request.include_edge_ids || !unblocked.is_empty();
        let pocket_edge_ids = if request.include_edge_ids {
            FxHashSet::default()
        } else {
            unblocked
                .keys()
                .map(|edge| view.edge_id(*edge as usize))
                .collect::<FxHashSet<u64>>()
        };
        let kept_edge_ids = |edge_ids: Vec<u64>| {
            if request.include_edge_ids {
                edge_ids
            } else {
                // A new vector: collecting in place would keep the whole
                // path's allocation.
                edge_ids
                    .iter()
                    .copied()
                    .filter(|edge| pocket_edge_ids.contains(edge))
                    .collect::<Vec<_>>()
            }
        };
        // A patch path with its endpoints' costed access stretches
        // (`crate::access`), from the candidates it starts and ends on.
        let patch_path = |patch: &PatchGraph<'_>,
                          path: PatchPath,
                          origins: &[CorrelatedLocation],
                          destinations: &[CorrelatedLocation]| {
            let of = |candidates: &[CorrelatedLocation], index: Option<usize>| {
                index
                    .and_then(|index| candidates.get(index))
                    .map(AccessTotals::of)
                    .unwrap_or_default()
            };
            let access =
                of(origins, path.origin_index).plus(of(destinations, path.destination_index));
            MatrixPath {
                edge_ids: if keep_edge_ids {
                    kept_edge_ids(patch.step_edge_ids(view, &path.steps))
                } else {
                    Vec::new()
                },
                distance_m: path.distance_m + access.distance_m,
                duration_s: path.duration_s + access.duration_s,
                cost: path.cost + access.cost,
            }
        };
        let compact_path = |path: AnalysisPath| MatrixPath {
            edge_ids: if keep_edge_ids {
                path.edges
                    .iter()
                    .filter(|edge| request.include_edge_ids || unblocked.contains_key(edge))
                    .map(|edge| view.edge_id(*edge as usize))
                    .collect()
            } else {
                Vec::new()
            },
            distance_m: path.distance_m,
            duration_s: path.duration_s,
            cost: path.cost,
        };

        let searchable_targets = targets.iter().filter(|points| !points.is_empty()).count();
        // A cell across two weak components has no path: it is not searched
        // (an unreachable target would otherwise keep a row's expansion going
        // until it had flooded the whole component) and is reported
        // `Disconnected` below, as before. Overlay connectors may join
        // components, so with them every cell is searched.
        // Roads a SAR request opens may join components too.
        let connected = if patch.as_ref().is_some_and(PatchGraph::has_connectors)
            || crate::sar::SarOpenEdges::of(&request.options).is_some()
        {
            vec![vec![true; target_count]; source_candidates.len()]
        } else {
            cell_connectivity(access, source_candidates, target_candidates)
        };
        // One point-to-point cell search, on `state`.
        let search_cell = |state: &mut SearchState, source: usize, target: usize| {
            match &patch {
                Some(patch) => {
                    let query = patch_template.between(
                        source_candidates[source],
                        &source_edges[source],
                        target_candidates[target],
                        &target_edges[target],
                    );
                    let mut counters = PatchCounters::default();
                    let outcome = run_patch(view, state, patch, &query, &mut counters);
                    let (origins, destinations) =
                        (source_candidates[source], target_candidates[target]);
                    let (path, budget_exceeded) = match outcome {
                        PatchOutcome::Found(path) => {
                            (Some(patch_path(patch, path, origins, destinations)), false)
                        }
                        PatchOutcome::NoPath => (None, false),
                        // Out of budget, a cell keeps its best path
                        // so far, as a row does.
                        PatchOutcome::BudgetExceeded { best, .. } => (
                            best.map(|(path, _)| patch_path(patch, path, origins, destinations)),
                            true,
                        ),
                    };
                    (
                        path,
                        counters.visited_edge_count,
                        counters.settled_edge_count,
                        budget_exceeded,
                    )
                }
                None => {
                    let cell = matrix_cell(
                        view,
                        state,
                        &query,
                        heuristic_cost_per_m,
                        source_candidates[source],
                        &sources[source],
                        target_candidates[target],
                        &targets[target],
                    );
                    (
                        cell.path.map(compact_path),
                        cell.counters.visited_edge_count,
                        cell.counters.settled_edge_count,
                        cell.budget_exceeded,
                    )
                }
            }
        };
        // Cells search in parallel, in runs of cells of one source on one
        // state, so that each run computes the potential from its source
        // once and the following cells reuse its memo (see
        // `package::cch::PotentialScratch`). `pairs` come by source.
        let search_runs = |pairs: &[(usize, usize)], shared: fn(&(usize, usize)) -> usize| {
            let run = pairs
                .len()
                .div_ceil(MATRIX_RUNS_PER_THREAD * rayon::current_num_threads())
                .clamp(1, MATRIX_MAX_RUN);
            let mut runs = Vec::new();
            let mut start = 0;
            for end in 1..=pairs.len() {
                if end == pairs.len()
                    || end - start == run
                    || shared(&pairs[end]) != shared(&pairs[start])
                {
                    runs.push(start..end);
                    start = end;
                }
            }
            runs.into_par_iter()
                .map(|run| {
                    let mut state = graph.take_state();
                    let cells = pairs[run]
                        .iter()
                        .map(|(source, target)| {
                            let cell = search_cell(&mut state, *source, *target);
                            state.reset();
                            cell
                        })
                        .collect::<Vec<_>>();
                    graph.return_state(state);
                    cells
                })
                .flatten_iter()
                .collect::<Vec<_>>()
        };
        let search_cells = |pairs: &[(usize, usize)]| search_runs(pairs, |(source, _)| *source);
        debug_assert!(stop_after.is_none() || patch.is_none());
        // The targets a row would search: on a pass limited to retried cells
        // (`retry`), the most any source retries. A relaxed pass that
        // retries a few targets no strict row reached (one-way traps, roads
        // ringed by destination-only ones) searches them pairwise: a row
        // would flood the region again for each source, where a cell's
        // backward search ends as soon as it has covered the few roads that
        // lead to its target.
        let row_targets = match retry {
            None => searchable_targets,
            Some(_) => (0..sources.len())
                .filter(|source| !sources[*source].is_empty())
                .map(|source| {
                    (0..target_count)
                        .filter(|target| !targets[*target].is_empty() && retries(source, *target))
                        .count()
                })
                .max()
                .unwrap_or(0),
        };
        // Backward rows (`matrix_column`) give a full pass's cells without a
        // cut-off, stop, budget, overlay patch or unblocked pockets (whose
        // paths the pocket check reads).
        let column_sources = (stop_after.is_none()
            && patch.is_none()
            && limit.is_none()
            && retry.is_none()
            && confined.is_none()
            && unblocked.is_empty()
            && request.options.max_visited_edge_count.is_none())
        .then(|| sources.iter().filter(|points| !points.is_empty()).count());
        let mode = if stop_after.is_some() {
            MatrixMode::Rows
        } else if turn.is_some() {
            MatrixMode::Pairwise
        } else {
            matrix_mode(
                request.profile,
                row_targets,
                column_sources,
                view.cch.is_some() && query.column.potential.is_some(),
                limit.is_some(),
                effort.as_ref(),
            )
        };
        // The turn matrix's cells, the rest searched one by one.
        let turn_cells = |pairs: &[(usize, usize)]| {
            let edge_cost = |edge: u32| query.edge_cost(view, edge);
            let answer = |metric: &TurnMetric, pairs: &[(usize, usize)]| {
                let column = metric.key().column;
                let stored =
                    column != TurnMetricKey::REQUEST && query.column.is_stored(&view, column);
                let turn_query = crate::package::turn_matrix::TurnMatrixQuery {
                    column: query.column.unmasked(),
                    edge_cost: &edge_cost,
                    base: metric.base(&view),
                    transitions: metric.key().transitions,
                    pockets: &unblocked_pockets,
                    edges: request.include_edge_ids,
                    profile_bit: metric.key().profile_bit,
                    targets: (stored_costs && stored).then(|| metric.targets()),
                };
                crate::package::turn_matrix::turn_matrix(
                    &view,
                    metric.metric(),
                    &metric.unpacking(&view),
                    &turn_query,
                    &sources,
                    &targets,
                    pairs,
                )
            };
            let metric = turn.as_ref().expect("a turn plan");
            let mut outcomes = answer(metric, pairs);
            // Many cells whose path takes an edge that costs more than the
            // stored column has it: a metric of the query's own costs.
            let left = (0..pairs.len())
                .filter(|at| matches!(outcomes[*at], TurnCell::Search))
                .collect::<Vec<_>>();
            let own = (!stored_costs && pays(left.len()))
                .then(|| own_turns(&edge_cost, true))
                .flatten();
            if let Some(metric) = &own {
                let again = left.iter().map(|at| pairs[*at]).collect::<Vec<_>>();
                for (at, cell) in left.iter().zip(answer(metric, &again)) {
                    outcomes[*at] = cell;
                }
            }
            graph.enforce_memory_budget();
            let searched = pairs
                .iter()
                .zip(&outcomes)
                .filter(|(_, cell)| matches!(cell, TurnCell::Search))
                .map(|(pair, _)| *pair)
                .collect::<Vec<_>>();
            if crate::debug::trace() {
                eprintln!(
                    "turn matrix: {} cells, {} left to the cell search",
                    pairs.len(),
                    searched.len()
                );
            }
            // Often a few targets' (a complex restriction on the way in):
            // in runs of one target, then, for its potential.
            let distinct = |end: fn(&(usize, usize)) -> usize| {
                searched.iter().map(end).collect::<FxHashSet<_>>().len()
            };
            let mut searched_cells = if distinct(|cell| cell.1) < distinct(|cell| cell.0) {
                let mut order = (0..searched.len()).collect::<Vec<_>>();
                order.sort_unstable_by_key(|at| (searched[*at].1, searched[*at].0));
                let by_target = order.iter().map(|at| searched[*at]).collect::<Vec<_>>();
                let cells = search_runs(&by_target, |(_, target)| *target);
                let mut cells = order.into_iter().zip(cells).collect::<Vec<_>>();
                cells.sort_unstable_by_key(|(at, _)| *at);
                cells.into_iter().map(|(_, cell)| cell).collect()
            } else {
                search_cells(&searched)
            }
            .into_iter();
            pairs
                .iter()
                .zip(outcomes)
                .map(|((source, target), cell)| match cell {
                    TurnCell::Search => searched_cells.next().expect("one per searched pair"),
                    TurnCell::NoPath => (None, 0, 0, false),
                    TurnCell::Path {
                        cost,
                        duration_s,
                        distance_m,
                        origin_index,
                        destination_index,
                        edges,
                    } => {
                        let access = sources[*source][origin_index]
                            .access
                            .plus(targets[*target][destination_index].access);
                        (
                            Some(MatrixPath {
                                edge_ids: (edges.iter().flatten())
                                    .map(|edge| view.edge_id(*edge as usize))
                                    .collect(),
                                distance_m: distance_m + access.distance_m,
                                duration_s: duration_s + access.duration_s,
                                cost: cost + access.cost,
                            }),
                            0,
                            0,
                            false,
                        )
                    }
                })
                .collect::<Vec<_>>()
        };
        // Rows (and backward rows, the other way round) search towards
        // every target of theirs until it is final, so one target no source
        // can reach (in a strict pass, one ringed by destination-only roads)
        // floods the whole component from every source. Targets whose few
        // reaching edges are known leave the rows of the sources outside
        // them (their cells find no path, as the flood did). A visited-edge
        // budget applies to a whole row, so with one the rows keep every
        // target.
        #[cfg(test)]
        let prune = !test_mode::keep_unreachable_targets();
        #[cfg(not(test))]
        let prune = true;
        // Rows that stop early stop before any flood of theirs (weak
        // components aside, which `connected` rules out) has a target to
        // wait for once they have enough, so they skip the pruning.
        let reaching = if mode != MatrixMode::Pairwise
            && prune
            && stop_after.is_none()
            && patch.is_none()
            && request.options.max_visited_edge_count.is_none()
        {
            // A pass limited to retried targets needs their sets only.
            let wanted = |target: usize| {
                (!retried_targets_only || (0..sources.len()).any(|source| retries(source, target)))
                    && reach.as_ref().is_none_or(|reach| reach.targets[target])
            };
            target_edges
                .par_iter()
                .enumerate()
                .map(|(target, edges)| {
                    wanted(target)
                        .then(|| {
                            reaching_edges(
                                view,
                                edges,
                                |edge| query.edge_cost(view, edge).is_finite(),
                                &request.options.cancellation,
                            )
                        })
                        .flatten()
                })
                .collect::<Vec<_>>()
        } else {
            vec![None; target_count]
        };
        let may_reach = |source: usize, target: usize| {
            reaching[target].as_ref().is_none_or(|reaching| {
                source_edges[source]
                    .iter()
                    .any(|edge| reaching.contains(edge))
            })
        };
        let (mut column_visited, mut column_settled) = (0, 0);
        let rows = if mode == MatrixMode::Pairwise {
            // Few targets: one bidirectional A* search per cell. Each explores
            // little beyond the corridor between its two points, where a shared
            // one-to-many expansion has to cover a disc as wide as the costliest
            // target. Cells run in parallel.
            let pairs = (0..sources.len())
                .filter(|source| !sources[*source].is_empty())
                .flat_map(|source| {
                    (0..target_count)
                        .filter(|target| !targets[*target].is_empty())
                        .map(move |target| (source, target))
                })
                .filter(|(source, target)| connected[*source][*target] && retries(*source, *target))
                .filter(|pair| !cut_off.contains(pair))
                .collect::<Vec<_>>();
            let (pairs, out_of_reach) = pairs
                .into_iter()
                .partition::<Vec<_>, _>(|(source, target)| within_reach(*source, *target));
            let cells = if turn.is_some() {
                turn_cells(&pairs)
            } else {
                search_cells(&pairs)
            };
            let mut rows = sources
                .iter()
                .enumerate()
                .map(|(source, origins)| {
                    (!origins.is_empty() && searchable_targets > 0 && source_retries(source)).then(
                        || MatrixRowCells {
                            paths: vec![None; target_count],
                            budget_exceeded: vec![false; target_count],
                            visited_edge_count: 0,
                            settled_edge_count: 0,
                            open_bounds: Vec::new(),
                            limited: Vec::new(),
                            left: Vec::new(),
                        },
                    )
                })
                .collect::<Vec<_>>();
            for (source, target) in out_of_reach {
                if let Some(row) = rows[source].as_mut() {
                    row.limited.push(target);
                }
            }
            for ((source, target), (path, visited, settled, budget_exceeded)) in
                pairs.into_iter().zip(cells)
            {
                if let Some(row) = rows[source].as_mut() {
                    row.paths[target] = path;
                    row.budget_exceeded[target] = budget_exceeded;
                    row.visited_edge_count += visited;
                    row.settled_edge_count += settled;
                }
            }
            rows
        } else if mode == MatrixMode::Columns {
            // Many sources, fewer targets: one backward row per target, in
            // parallel, its cells the forward rows' (see `matrix_column`).
            // Every source's points finish it; a source that cannot reach
            // the target (`may_reach`, `connected`) is left out, as the
            // forward row leaves the target out.
            let origins = sources
                .iter()
                .enumerate()
                .flat_map(|(source, points)| {
                    points.iter().map(move |point| MatrixSourceCandidate {
                        source,
                        point: *point,
                    })
                })
                .collect::<Vec<_>>();
            let columns = (0..target_count)
                .into_par_iter()
                .map(|target| {
                    if targets[target].is_empty() {
                        return None;
                    }
                    let candidates = origins
                        .iter()
                        .filter(|candidate| {
                            connected[candidate.source][target]
                                && may_reach(candidate.source, target)
                        })
                        .copied()
                        .collect::<Vec<_>>();
                    let mut state = graph.take_state();
                    let column = matrix_column(
                        view,
                        &mut state,
                        &query,
                        &targets[target],
                        &candidates,
                        sources.len(),
                        request.include_edge_ids,
                    );
                    graph.return_state(state);
                    Some(column)
                })
                .collect::<Vec<_>>();
            let mut rows = sources
                .iter()
                .map(|origins| {
                    (!origins.is_empty() && searchable_targets > 0).then(|| MatrixRowCells {
                        paths: vec![None; target_count],
                        budget_exceeded: vec![false; target_count],
                        visited_edge_count: 0,
                        settled_edge_count: 0,
                        open_bounds: Vec::new(),
                        limited: Vec::new(),
                        left: Vec::new(),
                    })
                })
                .collect::<Vec<_>>();
            // Each backward row's counters go to the request's totals.
            let mut tied = vec![Vec::new(); sources.len()];
            for (target, column) in columns.into_iter().enumerate() {
                let Some(column) = column else {
                    continue;
                };
                column_visited += column.counters.visited_edge_count;
                column_settled += column.counters.settled_edge_count;
                for (source, path) in column.paths.into_iter().enumerate() {
                    if let Some(row) = rows[source].as_mut() {
                        row.paths[target] = path.map(compact_path);
                    }
                }
                #[cfg(test)]
                let column_tied = if test_mode::all_tied() {
                    (0..sources.len())
                        .filter(|source| rows[*source].is_some())
                        .collect()
                } else {
                    column.tied
                };
                #[cfg(not(test))]
                let column_tied = column.tied;
                for source in column_tied {
                    tied[source].push(target);
                }
            }
            // Cells whose path another came within the tie window of: a
            // forward row from their source, towards those targets only,
            // breaks the tie as the forward rows do (each target's path is
            // exact whatever the others, as for the relaxed pass's rows).
            let again = tied
                .par_iter()
                .enumerate()
                .filter(|(_, wanted)| !wanted.is_empty())
                .map(|(source, wanted)| {
                    let candidates = candidates
                        .iter()
                        .filter(|candidate| wanted.binary_search(&candidate.target).is_ok())
                        .copied()
                        .collect::<Vec<_>>();
                    let mut state = graph.take_state();
                    let row = matrix_row(
                        view,
                        &mut state,
                        &query,
                        &sources[source],
                        &candidates,
                        target_count,
                        None,
                        RowDetail {
                            edges: request.include_edge_ids,
                            marked: None,
                            limit: None,
                            pace: None,
                        },
                    );
                    graph.return_state(state);
                    (source, row)
                })
                .collect::<Vec<_>>();
            for (source, mut row) in again {
                column_visited += row.counters.visited_edge_count;
                column_settled += row.counters.settled_edge_count;
                if let Some(cells) = rows[source].as_mut() {
                    for target in &tied[source] {
                        cells.paths[*target] = row.paths[*target].take().map(compact_path);
                    }
                }
            }
            rows
        } else {
            // Many targets: one shared expansion per source row, in parallel.
            let mut rows = sources
                .par_iter()
                .enumerate()
                .zip(&connected)
                .map(|((source, origins), connected)| {
                    if origins.is_empty() || candidates.is_empty() || !source_retries(source) {
                        return None;
                    }
                    let mut state = graph.take_state();
                    let row = match &patch {
                        Some(patch) => {
                            let mut locations = Vec::new();
                            let mut edges = Vec::new();
                            let mut target_of = Vec::new();
                            for (target, points) in targets.iter().enumerate() {
                                if !connected[target] {
                                    continue;
                                }
                                for (location, point) in
                                    target_candidates[target].iter().zip(points)
                                {
                                    locations.push(location.clone());
                                    edges.push(point.edge);
                                    target_of.push(target);
                                }
                            }
                            let mut query = patch_template.between(
                                source_candidates[source],
                                &source_edges[source],
                                &locations,
                                &edges,
                            );
                            // Approach costs per target (`PatchQuery::approaches`).
                            query.destination_targets = &target_of;
                            let row = patch_row(
                                view,
                                &mut state,
                                patch,
                                &query,
                                &target_of,
                                target_count,
                            );
                            MatrixRowCells {
                                paths: row
                                    .paths
                                    .into_iter()
                                    .map(|path| {
                                        path.map(|path| {
                                            patch_path(
                                                patch,
                                                path,
                                                source_candidates[source],
                                                &locations,
                                            )
                                        })
                                    })
                                    .collect(),
                                budget_exceeded: vec![row.budget_exceeded; target_count],
                                visited_edge_count: row.counters.visited_edge_count,
                                settled_edge_count: row.counters.settled_edge_count,
                                open_bounds: Vec::new(),
                                limited: Vec::new(),
                                left: Vec::new(),
                            }
                        }
                        None => {
                            let candidates = candidates
                                .iter()
                                .filter(|candidate| {
                                    connected[candidate.target]
                                        && (!retried_targets_only
                                            || retries(source, candidate.target))
                                        && within_reach(source, candidate.target)
                                        && may_reach(source, candidate.target)
                                })
                                .copied()
                                .collect::<Vec<_>>();
                            // Paths keep their edges where they are returned,
                            // or where they cross an unblocked pocket other
                            // than the source's own (the pocket check reads
                            // only those).
                            let own_pockets = source_edges[source]
                                .iter()
                                .filter_map(|edge| unblocked_pockets.get(edge))
                                .copied()
                                .collect::<Vec<_>>();
                            let marked = |edge: u32| {
                                unblocked_pockets
                                    .get(&edge)
                                    .is_some_and(|pocket| !own_pockets.contains(pocket))
                            };
                            let row = matrix_row(
                                view,
                                &mut state,
                                &query,
                                origins,
                                &candidates,
                                target_count,
                                stop_after,
                                RowDetail {
                                    edges: request.include_edge_ids,
                                    marked: (!unblocked_pockets.is_empty()
                                        && !request.include_edge_ids)
                                        .then_some(&marked as &(dyn Fn(u32) -> bool + Sync)),
                                    limit,
                                    pace,
                                },
                            );
                            MatrixRowCells {
                                paths: row
                                    .paths
                                    .into_iter()
                                    .map(|path| path.map(compact_path))
                                    .collect(),
                                budget_exceeded: vec![row.budget_exceeded; target_count],
                                visited_edge_count: row.counters.visited_edge_count,
                                settled_edge_count: row.counters.settled_edge_count,
                                open_bounds: row.open_bounds,
                                limited: (0..target_count)
                                    .filter(|target| {
                                        connected[*target] && !within_reach(source, *target)
                                    })
                                    .chain(row.limited)
                                    .collect(),
                                left: row.left,
                            }
                        }
                    };
                    graph.return_state(state);
                    Some(row)
                })
                .collect::<Vec<_>>();
            // Targets a row with a cut-off left at its cost cap: cells.
            let left = rows
                .iter()
                .enumerate()
                .flat_map(|(source, row)| {
                    row.iter()
                        .flat_map(move |row| row.left.iter().map(move |target| (source, *target)))
                })
                .collect::<Vec<_>>();
            if !left.is_empty() {
                let cells = search_cells(&left);
                for ((source, target), (path, visited, settled, budget_exceeded)) in
                    left.into_iter().zip(cells)
                {
                    if let Some(row) = rows[source].as_mut() {
                        row.paths[target] = path;
                        row.budget_exceeded[target] = budget_exceeded;
                        row.visited_edge_count += visited;
                        row.settled_edge_count += settled;
                    }
                }
            }
            rows
        };
        // Cancelled searches stop as if out of budget: every searched cell
        // fails instead.
        request.options.cancellation.check()?;
        let (mut expansions, mut visited, mut settled) = (0, column_visited, column_settled);
        for (source_index, row) in rows.into_iter().enumerate() {
            let Some(row) = row else {
                continue;
            };
            expansions += 1;
            visited += row.visited_edge_count;
            settled += row.settled_edge_count;
            let mut left_open = vec![false; target_count];
            for (target, _) in &row.open_bounds {
                left_open[*target] = true;
            }
            // Left open at the cut-off: no path within it (whether there is
            // one beyond it or none is not known; see `LIMIT_OPEN`).
            for target in &row.limited {
                if !target_candidates[*target].is_empty() && retries(source_index, *target) {
                    mark_limit_open(cell_mut(cells, target_count, source_index, *target));
                }
                left_open[*target] = true;
            }
            if let Some(stop) = stop.as_mut() {
                stop.bounds.extend(&row.open_bounds);
            }
            for (target_index, path) in row.paths.into_iter().enumerate() {
                let budget_exceeded = row.budget_exceeded[target_index];
                // Cells a pass does not retry keep what `cells` held.
                if target_candidates[target_index].is_empty()
                    || left_open[target_index]
                    || !retries(source_index, target_index)
                {
                    continue;
                }
                let cell = cell_mut(cells, target_count, source_index, target_index);
                if let Some(path) = path {
                    apply_matrix_path(cell, path);
                } else if components_are_disconnected(
                    access,
                    source_candidates[source_index],
                    target_candidates[target_index],
                ) {
                    apply_matrix_error(cell, &RouteError::Disconnected);
                } else if budget_exceeded {
                    apply_matrix_error(
                        cell,
                        &RouteError::SearchBudgetExceeded {
                            visited_edge_count: row.visited_edge_count,
                            max_visited_edge_count: request
                                .options
                                .max_visited_edge_count
                                .unwrap_or(0),
                        },
                    );
                } else {
                    apply_matrix_error(
                        cell,
                        &RouteError::NoPath {
                            visited_edge_count: row.visited_edge_count,
                        },
                    );
                }
            }
        }
        Ok((expansions, visited, settled))
    }
}

impl RoutingEngine {
    /// Searches again, on the strict column, the found cells whose path
    /// crossed a destination-only pocket that neither of their own endpoints
    /// lies in, with only their own endpoints' pockets unblocked, as a route
    /// between the two points has them (see `package::destination`). Every
    /// other found cell stands: its path is feasible with its own pockets
    /// alone, and the cheapest even with every pocket unblocked. Cells that
    /// then find no path are left for the relaxed pass. Returns the
    /// searches' (expansions, visited, settled).
    fn confine_to_own_pockets(
        &self,
        request: &RouteMatrixRequest,
        source_candidates: &[&[CorrelatedLocation]],
        target_candidates: &[&[CorrelatedLocation]],
        cells: &mut [RouteMatrixCell],
    ) -> Result<(usize, usize, usize), RouteError> {
        let graph = self.package();
        let view = graph.view();
        let pockets = graph.destination_pockets(request.profile);
        let own = |candidates: &&[CorrelatedLocation]| {
            let mut own = candidates
                .iter()
                .filter_map(|candidate| resolve_location(view, candidate))
                .filter_map(|edge| pockets.pocket_of(&view, edge))
                .collect::<Vec<_>>();
            own.sort_unstable();
            own.dedup();
            own
        };
        let source_pockets = source_candidates.iter().map(own).collect::<Vec<_>>();
        let target_pockets = target_candidates.iter().map(own).collect::<Vec<_>>();
        // The pockets the strict pass unblocked, by edge id.
        let mut unblocked = FxHashMap::default();
        for pocket in source_pockets.iter().chain(&target_pockets).flatten() {
            for edge in pockets.pocket_edges(*pocket).iter() {
                unblocked.insert(view.edge_id(*edge as usize), *pocket);
            }
        }
        if unblocked.is_empty() {
            return Ok((0, 0, 0));
        }
        // Cells to search again, by the pockets their endpoints lie in.
        let target_count = target_candidates.len();
        let mut groups = std::collections::BTreeMap::<Vec<u32>, Vec<usize>>::new();
        for (index, cell) in cells.iter().enumerate() {
            if cell.status != RouteMatrixCellStatus::Reachable {
                continue;
            }
            let (source, target) = (
                &source_pockets[cell.source_index],
                &target_pockets[cell.target_index],
            );
            let crosses = cell.edge_ids.iter().any(|edge| {
                unblocked
                    .get(edge)
                    .is_some_and(|pocket| !source.contains(pocket) && !target.contains(pocket))
            });
            if crosses {
                let mut key = source.iter().chain(target).copied().collect::<Vec<_>>();
                key.sort_unstable();
                key.dedup();
                groups.entry(key).or_default().push(index);
            }
        }
        let mut counts = (0, 0, 0);
        for (key, indexes) in groups {
            // As a matrix of the cells' own endpoints: a few of many.
            let (rows, columns) = cell_endpoints(&indexes, target_count);
            let place = |index: usize| {
                let row = rows.binary_search(&(index / target_count));
                let column = columns.binary_search(&(index % target_count));
                row.expect("a cell's own row") * columns.len()
                    + column.expect("a cell's own column")
            };
            let mut retry = vec![false; rows.len() * columns.len()];
            for index in &indexes {
                retry[place(*index)] = true;
            }
            let mut confined = matrix_cell_grid(rows.len(), columns.len());
            // A pocket is named by its least edge, which lies in it.
            let (expansions, visited, settled) = self.matrix_cells(
                request,
                &(rows.iter())
                    .map(|source| source_candidates[*source])
                    .collect::<Vec<_>>(),
                &(columns.iter())
                    .map(|target| target_candidates[*target])
                    .collect::<Vec<_>>(),
                &mut confined,
                false,
                Some(&retry),
                Some(&key),
                None,
            )?;
            counts.0 += expansions;
            counts.1 += visited;
            counts.2 += settled;
            for index in indexes {
                let (source_index, target_index) = (index / target_count, index % target_count);
                cells[index] = RouteMatrixCell {
                    source_index,
                    target_index,
                    ..confined[place(index)].clone()
                };
            }
        }
        Ok(counts)
    }
}

/// Pairwise cells per thread: about this many runs each (see `search_cells`
/// in `RoutingEngine::matrix_cells`), so that the threads stay balanced.
const MATRIX_RUNS_PER_THREAD: usize = 4;
/// The longest run of cells of one source on one search state.
const MATRIX_MAX_RUN: usize = 64;

/// Up to this many searchable targets, cells are searched pairwise; above it,
/// each source row shares one expansion.
///
/// A row has to settle everything cheaper than its costliest target. On foot
/// that is a modest disc, so rows win early. For vehicles one far or
/// penalised target (a car point in a pedestrian zone) floods most of the
/// region, so a row costs about the same whatever its targets, while a cell
/// costs more the farther apart its points are. Measured on Malopolskie
/// (`examples/analysis_parity.rs`, process CPU, 10 source rows): on foot in
/// Krakow, pairwise wins at 8 targets and rows from 16.
///
/// Driving, a strict pass's cells also slow down as the matrix grows: every
/// endpoint's destination-only pocket is unblocked for every cell, and each
/// unblocked edge is a discount gate weakening the bounds. Measured
/// 2026-11-17, before CCH potentials replaced landmark bounds (square
/// matrices of random road points, 16 threads, visited edges, rows with
/// unreachable targets skipped): across Malopolskie rows
/// and pairwise visit about as much at 50 points (305M and 292M) and rows a
/// quarter as much at 64 (384M and 1,486M; 23 s and 62 s) and 80 (33 s and
/// 110 s); on the Krakow centre package rows win from 10 points (0.24 s and
/// 4.3 s at 50, 0.47 s and 26 s at 100). Rows and pairwise cells have the
/// same paths there; their costs, distances and durations differ only in
/// the last bits (the two halves of a bidirectional search add up in
/// another order).
const MATRIX_PAIRWISE_MAX_TARGETS_ON_FOOT: usize = 12;
/// The on-foot cut-off when CCH potentials bound the cells: a cell then
/// searches a corridor, while a row settles everything up to its farthest
/// target. Measured 2026-11-19 on Malopolskie (4 threads, potentials
/// prepared, process CPU, 12 rows of Krakow points): pairwise against rows
/// 2.3 s and 2.9 s at 50 targets, 2.8 s and 3.3 s at 64, 3.4 s and 3.4 s at
/// 80, 4.3 s and 3.8 s at 100; the whole Krakow 50x50 walk 8.1 s and 12.0 s.
const MATRIX_PAIRWISE_MAX_TARGETS_ON_FOOT_POTENTIALS: usize = 64;
const MATRIX_PAIRWISE_MAX_TARGETS_VEHICLE: usize = 50;
/// The vehicle cut-off when CCH potentials bound the cells
/// (`RoutingPackage::prepare_potentials`): 1,500 targets. A cell then searches a
/// corridor, while a row floods towards its farthest target, and with
/// hundreds of targets one of them is far (or ringed by destination-only
/// roads), so a row settles most of the region whatever its targets. Rows
/// also pay per target: the reaching sets that prune unreachable targets,
/// and a pocket pass (`confine_to_own_pockets`) for each group of cells
/// whose path crossed another point's destination-only pocket, which redoes
/// the setup for the whole matrix.
///
/// Measured 2026-11-18 on Malopolskie (16 threads, potentials prepared):
/// pairwise against rows 0.66 s and 30 s at 50x50, 2.2 s and 16 s at
/// 100x100, 15.6 s and about 90 s at 250x250, and with Krakow points 0.53 s
/// and 4.1 s at 100x100. Measured 2026-11-23 on Malopolskie (4 threads,
/// potentials prepared, `examples/analysis_parity.rs`, wall and process
/// CPU): Krakow 1x1,500 1.0 s (1.9 s CPU) pairwise against 14.5 s (42.7 s)
/// in rows, region 8x1,000 3.4 s (12.1 s) against 6.8 s (21.9 s), region
/// 2x4,000 3.7 s (12.9 s) against 16.0 s (40.8 s). On the small Krakow
/// centre package rows were a little cheaper at 100 and 250 targets (0.17 s
/// and 0.22 s at 100, 1.1 s and 1.4 s at 250), a fraction of a second either
/// way.
///
/// Rows used to cost far more per target than their search (a pass over
/// every target each time one settled, a re-keyed queue, each path walked
/// twice), and a relaxed pass flooded the region again for the few targets
/// no strict row reached. Without those (2026-12-08, Malopolskie, 4 shared
/// threads, process CPU, random region points), a row costs about the same
/// whatever its targets: pairwise against rows 9.8 s and 9-10 s at 8x1,000
/// (17 s with the relaxed pass in rows too), 40 s and 27 s at 8x4,000 (the
/// same). So vehicles search rows from 1,500 targets.
const MATRIX_PAIRWISE_MAX_TARGETS_VEHICLE_POTENTIALS: usize = 1_500;

/// The pairwise cut-off of a request with a cut-off in seconds or metres
/// (`RouteMatrixRequest::max_duration_s`), for every profile: a row then
/// stops once nothing within the cut-off is left, so it covers a disc of
/// the cut-off's size, while a cell searches its whole corridor however
/// far its target.
///
/// Measured 2026-12-08 on Malopolskie (4 shared threads, process CPU,
/// random region points, 30 minutes): on foot 50x300 1.0 s in rows; driving
/// 50x300 26 s in rows and 24 s pairwise (a 30-minute drive is a disc of a
/// third of the region), so vehicles keep their cells up to 300 targets.
const MATRIX_PAIRWISE_MAX_TARGETS_LIMITED_ON_FOOT: usize = 16;
const MATRIX_PAIRWISE_MAX_TARGETS_LIMITED_VEHICLE: usize = 300;

/// Cells from which a matrix the turn CCH stands for is answered by it
/// (`package::turn_matrix`) rather than searched. Measured 2026-12-23 on
/// Malopolskie (4 threads, random road points, wheeled, turn CCH prepared,
/// wall, cell searches against the turn matrix), across the region: 5x5
/// 34 ms and 6 ms, 12x12 118 ms and 11 ms, 1x50 40 ms and 5 ms, 1x1000 0.7 s
/// and 0.06 s; across Krakow: 5x5 9 ms and 9 ms, 12x12 38 ms and 12 ms, 1x50
/// 17 ms and 10 ms. The first turn matrix on a metric also lists the arcs
/// below each vertex and finds the triangles its paths need, so matrices
/// whose cells take less than about a tenth of a second keep to them.
const TURN_MATRIX_MIN_CELLS: usize = 100;

/// Whether a matrix that searches `cells` cells is answered on the turn CCH
/// where it can be: from [`TURN_MATRIX_MIN_CELLS`] on, with a cut-off if its
/// `effort` says so, or what a test or [`crate::debug::matrix_mode`] forces.
fn wants_turn_matrix(cells: usize, effort: Option<&LimitedEffort>) -> bool {
    #[cfg(test)]
    if let Some(turns) = test_mode::turns() {
        return turns;
    }
    #[cfg(test)]
    if test_mode::get().is_some() {
        return false;
    }
    match crate::debug::matrix_mode().as_deref() {
        Some("turns") => true,
        Some(_) => false,
        None => {
            cells >= TURN_MATRIX_MIN_CELLS
                && effort.is_none_or(|effort| effort.turns < effort.pairwise.min(effort.rows))
        }
    }
}

/// The cells of a matrix with a cut-off that a path within it may cover.
struct CellReach {
    target_count: usize,
    /// `[source * target_count + target]`; false for a cell not searched
    /// anyway.
    within: Vec<bool>,
    /// How many cells are within reach, and the straight lines of all of
    /// them together.
    cells: usize,
    chords_m: f64,
    /// Whether any source is within reach of each target.
    targets: Vec<bool>,
}

impl CellReach {
    /// The cells `wanted` has searched whose ends are close enough: a path
    /// leaves the source's edge at its end and enters the target's at its
    /// start (unless both lie on one edge), and no path between two nodes
    /// beats the straight line at the query's best `pace`.
    fn of(
        graph: SearchGraph<'_>,
        limit: RowLimit,
        pace: PathPace,
        sources: &[Vec<AnalysisPoint>],
        targets: &[Vec<AnalysisPoint>],
        wanted: &(impl Fn(usize, usize) -> bool + Sync),
    ) -> Self {
        let ends = |points: &Vec<AnalysisPoint>, end: &dyn Fn(usize) -> u32| {
            let end = |point: &AnalysisPoint| (point.edge, graph.xyz(end(point.edge as usize)));
            points.iter().map(end).collect::<Vec<_>>()
        };
        let starts = sources
            .iter()
            .map(|points| ends(points, &|edge| graph.edge_target(edge)))
            .collect::<Vec<_>>();
        let finishes = targets
            .iter()
            .map(|points| ends(points, &|edge| graph.edge_source(edge)))
            .collect::<Vec<_>>();
        // The straight line of a cell within reach.
        let chord = |source: usize, target: usize| {
            let mut least = f64::INFINITY;
            for (origin, from) in &starts[source] {
                for (destination, to) in &finishes[target] {
                    if origin == destination {
                        return Some(0.0);
                    }
                    least = least.min(crate::package::chord_m(*from, *to));
                }
            }
            limit
                .within(least * pace.seconds_per_m, least * pace.metres_per_m)
                .then_some(least)
                .filter(|least| least.is_finite())
        };
        let rows = (0..sources.len())
            .into_par_iter()
            .map(|source| {
                (0..targets.len())
                    .map(|target| {
                        wanted(source, target)
                            .then(|| chord(source, target))
                            .flatten()
                    })
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        let mut reach = Self {
            target_count: targets.len(),
            within: Vec::with_capacity(sources.len() * targets.len()),
            cells: 0,
            chords_m: 0.0,
            targets: vec![false; targets.len()],
        };
        for row in &rows {
            for (chord, target) in row.iter().zip(&mut reach.targets) {
                reach.within.push(chord.is_some());
                if let Some(chord) = chord {
                    reach.cells += 1;
                    reach.chords_m += chord;
                    *target = true;
                }
            }
        }
        reach
    }

    fn within(&self, source: usize, target: usize) -> bool {
        self.within[source * self.target_count + target]
    }
}

/// What each way to search a matrix with a cut-off takes, in microseconds of
/// one core: its cells' distances, its sources' and targets' number and
/// the roads around them decide which is least, and no one count of targets
/// does. Coarse, as only the order of magnitude has to be right; the cells
/// are the same whichever is chosen.
///
/// Measured 2026-12-23 on Malopolskie (4 threads, process CPU, potentials
/// and turn CCH prepared). Of eleven matrices searched both pairwise and by
/// rows (on foot and driving, 5 to 90 minutes, across Krakow and across the
/// region) each gets the faster of the two, or one within a tenth of it.
#[derive(Debug, Clone, Copy, PartialEq)]
struct LimitedEffort {
    pairwise: f64,
    rows: f64,
    turns: f64,
}

/// A cell's search: a drive about 0.8 ms across Krakow and 2.5 ms across
/// the region, a walk 3 ms and 10 ms.
const CELL_US: f64 = 500.0;
const DRIVE_US_PER_KM: f64 = 35.0;
const WALK_US_PER_KM: f64 = 250.0;
/// How much longer a cell searches when only the straight line bounds it.
const CELL_WITHOUT_POTENTIALS: f64 = 7.0;
/// A row's search of one edge, and what each target takes before the rows
/// (see [`reaching_edges`]).
const ROW_EDGE_US: f64 = 3.5;
const ROW_TARGET_US: f64 = 1_600.0;
/// The radius a row covers, of the one its cut-off allows at best: roads
/// wind, and few are the fastest.
const ROW_RADIUS: f64 = 0.65;
/// A turn matrix's search of one endpoint, and the rest of it.
const DRIVE_ENDPOINT_US: f64 = 750.0;
const WALK_ENDPOINT_US: f64 = 1_500.0;
const TURN_MATRIX_US: f64 = 5_000.0;

impl LimitedEffort {
    fn of(
        graph: SearchGraph<'_>,
        limit: RowLimit,
        pace: PathPace,
        reach: &CellReach,
        source_edges: &[Vec<u32>],
        profile: MobilityProfile,
        potentials: bool,
    ) -> Self {
        let mut sources = (reach.within.chunks(reach.target_count.max(1)))
            .zip(source_edges)
            .filter(|(row, _)| row.contains(&true))
            .filter_map(|(_, edges)| edges.first().copied())
            .collect::<Vec<_>>();
        let source_count = sources.len() as f64;
        let target_count = reach.targets.iter().filter(|within| **within).count() as f64;
        // The roads around a few of the sources.
        let step = sources.len().div_ceil(DENSITY_SAMPLES).max(1);
        sources = sources.into_iter().step_by(step).collect();
        let density = (sources.iter())
            .map(|edge| edges_per_m2(graph, *edge))
            .sum::<f64>()
            / sources.len().max(1) as f64;
        let radius_m = ROW_RADIUS
            * (limit.max_duration_s / pace.seconds_per_m)
                .min(limit.max_distance_m / pace.metres_per_m);
        let row_edges =
            (std::f64::consts::PI * radius_m * radius_m * density).min(graph.edge_count as f64);
        let (per_km, per_endpoint) = if walks(profile) {
            (WALK_US_PER_KM, WALK_ENDPOINT_US)
        } else {
            (DRIVE_US_PER_KM, DRIVE_ENDPOINT_US)
        };
        let cell = if potentials {
            1.0
        } else {
            CELL_WITHOUT_POTENTIALS
        };
        Self {
            pairwise: cell * (reach.cells as f64 * CELL_US + reach.chords_m / 1e3 * per_km),
            rows: source_count * row_edges * ROW_EDGE_US + target_count * ROW_TARGET_US,
            turns: TURN_MATRIX_US + (source_count + target_count) * per_endpoint,
        }
    }
}

/// Sources [`LimitedEffort`] looks at the roads around.
const DENSITY_SAMPLES: usize = 8;
/// Edges it looks at around each.
const DENSITY_EDGES: usize = 1_024;

/// About how many directed edges there are per square metre around `edge`:
/// the nearest [`DENSITY_EDGES`] over the circle they fill.
fn edges_per_m2(graph: SearchGraph<'_>, edge: u32) -> f64 {
    let start = graph.edge_target(edge as usize);
    let mut seen = FxHashSet::from_iter([start]);
    let mut nodes = std::collections::VecDeque::from([start]);
    let (mut edges, mut radius_m) = (0usize, 0.0f64);
    while let Some(node) = nodes.pop_front() {
        let out = graph.first_out[node as usize]..graph.first_out[node as usize + 1];
        edges += out.len();
        radius_m = radius_m.max(crate::package::chord_m(graph.xyz(start), graph.xyz(node)));
        if edges >= DENSITY_EDGES {
            break;
        }
        for next in out.map(|edge| graph.edge_target(edge as usize)) {
            if seen.insert(next) {
                nodes.push_back(next);
            }
        }
    }
    edges as f64 / (std::f64::consts::PI * radius_m * radius_m).max(1.0)
}

/// The turn metric of a stored column that a matrix query on `column` with
/// `cost_overrides` can be answered with, from `metric`: the query's costs
/// are at least the metric's on every edge outside the unblocked `pockets`.
/// A strict pass's masked column gets a metric with destination-only edges
/// masked too. Paths over edges that cost more than there are left to the
/// cell search, so not where the column is another one than the stored
/// although a metric of its own pays (`own_pays`).
fn turn_matrix_plan(
    view: SearchGraph<'_>,
    column: &crate::package::columns::CostColumn<'_>,
    cost_overrides: &FxHashMap<u32, f32>,
    profile_bit: u16,
    pockets: &FxHashMap<u32, u32>,
    own_pays: bool,
    metric: impl FnOnce(TurnMetricKey) -> Option<TurnMetric>,
) -> Option<TurnMetric> {
    use crate::package::columns::masks;
    let stored_column = match column.potential?.0 {
        PotentialBase::Stored(column) => column,
        // Slopes only add to the stored costs.
        PotentialBase::Slopes(profile) => view.profiles.column(profile)?,
        PotentialBase::Metric(_) => return None,
    };
    let stored = view
        .edge_cost
        .get(stored_column * view.edge_count..(stored_column + 1) * view.edge_count)?;
    if own_pays && !column.is_stored(&view, stored_column) {
        return None;
    }
    // A strict pass's column is the stored one with destination-only edges
    // masked; its metric masks them too.
    let masked = column.blocked.is_some();
    // Outside the unblocked pockets (which the matrix searches locally),
    // the query must cost at least the metric. The column's own promise
    // is only to within its factor (a derived column's margin): check
    // every edge, a few milliseconds, or the overridden ones of the stored
    // column itself.
    let is_below = |edge: u32, cost: f32| {
        let base = if masked && masks(&view, edge as usize) {
            f32::INFINITY
        } else {
            stored[edge as usize]
        };
        cost < base && !pockets.contains_key(&edge)
    };
    let below = (cost_overrides.iter()).any(|(edge, cost)| is_below(*edge, *cost))
        || (!column.is_stored(&view, stored_column)
            && (0..view.edge_count as u32)
                .into_par_iter()
                .with_min_len(1 << 14)
                .any(|edge| {
                    is_below(edge, column.cost(edge)) && !cost_overrides.contains_key(&edge)
                }));
    if below {
        return None;
    }
    metric(TurnMetricKey {
        column: stored_column,
        profile_bit,
        transitions: crate::package::search::metric_transitions(&view),
        masked,
    })
}

/// About how long a matrix without a cut-off is searched, in microseconds of
/// one core: `searches` cells one by one, or rows, whichever is less.
///
/// Measured 2026-12-23 on Malopolskie (4 threads, process CPU): a drive
/// takes 0.5 ms across Krakow and 1.2 ms across the region, a walk 2.6 ms and
/// 10 ms, a row 1.2 s driving and 0.6 s on foot (0.2 s across Krakow).
fn search_effort_us(
    graph: SearchGraph<'_>,
    sources: &[Vec<AnalysisPoint>],
    targets: &[Vec<AnalysisPoint>],
    searches: usize,
    profile: MobilityProfile,
) -> f64 {
    // The straight line between some of the points.
    let some = |points: &[Vec<AnalysisPoint>]| {
        let step = points.len().div_ceil(EFFORT_SAMPLES).max(1);
        (points.iter().step_by(step))
            .filter_map(|points| points.first())
            .map(|point| graph.xyz(graph.edge_target(point.edge as usize)))
            .collect::<Vec<_>>()
    };
    let (from, to) = (some(sources), some(targets));
    let chords_m = (from.iter())
        .flat_map(|a| to.iter().map(|b| crate::package::chord_m(*a, *b)))
        .sum::<f64>();
    let km = chords_m / 1e3 / (from.len() * to.len()).max(1) as f64;
    let (cell_us, us_per_km, row_us_per_edge) = if walks(profile) {
        (1_500.0, 125.0, 0.25)
    } else {
        (450.0, 11.0, 0.5)
    };
    let cells = searches as f64 * (cell_us + us_per_km * km);
    let rows = sources.len() as f64 * graph.edge_count as f64 * row_us_per_edge;
    cells.min(rows)
}

/// How long the search of a matrix whose costs are not the potentials' should
/// take at least, by [`search_effort_us`], to customize potentials of its own
/// first (`package::search::request_metric`), per edge of the package.
/// Customizing takes 0.1 s on Malopolskie (4 threads), about 0.2 us an edge;
/// the search takes several times the estimate, which is for costs near the
/// potentials'.
const REQUEST_METRIC_US_PER_EDGE: f64 = 0.05;

/// A request that sets one in this many edges' costs (traffic speeds, a
/// hazard) is taken to have other costs than the potentials'.
const REQUEST_METRIC_OVERRIDE_SHARE: usize = 1_000;

/// The share of a strict pass's search that the relaxed pass after it takes
/// about.
const RETRIED_SHARE: f64 = 0.01;

/// Sources and targets [`search_effort_us`] measures between.
const EFFORT_SAMPLES: usize = 32;

/// The pairwise cut-off for `profile` (`potentials`: CCH potentials bound
/// the cells); [`crate::debug::matrix_pairwise_max_targets`] overrides it
/// for every profile.
#[allow(deprecated)]
fn matrix_pairwise_max_targets(profile: MobilityProfile, potentials: bool, limited: bool) -> usize {
    crate::debug::matrix_pairwise_max_targets().unwrap_or(match profile {
        MobilityProfile::OnFoot | MobilityProfile::Legged | MobilityProfile::Bicycle => {
            if limited {
                MATRIX_PAIRWISE_MAX_TARGETS_LIMITED_ON_FOOT
            } else if potentials {
                MATRIX_PAIRWISE_MAX_TARGETS_ON_FOOT_POTENTIALS
            } else {
                MATRIX_PAIRWISE_MAX_TARGETS_ON_FOOT
            }
        }
        MobilityProfile::Default
        | MobilityProfile::Wheeled
        | MobilityProfile::Tracked
        | MobilityProfile::Emergency
        | MobilityProfile::Truck => {
            if limited {
                MATRIX_PAIRWISE_MAX_TARGETS_LIMITED_VEHICLE
            } else if potentials {
                MATRIX_PAIRWISE_MAX_TARGETS_VEHICLE_POTENTIALS
            } else {
                MATRIX_PAIRWISE_MAX_TARGETS_VEHICLE
            }
        }
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MatrixMode {
    /// One bidirectional search per cell.
    Pairwise,
    /// One shared expansion per source row.
    Rows,
    /// One shared backward expansion per target (`matrix_column`), for
    /// many sources and fewer targets.
    Columns,
}

/// The search mode for a matrix of `targets` searchable targets
/// (`potentials`: CCH potentials bound the cells), and `sources`
/// searchable sources where backward rows can search it (none: they
/// cannot); [`crate::debug::matrix_mode`] forces one (backward rows only
/// where they can search the matrix, else rows).
///
/// The pairwise cut-off weighs one row against a source's cells, and so
/// one backward row against a target's: walks with more sources than that
/// and fewer targets than sources search backward rows, as many as their
/// targets, instead of a row per source or a cell per pair. Vehicles keep
/// their cells and rows (their strict passes regroup cells by pocket,
/// which backward rows leave to rows). With a cut-off, the least `effort`
/// where it is known.
fn matrix_mode(
    profile: MobilityProfile,
    targets: usize,
    sources: Option<usize>,
    potentials: bool,
    limited: bool,
    effort: Option<&LimitedEffort>,
) -> MatrixMode {
    let forced = crate::debug::matrix_mode().and_then(|name| match name.as_str() {
        "pairwise" => Some(MatrixMode::Pairwise),
        "rows" => Some(MatrixMode::Rows),
        "columns" => Some(MatrixMode::Columns),
        _ => None,
    });
    #[cfg(test)]
    let forced = test_mode::get().or(forced);
    let pairwise_max = matrix_pairwise_max_targets(profile, potentials, limited);
    match forced {
        Some(MatrixMode::Columns) if sources.is_none() => MatrixMode::Rows,
        Some(mode) => mode,
        None if walks(profile)
            && sources.is_some_and(|sources| sources > pairwise_max && targets < sources) =>
        {
            MatrixMode::Columns
        }
        None if let Some(effort) = effort
            && crate::debug::matrix_pairwise_max_targets().is_none() =>
        {
            if effort.pairwise <= effort.rows {
                MatrixMode::Pairwise
            } else {
                MatrixMode::Rows
            }
        }
        None if targets <= pairwise_max => MatrixMode::Pairwise,
        None => MatrixMode::Rows,
    }
}

/// The profiles that take the walking cut-offs
/// ([`matrix_pairwise_max_targets`]).
#[allow(deprecated)]
fn walks(profile: MobilityProfile) -> bool {
    matches!(
        profile,
        MobilityProfile::OnFoot | MobilityProfile::Legged | MobilityProfile::Bicycle
    )
}

/// Tests: force a matrix mode on the current thread.
#[cfg(test)]
pub(crate) mod test_mode {
    use super::MatrixMode;
    use std::cell::Cell;

    thread_local! {
        static MODE: Cell<Option<MatrixMode>> = const { Cell::new(None) };
        static FULL_RELAXED_PASS: Cell<bool> = const { Cell::new(false) };
        static KEEP_UNREACHABLE_TARGETS: Cell<bool> = const { Cell::new(false) };
        static REQUEST_METRIC: Cell<Option<bool>> = const { Cell::new(None) };
        static BLOCK_CELLS: Cell<Option<usize>> = const { Cell::new(None) };
        static ALL_TIED: Cell<bool> = const { Cell::new(false) };
        static TURNS: Cell<Option<bool>> = const { Cell::new(None) };
    }

    /// Answers every matrix the turn CCH stands for with it (`Some(true)`),
    /// or none (`Some(false)`), whatever its size.
    pub(crate) fn set_turns(turns: Option<bool>) {
        TURNS.with(|cell| cell.set(turns));
    }

    pub(crate) fn turns() -> Option<bool> {
        TURNS.with(Cell::get)
    }

    /// Takes every cell of backward rows as tied, so that forward rows
    /// search them again.
    pub(crate) fn set_all_tied(all: bool) {
        ALL_TIED.with(|cell| cell.set(all));
    }

    pub(crate) fn all_tied() -> bool {
        ALL_TIED.with(Cell::get)
    }

    /// Searches matrices in blocks of about this many cells.
    pub(crate) fn set_block_cells(cells: Option<usize>) {
        BLOCK_CELLS.with(|cell| cell.set(cells));
    }

    pub(crate) fn block_cells() -> Option<usize> {
        BLOCK_CELLS.with(Cell::get)
    }

    /// Makes the relaxed pass search every cell again, as it used to.
    pub(crate) fn set_full_relaxed_pass(full: bool) {
        FULL_RELAXED_PASS.with(|cell| cell.set(full));
    }

    pub(crate) fn full_relaxed_pass() -> bool {
        FULL_RELAXED_PASS.with(Cell::get)
    }

    /// Keeps targets no source can reach in every row, as rows used to.
    pub(crate) fn set_keep_unreachable_targets(keep: bool) {
        KEEP_UNREACHABLE_TARGETS.with(|cell| cell.set(keep));
    }

    pub(crate) fn keep_unreachable_targets() -> bool {
        KEEP_UNREACHABLE_TARGETS.with(Cell::get)
    }

    /// Forces the request metric on or off (`None`: the cost model).
    pub(crate) fn set_request_metric(force: Option<bool>) {
        REQUEST_METRIC.with(|cell| cell.set(force));
    }

    pub(crate) fn request_metric() -> Option<bool> {
        REQUEST_METRIC.with(Cell::get)
    }

    pub(crate) fn set(mode: Option<MatrixMode>) {
        MODE.with(|cell| cell.set(mode));
    }

    pub(crate) fn get() -> Option<MatrixMode> {
        MODE.with(Cell::get)
    }
}

/// One source row of compact results, however it was searched.
struct MatrixRowCells {
    paths: Vec<Option<MatrixPath>>,
    budget_exceeded: Vec<bool>,
    visited_edge_count: usize,
    settled_edge_count: usize,
    /// The targets a stopped row left open, with lower bounds on their costs.
    open_bounds: Vec<(usize, f64)>,
    /// The targets a row left open at the request's cut-off.
    limited: Vec<usize>,
    /// The targets a row left at its cost cap, searched as cells since.
    left: Vec<usize>,
}

/// Rows that stop early ([`RoutingEngine::matrix_cells`]' `stop`): after
/// `after` targets each, with the open targets' lower bounds (target index,
/// least cost) collected in `bounds`. They search without approach costs:
/// a cell is then the cheapest path between any of its two points'
/// candidates, and a bound holds for every pair, so both bound the matrix's
/// cell between the same points on any pass whose edge costs are no lower.
#[derive(Debug, Default)]
pub(crate) struct RowStop {
    pub(crate) after: usize,
    pub(crate) bounds: Vec<(usize, f64)>,
    /// Bound every cell of a single row or column with the CCH potentials
    /// instead of searching (see [`point_bounds`]), where they are close to
    /// the request's costs: `bounds` then holds every cell's index with its
    /// bound, infinite where there is no way, and the flag stays set. Else
    /// it is cleared, and a row searched as without it.
    pub(crate) by_potentials: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct MatrixPath {
    pub(crate) edge_ids: Vec<u64>,
    pub(crate) distance_m: f64,
    pub(crate) duration_s: f64,
    pub(crate) cost: f64,
}

pub(crate) fn matrix_cell_grid(source_count: usize, target_count: usize) -> Vec<RouteMatrixCell> {
    let mut cells = Vec::with_capacity(source_count.saturating_mul(target_count));
    for source_index in 0..source_count {
        for target_index in 0..target_count {
            cells.push(RouteMatrixCell {
                source_index,
                target_index,
                status: RouteMatrixCellStatus::Failed,
                distance_m: None,
                duration_s: None,
                cost: None,
                edge_ids: Vec::new(),
                failure_reason: None,
            });
        }
    }
    cells
}

pub(crate) fn cell_mut(
    cells: &mut [RouteMatrixCell],
    target_count: usize,
    source_index: usize,
    target_index: usize,
) -> &mut RouteMatrixCell {
    &mut cells[source_index * target_count + target_index]
}

pub(crate) fn apply_matrix_path(cell: &mut RouteMatrixCell, path: MatrixPath) {
    cell.status = RouteMatrixCellStatus::Reachable;
    cell.distance_m = Some(path.distance_m);
    cell.duration_s = Some(path.duration_s);
    cell.cost = Some(path.cost);
    cell.edge_ids = path.edge_ids;
    cell.failure_reason = None;
}

/// Whether a strict pass's cell gets the relaxed one's: unreachable, and not
/// across weak components (which the relaxed pass cannot join either).
pub(crate) fn retries_relaxed(cell: &RouteMatrixCell) -> bool {
    cell.status == RouteMatrixCellStatus::Unreachable
        && cell.failure_reason.as_deref() != Some("disconnected")
}

/// Replaces the strict pass's `cells` that [`retries_relaxed`] by the
/// relaxed pass's.
pub(crate) fn take_relaxed_cells(cells: &mut [RouteMatrixCell], relaxed: Vec<RouteMatrixCell>) {
    for (cell, retried) in cells.iter_mut().zip(relaxed) {
        if retries_relaxed(cell) {
            *cell = retried;
        }
    }
}

/// The failure reason, inside a request, of a cell a row left open at the
/// cut-off: it has no path within the cut-off on that pass. The final
/// result reports it as [`RouteMatrixCell::BEYOND_LIMIT`].
const LIMIT_OPEN: &str = "limit_open";

fn mark_limit_open(cell: &mut RouteMatrixCell) {
    cell.status = RouteMatrixCellStatus::Unreachable;
    cell.distance_m = None;
    cell.duration_s = None;
    cell.cost = None;
    cell.edge_ids.clear();
    cell.failure_reason = Some(LIMIT_OPEN.to_string());
}

pub(crate) fn apply_matrix_error(cell: &mut RouteMatrixCell, error: &RouteError) {
    cell.status = matrix_status_for_error(error);
    cell.distance_m = None;
    cell.duration_s = None;
    cell.cost = None;
    cell.edge_ids.clear();
    cell.failure_reason = Some(route_error_code(error));
}

/// Reaching sets larger than this are not collected: the target is taken to
/// be reachable from everywhere.
const MATRIX_REACHING_EDGES_LIMIT: usize = 16_384;

/// Every edge from which a path over edges that are `usable` can reach one of
/// `target_edges` (which are included), or `None` when there are more than
/// [`MATRIX_REACHING_EDGES_LIMIT`]. Turn restrictions and turn costs are
/// ignored, so a search from an edge outside the set cannot reach the
/// targets. Also `None` once `cancellation` stops the request, checked as the
/// search loops check it: the rows' searches then stop on their first visit.
fn reaching_edges(
    graph: SearchGraph<'_>,
    target_edges: &[u32],
    usable: impl Fn(u32) -> bool,
    cancellation: &RouteCancellation,
) -> Option<FxHashSet<u32>> {
    connected_edges(target_edges, usable, cancellation, |edge| {
        graph
            .in_edges(graph.edge_source(edge as usize) as usize)
            .map(|(previous, _)| previous)
    })
}

/// [`reaching_edges`] the other way: every edge a path from one of
/// `source_edges` can reach.
fn reached_edges(
    graph: SearchGraph<'_>,
    source_edges: &[u32],
    usable: impl Fn(u32) -> bool,
    cancellation: &RouteCancellation,
) -> Option<FxHashSet<u32>> {
    connected_edges(source_edges, usable, cancellation, |edge| {
        let node = graph.edge_target(edge as usize) as usize;
        graph.first_out[node]..graph.first_out[node + 1]
    })
}

/// `edges` and the `usable` ones `next` leads to from them, up to
/// [`MATRIX_REACHING_EDGES_LIMIT`] (see [`reaching_edges`]).
fn connected_edges<I: Iterator<Item = u32>>(
    edges: &[u32],
    usable: impl Fn(u32) -> bool,
    cancellation: &RouteCancellation,
    next: impl Fn(u32) -> I,
) -> Option<FxHashSet<u32>> {
    let mut reaching = edges.iter().copied().collect::<FxHashSet<_>>();
    let mut pending = edges.to_vec();
    let mut visits = 0usize;
    while let Some(edge) = pending.pop() {
        visits += 1;
        if cancellation.interrupted_at(visits) {
            return None;
        }
        for edge in next(edge) {
            if usable(edge) && reaching.insert(edge) {
                if reaching.len() > MATRIX_REACHING_EDGES_LIMIT {
                    return None;
                }
                pending.push(edge);
            }
        }
    }
    Some(reaching)
}

/// The ones of `cells` (source, target) whose target few edges reach, or
/// whose source reaches few, none of them the other endpoint's: they have
/// no path. Of a cell's two endpoints the one with more of the `cells` is
/// looked at.
fn cut_off_cells(
    graph: SearchGraph<'_>,
    cells: &[(usize, usize)],
    source_edges: &[Vec<u32>],
    target_edges: &[Vec<u32>],
    usable: impl Fn(u32) -> bool + Sync,
    cancellation: &RouteCancellation,
) -> FxHashSet<(usize, usize)> {
    let mut by_source = FxHashMap::<usize, Vec<usize>>::default();
    let mut by_target = FxHashMap::<usize, Vec<usize>>::default();
    for (source, target) in cells {
        by_source.entry(*source).or_default().push(*target);
        by_target.entry(*target).or_default().push(*source);
    }
    let leaves_to_target =
        |source: &usize, target: &usize| by_target[target].len() >= by_source[source].len();
    let ends = |edges: &[u32], within: &FxHashSet<u32>| edges.iter().any(|e| within.contains(e));
    let into_targets = by_target.par_iter().flat_map_iter(|(target, sources)| {
        let mut sources = sources.clone();
        sources.retain(|source| leaves_to_target(source, target));
        let reaching = (!sources.is_empty())
            .then(|| reaching_edges(graph, &target_edges[*target], &usable, cancellation))
            .flatten();
        sources.retain(|source| {
            (reaching.as_ref()).is_some_and(|reaching| !ends(&source_edges[*source], reaching))
        });
        sources.into_iter().map(|source| (source, *target))
    });
    let from_sources = by_source.par_iter().flat_map_iter(|(source, targets)| {
        let mut targets = targets.clone();
        targets.retain(|target| !leaves_to_target(source, target));
        let reached = (!targets.is_empty())
            .then(|| reached_edges(graph, &source_edges[*source], &usable, cancellation))
            .flatten();
        targets.retain(|target| {
            (reached.as_ref()).is_some_and(|reached| !ends(&target_edges[*target], reached))
        });
        targets.into_iter().map(|target| (*source, target))
    });
    into_targets
        .chain(from_sources)
        .collect::<Vec<_>>()
        .into_iter()
        .collect()
}

/// `[source][target]`: whether the cell's candidates may share a weak
/// component (the negation of `components_are_disconnected`).
fn cell_connectivity(
    access: &PackageGraphView,
    sources: &[&[CorrelatedLocation]],
    targets: &[&[CorrelatedLocation]],
) -> Vec<Vec<bool>> {
    let source_components = sources
        .iter()
        .map(|candidates| {
            candidates
                .iter()
                .filter_map(|candidate| access.candidate_component_id(candidate, true))
                .collect::<BTreeSet<_>>()
        })
        .collect::<Vec<_>>();
    let target_components = targets
        .iter()
        .map(|candidates| {
            candidates
                .iter()
                .filter_map(|candidate| access.candidate_component_id(candidate, false))
                .collect::<BTreeSet<_>>()
        })
        .collect::<Vec<_>>();
    source_components
        .iter()
        .map(|sources| {
            target_components
                .iter()
                .map(|targets| {
                    sources.is_empty() || targets.is_empty() || !sources.is_disjoint(targets)
                })
                .collect()
        })
        .collect()
}

pub(crate) fn components_are_disconnected(
    access: &PackageGraphView,
    sources: &[CorrelatedLocation],
    targets: &[CorrelatedLocation],
) -> bool {
    let source_components = sources
        .iter()
        .filter_map(|candidate| access.candidate_component_id(candidate, true))
        .collect::<BTreeSet<_>>();
    let target_components = targets
        .iter()
        .filter_map(|candidate| access.candidate_component_id(candidate, false))
        .collect::<BTreeSet<_>>();
    !source_components.is_empty()
        && !target_components.is_empty()
        && source_components.is_disjoint(&target_components)
}

fn matrix_status_for_error(error: &RouteError) -> RouteMatrixCellStatus {
    match error {
        RouteError::NoCandidate { .. } | RouteError::ImpossibleMobilityProfile { .. } => {
            RouteMatrixCellStatus::NoCandidate
        }
        RouteError::Disconnected
        | RouteError::NoPath { .. }
        | RouteError::BlockedCorridor { .. } => RouteMatrixCellStatus::Unreachable,
        RouteError::GraphNotReady
        | RouteError::SearchBudgetExceeded { .. }
        | RouteError::MissingEdgeMetadata { .. }
        | RouteError::Cancelled { .. }
        | RouteError::SarUnavailable { .. }
        | RouteError::InvalidRequest { .. }
        | RouteError::RequestTooLarge { .. }
        | RouteError::NoMatch => RouteMatrixCellStatus::Failed,
    }
}

/// A cell's `failureReason`: [`RouteError::code`], with the endpoint, the
/// relaxation, the reason or the bound after a colon where the error names
/// one.
fn route_error_code(error: &RouteError) -> String {
    let code = error.code();
    match error {
        RouteError::NoCandidate { endpoint } => format!("{code}:{endpoint}"),
        RouteError::SarUnavailable { relaxation } => format!("{code}:{relaxation}"),
        RouteError::InvalidRequest { reason } => format!("{code}:{reason}"),
        RouteError::RequestTooLarge { what } => format!("{code}:{what}"),
        _ => code.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cut_off_matrix_takes_the_way_with_the_least_effort() {
        test_mode::set(None);
        test_mode::set_turns(None);
        let effort = |pairwise: f64, rows: f64, turns: f64| LimitedEffort {
            pairwise,
            rows,
            turns,
        };
        for (effort, mode, turns) in [
            (effort(1.0, 2.0, 3.0), MatrixMode::Pairwise, false),
            (effort(2.0, 1.0, 3.0), MatrixMode::Rows, false),
            (effort(3.0, 2.0, 1.0), MatrixMode::Rows, true),
        ] {
            // Whatever the number of targets.
            for targets in [1, 5_000] {
                let profile = MobilityProfile::Wheeled;
                assert_eq!(
                    matrix_mode(profile, targets, None, true, true, Some(&effort)),
                    mode
                );
            }
            assert_eq!(wants_turn_matrix(1_000, Some(&effort)), turns);
            assert!(!wants_turn_matrix(TURN_MATRIX_MIN_CELLS - 1, Some(&effort)));
        }
        assert!(wants_turn_matrix(TURN_MATRIX_MIN_CELLS, None));
        assert!(!wants_turn_matrix(TURN_MATRIX_MIN_CELLS - 1, None));
    }

    #[allow(deprecated)]
    #[test]
    fn matrix_modes_follow_the_measured_cut_offs() {
        test_mode::set(None);
        for profile in [
            MobilityProfile::Default,
            MobilityProfile::Wheeled,
            MobilityProfile::Tracked,
            MobilityProfile::Emergency,
        ] {
            assert_eq!(
                matrix_mode(profile, 1_500, None, true, false, None),
                MatrixMode::Pairwise
            );
            assert_eq!(
                matrix_mode(profile, 1_501, None, true, false, None),
                MatrixMode::Rows
            );
            assert_eq!(
                matrix_mode(profile, 300, None, true, true, None),
                MatrixMode::Pairwise
            );
            assert_eq!(
                matrix_mode(profile, 301, None, true, true, None),
                MatrixMode::Rows
            );
            assert_eq!(
                matrix_mode(profile, 50, None, false, false, None),
                MatrixMode::Pairwise
            );
            assert_eq!(
                matrix_mode(profile, 51, None, false, false, None),
                MatrixMode::Rows
            );
            // Vehicles keep their modes with many sources.
            assert_eq!(
                matrix_mode(profile, 75, Some(2_000), true, false, None),
                MatrixMode::Pairwise
            );
            assert_eq!(
                matrix_mode(profile, 1_600, Some(2_000), true, false, None),
                MatrixMode::Rows
            );
        }
        for profile in [MobilityProfile::OnFoot, MobilityProfile::Legged] {
            assert_eq!(
                matrix_mode(profile, 64, None, true, false, None),
                MatrixMode::Pairwise
            );
            assert_eq!(
                matrix_mode(profile, 65, None, true, false, None),
                MatrixMode::Rows
            );
            assert_eq!(
                matrix_mode(profile, 13, None, false, false, None),
                MatrixMode::Rows
            );
            assert_eq!(
                matrix_mode(profile, 16, None, true, true, None),
                MatrixMode::Pairwise
            );
            assert_eq!(
                matrix_mode(profile, 17, None, true, true, None),
                MatrixMode::Rows
            );
            // Many sources and fewer targets: backward rows.
            assert_eq!(
                matrix_mode(profile, 75, Some(2_000), true, false, None),
                MatrixMode::Columns
            );
            assert_eq!(
                matrix_mode(profile, 10, Some(2_000), true, false, None),
                MatrixMode::Columns
            );
            assert_eq!(
                matrix_mode(profile, 64, Some(64), true, false, None),
                MatrixMode::Pairwise
            );
            assert_eq!(
                matrix_mode(profile, 65, Some(65), true, false, None),
                MatrixMode::Rows
            );
            assert_eq!(
                matrix_mode(profile, 1_000, Some(1_000), true, false, None),
                MatrixMode::Rows
            );
            assert_eq!(
                matrix_mode(profile, 999, Some(1_000), true, false, None),
                MatrixMode::Columns
            );
        }
    }
}
